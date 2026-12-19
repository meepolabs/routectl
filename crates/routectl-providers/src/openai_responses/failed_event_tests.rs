//! A `response.failed` / `response.cancelled` terminal event becomes an
//! upstream error on every path that reads one: the stream state machine,
//! `complete()` draining the stream, and `stream()`. A context-window
//! refusal is rebuilt as the 400 the core classifier reads as
//! `ContextWindow`; every other failed event stays at status 0, which it
//! reads as a network error.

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
