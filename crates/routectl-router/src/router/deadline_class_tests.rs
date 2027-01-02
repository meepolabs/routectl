//! A stream's first-content deadline and a token count's deadline are the
//! `timeout` class: each dials a seat once even when the `timeout` cap would
//! allow a retry, the walk moves to the next eligible seat, and the seat's
//! breaker is debited exactly as a transport failure debits it. A stream that
//! has committed content still never falls back.
//!
//! Each provider call is awaited inside the test, so nothing here dials.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use routectl_core::failure_class::LastOutcome;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, Error, Provider, Result, Role,
    TokenCount,
};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};

use super::Router;
use super::scripted_provider_test_support::ScriptedProvider;
use crate::class_policy::ConfigFailureClass;
use crate::config::{AliasValue, Config, ProviderEntry};
use crate::resolved::ResolvedModel;

const ALIAS: &str = "a";
const FIRST: &str = "m1";
const SECOND: &str = "m2";
const TIMEOUT_MS: u64 = 200;
const OUTER_BOUND: Duration = Duration::from_secs(5);

/// How the first seat fails every call.
#[derive(Clone, Copy, Debug)]
enum Failing {
    /// The provider call never returns, so the attempt deadline fires
    /// before a stream opens.
    Hangs,
    /// Opens a stream that yields one content-free role opener and then
    /// never yields again, so the first-content deadline fires after open.
    OpensThenStalls,
    /// A status-0 transport failure.
    RefusesConnection,
    /// Delivers one content chunk, then a status-0 transport failure.
    ContentThenRefuses,
}

struct FailingProvider {
    how: Failing,
    calls: AtomicUsize,
}

impl FailingProvider {
    fn new(how: Failing) -> Arc<Self> {
        Arc::new(Self {
            how,
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    async fn fail<T>(&self) -> Result<T> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.how {
            Failing::Hangs | Failing::OpensThenStalls => std::future::pending().await,
            Failing::RefusesConnection | Failing::ContentThenRefuses => {
                Err(Error::upstream("scripted", 0, "connection refused"))
            }
        }
    }
}

fn role_opener() -> ChatChunk {
    ChatChunk {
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
    }
}

fn content_chunk() -> ChatChunk {
    ChatChunk {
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
    }
}

#[async_trait::async_trait]
impl Provider for FailingProvider {
    fn id(&self) -> &'static str {
        "failing"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("failing", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.fail().await
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        match self.how {
            Failing::OpensThenStalls => {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let opener = futures::stream::iter([Ok(role_opener())]);
                Ok(opener.chain(futures::stream::pending()).boxed())
            }
            Failing::ContentThenRefuses => {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let refused = Error::upstream("scripted", 0, "connection refused");
                Ok(futures::stream::iter([Ok(content_chunk()), Err(refused)]).boxed())
            }
            Failing::Hangs | Failing::RefusesConnection => self.fail().await,
        }
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        self.fail().await
    }
}

/// Two count-capable seats under `max_attempts = 2` with a `timeout` cap
/// that would allow one same-target retry, and both attempt deadlines set.
fn router_over(first: Arc<FailingProvider>, second: Arc<ScriptedProvider>) -> Router {
    let mut config = Config::default();
    config.retry.max_attempts = 2;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    config.retry.request_timeout_ms = Some(TIMEOUT_MS);
    config.retry.stream_first_byte_timeout_ms = Some(TIMEOUT_MS);
    config.retry.classes.insert(ConfigFailureClass::Timeout, 2);
    let seats: [(&str, Arc<dyn Provider>); 2] = [(FIRST, first), (SECOND, second)];
    let mut models = BTreeMap::new();
    for (nickname, provider) in seats {
        let provider_name = format!("p-{nickname}");
        config.providers.insert(
            provider_name.clone(),
            ProviderEntry::anthropic_api("literal:k"),
        );
        let model = ResolvedModel::new(nickname, provider_name, provider, format!("up-{nickname}"));
        models.insert(nickname.to_string(), Arc::new(model));
    }
    config.aliases.insert(
        ALIAS.into(),
        AliasValue::Chain(vec![FIRST.into(), SECOND.into()]),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn request() -> ChatRequest {
    ChatRequest {
        model: ALIAS.into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

/// The first seat's breaker after the request: the debits it took and the
/// outcome it recorded.
fn first_seat_breaker(router: &Router) -> (u32, Option<LastOutcome>) {
    let debits = router.state[FIRST].lock().consecutive_failures_for_tests();
    (debits, router.gate_status_for_tests(FIRST).last_outcome)
}

/// The `effective_class` of every event with `message` for the first seat.
fn first_seat_classes(events: &[CapturedEvent], message: &str) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.message == message)
        .filter(|e| e.field("provider") == Some(&format!("p-{FIRST}")))
        .map(|e| e.field("effective_class").unwrap_or("-").to_string())
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
struct Walk {
    served: bool,
    first_calls: usize,
    second_calls: usize,
    classes: Vec<String>,
    breaker: (u32, Option<LastOutcome>),
}

/// What a client saw of one stream: the open error, or every frame the
/// opened stream yielded.
type Delivered = std::result::Result<Vec<Result<ChatChunk>>, Error>;

/// Run one stream request over `how` and a healthy second seat, bounding the
/// open and the drain together.
async fn stream_run(how: Failing) -> (Delivered, Walk) {
    let first = FailingProvider::new(how);
    let second = ScriptedProvider::new(None, |_| Ok(()));
    let router = router_over(first.clone(), second.clone());

    let (delivered, events) = with_capture(async {
        let walk = async {
            match Box::pin(router.stream(request())).await {
                Ok(stream) => Ok(stream.collect::<Vec<_>>().await),
                Err(e) => Err(e),
            }
        };
        tokio::time::timeout(OUTER_BOUND, walk)
            .await
            .expect("the walk ends")
    })
    .await;

    let served = delivered
        .as_ref()
        .is_ok_and(|frames| frames.iter().all(Result::is_ok));
    let walk = Walk {
        served,
        first_calls: first.calls(),
        second_calls: second.calls(),
        classes: first_seat_classes(&events, "router failure class decision"),
        breaker: first_seat_breaker(&router),
    };
    (delivered, walk)
}

async fn stream_walk(how: Failing) -> Walk {
    stream_run(how).await.1
}

async fn count_walk(how: Failing) -> Walk {
    let first = FailingProvider::new(how);
    let second = ScriptedProvider::new(None, |_| Ok(()));
    let router = router_over(first.clone(), second.clone());

    let (counted, events) = with_capture(async {
        tokio::time::timeout(OUTER_BOUND, Box::pin(router.count_tokens(request())))
            .await
            .expect("the walk ends")
    })
    .await;

    Walk {
        served: counted.is_ok(),
        first_calls: first.calls(),
        second_calls: second.calls(),
        classes: first_seat_classes(
            &events,
            "count_tokens seat failed; resilience class policy applied",
        ),
        breaker: first_seat_breaker(&router),
    }
}

fn walk(
    served: bool,
    calls: (usize, usize),
    class: &str,
    breaker: (u32, Option<LastOutcome>),
) -> Walk {
    Walk {
        served,
        first_calls: calls.0,
        second_calls: calls.1,
        classes: vec![class.to_string()],
        breaker,
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_first_content_deadline_is_a_timeout_dialed_once_that_walks_on() {
    let rows = [
        (
            "deadline before the stream opens",
            Failing::Hangs,
            walk(true, (1, 1), "timeout", (1, Some(LastOutcome::Timeout))),
        ),
        (
            "deadline after a content-free opener",
            Failing::OpensThenStalls,
            walk(true, (1, 1), "timeout", (1, Some(LastOutcome::Timeout))),
        ),
        (
            "transport failure",
            Failing::RefusesConnection,
            walk(
                true,
                (1, 1),
                "network_error",
                (1, Some(LastOutcome::TransportError)),
            ),
        ),
    ];
    for (name, how, expected) in rows {
        assert_eq!(stream_walk(how).await, expected, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_count_deadline_is_a_timeout_dialed_once_that_walks_on() {
    let rows = [
        (
            "count deadline",
            Failing::Hangs,
            walk(true, (1, 1), "timeout", (1, Some(LastOutcome::Timeout))),
        ),
        (
            "transport failure ends the count",
            Failing::RefusesConnection,
            walk(
                false,
                (1, 0),
                "network_error",
                (1, Some(LastOutcome::TransportError)),
            ),
        ),
    ];
    for (name, how, expected) in rows {
        assert_eq!(count_walk(how).await, expected, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_committed_content_does_not_fall_back_when_it_fails() {
    let (delivered, observed) = stream_run(Failing::ContentThenRefuses).await;

    let frames = delivered.expect("the stream opened");
    let [Ok(first), Err(tail)] = frames.as_slice() else {
        panic!("one content frame then one error, got {frames:?}");
    };
    assert_eq!(first.choices[0].delta.content.as_deref(), Some("hi"));
    assert!(
        matches!(tail, Error::Upstream { status: 0, .. }),
        "{tail:?}"
    );
    assert_eq!((observed.first_calls, observed.second_calls), (1, 0));
}
