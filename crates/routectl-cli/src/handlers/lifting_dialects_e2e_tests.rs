//! Reasoning from a Chat provider on the `deepseek` or `vllm`
//! `reasoning_dialect`: what each client is shown of it, and what goes back
//! upstream on its next turn. Every request runs through the real
//! `ingress_handle` against a loopback stub.

use std::collections::BTreeSet;

use routectl_router::{HistoryReasoning, ModelEntry};
use serde_json::{Value, json};

use super::chat_search_e2e_tests::gemini_complete;
use super::default_dialect_next_turn_e2e_tests::next_history;
use super::default_dialect_reasoning_e2e_tests::{
    answer, asked, body, deepseek, default_model, reply, shown, user, vllm, weather_call,
};
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{chat_reply, chat_whole};
use super::zero_detection_tests::{
    ALIAS, Egress, Ingress, anthropic_complete, case, chat_provider, converse_complete,
    event_payloads, responses_stream, serve, serve_recording, sse, sse_response, undeclared,
};

type Model = fn() -> ModelEntry;

const DIALECTS: [(&str, Model); 2] = [("deepseek-v1", deepseek), ("vllm-reasoning-v1", vllm)];

fn deepseek_keeping() -> ModelEntry {
    deepseek().with_history_reasoning(HistoryReasoning::Preserve)
}

fn vllm_keeping() -> ModelEntry {
    vllm().with_history_reasoning(HistoryReasoning::Preserve)
}

fn call_delta() -> Value {
    let mut call = weather_call();
    call["index"] = json!(0);
    json!({"tool_calls": [call]})
}

/// One unbroken run of reasoning is one thinking block however many deltas it
/// came in; a part of the answer or a call ends the run. The Messages render
/// sends a reply's calls at its end.
#[tokio::test]
async fn a_messages_client_gets_one_thinking_block_per_run() {
    let rows = [
        (
            "non-ASCII run",
            vec![
                json!({"reasoning_content": "caf\u{e9} "}),
                json!({"reasoning_content": "\u{4e16}"}),
                json!({"reasoning_content": "\u{754c}"}),
                json!({"content": "x"}),
            ],
            vec!["reasoning:caf\u{e9} \u{4e16}\u{754c}", "text:x"],
        ),
        (
            "a call between two runs",
            vec![
                json!({"reasoning_content": "a"}),
                json!({"reasoning_content": "b"}),
                call_delta(),
                json!({"reasoning_content": "c"}),
                json!({"reasoning_content": "d"}),
            ],
            vec!["reasoning:ab", "reasoning:cd", "call"],
        ),
        (
            "reasoning after the answer",
            vec![
                json!({"reasoning_content": "a"}),
                json!({"content": "x"}),
                json!({"reasoning_content": "b"}),
                json!({"reasoning_content": "c"}),
            ],
            vec!["reasoning:a", "text:x", "reasoning:bc"],
        ),
        (
            "the end of a run beside the start of the answer",
            vec![
                json!({"reasoning_content": "a"}),
                json!({"reasoning_content": "b", "content": "x"}),
                json!({"content": "y"}),
            ],
            vec!["reasoning:ab", "text:xy"],
        ),
    ];
    for (dialect, model) in DIALECTS {
        for (name, deltas, expected) in &rows {
            // Act
            let upstream = reply(true, json!({}), deltas, "stop");
            let (_, reply) = serve(&asked(Ingress::Anthropic, model, true, upstream)).await;

            // Assert
            let blocks = shown(Ingress::Anthropic, &reply, true).0;
            assert_eq!(&blocks, expected, "{dialect} {name}");
        }
    }
}

/// Deltas of another choice between those of a run neither end it nor join it.
#[tokio::test]
async fn a_run_is_kept_per_choice() {
    let frame = |index: u32, delta: Value, finish: Value| {
        (
            None,
            json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
            "choices": [{"index": index, "delta": delta, "finish_reason": finish}]}),
        )
    };
    let frames = [
        frame(0, json!({"reasoning_content": "zero"}), Value::Null),
        frame(1, json!({"reasoning_content": "one"}), Value::Null),
        frame(1, json!({"content": "y"}), json!("stop")),
        frame(0, json!({"reasoning_content": " more"}), Value::Null),
        frame(0, json!({"content": "x"}), json!("stop")),
    ];
    for (dialect, model) in DIALECTS {
        // Act
        let upstream = sse_response(sse(&frames, true));
        let (_, reply) = serve(&asked(Ingress::Anthropic, model, true, upstream)).await;

        // Assert
        let blocks = shown(Ingress::Anthropic, &reply, true).0;
        assert_eq!(blocks, ["reasoning:zero more", "text:x"], "{dialect}");
    }
}

/// `value` without the id routectl mints for an entry of `dialect`, which goes
/// into `ids`.
fn without_minted_ids(mut value: Value, dialect: &str, ids: &mut Vec<String>) -> Value {
    let entries = value.get_mut("reasoning_details");
    for entry in entries.and_then(Value::as_array_mut).into_iter().flatten() {
        if entry["format"] == dialect {
            let id = entry.as_object_mut().expect("entry").remove("id");
            ids.push(id.expect("id").as_str().expect("text").to_owned());
        }
    }
    value
}

/// A Chat client reads the plain member too, so each of its deltas keeps an
/// entry of its own under the next index, and the host's entries go out as
/// sent.
#[tokio::test]
async fn a_chat_client_gets_a_typed_entry_per_delta() {
    let host = json!({"type": "reasoning.text", "id": "h1", "index": 5,
                      "format": "openai-responses-v1", "text": "one "});
    for (dialect, model) in DIALECTS {
        // Arrange
        let typed = |index: u32, text: &str| json!({"type": "reasoning.text", "format": dialect, "index": index, "text": text});
        let deltas = [
            json!({"role": "assistant", "reasoning_content": "one "}),
            json!({"reasoning": "tw\u{f6}", "reasoning_details": [host]}),
            json!({"content": "x", "reasoning": "three"}),
            call_delta(),
            json!({"reasoning_content": "four"}),
        ];
        let message = json!({"content": "x", "reasoning": "one tw\u{f6}",
                             "reasoning_details": [host]});

        // Act
        let upstream = reply(true, json!({}), &deltas, "stop");
        let (_, streamed) = serve(&asked(Ingress::Chat, model, true, upstream)).await;
        let upstream = reply(false, message, &[], "stop");
        let (_, whole) = serve(&asked(Ingress::Chat, model, false, upstream)).await;

        // Assert
        let mut ids = Vec::new();
        let received: Vec<Value> = event_payloads(&streamed)
            .iter()
            .filter_map(|chunk| chunk["choices"].get(0))
            .map(|choice| without_minted_ids(choice["delta"].clone(), dialect, &mut ids))
            .collect();
        assert_eq!(
            received,
            [
                json!({"role": "assistant", "reasoning": "one ",
                       "reasoning_details": [typed(0, "one ")]}),
                json!({"reasoning": "tw\u{f6}",
                       "reasoning_details": [host, typed(1, "tw\u{f6}")]}),
                json!({"content": "x", "reasoning": "three",
                       "reasoning_details": [typed(2, "three")]}),
                call_delta(),
                json!({"reasoning": "four", "reasoning_details": [typed(3, "four")]}),
                json!({}),
            ],
            "{dialect}"
        );
        assert_eq!(BTreeSet::from_iter(&ids).len(), 4, "{dialect}: {ids:?}");
        let whole: Value = serde_json::from_slice(&whole).expect("completion");
        let message = whole["choices"][0]["message"].clone();
        assert_eq!(
            without_minted_ids(message, dialect, &mut ids),
            json!({"role": "assistant", "content": "x",
                   "reasoning_details": [host, typed(1, "one tw\u{f6}")]}),
            "{dialect}"
        );
    }
}

/// The history of a client that was shown `reply`.
fn history(client: Ingress, reply: &[u8], streamed: bool, calls: bool) -> Value {
    if client != Ingress::Chat {
        return next_history(client, reply, streamed, calls);
    }
    let held = chat_reply(reply, streamed);
    let mut turn = json!({"role": "assistant", "content": held.content,
                          "reasoning_details": held.details});
    if !held.reasoning.is_empty() {
        turn["reasoning"] = json!(held.reasoning);
    }
    let next = if calls {
        turn["tool_calls"] = json!([weather_call()]);
        json!({"role": "tool", "tool_call_id": "call_a", "content": "19 C"})
    } else {
        user(client)
    };
    json!([user(client), turn, next])
}

/// The assistant messages `client`'s next request puts on the wire.
async fn assistant_turns_sent(client: Ingress, model: Model, history: &Value) -> Vec<Value> {
    let request = body(client, ALIAS, history, false);
    let upstream = chat_whole(json!({"role": "assistant", "content": "ok"}), "stop");
    let mut probe = case("next turn", client, request, upstream, chat_provider);
    probe.model = model;
    let (_, _, sent) = serve_recording(&probe).await;
    let sent: Value = serde_json::from_slice(&sent[0]).expect("JSON");
    let messages = sent["messages"].as_array().expect("messages");
    let turns = messages.iter().filter(|turn| turn["role"] == "assistant");
    turns.cloned().collect()
}

/// The next request of a Messages or a Chat client holds one assistant turn:
/// with its whole reasoning as `reasoning_content` when history is kept, with
/// none by default.
#[tokio::test]
async fn the_next_turn_sends_the_reasoning_back_whole_or_not_at_all() {
    let models: [(&str, Model, bool); 4] = [
        ("deepseek", deepseek, false),
        ("vllm", vllm, false),
        ("deepseek, kept", deepseek_keeping, true),
        ("vllm, kept", vllm_keeping, true),
    ];
    for (name, model, is_kept) in models {
        for client in [Ingress::Anthropic, Ingress::Chat] {
            for calls in [false, true] {
                for streamed in [false, true] {
                    // Arrange
                    let mut message = json!({"content": "x",
                                             "reasoning_content": "caf\u{e9} \u{4e16} more"});
                    let mut deltas = vec![
                        json!({"reasoning_content": "caf\u{e9} "}),
                        json!({"reasoning_content": "\u{4e16}"}),
                        json!({"content": "x"}),
                    ];
                    if calls {
                        message["tool_calls"] = json!([weather_call()]);
                        deltas.push(call_delta());
                    }
                    deltas.push(json!({"reasoning_content": " more"}));
                    let upstream = reply(streamed, message, &deltas, "stop");
                    let (_, shown) = serve(&asked(client, model, streamed, upstream)).await;

                    // Act
                    let history = history(client, &shown, streamed, calls);
                    let sent = assistant_turns_sent(client, model, &history).await;

                    // Assert
                    let is_text = client == Ingress::Chat || calls;
                    let content = if is_text {
                        json!("x")
                    } else {
                        json!([{"type": "text", "text": "x"}])
                    };
                    let mut expected = json!({"role": "assistant", "content": content});
                    if calls {
                        expected["tool_calls"] = json!([weather_call()]);
                    }
                    if is_kept {
                        expected["reasoning_content"] = json!("caf\u{e9} \u{4e16} more");
                    }
                    let row = format!("{name} {client:?} calls={calls} streamed={streamed}");
                    assert_eq!(sent, [expected], "{row}");
                }
            }
        }
    }
}

/// A Responses client is shown the reasoning as one item per run, whole and
/// streamed.
#[tokio::test]
async fn a_responses_client_is_shown_the_same_reasoning_whole_and_streamed() {
    let text = "caf\u{e9} \u{4e16}\u{754c}";
    for (dialect, model) in DIALECTS {
        for calls in [false, true] {
            for streamed in [false, true] {
                // Arrange
                let mut message = json!({"content": "x", "reasoning_content": text});
                let mut deltas = vec![
                    json!({"reasoning_content": "caf\u{e9} "}),
                    json!({"reasoning_content": "\u{4e16}\u{754c}"}),
                    json!({"content": "x"}),
                ];
                let mut expected = vec![format!("reasoning:{text}"), "text:x".to_owned()];
                if calls {
                    message["tool_calls"] = json!([weather_call()]);
                    deltas.push(call_delta());
                    expected.push("call".to_owned());
                }

                // Act
                let upstream = reply(streamed, message, &deltas, "stop");
                let probe = asked(Ingress::Responses, model, streamed, upstream);
                let (_, reply) = serve(&probe).await;

                // Assert
                let items = shown(Ingress::Responses, &reply, streamed).0;
                assert_eq!(
                    items, expected,
                    "{dialect} calls={calls} streamed={streamed}"
                );
            }
        }
    }
}

/// Runs of reasoning parted by a call or by the answer are items of their own,
/// in the order they came.
#[tokio::test]
async fn a_responses_client_gets_an_item_per_run() {
    let deltas = [
        json!({"reasoning_content": "a"}),
        json!({"reasoning_content": "b"}),
        call_delta(),
        json!({"reasoning_content": "c"}),
        json!({"content": "x"}),
        json!({"reasoning_content": "d"}),
        json!({"reasoning_content": "e"}),
    ];
    for (dialect, model) in DIALECTS {
        // Act
        let upstream = reply(true, json!({}), &deltas, "tool_calls");
        let (_, reply) = serve(&asked(Ingress::Responses, model, true, upstream)).await;

        // Assert
        let done: Vec<Value> = event_payloads(&reply)
            .iter()
            .filter(|event| event["type"] == "response.output_item.done")
            .map(|event| event["item"]["content"][0]["text"].clone())
            .collect();
        let expected = json!(["ab", "c", "x", "de", null]);
        assert_eq!(json!(done), expected, "{dialect}");
    }
}

/// `turn` with a lone text part as a flat string, which the formats write
/// differently for the same answer.
fn with_flat_text(mut turn: Value) -> Value {
    if let Some(text) = turn["content"].pointer("/0/text").cloned() {
        turn["content"] = text;
    }
    turn
}

/// A Responses client sends its reasoning back as an item before the answer.
/// By default the next request is the one a client that was shown none makes;
/// with history kept it is the one a Messages client makes: one turn that
/// holds the answer and its reasoning.
#[tokio::test]
async fn a_responses_clients_next_turn_is_one_assistant_turn() {
    let models: [(&str, Model, bool); 4] = [
        ("deepseek", deepseek, false),
        ("vllm", vllm, false),
        ("deepseek, kept", deepseek_keeping, true),
        ("vllm, kept", vllm_keeping, true),
    ];
    for (name, model, is_kept) in models {
        for calls in [false, true] {
            for has_text in [true, false] {
                for streamed in [false, true] {
                    // Arrange
                    let mut message = json!({"content": null, "reasoning_content": "caf\u{e9} b"});
                    let mut deltas = vec![
                        json!({"reasoning_content": "caf\u{e9} "}),
                        json!({"reasoning_content": "b"}),
                    ];
                    if has_text {
                        message["content"] = json!("x");
                        deltas.push(json!({"content": "x"}));
                    }
                    if calls {
                        message["tool_calls"] = json!([weather_call()]);
                        deltas.push(call_delta());
                    }
                    if !has_text && !calls {
                        continue;
                    }

                    // Act
                    let mut sent = Vec::new();
                    for client in [Ingress::Responses, Ingress::Anthropic] {
                        let upstream = reply(streamed, message.clone(), &deltas, "stop");
                        let (_, shown) = serve(&asked(client, model, streamed, upstream)).await;
                        let history = history(client, &shown, streamed, calls);
                        assert!(history.to_string().contains("caf\u{e9} b"), "{client:?}");
                        sent.push(assistant_turns_sent(client, model, &history).await);
                    }

                    // Assert
                    let row = format!("{name} calls={calls} text={has_text} streamed={streamed}");
                    let content = if has_text { json!("x") } else { Value::Null };
                    let mut expected = json!({"role": "assistant", "content": content});
                    if calls {
                        expected["tool_calls"] = json!([weather_call()]);
                    }
                    if is_kept {
                        expected["reasoning_content"] = json!("caf\u{e9} b");
                    }
                    for turns in sent {
                        let turns: Vec<Value> = turns.into_iter().map(with_flat_text).collect();
                        assert_eq!(turns, [expected.clone()], "{row}");
                    }
                }
            }
        }
    }
}

/// The turns that are not the user's, as `target` is sent them for an answer of
/// `text` and a call.
fn answer_sent(target: &str, text: Option<&str>, calls: bool) -> Vec<Value> {
    let args = json!({"city": "Paris"});
    if target == "responses" {
        let message = text.map(|text| {
            json!({"type": "message", "role": "assistant", "status": "completed",
                   "content": [{"type": "output_text", "text": text, "annotations": []}]})
        });
        let call = calls.then(|| {
            json!({"type": "function_call", "call_id": "call_a", "name": "weather",
                   "arguments": args.to_string()})
        });
        return message.into_iter().chain(call).collect();
    }
    let text = text.map(|text| match target {
        "anthropic-api" => json!({"type": "text", "text": text}),
        _ => json!({"text": text}),
    });
    let call = calls.then(|| match target {
        "anthropic-api" => json!({"type": "tool_use", "id": "call_a", "name": "weather",
                                  "input": args}),
        "converse" => json!({"toolUse": {"toolUseId": "call_a", "name": "weather",
                                         "input": args}}),
        _ => json!({"functionCall": {"name": "weather", "args": args}}),
    });
    let content: Vec<Value> = text.into_iter().chain(call).collect();
    if content.is_empty() {
        return Vec::new();
    }
    vec![match target {
        "gemini" => json!({"role": "model", "parts": content}),
        _ => json!({"role": "assistant", "content": content}),
    }]
}

/// A Responses client that was shown such reasoning and goes on at another
/// provider: the answer and its call arrive there in order, nothing is made
/// out of the reasoning, and a turn that held only reasoning is not sent.
#[tokio::test]
async fn another_provider_is_sent_the_answer_without_the_shown_reasoning() {
    const WHY: &str = "caf\u{e9} b";
    let client = Ingress::Responses;
    let thought = || json!({"reasoning_content": WHY});
    let said = || json!({"content": "x"});
    let rows = [
        ("text", vec![thought(), said()], Some("x"), false),
        (
            "text and a call",
            vec![thought(), said(), call_delta()],
            Some("x"),
            true,
        ),
        ("a call", vec![thought(), call_delta()], None, true),
        (
            "reasoning on both sides",
            vec![thought(), said(), thought(), call_delta()],
            Some("x"),
            true,
        ),
        ("reasoning alone", vec![thought()], None, false),
    ];
    let targets = [
        ("responses", responses_stream()),
        ("anthropic-api", anthropic_complete()),
        ("gemini", gemini_complete()),
        ("converse", converse_complete()),
    ];
    for (dialect, model) in DIALECTS {
        for (name, deltas, text, calls) in &rows {
            for streamed in [false, true] {
                // Arrange
                let mut message = json!({"content": text, "reasoning_content": WHY});
                if *calls {
                    message["tool_calls"] = json!([weather_call()]);
                }
                let upstream = reply(streamed, message, deltas, "stop");
                let (_, shown) = serve(&asked(client, model, streamed, upstream)).await;
                let history = history(client, &shown, streamed, *calls);
                assert!(history.to_string().contains(WHY), "{dialect} {name}");

                for (target, served) in &targets {
                    // Act
                    let session = Session::with([(*target, served.clone())]).await;
                    let (status, _) =
                        answer(&session, client, &body(client, target, &history, false)).await;

                    // Assert
                    let row = format!("{dialect} {name} streamed={streamed} -> {target}");
                    assert_eq!(status, 200, "{row}");
                    let sent = session.upstream_body(target).await;
                    assert!(!sent.to_string().contains(WHY), "{row}: {sent}");
                    let turns = ["input", "messages", "contents"]
                        .into_iter()
                        .find_map(|key| sent[key].as_array())
                        .expect("turns");
                    let is_asked = |turn: &&Value| {
                        turn["role"] == "user" || turn["type"] == "function_call_output"
                    };
                    let answered: Vec<Value> =
                        turns.iter().filter(|t| !is_asked(t)).cloned().collect();
                    assert_eq!(answered, answer_sent(target, *text, *calls), "{row}");
                }
            }
        }
    }
}

/// The wire check finds no change of such a request that was not declared.
#[tokio::test]
async fn a_joined_or_stripped_responses_history_is_declared() {
    let client = Ingress::Responses;
    let history = json!([
        user(client),
        {"type": "reasoning", "id": "rs_1", "summary": [],
         "content": [{"type": "reasoning_text", "text": "why"}]},
        {"type": "message", "role": "assistant",
         "content": [{"type": "output_text", "text": "x"}]},
        user(client),
    ]);
    let models: [Model; 4] = [deepseek, vllm, deepseek_keeping, vllm_keeping];
    for model in models {
        let request = body(client, ALIAS, &history, false);
        let upstream = chat_whole(json!({"role": "assistant", "content": "ok"}), "stop");
        let mut probe = case("declared", client, request, upstream, chat_provider);
        probe.model = model;
        probe.egress = Egress::Translation {
            provider: chat_provider,
            lane: "responses->openai-compat",
        };
        assert_eq!(undeclared(probe).await, Vec::<String>::new());
    }
}

/// A redacted Claude entry withholds the reply's Claude items from a Responses
/// client only while none was sent. Plain text beside a signed entry is shown
/// once either way: by the entry's item once that went out, else on its own.
#[tokio::test]
async fn a_late_redacted_entry_shows_no_text_twice_and_loses_none() {
    let signed = json!({"type": "reasoning.text", "index": 0, "format": "anthropic-claude-v1",
                        "text": "caf\u{e9} two", "signature": "sig"});
    let redacted = json!({"reasoning_details": [{"type": "reasoning.encrypted", "index": 1,
                          "format": "anthropic-claude-v1", "data": "ENC"}]});
    let alone = json!({"reasoning_details": [signed]});
    let both = json!({"reasoning": "caf\u{e9} two", "reasoning_details": [signed]});
    let plain = json!({"reasoning": "caf\u{e9} two"});
    let answer = json!({"content": "x"});
    let host = json!({"reasoning_details": [{"type": "reasoning.encrypted", "id": "h1",
                      "index": 2, "format": "openai-responses-v1", "encrypted_content": "E"}]});
    let rows = [
        (
            "sent at the answer, plain after",
            vec![&alone, &answer, &redacted, &plain],
        ),
        (
            "sent at the answer, plain beside",
            vec![&both, &answer, &redacted, &answer],
        ),
        (
            "sent at another reasoning item",
            vec![&both, &host, &redacted, &answer],
        ),
        (
            "held behind the open answer",
            vec![&answer, &both, &redacted, &answer],
        ),
        (
            "held while the answer goes on",
            vec![&answer, &both, &answer, &redacted, &answer],
        ),
        (
            "held behind the answer, sent at a reasoning item",
            vec![&answer, &both, &host, &redacted],
        ),
        (
            "held while only a call came",
            vec![&both, &call_delta(), &redacted, &answer],
        ),
    ]
    .map(|(name, deltas)| (name, deltas.into_iter().cloned().collect::<Vec<Value>>()));
    for (dialect, model) in [("openai", default_model as Model), DIALECTS[0], DIALECTS[1]] {
        for (name, deltas) in &rows {
            // Act
            let upstream = reply(true, json!({}), deltas, "stop");
            let (_, reply) = serve(&asked(Ingress::Responses, model, true, upstream)).await;

            // Assert
            let events = event_payloads(&reply);
            let done: Vec<&Value> = events
                .iter()
                .filter(|event| event["type"] == "response.output_item.done")
                .map(|event| &event["item"])
                .collect();
            let closing = events
                .iter()
                .find(|event| event["type"] == "response.completed");
            let closing = &closing.expect("completed")["response"]["output"];
            for (place, items) in [
                ("stream", json!(done)),
                ("closing response", closing.clone()),
            ] {
                let times = items.to_string().matches("caf\u{e9} two").count();
                assert_eq!(times, 1, "{dialect} {name}, {place}: {items}");
            }
        }
    }
}
