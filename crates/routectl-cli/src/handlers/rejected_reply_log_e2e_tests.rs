//! What the log and the client get of a reply routectl cannot accept, on every
//! provider format, streamed and whole: the log names the member and the
//! mismatch, no line at INFO or above holds a value of the reply, and the
//! client's error is the same as for any other unusable reply. Every request
//! runs through the real `ingress_handle`. Upstreams are loopback mocks; no
//! test leaves the host.

use base64::Engine as _;
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::ingress_handle::map_error;
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{chat_chunk, messages_body, messages_frames, text_block};
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::event_payloads;
use crate::ingress::ErrorEnvelopeShape;
use crate::ingress::anthropic::AnthropicIngress;

/// A value of the reply. No log line at INFO or above may hold it.
const MARKER: &str = "zq-reply-value";
const STREAM_FAILED: &str = "upstream stream error -- emitting terminal error event";
const WALK_FAILED: &str = "chain exhausted; no fallback target available; request will fail";
const REFUSED_WHOLE: &str = "response normalization failed; suppressed in HTTP response";

const TARGETS: [&str; 6] = [
    "chat",
    "anthropic-api",
    "invoke",
    "converse",
    "responses",
    "gemini",
];

fn event(data: &str) -> Vec<u8> {
    format!("data: {data}\n\n").into_bytes()
}

fn invoke_frame(data: &str) -> Vec<u8> {
    let bytes = base64::engine::general_purpose::STANDARD.encode(data);
    converse_frame("chunk", &json!({ "bytes": bytes }))
}

/// Some of a healthy stream with text in it, without its end.
fn opening(target: &str) -> Vec<u8> {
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
            "output[0].content[0].annotations: expected array, found string",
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

fn streaming(target: &str, wire: Vec<u8>) -> ResponseTemplate {
    let kind = match target {
        "invoke" | "converse" => "application/vnd.amazon.eventstream",
        _ => "text/event-stream",
    };
    ResponseTemplate::new(200).set_body_raw(wire, kind)
}

struct Outcome {
    status: u16,
    body: Vec<u8>,
    /// Every line at INFO or above.
    lines: Vec<CapturedEvent>,
}

impl Outcome {
    /// The one line that says `message`.
    fn line(&self, message: &str) -> &CapturedEvent {
        let said: Vec<_> = self.lines.iter().filter(|e| e.message == message).collect();
        assert_eq!(said.len(), 1, "one `{message}`: {:?}", self.lines);
        said[0]
    }

    fn quoting(&self) -> Vec<&CapturedEvent> {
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
    events
        .into_iter()
        .filter(|e| e.level <= tracing::Level::INFO)
        .collect()
}

/// A Messages client asking `target`, which answers `reply`.
async fn ask(target: &'static str, reply: ResponseTemplate, streamed: bool) -> Outcome {
    let session = Session::with([(target, reply)]).await;
    let body = json!({"model": target, "max_tokens": 64, "stream": streamed,
                      "messages": [{"role": "user", "content": "hi"}]});
    let ((status, body), events) =
        with_capture(Box::pin(session.answer(&body, AnthropicIngress))).await;
    Outcome {
        status,
        body,
        lines: at_info_or_above(events),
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

/// The control of the two tests above: the line they read shows the value when
/// it is given the text of the failed read.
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
