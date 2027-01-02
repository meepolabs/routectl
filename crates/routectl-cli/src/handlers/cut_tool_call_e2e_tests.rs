//! What each client format and the usage row hold when a Chat upstream ends
//! its stream while a tool call is open: a real egress over a loopback mock,
//! through the real `ingress_handle` to client bytes and a persisted ledger.

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, open};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::ingress_handle;
use super::stream_refusal_settle_tests::{
    Lane, NICKNAME, build_router, compat_frame, config, data_lines, headers,
};
use crate::handlers::reply_content_e2e_tests::request;
use crate::handlers::stream_tool_identity_tests::{fold_served_sse, mock_upstream, sse_template};
use crate::handlers::zero_detection_tests::{Ingress, event_payloads};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];
const DONE: &str = "data: [DONE]\n\n";
const CUT: &str = "{\"city\":\"Os";
const WHOLE: &str = "{\"city\":\"Oslo\"}";

/// The columns of the usage row that say how the reply ended.
#[derive(Debug, PartialEq, Eq)]
struct Row {
    outcome: String,
    http_status: Option<i64>,
    error_class: Option<String>,
    stream_stage: Option<String>,
    finish_reason: Option<String>,
    missing_terminals: Option<i64>,
}

/// An upstream stream of text and one call holding `arguments`, with no
/// finish reason, then the raw `ending`.
fn open_call_stream(arguments: &str, ending: &str) -> String {
    let frames = [
        json!({"role": "assistant", "content": "looking"}),
        json!({"tool_calls": [{"index": 0, "id": "call_a", "type": "function",
                               "function": {"name": "weather", "arguments": ""}}]}),
        json!({"tool_calls": [{"index": 0, "function": {"arguments": arguments}}]}),
    ]
    .map(|delta| compat_frame(&delta, &Value::Null));
    data_lines(&frames) + ending
}

/// What `client` receives of `wire`, and the usage row it leaves.
async fn exchange(client: Ingress, wire: String) -> (Vec<u8>, Row) {
    let tmp = TempDir::new().expect("tempdir");
    let upstream = mock_upstream(sse_template(wire)).await;
    let router = build_router(config(Lane::ChatOverCompat, &upstream.uri()), tmp.path()).await;
    let ledger = tmp.path().join("usage.db");
    let (handle, writer) = start_writer(ledger.clone(), CHANNEL_CAPACITY, 0);
    let state =
        AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle.clone());
    let mut body = request(client, true);
    body["model"] = json!(NICKNAME);
    let body = Ok(Bytes::from(body.to_string()));
    let id = Some(RequestId("cut-call".into()));
    let resp = match client {
        Ingress::Anthropic => ingress_handle(state, headers(), id, body, AnthropicIngress).await,
        Ingress::Chat => ingress_handle(state, headers(), id, body, OpenAiIngress).await,
        Ingress::Responses => ingress_handle(state, headers(), id, body, ResponsesIngress).await,
    };
    assert_eq!(resp.status(), 200, "{client:?}");
    let received = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let row = open(&ledger)
        .expect("open ledger")
        .conn()
        .query_row(
            "SELECT outcome, http_status, error_class, json_extract(extra, '$.stream_stage'), finish_reason, \
             missing_terminals FROM requests",
            [],
            |row| {
                Ok(Row {
                    outcome: row.get(0)?,
                    http_status: row.get(1)?,
                    error_class: row.get(2)?,
                    stream_stage: row.get(3)?,
                    finish_reason: row.get(4)?,
                    missing_terminals: row.get(5)?,
                })
            },
        )
        .expect("one row");
    (received.to_vec(), row)
}

/// How a client reads the end of its stream: the number of clean finishes it
/// was sent, and whether the last payload is its format's error.
fn ending(client: Ingress, received: &[u8]) -> (usize, bool) {
    let events = event_payloads(received);
    let last = events.last().expect("events");
    let of = |kind: &str| events.iter().filter(|event| event["type"] == kind).count();
    match client {
        Ingress::Anthropic => (
            of("message_delta") + of("message_stop"),
            last["type"] == "error" && last["error"]["message"].is_string(),
        ),
        Ingress::Chat => (
            events
                .iter()
                .filter(|event| event["choices"][0]["finish_reason"].is_string())
                .count(),
            last["error"]["message"].is_string(),
        ),
        Ingress::Responses => (
            of("response.completed") + of("response.incomplete"),
            last["type"] == "response.failed" && last["response"]["error"]["message"].is_string(),
        ),
    }
}

#[tokio::test]
async fn a_cut_call_reaches_every_client_as_an_error_with_or_without_the_end_marker() {
    for client in CLIENTS {
        for marker in ["", DONE] {
            // Act
            let (received, row) = exchange(client, open_call_stream(CUT, marker)).await;

            // Assert
            let text = String::from_utf8_lossy(&received);
            assert_eq!(
                ending(client, &received),
                (0, true),
                "{client:?} {marker:?}: {text}"
            );
            assert!(text.contains("looking"), "{client:?} {marker:?}: {text}");
            if client == Ingress::Chat {
                assert_eq!(fold_served_sse(&text).call(0, 0).arguments, CUT);
            } else {
                // These renderers hold a call until the reply finishes.
                assert!(!text.contains("call_a"), "{client:?} {marker:?}: {text}");
            }
            assert_eq!(
                row,
                Row {
                    outcome: "upstream_error".into(),
                    http_status: Some(200),
                    error_class: Some("streaming".into()),
                    stream_stage: Some("mid_stream".into()),
                    finish_reason: None,
                    missing_terminals: Some(0),
                },
                "{client:?} {marker:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_whole_call_before_the_end_marker_reaches_every_client_as_a_clean_reply() {
    for client in CLIENTS {
        let (received, row) = exchange(client, open_call_stream(WHOLE, DONE)).await;

        let text = String::from_utf8_lossy(&received);
        assert!(text.contains("call_a"), "{client:?}: {text}");
        assert!(!text.contains("\"error\":{"), "{client:?}: {text}");
        let closes = match client {
            Ingress::Anthropic => "event: message_stop",
            Ingress::Chat => "data: [DONE]",
            Ingress::Responses => "event: response.completed",
        };
        assert!(text.contains(closes), "{client:?}: {text}");
        assert_eq!(
            (row.outcome.as_str(), row.error_class, row.missing_terminals),
            ("ok", None, Some(0)),
            "{client:?}"
        );
    }
}

/// One tool-call delta naming its call by `index`, by `id`, or by both.
fn call_delta(index: Option<u32>, id: Option<&str>, arguments: &str) -> Value {
    let mut call = json!({"function": {"arguments": arguments}});
    if let Some(index) = index {
        call["index"] = json!(index);
    }
    if let Some(id) = id {
        call["id"] = json!(id);
        call["type"] = json!("function");
        call["function"]["name"] = json!("weather");
    }
    compat_frame(&json!({"tool_calls": [call]}), &Value::Null)
}

/// The arguments of each call a Messages or Responses client received.
fn received_arguments(client: Ingress, received: &[u8]) -> Vec<String> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    event_payloads(received)
        .iter()
        .filter_map(|event| match client {
            Ingress::Anthropic => text(&event["delta"]["partial_json"]),
            _ if event["type"] == "response.output_item.done" => text(&event["item"]["arguments"]),
            _ => None,
        })
        .collect()
}

/// A call is whole or cut as the Messages and Responses clients receive it:
/// both read a delta without an index as index 0. A Chat client is refused a
/// named call that has no index, however the stream ends.
#[tokio::test]
async fn deltas_that_mix_index_and_id_end_as_the_call_the_client_receives() {
    let (head, tail) = ("{\"city\":", "\"Oslo\"}");
    let (first, second) = ("{\"x\":1}", "{\"y\":2}");
    let (a, b) = (Some("call_a"), Some("call_b"));
    let two_without_index = vec![call_delta(None, a, first), call_delta(None, b, second)];
    let id_then_index_0 = vec![call_delta(None, a, head), call_delta(Some(0), None, tail)];
    // (row, deltas, finish reason, the arguments of each call received, or
    // none for an error; whether a Chat client gets a clean reply)
    let rows = [
        (
            "two indexed calls",
            vec![
                call_delta(Some(0), a, first),
                call_delta(Some(1), b, second),
            ],
            None,
            Some(vec![first, second]),
            true,
        ),
        (
            "index and id, then the id",
            vec![call_delta(Some(0), a, head), call_delta(None, a, tail)],
            None,
            None,
            false,
        ),
        (
            "the id, then index and id",
            vec![call_delta(None, a, head), call_delta(Some(0), a, tail)],
            None,
            None,
            false,
        ),
        (
            "the id, then index 0",
            id_then_index_0.clone(),
            None,
            Some(vec![WHOLE]),
            false,
        ),
        (
            "the id, then index 0, finished",
            id_then_index_0,
            Some("tool_calls"),
            Some(vec![WHOLE]),
            false,
        ),
        (
            "the id, then index 1",
            vec![call_delta(None, a, head), call_delta(Some(1), None, tail)],
            None,
            None,
            false,
        ),
        (
            "the id twice",
            vec![call_delta(None, a, head), call_delta(None, a, tail)],
            None,
            Some(vec![WHOLE]),
            false,
        ),
        (
            "two whole calls without an index",
            two_without_index.clone(),
            None,
            None,
            false,
        ),
        (
            "two whole calls without an index, finished",
            two_without_index,
            Some("tool_calls"),
            Some(vec!["{\"x\":1}{\"y\":2}"]),
            false,
        ),
    ];
    for (name, mut frames, finish, calls, chat_is_clean) in rows {
        if let Some(reason) = finish {
            frames.push(compat_frame(&json!({}), &json!(reason)));
        }
        for client in CLIENTS {
            // Act
            let (received, row) = exchange(client, data_lines(&frames) + DONE).await;

            // Assert
            let is_clean = if client == Ingress::Chat {
                chat_is_clean
            } else {
                calls.is_some()
            };
            let text = String::from_utf8_lossy(&received);
            assert_eq!(
                ending(client, &received).1,
                !is_clean,
                "{name} {client:?}: {text}"
            );
            let outcome = if is_clean { "ok" } else { "upstream_error" };
            assert_eq!(row.outcome, outcome, "{name} {client:?}");
            if client != Ingress::Chat {
                assert_eq!(
                    received_arguments(client, &received),
                    calls.clone().unwrap_or_default(),
                    "{name} {client:?}: {text}"
                );
            }
        }
    }
}
