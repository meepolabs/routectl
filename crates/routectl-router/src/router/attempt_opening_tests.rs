//! The slot holds only the in-flight attempt's first-event opening usage:
//! each attempt starts it empty, every exit short of a content commit clears
//! it, and a commit records which attempt served. The attempt tests drive the
//! real pre-content guard (`try_stream_with_first_content`) over a provider
//! whose stream is scripted.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::{self, BoxStream, StreamExt};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, Error, OpeningUsage,
    OpeningUsageOrigin, Provider, Result, Role, UpstreamMeta,
};
use serde_json::Value;

use super::*;
use crate::router::stream_commit::try_stream_with_first_content;

/// A provider whose single `stream()` call returns a preset stream.
struct ScriptedStream {
    stream: parking_lot::Mutex<Option<BoxStream<'static, Result<ChatChunk>>>>,
}

impl ScriptedStream {
    /// Yields `items` in order, then ends.
    fn ending(items: Vec<Result<ChatChunk>>) -> Arc<dyn Provider> {
        Self::from_stream(stream::iter(items).boxed())
    }

    /// Yields `items` in order, then never yields again.
    fn hanging(items: Vec<Result<ChatChunk>>) -> Arc<dyn Provider> {
        Self::from_stream(stream::iter(items).chain(stream::pending()).boxed())
    }

    fn from_stream(stream: BoxStream<'static, Result<ChatChunk>>) -> Arc<dyn Provider> {
        Arc::new(Self {
            stream: parking_lot::Mutex::new(Some(stream)),
        })
    }
}

#[async_trait]
impl Provider for ScriptedStream {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        unreachable!("streaming tests only")
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Ok(self.stream.lock().take().expect("stream() called once"))
    }
    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        Ok(routectl_core::AuthRecovery::Renewed)
    }
}

fn opening(input_tokens: u32) -> OpeningUsage {
    let mut usage = OpeningUsage::new(
        OpeningUsageOrigin::AnthropicMessages,
        Instant::now(),
        input_tokens,
    );
    usage.cache_read_input_tokens = Some(input_tokens + 1);
    usage
}

/// The content-free opening chunk an Anthropic `message_start` decodes to.
fn opener(usage: &OpeningUsage) -> Result<ChatChunk> {
    Ok(ChatChunk {
        upstream_meta: Some(UpstreamMeta::from_opening_usage(usage.clone())),
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                role: Some(Role::Assistant),
                ..Default::default()
            },
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        ..Default::default()
    })
}

fn content() -> Result<ChatChunk> {
    Ok(ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                content: Some("hi".into()),
                ..Default::default()
            },
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        ..Default::default()
    })
}

fn overloaded() -> Result<ChatChunk> {
    Err(Error::Streaming("overloaded before content".into()))
}

async fn run_attempt(
    slot: &AttemptOpening,
    provider: Arc<dyn Provider>,
) -> Result<BoxStream<'static, Result<ChatChunk>>> {
    try_stream_with_first_content(
        "p1",
        "wire-1",
        provider,
        ChatRequest::default(),
        Some(slot.clone()),
    )
    .await
}

#[tokio::test]
async fn publish_then_err_clears() {
    // Arrange
    let slot = AttemptOpening::new();
    let provider = ScriptedStream::ending(vec![opener(&opening(101)), overloaded()]);

    // Act
    let result = run_attempt(&slot, provider).await;

    // Assert
    assert!(result.is_err(), "the attempt fails before content");
    assert_eq!(slot.read(), None);
    assert_eq!(slot.served(), None);
}

#[tokio::test(start_paused = true)]
async fn publish_then_deadline_drop_clears() {
    // Arrange
    let slot = AttemptOpening::new();
    let shown = opening(202);
    let provider = ScriptedStream::hanging(vec![opener(&shown)]);
    let mut attempt = Box::pin(run_attempt(&slot, provider));

    // Act
    let first_poll = futures::poll!(attempt.as_mut());
    let in_flight = slot.read();
    let timed_out = tokio::time::timeout(Duration::from_secs(30), attempt).await;

    // Assert
    assert!(first_poll.is_pending(), "the attempt waits for content");
    assert_eq!(
        in_flight,
        Some((1, shown)),
        "positive control: the in-flight attempt's opening is readable"
    );
    assert!(timed_out.is_err(), "the deadline drops the attempt");
    assert_eq!(slot.read(), None);
}

#[tokio::test]
async fn next_attempt_id_differs() {
    // Arrange
    let slot = AttemptOpening::new();
    let second = opening(404);
    let failed = run_attempt(
        &slot,
        ScriptedStream::ending(vec![opener(&opening(303)), overloaded()]),
    )
    .await;
    let mut retry = Box::pin(run_attempt(
        &slot,
        ScriptedStream::hanging(vec![opener(&second)]),
    ));

    // Act
    let poll = futures::poll!(retry.as_mut());

    // Assert
    assert!(failed.is_err(), "the first attempt fails before content");
    assert!(poll.is_pending(), "the second attempt is in flight");
    assert_eq!(slot.read(), Some((2, second)));
}

#[tokio::test]
async fn commit_records_served() {
    // Arrange
    let slot = AttemptOpening::new();
    let shown = opening(505);
    let provider = ScriptedStream::ending(vec![opener(&shown), content()]);

    // Act
    let result = run_attempt(&slot, provider).await;

    // Assert
    assert!(result.is_ok(), "content commits the attempt");
    assert_eq!(slot.served(), Some(1));
    assert_eq!(slot.read(), Some((1, shown)));
}

#[tokio::test]
async fn first_offer_wins() {
    // Arrange
    let slot = AttemptOpening::new();
    let first = opening(606);
    let provider = ScriptedStream::ending(vec![opener(&first), opener(&opening(707)), content()]);

    // Act
    let result = run_attempt(&slot, provider).await;

    // Assert
    assert!(result.is_ok(), "content commits the attempt");
    assert_eq!(slot.read(), Some((1, first)));
}

#[test]
fn begin_clears_a_stale_value() {
    // Arrange
    let slot = AttemptOpening::new();
    let stale = AttemptGuard::begin(Some(&slot));
    stale.offer(&opener(&opening(808)).expect("chunk"));
    assert!(slot.read().is_some(), "positive control: the value landed");
    std::mem::forget(stale);

    // Act
    let _next = AttemptGuard::begin(Some(&slot));

    // Assert
    assert_eq!(slot.read(), None);
}

#[test]
fn a_superseded_guard_neither_publishes_nor_clears() {
    // Arrange
    let slot = AttemptOpening::new();
    let superseded = AttemptGuard::begin(Some(&slot));
    let current = AttemptGuard::begin(Some(&slot));
    let kept = opening(909);
    current.offer(&opener(&kept).expect("chunk"));

    // Act
    superseded.offer(&opener(&opening(1_010)).expect("chunk"));
    let after_offer = slot.read();
    drop(superseded);

    // Assert
    assert_eq!(after_offer, Some((2, kept.clone())));
    assert_eq!(slot.read(), Some((2, kept)));
    drop(current);
}
