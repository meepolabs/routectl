//! A freeform tool through a whole exchange: the request each upstream
//! receives, streamed, after a failed target or for a token count, and the
//! reply the client gets when a model calls the tool. Nothing judges a call:
//! the client gets the input or arguments the upstream sent.

use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use routectl_providers::openai_responses::AuthKind;
use routectl_testkit::CapturedEvent;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::past_freeform_call_e2e_tests::{Answer, Client, Gateway, Reply, Target};
use super::response_wire::trace_tests::invoke_chunk;

const NAME: &str = "marker_exec";
/// Quotes, a newline, a tab, a backslash and a non-ASCII letter: each is
/// escaped or multi-byte once the text is a JSON string.
const RAW_INPUT: &str = "echo \"q\"\n\tcaf\u{e9} \\d";

const API_KEY: Target = Target::Responses(AuthKind::ApiKey);
const CHATGPT: Target = Target::Responses(AuthKind::ChatgptOauth);
const OTHER_FORMATS: [Target; 5] = [
    Target::Compat,
    Target::Anthropic,
    Target::Invoke,
    Target::Converse,
    Target::Gemini,
];

// ---------------------------------------------------------------------------
// Upstream replies: one call to the freeform tool's name
// ---------------------------------------------------------------------------

fn arguments() -> String {
    json!({"input": RAW_INPUT}).to_string()
}

/// `text` cut inside its first escape.
fn halves(text: &str) -> (&str, &str) {
    text.split_at(text.find('\\').map_or(text.len() / 2, |i| i + 1))
}

fn event_stream(frames: &[Value]) -> ResponseTemplate {
    let wire: String = frames
        .iter()
        .map(|f| match f["type"].as_str() {
            Some(event) => format!("event: {event}\ndata: {f}\n\n"),
            None => format!("data: {f}\n\n"),
        })
        .collect();
    ResponseTemplate::new(200).set_body_raw(wire, "text/event-stream")
}

fn anthropic_frames() -> Vec<Value> {
    let args = arguments();
    let (head, tail) = halves(&args);
    let delta = |part: &str| {
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "input_json_delta", "partial_json": part}})
    };
    vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "tool_use", "id": "up_1", "name": NAME, "input": {}}}),
        delta(head),
        delta(tail),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "tool_use", "stop_sequence": null},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
}

fn chat_whole(args: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
            "role": "assistant", "content": null,
            "tool_calls": [{"id": "up_1", "type": "function",
                            "function": {"name": NAME, "arguments": args}}]}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}}))
}

fn chat_streamed() -> ResponseTemplate {
    let args = arguments();
    let (head, tail) = halves(&args);
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let part = |text: &str| {
        let call = json!({"tool_calls": [{"index": 0, "function": {"arguments": text}}]});
        chunk(call, Value::Null)
    };
    let open = json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "up_1",
                      "type": "function", "function": {"name": NAME, "arguments": ""}}]});
    event_stream(&[
        chunk(open, Value::Null),
        part(head),
        part(tail),
        chunk(json!({}), json!("tool_calls")),
    ])
}

fn converse_frame(event_type: &str, payload: &Value) -> Vec<u8> {
    use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
    let header = |name: &'static str, value: &str| {
        Header::new(name, HeaderValue::String(value.to_string().into()))
    };
    let message = Message::new(payload.to_string().into_bytes())
        .add_header(header(":message-type", "event"))
        .add_header(header(":event-type", event_type));
    let mut frame = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut frame).expect("encode frame");
    frame
}

fn converse_streamed() -> Vec<u8> {
    let args = arguments();
    let (head, tail) = halves(&args);
    let delta = |part: &str| json!({"contentBlockIndex": 0, "delta": {"toolUse": {"input": part}}});
    [
        ("messageStart", json!({"role": "assistant"})),
        (
            "contentBlockStart",
            json!({"contentBlockIndex": 0,
                   "start": {"toolUse": {"toolUseId": "up_1", "name": NAME}}}),
        ),
        ("contentBlockDelta", delta(head)),
        ("contentBlockDelta", delta(tail)),
        ("contentBlockStop", json!({"contentBlockIndex": 0})),
        ("messageStop", json!({"stopReason": "tool_use"})),
        (
            "metadata",
            json!({"usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4},
                   "metrics": {"latencyMs": 1}}),
        ),
    ]
    .iter()
    .flat_map(|(event, payload)| converse_frame(event, payload))
    .collect()
}

fn native_call(input: &str, status: &str) -> Value {
    json!({"type": "custom_tool_call", "id": "ctc_1", "call_id": "up_1", "name": NAME,
           "input": input, "status": status})
}

/// The Responses egress reads a whole answer from this stream too.
fn native_reply(input: &str) -> ResponseTemplate {
    let response = |status: &str, output: Value| {
        json!({"id": "resp_1", "object": "response", "created_at": 1, "status": status,
               "model": "m", "output": output,
               "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}})
    };
    let delta = |part: &str| {
        json!({"type": "response.custom_tool_call_input.delta", "output_index": 0,
               "item_id": "ctc_1", "delta": part})
    };
    let (head, tail) = input.split_at(4);
    let done = native_call(input, "completed");
    event_stream(&[
        json!({"type": "response.created", "response": response("in_progress", json!([]))}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": native_call("", "in_progress")}),
        delta(head),
        delta(tail),
        json!({"type": "response.output_item.done", "output_index": 0, "item": done}),
        json!({"type": "response.completed", "response": response("completed", json!([done]))}),
    ])
}

fn a_call(target: Target, stream: bool) -> ResponseTemplate {
    const EVENTS: &str = "application/vnd.amazon.eventstream";
    let ok = ResponseTemplate::new(200);
    let input = json!({"input": RAW_INPUT});
    match target {
        Target::Compat if stream => chat_streamed(),
        Target::Compat => chat_whole(&arguments()),
        Target::Anthropic if stream => event_stream(&anthropic_frames()),
        Target::Invoke if stream => {
            let body: Vec<u8> = anthropic_frames().iter().flat_map(invoke_chunk).collect();
            ok.set_body_raw(body, EVENTS)
        }
        Target::Anthropic | Target::Invoke => ok.set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [{"type": "tool_use", "id": "up_1", "name": NAME, "input": input}],
            "stop_reason": "tool_use", "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}})),
        Target::Converse if stream => ok.set_body_raw(converse_streamed(), EVENTS),
        Target::Converse => ok.set_body_json(json!({
            "output": {"message": {"role": "assistant", "content": [
                {"toolUse": {"toolUseId": "up_1", "name": NAME, "input": input}}]}},
            "stopReason": "tool_use",
            "usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4}})),
        Target::Gemini => {
            let body = json!({
                "candidates": [{"index": 0, "finishReason": "STOP", "content": {
                    "role": "model", "parts": [{"functionCall": {"name": NAME, "args": input}}]}}],
                "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1,
                                  "totalTokenCount": 4},
                "modelVersion": "gemini-2.5-pro", "responseId": "g1"});
            if stream {
                event_stream(&[body])
            } else {
                ok.set_body_json(body)
            }
        }
        Target::Responses(_) => native_reply(RAW_INPUT),
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn user(text: &str) -> Value {
    json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]})
}

/// A turn declaring, choosing and having called the freeform tool, beside a
/// function. The past result answers `result_id`.
fn turn(stream: bool, result_id: &str) -> Value {
    json!({"model": "a", "stream": stream, "tool_choice": {"type": "custom", "name": NAME},
        "tools": [
            {"type": "function", "name": "lookup", "parameters": {"type": "object"}},
            {"type": "custom", "name": NAME, "description": "marker_words",
             "format": {"type": "grammar", "syntax": "lark", "definition": "start: /[a-z]+/"}}],
        "input": [
            user("first"),
            {"type": "custom_tool_call", "call_id": "marker_call", "name": NAME,
             "input": "marker_input"},
            {"type": "custom_tool_call_output", "call_id": result_id, "output": "marker_result"},
            user("next")]})
}

/// One request through a gateway, and what it logged.
struct Exchange {
    reply: Reply,
    received: Vec<Vec<Value>>,
    events: Vec<CapturedEvent>,
}

impl Exchange {
    async fn run(client: Client, chain: &[(Target, Answer)], body: &Value) -> Self {
        let gateway = Gateway::new(chain, body["stream"] == true).await;
        let (reply, events) = routectl_testkit::with_capture(gateway.send(client, body)).await;
        assert_eq!(reply.status, StatusCode::OK, "{chain:?}: {}", reply.body);
        Self {
            received: gateway.received().await,
            reply,
            events,
        }
    }

    /// How many targets logged a freeform loss.
    fn warns(&self) -> usize {
        self.events
            .iter()
            .filter(|e| e.level == tracing::Level::WARN)
            .filter(|e| e.message.contains("freeform"))
            .count()
    }

    /// The losses the request's own summary line counts, one per target
    /// format and class.
    fn drops(&self) -> String {
        let finished: Vec<&CapturedEvent> = self
            .events
            .iter()
            .filter(|e| e.message == "request finished")
            .collect();
        assert_eq!(finished.len(), 1, "one summary line");
        let field = finished[0]
            .fields
            .iter()
            .find(|(name, _)| name == "translation_drops");
        field.expect("the drop count").1.clone()
    }

    /// The output items of the reply to a Responses client.
    fn items(&self) -> Vec<Value> {
        let events: Vec<Value> = self.sse();
        let whole = if events.is_empty() {
            serde_json::from_str(&self.reply.body).expect("a JSON reply")
        } else {
            events
                .iter()
                .find(|e| e["type"] == "response.completed")
                .expect("a completed stream")["response"]
                .clone()
        };
        whole["output"].as_array().cloned().expect("output items")
    }

    fn sse(&self) -> Vec<Value> {
        self.reply
            .body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str(data).ok())
            .collect()
    }

    /// The text a streaming client assembles from the deltas typed `kind`.
    fn deltas(&self, kind: &str) -> String {
        self.sse()
            .iter()
            .filter(|e| e["type"] == kind)
            .filter_map(|e| e["delta"].as_str())
            .collect()
    }
}

type Build = fn(Target, bool) -> ResponseTemplate;

const CALLS: Answer = Answer::Sends(a_call);

// ---------------------------------------------------------------------------
// What each upstream receives
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_whole_and_a_streamed_request_lose_the_tool_once() {
    for target in OTHER_FORMATS {
        for stream in [false, true] {
            let body = turn(stream, "marker_call");

            let out = Exchange::run(Client::Responses, &[(target, CALLS)], &body).await;

            let sent = out.received[0][0].to_string();
            assert!(!sent.contains("marker"), "{target:?} {stream}: {sent}");
            assert!(sent.contains("lookup"), "{target:?} {stream}: {sent}");
            assert_eq!(out.drops(), "1", "{target:?} {stream}");
            assert_eq!(out.warns(), 1, "{target:?} {stream}");
        }
    }
}

#[tokio::test]
async fn a_fallback_loses_the_tool_once_on_each_target_whose_format_lacks_it() {
    let fails = Answer::Fails(503);
    for (first, second, lost) in [
        (Target::Anthropic, Target::Gemini, 2),
        (Target::Compat, Target::Converse, 2),
        (Target::Gemini, Target::Invoke, 2),
        // One format twice is one loss, told once per target tried.
        (Target::Compat, Target::Compat, 1),
        (API_KEY, Target::Anthropic, 1),
        (Target::Anthropic, API_KEY, 1),
    ] {
        for stream in [false, true] {
            let body = turn(stream, "marker_call");
            let chain = [(first, fails), (second, CALLS)];

            let out = Exchange::run(Client::Responses, &chain, &body).await;

            let row = format!("{first:?} then {second:?}, stream={stream}");
            for (target, received) in [first, second].iter().zip(&out.received) {
                assert_eq!(received.len(), 1, "{row}");
                if *target == API_KEY {
                    assert_eq!(received[0]["tools"], body["tools"], "{row}");
                    assert_eq!(received[0]["input"], body["input"], "{row}");
                } else {
                    assert!(!received[0].to_string().contains("marker"), "{row}");
                }
            }
            assert_eq!(out.drops(), lost.to_string(), "{row}");
            let tried = [first, second].iter().filter(|t| **t != API_KEY).count();
            assert_eq!(out.warns(), tried, "{row}");
        }
    }
}

#[tokio::test]
async fn a_token_count_loses_the_tool_once() {
    fn a_count(_: Target, _: bool) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"input_tokens": 3, "inputTokens": 3}))
    }
    let body = json!({"model": "a", "messages": [{"role": "user", "content": "go"}],
        "tool_choice": {"type": "tool", "name": NAME},
        "tools": [{"name": "lookup", "input_schema": {"type": "object"}},
                  {"type": "custom", "custom": {"name": NAME, "description": "marker_words"}}]});
    for target in [Target::Anthropic, Target::Invoke, Target::Converse] {
        let chain = [(target, Answer::Sends(a_count))];

        let out = Exchange::run(Client::AnthropicCount, &chain, &body).await;

        let sent = &out.received[0][0];
        let counted = match sent.pointer("/input/invokeModel/body") {
            Some(inner) => {
                let inner = STANDARD
                    .decode(inner.as_str().expect("base64"))
                    .expect("base64");
                String::from_utf8(inner).expect("UTF-8")
            }
            None => sent.to_string(),
        };
        assert!(!counted.contains("marker"), "{target:?}: {counted}");
        assert!(counted.contains("lookup"), "{target:?}: {counted}");
        assert_eq!(out.drops(), "1", "{target:?}");
        assert_eq!(out.warns(), 1, "{target:?}");
    }
}

/// A Responses upstream gets a result whose id answers no call as written, and
/// another format is sent neither the call nor the result.
#[tokio::test]
async fn a_past_result_with_a_foreign_id_is_carried_or_left_out_like_any_other() {
    let body = turn(false, "marker_other");
    for target in OTHER_FORMATS.into_iter().chain([API_KEY, CHATGPT]) {
        let out = Exchange::run(Client::Responses, &[(target, CALLS)], &body).await;

        let sent = &out.received[0][0];
        if matches!(target, Target::Responses(_)) {
            assert_eq!(sent["input"], body["input"], "{target:?}");
        } else {
            assert!(!sent.to_string().contains("marker"), "{target:?}: {sent}");
            assert_eq!(out.drops(), "1", "{target:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// What the client gets back
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_freeform_call_from_a_responses_upstream_comes_back_as_sent() {
    for target in [API_KEY, CHATGPT] {
        for stream in [false, true] {
            let body = turn(stream, "marker_call");

            let out = Exchange::run(Client::Responses, &[(target, CALLS)], &body).await;

            let want = [native_call(RAW_INPUT, "completed")];
            assert_eq!(out.items(), want, "{target:?} {stream}");
            if stream {
                // The call reaches the client whole, never as input deltas.
                let deltas = out.deltas("response.custom_tool_call_input.delta");
                assert_eq!(deltas, "", "{target:?}");
                let done: Vec<Value> = out
                    .sse()
                    .into_iter()
                    .filter(|e| e["type"] == "response.output_item.done")
                    .map(|e| e["item"].clone())
                    .collect();
                assert_eq!(done, want, "{target:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_call_to_the_freeform_name_from_another_format_comes_back_as_a_function_call() {
    for target in OTHER_FORMATS {
        for stream in [false, true] {
            let body = turn(stream, "marker_call");

            let out = Exchange::run(Client::Responses, &[(target, CALLS)], &body).await;

            let items = out.items();
            let row = format!("{target:?} {stream}: {items:?}");
            assert_eq!(items.len(), 1, "{row}");
            assert_eq!(items[0]["type"], "function_call", "{row}");
            assert_eq!(items[0]["name"], NAME, "{row}");
            let args = items[0]["arguments"].as_str().expect("arguments");
            let parsed: Value = serde_json::from_str(args).expect("arguments JSON");
            assert_eq!(parsed, json!({"input": RAW_INPUT}), "{row}");
            if stream {
                let text = out.deltas("response.function_call_arguments.delta");
                assert_eq!(text, args, "{row}");
            }
            // Gemini's calls carry no id, so routectl gives them one.
            let keeps_id = items[0]["call_id"] == "up_1";
            assert_eq!(keeps_id, target != Target::Gemini, "{row}");
        }
    }
}

/// Input the declared grammar refuses reaches the client as the upstream sent
/// it, and so does input that differs from it by one character.
#[tokio::test]
async fn a_freeform_calls_input_is_neither_judged_nor_changed() {
    fn refused(_: Target, _: bool) -> ResponseTemplate {
        native_reply("NOT 123 IN THE GRAMMAR")
    }
    fn altered(_: Target, _: bool) -> ResponseTemplate {
        native_reply("NOT 124 IN THE GRAMMAR")
    }
    for (reply, want) in [
        (refused as Build, "NOT 123 IN THE GRAMMAR"),
        (altered, "NOT 124 IN THE GRAMMAR"),
    ] {
        let chain = [(API_KEY, Answer::Sends(reply))];

        let out = Exchange::run(Client::Responses, &chain, &turn(false, "marker_call")).await;

        assert_eq!(out.items(), [native_call(want, "completed")]);
    }
}

/// Arguments no single input text could be read from come back as the
/// upstream sent them.
#[tokio::test]
async fn a_function_calls_arguments_are_neither_judged_nor_changed() {
    fn not_json(_: Target, _: bool) -> ResponseTemplate {
        chat_whole("not json")
    }
    fn mistyped(_: Target, _: bool) -> ResponseTemplate {
        chat_whole("{\"input\":7}")
    }
    fn misnamed(_: Target, _: bool) -> ResponseTemplate {
        chat_whole("{\"other\":\"x\"}")
    }
    fn extended(_: Target, _: bool) -> ResponseTemplate {
        chat_whole("{\"input\":\"a\",\"more\":1}")
    }
    let rows: [(Build, &str); 4] = [
        (not_json, "not json"),
        (mistyped, "{\"input\":7}"),
        (misnamed, "{\"other\":\"x\"}"),
        (extended, "{\"input\":\"a\",\"more\":1}"),
    ];
    for (reply, want) in rows {
        let chain = [(Target::Compat, Answer::Sends(reply))];

        let out = Exchange::run(Client::Responses, &chain, &turn(false, "marker_call")).await;

        let items = out.items();
        assert_eq!(items[0]["type"], "function_call", "{want}");
        assert_eq!(items[0]["arguments"], want);
    }
}

// ---------------------------------------------------------------------------
// A call that opens the reply and arrives in many pieces
// ---------------------------------------------------------------------------

/// Several times what the router holds back of a reply that sent no content.
const PIECES: usize = 400;

fn piece(n: usize) -> String {
    format!("print({n})\n")
}

fn long_input() -> String {
    (0..PIECES).map(piece).collect()
}

/// The events of a reply that is one call, `done` once finished, whose input
/// comes in `pieces` of type `{kind}.delta`, each with a member of its own.
fn call_events(kind: &str, done: &Value, field: &str, pieces: &[String]) -> Vec<Value> {
    let response = |status: &str, output: Value| {
        json!({"id": "resp_1", "object": "response", "created_at": 1, "status": status,
               "model": "m", "output": output,
               "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}})
    };
    let mut opened = done.clone();
    opened["status"] = json!("in_progress");
    opened[field] = json!("");
    let mut events = vec![
        json!({"type": "response.created", "response": response("in_progress", json!([]))}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": opened}),
    ];
    events.extend(pieces.iter().enumerate().map(|(n, text)| {
        json!({"type": format!("{kind}.delta"), "output_index": 0, "item_id": done["id"],
               "delta": text, "obfuscation": format!("pad{n}")})
    }));
    let mut settled = json!({"type": format!("{kind}.done"), "output_index": 0,
                             "item_id": done["id"], "obfuscation": "pad"});
    settled[field] = done[field].clone();
    events.extend([
        settled,
        json!({"type": "response.output_item.done", "output_index": 0, "item": done}),
        json!({"type": "response.completed", "response": response("completed", json!([done]))}),
    ]);
    events
}

fn freeform_events(pieces: &[String]) -> Vec<Value> {
    let done = native_call(&long_input(), "completed");
    call_events("response.custom_tool_call_input", &done, "input", pieces)
}

fn in_many_pieces(_: Target, _: bool) -> ResponseTemplate {
    event_stream(&freeform_events(
        &(0..PIECES).map(piece).collect::<Vec<_>>(),
    ))
}

fn in_one_piece(_: Target, _: bool) -> ResponseTemplate {
    event_stream(&freeform_events(&[long_input()]))
}

#[tokio::test]
async fn a_freeform_call_in_many_pieces_reaches_a_responses_client_whole() {
    for target in [API_KEY, CHATGPT] {
        let body = turn(true, "marker_call");

        let chain = [(target, Answer::Sends(in_many_pieces))];
        let long = Exchange::run(Client::Responses, &chain, &body).await;
        let chain = [(target, Answer::Sends(in_one_piece))];
        let short = Exchange::run(Client::Responses, &chain, &body).await;

        let want = [native_call(&long_input(), "completed")];
        assert_eq!(long.items(), want, "{target:?}");
        assert_eq!(long.sse(), short.sse(), "{target:?}");
    }
}

#[tokio::test]
async fn a_freeform_call_in_many_pieces_reaches_other_clients_as_one_piece_does() {
    let body = json!({"model": "a", "stream": true, "max_tokens": 64,
                      "messages": [{"role": "user", "content": "go"}]});
    for client in [Client::Anthropic, Client::Chat] {
        let mut replies = Vec::new();
        for reply in [in_many_pieces as Build, in_one_piece] {
            let gateway = Gateway::new(&[(API_KEY, Answer::Sends(reply))], true).await;
            let Reply { status, body } = gateway.send(client, &body).await;
            replies.push((status, body));
        }

        assert_eq!(replies[0], replies[1], "{client:?}");
    }
}

/// Pieces of a call that never finishes are no content: the next target is
/// still asked.
#[tokio::test]
async fn a_freeform_call_cut_after_many_pieces_falls_back() {
    fn cut(_: Target, _: bool) -> ResponseTemplate {
        let pieces: Vec<String> = (0..PIECES).map(piece).collect();
        event_stream(&freeform_events(&pieces)[..PIECES + 2])
    }
    let chain = [(API_KEY, Answer::Sends(cut)), (Target::Compat, CALLS)];

    let out = Exchange::run(Client::Responses, &chain, &turn(true, "marker_call")).await;

    assert_eq!(out.received[1].len(), 1, "the second target was asked");
    assert_eq!(out.items()[0]["type"], "function_call");
}

/// The ChatGPT lane holds back a call whose empty optional arguments it may
/// remove, so its pieces produce nothing until the call is done. The client
/// gets one delta, with the members of the first piece.
#[tokio::test]
async fn a_held_back_function_call_in_many_pieces_reaches_a_responses_client_whole() {
    fn args() -> String {
        json!({"code": long_input()}).to_string()
    }
    fn held_back(_: Target, _: bool) -> ResponseTemplate {
        let args = args();
        let pieces: Vec<String> = args
            .as_bytes()
            .chunks(args.len().div_ceil(PIECES))
            .map(|piece| String::from_utf8_lossy(piece).into_owned())
            .collect();
        assert!(pieces.len() > PIECES / 2, "{}", pieces.len());
        let done = json!({"type": "function_call", "id": "fc_1", "call_id": "up_1",
                          "name": "run", "arguments": args, "status": "completed"});
        event_stream(&call_events(
            "response.function_call_arguments",
            &done,
            "arguments",
            &pieces,
        ))
    }
    let body = json!({"model": "a", "stream": true, "input": [user("go")], "tools": [
        {"type": "function", "name": "run", "parameters": {
            "type": "object", "required": ["code"],
            "properties": {"code": {"type": "string"}, "note": {"type": "string"}}}}]});

    let chain = [(CHATGPT, Answer::Sends(held_back))];
    let out = Exchange::run(Client::Responses, &chain, &body).await;

    assert_eq!(out.items()[0]["arguments"], args());
    let deltas: Vec<Value> = out
        .sse()
        .into_iter()
        .filter(|e| e["type"] == "response.function_call_arguments.delta")
        .collect();
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0]["delta"], args());
    assert_eq!(deltas[0]["obfuscation"], "pad0");
}
