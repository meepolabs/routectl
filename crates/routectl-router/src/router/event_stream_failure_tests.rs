//! What the chain and the breaker make of a provider's event stream that
//! cannot be read to its end, through the real openai-responses egress, the
//! one format that reads a stream for a whole answer too.
//!
//! Each row's connection breaks. A line that is not UTF-8 before the break
//! makes the reply a refused one; the break alone is a network error.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::StreamExt;
use routectl_core::{ChatRequest, Provider};
use routectl_providers::openai_responses::{AuthKind, OpenAiResponsesConfig};
use routectl_testkit::ClosingServer;
use serde_json::{Value, json};

use crate::config::{AliasValue, Config, ProviderEntry};
use crate::cookie_jar_test_support::ScratchJar;
use crate::resolved::ResolvedModel;
use crate::router::{Router, RouterOptions};

const FIRST_TEXT: &str = "first words";
const SECOND_TEXT: &str = "second model";
const MAX_ATTEMPTS: u32 = 3;
const BAD_LINE: &[u8] = b"data: \xff\n\n";

fn sse(events: &[Value]) -> Vec<u8> {
    let lines: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    lines.into_bytes()
}

/// A Responses stream up to its message, which has no text yet.
fn opening() -> Vec<Value> {
    vec![
        json!({"type": "response.created", "response": {"id": "r", "model": "m"}}),
        json!({"type": "response.output_item.added", "output_index": 0, "item":
               {"type": "message", "id": "m1", "role": "assistant", "content": []}}),
    ]
}

fn words(text: &str) -> Value {
    json!({"type": "response.output_text.delta", "output_index": 0, "delta": text})
}

fn whole_reply(text: &str) -> Vec<u8> {
    let mut events = opening();
    events.push(words(text));
    events.push(json!({"type": "response.completed", "response": {
        "id": "r", "status": "completed", "model": "m",
        "output": [{"type": "message", "id": "m1", "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    }}));
    sse(&events)
}

/// A 200 that sends `body` and closes `missing` bytes before its end.
fn reply(body: &[u8], missing: usize) -> Vec<u8> {
    let length = body.len() + missing;
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
         content-length: {length}\r\nconnection: close\r\n\r\n"
    );
    [head.as_bytes(), body].concat()
}

fn model(name: &str, base: &str) -> (String, Arc<ResolvedModel>) {
    let mut cfg = OpenAiResponsesConfig::new(name, "k");
    cfg.auth_kind = AuthKind::ApiKey;
    cfg.base_url = base.into();
    let provider: Arc<dyn Provider> = Arc::new(ScratchJar::new().provider(cfg));
    let model = ResolvedModel::new(name, name, provider, "upstream");
    (name.to_owned(), Arc::new(model))
}

fn router(first: &ClosingServer, second: &ClosingServer) -> Router {
    let mut config = Config::default();
    config.retry.max_attempts = MAX_ATTEMPTS;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    for (name, server) in [("m1", first), ("m2", second)] {
        let entry = ProviderEntry::openai_responses("env://TEST_KEY").with_base_url(server.uri());
        config.providers.insert(name.into(), entry);
    }
    let chain = AliasValue::Chain(vec!["m1".into(), "m2".into()]);
    config.aliases.insert("alias".into(), chain);
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([
        model("m1", &first.uri()),
        model("m2", &second.uri()),
    ]));
    router
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Surface {
    Stream,
    Complete,
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    text: String,
    ends_in_error: bool,
    first_calls: usize,
    second_calls: usize,
    /// Failures the first model's breaker counted.
    debits: u32,
}

/// The text a client on `surface` reads, and whether an error ends it.
async fn ask(router: &Router, surface: Surface) -> (String, bool) {
    let req: ChatRequest = serde_json::from_value(json!({
        "model": "alias", "max_tokens": 16, "stream": surface == Surface::Stream,
        "messages": [{"role": "user", "content": "q"}]
    }))
    .expect("request json");
    let opts = RouterOptions::default();
    match surface {
        Surface::Stream => {
            let dispatched = router.stream_with_options(req, opts).await;
            let body = dispatched.result.expect("a stream is served");
            let items: Vec<_> = body.collect().await;
            let chunks = items.iter().flatten();
            let text = chunks
                .flat_map(|chunk| &chunk.choices)
                .filter_map(|choice| choice.delta.content.as_deref())
                .collect();
            (text, items.last().is_some_and(Result::is_err))
        }
        Surface::Complete => {
            let dispatched = router.complete_with_options(req, opts).await;
            let answer = dispatched.result.expect("an answer is served");
            let answer = serde_json::to_value(&answer).expect("serializes");
            let text = answer["choices"][0]["message"]["content"].as_str();
            (text.expect("text").to_owned(), false)
        }
    }
}

async fn outcome(surface: Surface, body: Vec<u8>) -> Outcome {
    let broken = reply(&body, 4096);
    let first = ClosingServer::start(move |_| broken.clone()).await;
    let whole = reply(&whole_reply(SECOND_TEXT), 0);
    let second = ClosingServer::start(move |_| whole.clone()).await;
    let router = router(&first, &second);

    let (text, ends_in_error) = ask(&router, surface).await;

    let debits = router.state["m1"].lock().consecutive_failures_for_tests();
    Outcome {
        text,
        ends_in_error,
        first_calls: first.heads().len(),
        second_calls: second.heads().len(),
        debits,
    }
}

/// (text the client reads, calls to the first model, debits of its breaker)
type Expected = (&'static str, usize, u32);

async fn assert_outcomes(surface: Surface, before: &[Value], bad_line: Expected, cut: Expected) {
    let opening = sse(before);
    let rows = [
        ("a bad line", [&opening, BAD_LINE].concat(), bad_line),
        ("the break alone", opening.clone(), cut),
    ];
    for (name, body, (text, first_calls, debits)) in rows {
        let served_by_second = text == SECOND_TEXT;

        let got = outcome(surface, body).await;

        let expected = Outcome {
            text: text.to_owned(),
            ends_in_error: !served_by_second,
            first_calls,
            second_calls: usize::from(served_by_second),
            debits,
        };
        assert_eq!(got, expected, "{surface:?}, {name}");
    }
}

#[tokio::test]
async fn before_content_a_stream_moves_on_and_only_a_break_alone_is_debited() {
    let bad_line = (SECOND_TEXT, 1, 0);
    let cut = (SECOND_TEXT, 1, 1);
    assert_outcomes(Surface::Stream, &opening(), bad_line, cut).await;
}

#[tokio::test]
async fn after_content_a_stream_ends_in_an_error_and_only_a_break_alone_is_debited() {
    let started = [opening(), vec![words(FIRST_TEXT)]].concat();
    let bad_line = (FIRST_TEXT, 1, 0);
    let cut = (FIRST_TEXT, 1, 1);
    assert_outcomes(Surface::Stream, &started, bad_line, cut).await;
}

#[tokio::test]
async fn a_whole_answer_is_retried_and_debited_only_for_a_break_alone() {
    let started = [opening(), vec![words(FIRST_TEXT)]].concat();
    let bad_line = (SECOND_TEXT, 1, 0);
    let cut = (SECOND_TEXT, MAX_ATTEMPTS as usize, MAX_ATTEMPTS);
    assert_outcomes(Surface::Complete, &started, bad_line, cut).await;
}
