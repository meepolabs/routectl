//! What the log and the client get of a stream event with a wrong member that
//! routectl does not refuse the reply for: one WARN per reply that names the
//! member and the mismatch, holds no value and no member name the provider
//! chose, and leaves the client's bytes as they are. Every request runs
//! through the real `ingress_handle` against loopback mocks.

use routectl_testkit::CapturedEvent;
use serde_json::{Value, json};

use super::rejected_reply_log_e2e_tests::{MARKER, Outcome, ask, event, invoke_frame, streaming};
use super::reply_content_e2e_tests::{messages_frames, text_block};

const TOLERATED: &str = "upstream stream event has a wrong member; what it held may be lost";
/// How often the provider sends the wrong shape in one reply.
const TIMES: usize = 3;

/// A value that looks like a credential.
fn secret() -> String {
    format!("sk-ant-api03-{MARKER}-0123456789abcdef")
}

/// An object where a string belongs, with a member name of the provider's own.
fn nested() -> Value {
    json!({MARKER: secret()})
}

struct Row {
    name: &'static str,
    targets: &'static [&'static str],
    events: Vec<Value>,
    event_type: &'static str,
    reason: &'static str,
}

/// A healthy Messages stream of one text block with `wrong` inside it.
fn messages_with(wrong: &Value) -> Vec<Value> {
    let mut frames = messages_frames(&[text_block()], ("end_turn", Value::Null));
    for _ in 0..TIMES {
        frames.insert(3, wrong.clone());
    }
    frames
}

/// A Responses stream of one text that ends in `kind`, whose usage says that
/// the input had `input_tokens`.
fn responses_ending(kind: &str, input_tokens: &Value) -> Vec<Value> {
    let status = kind.trim_start_matches("response.");
    vec![
        json!({"type": "response.created", "response": {"id": "r", "model": "m"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"type": "message", "id": "m1", "role": "assistant", "content": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "delta": "hello"}),
        json!({"type": kind, "response": {
            "id": "r", "model": "m", "status": status, MARKER: MARKER,
            "error": {"code": "server_error", "message": "busy"},
            "usage": {"input_tokens": input_tokens, "output_tokens": 1, "total_tokens": 2}}}),
    ]
}

fn rows() -> Vec<Row> {
    let messages = |name, wrong: Value, event_type, reason| Row {
        name,
        targets: &["anthropic-api", "invoke"],
        events: messages_with(&wrong),
        event_type,
        reason,
    };
    let responses = |event_type| Row {
        name: event_type,
        targets: &["responses"],
        events: responses_ending(event_type, &json!(secret())),
        event_type,
        reason: "response.usage.input_tokens: expected u32, found string",
    };
    vec![
        messages(
            "event",
            json!({"type": "content_block_delta", "index": secret(),
                   "delta": {"type": "text_delta", "text": MARKER}, MARKER: 1}),
            "content_block_delta",
            "index: expected u32, found string",
        ),
        messages(
            "content block",
            json!({"type": "content_block_start", "index": 1,
                   "content_block": {"type": "text", "text": nested(), MARKER: 1}}),
            "content_block_start",
            "content_block.text: expected string, found object",
        ),
        messages(
            "delta",
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": nested(), MARKER: 1}}),
            "content_block_delta",
            "delta.text: expected string, found object",
        ),
        responses("response.completed"),
        responses("response.incomplete"),
        responses("response.failed"),
        responses("response.cancelled"),
    ]
}

async fn stream(target: &'static str, events: &[Value]) -> Outcome {
    let frame = |e: &Value| match target {
        "invoke" => invoke_frame(&e.to_string()),
        _ => event(&e.to_string()),
    };
    let wire = events.iter().flat_map(frame).collect();
    ask(target, streaming(target, wire), true).await
}

fn tolerated(outcome: &Outcome) -> Vec<&CapturedEvent> {
    let lines = outcome.lines.iter();
    lines.filter(|line| line.message == TOLERATED).collect()
}

#[tokio::test]
async fn a_tolerated_wrong_member_is_logged_once_per_reply_without_what_was_sent() {
    for row in rows() {
        for target in row.targets {
            let outcome = stream(target, &row.events).await;

            let case = format!("{} from {target}", row.name);
            let lines = tolerated(&outcome);
            assert_eq!(lines.len(), 1, "{case}: {:?}", outcome.lines);
            let line = lines[0];
            assert_eq!(line.level, tracing::Level::WARN, "{case}");
            let provider = if *target == "invoke" {
                "bedrock:p"
            } else {
                *target
            };
            assert_eq!(line.field("provider"), Some(provider), "{case}");
            assert_eq!(line.field("event_type"), Some(row.event_type), "{case}");
            assert_eq!(line.field("reason"), Some(row.reason), "{case}");
            assert_eq!(line.fields.len(), 3, "{case}: {line:?}");
            assert!(
                outcome.quoting().is_empty(),
                "{case}: {:?}",
                outcome.quoting()
            );
        }
    }
}

fn sent(event: &str, data: &str) -> String {
    format!("data: {data}\nevent: {event}\n\n")
}

/// The opening of a reply from `target` with `id`, up to its `text`.
fn opened(id: &str, target: &str, input_tokens: u32, text: &str) -> String {
    [
        sent("message_start", &format!(
            r#"{{"message":{{"content":[],"id":"{id}","model":"{target}","role":"assistant","stop_reason":null,"stop_sequence":null,"type":"message","usage":{{"input_tokens":{input_tokens},"output_tokens":0}}}},"type":"message_start"}}"#
        )),
        sent("content_block_start", r#"{"content_block":{"text":"","type":"text"},"index":0,"type":"content_block_start"}"#),
        sent("content_block_delta", &format!(
            r#"{{"delta":{{"text":"{text}","type":"text_delta"}},"index":0,"type":"content_block_delta"}}"#
        )),
    ]
    .concat()
}

/// The bytes a Messages client gets of the reply of `row` from `target`.
fn client_bytes(row: &Row, target: &str) -> String {
    let stop = sent(
        "content_block_stop",
        r#"{"index":0,"type":"content_block_stop"}"#,
    );
    let end = sent("message_stop", r#"{"type":"message_stop"}"#);
    let secret = secret();
    let messages = |deltas: String, blocks: String| {
        let finish = sent(
            "message_delta",
            r#"{"delta":{"stop_reason":"end_turn","stop_sequence":null},"type":"message_delta","usage":{"input_tokens":3,"output_tokens":9}}"#,
        );
        [
            opened("msg_1", target, 3, "checking both"),
            deltas,
            stop.clone(),
            blocks,
            finish,
            end.clone(),
        ]
        .concat()
    };
    match row.name {
        "event" => messages(String::new(), String::new()),
        "content block" => {
            let block = |index: usize| {
                sent("content_block_start", &format!(
                    r#"{{"type":"content_block_start","index":{index},"content_block":{{"text":{{"{MARKER}":"{secret}"}},"type":"text","{MARKER}":1}}}}"#
                )) + &sent("content_block_stop", &format!(r#"{{"type":"content_block_stop","index":{index}}}"#))
            };
            messages(String::new(), (1..=TIMES).map(block).collect())
        }
        "delta" => messages(
            sent("content_block_delta", &format!(
                r#"{{"delta":{{"text":{{"{MARKER}":"{secret}"}},"type":"text_delta","{MARKER}":1}},"index":0,"type":"content_block_delta"}}"#
            ))
            .repeat(TIMES),
            String::new(),
        ),
        "response.completed" | "response.incomplete" => {
            opened("r", target, 23, "hello") + &stop + &end
        },
        "response.failed" | "response.cancelled" => {
            opened("r", target, 23, "hello")
                + &sent("error", r#"{"error":{"message":"upstream stream error (HTTP 0)","type":"api_error"},"type":"error"}"#)
        }
        other => panic!("no such row: {other}"),
    }
}

#[tokio::test]
async fn a_tolerated_wrong_member_leaves_the_rest_of_the_reply_as_it_is() {
    for row in rows() {
        for target in row.targets {
            let outcome = stream(target, &row.events).await;

            let client = String::from_utf8(outcome.body).expect("UTF-8");
            assert_eq!(outcome.status, 200, "{} from {target}", row.name);
            assert_eq!(
                client,
                client_bytes(&row, target),
                "{} from {target}",
                row.name
            );
        }
    }
}

#[tokio::test]
async fn a_well_formed_reply_logs_no_wrong_member() {
    let messages = messages_frames(&[text_block()], ("end_turn", Value::Null));
    let responses = |kind| ("responses", responses_ending(kind, &json!(1)));
    for (target, events) in [
        ("anthropic-api", messages.clone()),
        ("invoke", messages),
        responses("response.completed"),
        responses("response.incomplete"),
        responses("response.failed"),
        responses("response.cancelled"),
    ] {
        let outcome = stream(target, &events).await;

        assert_eq!(outcome.status, 200, "{target}");
        assert!(tolerated(&outcome).is_empty(), "{:?}", outcome.lines);
    }
}
