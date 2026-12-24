//! What a Chat client that places streamed tool calls by arrival, as the
//! openai-python merge does, holds of a Responses upstream's parallel calls
//! when a later call's arguments come first. Every case runs through the
//! real `ingress_handle` to client bytes. Upstreams are loopback mocks; no
//! test leaves the host.

use serde_json::{Value, json};

use super::reply_content_e2e_tests::{
    OSLO, PARIS, chat_calls, chat_reply, function_call_items, named_sse, received, request,
};
use super::reply_lane_content_e2e_tests::{item_added, item_done};
use super::stream_tool_identity_tests::{assert_identity_once_per_slot, fold_served_sse};
use super::zero_detection_tests::{
    Case, Ingress, UPSTREAM, case, event_payloads, responses_provider,
};

/// A Chat client asking a Responses upstream that opens both calls, sends
/// `events`, then ends with `terminal`, or is cut when there is none.
fn two_open_calls(events: Vec<Value>, terminal: Option<(&str, Value)>) -> Case {
    let response = |status: &str| {
        json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
               "model": UPSTREAM, "status": status, "output": [],
               "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}})
    };
    let mut frames = vec![json!({"type": "response.created", "response": response("in_progress")})];
    for (index, mut item) in function_call_items().into_iter().enumerate() {
        item["arguments"] = json!("");
        frames.push(item_added(index, item));
    }
    frames.extend(events);
    if let Some((status, members)) = terminal {
        let mut body = response(status);
        for (name, value) in members.as_object().expect("members") {
            body[name] = value.clone();
        }
        frames.push(json!({"type": format!("response.{status}"), "response": body}));
    }
    case(
        "later call first",
        Ingress::Chat,
        request(Ingress::Chat, true),
        named_sse(&frames),
        responses_provider,
    )
}

fn arguments(index: usize, delta: &str) -> Value {
    json!({"type": "response.function_call_arguments.delta", "output_index": index,
           "delta": delta})
}

#[tokio::test]
async fn a_chat_client_placing_calls_by_arrival_rebuilds_both_calls() {
    let [paris, oslo] = function_call_items();
    let (paris_head, paris_tail) = PARIS.split_at(8);
    let (oslo_head, oslo_tail) = OSLO.split_at(8);
    let rows = [
        (
            "alternating deltas",
            vec![
                arguments(1, oslo_head),
                arguments(0, paris_head),
                arguments(1, oslo_tail),
                arguments(0, paris_tail),
                item_done(0, &paris),
                item_done(1, &oslo),
            ],
        ),
        (
            "item done events alone",
            vec![item_done(1, &oslo), item_done(0, &paris)],
        ),
    ];
    for (row, events) in rows {
        // Arrange
        let probe = two_open_calls(events, Some(("completed", json!({}))));

        // Act
        let body = received(&probe).await;

        // Assert
        let reply = chat_reply(&body, true);
        assert_eq!(
            (reply.calls, reply.finish),
            (chat_calls(), json!("tool_calls")),
            "{row}"
        );
        assert_identity_once_per_slot(&fold_served_sse(&String::from_utf8_lossy(&body)));
    }
}

/// A lower call that never gets arguments is named with empty ones, however
/// the reply ends; the later call is whole and the ending is the reply's own.
#[tokio::test]
async fn a_lower_call_without_arguments_reads_as_named_and_empty_at_every_ending() {
    let error = json!({"error": {"code": "server_error", "message": "stopped"}});
    let details = json!({"incomplete_details": {"reason": "max_output_tokens"}});
    // (row, terminal event, Chat finish reason; none is an error ending)
    let rows = [
        (
            "completed",
            Some(("completed", json!({}))),
            Some("tool_calls"),
        ),
        ("incomplete", Some(("incomplete", details)), Some("length")),
        ("failed", Some(("failed", error.clone())), None),
        ("cancelled", Some(("cancelled", error)), None),
        ("cut", None, None),
    ];
    for (row, terminal, finish) in rows {
        // Arrange
        let probe = two_open_calls(vec![arguments(1, OSLO)], terminal);

        // Act
        let body = received(&probe).await;

        // Assert
        let served = fold_served_sse(&String::from_utf8_lossy(&body));
        let wire: Vec<Value> = served.wire.iter().map(|(_, call)| call.clone()).collect();
        assert_eq!(
            json!(wire),
            json!([
                {"index": 0, "id": "call_a", "type": "function",
                 "function": {"name": "weather", "arguments": ""}},
                {"index": 1, "id": "call_b", "type": "function",
                 "function": {"name": "forecast", "arguments": OSLO}},
            ]),
            "{row}"
        );
        let events = event_payloads(&body);
        let finishes: Vec<&str> = events
            .iter()
            .filter_map(|event| event["choices"][0]["finish_reason"].as_str())
            .collect();
        assert_eq!(finishes, Vec::from_iter(finish), "{row}");
        let last = events.last().expect("events");
        assert_eq!(last["error"].is_object(), finish.is_none(), "{row}: {last}");
    }
}
