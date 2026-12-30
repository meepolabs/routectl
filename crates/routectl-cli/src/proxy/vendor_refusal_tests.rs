//! The warning for a request the vendor refuses, driven through the whole
//! listener: CONNECT, TLS handoff, classification and the forward leg.

use std::time::Duration;

use routectl_testkit::{CapturedEvent, with_capture};
use rustls_pki_types::pem::PemObject;
use tokio::net::TcpSocket;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const REFUSED: &str = "the vendor refused a request the proxy passed on (the count includes \
                       this one and any since the last line for this method, path class and status)";
const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

struct Front {
    addr: std::net::SocketAddr,
    tls: tokio_rustls::TlsConnector,
    _shutdown: watch::Sender<()>,
    _cert_dir: tempfile::TempDir,
}

impl Front {
    fn start(reinject: &str, upstream: &str) -> Self {
        let cert_dir = tempfile::tempdir().unwrap();
        let acceptor = ca::load_or_create(cert_dir.path(), MITM_HOST).unwrap();
        let ca_pem = std::fs::read(ca::ca_cert_path(cert_dir.path())).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls_pki_types::CertificateDer::from_pem_slice(&ca_pem).unwrap())
            .unwrap();
        let client = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let listener = TcpListener::from_std(std_listener).unwrap();
        let addr = listener.local_addr().unwrap();
        let ctx = MitmCtx::for_tests(Url::parse(reinject).unwrap(), Url::parse(upstream).unwrap());
        let (shutdown, shutdown_rx) = watch::channel(());
        tokio::spawn(run_listener(listener, acceptor, ctx, shutdown_rx));
        Self {
            addr,
            tls: tokio_rustls::TlsConnector::from(Arc::new(client)),
            _shutdown: shutdown,
            _cert_dir: cert_dir,
        }
    }

    /// One request on its own tunnel; the status the client received.
    /// `headers` are complete lines, and one of them must close the
    /// connection.
    async fn send(&self, method: &str, target: &str, headers: &str, body: &str) -> u16 {
        let mut tcp = TcpStream::connect(self.addr).await.unwrap();
        tcp.write_all(format!("CONNECT {MITM_HOST}:443 HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut established = [0u8; 39];
        tcp.read_exact(&mut established).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from(MITM_HOST).unwrap();
        let mut tls = self.tls.connect(name, tcp).await.unwrap();
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: {MITM_HOST}\r\n{headers}\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        tls.write_all(request.as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        let end = tokio::time::timeout(CLOSE_DEADLINE, tls.read_to_end(&mut reply))
            .await
            .expect("the proxy answers and closes");
        // A connection that asked for an upgrade is dropped after its answer
        // without a TLS close.
        if let Err(error) = end {
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        }
        let reply = String::from_utf8_lossy(&reply).into_owned();
        reply
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .unwrap_or_else(|| panic!("no status line: {reply}"))
    }

    async fn get(&self, target: &str) -> u16 {
        self.send("GET", target, "Connection: close\r\n", "").await
    }
}

/// A server that answers every request with `status`.
async fn answering(status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    server
}

/// The `url` of every refusal line.
fn urls(events: &[CapturedEvent]) -> Vec<&str> {
    events
        .iter()
        .filter(|e| e.message == REFUSED)
        .map(|e| e.field("url").expect("the url"))
        .collect()
}

/// `(method, path_class, status)` of every refusal line, each a first one.
fn refusals(events: &[CapturedEvent]) -> Vec<(&str, &str, &str)> {
    events
        .iter()
        .filter(|e| e.message == REFUSED)
        .map(|e| {
            assert_eq!(e.level, tracing::Level::WARN);
            let names: Vec<&str> = e.fields.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(
                names,
                [
                    "method",
                    "url",
                    "path_class",
                    "status",
                    "refused_since_last_line"
                ]
            );
            assert_eq!(e.field("refused_since_last_line"), Some("1"));
            let field = |name| e.field(name).expect("the field");
            (field("method"), field("path_class"), field("status"))
        })
        .collect()
}

#[tokio::test]
async fn a_refusal_names_the_path_and_nothing_else_the_client_or_vendor_wrote() {
    const PLANTED: &str = "PLANTEDTEXT";
    // (method sent, path, status, method logged, class logged)
    let rows = [
        ("GET", "/api/ID-7f3a", 404, "GET", "control_plane"),
        ("POST", "/v1/code/ID-7f3a", 401, "POST", "control_plane"),
        ("DELETE", "/v1/ID-7f3a", 500, "DELETE", "unknown"),
        ("PLANTEDTEXT", "/api/ID-7f3a", 529, "other", "control_plane"),
    ];
    for (sent, path, status, logged, class) in rows {
        let body = if sent == "GET" { "" } else { PLANTED };
        // Arrange
        let reinject = answering(200).await;
        let upstream = MockServer::start().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("x-reply", PLANTED)
                    .set_body_string(PLANTED),
            )
            .mount(&upstream)
            .await;

        // Act
        let (received, events) = with_capture(async {
            let front = Front::start(&reinject.uri(), &upstream.uri());
            front
                .send(
                    sent,
                    &format!("{path}?q={PLANTED}"),
                    &format!(
                        "Connection: close\r\nAuthorization: Bearer {PLANTED}\r\n\
                         X-Planted: {PLANTED}\r\n"
                    ),
                    body,
                )
                .await
        })
        .await;

        // Assert
        assert_eq!(received, status, "{sent} {path}: the client's answer");
        assert_eq!(
            refusals(&events),
            [(logged, class, status.to_string().as_str())],
            "{sent} {path}"
        );
        assert_eq!(urls(&events), [format!("{}{path}", upstream.uri())]);
        let line = events.iter().find(|e| e.message == REFUSED).unwrap();
        assert!(!format!("{line:?}").contains(PLANTED), "{line:?}");
        let seen = &upstream.received_requests().await.unwrap()[0];
        assert!(
            seen.url.as_str().contains(PLANTED) && seen.body == body.as_bytes(),
            "control: the request carried the planted text: {seen:?}"
        );
    }
}

#[tokio::test]
async fn a_repeated_refusal_is_logged_once_and_a_different_one_again() {
    // Arrange
    let reinject = answering(200).await;
    let upstream = answering(404).await;

    // Act: a client polling one path, then another path of the same class,
    // another method, another class and another status.
    let ((), events) = with_capture(async {
        let front = Front::start(&reinject.uri(), &upstream.uri());
        for poll in 0..5 {
            assert_eq!(front.get(&format!("/api/poll?n={poll}")).await, 404);
        }
        assert_eq!(front.get("/api/other").await, 404);
        for _ in 0..2 {
            let headers = "Connection: close\r\n";
            assert_eq!(front.send("POST", "/api/poll", headers, "").await, 404);
        }
        assert_eq!(front.get("/v1/elsewhere").await, 404);
        upstream.reset().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(503))
            .mount(&upstream)
            .await;
        assert_eq!(front.get("/api/poll").await, 503);
    })
    .await;

    // Assert
    assert_eq!(
        refusals(&events),
        [
            ("GET", "control_plane", "404"),
            ("POST", "control_plane", "404"),
            ("GET", "unknown", "404"),
            ("GET", "control_plane", "503"),
        ],
    );
    let shown = ["/api/poll", "/api/poll", "/v1/elsewhere", "/api/poll"]
        .map(|path| format!("{}{path}", upstream.uri()));
    assert_eq!(urls(&events), shown);
}

/// The class is one of two names whatever the path holds, and the path is shown
/// as it was dialed, without the query and cut to a fixed length.
#[tokio::test]
async fn a_path_gives_a_fixed_class_name_and_a_bounded_url() {
    // Arrange
    let long = format!("/v1/{}", "a".repeat(16_000));
    let long_known = format!("/api/{}", "a".repeat(16_000));
    let rows = [
        ("/api/ID-7f3a", "control_plane"),
        ("/api/ID-7f3a/x?id=ID-7f3a", "control_plane"),
        ("/v1/code/sessions/ID-7f3a", "control_plane"),
        ("/v1/mcp_servers", "control_plane"),
        ("/v1/mcp_servers/ID-7f3a", "control_plane"),
        ("/api/%69d%2F7f3a", "control_plane"),
        (long_known.as_str(), "control_plane"),
        ("/", "unknown"),
        ("", "unknown"),
        ("?id=ID-7f3a", "unknown"),
        ("*", "unknown"),
        ("/api", "unknown"),
        ("/API/ID-7f3a", "unknown"),
        ("//api/ID-7f3a", "unknown"),
        ("/%61pi/ID-7f3a", "unknown"),
        ("/v1/codeID-7f3a", "unknown"),
        ("/v1/mcp_serversID-7f3a", "unknown"),
        ("/v1/messages/ID-7f3a", "unknown"),
        ("/ID-7f3a", "unknown"),
        (long.as_str(), "unknown"),
    ];
    let reinject = answering(200).await;
    let upstream = answering(404).await;
    for (target, class) in rows {
        let ctx = MitmCtx::for_tests(
            Url::parse(&reinject.uri()).unwrap(),
            Url::parse(&upstream.uri()).unwrap(),
        );
        // An absolute-form target is how a request arrives with no path.
        let uri = if target.is_empty() || target.starts_with('?') {
            format!("https://{MITM_HOST}{target}")
        } else {
            target.to_string()
        };
        let request = http::Request::builder()
            .uri(uri)
            .body(http_body_util::Full::new(bytes::Bytes::new()))
            .unwrap();

        // Act
        let (response, events) =
            with_capture(crate::proxy::split::handle_request(&ctx, request)).await;

        // Assert
        let shown: String = target.chars().take(40).collect();
        assert_eq!(response.status(), 404, "{shown:?}");
        assert_eq!(refusals(&events), [("GET", class, "404")], "{shown:?}");
        let path = target.split('?').next().unwrap_or_default();
        let slash = if path.starts_with('/') { "" } else { "/" };
        let path: String = format!("{slash}{path}").chars().take(256).collect();
        assert_eq!(urls(&events), [format!("{}{path}", upstream.uri())]);
    }
}

#[tokio::test]
async fn an_answer_below_400_is_no_refusal() {
    for status in [200_u16, 304, 307] {
        let reinject = answering(200).await;
        let upstream = answering(status).await;

        let (received, events) = with_capture(async {
            Front::start(&reinject.uri(), &upstream.uri())
                .get("/api/thing")
                .await
        })
        .await;

        assert_eq!(received, status);
        assert!(refusals(&events).is_empty(), "{status}: {events:#?}");
    }
}

/// The proxy does not carry an upgrade: the vendor sees a plain request, so a
/// WebSocket client gets an ordinary answer, logged when it is a refusal.
#[tokio::test]
async fn a_websocket_handshake_is_passed_on_as_a_plain_request_and_its_refusal_logged() {
    // Arrange
    let reinject = answering(200).await;
    let upstream = answering(426).await;

    // Act
    let (received, events) = with_capture(async {
        Front::start(&reinject.uri(), &upstream.uri())
            .send(
                "GET",
                "/api/ws",
                "Connection: Upgrade, close\r\nUpgrade: websocket\r\n",
                "",
            )
            .await
    })
    .await;

    // Assert
    assert_eq!(received, 426);
    assert_eq!(refusals(&events), [("GET", "control_plane", "426")]);
    let seen = &upstream.received_requests().await.unwrap()[0];
    assert!(seen.headers.get("upgrade").is_none(), "{:?}", seen.headers);
}

/// A vendor that switches protocols unasked: still no refusal.
#[tokio::test]
async fn a_101_from_the_vendor_is_no_refusal() {
    // Arrange: a raw server, since the 101 has no HTTP body to frame.
    let reinject = answering(200).await;
    let vendor = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vendor_url = format!("http://{}", vendor.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut tcp, _) = vendor.accept().await.unwrap();
        let mut head = [0u8; 4096];
        let _ = tcp.read(&mut head).await.unwrap();
        tcp.write_all(
            b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
        )
        .await
        .unwrap();
    });

    // Act
    let (received, events) = with_capture(async {
        Front::start(&reinject.uri(), &vendor_url)
            .get("/api/ws")
            .await
    })
    .await;

    // Assert
    assert_eq!(received, 101);
    assert!(refusals(&events).is_empty(), "{events:#?}");
}

#[tokio::test]
async fn an_unreachable_vendor_is_logged_as_unreachable_and_not_as_a_refusal() {
    // Arrange: bound but not listening, so connecting fails and no other
    // test can take the port.
    let reinject = answering(200).await;
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let dead = format!("http://{}", socket.local_addr().unwrap());

    // Act
    let (received, events) =
        with_capture(async { Front::start(&reinject.uri(), &dead).get("/api/thing").await }).await;

    // Assert
    assert_eq!(received, 502);
    let warnings: Vec<&str> = events
        .iter()
        .filter(|e| e.level == tracing::Level::WARN)
        .map(|e| e.message.as_str())
        .collect();
    assert_eq!(warnings, ["upstream unreachable"]);
}

/// Requests routectl answers itself have their own lines.
#[tokio::test]
async fn a_refusal_by_routectls_own_listener_is_not_logged_as_the_vendors() {
    let reinject = answering(401).await;
    let upstream = answering(200).await;

    let (received, events) = with_capture(async {
        Front::start(&reinject.uri(), &upstream.uri())
            .get("/v1/models")
            .await
    })
    .await;

    assert_eq!(received, 401);
    assert!(refusals(&events).is_empty(), "{events:#?}");
}

/// A request the proxy hands to routectl uses a stored login on its own
/// connection, and carries the request's token record there.
#[tokio::test]
async fn a_request_through_the_front_uses_its_login_with_a_token_record() {
    // Arrange
    let daemon = crate::server::login_token_record_tests::Daemon::start().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let served = format!("http://{}", listener.local_addr().unwrap());
    let app = daemon.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let vendor = answering(500).await;
    let front = Front::start(&served, &vendor.uri());
    let headers = "Connection: close\r\nContent-Type: application/json\r\n\
                   Anthropic-Version: 2023-06-01\r\n";
    let body =
        r#"{"model":"m-anthropic","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;

    // Act
    let status = front.send("POST", "/v1/messages", headers, body).await;

    // Assert
    assert_eq!((status, daemon.token_calls()), (200, 1));
}
