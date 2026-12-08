//! The request-scoped conversation fallback is minted once per client
//! request, before the chain walk, and rides every attempt of that request:
//! a same-target retry and a chain fallback see the same value, and the next
//! client request sees another.
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_core::{
    ChatChunk, ChatResponse, Choice, Error, Message, MessageContent, Provider, Result, Role,
};
use serde_json::json;

use super::*;
use crate::config::{AliasValue, RetryPolicy};
use crate::resolved::ResolvedModel;
use crate::router::Router;

type Seen = Arc<Mutex<Vec<Option<String>>>>;

/// Records the fallback id of every request it is handed, then fails with a
/// retryable 503 when `fails` is set, or serves a minimal response.
struct RecordingProvider {
    seen: Seen,
    fails: bool,
}

#[async_trait]
impl Provider for RecordingProvider {
    fn id(&self) -> &'static str {
        "recording"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("recording", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.seen
            .lock()
            .push(req.routectl_internal.conversation_fallback_id.clone());
        if self.fails {
            return Err(Error::upstream("recording", 503, "unavailable"));
        }
        Ok(ok_response(req.model))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        unreachable!()
    }
}

fn ok_response(model: String) -> ChatResponse {
    ChatResponse {
        id: "ok".into(),
        model,
        created: 0,
        choices: vec![Choice {
            logprobs: None,
            index: 0,
            message: Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        usage: Some(routectl_core::Usage::default()),
        routectl_provider: None,
        extras: Default::default(),
        upstream_meta: None,
    }
}

/// A `flow` chain whose first entry always fails and is tried twice (one
/// same-target retry), then falls back to a second entry that serves.
fn retry_then_fallback_chain() -> (Router, Seen, Seen) {
    let mut config = Config {
        retry: RetryPolicy {
            max_attempts: 2,
            initial_backoff_ms: 1,
            backoff_multiplier: 1.0,
            jitter_ms: 0,
            ..RetryPolicy::default()
        },
        ..Config::default()
    };
    config.aliases.insert(
        "flow".into(),
        AliasValue::Chain(vec!["entry1".into(), "entry2".into()]),
    );
    let first = Seen::default();
    let second = Seen::default();
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for (nick, seen, fails) in [("entry1", &first, true), ("entry2", &second, false)] {
        let provider: Arc<dyn Provider> = Arc::new(RecordingProvider {
            seen: Arc::clone(seen),
            fails,
        });
        models.insert(
            nick.into(),
            Arc::new(ResolvedModel::new(nick, "p", provider, "upstream")),
        );
    }
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    (router, first, second)
}

fn flow_request() -> ChatRequest {
    ChatRequest {
        model: "flow".into(),
        ..Default::default()
    }
}

/// Every id the two entries saw, in attempt order, after asserting the walk
/// took one same-target retry and one chain fallback.
fn attempts_of(first: &Seen, second: &Seen) -> Vec<Option<String>> {
    let first = first.lock();
    let second = second.lock();
    assert_eq!(first.len(), 2, "the first entry is tried and retried once");
    assert_eq!(second.len(), 1, "the chain falls back to the second entry");
    first.iter().chain(second.iter()).cloned().collect()
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[tokio::test]
async fn fallback_id_is_stable_across_retry_and_fallback_of_one_request() {
    // Arrange
    let (router, first, second) = retry_then_fallback_chain();

    // Act
    router
        .complete(flow_request())
        .await
        .expect("the second entry serves");

    // Assert
    let seen = attempts_of(&first, &second);
    let minted = seen[0]
        .clone()
        .expect("an unkeyed request carries a fallback id");
    assert!(
        is_lower_hex_64(&minted),
        "fallback id is 64 lowercase hex: {minted}"
    );
    for (attempt, id) in seen.iter().enumerate() {
        assert_eq!(
            id.as_deref(),
            Some(minted.as_str()),
            "attempt {attempt} must carry the id minted for the request",
        );
    }
}

#[tokio::test]
async fn fallback_id_differs_between_two_requests() {
    // Arrange
    let (router, _, second) = retry_then_fallback_chain();

    // Act
    router
        .complete(flow_request())
        .await
        .expect("first request serves");
    router
        .complete(flow_request())
        .await
        .expect("second request serves");

    // Assert
    let first_request = second.lock()[0].clone().expect("first request has an id");
    let second_request = second.lock()[1].clone().expect("second request has an id");
    assert_ne!(
        first_request, second_request,
        "each client request gets its own fallback id",
    );
}

#[tokio::test]
async fn no_fallback_id_when_the_request_carries_a_session_key() {
    // Arrange
    let (router, first, second) = retry_then_fallback_chain();
    let mut req = flow_request();
    req.routectl_internal.inbound_session_key = Some("sess-carried".into());

    // Act
    router.complete(req).await.expect("the second entry serves");

    // Assert
    let seen = attempts_of(&first, &second);
    assert_eq!(
        seen,
        vec![None, None, None],
        "a keyed request mints no fallback"
    );
}
