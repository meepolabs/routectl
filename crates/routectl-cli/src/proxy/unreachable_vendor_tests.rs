//! The warning for a passed-on request whose vendor cannot be reached, driven
//! through the whole listener: CONNECT, TLS handoff, classification and the
//! forward leg. Every event at every level is captured.

use std::time::Duration;

use routectl_testkit::{CapturedEvent, ClosingServer, with_capture};
use rustls_pki_types::pem::PemObject;
use tokio::net::TcpSocket;

use super::*;

const QUERY_MARK: &str = "PLANTEDQUERY";
const METHOD_MARK: &str = "PLANTEDMETHOD";
const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

/// Everything the client reads back for one `method` request for `target`,
/// passed on to `upstream` by a proxy of its own.
async fn answer(upstream: &str, method: &str, target: &str) -> String {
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ctx = MitmCtx::for_tests(
        Url::parse("http://127.0.0.1:1").unwrap(),
        Url::parse(upstream).unwrap(),
    );
    let (_shutdown, shutdown_rx) = watch::channel(());
    tokio::spawn(run_listener(listener, acceptor, ctx, shutdown_rx));

    let mut tcp = TcpStream::connect(addr).await.unwrap();
    tcp.write_all(format!("CONNECT {MITM_HOST}:443 HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut established = [0u8; 39];
    tcp.read_exact(&mut established).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from(MITM_HOST).unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(client))
        .connect(name, tcp)
        .await
        .unwrap();
    let request = format!(
        "{method} {target} HTTP/1.1\r\nHost: {MITM_HOST}\r\nConnection: close\r\n\
         Content-Length: 0\r\n\r\n"
    );
    tls.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    // A reply the vendor cut short ends without a TLS close.
    let _ = tokio::time::timeout(CLOSE_DEADLINE, tls.read_to_end(&mut reply))
        .await
        .expect("the proxy answers and closes");
    String::from_utf8_lossy(&reply)
        .lines()
        .filter(|line| !line.starts_with("date: "))
        .collect::<Vec<_>>()
        .join("\n")
}

const BAD_GATEWAY: &str = "HTTP/1.1 502 Bad Gateway\nconnection: close\ncontent-length: 0\n";

/// The fields of the one line saying the vendor could not be reached.
#[track_caller]
fn unreachable_line(events: &[CapturedEvent]) -> Vec<(&str, &str)> {
    let lines: Vec<&CapturedEvent> = events
        .iter()
        .filter(|e| e.message == "upstream unreachable")
        .collect();
    assert_eq!(lines.len(), 1, "{events:#?}");
    assert_eq!(lines[0].level, tracing::Level::WARN);
    lines[0]
        .fields
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

#[track_caller]
fn assert_unlogged(events: &[CapturedEvent], planted: &str) {
    for event in events {
        assert!(
            !format!("{event:?}").contains(planted),
            "{planted} reached the log: {event:#?}"
        );
    }
}

#[tokio::test]
async fn an_unreachable_vendor_is_logged_by_address_path_and_reason() {
    let long = format!("/api/{}", "a".repeat(400));
    let long_shown = format!("/api/{}", "a".repeat(251));
    // (method sent, path sent, method logged, path logged)
    let rows = [
        ("GET", "/api/thing", "GET", "/api/thing"),
        (METHOD_MARK, "/unknown/thing", "other", "/unknown/thing"),
        ("POST", "/api/a%0Ab%1Bc", "POST", "/api/a%0Ab%1Bc"),
        ("GET", "/api/caf\u{e9}", "GET", "/api/caf%C3%A9"),
        ("GET", long.as_str(), "GET", long_shown.as_str()),
    ];
    for (method, path, method_shown, path_shown) in rows {
        // Arrange
        let target = format!("{path}?{QUERY_MARK}=1");
        let hangs_up = ClosingServer::start(|_| Vec::new()).await;
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let refuses = format!("http://{}", socket.local_addr().unwrap());

        // Act
        let (hung_up_on, after_hang_up) =
            with_capture(answer(&hangs_up.uri(), method, &target)).await;
        let (refused, after_refusal) = with_capture(answer(&refuses, method, &target)).await;

        // Assert: what the log must not hold was in the request.
        let head = &hangs_up.heads()[0];
        assert!(
            head.starts_with(method) && head.contains(QUERY_MARK),
            "{head}"
        );
        for (events, origin, reason) in [
            (&after_hang_up, hangs_up.uri(), "connection closed"),
            (&after_refusal, refuses, "connection refused"),
        ] {
            assert_unlogged(events, QUERY_MARK);
            assert_unlogged(events, METHOD_MARK);
            let error = format!("could not reach {origin}{path_shown}: {reason}");
            assert_eq!(
                unreachable_line(events),
                [("method", method_shown), ("error", error.as_str())]
            );
        }
        assert_eq!([hung_up_on.as_str(), refused.as_str()], [BAD_GATEWAY; 2]);
    }
}

#[tokio::test]
async fn a_vendor_reply_cut_short_leaves_the_query_and_the_method_out_of_the_log() {
    // Arrange
    let cuts =
        ClosingServer::start(|_| b"HTTP/1.1 200 OK\r\ncontent-length: 900\r\n\r\npart".to_vec())
            .await;

    // Act
    let (reply, events) = with_capture(answer(
        &cuts.uri(),
        METHOD_MARK,
        &format!("/unknown/thing?{QUERY_MARK}=1"),
    ))
    .await;

    // Assert
    let head = &cuts.heads()[0];
    assert!(head.starts_with(METHOD_MARK) && head.contains(QUERY_MARK));
    assert!(reply.ends_with("part"), "{reply}");
    assert!(
        events.iter().any(|e| e.message == "MITM connection ended"),
        "the cut is logged: {events:#?}"
    );
    let unknown = events
        .iter()
        .find(|e| e.message.starts_with("unrecognized proxy request path"))
        .expect("the path is unknown");
    assert_eq!(unknown.field("method"), Some("other"));
    assert_eq!(unknown.field("path"), Some("/unknown/thing"));
    assert_unlogged(&events, QUERY_MARK);
    assert_unlogged(&events, METHOD_MARK);
}
