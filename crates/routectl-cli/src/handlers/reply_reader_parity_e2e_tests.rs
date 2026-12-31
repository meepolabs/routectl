//! One answer, sent whole and as a stream, leaves each client with the same
//! text, thinking, calls, finish and usage, on every provider format. Where
//! the two are meant to differ, the difference is a named row. Every case runs
//! through the real `ingress_handle`. Upstreams are loopback mocks; no test
//! leaves the host.

use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::http::StatusCode;
use routectl_router::ProviderEntry;
use serde_json::{Value, json};
use wiremock::{MockServer, ResponseTemplate};

use super::ingress_handle::ingress_handle;
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    PARIS, TEXT, THOUGHT, chat_body, chat_chunk, chat_reply, messages_body, messages_frames,
    messages_reply, named_sse, received, request, responses_reply, text_block, tool_use_blocks,
};
use super::reply_lane_content_e2e_tests::{MessagesLane, item_added, item_done};
use super::stream_tool_identity_slot_tests::chain_router;
use super::stream_tool_identity_tests::{ALIAS as CHAIN, converse_frame, mock_upstream};
use super::zero_detection_tests::{
    BedrockShape, Case, Ingress, UPSTREAM, bedrock_case, case, chat_provider, deepseek_model,
    event_payloads, json_headers, responses_provider, sse, sse_response,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

/// Shaped as a real Claude signature, so a Claude target is sent it back.
const SIGNATURE: &str = "EgVzaWcxMQ==";

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Messages(MessagesLane),
    Converse,
    Chat,
    Responses,
    Gemini,
}

const FORMATS: [Format; 6] = [
    Format::Messages(MessagesLane::AnthropicApi),
    Format::Messages(MessagesLane::BedrockInvoke),
    Format::Converse,
    Format::Chat,
    Format::Responses,
    Format::Gemini,
];

impl Format {
    /// Whether its thinking is Claude's, which carries a signature.
    const fn is_claude(self) -> bool {
        matches!(self, Self::Messages(_) | Self::Converse)
    }

    /// `client` asking a provider of this format, which answers `thinking`,
    /// then [`TEXT`], then the Paris call.
    fn case(self, client: Ingress, streamed: bool, thinking: Thinking) -> Case {
        let body = request(client, streamed);
        match self {
            Self::Messages(lane) => {
                let blocks = [thinking.block(), text_block(), paris_block()];
                let stop = ("tool_use", Value::Null);
                let whole = messages_body(&blocks, stop.clone());
                lane.answering(client, streamed, &whole, &messages_frames(&blocks, stop))
            }
            Self::Converse => {
                let reply = converse_answer(streamed, thinking);
                let mut probe = bedrock_case("converse", BedrockShape::Converse, body, reply);
                probe.ingress = client;
                probe
            }
            Self::Chat => {
                let reply = chat_answer(streamed);
                let mut probe = case("chat", client, body, reply, chat_provider);
                probe.model = deepseek_model;
                probe
            }
            Self::Responses => case(
                "responses",
                client,
                body,
                responses_answer(),
                responses_provider,
            ),
            Self::Gemini => case(
                "gemini",
                client,
                body,
                gemini_answer(streamed),
                gemini_provider,
            ),
        }
    }
}

fn gemini_provider(base: &str) -> ProviderEntry {
    ProviderEntry::gemini(crate::test_secret::file_ref("k")).with_base_url(base)
}

/// A Claude thinking block's text and signature, as the provider sends them.
#[derive(Clone, Copy, Debug)]
struct Thinking {
    text: &'static str,
    signature: Option<&'static str>,
}

const SIGNED: Thinking = Thinking {
    text: THOUGHT,
    signature: Some(SIGNATURE),
};
const UNSIGNED: Thinking = Thinking {
    text: THOUGHT,
    signature: None,
};
const BLANK: Thinking = Thinking {
    text: "",
    signature: None,
};

impl Thinking {
    fn block(self) -> Value {
        let mut block = json!({"type": "thinking", "thinking": self.text});
        if let Some(signature) = self.signature {
            block["signature"] = json!(signature);
        }
        block
    }
}

fn paris_block() -> Value {
    let [paris, _] = tool_use_blocks();
    paris
}

// ---------------------------------------------------------------------------
// The answer in each format, whole and streamed
// ---------------------------------------------------------------------------

fn converse_answer(streamed: bool, thinking: Thinking) -> ResponseTemplate {
    let usage = json!({"inputTokens": 3, "outputTokens": 9, "totalTokens": 12});
    if !streamed {
        let mut reasoning = json!({"text": thinking.text});
        if let Some(signature) = thinking.signature {
            reasoning["signature"] = json!(signature);
        }
        return ResponseTemplate::new(200).set_body_json(json!({
            "output": {"message": {"role": "assistant", "content": [
                {"reasoningContent": {"reasoningText": reasoning}},
                {"text": TEXT},
                {"toolUse": {"toolUseId": "call_a", "name": "weather",
                             "input": {"city": "Paris"}}}]}},
            "stopReason": "tool_use", "usage": usage, "metrics": {"latencyMs": 1}}));
    }
    let delta = |index: u64, delta: Value| {
        let payload = json!({"contentBlockIndex": index, "delta": delta});
        ("contentBlockDelta", payload)
    };
    let stop = |index: u64| ("contentBlockStop", json!({"contentBlockIndex": index}));
    let signed = thinking
        .signature
        .map(|signature| delta(0, json!({"reasoningContent": {"signature": signature}})));
    let mut frames = vec![
        ("messageStart", json!({"role": "assistant"})),
        delta(0, json!({"reasoningContent": {"text": thinking.text}})),
    ];
    frames.extend(signed);
    frames.extend([
        stop(0),
        delta(1, json!({"text": TEXT})),
        stop(1),
        (
            "contentBlockStart",
            json!({"contentBlockIndex": 2,
                   "start": {"toolUse": {"toolUseId": "call_a", "name": "weather"}}}),
        ),
        delta(2, json!({"toolUse": {"input": PARIS}})),
        stop(2),
        ("messageStop", json!({"stopReason": "tool_use"})),
        (
            "metadata",
            json!({"usage": usage, "metrics": {"latencyMs": 1}}),
        ),
    ]);
    let wire: Vec<u8> = frames
        .iter()
        .flat_map(|(kind, payload)| converse_frame(kind, payload))
        .collect();
    ResponseTemplate::new(200).set_body_raw(wire, "application/vnd.amazon.eventstream")
}

fn chat_answer(streamed: bool) -> ResponseTemplate {
    chat_answer_with(streamed, |_| {})
}

/// The Chat answer after `edit` has changed its body, or each of its chunks.
fn chat_answer_with(streamed: bool, edit: fn(&mut Value)) -> ResponseTemplate {
    let mut call = json!({"id": "call_a", "type": "function",
                          "function": {"name": "weather", "arguments": PARIS}});
    if !streamed {
        let mut body = chat_body(
            json!({"role": "assistant", "reasoning_content": THOUGHT, "content": TEXT,
                   "tool_calls": [call]}),
            "tool_calls",
        );
        edit(&mut body);
        return ResponseTemplate::new(200).set_body_json(body);
    }
    call["index"] = json!(0);
    let mut usage = chat_chunk(json!({}), None);
    usage.1["choices"] = json!([]);
    usage.1["usage"] = json!({"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4});
    let mut frames = [
        chat_chunk(
            json!({"role": "assistant", "reasoning_content": THOUGHT}),
            None,
        ),
        chat_chunk(json!({"content": TEXT}), None),
        chat_chunk(json!({"tool_calls": [call]}), None),
        chat_chunk(json!({}), Some("tool_calls")),
        usage,
    ];
    for (_, chunk) in &mut frames {
        edit(chunk);
    }
    sse_response(sse(&frames, true))
}

/// The provider is asked for a stream in both modes.
fn responses_answer() -> ResponseTemplate {
    let response = |status: &str, output: Value| {
        json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
               "model": UPSTREAM, "status": status, "output": output,
               "usage": {"input_tokens": 3, "output_tokens": 9, "total_tokens": 12}})
    };
    let reasoning = json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "sealed",
                           "summary": [{"type": "summary_text", "text": THOUGHT}]});
    let message = json!({"type": "message", "id": "msg_1", "role": "assistant",
        "status": "completed",
        "content": [{"type": "output_text", "text": TEXT, "annotations": []}]});
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_a",
                      "name": "weather", "arguments": PARIS});
    let opened = |item: &Value, member: &str, value: Value| {
        let mut item = item.clone();
        item[member] = value;
        item
    };
    named_sse(&[
        json!({"type": "response.created", "response": response("in_progress", json!([]))}),
        item_added(0, opened(&reasoning, "summary", json!([]))),
        json!({"type": "response.reasoning_summary_text.delta", "output_index": 0,
               "item_id": "rs_1", "summary_index": 0, "delta": THOUGHT}),
        item_done(0, &reasoning),
        item_added(1, opened(&message, "content", json!([]))),
        json!({"type": "response.output_text.delta", "output_index": 1, "content_index": 0,
               "item_id": "msg_1", "delta": TEXT}),
        item_done(1, &message),
        item_added(2, opened(&call, "arguments", json!(""))),
        json!({"type": "response.function_call_arguments.delta", "output_index": 2,
               "item_id": "fc_1", "delta": PARIS}),
        item_done(2, &call),
        json!({"type": "response.completed",
               "response": response("completed", json!([reasoning, message, call]))}),
    ])
}

fn gemini_answer(streamed: bool) -> ResponseTemplate {
    let parts = [
        json!({"text": THOUGHT, "thought": true}),
        json!({"text": TEXT}),
        json!({"functionCall": {"name": "weather", "args": {"city": "Paris"}}}),
    ];
    let event = |parts: &[Value], is_last: bool| {
        let mut event = json!({"modelVersion": UPSTREAM, "responseId": "r", "candidates": [
            {"index": 0, "content": {"role": "model", "parts": parts}}]});
        if is_last {
            event["candidates"][0]["finishReason"] = json!("STOP");
            event["usageMetadata"] = json!({"promptTokenCount": 3, "candidatesTokenCount": 9,
                                            "totalTokenCount": 12});
        }
        event
    };
    if !streamed {
        return ResponseTemplate::new(200).set_body_json(event(&parts, true));
    }
    let frames: Vec<(Option<&str>, Value)> = parts
        .iter()
        .enumerate()
        .map(|(at, part)| (None, event(std::slice::from_ref(part), at == 2)))
        .collect();
    sse_response(sse(&frames, false))
}

// ---------------------------------------------------------------------------
// What a client holds
// ---------------------------------------------------------------------------

/// A reply as its client holds it, in one form for every client dialect.
#[derive(Clone, Debug, PartialEq)]
struct Held {
    thinking: String,
    /// The signature member of each thinking entry that has one, as sent.
    signatures: Vec<Value>,
    text: String,
    /// Name and arguments of each call. Gemini names no call id.
    calls: Vec<(String, Value)>,
    finish: Value,
    usage: Value,
}

impl Held {
    fn read(client: Ingress, body: &[u8], streamed: bool) -> Self {
        match client {
            Ingress::Anthropic => Self::of_messages(messages_reply(body, streamed)),
            Ingress::Chat => Self::of_chat(body, streamed),
            Ingress::Responses => Self::of_responses(responses_reply(body, streamed)),
        }
    }

    fn of_messages((blocks, finish, usage): (Vec<Value>, Value, Value)) -> Self {
        Self {
            thinking: joined(&blocks, "/thinking"),
            signatures: members(&blocks, "signature"),
            text: joined(&blocks, "/text"),
            calls: blocks
                .iter()
                .filter(|block| block["type"] == "tool_use")
                .map(|block| (string(&block["name"]), block["input"].clone()))
                .collect(),
            finish,
            usage,
        }
    }

    fn of_chat(body: &[u8], streamed: bool) -> Self {
        let reply = chat_reply(body, streamed);
        Self {
            thinking: joined(&reply.details, "/text"),
            signatures: members(&reply.details, "signature"),
            text: reply.content,
            calls: reply
                .calls
                .into_iter()
                .map(|(_, name, arguments)| (name, parsed(&arguments)))
                .collect(),
            finish: reply.finish,
            usage: reply.usage,
        }
    }

    fn of_responses((items, finish, usage): (Vec<Value>, Value, Value)) -> Self {
        let (reasoning, answer): (Vec<Value>, Vec<Value>) = items
            .iter()
            .cloned()
            .partition(|item| item["type"] == "reasoning");
        Self {
            thinking: joined(&reasoning, "/summary/0/text")
                + &joined(&reasoning, "/content/0/text"),
            signatures: members(&items, "encrypted_content"),
            text: joined(&answer, "/content/0/text"),
            calls: items
                .iter()
                .filter(|item| item["type"] == "function_call")
                .map(|item| (string(&item["name"]), parsed(&string(&item["arguments"]))))
                .collect(),
            finish,
            usage,
        }
    }
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn parsed(arguments: &str) -> Value {
    serde_json::from_str(arguments).expect("whole arguments")
}

fn joined(entries: &[Value], pointer: &str) -> String {
    let texts = entries.iter().filter_map(|entry| entry.pointer(pointer));
    texts.filter_map(Value::as_str).collect()
}

fn members(entries: &[Value], name: &str) -> Vec<Value> {
    let found = entries.iter().filter_map(|entry| entry.get(name));
    found.cloned().collect()
}

/// What `client` holds of the answer in `format`, whole and streamed.
async fn both(format: Format, client: Ingress, thinking: Thinking) -> [Held; 2] {
    let whole = received(&format.case(client, false, thinking)).await;
    let streamed = received(&format.case(client, true, thinking)).await;
    [
        Held::read(client, &whole, false),
        Held::read(client, &streamed, true),
    ]
}

/// The parts of the answer no row changes.
fn assert_answer(held: &Held, client: Ingress, row: &str) {
    assert_eq!(held.text, TEXT, "{row}");
    let paris = ("weather".to_owned(), json!({"city": "Paris"}));
    assert_eq!(held.calls, [paris], "{row}");
    let finish = match client {
        Ingress::Anthropic => "tool_use",
        Ingress::Chat => "tool_calls",
        Ingress::Responses => "completed",
    };
    assert_eq!(held.finish, finish, "{row}");
    let input = match client {
        Ingress::Chat => "prompt_tokens",
        Ingress::Anthropic | Ingress::Responses => "input_tokens",
    };
    assert_eq!(held.usage[input], 3, "{row}");
}

// ---------------------------------------------------------------------------
// Cases
// ---------------------------------------------------------------------------

/// Signed Claude thinking, and the thinking of every other format.
#[tokio::test]
async fn a_whole_and_a_streamed_answer_leave_every_client_with_the_same_reply() {
    for format in FORMATS {
        for client in CLIENTS {
            // Act
            let [whole, streamed] = both(format, client, SIGNED).await;

            // Assert
            let row = format!("{format:?} to {client:?}");
            assert_answer(&whole, client, &row);
            // A Responses client is sent OpenAI's own reasoning, Claude's with
            // a signature, and what a Chat provider's dialect lifts.
            let is_sent = client != Ingress::Responses
                || format.is_claude()
                || matches!(format, Format::Responses | Format::Chat);
            assert_eq!(whole.thinking, if is_sent { THOUGHT } else { "" }, "{row}");
            assert_eq!(whole, streamed, "{row}");
        }
    }
}

/// Thinking without a signature reaches the client with its text. The rows
/// name each place where a whole reply and a stream are meant to differ.
#[tokio::test]
async fn unsigned_thinking_reaches_the_client_whole_as_it_does_in_a_stream() {
    // A stream closes the block with an empty signature; a whole reply has
    // only the members the provider sent. Neither makes up a signature.
    let stream_closes_with_empty = vec![json!("")];
    // The Converse reader hands a Chat client the absent member as null.
    let null_from_converse = vec![Value::Null];
    for format in FORMATS.into_iter().filter(|format| format.is_claude()) {
        let whole_to_chat = if format == Format::Converse {
            null_from_converse.clone()
        } else {
            Vec::new()
        };
        // (client, thinking, signatures of a whole reply, of a stream)
        let rows = [
            (
                Ingress::Anthropic,
                THOUGHT,
                Vec::new(),
                stream_closes_with_empty.clone(),
            ),
            (
                Ingress::Chat,
                THOUGHT,
                whole_to_chat,
                stream_closes_with_empty.clone(),
            ),
            // Nothing could replay it, and the item would come back looking
            // like OpenAI's own reasoning, so it is not sent in either mode.
            (Ingress::Responses, "", Vec::new(), Vec::new()),
        ];
        for (client, thinking, whole_signatures, stream_signatures) in rows {
            // Act
            let [whole, streamed] = both(format, client, UNSIGNED).await;

            // Assert
            let row = format!("{format:?} to {client:?}");
            assert_answer(&whole, client, &row);
            assert_eq!(whole.thinking, thinking, "{row}");
            assert_eq!(whole.signatures, whole_signatures, "{row}");
            let expected = Held {
                signatures: stream_signatures,
                ..whole
            };
            assert_eq!(streamed, expected, "{row}");
        }
    }
}

/// Thinking with neither text nor signature is left out, whole and streamed.
#[tokio::test]
async fn a_blank_thinking_block_is_left_out_whole_and_streamed() {
    for lane in MessagesLane::ALL {
        for streamed in [false, true] {
            // Arrange
            let probe = Format::Messages(lane).case(Ingress::Anthropic, streamed, BLANK);

            // Act
            let (blocks, _, _) = messages_reply(&received(&probe).await, streamed);

            // Assert
            assert_eq!(
                blocks,
                [text_block(), paris_block()],
                "{lane:?}, streamed={streamed}"
            );
        }
    }
}

/// Azure OpenAI's asynchronous content filter sends its annotations, and a
/// `content_filter` finish, on choices without a `delta`.
fn annotated(finish: Value) -> (Option<&'static str>, Value) {
    (
        None,
        json!({"id": "", "object": "", "created": 0, "model": "", "usage": null,
               "choices": [{"index": 0, "finish_reason": finish,
                            "content_filter_results": {"hate": {"filtered": false}},
                            "content_filter_offsets": {"check_offset": 44}}]}),
    )
}

#[tokio::test]
async fn a_chat_stream_choice_without_a_delta_does_not_end_the_stream() {
    let rows = [
        (
            "annotation, then a stop",
            vec![
                annotated(Value::Null),
                chat_chunk(json!({}), Some("stop")),
                annotated(Value::Null),
            ],
            ["end_turn", "stop", "completed"],
        ),
        (
            "filtered",
            vec![annotated(json!("content_filter"))],
            ["refusal", "content_filter", "incomplete"],
        ),
    ];
    for (name, ending, finishes) in rows {
        for (client, finish) in CLIENTS.into_iter().zip(finishes) {
            // Arrange
            let mut frames = vec![chat_chunk(
                json!({"role": "assistant", "content": TEXT}),
                None,
            )];
            frames.extend(ending.clone());
            let reply = sse_response(sse(&frames, true));
            let probe = case(name, client, request(client, true), reply, chat_provider);

            // Act
            let held = Held::read(client, &received(&probe).await, true);

            // Assert
            assert_eq!(
                (held.text.as_str(), held.finish),
                (TEXT, json!(finish)),
                "{name}, {client:?}"
            );
        }
    }
}

/// The message or delta of each choice of `reply`.
fn each_message(reply: &mut Value, edit: impl Fn(&mut Value)) {
    for choice in reply["choices"].as_array_mut().into_iter().flatten() {
        for name in ["message", "delta"] {
            if let Some(message) = choice.get_mut(name) {
                edit(message);
            }
        }
    }
}

fn null_reasoning_details(reply: &mut Value) {
    each_message(reply, |message| message["reasoning_details"] = Value::Null);
}

/// Sets to `null` what the answer can do without: the members it does not
/// have, those that name the first choice or the reply, an empty delta, and
/// an empty list of choices in a chunk.
fn null_all_it_can_do_without(reply: &mut Value) {
    each_message(reply, |message| {
        if message.as_object().is_some_and(serde_json::Map::is_empty) {
            *message = Value::Null;
            return;
        }
        for name in [
            "role",
            "content",
            "refusal",
            "reasoning_details",
            "tool_calls",
        ] {
            if message.get(name).is_none_or(Value::is_null) {
                message[name] = Value::Null;
            }
        }
    });
    for choice in reply["choices"].as_array_mut().into_iter().flatten() {
        choice["index"] = Value::Null;
        choice["matched_stop_sequence"] = Value::Null;
    }
    if reply["choices"] == json!([]) {
        reply["choices"] = Value::Null;
    }
    if reply["usage"].is_object() {
        for name in [
            "reasoning_tokens",
            "cache_read_input_tokens",
            "cache_creation",
        ] {
            reply["usage"][name] = Value::Null;
        }
    }
    for name in ["id", "model", "created"] {
        reply[name] = Value::Null;
    }
}

/// With and without a dialect that adds to `reasoning_details` itself.
#[tokio::test]
async fn a_null_member_of_a_chat_reply_reads_as_an_absent_one_for_every_client() {
    type Row = (&'static str, fn(&mut Value));
    let rows: [Row; 2] = [
        ("reasoning_details", null_reasoning_details),
        ("all", null_all_it_can_do_without),
    ];
    for (name, edit) in rows {
        for client in CLIENTS {
            for (streamed, lifts) in [(false, false), (false, true), (true, false), (true, true)] {
                // Arrange
                let row = format!("{name} to {client:?}, streamed={streamed}, lifts={lifts}");
                let answering = |reply: ResponseTemplate| {
                    let mut probe = case(
                        "chat",
                        client,
                        request(client, streamed),
                        reply,
                        chat_provider,
                    );
                    if lifts {
                        probe.model = deepseek_model;
                    }
                    probe
                };

                // Act
                let absent = received(&answering(chat_answer(streamed))).await;
                let null = received(&answering(chat_answer_with(streamed, edit))).await;

                // Assert
                let null = Held::read(client, &null, streamed);
                assert_answer(&null, client, &row);
                assert_eq!(null, Held::read(client, &absent, streamed), "{row}");
            }
        }
    }
}

/// A Chat client is not sent the `null` on: its reply is that of a provider
/// that left the member out.
#[tokio::test]
async fn a_chat_client_gets_the_same_reply_for_null_reasoning_details_as_for_none() {
    for streamed in [false, true] {
        let mut replies = Vec::new();
        for reply in [
            chat_answer(streamed),
            chat_answer_with(streamed, null_reasoning_details),
        ] {
            let body = request(Ingress::Chat, streamed);
            let probe = case("chat", Ingress::Chat, body, reply, chat_provider);
            let body = received(&probe).await;
            let mut events = if streamed {
                event_payloads(&body)
            } else {
                vec![serde_json::from_slice(&body).expect("completion")]
            };
            // The time a stream is written at.
            for event in &mut events {
                event.as_object_mut().expect("an object").remove("created");
            }
            replies.push(events);
        }

        assert!(!replies[0].is_empty());
        assert_eq!(replies[0], replies[1], "streamed={streamed}");
    }
}

/// The type of a reply's message also reads a client's history.
#[tokio::test]
async fn null_reasoning_details_in_a_chat_clients_history_are_sent_on_as_none() {
    for target in ["chat", "anthropic-api", "converse"] {
        let mut sent = Vec::new();
        for is_null in [false, true] {
            // Arrange
            let mut turn = json!({"role": "assistant", "content": TEXT});
            if is_null {
                turn["reasoning_details"] = Value::Null;
            }
            let history = json!([
                {"role": "user", "content": "hi"}, turn, {"role": "user", "content": "go on"}]);
            let session = Session::start().await;

            // Act
            session.chat_client_bytes(target, &history, false).await;

            // Assert
            sent.push(session.upstream_body(target).await);
        }
        assert_eq!(sent[0], sent[1], "{target}");
    }
}

/// The status and body `client` gets of a stream from a chain whose two Chat
/// targets answer `replies`, and how many requests each target received.
async fn from_chain(
    client: Ingress,
    replies: [ResponseTemplate; 2],
) -> (StatusCode, Vec<u8>, [usize; 2]) {
    let [first, second] = replies;
    let (first, second) = (mock_upstream(first).await, mock_upstream(second).await);
    let router = chain_router(&first, &second).await;
    let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));
    let mut body = request(client, true);
    body["model"] = json!(CHAIN);
    let body = Ok(Bytes::from(body.to_string()));
    let headers = json_headers();
    let resp = match client {
        Ingress::Anthropic => ingress_handle(state, headers, None, body, AnthropicIngress).await,
        Ingress::Chat => ingress_handle(state, headers, None, body, OpenAiIngress).await,
        Ingress::Responses => ingress_handle(state, headers, None, body, ResponsesIngress).await,
    };
    let status = resp.status();
    let body = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    let calls = |server: MockServer| async move {
        let received = server.received_requests().await;
        received.expect("recording on").len()
    };
    let calls = [calls(first).await, calls(second).await];
    (status, body.to_vec(), calls)
}

/// Such choices are not content: a stream of nothing else is a failure before
/// content, which the next target answers.
#[tokio::test]
async fn a_chat_stream_of_only_choices_without_a_delta_does_not_count_as_an_answer() {
    let rows = [
        ("annotations", vec![annotated(Value::Null); 2]),
        ("finished", vec![annotated(json!("stop"))]),
    ];
    for (name, frames) in rows {
        for client in CLIENTS {
            let row = format!("{name}, {client:?}");
            let empty = || sse_response(sse(&frames, true));

            // Act
            let answered = from_chain(client, [empty(), chat_answer(true)]).await;
            let unanswered = from_chain(client, [empty(), empty()]).await;

            // Assert
            let (status, body, calls) = answered;
            assert_eq!((status, calls), (StatusCode::OK, [1, 1]), "{row}");
            assert_answer(&Held::read(client, &body, true), client, &row);

            let (status, body, calls) = unanswered;
            assert_eq!((status, calls), (StatusCode::BAD_GATEWAY, [1, 1]), "{row}");
            let error: Value = serde_json::from_slice(&body).expect("JSON");
            let message = string(&error["error"]["message"]);
            assert!(message.contains("before any content"), "{row}: {message}");
        }
    }
}

/// One of them that says the reply was filtered is the answer, without
/// content: the next target is not asked.
#[tokio::test]
async fn a_chat_stream_of_only_a_filtered_choice_without_a_delta_is_the_answer() {
    for client in CLIENTS {
        // Arrange
        let filtered = sse_response(sse(&[annotated(json!("content_filter"))], true));

        // Act
        let (status, body, calls) = from_chain(client, [filtered, chat_answer(true)]).await;

        // Assert
        assert_eq!((status, calls), (StatusCode::OK, [1, 0]), "{client:?}");
        let events = event_payloads(&body);
        let told = events.iter().find_map(|event| {
            let reason = match client {
                Ingress::Anthropic => &event["delta"]["stop_reason"],
                Ingress::Chat => &event["choices"][0]["finish_reason"],
                Ingress::Responses => &event["response"]["incomplete_details"]["reason"],
            };
            reason.as_str()
        });
        let expected = match client {
            Ingress::Anthropic => "refusal",
            Ingress::Chat | Ingress::Responses => "content_filter",
        };
        assert_eq!(told, Some(expected), "{client:?}");
    }
}

/// The turn a client got goes back to a Claude target as the client holds it:
/// a signed block byte for byte, an unsigned one left out, which Claude would
/// refuse, whether the client got the turn whole or as a stream.
#[tokio::test]
async fn a_claude_target_gets_the_same_history_after_a_whole_reply_and_a_stream() {
    let ask = json!({"role": "user", "content": "hi"});
    let answer = [text_block(), paris_block()];
    let rows = [
        (SIGNED, [&[SIGNED.block()][..], &answer].concat()),
        (UNSIGNED, answer.to_vec()),
    ];
    for (thinking, expected) in rows {
        for streamed in [false, true] {
            // Arrange
            let blocks = [&[thinking.block()][..], &answer].concat();
            let stop = ("tool_use", Value::Null);
            let first = if streamed {
                named_sse(&messages_frames(&blocks, stop))
            } else {
                ResponseTemplate::new(200).set_body_json(messages_body(&blocks, stop))
            };
            let done = ResponseTemplate::new(200)
                .set_body_json(messages_body(&[text_block()], ("end_turn", Value::Null)));
            let session = Session::with([
                ("refusing-anthropic-api", first),
                ("anthropic-api", done.clone()),
                ("invoke", done),
            ])
            .await;
            let turn = session
                .client_bytes("refusing-anthropic-api", json!([ask]), streamed)
                .await;
            let (held, _, _) = messages_reply(&turn, streamed);
            let history = json!([
                ask,
                {"role": "assistant", "content": held},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_a", "content": "19 C"}]},
            ]);

            for target in ["anthropic-api", "invoke"] {
                // Act
                session.reply(target, history.clone()).await;

                // Assert
                let wire = session.upstream_body(target).await;
                assert_eq!(
                    wire["messages"][1],
                    json!({"role": "assistant", "content": expected}),
                    "{target}, {thinking:?}, streamed={streamed}"
                );
            }
        }
    }
}
