//! The next turn of a client that was shown reasoning by a Chat provider left
//! on the default `reasoning_dialect`: what goes to the same provider, and to
//! another one. Every request runs through the real `ingress_handle`.
//! Upstreams are loopback mocks; no test leaves the host.

use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use routectl_router::{HistoryReasoning, ModelEntry};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::default_dialect_reasoning_e2e_tests::{
    TYPED, answer, asked, body, default_model, reasoned, shown, user,
};
use super::ingress_handle::ingress_handle;
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{TEXT, THOUGHT, chat_whole, messages_reply};
use super::zero_detection_tests::{
    ALIAS, Ingress, anthropic_complete, case, chat_provider, event_payloads, json_headers,
    responses_stream, router_for, serve, serve_recording,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

/// What a client that was shown `reply` sends next: its whole answer back,
/// then the call's result or another question.
pub(super) fn next_history(client: Ingress, reply: &[u8], streamed: bool, calls: bool) -> Value {
    let mut turns = vec![user(client)];
    match client {
        Ingress::Anthropic => {
            let (blocks, ..) = messages_reply(reply, streamed);
            turns.push(json!({"role": "assistant", "content": blocks}));
            turns.push(if calls {
                json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_a", "content": "19 C"}]})
            } else {
                user(client)
            });
        }
        Ingress::Responses => {
            let response = if streamed {
                let events = event_payloads(reply);
                let done = events
                    .iter()
                    .find(|event| event["type"] == "response.completed");
                done.expect("completed")["response"].clone()
            } else {
                serde_json::from_slice(reply).expect("response")
            };
            turns.extend(
                response["output"]
                    .as_array()
                    .expect("output")
                    .iter()
                    .cloned(),
            );
            turns.push(if calls {
                json!({"type": "function_call_output", "call_id": "call_a", "output": "19 C"})
            } else {
                user(client)
            });
        }
        Ingress::Chat => unreachable!("a Chat client is shown nothing new"),
    }
    json!(turns)
}

/// The history a client holds after a turn on a default-dialect host.
async fn after_a_turn(client: Ingress, streamed: bool, calls: bool) -> Value {
    let upstream = reasoned(streamed, "reasoning_content", calls);
    let (_, reply) = serve(&asked(client, default_model, streamed, upstream)).await;
    assert!(
        shown(client, &reply, streamed).0[0].starts_with("reasoning:"),
        "the client was shown reasoning to send back"
    );
    next_history(client, &reply, streamed, calls)
}

/// A host that takes no reasoning member in a message and refuses the
/// request for one.
struct TakesNoReasoning;

impl Respond for TakesNoReasoning {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let sent: Value = serde_json::from_slice(&request.body).expect("JSON");
        let member = sent["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find_map(|message| {
                ["reasoning_details", "reasoning", "reasoning_content"]
                    .into_iter()
                    .find(|key| message.get(*key).is_some())
            });
        match member {
            Some(member) => ResponseTemplate::new(400).set_body_json(json!({"error": {
                "message": format!("Unknown parameter: 'messages[1].{member}'."),
                "type": "invalid_request_error", "code": "unknown_parameter"}})),
            None => chat_whole(json!({"role": "assistant", "content": "ok"}), "stop"),
        }
    }
}

/// The status of `request` on a strict host, and the bodies it received.
async fn on_a_strict_host(
    client: Ingress,
    model: fn() -> ModelEntry,
    request: &Value,
) -> (u16, Vec<Value>) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(TakesNoReasoning)
        .mount(&server)
        .await;
    let mut probe = case(
        "strict",
        client,
        request.clone(),
        ResponseTemplate::new(200),
        chat_provider,
    );
    probe.model = model;
    let router = router_for(&probe, &server.uri()).await;
    let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));
    let bytes = Ok(Bytes::from(request.to_string()));
    let answered = match client {
        Ingress::Anthropic => {
            ingress_handle(state, json_headers(), None, bytes, AnthropicIngress).await
        }
        Ingress::Chat => ingress_handle(state, json_headers(), None, bytes, OpenAiIngress).await,
        Ingress::Responses => {
            ingress_handle(state, json_headers(), None, bytes, ResponsesIngress).await
        }
    };
    let status = answered.status().as_u16();
    let _ = to_bytes(answered.into_body(), usize::MAX).await;
    let received = server.received_requests().await.expect("recording on");
    let bodies = received
        .iter()
        .map(|sent| serde_json::from_slice(&sent.body).expect("JSON"))
        .collect();
    (status, bodies)
}

/// The assistant messages of a Chat body, without their text and calls.
fn assistant_reasoning(sent: &Value) -> Vec<Value> {
    let messages = sent["messages"].as_array().expect("messages");
    messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .map(|message| {
            let mut members = message.as_object().expect("message").clone();
            members.retain(|key, _| key.starts_with("reasoning"));
            Value::Object(members)
        })
        .collect()
}

/// The second turn of a conversation whose reasoning was shown is answered in
/// one call by a host that takes no reasoning back: the assistant turn arrives
/// once, with its text and call and no reasoning, also from a client that
/// turned thinking off since.
#[tokio::test]
async fn the_second_turn_is_answered_by_a_host_that_takes_no_reasoning() {
    for client in TYPED {
        for calls in [false, true] {
            for streamed in [false, true] {
                for thinking_off in [false, true] {
                    // Arrange
                    let history = after_a_turn(client, streamed, calls).await;
                    let mut request = body(client, ALIAS, &history, false);
                    if thinking_off && client == Ingress::Anthropic {
                        request["thinking"] = json!({"type": "disabled"});
                    } else if thinking_off {
                        request["reasoning"] = json!({"effort": "none"});
                    }

                    // Act
                    let (status, sent) = on_a_strict_host(client, default_model, &request).await;

                    // Assert
                    let name =
                        format!("{client:?} calls={calls} streamed={streamed} off={thinking_off}");
                    assert_eq!((status, sent.len()), (200, 1), "{name}: {sent:?}");
                    assert_eq!(assistant_reasoning(&sent[0]), [json!({})], "{name}");
                    let turn = &sent[0]["messages"][1];
                    assert!(turn["content"].to_string().contains(TEXT), "{name}: {turn}");
                    assert_eq!(turn["tool_calls"].is_array(), calls, "{name}: {turn}");
                    let effort = &sent[0]["reasoning_effort"];
                    let expected = if thinking_off {
                        json!("none")
                    } else {
                        Value::Null
                    };
                    assert_eq!(effort, &expected, "{name}");
                }
            }
        }
    }
}

fn preserving() -> ModelEntry {
    default_model().with_history_reasoning(HistoryReasoning::Preserve)
}

/// With `history_reasoning = "preserve"` the shown reasoning goes back as
/// `reasoning_details`, after a tool call too.
#[tokio::test]
async fn preserve_sends_the_shown_reasoning_back() {
    for client in TYPED {
        for calls in [false, true] {
            // Arrange
            let history = after_a_turn(client, true, calls).await;
            let request = body(client, ALIAS, &history, false);

            // Act
            let (_, sent) = on_a_strict_host(client, preserving, &request).await;

            // Assert
            let carried: Vec<Value> = assistant_reasoning(&sent[0])
                .into_iter()
                .filter(|members| members != &json!({}))
                .collect();
            assert_eq!(carried.len(), 1, "{client:?} calls={calls}: {}", sent[0]);
            let entries = carried[0]["reasoning_details"].as_array().expect("details");
            assert_eq!(entries.len(), 1, "{client:?} calls={calls}");
            assert_eq!(entries[0]["text"], THOUGHT, "{client:?} calls={calls}");
        }
    }
}

/// A conversation with shown reasoning that goes to another provider, on its
/// own or as the fallback of the host that showed it: no reasoning item, no
/// thinking block and no empty turn arrives there.
#[tokio::test]
async fn shown_reasoning_does_not_reach_a_claude_or_responses_target() {
    for client in TYPED {
        for calls in [false, true] {
            for streamed in [false, true] {
                for target in ["anthropic-api", "invoke", "responses"] {
                    // Arrange
                    let history = after_a_turn(client, streamed, calls).await;
                    let served = if target == "responses" {
                        responses_stream()
                    } else {
                        anthropic_complete()
                    };
                    let refusal = ResponseTemplate::new(503)
                        .set_body_json(json!({"error": {"message": "busy"}}));
                    let session =
                        Session::chained("chain", [("chat", refusal), (target, served)]).await;

                    // Act
                    let request = body(client, "chain", &history, false);
                    let (status, _) = answer(&session, client, &request).await;

                    // Assert
                    let name = format!("{client:?} calls={calls} streamed={streamed} -> {target}");
                    assert_eq!(status, 200, "{name}");
                    let sent = session.upstream_body(target).await;
                    let turns = sent.get("messages").or_else(|| sent.get("input"));
                    let turns = turns.expect("turns").as_array().expect("array").clone();
                    let wire = json!(turns).to_string();
                    assert!(!wire.contains(THOUGHT), "{name}: {wire}");
                    assert!(!wire.contains("\"text\":\"\""), "{name}: {wire}");
                    for kind in ["thinking", "reasoning"] {
                        assert!(
                            !wire.contains(&format!("\"type\":\"{kind}\"")),
                            "{name}: {wire}"
                        );
                    }
                    assert!(wire.contains(TEXT), "{name}: {wire}");
                    let answers = turns
                        .iter()
                        .filter(|turn| turn["role"] == "assistant")
                        .count();
                    assert_eq!(answers, 1, "{name}: {wire}");
                }
            }
        }
    }
}

/// A Chat client's own reasoning in history goes out as it did.
#[tokio::test]
async fn a_chat_clients_history_reasoning_still_goes_out() {
    let details = json!([{"type": "reasoning.text", "format": "openai-responses-v1",
                          "index": 0, "text": "T"}]);
    for (key, value) in [
        ("reasoning", json!("T")),
        ("reasoning_content", json!("T")),
        ("reasoning_details", details),
    ] {
        // Arrange
        let mut turn = json!({"role": "assistant", "content": "x"});
        turn[key] = value.clone();
        let history = json!([user(Ingress::Chat), turn, user(Ingress::Chat)]);
        let request = body(Ingress::Chat, ALIAS, &history, false);
        let upstream = chat_whole(json!({"role": "assistant", "content": "ok"}), "stop");
        let probe = case("chat", Ingress::Chat, request, upstream, chat_provider);

        // Act
        let (_, _, sent) = serve_recording(&probe).await;

        // Assert
        let sent: Value = serde_json::from_slice(&sent[0]).expect("JSON");
        assert_eq!(assistant_reasoning(&sent), [json!({key: value})]);
    }
}
