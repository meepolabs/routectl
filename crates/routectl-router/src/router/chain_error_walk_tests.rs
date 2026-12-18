//! Which error an exhausted fallback walk returns: the most informative one
//! by failure class, the later one on a tie. Every target sits on its own
//! origin, and unless a test says otherwise on its own upstream id, so no
//! failure's exclusion hides a later target.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream::BoxStream;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result};
use routectl_testkit::with_capture;
use serde_json::{Value, json};

use super::super::{Router, RouterOptions};
use crate::config::{AliasValue, Config, ProviderEntry};
use crate::resolved::ResolvedModel;

const ALIAS: &str = "chain";

/// A 400 the openai-compat classifier lifts to an exceeded context window.
fn context_window() -> Error {
    openai_error(
        400,
        "invalid_request_error",
        Some("context_length_exceeded"),
        "too long",
    )
}

/// A 400 no classifier lifts: a plain bad request.
fn bad_request() -> Error {
    openai_error(400, "invalid_request_error", None, "malformed request")
}

fn server(status: u16) -> Error {
    openai_error(status, "server_error", None, "upstream unavailable")
}

fn openai_error(status: u16, kind: &str, code: Option<&str>, message: &str) -> Error {
    let body = json!({"error": {"type": kind, "code": code, "message": message}});
    Error::upstream_full(
        "scripted",
        status,
        body.to_string(),
        None,
        Some(kind.into()),
        code.map(Into::into),
    )
}

/// Two targets' answers, in chain order.
type Answers = [fn() -> Error; 2];

/// A target that answers every call with the same error.
struct Failing {
    answer: fn() -> Error,
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for Failing {
    fn id(&self) -> &'static str {
        "scripted"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("scripted", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err((self.answer)())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err((self.answer)())
    }
}

/// One openai-compat target per answer, each on its own origin and upstream
/// id, with no same-target retry.
fn chain(answers: &[fn() -> Error]) -> (Router, Vec<Arc<Failing>>) {
    chain_sending(answers, None)
}

/// As [`chain`], every target sending `upstream` when it is given.
fn chain_sending(answers: &[fn() -> Error], upstream: Option<&str>) -> (Router, Vec<Arc<Failing>>) {
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    let mut targets = Vec::new();
    for (idx, answer) in answers.iter().enumerate() {
        let name = format!("t{idx}");
        let entry: ProviderEntry = toml::from_str(&format!(
            "format = \"openai-chat\"\nbase_url = \"https://origin-{idx}.example.test/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n"
        ))
        .expect("valid provider entry");
        config.providers.insert(name.clone(), entry);
        let target = Arc::new(Failing {
            answer: *answer,
            calls: AtomicUsize::new(0),
        });
        models.insert(
            name.clone(),
            Arc::new(ResolvedModel::new(
                &name,
                &name,
                Arc::clone(&target) as Arc<dyn Provider>,
                upstream.map_or_else(|| format!("upstream-{idx}"), str::to_owned),
            )),
        );
        targets.push(target);
    }
    config.aliases.insert(
        ALIAS.into(),
        AliasValue::Chain((0..answers.len()).map(|idx| format!("t{idx}")).collect()),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    (router, targets)
}

fn request() -> ChatRequest {
    ChatRequest {
        model: ALIAS.into(),
        messages: vec![].into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

async fn exhausted(answers: &[fn() -> Error]) -> Error {
    let (router, targets) = chain(answers);
    let dispatched = router
        .complete_with_options(request(), RouterOptions::new())
        .await;
    for (idx, target) in targets.iter().enumerate() {
        assert_eq!(
            target.calls.load(Ordering::SeqCst),
            1,
            "target {idx} dialed once"
        );
    }
    dispatched.result.expect_err("every target fails")
}

fn status_and_body(err: &Error) -> (u16, &str) {
    match err {
        Error::Upstream { status, body, .. } => (*status, body.as_str()),
        other => panic!("expected an upstream error, got {other:?}"),
    }
}

/// Mutation check: return the last recorded error instead of the ranked one
/// -> red (the client gets the second target's bad request).
#[tokio::test]
async fn a_context_window_error_outranks_a_later_bad_request() {
    let err = exhausted(&[context_window, bad_request]).await;

    let (status, body) = status_and_body(&err);
    assert_eq!(status, 400);
    let Error::Upstream { body: expected, .. } = context_window() else {
        unreachable!("the fixture is an upstream error")
    };
    assert_eq!(body, expected, "the context-window body reaches the client");
}

#[tokio::test]
async fn a_bad_request_outranks_a_later_outage() {
    let err = exhausted(&[bad_request, || server(503)]).await;

    let (status, body) = status_and_body(&err);
    assert_eq!(status, 400);
    assert!(body.contains("malformed request"), "{body}");
}

/// Mutation check: keep the earlier error on an equal tier -> red (each row
/// returns its first status).
#[tokio::test]
async fn failures_of_one_tier_return_the_last_error() {
    let network = || Error::upstream("scripted", 0, "connection reset");
    let rows: [(&str, Answers, u16); 4] = [
        ("503 then 502", [|| server(503), || server(502)], 502),
        ("502 then 503", [|| server(502), || server(503)], 503),
        (
            "server error then network error",
            [|| server(500), network],
            0,
        ),
        (
            "network error then server error",
            [network, || server(500)],
            500,
        ),
    ];
    for (name, answers, expected) in rows {
        let err = exhausted(&answers).await;
        assert_eq!(status_and_body(&err).0, expected, "{name}");
    }
}

/// The exhausted-chain WARN names the error the request returns, which here
/// is the first target's, not the last target's that it reports in `error`.
#[tokio::test]
async fn the_exhausted_chain_warn_names_the_returned_error() {
    let (router, _targets) = chain(&[context_window, || server(503)]);

    let (_dispatched, events) = with_capture(Box::pin(
        router.complete_with_options(request(), RouterOptions::new()),
    ))
    .await;

    let event = events
        .iter()
        .find(|e| e.message.starts_with("chain exhausted"))
        .expect("the exhausted-chain WARN");
    assert_eq!(event.field("returned_class"), Some("context_window"));
    assert_eq!(event.field("returned_status"), Some("Some(400)"));
    assert_eq!(event.field("returned_from"), Some("earlier_attempt"));
}

/// A context-window failure excludes every later entry sending the same
/// upstream id, so the walk ends on the first target: the WARN for it is the
/// exhausted-chain line naming the returned error, never "fallback to next".
///
/// Mutation check: decide the WARN on whether the chain has a later index
/// -> red (the first target logs "fallback to next").
#[tokio::test]
async fn a_same_upstream_exclusion_of_every_later_entry_logs_the_exhausted_chain_warn() {
    let (router, targets) = chain_sending(
        &[
            context_window,
            context_window,
            context_window,
            context_window,
        ],
        Some("shared-upstream"),
    );

    let (dispatched, events) = with_capture(Box::pin(
        router.complete_with_options(request(), RouterOptions::new()),
    ))
    .await;

    let calls: Vec<usize> = targets
        .iter()
        .map(|target| target.calls.load(Ordering::SeqCst))
        .collect();
    assert_eq!(calls, [1, 0, 0, 0], "only the first entry is dialed");
    assert_eq!(
        status_and_body(&dispatched.result.expect_err("no entry serves")).0,
        400
    );
    let fallback = events
        .iter()
        .filter(|e| e.message == "fallback to next")
        .count();
    assert_eq!(fallback, 0, "no fallback WARN when nothing is left to dial");
    let exhausted: Vec<_> = events
        .iter()
        .filter(|e| e.message.starts_with("chain exhausted"))
        .collect();
    assert_eq!(exhausted.len(), 1, "one exhausted-chain WARN");
    let event = exhausted[0];
    assert_eq!(event.field("provider"), Some("t0"));
    assert_eq!(event.field("returned_class"), Some("context_window"));
    assert_eq!(event.field("returned_status"), Some("Some(400)"));
    assert_eq!(event.field("returned_from"), Some("this_attempt"));
}
