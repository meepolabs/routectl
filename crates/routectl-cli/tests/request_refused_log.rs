//! A request that ends without a usage row leaves one INFO line in the default
//! log: `request refused` when it was answered with an error, another when it
//! ended with no answer. A request with a `request finished` line, a
//! successful one and a read-only poll leave neither. Real connections,
//! production sink at the default filter, loopback upstreams. Its own
//! integration binary so the callsites are first registered under these
//! subscribers.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::routing::get;
use routectl_cli::log_sink::{self, Clock};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, ServerAuth};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tracing_subscriber::EnvFilter;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

mod common;

const WAIT: Duration = Duration::from_secs(20);
const MAX_BODY_BYTES: u32 = 2048;
/// Client text that must not reach the log.
const PRIVATE: &str = "zebra-crossing";
const JSON: &str = "application/json";
const REFUSED: &str = "request refused";
const UNANSWERED: &str = "request ended with no answer: the client left or routectl stopped";

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("buffer lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buffer {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().expect("buffer lock").clone()).expect("sink wrote UTF-8")
    }
}

/// What the client does with its connection.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Client {
    /// Sends the whole request and reads the answer.
    Reads,
    /// Declares a chunked body, sends a chunk that is not one, and reads.
    BreaksTheChunks,
    /// Declares more body than it sends, then closes.
    LeavesInTheBody,
    /// Sends the whole request and closes once a handler or upstream holds it.
    LeavesWhileHeld,
}

/// One request; `id` names the row and is sent as its `x-request-id`.
/// `status` is what the server answers, also to a client that has left.
struct Call {
    id: String,
    method: &'static str,
    path: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    body: String,
    client: Client,
    status: u16,
}

fn call(id: &str, method: &'static str, path: &'static str, status: u16) -> Call {
    Call {
        id: id.to_owned(),
        method,
        path,
        headers: Vec::new(),
        body: String::new(),
        client: Client::Reads,
        status,
    }
}

fn post(id: &str, path: &'static str, body: String, status: u16) -> Call {
    Call {
        headers: vec![("content-type", JSON)],
        body,
        ..call(id, "POST", path, status)
    }
}

fn message(model: &str, stream: bool) -> String {
    json!({"model": model, "max_tokens": 16, "stream": stream,
           "messages": [{"role": "user", "content": PRIVATE}]})
    .to_string()
}

/// Send `call` to `address` as its client does; return the answer's status,
/// or `None` when the client left first. `held` tells when the request waits.
async fn send(address: &str, call: &Call, held: &Notify) -> Option<u16> {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nconnection: close\r\nx-request-id: {}\r\n",
        call.method, call.path, call.id
    );
    if !call.headers.iter().any(|(name, _)| *name == "host") {
        head += &format!("host: {address}\r\n");
    }
    for (name, value) in &call.headers {
        head += &format!("{name}: {value}\r\n");
    }
    head += &match call.client {
        Client::BreaksTheChunks => "transfer-encoding: chunked\r\n\r\nzz\r\n".to_owned(),
        Client::LeavesInTheBody => format!("content-length: {}\r\n\r\n", call.body.len() + 100),
        _ => format!("content-length: {}\r\n\r\n", call.body.len()),
    };
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let request = [head.as_bytes(), call.body.as_bytes()].concat();
    stream.write_all(&request).await.expect("request sent");
    match call.client {
        Client::LeavesInTheBody => return None,
        Client::LeavesWhileHeld => {
            held.notified().await;
            return None;
        }
        Client::Reads | Client::BreaksTheChunks => {}
    }
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.expect("answer");
    let answer = String::from_utf8_lossy(&answer);
    let status = answer.strip_prefix("HTTP/1.1 ").and_then(|a| a.get(..3));
    Some(
        status
            .and_then(|status| status.parse().ok())
            .expect("a status"),
    )
}

/// Announces the request, then does not answer it.
struct Holds(Arc<Notify>);

impl Respond for Holds {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        self.0.notify_one();
        ResponseTemplate::new(200).set_delay(Duration::from_mins(5))
    }
}

async fn upstream(answer: impl Respond + 'static) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

fn refusing(status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "type": "error", "error": {"type": "api_error", "message": "no"}
    }))
}

/// A stream that delivers text and then an error event.
fn cut_stream() -> ResponseTemplate {
    let events = [
        json!({"type": "message_start", "message": {"id": "msg_1", "type": "message",
               "role": "assistant", "model": "u", "content": [], "stop_reason": null,
               "stop_sequence": null, "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "partial"}}),
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}}),
    ];
    let wire: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    ResponseTemplate::new(200).set_body_raw(wire, "text/event-stream")
}

fn config(upstreams: &[(&str, &MockServer)], token: Option<&str>) -> Arc<Config> {
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config.server.max_body_bytes = MAX_BODY_BYTES;
    config.server.auth = token.map(|token| ServerAuth {
        tokens: vec![common::file_ref(token)],
    });
    for (name, server) in upstreams {
        config.providers.insert(
            (*name).to_owned(),
            ProviderEntry::anthropic_api(common::file_ref("k")).with_base_url(server.uri()),
        );
        config
            .models
            .insert(format!("{name}-m"), ModelEntry::new(*name, "claude-u"));
        config
            .aliases
            .insert((*name).to_owned(), AliasValue::Single(format!("{name}-m")));
    }
    common::isolate_usage_db(Arc::new(config))
}

fn finished_lines(log: &str, id: &str) -> usize {
    let field = format!("request finished request_id=\"{id}\"");
    log.lines().filter(|line| line.contains(&field)).count()
}

/// The INFO lines written in the span of request `id`, which ends with it.
fn info_lines<'a>(log: &'a str, id: &str) -> Vec<&'a str> {
    let field = format!(" request_id={id}}}");
    log.lines()
        .filter(|line| line.starts_with(" INFO ") && line.contains(&field))
        .collect()
}

/// Run `client` under the production sink at the default filter, then wait
/// until `complete` holds for the log or time is up; return the log.
fn log_while(client: impl Future<Output = ()>, complete: impl Fn(&str) -> bool) -> String {
    let buffer = Buffer::default();
    let sink = buffer.clone();
    let subscriber = log_sink::subscriber(
        EnvFilter::new(log_sink::DEFAULT_DIRECTIVE),
        move || sink.clone(),
        false,
        Clock::Off,
    );
    // A second live dispatch keeps callsite registration off the
    // single-dispatch shortcut, which can cache a sibling thread's "never".
    let _keepalive = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::subscriber::with_default(subscriber, || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(async {
                client.await;
                let _ = tokio::time::timeout(WAIT, async {
                    while !complete(&buffer.text()) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await;
            });
    });
    buffer.text()
}

/// Send `calls` in order to a server that wants `token` and check each
/// answer's status; return the log once `complete` holds for every id.
fn log_of(token: Option<&str>, calls: &[Call], complete: impl Fn(&str, &str) -> bool) -> String {
    let client = async {
        let held = Arc::new(Notify::new());
        let ok = upstream(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "u",
            "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 3, "output_tokens": 2}
        })))
        .await;
        let refuses = upstream(refusing(400)).await;
        let down = upstream(refusing(503)).await;
        let cut = upstream(cut_stream()).await;
        let counts =
            upstream(ResponseTemplate::new(200).set_body_json(json!({"input_tokens": 7}))).await;
        let holds = upstream(Holds(Arc::clone(&held))).await;
        let config = config(
            &[
                ("ok", &ok),
                ("refuses", &refuses),
                ("down", &down),
                ("cut", &cut),
                ("counts", &counts),
                ("holds", &holds),
            ],
            token,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr").to_string();
        tokio::spawn(async move {
            routectl_cli::server::serve_on_listener(config, listener, None)
                .await
                .expect("server");
        });
        common::readiness::await_health(&format!("http://{address}")).await;
        for call in calls {
            let answered = tokio::time::timeout(WAIT, send(&address, call, &held))
                .await
                .unwrap_or_else(|_| panic!("{}: no answer", call.id));
            if let Some(status) = answered {
                assert_eq!(status, call.status, "{}", call.id);
            }
        }
    };
    log_while(client, |log| {
        calls.iter().all(|call| complete(log, &call.id))
    })
}

/// Every way a request to an inference route is refused before it is
/// recorded, on each of the four routes.
fn unreadable_requests() -> Vec<Call> {
    let routes = [
        ("messages", "/v1/messages", "model"),
        ("count", "/v1/messages/count_tokens", "model"),
        ("chat", "/v1/chat/completions", "model"),
        ("responses", "/v1/responses", "previous_response_id"),
    ];
    let mut calls = Vec::new();
    // The third column is a member the route refuses when it is the only one.
    for (name, path, lone_member) in routes {
        let whole = message("ok", false);
        let oversized = PRIVATE.repeat(200);
        calls.extend([
            post(
                &format!("{name}-malformed-json"),
                path,
                format!("{{\"model\": \"{PRIVATE}\", "),
                400,
            ),
            post(
                &format!("{name}-incomplete"),
                path,
                json!({lone_member: PRIVATE}).to_string(),
                400,
            ),
            post(&format!("{name}-too-large"), path, oversized, 413),
            Call {
                headers: vec![("content-type", "text/plain")],
                ..post(&format!("{name}-wrong-type"), path, whole.clone(), 415)
            },
            Call {
                headers: Vec::new(),
                ..post(&format!("{name}-no-type"), path, whole.clone(), 415)
            },
            Call {
                client: Client::BreaksTheChunks,
                ..post(&format!("{name}-bad-chunk"), path, String::new(), 400)
            },
            Call {
                client: Client::LeavesInTheBody,
                ..post(&format!("{name}-left-in-body"), path, whole, 400)
            },
            call(&format!("{name}-wrong-method"), "GET", path, 405),
        ]);
    }
    calls
}

/// The guard's own WARN is sampled, so only the first refusal has one.
fn foreign_host(id: &str) -> Call {
    Call {
        headers: vec![("host", "zebra-crossing.example")],
        ..call(id, "GET", "/v1/models", 403)
    }
}

#[test]
fn a_request_refused_before_it_is_recorded_leaves_one_info_line() {
    // Arrange
    let mut open = unreadable_requests();
    open.extend([
        post(
            "unknown-path",
            "/v1/nope?q=zebra-crossing",
            message("ok", false),
            404,
        ),
        call("unknown-status-path", "GET", "/status/nope", 404),
        call("models-wrong-method", "DELETE", "/v1/models", 405),
        call("dashboard-wrong-method", "DELETE", "/", 405),
        call(
            "control-wrong-method",
            "GET",
            "/control/capability/purge",
            405,
        ),
        foreign_host("foreign-host-first"),
        foreign_host("foreign-host-unsampled"),
        post(
            "control-bad-body",
            "/control/capability/purge",
            PRIVATE.to_owned(),
            400,
        ),
        Call {
            headers: Vec::new(),
            ..post(
                "control-no-type",
                "/control/capability/purge",
                PRIVATE.to_owned(),
                415,
            )
        },
    ]);
    let locked = [Call {
        headers: vec![("content-type", JSON), ("x-api-key", PRIVATE)],
        ..post("wrong-token", "/v1/messages", message("ok", false), 401)
    }];

    for (token, calls) in [(None, open.as_slice()), (Some("t"), locked.as_slice())] {
        // Act
        let log = log_of(token, calls, |log, id| !info_lines(log, id).is_empty());

        // Assert
        for call in calls {
            let infos = info_lines(&log, &call.id);
            assert_eq!(infos.len(), 1, "{}: {infos:#?}", call.id);
            let path = call.path.split('?').next().unwrap();
            let expected = format!(
                " INFO request{{method={} path={path} request_id={}}}: \
                 routectl_cli::server::request_id: {REFUSED} status={} latency_ms=",
                call.method, call.id, call.status
            );
            let millis = infos[0]
                .strip_prefix(&expected)
                .unwrap_or_else(|| panic!("{}: {:?}", call.id, infos[0]));
            assert!(millis.parse::<u64>().is_ok(), "{}: {millis:?}", call.id);
            assert_eq!(finished_lines(&log, &call.id), 0, "{}", call.id);
        }
        assert!(!log.contains(PRIVATE), "{log}");
    }
}

#[test]
fn a_recorded_request_keeps_its_one_finished_line_and_gets_no_refused_line() {
    // Arrange
    let messages = "/v1/messages";
    let count = "/v1/messages/count_tokens";
    let calls = [
        post("served", messages, message("ok", false), 200),
        post("provider-400", messages, message("refuses", false), 400),
        post("provider-503", messages, message("down", false), 503),
        post("stream-refused", messages, message("refuses", true), 400),
        post("stream-cut-after-head", messages, message("cut", true), 200),
        Call {
            client: Client::LeavesWhileHeld,
            ..post("left-in-dispatch", messages, message("holds", false), 0)
        },
        Call {
            client: Client::LeavesWhileHeld,
            ..post(
                "left-in-stream-dispatch",
                messages,
                message("holds", true),
                0,
            )
        },
        Call {
            client: Client::LeavesWhileHeld,
            ..post("count-left-in-dispatch", count, message("holds", false), 0)
        },
        post("count-served", count, message("counts", false), 200),
        post("count-provider-400", count, message("refuses", false), 400),
    ];

    // Act
    let log = log_of(None, &calls, |log, id| finished_lines(log, id) > 0);

    // Assert
    for Call { id, .. } in &calls {
        assert_eq!(finished_lines(&log, id), 1, "{id}:\n{log}");
        let refused = format!(" request_id={id}}}: routectl_cli::server::request_id: ");
        assert!(!log.contains(&refused), "{id}:\n{log}");
    }
}

/// A poll's span is off at this filter, so the whole log is searched.
#[test]
fn polls_and_successful_unrecorded_requests_leave_no_refused_line() {
    // Arrange
    let calls = [
        call("models", "GET", "/v1/models", 200),
        call("dashboard", "GET", "/", 200),
        call("health", "GET", "/health", 200),
        call("status", "GET", "/status", 200),
        call("health-wrong-method", "POST", "/health", 405),
        call("status-wrong-method", "POST", "/status", 405),
        Call {
            headers: vec![("host", "rebind.example")],
            ..call("status-foreign-host", "GET", "/status/usage", 403)
        },
    ];

    // Act
    let log = log_of(None, &calls, |_, _| true);

    // Assert
    assert!(!log.contains(REFUSED), "{log}");
}

/// The production middleware around a handler that never answers: hyper drops
/// the request's future when the client closes its connection.
#[test]
fn a_client_that_leaves_an_unrecorded_request_unanswered_leaves_one_info_line() {
    // Arrange
    let held = Arc::new(Notify::new());
    let handler = {
        let held = Arc::clone(&held);
        move || async move {
            held.notify_one();
            std::future::pending::<()>().await;
        }
    };
    let app = axum::Router::new()
        .route("/status", get(handler.clone()))
        .route("/v1/models", get(handler))
        .layer(axum::middleware::from_fn(
            routectl_cli::server::request_id::middleware,
        ));
    // The poll goes first, so its line would be there when the other's is.
    let calls = [("left-poll", "/status"), ("left-models", "/v1/models")].map(|(id, path)| Call {
        client: Client::LeavesWhileHeld,
        ..call(id, "GET", path, 0)
    });

    // Act
    let log = log_while(
        async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let address = listener.local_addr().expect("addr").to_string();
            tokio::spawn(async move { axum::serve(listener, app).await.expect("server") });
            for call in &calls {
                let left = tokio::time::timeout(WAIT, send(&address, call, &held)).await;
                assert_eq!(left.expect("held"), None, "{}", call.id);
            }
        },
        |log| !info_lines(log, "left-models").is_empty(),
    );

    // Assert
    let expected = format!(
        " INFO request{{method=GET path=/v1/models request_id=left-models}}: \
         routectl_cli::server::request_id: {UNANSWERED} latency_ms="
    );
    let millis = log.strip_prefix(&expected).map(str::trim_end);
    assert!(
        millis.is_some_and(|millis| millis.parse::<u64>().is_ok()),
        "{log:?}"
    );
}
