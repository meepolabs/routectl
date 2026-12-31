//! What a provider's refusal leaves in the log, over HTTP on every lane: with
//! prompt redaction on, its words show as their length and its type, code,
//! field and status stay; with it off every line shows the words. What the
//! returned error carries for the client is the same either way.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::StreamExt as _;
use routectl_core::{ChatRequest, Error, InMemoryProjectCache, Provider as _, StaticToken};
use routectl_testkit::child_process::in_child;
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::json;
use tracing::Level;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::gemini::{GeminiConfig, GeminiProvider};
use crate::rate_limit_line_tests::{Lane, provider};

const WORDS: &str = "zq the words of a prompt";
/// A single word of a prompt, which reads like a label.
const WORD: &str = "zqcodeword";
/// Every line of [`switch_off_lines`], recorded with prompt redaction off on
/// the code that had no rule for error text yet: this module was added to that
/// code with [`assert_recorded`] writing `lines` to the file.
const RECORDED: &str = include_str!("../tests/fixtures/error_text_lines_switch_off.json");
const LANES: [Lane; 7] = [
    Lane::OpenAiCompat,
    Lane::OpenAiResponses,
    Lane::Anthropic,
    Lane::GeminiKey,
    Lane::GeminiCloudCode,
    Lane::BedrockInvoke,
    Lane::BedrockConverse,
];

struct Refused {
    /// The WARN with a `body_excerpt`.
    excerpt: String,
    /// The DEBUG `upstream error body`.
    debug_body: String,
    /// The error as the retry and fallback lines render it.
    rendered: String,
    /// The two lines above, whole.
    lines: [String; 2],
    carried: String,
    events: Vec<CapturedEvent>,
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        messages: vec![routectl_core::test_utils::user_msg("hi")].into(),
        max_tokens: Some(16),
        ..Default::default()
    }
}

async fn refused(lane: Lane, status: u16, body: &str) -> Refused {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status).set_body_raw(body.to_owned(), "text/plain"))
        .mount(&server)
        .await;
    let provider = provider(lane, server.uri()).await;
    let (result, events) = with_capture(provider.complete(request())).await;
    let error = result.expect_err("the upstream refused");
    let rendered = format!("{error:?}");
    let Error::Upstream { body: carried, .. } = error else {
        panic!("{lane:?}: {rendered}");
    };
    let shown = |level: Level, field: &str| {
        let found: Vec<_> = events
            .iter()
            .filter(|e| e.level == level)
            .filter_map(|e| e.field(field))
            .collect();
        assert_eq!(found.len(), 1, "{lane:?} {field}: {events:?}");
        found[0].to_owned()
    };
    let whole = |level: Level, field: &str| {
        let line = events
            .iter()
            .find(|e| e.level == level && e.field(field).is_some());
        line_text(line.expect("the line"))
    };
    Refused {
        lines: [
            whole(Level::WARN, "body_excerpt"),
            whole(Level::DEBUG, "body"),
        ],
        excerpt: shown(Level::WARN, "body_excerpt"),
        debug_body: shown(Level::DEBUG, "body"),
        rendered,
        carried,
        events,
    }
}

/// `event` with everything it says.
fn line_text(event: &CapturedEvent) -> String {
    let mut text = format!("{} {} {:?}", event.level, event.target, event.message);
    for (name, value) in &event.fields {
        text.push_str(&format!(" {name}={value}"));
    }
    text
}

/// The error of a Cloud Code request whose onboarding `status` and `body`
/// refuse, as the retry and fallback lines render it.
async fn refused_onboarding(status: u16, body: &str) -> String {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status).set_body_raw(body.to_owned(), "text/plain"))
        .mount(&server)
        .await;
    let mut cfg = GeminiConfig::new_cloud_code(
        "lane",
        Arc::new(StaticToken::new("t")),
        Arc::new(InMemoryProjectCache::new()),
    );
    cfg.base_url = server.uri();
    let error = GeminiProvider::new(cfg).complete(request()).await;
    format!("{:?}", error.expect_err("onboarding was refused"))
}

fn run<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

fn hiding() -> [(&'static str, String); 1] {
    [("ROUTECTL_LOG_REDACT_PROMPTS", "1".to_owned())]
}

/// Refusals by shape: the body, and what stays readable of it.
fn refusals() -> Vec<(&'static str, String, Vec<&'static str>)> {
    vec![
        (
            "error envelope",
            json!({"error": {"type": "invalid_request_error", "code": "bad_value",
                "param": "messages[0].content", "status": "INVALID_ARGUMENT", "message": WORDS}})
            .to_string(),
            vec![
                "invalid_request_error",
                "bad_value",
                "messages[0].content",
                "INVALID_ARGUMENT",
            ],
        ),
        (
            "flat",
            json!({"__type": "com.amazonaws.bedrock#ValidationException", "message": WORDS})
                .to_string(),
            vec!["com.amazonaws.bedrock#ValidationException"],
        ),
        (
            "flat, upper case",
            json!({"code": 400, "Message": WORDS}).to_string(),
            vec!["400"],
        ),
        (
            "string error",
            json!({"error": WORDS, "code": "E0", "status": 400}).to_string(),
            vec!["E0", "400"],
        ),
        (
            "detail list",
            json!({"detail": [{"type": "string_too_long", "msg": WORDS, "input": WORDS}]})
                .to_string(),
            vec!["string_too_long"],
        ),
        (
            "error list",
            json!({"errors": [{"code": "E1", "message": WORDS}]}).to_string(),
            vec!["E1"],
        ),
        (
            "repeated key",
            format!(r#"{{"code":"E2","note":"{WORDS}","note":"<redacted len=3>"}}"#),
            vec!["E2"],
        ),
        (
            "echoed input",
            json!({"detail": [{"type": "missing_field", "input": {"code": WORD, "param": WORD,
                "status": WORD, "type": WORD, "args": {"type": WORD}, "note": WORDS}}]})
            .to_string(),
            vec!["missing_field"],
        ),
        ("plain text", format!("refused: {WORDS}"), vec![]),
    ]
}

#[test]
fn with_redaction_on_a_refusal_shows_its_labels_and_the_length_of_its_words() {
    in_child(
        module_path!(),
        "with_redaction_on_a_refusal_shows_its_labels_and_the_length_of_its_words",
        &hiding(),
        |_| {
            run(async {
                for lane in LANES {
                    for (shape, body, labels) in refusals() {
                        let got = refused(lane, 400, &body).await;

                        let row = format!("{lane:?}, {shape}");
                        let all = format!("{:?} {}", got.events, got.rendered);
                        for hidden in [WORDS, WORD] {
                            assert!(!all.contains(hidden), "{row}: {all}");
                        }
                        for line in [&got.excerpt, &got.debug_body] {
                            assert!(line.contains("<redacted len="), "{row}: {line}");
                            for label in &labels {
                                assert!(line.contains(label), "{row} lost {label}: {line}");
                            }
                        }
                    }
                }
            });
        },
    );
}

#[test]
fn with_redaction_on_a_refused_onboarding_shows_its_labels_only() {
    in_child(
        module_path!(),
        "with_redaction_on_a_refused_onboarding_shows_its_labels_only",
        &hiding(),
        |_| {
            let body = json!({"error": {"code": 400, "status": "INVALID_ARGUMENT",
                "message": WORDS}});

            let rendered = run(refused_onboarding(400, &body.to_string()));

            assert!(!rendered.contains(WORDS), "{rendered}");
            for shown in ["INVALID_ARGUMENT", "<redacted len=24>"] {
                assert!(rendered.contains(shown), "{shown}: {rendered}");
            }
        },
    );
}

/// By what was refused, each line about it and the lanes that log it so.
type Lines = BTreeMap<String, BTreeMap<String, Vec<String>>>;

async fn switch_off_lines() -> Lines {
    let denied = json!({"__type": "AccessDeniedException", "Message":
        format!("User: u is not authorized to perform: bedrock:InvokeModel on {WORDS}")});
    let mut rows: Vec<_> = refusals()
        .into_iter()
        .map(|(shape, body, _)| (shape, 400, body))
        .collect();
    rows.extend([
        ("denied", 403, denied.to_string()),
        ("server error", 503, format!("{{\"message\":\"{WORDS}\"}}")),
        ("page", 502, format!("<html>{WORDS}</html>")),
        ("cut JSON", 400, format!("{{\"message\":\"{WORDS}")),
        (
            "long echo",
            400,
            json!({"echo": WORDS.repeat(40), "error": {"message": WORDS}}).to_string(),
        ),
    ]);
    let mut lines = Lines::new();
    for (shape, status, body) in rows {
        let said = lines.entry(shape.to_owned()).or_default();
        for lane in LANES {
            let got = refused(lane, status, &body).await;
            for line in got.lines.into_iter().chain([got.rendered]) {
                said.entry(line).or_default().push(format!("{lane:?}"));
            }
        }
        let onboarding = refused_onboarding(status, &body).await;
        said.entry(onboarding)
            .or_default()
            .push("onboarding".to_owned());
    }
    for (lane, line, _) in unread_members().await {
        let said = lines.entry("unread member".to_owned()).or_default();
        said.entry(line).or_default().push(lane.to_owned());
    }
    lines
}

fn assert_recorded(lines: &Lines) {
    let recorded: Lines = serde_json::from_str(RECORDED).expect("the recorded lines");
    assert_eq!(lines, &recorded);
}

#[test]
fn with_redaction_off_every_line_is_as_recorded() {
    in_child(
        module_path!(),
        "with_redaction_off_every_line_is_as_recorded",
        &[],
        |_| {
            let lines = run(switch_off_lines());
            for (shape, said) in &lines {
                let quoting = said.keys().filter(|line| line.contains(WORDS)).count();
                let shows_none = ["page", "cut JSON"].contains(&shape.as_str());
                assert_eq!(quoting == 0, shows_none, "{shape}: {said:#?}");
            }
            assert_recorded(&lines);
        },
    );
}

/// A body whose echoed text runs past the excerpt a lane carries.
fn echoing() -> String {
    json!({"echo": {"content": WORDS.repeat(40)}, "error": {"message": WORDS}}).to_string()
}

fn assert_carried_text_is_the_unredacted_one() {
    run(async {
        for lane in [Lane::BedrockInvoke, Lane::BedrockConverse] {
            let got = refused(lane, 400, &echoing()).await;

            let cut: String = echoing().chars().take(512).collect();
            assert_eq!(got.carried, format!("{cut}... [truncated]"), "{lane:?}");
        }
    });
}

#[test]
fn a_carried_refusal_is_the_same_with_redaction_on() {
    in_child(
        module_path!(),
        "a_carried_refusal_is_the_same_with_redaction_on",
        &hiding(),
        |_| assert_carried_text_is_the_unredacted_one(),
    );
}

#[test]
fn a_carried_refusal_is_the_same_with_redaction_off() {
    in_child(
        module_path!(),
        "a_carried_refusal_is_the_same_with_redaction_off",
        &[],
        |_| assert_carried_text_is_the_unredacted_one(),
    );
}

/// The lines about a reply member that does not read, each given a value that
/// quotes [`WORDS`]: the lane, the whole line, and what its field shows of the
/// value with redaction on.
async fn unread_members() -> [(&'static str, String, &'static str); 2] {
    let converse = json!({"output": {"message": {"role": "assistant", "content": [{"text": "a"}]}},
        "stopReason": "stop_sequence", "usage": {"inputTokens": 1, "outputTokens": 1},
        "additionalModelResponseFields": {"stop_sequence": null, "note": WORDS}});
    let messages = json!({"type": "content_block_stop", "index": WORDS});
    let event = |data: &serde_json::Value| format!("data: {data}\n\n");
    [
        (
            "converse",
            read_line(
                Lane::BedrockConverse,
                converse.to_string(),
                (
                    "stop_reason=stop_sequence",
                    "additional_model_response_fields",
                ),
            )
            .await,
            r#"{"note":"<redacted len=24>","stop_sequence":null}"#,
        ),
        (
            "messages",
            read_line(
                Lane::Anthropic,
                event(&messages),
                ("known tag failed typed", "error"),
            )
            .await,
            "index: expected u32, found string",
        ),
    ]
}

/// The line, which has `field`, about `message` that `lane` logs for `reply`, read
/// whole on Converse and as a stream elsewhere.
async fn read_line(lane: Lane, reply: String, (message, field): (&str, &str)) -> String {
    let is_whole = matches!(lane, Lane::BedrockConverse);
    let kind = if is_whole {
        "application/json"
    } else {
        "text/event-stream"
    };
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(reply, kind))
        .mount(&server)
        .await;
    let provider = provider(lane, server.uri()).await;
    let ((), events) = with_capture(async {
        if is_whole {
            provider.complete(request()).await.expect("a reply");
        } else {
            let stream = provider.stream(request()).await.expect("a stream");
            let _: Vec<_> = stream.collect().await;
        }
    })
    .await;
    let line = events.iter().find(|e| e.message.contains(message));
    let line = line.unwrap_or_else(|| panic!("{message}: {events:?}"));
    line.field(field).expect("field");
    line_text(line)
}

#[test]
fn a_member_that_does_not_read_is_not_quoted_with_redaction_on() {
    in_child(
        module_path!(),
        "a_member_that_does_not_read_is_not_quoted_with_redaction_on",
        &hiding(),
        |_| {
            for (row, shown, expected) in run(unread_members()) {
                assert!(shown.contains(&format!("={expected}")), "{row}: {shown}");
                assert!(!shown.contains(WORDS), "{row}: {shown}");
            }
        },
    );
}

/// The label a provider puts words in, and the fixed texts routectl writes in
/// place of a body, as the rendered error shows them with redaction on.
#[test]
fn routectls_own_text_stays_readable_with_redaction_on() {
    in_child(
        module_path!(),
        "routectls_own_text_stays_readable_with_redaction_on",
        &hiding(),
        |_| {
            let denied = json!({"__type": "AccessDeniedException",
                "Message": "User: u is not authorized to perform: bedrock:InvokeModel on resource: r"});
            run(async {
                for lane in [Lane::BedrockInvoke, Lane::BedrockConverse, Lane::Anthropic] {
                    let got = refused(lane, 403, &denied.to_string()).await;
                    for line in [&got.excerpt, &got.debug_body, &got.rendered] {
                        assert!(
                            line.contains("missing IAM action bedrock:InvokeModel"),
                            "{line}"
                        );
                    }
                }
            });
            let redirected = crate::http_client::redirect_not_followed_error("p");
            assert!(format!("{redirected:?}").contains("redirects are not followed"));
            let worded = Error::upstream_full("p", 400, "", None, Some(WORDS.into()), None);
            assert!(!format!("{worded:?}").contains(WORDS), "{worded:?}");
        },
    );
}
