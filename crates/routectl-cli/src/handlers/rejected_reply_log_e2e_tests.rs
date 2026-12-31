//! What the log and the client get of a reply routectl cannot accept, on every
//! provider format, streamed and whole: the log names the member and the
//! mismatch, no line at INFO or above holds a value of the reply, and the
//! client's error is the same as for any other unusable reply. Every request
//! runs through the real `ingress_handle`. Upstreams are loopback mocks; no
//! test leaves the host.

use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue};
use base64::Engine as _;
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::ingress_handle::{log_stream_failure, map_error};
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{chat_chunk, messages_body, messages_frames, text_block};
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::{event_payloads, json_headers};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::{ErrorEnvelopeShape, IngressAdapter, StreamErrorClass};

/// A value of the reply. No log line at INFO or above may hold it.
pub(super) const MARKER: &str = "zq-reply-value";
const STREAM_FAILED: &str = "upstream stream error -- emitting terminal error event";
/// Longer than the handler holds the head back, so it is sent before the
/// provider answers.
const PAST_GRACE: Duration = Duration::from_secs(3);
const WALK_FAILED: &str = "chain exhausted; no fallback target available; request will fail";
const ANSWERED_WITH_ERROR: &str = "upstream error sanitized in HTTP response";
const REFUSED_WHOLE: &str = "response normalization failed; suppressed in HTTP response";

const TARGETS: [&str; 6] = [
    "chat",
    "anthropic-api",
    "invoke",
    "converse",
    "responses",
    "gemini",
];

pub(super) fn event(data: &str) -> Vec<u8> {
    format!("data: {data}\n\n").into_bytes()
}

pub(super) fn invoke_frame(data: &str) -> Vec<u8> {
    let bytes = base64::engine::general_purpose::STANDARD.encode(data);
    converse_frame("chunk", &json!({ "bytes": bytes }))
}

/// Some of a healthy stream with text in it, without its end.
pub(super) fn opening(target: &str) -> Vec<u8> {
    let messages = || {
        let mut frames = messages_frames(&[text_block()], ("end_turn", Value::Null));
        frames.truncate(3);
        frames
    };
    let events: Vec<Value> = match target {
        "chat" => vec![chat_chunk(json!({"role": "assistant", "content": "hello"}), None).1],
        "anthropic-api" => messages(),
        "invoke" => {
            return messages()
                .iter()
                .flat_map(|frame| invoke_frame(&frame.to_string()))
                .collect();
        }
        "converse" => {
            return [
                converse_frame("messageStart", &json!({"role": "assistant"})),
                converse_frame(
                    "contentBlockDelta",
                    &json!({"contentBlockIndex": 0, "delta": {"text": "hello"}}),
                ),
            ]
            .concat();
        }
        "responses" => vec![
            json!({"type": "response.created", "response": {"id": "r", "model": "m"}}),
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": {"type": "message", "id": "m1", "role": "assistant", "content": []}}),
            json!({"type": "response.output_text.delta", "output_index": 0, "delta": "hello"}),
        ],
        "gemini" => vec![json!({"candidates": [
            {"index": 0, "content": {"role": "model", "parts": [{"text": "hello"}]}}]})],
        other => panic!("no such target: {other}"),
    };
    events.iter().flat_map(|e| event(&e.to_string())).collect()
}

/// A chunk `target` cannot accept, and what the log says of it. The Messages
/// reader skips an event of the wrong shape, so only one that is not JSON ends
/// its stream.
fn bad_chunk(target: &str) -> (Vec<u8>, &'static str) {
    let cut = format!(r#"{{"type":"content_block_delta","text":"{MARKER}"#);
    let shaped = |chunk: Value| event(&chunk.to_string());
    match target {
        "chat" => (
            shaped(json!({"id": "c1", "model": "m",
                          "choices": [{"index": MARKER, "delta": {"content": MARKER}}]})),
            "choices[0].index: expected u32, found string",
        ),
        "anthropic-api" => (event(&cut), "incomplete JSON at line 1 column 52"),
        "invoke" => (invoke_frame(&cut), "incomplete JSON at line 1 column 52"),
        "converse" => (
            converse_frame(
                "contentBlockDelta",
                &json!({"contentBlockIndex": MARKER, "delta": {"text": MARKER}}),
            ),
            "contentBlockIndex: expected u32, found string",
        ),
        "responses" => (
            shaped(
                json!({"type": "response.output_text.delta", "output_index": MARKER,
                          "delta": MARKER}),
            ),
            "output_index: expected u32, found string",
        ),
        "gemini" => (
            shaped(json!({"candidates": [{"index": MARKER,
                "content": {"role": "model", "parts": [{"text": MARKER}]}}]})),
            "candidates[0].index: expected u32, found string",
        ),
        other => panic!("no such target: {other}"),
    }
}

/// Whole replies the targets cannot accept, and what the log says of each.
fn bad_replies() -> Vec<(&'static str, Value, &'static str)> {
    let messages = |blocks: &[Value]| messages_body(blocks, ("end_turn", Value::Null));
    let signed = |signature: Value| {
        messages(&[
            text_block(),
            json!({"type": "thinking", "thinking": MARKER, "signature": signature}),
        ])
    };
    let detailed = |details: Value| {
        json!({"id": "c1", "model": "m", "choices": [{"index": 0, "message": {
            "role": "assistant", "content": MARKER, "reasoning_details": details}}]})
    };
    let counted = || {
        let mut body = messages(&[json!({"type": "text", "text": MARKER})]);
        body["usage"]["input_tokens"] = json!(MARKER);
        body
    };
    let converse = |block: Value, usage: Value| {
        json!({"output": {"message": {"role": "assistant", "content": [block]}},
               "stopReason": "end_turn", "usage": usage})
    };
    let item = |item: Value| json!({"id": "r", "status": "completed", "output": [item]});
    vec![
        (
            "chat",
            json!({"id": "c1", "model": "m", "choices": [
                {"index": MARKER, "message": {"role": "assistant", "content": MARKER}}]}),
            "choices[0].index: expected u32, found string",
        ),
        (
            "chat",
            json!({"id": "c1", "model": "m", "choices": null, "note": MARKER}),
            "choices: expected array, found null",
        ),
        (
            "chat",
            detailed(json!(MARKER)),
            "choices[0].message.reasoning_details: expected array, found string",
        ),
        (
            "chat",
            detailed(json!({"deep": MARKER})),
            "choices[0].message.reasoning_details: expected array, found object",
        ),
        (
            "anthropic-api",
            counted(),
            "usage.input_tokens: expected u32, found string",
        ),
        (
            "anthropic-api",
            signed(Value::Null),
            "content[1].signature: expected string, found null",
        ),
        (
            "anthropic-api",
            signed(json!({"deep": MARKER})),
            "content[1].signature: expected string, found object",
        ),
        (
            "anthropic-api",
            messages(&[json!({"type": "tool_use", "id": "t", "input": {"q": MARKER}})]),
            "content[0].name: missing",
        ),
        (
            "invoke",
            counted(),
            "usage.input_tokens: expected u32, found string",
        ),
        (
            "converse",
            converse(json!({"text": MARKER}), json!({"inputTokens": MARKER})),
            "usage.inputTokens: expected u32, found string",
        ),
        (
            "responses",
            item(json!({"type": "message", "id": "m", "status": 7,
                        "content": [{"type": "output_text", "text": MARKER}]})),
            "output[0].status: expected string, found integer",
        ),
        (
            "responses",
            item(json!({"type": "message", "id": "m", "content": [
                {"type": "output_text", "text": MARKER, "annotations": MARKER}]})),
            "output[0].content[0].*: expected array, found string",
        ),
        (
            "gemini",
            json!({"candidates": [{"index": MARKER,
                "content": {"role": "model", "parts": [{"text": MARKER}]}}]}),
            "candidates[0].index: expected u32, found string",
        ),
    ]
}

/// `target` answering a whole reply `body`. A Responses provider is asked for
/// a stream in both modes.
fn whole(target: &str, body: &Value) -> ResponseTemplate {
    if target == "responses" {
        let done = json!({"type": "response.completed", "response": body});
        return streaming(target, event(&done.to_string()));
    }
    ResponseTemplate::new(200).set_body_json(body)
}

pub(super) fn streaming(target: &str, wire: Vec<u8>) -> ResponseTemplate {
    let kind = match target {
        "invoke" | "converse" => "application/vnd.amazon.eventstream",
        _ => "text/event-stream",
    };
    ResponseTemplate::new(200).set_body_raw(wire, kind)
}

pub(super) struct Outcome {
    pub(super) status: u16,
    pub(super) body: Vec<u8>,
    /// Every line at INFO or above.
    pub(super) lines: Vec<CapturedEvent>,
    pub(super) debug_lines: Vec<CapturedEvent>,
    /// Level, target and message of every line of routectl in the order they
    /// were written, the traces of a request body left out.
    pub(super) order: Vec<String>,
}

impl Outcome {
    /// The one line that says `message`.
    fn line(&self, message: &str) -> &CapturedEvent {
        let said: Vec<_> = self.lines.iter().filter(|e| e.message == message).collect();
        assert_eq!(said.len(), 1, "one `{message}`: {:?}", self.lines);
        said[0]
    }

    pub(super) fn quoting(&self) -> Vec<&CapturedEvent> {
        quoting(&self.lines)
    }
}

fn quoting(lines: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    lines
        .iter()
        .filter(|e| format!("{e:?}").contains(MARKER))
        .collect()
}

fn at_info_or_above(events: Vec<CapturedEvent>) -> Vec<CapturedEvent> {
    by_level(events).0
}

fn in_order(events: &[CapturedEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.target.starts_with("routectl"))
        .filter(|e| !e.message.contains("request body"))
        .map(|e| format!("{} {} {:?}", e.level, e.target, e.message))
        .collect()
}

/// The lines at INFO or above, and those below.
fn by_level(events: Vec<CapturedEvent>) -> (Vec<CapturedEvent>, Vec<CapturedEvent>) {
    events
        .into_iter()
        .partition(|e| e.level <= tracing::Level::INFO)
}

/// A Messages client asking `target`, which answers `reply`.
pub(super) async fn ask(target: &'static str, reply: ResponseTemplate, streamed: bool) -> Outcome {
    ask_as(AnthropicIngress, json_headers(), target, reply, streamed).await
}

/// `client` asking `target` with `headers`.
async fn ask_as<A: IngressAdapter + 'static>(
    client: A,
    headers: HeaderMap,
    target: &'static str,
    reply: ResponseTemplate,
    streamed: bool,
) -> Outcome {
    let session = Session::with([(target, reply)]).await;
    let body = json!({"model": target, "max_tokens": 64, "stream": streamed,
                      "messages": [{"role": "user", "content": "hi"}]});
    let ((status, body), events) =
        with_capture(Box::pin(session.answer_to(headers, &body, client))).await;
    let order = in_order(&events);
    let (lines, debug_lines) = by_level(events);
    Outcome {
        status,
        body,
        lines,
        debug_lines,
        order,
    }
}

async fn ask_with_bad_chunk(target: &'static str) -> (Outcome, &'static str) {
    let (chunk, reason) = bad_chunk(target);
    let wire = [opening(target), chunk].concat();
    (ask(target, streaming(target, wire), true).await, reason)
}

#[tokio::test]
async fn a_refused_chunk_of_a_started_stream_is_logged_by_member_and_mismatch() {
    for target in TARGETS {
        let (outcome, reason) = ask_with_bad_chunk(target).await;

        let line = outcome.line(STREAM_FAILED);
        assert_eq!(line.level, tracing::Level::WARN, "{target}");
        assert_eq!(line.field("kind"), Some("rejected_chunk"), "{target}");
        assert_eq!(line.field("reason"), Some(reason), "{target}");
        assert!(outcome.quoting().is_empty(), "{:?}", outcome.quoting());
    }
}

/// A `null` in its place is read as none, any other type is not.
#[tokio::test]
async fn a_chunk_whose_reasoning_details_are_no_list_is_logged_by_member_and_mismatch() {
    for (details, found) in [
        (json!(MARKER), "string"),
        (json!({"deep": MARKER}), "object"),
    ] {
        let chunk = chat_chunk(json!({"reasoning_details": details}), None).1;
        let wire = [opening("chat"), event(&chunk.to_string())].concat();

        let outcome = ask("chat", streaming("chat", wire), true).await;

        let line = outcome.line(STREAM_FAILED);
        let reason = format!("choices[0].delta.reasoning_details: expected array, found {found}");
        assert_eq!(line.field("kind"), Some("rejected_chunk"), "{found}");
        assert_eq!(line.field("reason"), Some(reason.as_str()));
        assert!(outcome.quoting().is_empty(), "{:?}", outcome.quoting());
    }
}

#[tokio::test]
async fn a_refused_whole_reply_is_logged_by_member_and_mismatch() {
    for (target, body, reason) in bad_replies() {
        let outcome = ask(target, whole(target, &body), false).await;

        let line = outcome.line(REFUSED_WHOLE);
        assert_eq!(line.level, tracing::Level::ERROR, "{target}");
        assert_eq!(line.field("detail"), Some(reason), "{target}");
        assert!(outcome.quoting().is_empty(), "{:?}", outcome.quoting());
    }
}

/// The control of the stream's line: it shows the value when it is given the
/// text of the failed read, which a client reads before the head is sent.
#[test]
fn the_text_of_a_refused_chunk_would_show_the_value_in_the_line_of_the_stream() {
    let read = serde_json::from_value::<u32>(json!(MARKER)).expect_err("not a number");
    let error = routectl_core::Error::streaming(read.to_string());
    let class = StreamErrorClass::from_error(&error);

    let events = routectl_testkit::capture_events(|| {
        log_stream_failure(&error, &error.to_string(), &class);
    });

    let lines = at_info_or_above(events);
    let quoting: Vec<_> = quoting(&lines).iter().map(|e| e.message.as_str()).collect();
    assert_eq!(quoting, [STREAM_FAILED]);
}

/// An event of a known type with a wrong member does not end a Messages
/// stream. Only the DEBUG line about it holds the value.
#[tokio::test]
async fn a_skipped_event_of_a_messages_stream_is_quoted_by_no_line_at_info_or_above() {
    let skipped = json!({"type": "content_block_delta", "index": MARKER,
                         "delta": {"type": "text_delta", "text": MARKER}})
    .to_string();
    let frames = messages_frames(&[text_block()], ("end_turn", Value::Null));
    for target in ["anthropic-api", "invoke"] {
        // Arrange
        let frame = |data: &str| match target {
            "invoke" => invoke_frame(data),
            _ => event(data),
        };
        let mut wire: Vec<Vec<u8>> = frames.iter().map(|f| frame(&f.to_string())).collect();
        wire.insert(3, frame(&skipped));

        // Act
        let outcome = ask(target, streaming(target, wire.concat()), true).await;

        // Assert
        let events = event_payloads(&outcome.body);
        let last = events.last().map(|e| &e["type"]);
        assert_eq!(last, Some(&json!("message_stop")), "{target}");
        assert!(outcome.quoting().is_empty(), "{:?}", outcome.quoting());
        let below = quoting(&outcome.debug_lines);
        assert!(!below.is_empty(), "{target}: the event was not skipped");
    }
}

/// The control of the whole reply's line: it shows the value when it is given
/// the text of the failed read.
#[test]
fn the_text_of_a_failed_read_would_show_the_value() {
    let read = serde_json::from_value::<u32>(json!(MARKER)).expect_err("not a number");
    let error = routectl_core::Error::normalize_response("p", read.to_string());

    let events = routectl_testkit::capture_events(|| {
        let _ = map_error(ErrorEnvelopeShape::Anthropic, error);
    });

    assert_eq!(quoting(&at_info_or_above(events)).len(), 1);
}

/// A first chunk routectl refuses ends the request before its head is sent.
#[tokio::test]
async fn a_refused_first_chunk_is_logged_by_member_and_mismatch() {
    for target in TARGETS {
        let (chunk, reason) = bad_chunk(target);

        let outcome = ask(target, streaming(target, chunk), true).await;

        assert_eq!(outcome.status, 502, "{target}");
        // A Chat chunk that is JSON of another shape is the one refused as a
        // whole reply is.
        let logged = if target == "chat" {
            outcome.line(REFUSED_WHOLE).field("detail")
        } else {
            outcome.line(WALK_FAILED).field("error")
        };
        assert!(
            logged.is_some_and(|logged| logged.contains(reason)),
            "{target}: {logged:?}"
        );
        assert!(outcome.quoting().is_empty(), "{:?}", outcome.quoting());
    }
}

/// A request that may not fall back, whose first Chat chunk is not JSON and
/// comes after `delay`. The router logs nothing about how it ends.
async fn ask_without_fallback(delay: Duration) -> Outcome {
    let cut = format!(r#"{{"choices":[{{"index":0,"delta":{{"content":"{MARKER}"#);
    let reply = streaming("chat", event(&cut)).set_delay(delay);
    let mut headers = json_headers();
    headers.insert(
        "x-routectl-disable-fallbacks",
        HeaderValue::from_static("true"),
    );
    let outcome = ask_as(AnthropicIngress, headers, "chat", reply, true).await;
    let walked = outcome.lines.iter().filter(|e| e.message == WALK_FAILED);
    assert_eq!(walked.count(), 0, "{:?}", outcome.lines);
    outcome
}

fn assert_names_the_cut_chunk(outcome: &Outcome, message: &str) {
    let line = outcome.line(message);
    assert_eq!(line.level, tracing::Level::WARN);
    assert_eq!(line.field("kind"), Some("rejected_chunk"));
    assert_eq!(
        line.field("reason"),
        Some("incomplete JSON at line 1 column 57")
    );
    assert!(outcome.quoting().is_empty(), "{:?}", outcome.quoting());
}

#[tokio::test]
async fn a_first_chunk_refused_before_the_head_is_logged_when_no_fallback_is_allowed() {
    let outcome = ask_without_fallback(Duration::ZERO).await;

    assert_eq!(outcome.status, 502);
    assert_names_the_cut_chunk(&outcome, ANSWERED_WITH_ERROR);
}

#[tokio::test]
async fn a_first_chunk_refused_after_the_head_is_logged_when_no_fallback_is_allowed() {
    let outcome = ask_without_fallback(PAST_GRACE).await;

    assert_eq!(outcome.status, 200);
    assert_names_the_cut_chunk(&outcome, STREAM_FAILED);
}

/// A stream error of any other cause gets no line of its own from the error
/// response.
#[test]
fn an_error_response_logs_no_stream_error_without_a_defect() {
    for error in [
        routectl_core::Error::streaming("t"),
        routectl_core::Error::stream_cut("t"),
    ] {
        let events = routectl_testkit::capture_events(|| {
            let _ = map_error(ErrorEnvelopeShape::Anthropic, error);
        });

        let lines = at_info_or_above(events);
        assert!(lines.is_empty(), "{lines:?}");
    }
}

/// A tool call the renderer cannot place ends the stream. Its numbers are the
/// provider's, and neither the log nor the client is given them.
#[tokio::test]
async fn a_tool_call_that_cannot_be_rendered_is_logged_without_its_numbers() {
    let call = |choice: u64, index: u64, name: &str| {
        let calls = json!([{"index": index, "id": "c", "type": "function",
                            "function": {"name": name, "arguments": ""}}]);
        let mut chunk = chat_chunk(json!({"tool_calls": calls}), None).1;
        chunk["choices"][0]["index"] = json!(choice);
        event(&chunk.to_string())
    };
    let over_the_maximum = call(0, 987_654, "f");
    let renamed = [call(7654, 87, "f"), call(7654, 87, "g")].concat();

    let messages = ask(
        "chat",
        streaming("chat", [opening("chat"), over_the_maximum].concat()),
        true,
    )
    .await;
    let chat = ask_as(
        OpenAiIngress,
        json_headers(),
        "chat",
        streaming("chat", [opening("chat"), renamed].concat()),
        true,
    )
    .await;

    for (outcome, text) in [
        (
            &messages,
            "anthropic ingress: tool_call index exceeds maximum of 4096",
        ),
        (
            &chat,
            "openai ingress: streamed tool call function.name changed within one call",
        ),
    ] {
        let line = outcome.line("ingress chunk render failed");
        assert_eq!(
            line.field("error"),
            Some(format!("Streaming({text:?})").as_str())
        );
    }
    let messages = String::from_utf8(messages.body).expect("UTF-8");
    let chat = String::from_utf8(chat.body).expect("UTF-8");
    assert!(
        messages.ends_with(
            "data: {\"error\":{\"message\":\"upstream stream error\",\"type\":\"api_error\"},\
             \"type\":\"error\"}\nevent: error\n\n"
        ),
        "{messages}"
    );
    assert!(chat.ends_with("data: {\"error\":{\"code\":\"api_error\",\"message\":\"upstream stream error\",\"type\":\"api_error\"}}\n\ndata: [DONE]\n\n"), "{chat}");
}

#[tokio::test]
async fn a_cut_and_a_provider_error_are_not_logged_as_a_refused_chunk() {
    let busy = json!({"error": {"message": "busy", "code": 503}});
    let overloaded = json!({"type": "error",
                            "error": {"type": "overloaded_error", "message": "busy"}});
    let mut rows: Vec<_> = TARGETS
        .map(|target| (target, Vec::new(), "connection_cut"))
        .into();
    rows.extend([
        ("chat", event(&busy.to_string()), "provider_error"),
        ("gemini", event(&busy.to_string()), "provider_error"),
        (
            "anthropic-api",
            event(&overloaded.to_string()),
            "provider_error",
        ),
        (
            "invoke",
            invoke_frame(&overloaded.to_string()),
            "provider_error",
        ),
    ]);
    for (target, then, kind) in rows {
        let wire = [opening(target), then].concat();

        let outcome = ask(target, streaming(target, wire), true).await;

        let line = outcome.line(STREAM_FAILED);
        assert_eq!(line.field("kind"), Some(kind), "{target}");
        assert_eq!(line.field("reason"), None, "{target}");
    }
}

/// The client's error names neither the member nor the mismatch.
#[tokio::test]
async fn the_client_of_a_refused_reply_reads_the_fixed_error() {
    let envelope = |message: &str| json!({"type": "error", "error": {"type": "api_error", "message": message}});
    for target in TARGETS {
        let (outcome, _) = ask_with_bad_chunk(target).await;

        assert_eq!(outcome.status, 200, "{target}");
        let events = event_payloads(&outcome.body);
        let errors: Vec<_> = events.iter().filter(|e| e["type"] == "error").collect();
        assert_eq!(errors, [&envelope("upstream stream error")], "{target}");
        assert_eq!(events.last(), errors.last().copied(), "{target}");
    }
    for (target, body, _) in bad_replies() {
        let outcome = ask(target, whole(target, &body), false).await;

        assert_eq!(outcome.status, 502, "{target}");
        let error: Value = serde_json::from_slice(&outcome.body).expect("JSON");
        assert_eq!(
            error,
            envelope("upstream response could not be processed"),
            "{target}"
        );
    }
}

/// Before its head is sent a stream's client reads the text of the failed
/// read; the log's words do not replace it.
#[tokio::test]
async fn the_client_of_a_refused_first_chunk_reads_the_text_of_the_read() {
    let quoted = format!("invalid type: string \"{MARKER}\", expected u32");
    let cut = "streaming: bad sse json: EOF while parsing a string at line 1 column 52";
    let rows = [
        (
            "chat",
            "upstream response could not be processed".to_string(),
        ),
        ("anthropic-api", cut.to_string()),
        ("invoke", cut.to_string()),
        (
            "converse",
            format!(
                "streaming: bedrock converse-stream contentBlockDelta payload parse failed \
                 (provider=bedrock:p): {quoted} at line 1 column 37"
            ),
        ),
        (
            "responses",
            format!(
                "streaming: openai-responses provider `responses`: bad SSE json: {quoted} \
                 at line 1 column 57"
            ),
        ),
        (
            "gemini",
            format!("streaming: gemini provider `gemini`: bad SSE json: {quoted}"),
        ),
    ];
    for (target, message) in rows {
        let (chunk, _) = bad_chunk(target);

        let outcome = ask(target, streaming(target, chunk), true).await;

        let error: Value = serde_json::from_slice(&outcome.body).expect("JSON");
        assert_eq!(error["error"]["message"], message, "{target}");
    }
}

const NEXT: &str = "refusing-anthropic-api";

/// A Messages client asking a chain of `target`, which answers `reply`, and
/// then a target whose reply has text. The outcome, and the calls each took.
async fn ask_chain(
    target: &'static str,
    reply: ResponseTemplate,
    streamed: bool,
) -> (Outcome, [usize; 2]) {
    let frames = messages_frames(
        &[json!({"type": "text", "text": "next"})],
        ("end_turn", Value::Null),
    );
    let next = if streamed {
        let wire = frames.iter().flat_map(|f| event(&f.to_string())).collect();
        streaming(NEXT, wire)
    } else {
        let text = [json!({"type": "text", "text": "next"})];
        whole(NEXT, &messages_body(&text, ("end_turn", Value::Null)))
    };
    let session = Session::chained("chain", [(target, reply), (NEXT, next)]).await;
    let body = json!({"model": "chain", "max_tokens": 64, "stream": streamed,
                      "messages": [{"role": "user", "content": "hi"}]});
    let ((status, body), events) = with_capture(Box::pin(session.answer_to(
        json_headers(),
        &body,
        AnthropicIngress,
    )))
    .await;
    let order = in_order(&events);
    let (lines, debug_lines) = by_level(events);
    let calls = [session.calls(target).await, session.calls(NEXT).await];
    let outcome = Outcome {
        status,
        body,
        lines,
        debug_lines,
        order,
    };
    (outcome, calls)
}

fn assert_the_next_target_answered(
    target: &str,
    reason: &str,
    (outcome, calls): &(Outcome, [usize; 2]),
) {
    let body = String::from_utf8_lossy(&outcome.body);
    assert_eq!(outcome.status, 200, "{target}: {body}");
    assert!(body.contains("next"), "{target}: {body}");
    assert!(!body.contains("error"), "{target}: {body}");
    assert_eq!(*calls, [1, 1], "{target}");
    let line = outcome.line("fallback to next");
    assert_eq!(line.level, tracing::Level::WARN, "{target}");
    assert!(
        line.field("error").is_some_and(|e| e.contains(reason)),
        "{target}: {line:?}"
    );
    assert!(outcome.quoting().is_empty(), "{:?}", outcome.quoting());
}

#[tokio::test]
async fn a_refused_whole_reply_is_answered_by_the_next_target_and_logged() {
    for (target, body, reason) in bad_replies() {
        let answered = ask_chain(target, whole(target, &body), false).await;

        assert_the_next_target_answered(target, reason, &answered);
    }
}

#[tokio::test]
async fn a_refused_first_chunk_is_answered_by_the_next_target_and_logged() {
    for target in TARGETS {
        let (chunk, reason) = bad_chunk(target);

        let answered = ask_chain(target, streaming(target, chunk), true).await;

        assert_the_next_target_answered(target, reason, &answered);
    }
}

/// Once the client has some of the answer, no other target may continue it.
#[tokio::test]
async fn a_chunk_refused_after_content_ends_the_stream_without_the_next_target() {
    for target in TARGETS {
        let (chunk, _) = bad_chunk(target);
        let wire = [opening(target), chunk].concat();

        let (outcome, calls) = ask_chain(target, streaming(target, wire), true).await;

        assert_eq!(calls, [1, 0], "{target}");
        let events = event_payloads(&outcome.body);
        assert_eq!(
            events.last().map(|e| &e["type"]),
            Some(&json!("error")),
            "{target}"
        );
    }
}
