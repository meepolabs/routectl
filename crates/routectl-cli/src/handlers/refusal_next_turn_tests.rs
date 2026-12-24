//! What the next upstream receives when a client sends a refused turn back as
//! history. Both requests run through the real `ingress_handle` on one
//! gateway, and the history of the second is the reply the client got to the
//! first, whole or put together from its stream. Upstreams are loopback mocks.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::refusal_clients_tests::{
    Ending, TEXT, Upstream, Usage, blocks_beside_a_call, refusal_beside_a_call,
};
use super::stream_refusal_settle_tests::{
    CLEAN, REFUSAL, REFUSAL_ONLY, TEXT_THEN_REFUSAL, data_lines, responses_body, responses_wire,
};
use crate::handlers::reply_block_order_e2e_tests::Session;
use crate::handlers::reply_content_e2e_tests::{chat_reply, chat_whole, messages_reply};
use crate::handlers::zero_detection_tests::{
    anthropic_complete, converse_complete, event_payloads, sse_response,
};

/// The turns after the user's first one, as `target`'s upstream received them.
async fn history_sent_to(session: &Session, target: &str) -> Value {
    let wire = session.upstream_body(target).await;
    let turns = wire
        .get("messages")
        .or_else(|| wire.get("input"))
        .or_else(|| wire.get("contents"))
        .or_else(|| wire.pointer("/request/contents"));
    let turns = turns.and_then(Value::as_array).expect("the turns");
    json!(turns[1..])
}

/// A client that runs the call a refused reply ends on and answers it gives
/// every upstream kind the refusal text and the call paired with its result.
#[tokio::test]
async fn an_answered_call_beside_a_refusal_is_paired_on_every_next_upstream() {
    for (refusing, upstream) in [
        ("refusing-chat", Upstream::Chat),
        ("refusing-responses", Upstream::Responses),
    ] {
        for streamed in [false, true] {
            // Arrange
            let name = format!("{upstream:?}, streamed {streamed}");
            let plain = json!({"role": "assistant", "content": "ok"});
            let refused =
                refusal_beside_a_call(upstream, Ending::Stop, Usage::WithTheFinish, streamed);
            let session = Session::with([
                (refusing, refused),
                ("anthropic-api", anthropic_complete()),
                ("chat", chat_whole(plain, "stop")),
                ("responses", sse_response(responses_wire(CLEAN))),
            ])
            .await;
            let ask = json!({"role": "user", "content": "hi"});
            let first = session.client_bytes(refusing, json!([ask]), streamed).await;
            let (blocks, stop, _) = messages_reply(&first, streamed);
            assert_eq!(stop, "tool_use", "{name}");
            let call = blocks.iter().find(|block| block["type"] == "tool_use");
            let answered = call.expect("a call to run")["id"].clone();
            let result = json!({"type": "tool_result", "tool_use_id": answered, "content": "19 C"});
            let history = json!([
                ask,
                {"role": "assistant", "content": blocks},
                {"role": "user", "content": [result]},
            ]);

            // Act
            for target in ["anthropic-api", "chat", "responses"] {
                session.reply(target, history.clone()).await;
            }

            // Assert
            assert_eq!(
                history_sent_to(&session, "anthropic-api").await,
                json!([
                    {"role": "assistant", "content": blocks_beside_a_call()},
                    {"role": "user", "content": [result]},
                ]),
                "{name}, to Anthropic"
            );
            assert_eq!(
                history_sent_to(&session, "chat").await,
                json!([
                    {"role": "assistant", "content": [
                        {"type": "text", "text": TEXT}, {"type": "text", "text": REFUSAL}],
                     "tool_calls": [{"id": "call_1", "type": "function",
                                     "function": {"name": "look", "arguments": r#"{"q":1}"#}}]},
                    {"role": "tool", "tool_call_id": "call_1", "content": "19 C"},
                ]),
                "{name}, to Chat"
            );
            assert_eq!(
                history_sent_to(&session, "responses").await,
                json!([
                    {"type": "message", "role": "assistant", "content": [
                        {"type": "output_text", "text": TEXT},
                        {"type": "output_text", "text": REFUSAL}]},
                    {"type": "function_call", "call_id": "call_1", "name": "look",
                     "arguments": r#"{"q":1}"#},
                    {"type": "function_call_output", "call_id": "call_1", "output": "19 C"},
                ]),
                "{name}, to Responses"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// A Chat client's history
// ---------------------------------------------------------------------------

const ARGUMENTS: &str = r#"{"q":1}"#;

/// The wire format a target's upstream takes history in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Chat,
    Messages,
    Converse,
    Responses,
    Gemini,
}

const TARGETS: [(&str, Format); 10] = [
    ("chat", Format::Chat),
    ("chat-mantle", Format::Chat),
    ("anthropic-api", Format::Messages),
    ("anthropic-api-mantle", Format::Messages),
    ("invoke", Format::Messages),
    ("converse", Format::Converse),
    ("responses", Format::Responses),
    ("responses-mantle", Format::Responses),
    ("gemini", Format::Gemini),
    ("cloud-code", Format::Gemini),
];

impl Format {
    /// A plain answer in this format.
    fn reply(self) -> ResponseTemplate {
        match self {
            Self::Chat => chat_whole(json!({"role": "assistant", "content": "ok"}), "stop"),
            Self::Messages => anthropic_complete(),
            Self::Converse => converse_complete(),
            Self::Responses => sse_response(responses_wire(CLEAN)),
            Self::Gemini => ResponseTemplate::new(200).set_body_json(json!({
                "candidates": [{"index": 0, "finishReason": "STOP",
                                "content": {"role": "model", "parts": [{"text": "ok"}]}}],
                "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1,
                                  "totalTokenCount": 4}})),
        }
    }

    /// [`Self::text_blocks`], with a lone text as a plain string where the
    /// format has that form.
    fn texts(self, texts: &[&str]) -> Vec<Value> {
        match (self, texts) {
            (Self::Chat | Self::Messages, [text]) => {
                vec![json!({"role": "assistant", "content": text})]
            }
            _ => self.text_blocks(texts),
        }
    }

    /// An assistant turn of `texts`, each a block of its own, in this format.
    fn text_blocks(self, texts: &[&str]) -> Vec<Value> {
        match self {
            Self::Chat | Self::Messages => {
                let blocks: Vec<_> = texts
                    .iter()
                    .map(|text| json!({"type": "text", "text": text}))
                    .collect();
                vec![json!({"role": "assistant", "content": blocks})]
            }
            Self::Converse => vec![json!({"role": "assistant", "content": plain_texts(texts)})],
            Self::Responses => {
                let parts: Vec<_> = texts
                    .iter()
                    .map(|text| json!({"type": "output_text", "text": text}))
                    .collect();
                vec![json!({"type": "message", "role": "assistant", "content": parts})]
            }
            Self::Gemini => vec![json!({"role": "model", "parts": plain_texts(texts)})],
        }
    }

    /// [`Self::texts`] with the call after them, and the answer to the call.
    fn texts_and_answered_call(self, texts: &[&str]) -> Vec<Value> {
        let mut turns = self.texts(texts);
        match self {
            Self::Chat => {
                turns[0]["tool_calls"] = json!([{"id": "call_1", "type": "function",
                    "function": {"name": "look", "arguments": ARGUMENTS}}]);
                turns.push(json!({"role": "tool", "tool_call_id": "call_1", "content": "19 C"}));
            }
            Self::Messages => {
                push(
                    &mut turns[0]["content"],
                    json!({"type": "tool_use", "id": "call_1", "name": "look", "input": {"q": 1}}),
                );
                turns.push(json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_1", "content": "19 C"}]}));
            }
            Self::Converse => {
                push(
                    &mut turns[0]["content"],
                    json!({"toolUse": {"toolUseId": "call_1", "name": "look", "input": {"q": 1}}}),
                );
                turns.push(json!({"role": "user", "content": [
                    {"toolResult": {"toolUseId": "call_1", "content": [{"text": "19 C"}]}}]}));
            }
            Self::Responses => turns.extend([
                json!({"type": "function_call", "call_id": "call_1", "name": "look",
                       "arguments": ARGUMENTS}),
                json!({"type": "function_call_output", "call_id": "call_1", "output": "19 C"}),
            ]),
            Self::Gemini => {
                push(
                    &mut turns[0]["parts"],
                    json!({"functionCall": {"name": "look", "args": {"q": 1}}}),
                );
                turns.push(json!({"role": "user", "parts": [
                    {"functionResponse": {"name": "look", "response": {"content": "19 C"}}}]}));
            }
        }
        turns
    }
}

fn plain_texts(texts: &[&str]) -> Vec<Value> {
    texts.iter().map(|text| json!({"text": text})).collect()
}

fn push(blocks: &mut Value, block: Value) {
    blocks.as_array_mut().expect("blocks").push(block);
}

/// The assistant message a Chat client holds after a reply: the one of a
/// whole reply, or the deltas of a stream put together.
fn assistant_message(client: &[u8], streamed: bool) -> Value {
    if !streamed {
        let reply: Value = serde_json::from_slice(client).expect("completion");
        return reply["choices"][0]["message"].clone();
    }
    let said = |member: &str| -> Value {
        let text: String = event_payloads(client)
            .iter()
            .filter_map(|chunk| chunk["choices"][0]["delta"][member].as_str())
            .collect();
        if text.is_empty() {
            Value::Null
        } else {
            json!(text)
        }
    };
    let mut message = json!({"role": "assistant", "content": said("content")});
    if said("refusal").is_string() {
        message["refusal"] = said("refusal");
    }
    let calls: Vec<_> = chat_reply(client, true)
        .calls
        .iter()
        .map(|(id, name, arguments)| {
            json!({"id": id, "type": "function",
                   "function": {"name": name, "arguments": arguments}})
        })
        .collect();
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    message
}

/// The history each target receives when a Chat client sends back the turn
/// it got as `refusing` answered with `answer`.
async fn echoed_by_a_chat_client(
    refusing: &'static str,
    answer: ResponseTemplate,
    streamed: bool,
) -> (Value, Vec<(&'static str, Format, Value)>) {
    let targets = TARGETS.map(|(target, format)| (target, format.reply()));
    let session = Session::with(std::iter::once((refusing, answer)).chain(targets)).await;
    let ask = json!({"role": "user", "content": "hi"});
    let first = session
        .chat_client_bytes(refusing, &json!([ask]), streamed)
        .await;
    let turn = assistant_message(&first, streamed);
    let next = match turn["tool_calls"][0]["id"].as_str() {
        Some(id) => json!({"role": "tool", "tool_call_id": id, "content": "19 C"}),
        None => json!({"role": "user", "content": "next"}),
    };
    let sent = json!([ask, turn, next]);
    let mut received = Vec::new();
    for (target, format) in TARGETS {
        session.chat_client_bytes(target, &sent, false).await;
        received.push((target, format, history_sent_to(&session, target).await));
    }
    (json!([turn, next]), received)
}

/// A refused turn a Chat client sends back reaches an upstream of another
/// format as assistant text of its own, once, after the turn's text and
/// before its call. A Chat upstream gets the turn as the client sent it, and
/// a turn without a refusal is the control.
#[tokio::test]
async fn a_refusal_in_a_chat_clients_history_reaches_every_upstream_format() {
    let mut failures = Vec::new();
    for (refusing, upstream) in [
        ("refusing-chat", Upstream::Chat),
        ("refusing-responses", Upstream::Responses),
    ] {
        for streamed in [false, true] {
            let whole = |reply| upstream.answer(reply, Ending::Stop, streamed);
            let beside_a_call =
                refusal_beside_a_call(upstream, Ending::Stop, Usage::WithTheFinish, streamed);
            let rows: [(&str, ResponseTemplate, &[&str]); 4] = [
                ("no refusal (control)", whole(CLEAN), &[TEXT]),
                ("refusal alone", whole(REFUSAL_ONLY), &[REFUSAL]),
                ("after text", whole(TEXT_THEN_REFUSAL), &[TEXT, REFUSAL]),
                ("beside a call", beside_a_call, &[TEXT, REFUSAL]),
            ];
            for (row, answer, texts) in rows {
                // Act
                let (sent, received) = echoed_by_a_chat_client(refusing, answer, streamed).await;

                // Assert
                for (target, format, got) in received {
                    let want = match format {
                        Format::Chat => sent.clone(),
                        _ if sent[1]["role"] == "tool" => {
                            json!(format.texts_and_answered_call(texts))
                        }
                        _ => json!(format.texts(texts)),
                    };
                    let got = if sent[1]["role"] == "tool" || format == Format::Chat {
                        got
                    } else {
                        json!([got[0]])
                    };
                    if got != want {
                        failures.push(format!(
                            "{upstream:?}, streamed {streamed}, {row}, to {target}: \
                             {got}\n  want {want}"
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `refusal` is no member of the Messages dialect and no reply to a Messages
/// client holds one, so a turn that carries it goes out as it does without it.
#[tokio::test]
async fn a_refusal_member_a_messages_client_writes_is_not_sent_as_text() {
    let targets = TARGETS
        .into_iter()
        .filter(|(target, _)| ["anthropic-api", "converse", "gemini"].contains(target));
    for (target, format) in targets {
        // Arrange
        let session = Session::with([(target, format.reply())]).await;
        let history = json!([
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": TEXT, "refusal": REFUSAL},
            {"role": "user", "content": "next"},
        ]);

        // Act
        session.reply(target, history).await;

        // Assert
        let got = history_sent_to(&session, target).await;
        assert_eq!(json!([got[0]]), json!(format.texts(&[TEXT])), "{target}");
    }
}

// ---------------------------------------------------------------------------
// A Responses client's history
// ---------------------------------------------------------------------------

/// A Responses upstream's reply whose refusal part comes before its text.
fn refusal_before_text() -> ResponseTemplate {
    let refusal = json!({"type": "refusal", "refusal": REFUSAL});
    let text = json!({"type": "output_text", "text": TEXT, "annotations": []});
    let item = |status: &str, content: Value| {
        json!({"type": "message", "id": "msg_1", "role": "assistant", "status": status,
               "content": content})
    };
    let done = item("completed", json!([refusal, text]));
    let mut finished = responses_body(CLEAN, "completed");
    finished["output"] = json!([done]);
    let at = |kind: &str, part: usize, members: Value| {
        let mut event = json!({"type": kind, "output_index": 0, "item_id": "msg_1",
                               "content_index": part});
        let members = members.as_object().expect("members").clone();
        event.as_object_mut().expect("event").extend(members);
        event
    };
    sse_response(data_lines(&[
        json!({"type": "response.created", "response": responses_body(CLEAN, "in_progress")}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": item("in_progress", json!([]))}),
        at(
            "response.content_part.added",
            0,
            json!({"part": {"type": "refusal", "refusal": ""}}),
        ),
        at("response.refusal.delta", 0, json!({"delta": REFUSAL})),
        at("response.refusal.done", 0, json!({"refusal": REFUSAL})),
        at("response.output_text.delta", 1, json!({"delta": TEXT})),
        json!({"type": "response.output_item.done", "output_index": 0, "item": done}),
        json!({"type": "response.completed", "response": finished}),
    ]))
}

/// The output items a Responses client holds after a reply.
fn output_items(client: &[u8], streamed: bool) -> Vec<Value> {
    let response = if streamed {
        let last = event_payloads(client).pop().expect("a terminal event");
        assert_eq!(last["type"], "response.completed");
        last["response"].clone()
    } else {
        serde_json::from_slice(client).expect("response")
    };
    response["output"].as_array().expect("output").clone()
}

fn user_item(text: &str) -> Value {
    json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]})
}

/// The assistant turns, or everything after the user's first turn when the
/// history holds a call.
fn compared(turns: Vec<Value>, has_call: bool) -> Value {
    let is_said = |turn: &Value| turn["role"] == "assistant" || turn["role"] == "model";
    json!(
        turns
            .into_iter()
            .filter(|turn| has_call || is_said(turn))
            .collect::<Vec<_>>()
    )
}

/// One history of a Responses client that is refused `refusals` times: the
/// items it sends after the first one, and what each target receives.
async fn echoed_by_a_responses_client(
    refusing: &'static str,
    answer: ResponseTemplate,
    refusals: usize,
    streamed: bool,
) -> (Vec<Value>, Vec<(&'static str, Format, Value)>) {
    let targets = TARGETS.map(|(target, format)| (target, format.reply()));
    let session = Session::with(std::iter::once((refusing, answer)).chain(targets)).await;
    let mut sent = vec![user_item("hi")];
    for _ in 0..refusals {
        let reply = session
            .responses_client_bytes(refusing, &json!(sent), streamed)
            .await;
        let items = output_items(&reply, streamed);
        let call = items.iter().find(|item| item["type"] == "function_call");
        let next = call.map_or_else(
            || user_item("next"),
            |call| {
                json!({"type": "function_call_output", "call_id": call["call_id"],
                       "output": "19 C"})
            },
        );
        sent.extend(items);
        sent.push(next);
    }
    let mut received = Vec::new();
    for (target, format) in TARGETS {
        session
            .responses_client_bytes(target, &json!(sent), false)
            .await;
        received.push((target, format, history_sent_to(&session, target).await));
    }
    sent.remove(0);
    (sent, received)
}

/// A refused turn a Responses client sends back reaches an upstream of
/// another format, and Responses on Mantle, as assistant text of its own,
/// once, at the place of its part and before the turn's call. A Responses
/// upstream gets the items as the client sent them, and a turn without a
/// refusal is the control.
#[tokio::test]
async fn a_refusal_in_a_responses_clients_history_reaches_every_upstream_format() {
    let mut failures = Vec::new();
    for (refusing, upstream) in [
        ("refusing-chat", Upstream::Chat),
        ("refusing-responses", Upstream::Responses),
    ] {
        for streamed in [false, true] {
            let whole = |reply| upstream.answer(reply, Ending::Stop, streamed);
            let beside_a_call =
                refusal_beside_a_call(upstream, Ending::Stop, Usage::WithTheFinish, streamed);
            let mut rows: Vec<(&str, ResponseTemplate, usize, &[&str])> = vec![
                ("no refusal (control)", whole(CLEAN), 1, &[TEXT]),
                ("refusal alone", whole(REFUSAL_ONLY), 1, &[REFUSAL]),
                ("after text", whole(TEXT_THEN_REFUSAL), 1, &[TEXT, REFUSAL]),
                ("beside a call", beside_a_call, 1, &[TEXT, REFUSAL]),
                (
                    "several refused turns",
                    whole(TEXT_THEN_REFUSAL),
                    2,
                    &[TEXT, REFUSAL],
                ),
            ];
            if upstream == Upstream::Responses {
                rows.push(("before text", refusal_before_text(), 1, &[REFUSAL, TEXT]));
            }
            for (row, answer, refusals, texts) in rows {
                // Act
                let (sent, received) =
                    echoed_by_a_responses_client(refusing, answer, refusals, streamed).await;

                // Assert
                let has_call = sent.iter().any(|item| item["type"] == "function_call");
                for (target, format, got) in received {
                    let want = if target == "responses" {
                        compared(sent.clone(), has_call)
                    } else if has_call {
                        json!(format.texts_and_answered_call(texts))
                    } else {
                        json!(vec![format.text_blocks(texts); refusals].concat())
                    };
                    let got = got.as_array().expect("turns").clone();
                    let got = compared(got, has_call);
                    if got != want {
                        failures.push(format!(
                            "{upstream:?}, streamed {streamed}, {row}, to {target}: \
                             {got}\n  want {want}"
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A `refusal` part a Chat client writes inside `content` reaches a Chat
/// upstream as written.
#[tokio::test]
async fn a_refusal_part_a_chat_client_writes_reaches_a_chat_upstream_as_written() {
    for target in ["chat", "chat-mantle"] {
        // Arrange
        let session = Session::with([(target, Format::Chat.reply())]).await;
        let history = json!([
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [
                {"type": "text", "text": TEXT}, {"type": "refusal", "refusal": REFUSAL}]},
            {"role": "user", "content": "next"},
        ]);

        // Act
        session.chat_client_bytes(target, &history, false).await;

        // Assert
        let got = history_sent_to(&session, target).await;
        assert_eq!(got[0], history[1], "{target}");
    }
}
