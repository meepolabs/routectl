//! A `response.failed` / `response.cancelled` terminal event becomes an
//! upstream error on every path that reads one: the stream state machine,
//! `complete()` draining the stream, and `stream()`. A context-window
//! refusal is rebuilt as the 400 the core classifier reads as
//! `ContextWindow`; every other failed event stays at status 0, which it
//! reads as a network error. A stream that ends without a terminal event
//! after a bare `error` event with a code ends the same way.

use super::*;
use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use futures::StreamExt;
use routectl_core::failure_class::{FailureClass, classify};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::response::upstream_error_from_failed;
use super::response_types::{ResponsesResponse, ResponsesStreamEvent};
use super::sse::ResponsesStreamState;

const PROVIDER_ID: &str = "openai-responses:failed-test";

/// The message Bedrock Mantle sent in a `response.failed` event for an
/// oversized request, verbatim; the event carried no `code`.
const MANTLE_CONTEXT_WINDOW: &str =
    "Your input exceeds the context window of this model. Please adjust your input and try again.";

fn failed_body(status: &str, error: Value) -> Value {
    json!({"id": "resp_f", "object": "response", "status": status, "model": "m",
           "error": error, "output": []})
}

fn class_of(err: &Error) -> FailureClass {
    classify(
        err,
        Some(routectl_core::provider_kind::config::OPENAI_RESPONSES),
    )
    .class
}

fn status_of(err: &Error) -> u16 {
    match err {
        Error::Upstream { status, .. } => *status,
        other => panic!("expected Upstream, got {other:?}"),
    }
}

fn from_body(body: Value) -> Error {
    let typed: ResponsesResponse = serde_json::from_value(body).expect("typed body");
    upstream_error_from_failed(PROVIDER_ID, &typed)
}

/// The failed envelopes recognized as an exceeded context window, by the
/// captured Mantle message alone or by the code.
fn context_window_rows() -> [(&'static str, Value); 3] {
    [
        (
            "captured Mantle message, no code",
            json!({"message": MANTLE_CONTEXT_WINDOW}),
        ),
        (
            "captured Mantle message, null code",
            json!({"type": "invalid_request_error", "code": null,
                   "message": MANTLE_CONTEXT_WINDOW}),
        ),
        (
            "context_length_exceeded code, other wording",
            json!({"type": "invalid_request_error", "code": "context_length_exceeded",
                   "message": "Your input is too long."}),
        ),
    ]
}

/// Each recognized row is a 400 carrying code `context_length_exceeded`,
/// the upstream type, and the upstream message, and classifies as
/// `ContextWindow`.
///
/// Mutation check: build the recognized case at status 0, or drop the
/// message-prefix match -> red.
#[test]
fn a_context_window_failure_is_a_400_classified_context_window() {
    for (name, error) in context_window_rows() {
        let err = from_body(failed_body("failed", error.clone()));

        assert_eq!(status_of(&err), 400, "{name}");
        assert_eq!(class_of(&err), FailureClass::ContextWindow, "{name}");
        let Error::Upstream {
            upstream_type,
            upstream_code,
            ..
        } = &err
        else {
            unreachable!()
        };
        assert_eq!(
            upstream_code.as_deref(),
            Some("context_length_exceeded"),
            "{name}"
        );
        assert_eq!(
            upstream_type.as_deref(),
            error["type"].as_str(),
            "{name}: the upstream type rides along"
        );
        let parsed = err.parsed_body().expect("the body is the error envelope");
        assert_eq!(parsed.error_message(), error["message"].as_str(), "{name}");
    }
}

/// Every other failed envelope stays at status 0 with its own type and
/// code, and classifies as a network error: a generic invalid request, a
/// server error, an envelope with no message, a message that only mentions
/// the context window, another code beside the context-window wording, and a
/// cancelled body.
#[test]
fn any_other_failed_or_cancelled_body_stays_at_status_zero() {
    let rows = [
        (
            "generic invalid request",
            "failed",
            json!({"type": "invalid_request_error", "code": "invalid_value",
                   "message": "Unsupported value: 'minimal'"}),
            Some("invalid_value"),
        ),
        (
            "server error",
            "failed",
            json!({"code": "server_error", "message": "boom"}),
            Some("server_error"),
        ),
        ("no message", "failed", json!({}), None),
        (
            "the wording not at the start",
            "failed",
            json!({"message": format!("note: {MANTLE_CONTEXT_WINDOW}")}),
            None,
        ),
        (
            "another code with the context-window wording",
            "failed",
            json!({"type": "invalid_request_error", "code": "invalid_value",
                   "message": MANTLE_CONTEXT_WINDOW}),
            Some("invalid_value"),
        ),
        (
            "cancelled",
            "cancelled",
            json!({"message": "cancelled"}),
            None,
        ),
    ];
    for (name, status, error, code) in rows {
        let err = from_body(failed_body(status, error));

        assert_eq!(status_of(&err), 0, "{name}");
        assert_eq!(class_of(&err), FailureClass::NetworkError, "{name}");
        let Error::Upstream { upstream_code, .. } = &err else {
            unreachable!()
        };
        assert_eq!(upstream_code.as_deref(), code, "{name}");
    }
}

/// A status-0 usage-limit failure keeps its reset hint and its type, so
/// the breaker still parks the account until the reset.
#[test]
fn a_usage_limit_failure_keeps_its_reset_hint_at_status_zero() {
    let err = from_body(failed_body(
        "failed",
        json!({"type": "usage_limit_reached", "message": "cap reached",
               "resets_in_seconds": 1800}),
    ));

    let Error::Upstream {
        status,
        retry_after,
        upstream_type,
        ..
    } = &err
    else {
        panic!("expected Upstream, got {err:?}")
    };
    assert_eq!(*status, 0);
    assert_eq!(*retry_after, Some(std::time::Duration::from_mins(30)));
    assert_eq!(upstream_type.as_deref(), Some("usage_limit_reached"));
}

fn event(kind: &str, response: Option<Value>) -> ResponsesStreamEvent {
    let mut v = json!({"type": kind});
    if let Some(response) = response {
        v["response"] = response;
    }
    serde_json::from_value(v).expect("event parses")
}

/// The stream state machine builds the same error for a failed or
/// cancelled event carrying the envelope, and a bare event with no
/// response stays a status-0 network error.
#[test]
fn the_stream_state_machine_classifies_failed_and_cancelled_events() {
    let window = || {
        Some(failed_body(
            "failed",
            json!({"message": MANTLE_CONTEXT_WINDOW}),
        ))
    };
    let rows = [
        ("failed, context window", "response.failed", window(), 400),
        (
            "cancelled, context window",
            "response.cancelled",
            Some(failed_body(
                "cancelled",
                json!({"message": MANTLE_CONTEXT_WINDOW}),
            )),
            400,
        ),
        ("bare failed", "response.failed", None, 0),
        ("bare cancelled", "response.cancelled", None, 0),
    ];
    for (name, kind, response, status) in rows {
        let mut state = ResponsesStreamState::default();

        let err = state
            .parse_event(PROVIDER_ID, event(kind, response))
            .expect_err(name);

        assert_eq!(status_of(&err), status, "{name}");
        let class = if status == 400 {
            FailureClass::ContextWindow
        } else {
            FailureClass::NetworkError
        };
        assert_eq!(class_of(&err), class, "{name}");
    }
}

fn provider_for(base_url: &str) -> OpenAiResponsesProvider {
    provider_with_scratch_jar(OpenAiResponsesConfig {
        id: PROVIDER_ID.into(),
        auth: Arc::new(StaticToken::new("test-jwt")) as Arc<dyn TokenSource>,
        account_id: None,
        base_url: base_url.to_string(),
        auth_kind: AuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        session_id: None,
        installation_id: None,
        client_identity: false,
        persist_cookie_jar: false,
        #[cfg(feature = "bedrock")]
        mantle: None,
    })
}

fn req() -> ChatRequest {
    ChatRequest {
        model: "gpt-test".into(),
        messages: vec![routectl_core::Message {
            refusal: None,
            role: routectl_core::Role::User,
            content: routectl_core::MessageContent::Text("ping".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

async fn serve_events(events: &[Value]) -> (MockServer, OpenAiResponsesProvider) {
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    let provider = provider_for(&server.uri());
    (server, provider)
}

fn terminal(kind: &str, status: &str, error: Value) -> Value {
    json!({"type": kind, "response": failed_body(status, error)})
}

/// The error each wire path returns for one terminal event: `complete()`
/// draining the stream, and the last item `stream()` yields after the
/// turn opened.
async fn errors_on_both_paths(terminal_event: Value) -> [Error; 2] {
    let created = json!({"type": "response.created", "response": {"id": "r", "model": "m"}});
    let (_server, provider) = serve_events(&[created.clone(), terminal_event.clone()]).await;
    let completed = provider.complete(req()).await.expect_err("complete fails");

    let (_server, provider) = serve_events(&[created, terminal_event]).await;
    let mut stream = provider.stream(req()).await.expect("stream opens");
    let mut last = None;
    while let Some(item) = stream.next().await {
        last = Some(item);
    }
    let streamed = last
        .expect("the stream yielded items")
        .expect_err("the stream ends in an error");
    [completed, streamed]
}

/// The captured Mantle event over the wire: both `complete()` and
/// `stream()` return a 400 the core classifier reads as `ContextWindow`.
#[tokio::test]
async fn the_captured_failed_event_is_a_context_window_400_on_both_paths() {
    let captured = terminal(
        "response.failed",
        "failed",
        json!({"message": MANTLE_CONTEXT_WINDOW}),
    );

    for (path, err) in ["complete", "stream"]
        .into_iter()
        .zip(errors_on_both_paths(captured).await)
    {
        assert_eq!(status_of(&err), 400, "{path}");
        assert_eq!(class_of(&err), FailureClass::ContextWindow, "{path}");
    }
}

/// Controls over the wire: an unrecognized failed event and a cancelled
/// event stay status-0 network errors on both paths.
#[tokio::test]
async fn other_failed_and_cancelled_events_stay_network_errors_on_both_paths() {
    let rows = [
        terminal(
            "response.failed",
            "failed",
            json!({"code": "server_error", "message": "boom"}),
        ),
        terminal("response.cancelled", "cancelled", json!({})),
    ];
    for terminal_event in rows {
        let name = terminal_event["type"].as_str().unwrap_or("?").to_string();
        for (path, err) in ["complete", "stream"]
            .into_iter()
            .zip(errors_on_both_paths(terminal_event).await)
        {
            assert_eq!(status_of(&err), 0, "{name} {path}");
            assert_eq!(class_of(&err), FailureClass::NetworkError, "{name} {path}");
        }
    }
}

// --- the bare `error` event ----------------------------------------------------

/// How the served body goes on after its last event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum After {
    Close,
    Done,
    /// A `data:` line that is not JSON.
    Garbage,
    /// The connection drops inside the announced body.
    Drop,
}

const DETAIL: &str = "slow down please";

fn created() -> Value {
    json!({"type": "response.created", "response": {"id": "r", "model": "m"}})
}

fn completed() -> Value {
    json!({"type": "response.completed", "response": {
        "id": "r", "status": "completed", "model": "m",
        "output": [{"type": "message", "id": "m1", "role": "assistant",
                    "content": [{"type": "output_text", "text": "hi"}]}]}})
}

fn failed_with(error: Value) -> Value {
    terminal("response.failed", "failed", error)
}

fn flat_error(code: &str) -> Value {
    json!({"type": "error", "code": code, "message": DETAIL, "param": null, "sequence_number": 1})
}

fn nested_error(error: Value) -> Value {
    json!({"type": "error", "error": error})
}

/// A loopback upstream that answers every request with `events` and `after`,
/// closing the connection each time.
async fn serve_ending(events: &[Value], after: After) -> OpenAiResponsesProvider {
    let mut body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    match after {
        After::Close | After::Drop => {}
        After::Done => body.push_str("data: [DONE]\n\n"),
        After::Garbage => body.push_str("data: {not json\n\n"),
    }
    let announced = body.len() + if after == After::Drop { 64 } else { 0 };
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
         content-length: {announced}\r\nconnection: close\r\n\r\n{body}"
    );
    provider_for(&serve_raw(reply).await)
}

/// The base URL of a loopback upstream that answers every request with the
/// bytes of `reply` and closes the connection.
pub(super) async fn serve_raw(reply: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buf = [0_u8; 4096];
            while !request.ends_with(b"}") {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = socket.write_all(reply.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    base
}

/// What an error tells the router and the client, and how many missing
/// terminals its stream counted.
#[derive(Debug, PartialEq)]
struct Ended {
    class: FailureClass,
    status: Option<u16>,
    body: String,
    upstream_type: Option<String>,
    code: Option<String>,
    retry_after: Option<std::time::Duration>,
    missing_terminals: u64,
}

impl Ended {
    fn of(err: &Error, missing_terminals: u64) -> Self {
        let class = class_of(err);
        match err {
            Error::Upstream {
                status,
                body,
                upstream_type,
                upstream_code,
                retry_after,
                ..
            } => Self {
                class,
                status: Some(*status),
                body: body.clone(),
                upstream_type: upstream_type.as_deref().map(str::to_owned),
                code: upstream_code.as_deref().map(str::to_owned),
                retry_after: *retry_after,
                missing_terminals,
            },
            other => Self {
                class,
                status: None,
                body: other.to_string(),
                upstream_type: None,
                code: None,
                retry_after: None,
                missing_terminals,
            },
        }
    }
}

/// How `complete()` and `stream()` each end on `events` and `after`: `None`
/// for a reply without an error. A stream yields at most one error, last.
async fn endings(events: &[Value], after: After) -> [Option<Ended>; 2] {
    let provider = serve_ending(events, after).await;
    let counted = || {
        let slot = routectl_core::RequestObservation::new();
        let mut req = req();
        req.routectl_internal.observation = Some(slot.clone());
        (slot, req)
    };

    let (slot, request) = counted();
    let whole = provider.complete(request).await.err();
    let whole = whole.map(|e| Ended::of(&e, slot.snapshot().missing_terminals));

    let (slot, request) = counted();
    let stream = provider.stream(request).await.expect("stream opens");
    let mut items: Vec<_> = stream.collect().await;
    let last = items.pop().expect("the stream yielded items");
    assert!(
        items.iter().all(Result::is_ok),
        "one error, last: {items:?}"
    );
    let streamed = last
        .err()
        .map(|e| Ended::of(&e, slot.snapshot().missing_terminals));
    [whole, streamed]
}

/// A stream whose last word is an `error` event with a code ends exactly as
/// one that ends in `response.failed` with the same error: same status,
/// class, tokens, reset hint, body, and no missing terminal counted. That
/// holds for both spellings of the event, however the transport then ends.
#[tokio::test]
async fn an_error_event_with_a_code_ends_the_stream_as_response_failed_does() {
    let flat = |code: &str| (flat_error(code), json!({"code": code, "message": DETAIL}));
    let nested = |error: Value| (nested_error(error.clone()), error);
    let rows = [
        ("flat rate limit", flat("rate_limit_exceeded")),
        ("flat quota", flat("insufficient_quota")),
        ("flat context window", flat("context_length_exceeded")),
        ("flat server error", flat("server_error")),
        ("flat unknown code", flat("vendor_specific_code")),
        (
            "nested rate limit",
            nested(json!({"type": "requests", "code": "rate_limit_exceeded",
                          "message": DETAIL})),
        ),
        (
            "nested context window",
            nested(
                json!({"type": "invalid_request_error", "code": "context_length_exceeded",
                          "message": DETAIL}),
            ),
        ),
        (
            "nested usage limit with a reset",
            nested(
                json!({"type": "usage_limit_reached", "code": "usage_limit_reached",
                          "message": DETAIL, "resets_in_seconds": 1800}),
            ),
        ),
        (
            "nested, no message",
            nested(json!({"code": "server_error"})),
        ),
    ];
    for (row, (event, error)) in rows {
        // Arrange
        let code = error["code"].as_str().map(str::to_owned);
        let failed = endings(&[created(), failed_with(error)], After::Close).await;
        let premise = failed[0].as_ref().expect("response.failed is an error");
        assert_eq!(premise.code, code, "{row}: premise");
        assert_eq!(premise.missing_terminals, 0, "{row}: premise");

        for after in [After::Close, After::Done, After::Garbage, After::Drop] {
            // Act
            let got = endings(&[created(), event.clone()], after).await;

            // Assert
            assert_eq!(got, failed, "{row}, {after:?}");
        }
    }
}

/// An `error` event without a non-empty string code, and a line with an
/// `error` member but no `type`, leave the ending what it is without them: a
/// cut stream, counted once.
#[tokio::test]
async fn an_error_event_without_a_usable_code_leaves_the_ending_unchanged() {
    let cut = endings(&[created()], After::Close).await;
    for ended in &cut {
        let ended = ended.as_ref().expect("a cut stream is an error");
        assert_eq!((ended.missing_terminals, &ended.code), (1, &None));
    }
    let rows = [
        ("no code", json!({"type": "error", "message": DETAIL})),
        (
            "null code",
            json!({"type": "error", "code": null, "message": DETAIL}),
        ),
        ("empty code", flat_error("")),
        (
            "numeric code",
            json!({"type": "error", "code": 429, "message": DETAIL}),
        ),
        (
            "nested, no code",
            nested_error(json!({"type": "server_error", "message": DETAIL})),
        ),
        (
            "nested, empty code",
            nested_error(json!({"code": "", "message": DETAIL})),
        ),
        (
            "nested, numeric code",
            nested_error(json!({"code": 429, "message": DETAIL})),
        ),
        (
            "error is a string",
            json!({"type": "error", "error": "rate_limit_exceeded"}),
        ),
        (
            "no type",
            json!({"error": {"code": "rate_limit_exceeded", "message": DETAIL}}),
        ),
    ];
    for (row, event) in rows {
        // Act
        let got = endings(&[created(), event], After::Close).await;

        // Assert
        assert_eq!(got, cut, "{row}");
    }
}

/// The first `error` event with a code is the one kept; one without a code
/// neither takes its place nor stands in its way.
#[tokio::test]
async fn the_first_error_event_with_a_code_is_kept() {
    let codeless = json!({"type": "error", "message": "no code"});
    let events = [
        created(),
        codeless.clone(),
        flat_error("rate_limit_exceeded"),
        flat_error("server_error"),
        codeless,
    ];

    for ended in endings(&events, After::Close).await {
        let code = ended.expect("the stream failed").code;
        assert_eq!(code.as_deref(), Some("rate_limit_exceeded"));
    }
}

/// A stream that has a terminal event ends as that event says, whichever
/// side of it an `error` event is on: `response.failed` keeps its own code
/// and reset hint, and a completed reply stays a reply.
#[tokio::test]
async fn a_terminal_event_wins_over_an_error_event_in_either_order() {
    let usage_limit = || {
        failed_with(
            json!({"type": "usage_limit_reached", "message": "cap", "resets_in_seconds": 1800}),
        )
    };
    let error = || flat_error("server_error");
    for (row, terminal_event) in [
        ("failed", usage_limit()),
        ("completed", completed()),
        (
            "cancelled",
            terminal("response.cancelled", "cancelled", json!({})),
        ),
    ] {
        // Arrange
        let alone = endings(&[created(), terminal_event.clone()], After::Close).await;
        assert_eq!(alone[1].is_none(), row == "completed", "{row}: premise");

        for events in [
            [created(), error(), terminal_event.clone()],
            [created(), terminal_event.clone(), error()],
        ] {
            // Act
            let got = endings(&events, After::Close).await;

            // Assert
            assert_eq!(got, alone, "{row}: {events:?}");
        }
    }
}

/// A connection lost after `response.completed` is reported as it is without
/// an `error` event: the error does not outlive the terminal event.
#[tokio::test]
async fn a_connection_lost_after_the_terminal_event_is_not_the_error_events_code() {
    let alone = endings(&[created(), completed()], After::Drop).await;
    let lost = alone[1].as_ref().expect("the lost connection is an error");
    assert_eq!(lost.code, None, "premise");

    for events in [
        [created(), flat_error("server_error"), completed()],
        [created(), completed(), flat_error("server_error")],
    ] {
        assert_eq!(endings(&events, After::Drop).await, alone, "{events:?}");
    }
}

/// When the upstream's own code replaces a transport or decode error, that
/// error is still logged, once; the upstream's message is not.
#[tokio::test]
async fn a_transport_error_replaced_by_the_upstream_code_is_still_logged() {
    let events = [created(), flat_error("rate_limit_exceeded")];
    for (after, expected) in [(After::Close, 0), (After::Garbage, 1), (After::Drop, 1)] {
        let provider = serve_ending(&events, after).await;
        for path in ["complete", "stream"] {
            // Act
            let ((), logged) = routectl_testkit::with_capture(async {
                if path == "complete" {
                    provider.complete(req()).await.expect_err("fails");
                } else {
                    let stream = provider.stream(req()).await.expect("stream opens");
                    let _: Vec<_> = stream.collect().await;
                }
            })
            .await;

            // Assert
            let replaced: Vec<_> = logged
                .iter()
                .filter(|e| {
                    e.level == tracing::Level::WARN && e.message.contains("broke off after")
                })
                .collect();
            assert_eq!(replaced.len(), expected, "{after:?} {path}: {logged:?}");
            assert!(
                !logged
                    .iter()
                    .any(|e| e.message.contains("skipping unknown")),
                "{after:?} {path}: the event is used, not skipped"
            );
            for event in replaced {
                let detail = event.field("error").expect("the replaced error");
                assert!(!detail.is_empty(), "{after:?} {path}");
            }
            assert!(
                logged
                    .iter()
                    .filter(|e| e.level <= tracing::Level::INFO)
                    .all(|e| !format!("{e:?}").contains(DETAIL)),
                "{after:?} {path}: {logged:?}"
            );
        }
    }
}
