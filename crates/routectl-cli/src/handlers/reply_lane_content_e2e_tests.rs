//! What each client receives of the reply shapes one upstream dialect has
//! and another lacks: several signed thinking blocks, a matched stop
//! sequence, output items that arrive interleaved or only when finished, a
//! late signature, and an error inside a stream. Every case runs through the
//! real `ingress_handle` to client bytes. Upstreams are loopback mocks; no
//! test leaves the host.

use routectl_core::reasoning_envelope;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_content_e2e_tests::{
    OSLO, PARIS, TEXT, THOUGHT, chat_calls, chat_chunk, chat_reply, chat_whole,
    function_call_items, grouped_by_type, message_item, messages_body, messages_frames,
    messages_reply, named_sse, received, request, responses_reply, text_block, tool_use_blocks,
};
use super::response_wire::trace_tests::invoke_chunk;
use super::zero_detection_tests::{
    BedrockShape, Case, Ingress, UPSTREAM, anthropic_provider, bedrock_case, case, chat_provider,
    deepseek_model, event_payloads, responses_provider, sse, sse_response,
};

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];

// ---------------------------------------------------------------------------
// Messages dialect upstreams
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(super) enum MessagesLane {
    AnthropicApi,
    BedrockInvoke,
}

impl MessagesLane {
    pub(super) const ALL: [Self; 2] = [Self::AnthropicApi, Self::BedrockInvoke];

    /// `client` asking this lane, which answers `blocks` ended by `stop`.
    fn case(self, client: Ingress, streamed: bool, blocks: &[Value], stop: (&str, Value)) -> Case {
        let whole = messages_body(blocks, stop.clone());
        self.answering(client, streamed, &whole, &messages_frames(blocks, stop))
    }

    /// `client` asking this lane, which answers `whole`, or `frames` when
    /// `streamed`.
    pub(super) fn answering(
        self,
        client: Ingress,
        streamed: bool,
        whole: &Value,
        frames: &[Value],
    ) -> Case {
        let whole = || ResponseTemplate::new(200).set_body_json(whole);
        let body = request(client, streamed);
        match self {
            Self::AnthropicApi => {
                let upstream = if streamed { named_sse(frames) } else { whole() };
                case("anthropic-api", client, body, upstream, anthropic_provider)
            }
            Self::BedrockInvoke => {
                let upstream = if streamed {
                    let wire: Vec<u8> = frames.iter().flat_map(invoke_chunk).collect();
                    ResponseTemplate::new(200)
                        .set_body_raw(wire, "application/vnd.amazon.eventstream")
                } else {
                    whole()
                };
                let mut probe = bedrock_case("invoke", BedrockShape::Invoke, body, upstream);
                probe.ingress = client;
                probe
            }
        }
    }
}

/// Two signed thinking blocks stay two, each with its own signature, beside
/// the text and both calls. A Responses client gets each as a reasoning item
/// whose encrypted content wraps the signature.
#[tokio::test]
async fn two_signed_thinking_blocks_and_two_calls_reach_the_client_in_order() {
    let thoughts = [("two cities", "sig-first"), ("Paris first", "sig-second")];
    let thinking =
        thoughts.map(|(text, sig)| json!({"type": "thinking", "thinking": text, "signature": sig}));
    let reasoning = thoughts.map(|(text, sig)| {
        json!({"type": "reasoning",
               "encrypted_content": reasoning_envelope::wrap("anthropic-claude-v1", None, sig),
               "summary": [{"type": "summary_text", "text": text}]})
    });
    let blocks = [&thinking[..], &[text_block()], &tool_use_blocks()].concat();
    let items = [&reasoning[..], &[message_item()], &function_call_items()].concat();
    for lane in MessagesLane::ALL {
        for streamed in [false, true] {
            // Arrange
            let probe = |client| lane.case(client, streamed, &blocks, ("tool_use", Value::Null));

            // Act
            let to_messages = received(&probe(Ingress::Anthropic)).await;
            let to_responses = received(&probe(Ingress::Responses)).await;

            // Assert
            let (content, stop, _) = messages_reply(&to_messages, streamed);
            assert_eq!(
                (grouped_by_type(content), stop),
                (grouped_by_type(blocks.clone()), json!("tool_use")),
                "messages client, {lane:?}, streamed={streamed}"
            );
            let (output, status, _) = responses_reply(&to_responses, streamed);
            assert_eq!(
                (grouped_by_type(output), status),
                (grouped_by_type(items.clone()), json!("completed")),
                "responses client, {lane:?}, streamed={streamed}"
            );
        }
    }
}

/// A Messages stream client reads which stop sequence ended the turn, and
/// none when a stray value sits beside another stop reason.
#[tokio::test]
async fn a_messages_stream_client_gets_the_stop_sequence_that_ended_the_turn() {
    let rows = [
        ("stop_sequence", json!("</answer>")),
        ("end_turn", Value::Null),
    ];
    for lane in MessagesLane::ALL {
        for (stop_reason, expected) in &rows {
            // Arrange
            let stop = (*stop_reason, json!("</answer>"));
            let probe = lane.case(Ingress::Anthropic, true, &[text_block()], stop);

            // Act
            let events = event_payloads(&received(&probe).await);

            // Assert
            let endings: Vec<&Value> = events
                .iter()
                .filter(|e| e["type"] == "message_delta")
                .map(|e| &e["delta"])
                .collect();
            assert_eq!(
                endings,
                [&json!({"stop_reason": stop_reason, "stop_sequence": expected})],
                "{lane:?}, {stop_reason}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Responses upstreams
// ---------------------------------------------------------------------------

/// A Responses stream of `events`, ended by a `kind` event whose body holds
/// `ending`'s members.
fn responses_upstream(events: Vec<Value>, kind: &str, ending: Value) -> ResponseTemplate {
    let response = |members: Value| {
        let mut body = json!({"id": "resp_1", "object": "response",
            "created_at": 1_700_000_000_i64, "model": UPSTREAM, "output": [],
            "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}});
        for (name, value) in members.as_object().expect("members") {
            body[name] = value.clone();
        }
        body
    };
    let mut frames = vec![json!({"type": "response.created",
                                 "response": response(json!({"status": "in_progress"}))})];
    frames.extend(events);
    frames.push(json!({"type": kind, "response": response(ending)}));
    named_sse(&frames)
}

pub(super) fn item_added(index: usize, item: Value) -> Value {
    json!({"type": "response.output_item.added", "output_index": index, "item": item})
}

pub(super) fn item_done(index: usize, item: &Value) -> Value {
    json!({"type": "response.output_item.done", "output_index": index, "item": item})
}

fn upstream_message() -> Value {
    let mut item = message_item();
    item["id"] = json!("msg_1");
    item
}

/// The events that stream [`upstream_message`] at `index`.
fn message_events(index: usize) -> Vec<Value> {
    vec![
        item_added(
            index,
            json!({"type": "message", "id": "msg_1", "role": "assistant",
                   "status": "in_progress", "content": []}),
        ),
        json!({"type": "response.output_text.delta", "output_index": index,
               "content_index": 0, "item_id": "msg_1", "delta": TEXT}),
        item_done(index, &upstream_message()),
    ]
}

/// Text and two calls that are open at once, their argument deltas
/// alternating; the terminal body lists the items when `listed`.
fn responses_calls_upstream(listed: bool) -> ResponseTemplate {
    let [mut paris, mut oslo] = function_call_items();
    paris["id"] = json!("fc_1");
    oslo["id"] = json!("fc_2");
    let opening = |item: &Value| {
        let mut item = item.clone();
        item["arguments"] = json!("");
        item
    };
    let arguments = |index: usize, delta: &str| {
        json!({"type": "response.function_call_arguments.delta", "output_index": index,
               "item_id": format!("fc_{index}"), "delta": delta})
    };
    let (paris_head, paris_tail) = PARIS.split_at(8);
    let (oslo_head, oslo_tail) = OSLO.split_at(8);
    let mut events = message_events(0);
    events.extend([
        item_added(1, opening(&paris)),
        item_added(2, opening(&oslo)),
        arguments(1, paris_head),
        arguments(2, oslo_head),
        arguments(1, paris_tail),
        arguments(2, oslo_tail),
        item_done(1, &paris),
        item_done(2, &oslo),
    ]);
    let output = if listed {
        json!([upstream_message(), paris, oslo])
    } else {
        json!([])
    };
    let ending = json!({"status": "completed", "output": output});
    responses_upstream(events, "response.completed", ending)
}

/// Text and two calls of a Responses upstream reach every client whole, each
/// call with its own arguments: from the terminal body, from the item done
/// events when that body lists nothing, and from interleaved deltas.
#[tokio::test]
async fn parallel_calls_of_a_responses_upstream_reach_every_client() {
    let rows = [
        ("whole, listed by the terminal body", false, true),
        ("whole, only in the item done events", false, false),
        ("streamed, interleaved deltas", true, true),
    ];
    for (row, streamed, listed) in rows {
        for client in CLIENTS {
            // Arrange
            let probe = case(
                row,
                client,
                request(client, streamed),
                responses_calls_upstream(listed),
                responses_provider,
            );

            // Act
            let body = received(&probe).await;

            // Assert
            match client {
                Ingress::Anthropic => {
                    let (blocks, stop, _) = messages_reply(&body, streamed);
                    let [paris, oslo] = tool_use_blocks();
                    assert_eq!(
                        (grouped_by_type(blocks), stop),
                        (vec![text_block(), paris, oslo], json!("tool_use")),
                        "{client:?}, {row}"
                    );
                }
                Ingress::Chat => {
                    let reply = chat_reply(&body, streamed);
                    assert_eq!(
                        (reply.content.as_str(), reply.calls, reply.finish),
                        (TEXT, chat_calls(), json!("tool_calls")),
                        "{client:?}, {row}"
                    );
                }
                Ingress::Responses => {
                    let (items, status, _) = responses_reply(&body, streamed);
                    let [paris, oslo] = function_call_items();
                    assert_eq!(
                        (grouped_by_type(items), status),
                        (vec![paris, oslo, message_item()], json!("completed")),
                        "{client:?}, {row}"
                    );
                }
            }
        }
    }
}

/// The text a stream client was sent.
fn streamed_text(client: Ingress, events: &[Value]) -> String {
    events
        .iter()
        .filter_map(|event| match client {
            Ingress::Anthropic => event["delta"]["text"].as_str(),
            Ingress::Chat => event["choices"][0]["delta"]["content"].as_str(),
            Ingress::Responses => (event["type"] == "response.output_text.delta")
                .then(|| event["delta"].as_str())
                .flatten(),
        })
        .collect()
}

/// A streamed Responses reply cut short tells every client why, after the
/// text it did send: a content filter is not reported as a length limit.
#[tokio::test]
async fn a_cut_short_responses_stream_tells_every_client_why() {
    // (upstream reason, Messages stop reason, Chat finish reason)
    let rows = [
        ("content_filter", "refusal", "content_filter"),
        ("max_output_tokens", "max_tokens", "length"),
    ];
    for (reason, stop_reason, finish_reason) in rows {
        for client in CLIENTS {
            // Arrange
            let details = json!({"reason": reason});
            let ending = json!({"status": "incomplete", "incomplete_details": details,
                                "output": [upstream_message()]});
            let probe = case(
                reason,
                client,
                request(client, true),
                responses_upstream(message_events(0), "response.incomplete", ending),
                responses_provider,
            );

            // Act
            let body = received(&probe).await;

            // Assert
            let events = event_payloads(&body);
            assert_eq!(streamed_text(client, &events), TEXT, "{client:?}, {reason}");
            let (told, expected) = match client {
                Ingress::Anthropic => (messages_reply(&body, true).1, json!(stop_reason)),
                Ingress::Chat => (chat_reply(&body, true).finish, json!(finish_reason)),
                Ingress::Responses => {
                    let response = &events.last().expect("terminal event")["response"];
                    (
                        json!([response["status"], response["incomplete_details"]]),
                        json!(["incomplete", details]),
                    )
                }
            };
            assert_eq!(told, expected, "{client:?}, {reason}");
        }
    }
}

/// A reasoning signature reaches a stream client once, beside the summary,
/// also when the upstream sent it only as the item opened.
#[tokio::test]
async fn a_streamed_reasoning_signature_reaches_every_client_once() {
    // (row, signature on item done, signature expected); the opening always
    // carries one.
    let rows = [
        ("only on the opening", None, "sig-added"),
        ("on both", Some("sig-done"), "sig-done"),
    ];
    for (row, on_done, signature) in rows {
        // Arrange
        let summary = json!([{"type": "summary_text", "text": THOUGHT}]);
        let mut done = json!({"type": "reasoning", "id": "rs_1", "summary": summary});
        if let Some(on_done) = on_done {
            done["encrypted_content"] = json!(on_done);
        }
        let mut events = vec![
            item_added(
                0,
                json!({"type": "reasoning", "id": "rs_1", "summary": [],
                       "encrypted_content": "sig-added"}),
            ),
            json!({"type": "response.reasoning_summary_text.delta", "output_index": 0,
                   "item_id": "rs_1", "summary_index": 0, "delta": THOUGHT}),
            item_done(0, &done),
        ];
        events.extend(message_events(1));
        let ending = json!({"status": "completed", "output": [done, upstream_message()]});
        let upstream = responses_upstream(events, "response.completed", ending);
        let probe = |client| {
            case(
                row,
                client,
                request(client, true),
                upstream.clone(),
                responses_provider,
            )
        };

        // Act
        let to_messages = received(&probe(Ingress::Anthropic)).await;
        let to_chat = received(&probe(Ingress::Chat)).await;
        let to_responses = received(&probe(Ingress::Responses)).await;

        // Assert
        let sealed = reasoning_envelope::wrap("openai-apikey", Some("rs_1"), signature);
        assert_eq!(
            messages_reply(&to_messages, true).0,
            [
                json!({"type": "thinking", "thinking": THOUGHT}),
                json!({"type": "redacted_thinking", "data": sealed}),
                text_block(),
            ],
            "messages client, {row}"
        );
        let details = chat_reply(&to_chat, true).details;
        let carried: Vec<(&Value, &Value)> = details
            .iter()
            .map(|d| (&d["text"], &d["encrypted_content"]))
            .collect();
        assert_eq!(
            carried,
            [
                (&json!(THOUGHT), &Value::Null),
                (&Value::Null, &json!(signature)),
            ],
            "chat client, {row}"
        );
        assert_eq!(
            responses_reply(&to_responses, true).0,
            [
                json!({"type": "reasoning", "summary": summary, "encrypted_content": signature}),
                message_item(),
            ],
            "responses client, {row}"
        );
    }
}

// ---------------------------------------------------------------------------
// Chat upstreams
// ---------------------------------------------------------------------------

/// `reasoning_details` of choice `index` in a Chat client's reply.
fn details_of_choice(client: &[u8], streamed: bool, index: usize) -> Vec<Value> {
    let (bodies, part) = if streamed {
        (event_payloads(client), "delta")
    } else {
        (
            vec![serde_json::from_slice(client).expect("completion")],
            "message",
        )
    };
    bodies
        .iter()
        .flat_map(|body| body["choices"].as_array().expect("choices"))
        .filter(|choice| choice["index"] == index)
        .filter_map(|choice| choice[part]["reasoning_details"].as_array())
        .flatten()
        .cloned()
        .collect()
}

/// Typed reasoning a Chat upstream sends reaches a Chat client as sent, ids,
/// signature and opaque data included.
#[tokio::test]
async fn a_chat_client_gets_upstream_reasoning_details_unchanged() {
    let details = json!([
        {"type": "reasoning.text", "id": "r0", "format": "anthropic-claude-v1", "index": 0,
         "text": THOUGHT, "signature": "c2ln"},
        {"type": "reasoning.encrypted", "id": "r1", "format": "openai-responses-v1", "index": 1,
         "data": "b3BhcXVl"},
    ]);
    for streamed in [false, true] {
        // Arrange
        let upstream = if streamed {
            let frames = [
                chat_chunk(
                    json!({"role": "assistant", "reasoning_details": details}),
                    None,
                ),
                chat_chunk(json!({"content": TEXT}), None),
                chat_chunk(json!({}), Some("stop")),
            ];
            sse_response(sse(&frames, true))
        } else {
            chat_whole(
                json!({"role": "assistant", "content": TEXT, "reasoning_details": details}),
                "stop",
            )
        };
        let probe = case(
            "typed reasoning",
            Ingress::Chat,
            request(Ingress::Chat, streamed),
            upstream,
            chat_provider,
        );

        // Act
        let body = received(&probe).await;

        // Assert
        assert_eq!(
            json!(details_of_choice(&body, streamed, 0)),
            details,
            "streamed={streamed}"
        );
        assert_eq!(
            chat_reply(&body, streamed).content,
            TEXT,
            "streamed={streamed}"
        );
    }
}

/// Plain reasoning of a tagged dialect reaches a Chat client as one typed
/// entry on the choice it belongs to.
#[tokio::test]
async fn a_chat_client_gets_plain_reasoning_typed_on_each_choice() {
    for streamed in [false, true] {
        // Arrange
        let part = if streamed { "delta" } else { "message" };
        let choice = |index: u64, text: &str| {
            json!({"index": index, "finish_reason": "stop",
                   (part): {"role": "assistant", "content": "ok", "reasoning_content": text}})
        };
        let reply = json!({"id": "c1", "created": 1_700_000_000_i64, "model": UPSTREAM,
                           "choices": [choice(0, "first"), choice(1, "second")]});
        let upstream = if streamed {
            sse_response(sse(&[(None, reply)], true))
        } else {
            ResponseTemplate::new(200).set_body_json(reply)
        };
        let mut probe = case(
            "two choices",
            Ingress::Chat,
            request(Ingress::Chat, streamed),
            upstream,
            chat_provider,
        );
        probe.model = deepseek_model;

        // Act
        let body = received(&probe).await;

        // Assert
        for (index, text) in ["first", "second"].into_iter().enumerate() {
            let details = details_of_choice(&body, streamed, index);
            let typed: Vec<[&Value; 3]> = details
                .iter()
                .map(|d| [&d["type"], &d["format"], &d["text"]])
                .collect();
            assert_eq!(
                json!(typed),
                json!([["reasoning.text", "deepseek-v1", text]]),
                "choice {index}, streamed={streamed}"
            );
        }
    }
}

/// Token counts and the stop reason both reach the client, whichever the
/// upstream sent first. Which `message_delta` carries the counts to a
/// Messages client is not asserted.
#[tokio::test]
async fn streamed_usage_reaches_the_client_before_or_after_the_finish_reason() {
    let mut usage = chat_chunk(json!({}), None);
    usage.1["choices"] = json!([]);
    usage.1["usage"] = json!({"prompt_tokens": 7, "completion_tokens": 2, "total_tokens": 9});
    let finish = chat_chunk(json!({}), Some("stop"));
    let rows = [
        ("usage first", [usage.clone(), finish.clone()]),
        ("finish first", [finish, usage]),
    ];
    for (row, [third, fourth]) in rows {
        // Arrange
        let text = chat_chunk(json!({"role": "assistant", "content": TEXT}), None);
        let upstream = sse_response(sse(&[text, third, fourth], true));
        let probe = |client| {
            case(
                row,
                client,
                request(client, true),
                upstream.clone(),
                chat_provider,
            )
        };

        // Act
        let to_messages = event_payloads(&received(&probe(Ingress::Anthropic)).await);
        let to_chat = event_payloads(&received(&probe(Ingress::Chat)).await);
        let to_responses = received(&probe(Ingress::Responses)).await;

        // Assert
        let told = |of: fn(&Value) -> &Value| -> Vec<&Value> {
            let deltas = to_messages.iter().filter(|e| e["type"] == "message_delta");
            let mut values: Vec<&Value> = deltas.map(of).filter(|v| !v.is_null()).collect();
            values.dedup();
            values
        };
        assert_eq!(
            (told(|e| &e["usage"]), told(|e| &e["delta"]["stop_reason"])),
            (
                vec![&json!({"input_tokens": 7, "output_tokens": 2})],
                vec![&json!("end_turn")]
            ),
            "messages client, {row}"
        );
        let counts: Vec<&Value> = to_chat
            .iter()
            .map(|chunk| &chunk["usage"])
            .filter(|usage| usage.is_object())
            .collect();
        assert_eq!(
            counts,
            [&json!({"prompt_tokens": 7, "completion_tokens": 2, "total_tokens": 9})],
            "chat client, {row}"
        );
        let finishes: Vec<&Value> = to_chat
            .iter()
            .map(|chunk| &chunk["choices"][0]["finish_reason"])
            .filter(|finish| finish.is_string())
            .collect();
        assert_eq!(finishes, [&json!("stop")], "chat client, {row}");
        let (_, status, usage) = responses_reply(&to_responses, true);
        assert_eq!(
            (status, usage),
            (
                json!("completed"),
                json!({"input_tokens": 7, "output_tokens": 2, "total_tokens": 9})
            ),
            "responses client, {row}"
        );
    }
}

/// An error object inside a Chat stream leaves every client with the text
/// sent before it and that error as the ending, and none of what follows. A
/// null `error` member is not an error.
#[tokio::test]
async fn an_upstream_error_after_partial_text_ends_every_client_stream_with_it() {
    let error = json!({"message": "model overloaded", "type": "overloaded_error", "code": 503});
    for (failed, middle) in [(true, error), (false, Value::Null)] {
        for client in CLIENTS {
            // Arrange
            let mut second = chat_chunk(json!({}), None);
            second.1["error"] = middle.clone();
            let frames = [
                chat_chunk(json!({"role": "assistant", "content": TEXT}), None),
                second,
                chat_chunk(json!({"content": " then more"}), None),
                chat_chunk(json!({}), Some("stop")),
            ];
            let probe = case(
                "error after text",
                client,
                request(client, true),
                sse_response(sse(&frames, true)),
                chat_provider,
            );

            // Act
            let events = event_payloads(&received(&probe).await);

            // Assert
            let row = format!("{client:?}, failed={failed}");
            let text = if failed {
                TEXT.to_owned()
            } else {
                format!("{TEXT} then more")
            };
            assert_eq!(streamed_text(client, &events), text, "{row}");
            let last = events.last().expect("events");
            let (error_type, ending, clean_ending) = match client {
                Ingress::Anthropic => (&last["error"]["type"], &last["type"], "message_stop"),
                Ingress::Chat => (
                    &last["error"]["type"],
                    &last["choices"][0]["finish_reason"],
                    "stop",
                ),
                Ingress::Responses => (
                    &last["response"]["error"]["type"],
                    &last["type"],
                    "response.completed",
                ),
            };
            if failed {
                assert_eq!(error_type, "overloaded_error", "{row}: {last}");
                assert!(!events.iter().any(is_clean_ending), "{row}");
            } else {
                assert_eq!(ending, clean_ending, "{row}: {last}");
                assert!(error_type.is_null(), "{row}: {last}");
            }
        }
    }
}

/// Whether `event` tells its client the turn finished.
fn is_clean_ending(event: &Value) -> bool {
    ["message_stop", "response.completed"].contains(&event["type"].as_str().unwrap_or_default())
        || event["choices"][0]["finish_reason"].is_string()
}
