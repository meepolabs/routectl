//! What an error a provider reports leaves in the log of a whole request, and
//! what its client reads. With prompt redaction on, the provider's words show
//! as their length on every line; the client's reply and what is learned are
//! the same either way. Every request runs through the real `ingress_handle`;
//! upstreams are loopback mocks.

use std::collections::BTreeMap;

use routectl_testkit::CapturedEvent;
use serde_json::json;
use wiremock::ResponseTemplate;

use super::rejected_reply_log_e2e_tests::{Outcome, ask, event, invoke_frame, opening, streaming};
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::event_payloads;
use crate::test_child::{current_thread, in_child};

const WORDS: &str = "zq the words of a prompt";
const STREAM_FAILED: &str = "upstream stream error -- emitting terminal error event";
const WALK_FAILED: &str = "chain exhausted; no fallback target available; request will fail";

fn hiding() -> [(&'static str, String); 1] {
    [("ROUTECTL_LOG_REDACT_PROMPTS", "1".to_owned())]
}

/// Run `body` in a child with prompt redaction on.
macro_rules! with_redaction_on {
    ($test:literal, $body:expr) => {
        in_child(module_path!(), $test, &hiding(), |_| {
            current_thread(Box::pin($body));
        })
    };
}

/// Run `body` in a child with prompt redaction off.
macro_rules! with_redaction_off {
    ($test:literal, $body:expr) => {
        in_child(module_path!(), $test, &[], |_| {
            current_thread(Box::pin($body));
        })
    };
}

/// The error event of each target that has one, and the label that stays.
fn error_events() -> [(&'static str, Vec<u8>, &'static str); 6] {
    let coded = json!({"error": {"message": WORDS, "code": 503, "type": "busy_error",
                                 "status": "UNAVAILABLE"}});
    let typed = json!({"type": "error",
                       "error": {"type": "permission_error", "message": WORDS}});
    let failed = json!({"type": "response.failed", "response": {"id": "r", "status": "failed",
        "error": {"code": "server_error", "message": WORDS}}});
    [
        ("chat", event(&coded.to_string()), "busy_error"),
        ("gemini", event(&coded.to_string()), "UNAVAILABLE"),
        (
            "anthropic-api",
            event(&typed.to_string()),
            "permission_error",
        ),
        (
            "invoke",
            invoke_frame(&typed.to_string()),
            "permission_error",
        ),
        ("responses", event(&failed.to_string()), "server_error"),
        (
            "converse",
            converse_frame("accessDeniedException", &json!({"message": WORDS})),
            "403",
        ),
    ]
}

fn all_lines(outcome: &Outcome) -> Vec<&CapturedEvent> {
    outcome.lines.iter().chain(&outcome.debug_lines).collect()
}

fn quoting<'a>(lines: &[&'a CapturedEvent]) -> Vec<&'a CapturedEvent> {
    lines
        .iter()
        .copied()
        .filter(|e| format!("{e:?}").contains(WORDS))
        .collect()
}

fn the_line<'a>(outcome: &'a Outcome, message: &str) -> &'a CapturedEvent {
    let said: Vec<_> = outcome
        .lines
        .iter()
        .filter(|e| e.message == message)
        .collect();
    assert_eq!(said.len(), 1, "one `{message}`: {:?}", outcome.lines);
    said[0]
}

/// `target` failing with `error` once its reply has begun.
async fn mid_stream(target: &'static str, error: &[u8]) -> Outcome {
    let wire = [opening(target), error.to_vec()].concat();
    ask(target, streaming(target, wire), true).await
}

fn last_error(outcome: &Outcome) -> String {
    let events = event_payloads(&outcome.body);
    let last = events.last().expect("a terminal event");
    last["error"]["message"].as_str().expect("text").to_owned()
}

#[test]
fn a_streamed_error_event_shows_no_words_with_redaction_on() {
    with_redaction_on!(
        "a_streamed_error_event_shows_no_words_with_redaction_on",
        async {
            for (target, error, label) in error_events() {
                let later = mid_stream(target, &error).await;
                let first = ask(target, streaming(target, error), true).await;

                for outcome in [&later, &first] {
                    let quoting = quoting(&all_lines(outcome));
                    assert!(quoting.is_empty(), "{target}: {quoting:?}");
                }
                let line = the_line(&later, STREAM_FAILED);
                assert_eq!(line.field("kind"), Some("provider_error"), "{target}");
                let ended = the_line(&first, WALK_FAILED).field("error").expect("error");
                assert!(ended.contains("<redacted len="), "{target}: {ended}");
                assert!(ended.contains(label), "{target}: {ended}");
            }
        }
    );
}

/// A Responses failure for the size of its input carries the error envelope,
/// so its message reaches a client whose stream has begun.
fn too_long() -> Vec<u8> {
    event(
        &json!({"type": "response.failed", "response": {"id": "r", "status": "failed",
            "error": {"code": "context_length_exceeded", "message": WORDS}}})
        .to_string(),
    )
}

#[test]
fn a_message_the_client_reads_mid_stream_is_a_length_in_the_line() {
    with_redaction_on!(
        "a_message_the_client_reads_mid_stream_is_a_length_in_the_line",
        async {
            let outcome = mid_stream("responses", &too_long()).await;

            let line = the_line(&outcome, STREAM_FAILED);
            assert_eq!(
                line.field("detail"),
                Some("upstream stream error (HTTP 400): <redacted len=24>")
            );
            assert_eq!(
                last_error(&outcome),
                format!("upstream stream error (HTTP 400): {WORDS}")
            );
        }
    );
}

/// Whole 200 replies that hold an error object.
fn failed_replies() -> [(&'static str, ResponseTemplate); 2] {
    let failed = json!({"type": "response.failed", "response": {"id": "r", "status": "failed",
        "output": [], "error": {"code": "server_error", "message": WORDS}}});
    let chosen = json!({"id": "c", "model": "m", "choices": [{"index": 0,
        "message": {"role": "assistant", "content": "ok"}, "finish_reason": "error",
        "error": {"code": 502, "message": WORDS}}]});
    [
        (
            "responses",
            streaming("responses", event(&failed.to_string())),
        ),
        ("chat", ResponseTemplate::new(200).set_body_json(chosen)),
    ]
}

fn traced_reply(outcome: &Outcome) -> &str {
    let line = outcome
        .debug_lines
        .iter()
        .find(|e| e.message == "upstream success body");
    line.and_then(|e| e.field("body")).expect("traced reply")
}

#[test]
fn an_error_inside_a_200_reply_is_traced_without_its_words() {
    with_redaction_on!(
        "an_error_inside_a_200_reply_is_traced_without_its_words",
        async {
            for (target, reply) in failed_replies() {
                let outcome = ask(target, reply, false).await;

                let traced = traced_reply(&outcome);
                assert!(traced.contains("<redacted len=24>"), "{target}: {traced}");
                let quoting = quoting(&all_lines(&outcome));
                assert!(quoting.is_empty(), "{target}: {quoting:?}");
            }
        }
    );
}

/// A refusal whose type and code are words rather than labels.
fn worded_labels() -> ResponseTemplate {
    ResponseTemplate::new(418)
        .set_body_json(json!({"error": {"type": WORDS, "code": WORDS, "message": "m"}}))
}

#[test]
fn a_type_that_is_words_is_in_no_line_with_redaction_on() {
    with_redaction_on!(
        "a_type_that_is_words_is_in_no_line_with_redaction_on",
        async {
            let outcome = ask("chat", worded_labels(), false).await;

            let quoting = quoting(&all_lines(&outcome));
            assert!(quoting.is_empty(), "{quoting:?}");
        }
    );
}

/// What each request of [`asked`] leaves, recorded with prompt redaction off on
/// the code that had no rule for error text yet: this module was added to that
/// code with [`recorded`] replaced by a write of `asked` to the file.
const RECORDED: &str = include_str!("../../tests/fixtures/error_text_switch_off.json");

/// What one request leaves.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Left {
    /// The status and the bytes its client reads.
    client: String,
    /// The lines about the error, with their fields.
    about_the_error: Vec<String>,
    /// [`Outcome::order`].
    order: Vec<String>,
}

type Asked = BTreeMap<String, Left>;

fn recorded() -> Asked {
    serde_json::from_str(RECORDED).expect("the recorded requests")
}

/// The lines of `outcome` that can hold what the provider said.
fn lines_about_the_error(outcome: &Outcome) -> Vec<String> {
    const FIELDS: [&str; 7] = [
        "error",
        "detail",
        "body",
        "body_excerpt",
        "upstream_type",
        "upstream_code",
        "upstream_param",
    ];
    all_lines(outcome)
        .into_iter()
        .filter(|e| !e.message.contains("request body"))
        .filter(|e| e.message == WORDS || FIELDS.iter().any(|field| e.field(field).is_some()))
        .map(|e| {
            let mut line = format!("{} {} {:?}", e.level, e.target, e.message);
            for (name, value) in &e.fields {
                line.push_str(&format!(" {name}={value}"));
            }
            line
        })
        .collect()
}

async fn asked() -> Asked {
    let mut outcomes = Vec::new();
    for (target, error, _) in error_events() {
        outcomes.push((
            format!("{target}, mid-stream"),
            mid_stream(target, &error).await,
        ));
        let first = ask(target, streaming(target, error), true).await;
        outcomes.push((format!("{target}, first event"), first));
    }
    let long = mid_stream("responses", &too_long()).await;
    outcomes.push(("responses, input too long".to_owned(), long));
    for (target, reply) in failed_replies() {
        outcomes.push((
            format!("{target}, whole reply"),
            ask(target, reply, false).await,
        ));
    }
    // With its echo the long one runs past the excerpt a Bedrock lane carries,
    // and would not without it.
    let long = json!({"echo": {"content": WORDS.repeat(40)},
        "error": {"message": WORDS.repeat(12)}});
    let short = json!({"input": {"content": WORDS}, "error": {"message": WORDS}});
    for target in [
        "chat",
        "gemini",
        "anthropic-api",
        "invoke",
        "converse",
        "responses",
    ] {
        for (size, body) in [("long", &long), ("short", &short)] {
            let refusal = ResponseTemplate::new(400).set_body_json(body);
            let outcome = ask(target, refusal, false).await;
            outcomes.push((format!("{target}, refusal with a {size} message"), outcome));
        }
    }
    let worded = ask("chat", worded_labels(), false).await;
    outcomes.push(("chat, worded labels".to_owned(), worded));
    outcomes
        .into_iter()
        .map(|(request, outcome)| {
            let client = String::from_utf8(outcome.body.clone()).expect("UTF-8");
            let client = format!("{} {}", outcome.status, without_new_id(&client));
            let left = Left {
                client,
                about_the_error: lines_about_the_error(&outcome),
                order: outcome.order,
            };
            (request, left)
        })
        .collect()
}

/// `reply` with the message id routectl made up for it, if any, as `msg_new`.
fn without_new_id(reply: &str) -> String {
    const HEX_DIGITS: usize = 32;
    let is_new = |rest: &str| {
        let id = rest.as_bytes().get(..HEX_DIGITS);
        id.is_some_and(|id| id.iter().all(u8::is_ascii_hexdigit))
    };
    match reply.split_once("\"msg_") {
        Some((before, rest)) if is_new(rest) => {
            format!("{before}\"msg_new{}", &rest[HEX_DIGITS..])
        }
        _ => reply.to_owned(),
    }
}

fn client_bytes(asked: &Asked) -> BTreeMap<&str, &str> {
    let clients = asked.iter();
    clients
        .map(|(request, left)| (request.as_str(), left.client.as_str()))
        .collect()
}

#[test]
fn with_redaction_off_each_line_and_reply_is_as_recorded() {
    with_redaction_off!(
        "with_redaction_off_each_line_and_reply_is_as_recorded",
        async {
            let asked = asked().await;

            // A stream that has begun logs the status alone.
            let quotes = |request: &str| !request.ends_with("mid-stream");
            for (request, left) in asked.iter().filter(|(request, _)| quotes(request)) {
                let lines = &left.about_the_error;
                assert!(
                    lines.iter().any(|line| line.contains(WORDS)),
                    "{request}: {lines:#?}"
                );
            }
            assert_eq!(asked, recorded());
        }
    );
}

#[test]
fn with_redaction_on_each_client_reads_the_same_bytes() {
    with_redaction_on!(
        "with_redaction_on_each_client_reads_the_same_bytes",
        async {
            let asked = asked().await;

            assert_eq!(client_bytes(&asked), client_bytes(&recorded()));
            for (request, left) in &asked {
                assert!(!left.about_the_error.is_empty(), "{request}");
                assert!(
                    !left.about_the_error.iter().any(|line| line.contains(WORDS)),
                    "{request}: {left:#?}"
                );
            }
        }
    );
}
