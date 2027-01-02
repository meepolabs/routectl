//! A cloak relocation refusal on the own-OAuth Anthropic seat is a local
//! failure: it never debits that seat's breaker, and the fallback hop receives
//! the caller's canonical request exactly as the caller built it.
//!
//! The seat is the REAL anthropic-api provider on the cloak lane, so the
//! refusal comes from the production relocation rather than a stand-in. A
//! breaker threshold of ONE makes any debit open it, so a closed breaker after
//! the walk is evidence rather than a threshold that was simply not reached.
//! The positive control drives the same seat into a debiting failure and
//! watches the breaker open.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use routectl_core::error::{Error, Result};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, Message, MessageContent,
    Provider, Role, SystemContent, TokenCount,
};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider, AuthKind};
use routectl_router::class_policy::ConfigFailureClass;
use routectl_router::runtime_state::CircuitPhase;
use routectl_router::{
    AliasValue, Config, Dispatched, ProviderEntry, ResolvedModel, RetryPolicy, Router,
    RouterOptions,
};

mod common;

/// Fallback hop: records every request it is handed and succeeds.
struct RecordingFallback {
    seen: Mutex<Vec<ChatRequest>>,
}

impl RecordingFallback {
    fn seen(&self) -> Vec<ChatRequest> {
        self.seen.lock().expect("seen poisoned").clone()
    }
}

#[async_trait]
impl Provider for RecordingFallback {
    fn id(&self) -> &'static str {
        "p-fallback"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p-fallback", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.seen.lock().expect("seen poisoned").push(req);
        Ok(ChatResponse::default())
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.seen.lock().expect("seen poisoned").push(req);
        let chunk = ChatChunk {
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("ok".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            ..Default::default()
        };
        Ok(futures::stream::iter([Ok(chunk)]).boxed())
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.seen.lock().expect("seen poisoned").push(req);
        Ok(TokenCount {
            input_tokens: 1,
            ..Default::default()
        })
    }
}

/// A token source whose failure debits: status 0 is a network-class fault.
#[derive(Debug)]
struct NetworkFailingTokenSource;

#[async_trait]
impl routectl_core::TokenSource for NetworkFailingTokenSource {
    async fn token(&self) -> Result<String> {
        Err(Error::upstream("p-oauth", 0, "token endpoint unreachable"))
    }
}

fn oauth_seat() -> Arc<AnthropicApiProvider> {
    let mut cfg = AnthropicApiConfig::new_with_auth("p-oauth", Arc::new(NetworkFailingTokenSource));
    cfg.auth_kind = AuthKind::OauthBearer;
    cfg.base_url = "https://api.anthropic.com".into();
    cfg.client_identity = true;
    Arc::new(AnthropicApiProvider::new(cfg))
}

fn router_with(fallback: Arc<RecordingFallback>) -> Router {
    router_with_policy(fallback, RetryPolicy::default())
}

/// `retry` becomes the router policy as given.
fn router_with_policy(fallback: Arc<RecordingFallback>, retry: RetryPolicy) -> Router {
    let fallback_entry =
        ProviderEntry::openai_compat("http://example.invalid", common::file_ref("k"));
    router_with_entries(fallback, retry, fallback_entry)
}

/// As [`router_with_policy`], with the fallback seat's provider entry given:
/// its kind decides whether the count-token walk treats it as capable.
fn router_with_entries(
    fallback: Arc<RecordingFallback>,
    mut retry: RetryPolicy,
    fallback_entry: ProviderEntry,
) -> Router {
    let mut config = Config::default();
    let mut oauth = ProviderEntry::anthropic_api(common::file_ref("k"));
    oauth.runtime.circuit_failures = Some(1);
    oauth.runtime.circuit_cooldown_ms = Some(60_000);
    config.providers.insert("p-oauth".into(), oauth);
    config.providers.insert("p-fallback".into(), fallback_entry);
    config.aliases.insert(
        "fast".into(),
        AliasValue::Chain(vec!["m-oauth".into(), "m-fallback".into()]),
    );
    retry.max_attempts = 1;
    retry.initial_backoff_ms = 1;
    retry.backoff_multiplier = 1.0;
    config.retry = retry;

    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    models.insert(
        "m-oauth".into(),
        Arc::new(ResolvedModel::new(
            "m-oauth",
            "p-oauth",
            oauth_seat() as Arc<dyn Provider>,
            "claude-sonnet-4-5",
        )),
    );
    models.insert(
        "m-fallback".into(),
        Arc::new(ResolvedModel::new(
            "m-fallback",
            "p-fallback",
            fallback as Arc<dyn Provider>,
            "up-fallback",
        )),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn message(role: Role, text: &str) -> Message {
    Message {
        refusal: None,
        role,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn request(messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: "fast".into(),
        max_tokens: Some(64),
        system: Some(SystemContent::Text("client rules".into())),
        messages: messages.into(),
        ..Default::default()
    }
}

fn oauth_circuit(router: &Router) -> CircuitPhase {
    router
        .status_targets(Instant::now())
        .into_iter()
        .find(|t| t.nickname == "m-oauth")
        .expect("the oauth seat has a status row")
        .gate
        .circuit
}

fn fresh_fallback() -> Arc<RecordingFallback> {
    Arc::new(RecordingFallback {
        seen: Mutex::new(Vec::new()),
    })
}

#[tokio::test]
async fn a_refused_relocation_falls_back_with_the_pristine_request_and_no_breaker_debit() {
    let fallback = fresh_fallback();
    let router = router_with(Arc::clone(&fallback));
    let caller = request(vec![message(Role::System, "turn rules")]);

    let Dispatched { meta, result } = router
        .complete_with_options(caller.clone(), RouterOptions::new())
        .await;

    result.expect("the fallback hop serves the request");
    assert_eq!(meta.fallback_count, 1, "exactly one fallback hop");
    assert_eq!(
        oauth_circuit(&router),
        CircuitPhase::Closed,
        "a local refusal must not debit the seat's breaker"
    );
    let seen = fallback.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        serde_json::to_value(&seen[0].system).unwrap(),
        serde_json::to_value(&caller.system).unwrap(),
        "the fallback receives the caller's system untouched"
    );
    assert_eq!(
        serde_json::to_value(&seen[0].messages).unwrap(),
        serde_json::to_value(&caller.messages).unwrap(),
        "the fallback receives the caller's messages untouched"
    );
}

#[tokio::test]
async fn a_debiting_failure_on_the_same_seat_opens_its_breaker() {
    // Positive control: the relocation lands, the seat reaches token
    // resolution, and the network-class failure there debits at threshold one.
    let fallback = fresh_fallback();
    let router = router_with(fallback);
    let caller = request(vec![message(Role::Assistant, "prior")]);

    let Dispatched { result, .. } = router
        .complete_with_options(caller, RouterOptions::new())
        .await;

    result.expect("the fallback hop serves the request");
    assert_eq!(oauth_circuit(&router), CircuitPhase::Open);
}

#[tokio::test]
async fn a_raised_bad_request_retry_cap_cannot_reach_the_refusal() {
    // A bad-request retry cap and a raised 5xx cap: the refusal must take
    // neither retry, must not debit at threshold one, and must teach the
    // capability registry nothing.
    let fallback = fresh_fallback();
    let mut retry = RetryPolicy::default();
    retry.classes.insert(ConfigFailureClass::ServerError, 3);
    retry.classes.insert(ConfigFailureClass::BadRequest, 3);
    let router = router_with_policy(Arc::clone(&fallback), retry);
    let caller = request(vec![message(Role::System, "turn rules")]);

    let (Dispatched { meta, result }, events) = Box::pin(routectl_testkit::with_capture(
        router.complete_with_options(caller.clone(), RouterOptions::new()),
    ))
    .await;

    result.expect("the fallback hop serves the request");
    assert_eq!(
        meta.attempt_count, 1,
        "the refused seat was sent nothing, the fallback one call"
    );
    let decisions = events.iter().filter(|e| e.message == "retry decision");
    assert_eq!(decisions.count(), 1, "the refused seat is tried once");
    assert_eq!(meta.fallback_count, 1, "exactly one fallback hop");
    assert_eq!(
        oauth_circuit(&router),
        CircuitPhase::Closed,
        "a retry policy must not turn a local refusal into a breaker debit"
    );
    assert!(
        router.learned_capability_snapshot().is_empty(),
        "a local refusal must not reach capability learning"
    );
    let seen = fallback.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        serde_json::to_value(&seen[0].system).unwrap(),
        serde_json::to_value(&caller.system).unwrap(),
    );
    assert_eq!(
        serde_json::to_value(&seen[0].messages).unwrap(),
        serde_json::to_value(&caller.messages).unwrap(),
    );
}

#[tokio::test]
async fn a_refused_relocation_on_the_stream_path_falls_back_with_the_pristine_request() {
    let fallback = fresh_fallback();
    let router = router_with_policy(Arc::clone(&fallback), RetryPolicy::default());
    let caller = request(vec![message(Role::System, "turn rules")]);

    let dispatched = router
        .stream_with_options(caller.clone(), RouterOptions::new())
        .await;

    assert!(
        dispatched.result.is_ok(),
        "the fallback hop serves the stream"
    );
    assert_eq!(
        dispatched.meta.attempt_count, 1,
        "only the fallback was sent to"
    );
    assert_eq!(
        dispatched.meta.fallback_count, 1,
        "exactly one fallback hop"
    );
    assert_eq!(
        oauth_circuit(&router),
        CircuitPhase::Closed,
        "a local refusal must not debit the seat's breaker"
    );
    let seen = fallback.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        serde_json::to_value(&seen[0].system).unwrap(),
        serde_json::to_value(&caller.system).unwrap(),
    );
    assert_eq!(
        serde_json::to_value(&seen[0].messages).unwrap(),
        serde_json::to_value(&caller.messages).unwrap(),
    );
}

#[tokio::test]
async fn a_refused_relocation_on_the_count_token_path_is_terminal_and_non_debiting() {
    // The count-token walk advances only past capability errors; every other
    // failure is terminal for the request. The fallback seat is count-capable
    // here, so a walk past the refusal would reach it.
    let fallback = fresh_fallback();
    let router = router_with_entries(
        Arc::clone(&fallback),
        RetryPolicy::default(),
        ProviderEntry::anthropic_api(common::file_ref("k")),
    );
    let caller = request(vec![message(Role::System, "turn rules")]);

    let result = router.count_tokens(caller).await;

    assert!(
        matches!(&result, Err(Error::LocalRefusal { detail, .. })
            if detail.contains("cannot be relocated")),
        "expected the local refusal, got {result:?}"
    );
    assert!(
        fallback.seen().is_empty(),
        "no second target may be attempted"
    );
    assert_eq!(
        oauth_circuit(&router),
        CircuitPhase::Closed,
        "a local refusal must not debit the seat's breaker"
    );
}
