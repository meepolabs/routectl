//! What each client receives of an upstream reply that holds text,
//! reasoning and parallel tool calls, whole and streamed, through the real
//! `ingress_handle`. A streamed reply is folded into the content its client
//! assembles, so both modes are held to one expectation. Upstreams are
//! loopback mocks; no test leaves the host.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::stream_tool_identity_tests::{converse_frame, fold_served_sse};
use super::zero_detection_tests::{
    ALIAS, BedrockShape, Case, Ingress, UPSTREAM, anthropic_provider, bedrock_case, case,
    chat_provider, event_payloads, responses_provider, serve, sse, sse_response,
};

pub(super) const TEXT: &str = "checking both";
pub(super) const THOUGHT: &str = "compare them";
pub(super) const PARIS: &str = "{\"city\":\"Paris\"}";
pub(super) const OSLO: &str = "{\"city\":\"Oslo\"}";

pub(super) fn request(client: Ingress, streamed: bool) -> Value {
    let mut body = match client {
        Ingress::Anthropic | Ingress::Chat => json!({"model": ALIAS, "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]}),
        Ingress::Responses => json!({"model": ALIAS, "input": "hi"}),
    };
    if streamed {
        body["stream"] = json!(true);
    }
    body
}

pub(super) async fn received(case: &Case) -> Vec<u8> {
    let (_swap, client) = serve(case).await;
    client.to_vec()
}

// ---------------------------------------------------------------------------
// What a client assembles
// ---------------------------------------------------------------------------

/// A Messages reply: its content blocks, stop reason and final usage. A
/// streamed one must open each block at the next index, fill only the open
/// block, and close it before the next.
pub(super) fn messages_reply(client: &[u8], streamed: bool) -> (Vec<Value>, Value, Value) {
    if !streamed {
        let body: Value = serde_json::from_slice(client).expect("message");
        let blocks = body["content"].as_array().expect("content").clone();
        return (blocks, body["stop_reason"].clone(), body["usage"].clone());
    }
    let mut blocks: Vec<Value> = Vec::new();
    let mut open: Option<(Value, String)> = None;
    let (mut stop, mut usage) = (Value::Null, Value::Null);
    for event in event_payloads(client) {
        match event["type"].as_str().unwrap_or_default() {
            "content_block_start" => {
                assert!(open.is_none(), "a block opened inside another: {event}");
                assert_eq!(event["index"], blocks.len(), "dense block index");
                open = Some((event["content_block"].clone(), String::new()));
            }
            "content_block_delta" => {
                assert_eq!(event["index"], blocks.len(), "delta for the open block");
                let (block, input) = open.as_mut().expect("delta inside a block");
                for member in ["text", "thinking", "signature"] {
                    if let Some(more) = event["delta"][member].as_str() {
                        let held = block[member].as_str().unwrap_or_default();
                        block[member] = json!(format!("{held}{more}"));
                    }
                }
                if event["delta"]["type"] == "citations_delta" {
                    // Anthropic's SDKs start the list themselves when the block has none.
                    if block["citations"].is_null() {
                        block["citations"] = json!([]);
                    }
                    let held = block["citations"].as_array_mut().expect("citations list");
                    held.push(event["delta"]["citation"].clone());
                }
                input.push_str(event["delta"]["partial_json"].as_str().unwrap_or_default());
            }
            "content_block_stop" => {
                assert_eq!(event["index"], blocks.len(), "stop for the open block");
                let (mut block, input) = open.take().expect("stop closes a block");
                if block["type"] == "tool_use" {
                    block["input"] = serde_json::from_str(&input).expect("whole input");
                }
                blocks.push(block);
            }
            "message_delta" => {
                stop = event["delta"]["stop_reason"].clone();
                usage = event["usage"].clone();
            }
            _ => {}
        }
    }
    assert!(open.is_none(), "the last block closed");
    (blocks, stop, usage)
}

/// A Responses reply: its output items without their minted ids, status and
/// usage. A streamed one must open and close each item at the next index,
/// stream the arguments its done item holds, and repeat every item in the
/// response of its one terminal event, which is named after the status.
pub(super) fn responses_reply(client: &[u8], streamed: bool) -> (Vec<Value>, Value, Value) {
    let response = if streamed {
        let events = event_payloads(client);
        let of = |kind: &str| -> Vec<Value> {
            events
                .iter()
                .filter(|e| e["type"] == kind)
                .cloned()
                .collect()
        };
        let done = of("response.output_item.done");
        for (index, item) in done.iter().enumerate() {
            assert_eq!(item["output_index"], index, "dense item index");
            let streamed_arguments: String = of("response.function_call_arguments.delta")
                .iter()
                .filter(|e| e["output_index"] == index)
                .filter_map(|e| e["delta"].as_str())
                .collect();
            assert_eq!(
                item["item"]["arguments"].as_str().unwrap_or_default(),
                streamed_arguments,
                "item {index}"
            );
        }
        assert_eq!(of("response.output_item.added").len(), done.len());
        let mut terminals = of("response.completed");
        terminals.extend(of("response.incomplete"));
        assert_eq!(terminals.len(), 1, "one terminal event");
        let response = terminals[0]["response"].clone();
        let status = response["status"].as_str().expect("status");
        assert_eq!(terminals[0]["type"], format!("response.{status}"));
        let items: Vec<Value> = done.iter().map(|e| e["item"].clone()).collect();
        assert_eq!(response["output"], json!(items), "terminal output");
        response
    } else {
        serde_json::from_slice(client).expect("response")
    };
    let mut items = response["output"].as_array().expect("output").clone();
    for item in &mut items {
        item.as_object_mut().expect("item").remove("id");
    }
    (items, response["status"].clone(), response["usage"].clone())
}

/// What a Chat client holds once the reply is over.
#[derive(Debug, PartialEq)]
pub(super) struct ChatReply {
    pub(super) content: String,
    /// The plain `reasoning` text.
    pub(super) reasoning: String,
    /// `reasoning_details` without their minted ids.
    pub(super) details: Vec<Value>,
    /// (id, name, arguments) of each call.
    pub(super) calls: Vec<(String, String, String)>,
    pub(super) finish: Value,
    pub(super) usage: Value,
}

pub(super) fn chat_reply(client: &[u8], streamed: bool) -> ChatReply {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let frames = if streamed {
        event_payloads(client)
    } else {
        vec![serde_json::from_slice(client).expect("completion")]
    };
    let mut reply = ChatReply {
        content: String::new(),
        reasoning: String::new(),
        details: Vec::new(),
        calls: Vec::new(),
        finish: Value::Null,
        usage: Value::Null,
    };
    let mut call_slots = 0;
    for frame in &frames {
        if frame["usage"].is_object() {
            reply.usage = frame["usage"].clone();
        }
        for choice in frame["choices"].as_array().expect("choices") {
            let part = &choice[if streamed { "delta" } else { "message" }];
            reply.content.push_str(&text(&part["content"]));
            reply.reasoning.push_str(&text(&part["reasoning"]));
            for detail in part["reasoning_details"].as_array().into_iter().flatten() {
                let mut detail = detail.clone();
                detail.as_object_mut().expect("detail").remove("id");
                reply.details.push(detail);
            }
            for call in part["tool_calls"].as_array().into_iter().flatten() {
                if streamed {
                    let slot = call["index"].as_u64().expect("call index") as usize;
                    call_slots = call_slots.max(slot + 1);
                } else {
                    reply.calls.push((
                        text(&call["id"]),
                        text(&call["function"]["name"]),
                        text(&call["function"]["arguments"]),
                    ));
                }
            }
            if choice["finish_reason"].is_string() {
                reply.finish = choice["finish_reason"].clone();
            }
        }
    }
    if streamed {
        let folded = fold_served_sse(&String::from_utf8_lossy(client));
        reply.calls = (0..call_slots)
            .map(|slot| folded.call(0, slot))
            .map(|call| (call.id, call.name, call.arguments))
            .collect();
    }
    reply
}

// ---------------------------------------------------------------------------
// The reply's calls in each client's dialect
// ---------------------------------------------------------------------------

pub(super) fn tool_use_blocks() -> [Value; 2] {
    [
        json!({"type": "tool_use", "id": "call_a", "name": "weather", "input": {"city": "Paris"}}),
        json!({"type": "tool_use", "id": "call_b", "name": "forecast", "input": {"city": "Oslo"}}),
    ]
}

pub(super) fn function_call_items() -> [Value; 2] {
    [
        json!({"type": "function_call", "call_id": "call_a", "name": "weather",
               "arguments": PARIS}),
        json!({"type": "function_call", "call_id": "call_b", "name": "forecast",
               "arguments": OSLO}),
    ]
}

pub(super) fn chat_calls() -> Vec<(String, String, String)> {
    [("call_a", "weather", PARIS), ("call_b", "forecast", OSLO)]
        .map(|(id, name, arguments)| (id.to_owned(), name.to_owned(), arguments.to_owned()))
        .to_vec()
}

/// `blocks` with each type's entries side by side, their order within the
/// type kept: a dialect may place text on either side of the calls, but call
/// one stays before call two.
pub(super) fn grouped_by_type(mut blocks: Vec<Value>) -> Vec<Value> {
    blocks.sort_by_key(|block| block["type"].as_str().unwrap_or_default().to_owned());
    blocks
}

pub(super) fn text_block() -> Value {
    json!({"type": "text", "text": TEXT})
}

pub(super) fn message_item() -> Value {
    json!({"type": "message", "role": "assistant", "status": "completed",
           "content": [{"type": "output_text", "text": TEXT, "annotations": []}]})
}

// ---------------------------------------------------------------------------
// Upstream replies
// ---------------------------------------------------------------------------

pub(super) fn chat_chunk(delta: Value, finish: Option<&str>) -> (Option<&'static str>, Value) {
    (
        None,
        json!({"id": "c1", "object": "chat.completion.chunk", "created": 1_700_000_000_i64,
               "model": UPSTREAM,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}),
    )
}

pub(super) fn chat_whole(message: Value, finish: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(chat_body(message, finish))
}

pub(super) fn chat_body(message: Value, finish: &str) -> Value {
    json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64, "model": UPSTREAM,
        "choices": [{"index": 0, "finish_reason": finish, "message": message}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}})
}

/// A Chat stream of text and two calls whose argument fragments arrive as
/// `fragments`: (call index, fragment).
fn chat_calls_stream(fragments: &[(u64, &str)]) -> ResponseTemplate {
    let open = |index: u64, id: &str, name: &str| {
        chat_chunk(
            json!({"tool_calls": [{"index": index, "id": id, "type": "function",
                                   "function": {"name": name, "arguments": ""}}]}),
            None,
        )
    };
    let mut frames = vec![
        chat_chunk(json!({"role": "assistant", "content": TEXT}), None),
        open(0, "call_a", "weather"),
        open(1, "call_b", "forecast"),
    ];
    frames.extend(fragments.iter().map(|(index, fragment)| {
        chat_chunk(
            json!({"tool_calls": [{"index": index, "function": {"arguments": fragment}}]}),
            None,
        )
    }));
    frames.push(chat_chunk(json!({}), Some("tool_calls")));
    sse_response(sse(&frames, true))
}

/// The Messages stream frames that deliver `blocks`, each block's content
/// in one delta (thinking has one for its text and one for its signature, each
/// only when it has that, and cited text opens with an empty list and adds one
/// per citation), up to the last block's stop.
fn messages_block_frames(blocks: &[Value]) -> Vec<Value> {
    let mut frames = vec![json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [], "stop_reason": null, "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 0}}})];
    for (index, block) in blocks.iter().enumerate() {
        let mut opening = block.clone();
        let deltas = match block["type"].as_str().unwrap_or_default() {
            "text" => {
                opening["text"] = json!("");
                let citations = block["citations"].as_array();
                if citations.is_some() {
                    opening["citations"] = json!([]);
                }
                citations
                    .into_iter()
                    .flatten()
                    .map(|citation| json!({"type": "citations_delta", "citation": citation}))
                    .chain([json!({"type": "text_delta", "text": block["text"]})])
                    .collect()
            }
            "thinking" => {
                opening["thinking"] = json!("");
                let mut deltas = Vec::new();
                if block["thinking"] != "" {
                    deltas.push(json!({"type": "thinking_delta", "thinking": block["thinking"]}));
                }
                if let Some(signature) = block.get("signature") {
                    opening["signature"] = json!("");
                    deltas.push(json!({"type": "signature_delta", "signature": signature}));
                }
                deltas
            }
            "tool_use" => {
                opening["input"] = json!({});
                let input = block["input"].to_string();
                vec![json!({"type": "input_json_delta", "partial_json": input})]
            }
            _ => Vec::new(),
        };
        frames.push(json!({"type": "content_block_start", "index": index,
                           "content_block": opening}));
        frames.extend(
            deltas.into_iter().map(
                |delta| json!({"type": "content_block_delta", "index": index, "delta": delta}),
            ),
        );
        frames.push(json!({"type": "content_block_stop", "index": index}));
    }
    frames
}

pub(super) fn named_sse(frames: &[Value]) -> ResponseTemplate {
    let named: Vec<(Option<&str>, Value)> = frames
        .iter()
        .map(|frame| (frame["type"].as_str(), frame.clone()))
        .collect();
    sse_response(sse(&named, false))
}

/// A whole Messages body of `blocks`, ended by `stop`: the stop reason and
/// stop sequence.
pub(super) fn messages_body(blocks: &[Value], stop: (&str, Value)) -> Value {
    json!({"id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
           "content": blocks, "stop_reason": stop.0, "stop_sequence": stop.1,
           "usage": {"input_tokens": 3, "output_tokens": 9}})
}

/// The stream frames of [`messages_body`].
pub(super) fn messages_frames(blocks: &[Value], stop: (&str, Value)) -> Vec<Value> {
    let mut frames = messages_block_frames(blocks);
    frames.push(json!({"type": "message_delta",
                       "delta": {"stop_reason": stop.0, "stop_sequence": stop.1},
                       "usage": {"input_tokens": 3, "output_tokens": 9}}));
    frames.push(json!({"type": "message_stop"}));
    frames
}

fn messages_upstream(blocks: &[Value], streamed: bool) -> ResponseTemplate {
    let stop = ("tool_use", Value::Null);
    if streamed {
        named_sse(&messages_frames(blocks, stop))
    } else {
        ResponseTemplate::new(200).set_body_json(messages_body(blocks, stop))
    }
}

/// A Converse reply of signed reasoning, text and two calls.
fn converse_upstream(streamed: bool) -> ResponseTemplate {
    let usage = json!({"inputTokens": 10, "outputTokens": 9, "totalTokens": 31,
                       "cacheReadInputTokens": 7, "cacheWriteInputTokens": 5});
    if !streamed {
        return ResponseTemplate::new(200).set_body_json(json!({
            "output": {"message": {"role": "assistant", "content": [
                {"reasoningContent": {"reasoningText": {"text": THOUGHT, "signature": "sig"}}},
                {"text": TEXT},
                {"toolUse": {"toolUseId": "call_a", "name": "weather",
                             "input": {"city": "Paris"}}},
                {"toolUse": {"toolUseId": "call_b", "name": "forecast",
                             "input": {"city": "Oslo"}}}]}},
            "stopReason": "tool_use", "usage": usage}));
    }
    let delta = |index: u64, delta: Value| {
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": index, "delta": delta}),
        )
    };
    let stop = |index: u64| ("contentBlockStop", json!({"contentBlockIndex": index}));
    let open = |index: u64, id: &str, name: &str| {
        (
            "contentBlockStart",
            json!({"contentBlockIndex": index,
                   "start": {"toolUse": {"toolUseId": id, "name": name}}}),
        )
    };
    let frames = [
        ("messageStart", json!({"role": "assistant"})),
        delta(0, json!({"reasoningContent": {"text": THOUGHT}})),
        delta(0, json!({"reasoningContent": {"signature": "sig"}})),
        stop(0),
        delta(1, json!({"text": TEXT})),
        stop(1),
        open(2, "call_a", "weather"),
        delta(2, json!({"toolUse": {"input": PARIS}})),
        stop(2),
        open(3, "call_b", "forecast"),
        delta(3, json!({"toolUse": {"input": OSLO}})),
        stop(3),
        ("messageStop", json!({"stopReason": "tool_use"})),
        (
            "metadata",
            json!({"usage": usage, "metrics": {"latencyMs": 1}}),
        ),
    ];
    let body: Vec<u8> = frames
        .iter()
        .flat_map(|(kind, payload)| converse_frame(kind, payload))
        .collect();
    ResponseTemplate::new(200).set_body_raw(body, "application/vnd.amazon.eventstream")
}

// ---------------------------------------------------------------------------
// Cases
// ---------------------------------------------------------------------------

/// Two calls whose argument fragments alternate reach the client as two
/// whole calls, exactly as when the fragments arrive one call at a time.
#[tokio::test]
async fn interleaved_streamed_arguments_reach_the_call_they_belong_to() {
    let in_turn = [
        (0, "{\"city\":"),
        (0, "\"Paris\"}"),
        (1, "{\"city\":"),
        (1, "\"Oslo\"}"),
    ];
    let alternating = [
        (1, "{\"city\":"),
        (0, "{\"city\":"),
        (0, "\"Paris\"}"),
        (1, "\"Oslo\"}"),
    ];
    for (order, fragments) in [("in turn", in_turn), ("alternating", alternating)] {
        for client in [Ingress::Anthropic, Ingress::Responses] {
            // Arrange
            let row = format!("{client:?}, {order}");
            let probe = case(
                &row,
                client,
                request(client, true),
                chat_calls_stream(&fragments),
                chat_provider,
            );

            // Act
            let body = received(&probe).await;

            // Assert
            let (content, text, [paris, oslo]) = if client == Ingress::Anthropic {
                (
                    messages_reply(&body, true).0,
                    text_block(),
                    tool_use_blocks(),
                )
            } else {
                (
                    responses_reply(&body, true).0,
                    message_item(),
                    function_call_items(),
                )
            };
            assert_eq!(
                grouped_by_type(content),
                grouped_by_type(vec![text, paris, oslo]),
                "{row}"
            );
        }
    }
}

/// A whole Chat reply keeps its text and both calls in order; a Messages
/// client gets the text before the calls.
#[tokio::test]
async fn a_whole_chat_reply_keeps_its_text_beside_both_calls_in_order() {
    let upstream = || {
        chat_whole(
            json!({"role": "assistant", "content": TEXT, "tool_calls": [
                {"id": "call_a", "type": "function",
                 "function": {"name": "weather", "arguments": PARIS}},
                {"id": "call_b", "type": "function",
                 "function": {"name": "forecast", "arguments": OSLO}}]}),
            "tool_calls",
        )
    };
    let probe = |client| {
        case(
            "whole chat reply",
            client,
            request(client, false),
            upstream(),
            chat_provider,
        )
    };

    // Act
    let to_messages = received(&probe(Ingress::Anthropic)).await;
    let to_chat = received(&probe(Ingress::Chat)).await;

    // Assert
    let (blocks, stop, _) = messages_reply(&to_messages, false);
    let [paris, oslo] = tool_use_blocks();
    assert_eq!(blocks, [text_block(), paris, oslo]);
    assert_eq!(stop, "tool_use");
    let chat = chat_reply(&to_chat, false);
    assert_eq!((chat.content.as_str(), chat.calls), (TEXT, chat_calls()));
}

/// A Chat client gets signed and redacted thinking from a Messages upstream
/// as `reasoning_details` holding the text, signature and opaque data, in
/// order, beside the text and both calls.
#[tokio::test]
async fn a_chat_client_gets_signed_and_redacted_thinking_as_reasoning_details() {
    let mut blocks = vec![
        json!({"type": "thinking", "thinking": THOUGHT, "signature": "sig"}),
        json!({"type": "redacted_thinking", "data": "b3BhcXVl"}),
        text_block(),
    ];
    blocks.extend(tool_use_blocks());
    for streamed in [false, true] {
        // Arrange
        let probe = case(
            "chat client, messages upstream",
            Ingress::Chat,
            request(Ingress::Chat, streamed),
            messages_upstream(&blocks, streamed),
            anthropic_provider,
        );

        // Act
        let reply = chat_reply(&received(&probe).await, streamed);

        // Assert
        assert_eq!(
            reply.details,
            [
                json!({"type": "reasoning.text", "format": "anthropic-claude-v1", "index": 0,
                       "text": THOUGHT, "signature": "sig"}),
                json!({"type": "reasoning.encrypted", "format": "anthropic-claude-v1",
                       "index": 1, "data": "b3BhcXVl"}),
            ],
            "streamed={streamed}"
        );
        assert_eq!(reply.content, TEXT, "streamed={streamed}");
        assert_eq!(reply.calls, chat_calls(), "streamed={streamed}");
    }
}

/// A Chat client gets a Chat upstream's plain reasoning as `reasoning`,
/// whichever of the two member names the upstream used.
#[tokio::test]
async fn a_chat_client_gets_plain_reasoning_text_under_either_member_name() {
    for member in ["reasoning_content", "reasoning"] {
        for streamed in [false, true] {
            // Arrange
            let upstream = if streamed {
                let frames = [
                    chat_chunk(json!({"role": "assistant", (member): "compare "}), None),
                    chat_chunk(json!({(member): "them"}), None),
                    chat_chunk(json!({"content": TEXT}), None),
                    chat_chunk(json!({}), Some("stop")),
                ];
                sse_response(sse(&frames, true))
            } else {
                chat_whole(
                    json!({"role": "assistant", "content": TEXT, (member): THOUGHT}),
                    "stop",
                )
            };
            let probe = case(
                member,
                Ingress::Chat,
                request(Ingress::Chat, streamed),
                upstream,
                chat_provider,
            );

            // Act
            let reply = chat_reply(&received(&probe).await, streamed);

            // Assert
            assert_eq!(
                (reply.reasoning.as_str(), reply.content.as_str()),
                (THOUGHT, TEXT),
                "{member}, streamed={streamed}"
            );
        }
    }
}

/// A Converse reply reaches each client whole: signed reasoning, text, both
/// calls, the stop reason and every token count its dialect has a slot for.
#[tokio::test]
async fn a_converse_reply_reaches_each_client_whole() {
    for streamed in [false, true] {
        let serve_to = |client| {
            let mut probe = bedrock_case(
                "converse reply",
                BedrockShape::Converse,
                request(client, streamed),
                converse_upstream(streamed),
            );
            probe.ingress = client;
            async move { received(&probe).await }
        };

        // Act
        let to_messages = serve_to(Ingress::Anthropic).await;
        let to_chat = serve_to(Ingress::Chat).await;
        let to_responses = serve_to(Ingress::Responses).await;

        // Assert
        let [paris, oslo] = tool_use_blocks();
        let (blocks, stop, usage) = messages_reply(&to_messages, streamed);
        assert_eq!(
            (grouped_by_type(blocks), stop, usage),
            (
                vec![
                    text_block(),
                    json!({"type": "thinking", "thinking": THOUGHT, "signature": "sig"}),
                    paris,
                    oslo,
                ],
                json!("tool_use"),
                json!({"input_tokens": 10, "output_tokens": 9,
                       "cache_read_input_tokens": 7, "cache_creation_input_tokens": 5}),
            ),
            "messages client, streamed={streamed}"
        );

        let chat = chat_reply(&to_chat, streamed);
        assert_eq!(
            chat.details,
            [
                json!({"type": "reasoning.text", "format": "anthropic-claude-v1", "index": 0,
                    "text": THOUGHT, "signature": "sig"})
            ],
            "chat client, streamed={streamed}"
        );
        assert_eq!(chat.content, TEXT, "chat client, streamed={streamed}");
        assert_eq!(chat.calls, chat_calls(), "chat client, streamed={streamed}");
        assert_eq!(chat.finish, "tool_calls", "streamed={streamed}");
        assert_eq!(
            chat.usage,
            json!({"prompt_tokens": 22, "completion_tokens": 9, "total_tokens": 31,
                   "cache_read_input_tokens": 7, "cache_creation_input_tokens": 5,
                   "prompt_tokens_details": {"cached_tokens": 7, "cache_write_tokens": 5}}),
            "chat client, streamed={streamed}"
        );

        let [paris, oslo] = function_call_items();
        let sealed = routectl_core::reasoning_envelope::wrap("anthropic-claude-v1", None, "sig");
        let (items, status, usage) = responses_reply(&to_responses, streamed);
        assert_eq!(
            (grouped_by_type(items), status, usage),
            (
                vec![
                    paris,
                    oslo,
                    message_item(),
                    json!({"type": "reasoning", "encrypted_content": sealed,
                           "summary": [{"type": "summary_text", "text": THOUGHT}]}),
                ],
                json!("completed"),
                json!({"input_tokens": 22, "output_tokens": 9, "total_tokens": 31,
                       "input_tokens_details": {"cached_tokens": 7}}),
            ),
            "responses client, streamed={streamed}"
        );
    }
}

/// The first half of a text answer from `lane`, and what finishes it.
fn text_stream_halves(lane: &str) -> (Vec<Value>, Vec<Value>) {
    match lane {
        "chat" => (
            vec![chat_chunk(json!({"role": "assistant", "content": TEXT}), None).1],
            vec![chat_chunk(json!({}), Some("stop")).1],
        ),
        "messages" => {
            let mut sent = messages_block_frames(&[text_block()]);
            let mut rest = sent.split_off(3);
            rest.push(json!({"type": "message_delta",
                             "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                             "usage": {"output_tokens": 1}}));
            rest.push(json!({"type": "message_stop"}));
            (sent, rest)
        }
        "responses" => {
            let response = |status: &str, output: Value| {
                json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
                       "status": status, "model": UPSTREAM, "output": output,
                       "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}})
            };
            let mut item = message_item();
            item["id"] = json!("m1");
            (
                vec![
                    json!({"type": "response.created",
                           "response": response("in_progress", json!([]))}),
                    json!({"type": "response.output_item.added", "output_index": 0,
                           "item": {"type": "message", "id": "m1", "role": "assistant",
                                    "status": "in_progress", "content": []}}),
                    json!({"type": "response.content_part.added", "output_index": 0,
                           "content_index": 0, "item_id": "m1",
                           "part": {"type": "output_text", "text": "", "annotations": []}}),
                    json!({"type": "response.output_text.delta", "output_index": 0,
                           "content_index": 0, "item_id": "m1", "delta": TEXT}),
                ],
                vec![
                    json!({"type": "response.output_item.done", "output_index": 0,
                           "item": item}),
                    json!({"type": "response.completed",
                           "response": response("completed", json!([item]))}),
                ],
            )
        }
        other => panic!("no such lane: {other}"),
    }
}

/// An upstream that closes in the middle of its text leaves a Responses
/// client with the text sent so far and `response.failed`; the same answer
/// sent to its end closes with `response.completed`. Neither stream carries
/// the other's ending.
#[tokio::test]
async fn a_responses_client_gets_the_partial_text_then_a_failure_when_the_upstream_is_cut() {
    for lane in ["chat", "messages", "responses"] {
        for (cut, ending) in [(true, "response.failed"), (false, "response.completed")] {
            // Arrange
            let provider = match lane {
                "chat" => chat_provider,
                "messages" => anthropic_provider,
                _ => responses_provider,
            };
            let (mut frames, rest) = text_stream_halves(lane);
            if !cut {
                frames.extend(rest);
            }
            let upstream = if lane == "chat" {
                let unnamed: Vec<(Option<&str>, Value)> =
                    frames.into_iter().map(|frame| (None, frame)).collect();
                sse_response(sse(&unnamed, !cut))
            } else {
                named_sse(&frames)
            };
            let probe = case(
                lane,
                Ingress::Responses,
                request(Ingress::Responses, true),
                upstream,
                provider,
            );

            // Act
            let events = event_payloads(&received(&probe).await);

            // Assert
            let row = format!("{lane}, cut={cut}");
            let text: String = events
                .iter()
                .filter(|e| e["type"] == "response.output_text.delta")
                .filter_map(|e| e["delta"].as_str())
                .collect();
            assert_eq!(text, TEXT, "{row}");
            let endings: Vec<&str> = events
                .iter()
                .filter_map(|e| e["type"].as_str())
                .filter(|kind| ["response.failed", "response.completed"].contains(kind))
                .collect();
            assert_eq!(endings, [ending], "{row}");
            let last = events.last().expect("events");
            assert_eq!(last["type"], ending, "{row}");
            assert_eq!(last["response"]["error"].is_object(), cut, "{row}: {last}");
        }
    }
}
