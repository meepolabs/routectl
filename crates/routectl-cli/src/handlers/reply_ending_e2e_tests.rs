//! How a reply that was cut, filtered or refused ends for each client, whole
//! and streamed, from every provider format that can end one so. Every
//! request runs through the real `ingress_handle`. Upstreams are loopback
//! mocks; no test leaves the host.

use routectl_router::ProviderEntry;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::paused_reply_e2e_tests::{ended, ending};
use super::reply_content_e2e_tests::{
    PARIS, TEXT, chat_chunk, chat_reply, chat_whole, message_item, messages_body, messages_frames,
    messages_reply, received, request, tool_use_blocks,
};
use super::reply_lane_content_e2e_tests::{MessagesLane, message_events, responses_upstream};
use super::zero_detection_tests::{
    Case, Ingress, UPSTREAM, case, chat_provider, event_payloads, responses_provider, sse,
    sse_response,
};

const LENGTH: &str = "max_output_tokens";
const FILTER: &str = "content_filter";

/// The provider formats Claude is not served by.
const OTHER_LANES: [&str; 3] = ["chat", "responses", "gemini"];

fn gemini_provider(base: &str) -> ProviderEntry {
    ProviderEntry::gemini(crate::test_secret::file_ref("k")).with_base_url(base)
}

/// `client` asking `lane`, whose upstream answers a text ended by `stop`, the
/// value its own format gives.
fn answered(lane: &str, client: Ingress, streamed: bool, stop: &str) -> Case {
    if !OTHER_LANES.contains(&lane) {
        return ended(lane, client, streamed, stop);
    }
    let (upstream, provider): (_, fn(&str) -> ProviderEntry) = match lane {
        "chat" => (chat_upstream(streamed, stop), chat_provider),
        "responses" => (responses_ending(stop), responses_provider),
        _ => {
            let parts = json!([{"text": TEXT}]);
            let candidate = json!({"content": {"role": "model", "parts": parts},
                                   "finishReason": stop, "index": 0});
            (
                gemini_upstream(streamed, &json!({"candidates": [candidate]})),
                gemini_provider,
            )
        }
    };
    case(lane, client, request(client, streamed), upstream, provider)
}

fn chat_upstream(streamed: bool, stop: &str) -> ResponseTemplate {
    let message = json!({"role": "assistant", "content": TEXT});
    if !streamed {
        return chat_whole(message, stop);
    }
    let frames = [
        chat_chunk(message, None),
        chat_chunk(json!({}), Some(stop)),
        usage_chunk(),
    ];
    sse_response(sse(&frames, true))
}

/// The chunk that carries a Chat stream's usage apart from its finish.
fn usage_chunk() -> (Option<&'static str>, Value) {
    let mut chunk = chat_chunk(json!({}), None);
    chunk.1["choices"] = json!([]);
    chunk.1["usage"] = json!({"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4});
    chunk
}

/// A Responses upstream answers every request with a stream. `stop` is
/// `completed`, or the reason the reply is incomplete.
fn responses_ending(stop: &str) -> ResponseTemplate {
    let mut item = message_item();
    item["id"] = json!("msg_1");
    let (kind, ending) = if stop == "completed" {
        (
            "response.completed",
            json!({"status": stop, "output": [item]}),
        )
    } else {
        let details = json!({"reason": stop});
        (
            "response.incomplete",
            json!({"status": "incomplete", "incomplete_details": details, "output": [item]}),
        )
    };
    responses_upstream(message_events(0), kind, ending)
}

/// `reply` with the usage Gemini gives, whole or as one stream event.
fn gemini_upstream(streamed: bool, reply: &Value) -> ResponseTemplate {
    let mut reply = reply.clone();
    reply["responseId"] = json!("g1");
    reply["modelVersion"] = json!(UPSTREAM);
    reply["usageMetadata"] =
        json!({"promptTokenCount": 3, "candidatesTokenCount": 1, "totalTokenCount": 4});
    if streamed {
        return sse_response(sse(&[(None, reply)], false));
    }
    ResponseTemplate::new(200).set_body_json(reply)
}

/// Asserts that a Responses client reads a reply that ended for `reason`, by
/// the status, the details and the name of a stream's one terminal event, or
/// a finished one when there is no reason. Returns the response.
fn assert_ending(client: &[u8], streamed: bool, reason: Option<&str>, context: &str) -> Value {
    let (event, response) = ending(client, streamed);
    let status = if reason.is_some() {
        "incomplete"
    } else {
        "completed"
    };
    let details = reason.map(|reason| json!({"reason": reason}));
    assert_eq!(response["status"], status, "{context}");
    assert_eq!(
        response.get("incomplete_details"),
        details.as_ref(),
        "{context}"
    );
    if streamed {
        assert_eq!(event, format!("response.{status}"), "{context}");
        let terminals = event_payloads(client)
            .iter()
            .filter(|event| {
                ["response.completed", "response.incomplete"]
                    .contains(&event["type"].as_str().unwrap_or_default())
            })
            .count();
        assert_eq!(terminals, 1, "{context}");
    }
    response
}

/// A Responses client is told that a cut or filtered reply is not finished,
/// and why, and that any other reply is.
#[tokio::test]
async fn a_responses_client_reads_how_a_reply_ended_from_every_provider_format() {
    // (lane, what the upstream ends with, the reason the client reads)
    let rows = [
        ("direct", "max_tokens", Some(LENGTH)),
        ("direct", "model_context_window_exceeded", Some(LENGTH)),
        ("direct", "end_turn", None),
        ("direct", "some_future_reason", None),
        ("mantle", "max_tokens", Some(LENGTH)),
        ("mantle", "model_context_window_exceeded", Some(LENGTH)),
        ("mantle", "end_turn", None),
        ("invoke", "max_tokens", Some(LENGTH)),
        ("invoke", "model_context_window_exceeded", Some(LENGTH)),
        ("invoke", "end_turn", None),
        ("converse", "max_tokens", Some(LENGTH)),
        ("converse", "model_context_window_exceeded", Some(LENGTH)),
        ("converse", "guardrail_intervened", Some(FILTER)),
        ("converse", "content_filtered", Some(FILTER)),
        ("converse", "end_turn", None),
        ("chat", "length", Some(LENGTH)),
        ("chat", "content_filter", Some(FILTER)),
        ("chat", "stop", None),
        ("responses", "max_output_tokens", Some(LENGTH)),
        ("responses", "content_filter", Some(FILTER)),
        ("responses", "completed", None),
        ("gemini", "MAX_TOKENS", Some(LENGTH)),
        ("gemini", "SAFETY", Some(FILTER)),
        ("gemini", "STOP", None),
    ];
    for (lane, stop, reason) in rows {
        for streamed in [false, true] {
            // Act
            let probe = answered(lane, Ingress::Responses, streamed, stop);
            let client = received(&probe).await;

            // Assert
            let context = format!("{lane}, {stop}, streamed={streamed}");
            let response = assert_ending(&client, streamed, reason, &context);
            assert_eq!(response["output"][0]["type"], "message", "{context}");
            assert!(response["usage"]["output_tokens"].is_u64(), "{context}");
        }
    }
}

/// A reply Claude refused is not finished for a Responses client, which reads
/// a reason apart from a filtered reply's and still gets the text.
#[tokio::test]
async fn a_responses_client_reads_a_claude_refusal_as_incomplete() {
    for lane in ["direct", "login", "mantle", "invoke", "converse"] {
        for streamed in [false, true] {
            // Act
            let probe = answered(lane, Ingress::Responses, streamed, "refusal");
            let client = received(&probe).await;

            // Assert
            let context = format!("{lane}, streamed={streamed}");
            let response = assert_ending(&client, streamed, Some("refusal"), &context);
            let text = &response["output"][0]["content"][0]["text"];
            assert_eq!(text, "Looking.", "{context}");
        }
    }
}

/// What a cut reply does hold still reaches a Responses client: its calls and
/// its usage.
#[tokio::test]
async fn a_cut_reply_keeps_its_calls_and_its_usage() {
    let blocks = [tool_use_blocks()[0].clone()];
    let stop = || ("max_tokens", Value::Null);
    let (whole_call, call_frames) = (
        messages_body(&blocks, stop()),
        messages_frames(&blocks, stop()),
    );
    for streamed in [false, true] {
        // (row, probe, reason, items, input and output tokens)
        let call = json!([["function_call", PARIS]]);
        let rows = [
            (
                "a Claude call at the limit",
                MessagesLane::AnthropicApi.answering(
                    Ingress::Responses,
                    streamed,
                    &whole_call,
                    &call_frames,
                ),
                LENGTH,
                call.clone(),
                [3, 9],
            ),
            (
                "a Chat call at the limit, usage in a chunk of its own",
                chat_call_at_the_limit(streamed),
                LENGTH,
                call,
                [3, 1],
            ),
        ];
        for (row, probe, reason, items, [input, output]) in rows {
            // Act
            let client = received(&probe).await;

            // Assert
            let context = format!("{row}, streamed={streamed}");
            let response = assert_ending(&client, streamed, Some(reason), &context);
            let held: Vec<Value> = response["output"]
                .as_array()
                .expect("output")
                .iter()
                .map(|item| json!([item["type"], item["arguments"]]))
                .collect();
            assert_eq!(json!(held), items, "{context}");
            let usage = &response["usage"];
            assert_eq!(
                (&usage["input_tokens"], &usage["output_tokens"]),
                (&json!(input), &json!(output)),
                "{context}"
            );
        }
    }
}

/// A prompt that was blocked has no items, and is not a finished reply. Whole
/// only: a stream that closes with no content is an error for every client.
#[tokio::test]
async fn a_whole_reply_without_content_reads_as_filtered() {
    // Arrange
    let blocked = json!({"promptFeedback": {"blockReason": "SAFETY"}});
    let probe = case(
        "gemini",
        Ingress::Responses,
        request(Ingress::Responses, false),
        gemini_upstream(false, &blocked),
        gemini_provider,
    );

    // Act
    let client = received(&probe).await;

    // Assert
    let response = assert_ending(&client, false, Some(FILTER), "blocked prompt");
    assert_eq!(response["output"], json!([]));
}

fn chat_call_at_the_limit(streamed: bool) -> Case {
    let call = json!({"index": 0, "id": "call_a", "type": "function",
                      "function": {"name": "weather", "arguments": PARIS}});
    let message = json!({"role": "assistant", "tool_calls": [call]});
    let upstream = if streamed {
        let frames = [
            chat_chunk(message, None),
            chat_chunk(json!({}), Some("length")),
            usage_chunk(),
        ];
        sse_response(sse(&frames, true))
    } else {
        chat_whole(message, "length")
    };
    let body = request(Ingress::Responses, streamed);
    case("chat", Ingress::Responses, body, upstream, chat_provider)
}

/// A Chat client reads the nearest reason its format has, and a Messages
/// client the one Claude wrote or the nearest Claude has.
#[tokio::test]
async fn chat_and_messages_clients_read_the_ending_in_their_own_words() {
    // (lane, what the upstream ends with, Chat finish, Messages stop)
    let rows = [
        ("direct", "max_tokens", "length", "max_tokens"),
        (
            "direct",
            "model_context_window_exceeded",
            "length",
            "model_context_window_exceeded",
        ),
        ("direct", "refusal", "content_filter", "refusal"),
        (
            "converse",
            "guardrail_intervened",
            "content_filter",
            "guardrail_intervened",
        ),
        (
            "converse",
            "content_filtered",
            "content_filter",
            "content_filtered",
        ),
        ("chat", "length", "length", "max_tokens"),
        ("chat", "content_filter", "content_filter", "refusal"),
        ("gemini", "SAFETY", "content_filter", "refusal"),
    ];
    for (lane, stop, finish, stop_reason) in rows {
        for streamed in [false, true] {
            // Act
            let to_chat = received(&answered(lane, Ingress::Chat, streamed, stop)).await;
            let to_messages = received(&answered(lane, Ingress::Anthropic, streamed, stop)).await;

            // Assert
            let context = format!("{lane}, {stop}, streamed={streamed}");
            assert_eq!(chat_reply(&to_chat, streamed).finish, finish, "{context}");
            let (_, told, _) = messages_reply(&to_messages, streamed);
            assert_eq!(told, stop_reason, "{context}");
        }
    }
}
