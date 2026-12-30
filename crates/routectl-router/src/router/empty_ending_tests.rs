//! A stream that ends without content is the answer when its finish reason
//! says that the reply was refused, blocked or cut at the length limit. Any
//! other end walks on. The provider is scripted in canonical chunks.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt as _};
use parking_lot::Mutex;
use routectl_core::capability::{
    EvidenceSource, FailurePhase, SignalTier, Verdict, normalize_capability_key,
};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, ChunkChoice, ChunkDelta, Error, Message,
    MessageContent, OpeningUsage, OpeningUsageOrigin, Provider, Result, Role, ToolDef,
    UpstreamMeta, Usage, UsageDelta,
};
use serde_json::{Value, json};

use crate::config::{AliasValue, Config, ProviderEntry};
use crate::learned_capability::{EntryVerdict, ExportedEntry};
use crate::resolved::ResolvedModel;
use crate::router::attempt_opening::AttemptOpening;
use crate::router::probe_test_support::{lane, remote_router_without_negative};
use crate::router::stream_commit::{
    MAX_PRECONTENT_CARRIAGE_CHUNKS, MAX_PRECONTENT_CHUNKS, try_stream_with_first_content,
};
use crate::router::{EvidencePolicy, Router, RouterOptions};
use crate::runtime_state::CircuitPhase;

const KIND: &str = "anthropic-api";

// --- chunks -------------------------------------------------------------------

fn on_choice(index: u32, delta: ChunkDelta, finish: Option<&str>) -> ChatChunk {
    ChatChunk {
        id: "c1".into(),
        choices: vec![ChunkChoice {
            index,
            delta,
            finish_reason: finish.map(Into::into),
            matched_stop_sequence: None,
        }],
        ..Default::default()
    }
}

fn role() -> ChatChunk {
    let delta = ChunkDelta {
        role: Some(Role::Assistant),
        ..Default::default()
    };
    on_choice(0, delta, None)
}

fn text(text: &str) -> ChatChunk {
    let delta = ChunkDelta {
        content: Some(text.into()),
        ..Default::default()
    };
    on_choice(0, delta, None)
}

fn ends(index: u32, reason: &str) -> ChatChunk {
    on_choice(index, ChunkDelta::default(), Some(reason))
}

/// Both choices finish in one chunk.
fn end_together(first: &str, second: &str) -> ChatChunk {
    let mut chunk = ends(0, first);
    chunk.choices.extend(ends(1, second).choices);
    chunk
}

/// A usage chunk with a prompt-cache read, which verifies that capability in
/// a clean reply.
fn usage() -> ChatChunk {
    ChatChunk {
        usage: Some(UsageDelta {
            prompt_tokens: Some(40),
            completion_tokens: Some(5),
            cache_read_input_tokens: Some(32),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn carriage() -> ChatChunk {
    ChatChunk {
        opaque_events: vec![routectl_core::OpaqueSseEvent::KnownEventExtras {
            event_type: "content_block_stop".into(),
            upstream_index: Some(0),
            members: serde_json::Map::new(),
        }],
        ..Default::default()
    }
}

// --- the scripted provider ------------------------------------------------------

/// Answers each stream with the next script, and each whole request with an
/// empty reply that ends for `whole`.
struct Scripted {
    streams: Mutex<VecDeque<Vec<ChatChunk>>>,
    whole: &'static str,
}

impl Scripted {
    fn streaming(streams: impl IntoIterator<Item = Vec<ChatChunk>>) -> Arc<Self> {
        Arc::new(Self {
            streams: Mutex::new(streams.into_iter().collect()),
            whole: "stop",
        })
    }

    fn left(&self) -> usize {
        self.streams.lock().len()
    }
}

#[async_trait]
impl Provider for Scripted {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Ok(ChatResponse {
            choices: vec![Choice {
                index: 0,
                message: Message {
                    role: Role::Assistant,
                    content: MessageContent::Null,
                    reasoning: None,
                    reasoning_details: Vec::new(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    refusal: None,
                    extras: serde_json::Map::new(),
                },
                finish_reason: Some(self.whole.into()),
                matched_stop_sequence: None,
                logprobs: None,
            }],
            usage: Some(Usage {
                cache_read_input_tokens: Some(32),
                ..Default::default()
            }),
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        let script = self.streams.lock().pop_front().expect("a script is left");
        Ok(futures::stream::iter(script.into_iter().map(Ok)).boxed())
    }
}

// --- the guard ------------------------------------------------------------------

/// `chunks` as JSON, for comparison.
fn shape(chunks: &[ChatChunk]) -> Value {
    serde_json::to_value(chunks).expect("chunks serialize")
}

async fn guarded(
    chunks: Vec<ChatChunk>,
    opening: Option<AttemptOpening>,
) -> std::result::Result<Vec<ChatChunk>, String> {
    let provider = Scripted::streaming([chunks]);
    match try_stream_with_first_content("p1", "up", provider, ChatRequest::default(), opening).await
    {
        Ok(stream) => Ok(stream.map(|item| item.expect("no error")).collect().await),
        Err(Error::Streaming(text)) => Err(text.to_string()),
        Err(other) => panic!("expected a streaming error, got {other:?}"),
    }
}

/// Every choice that finished must have been refused or cut, and one must
/// have. The held chunks, usage after the finish included, are the stream.
#[tokio::test]
async fn an_empty_stream_is_the_answer_when_every_finished_choice_was_refused_or_cut() {
    let rows = [
        ("a filter", vec![role(), ends(0, "content_filter"), usage()]),
        ("a refusal", vec![role(), ends(0, "refusal"), usage()]),
        ("the length limit", vec![role(), ends(0, "length")]),
        ("a finish alone", vec![ends(0, "length")]),
        (
            "both choices, for different reasons",
            vec![end_together("length", "refusal")],
        ),
        (
            "one choice of two finished",
            vec![
                role(),
                on_choice(1, ChunkDelta::default(), None),
                ends(0, "length"),
            ],
        ),
    ];
    for (row, chunks) in rows {
        let got = guarded(chunks.clone(), None).await;
        assert_eq!(got.as_deref().map(shape), Ok(shape(&chunks)), "{row}");
    }
}

/// Any other end is an error that names the reasons in fixed words, never in
/// the provider's own, and none when there was none.
#[tokio::test]
async fn any_other_empty_stream_is_an_error_naming_its_reason_in_a_fixed_word() {
    let rows = [
        ("stop", vec![ends(0, "stop")], ", finish reason: stop"),
        (
            "tool calls without a call",
            vec![ends(0, "tool_calls")],
            ", finish reason: tool_calls",
        ),
        (
            "a full context window",
            vec![ends(0, "model_context_window_exceeded")],
            ", finish reason: context_window",
        ),
        (
            "a pause",
            vec![ends(0, "pause_turn")],
            ", finish reason: other",
        ),
        (
            "an unknown reason",
            vec![ends(0, "zq new")],
            ", finish reason: other",
        ),
        (
            "a cut choice beside an ordinary one",
            vec![end_together("length", "stop")],
            ", finish reason: length, stop",
        ),
        (
            "two ordinary ones",
            vec![end_together("stop", "stop")],
            ", finish reason: stop",
        ),
        ("no reason", vec![role()], ""),
        ("nothing", vec![], ""),
    ];
    for (row, chunks, named) in rows {
        let told = guarded(chunks, None).await.expect_err(row);
        let head = format!("p1 stream closed before any content arrived{named} (buffered: ");
        assert!(told.starts_with(&head), "{row}: {told}");
    }
}

/// A refused ending held before a bound is exceeded does not answer for a
/// stream that goes on past it.
#[tokio::test]
async fn a_stream_past_a_bound_fails_whatever_ending_it_held() {
    let rows = [
        (
            usage as fn() -> ChatChunk,
            MAX_PRECONTENT_CHUNKS,
            "content-free",
        ),
        (
            carriage,
            MAX_PRECONTENT_CARRIAGE_CHUNKS + 1,
            "carriage-only",
        ),
    ];
    for (more, count, kind) in rows {
        // Arrange
        let mut chunks = vec![ends(0, "refusal")];
        chunks.extend(std::iter::repeat_with(more).take(count));

        // Act
        let told = guarded(chunks, None).await.expect_err(kind);

        // Assert
        assert!(told.starts_with("p1 emitted more than"), "{told}");
        assert!(told.contains(kind), "{told}");
    }
}

/// Content after a refused ending is delivered with it.
#[tokio::test]
async fn content_after_a_refused_ending_still_commits_the_stream() {
    let chunks = vec![ends(0, "length"), text("hi")];
    let got = guarded(chunks.clone(), None).await;
    assert_eq!(got.as_deref().map(shape), Ok(shape(&chunks)));
}

/// The attempt that answered so is the one that served, and its opening
/// count stays; one that walks on leaves neither.
#[tokio::test]
async fn an_answered_empty_stream_marks_its_attempt_as_served() {
    for (reason, served) in [("refusal", Some(1)), ("stop", None)] {
        // Arrange
        let opening = AttemptOpening::new();
        let mut first = role();
        let mut meta = UpstreamMeta::default();
        meta.opening_usage = Some(OpeningUsage::new(
            OpeningUsageOrigin::AnthropicMessages,
            Instant::now(),
            3,
        ));
        first.upstream_meta = Some(meta);

        // Act
        let _ = guarded(vec![first, ends(0, reason)], Some(opening.clone())).await;

        // Assert
        assert_eq!(opening.served(), served, "{reason}");
        assert_eq!(opening.read().is_some(), served.is_some(), "{reason}");
    }
}

// --- the walk ---------------------------------------------------------------------

/// `alias` over `m1` and `m2`, both scripted, each breaker opening on three
/// failures.
fn chain(first: &Arc<Scripted>, second: &Arc<Scripted>) -> Router {
    let mut config = Config::default();
    let mut models = BTreeMap::new();
    for (model, provider) in [("m1", first), ("m2", second)] {
        let mut entry = ProviderEntry::openai_compat("https://example.test/v1", "literal:k");
        entry.runtime.circuit_failures = Some(3);
        config.providers.insert(model.into(), entry);
        let provider: Arc<dyn Provider> = Arc::<Scripted>::clone(provider);
        let resolved = ResolvedModel::new(model, model, provider, model);
        models.insert(model.to_string(), Arc::new(resolved));
    }
    config.aliases.insert(
        "alias".into(),
        AliasValue::Chain(vec!["m1".into(), "m2".into()]),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn failures(router: &Router, model: &str) -> u32 {
    router.state[model].lock().consecutive_failures_for_tests()
}

fn ask() -> ChatRequest {
    ChatRequest {
        model: "alias".into(),
        ..Default::default()
    }
}

/// On a healthy breaker the commit counts nothing and the stream's end
/// settles as for any answered stream: earlier failures are forgotten. The
/// second target is asked only after the ordinary end.
#[tokio::test]
async fn a_refused_empty_stream_never_debits_and_its_end_resets_the_count() {
    // Arrange
    let first = Scripted::streaming([
        vec![role(), ends(0, "stop")],
        vec![role(), ends(0, "refusal")],
    ]);
    let second = Scripted::streaming([vec![text("hi"), ends(0, "stop")]]);
    let router = chain(&first, &second);
    let answered = router
        .stream(ask())
        .await
        .expect("the second target serves");
    let _: Vec<_> = answered.collect().await;
    assert_eq!((failures(&router, "m1"), second.left()), (1, 0), "control");

    // Act
    let refused = router.stream(ask()).await.expect("the refusal is served");
    let at_commit = failures(&router, "m1");
    let items: Vec<_> = refused.collect().await;

    // Assert
    assert_eq!(at_commit, 1);
    assert_eq!(items.len(), 2);
    assert_eq!(failures(&router, "m1"), 0);
}

/// A half-open probe that ends so closes the breaker and frees its slot; one
/// with an ordinary empty end opens it again.
#[tokio::test]
async fn a_half_open_probe_answered_by_a_refused_empty_stream_closes_the_breaker() {
    for (reason, circuit) in [
        ("content_filter", CircuitPhase::Closed),
        ("length", CircuitPhase::Closed),
        ("stop", CircuitPhase::Open),
    ] {
        // Arrange
        let first = Scripted::streaming([vec![role(), ends(0, reason)]]);
        let second = Scripted::streaming([vec![text("hi")]]);
        let router = chain(&first, &second);
        assert!(router.force_open_breaker("m1", Duration::from_millis(1)));
        tokio::time::sleep(Duration::from_millis(5)).await;
        let ready = router.gate_status_for_tests("m1").circuit;
        assert_eq!(ready, CircuitPhase::HalfOpenReady, "{reason}: premise");

        // Act
        let stream = router.stream(ask()).await.expect("served");
        let at_commit = router.gate_status_for_tests("m1");
        drop(stream);

        // Assert
        let settled = router.gate_status_for_tests("m1");
        for status in [at_commit, settled] {
            assert_eq!(status.circuit, circuit, "{reason}");
            assert!(!status.half_open_probe_in_flight, "{reason}");
        }
    }
}

// --- what it teaches ----------------------------------------------------------------

/// A lapsed negative on `feature` for the lane `m1`.
fn plant_lapsed(router: &Router, feature: &str) {
    let lapsed_at = Instant::now()
        .checked_sub(Duration::from_mins(1))
        .expect("the clock is past one minute");
    router
        .learned_capabilities
        .import_entries(vec![ExportedEntry {
            provider_kind: KIND.to_string(),
            state_key: lane("m1").as_lane_key().to_string(),
            feature_key: feature.to_string(),
            verdict: EntryVerdict::Negative,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: lapsed_at,
            last_seen: lapsed_at,
            expires_at: lapsed_at,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
            evidence_class: None,
        }]);
}

/// What one request taught: the negatives it cleared and the capabilities it
/// verified.
async fn taught(streamed: bool, reason: &'static str) -> (Vec<String>, Vec<String>) {
    let provider = Arc::new(Scripted {
        streams: Mutex::new(VecDeque::from([vec![role(), ends(0, reason), usage()]])),
        whole: reason,
    });
    let router = remote_router_without_negative(provider);
    plant_lapsed(&router, &normalize_capability_key("web_search", KIND));
    let search = json!({"type": "web_search_20250305", "name": "web_search"});
    let req = ChatRequest {
        tools: Some(vec![ToolDef::Other(search)]),
        ..Default::default()
    };
    let meta = if streamed {
        let dispatched = router
            .stream_with_options(req, RouterOptions::default())
            .await;
        let _: Vec<_> = dispatched.result.expect("served").collect().await;
        let policy = EvidencePolicy {
            admit_suspect: false,
        };
        if let Some(evidence) = &dispatched.meta.stream_evidence {
            evidence.settle(&router, policy, &mut Vec::new());
        }
        dispatched.meta
    } else {
        let dispatched = router
            .complete_with_options(req, RouterOptions::default())
            .await;
        dispatched.result.expect("served");
        dispatched.meta
    };
    let cleared = meta
        .cleared_capabilities
        .into_iter()
        .map(|clear| clear.capability_key)
        .collect();
    let verified = router
        .learned_capabilities
        .snapshot()
        .into_iter()
        .filter(|entry| entry.verdict == Verdict::VerifiedWorking)
        .map(|entry| entry.feature_key)
        .collect();
    (cleared, verified)
}

/// A refused or cut reply proves that the provider took the request, and
/// nothing about what the reply would have shown: the same streamed as whole.
#[tokio::test]
async fn a_refused_empty_stream_teaches_what_the_same_whole_reply_does() {
    let search = normalize_capability_key("web_search", KIND);
    for reason in ["refusal", "content_filter", "length"] {
        let whole = taught(false, reason).await;
        assert_eq!(whole, (vec![search.clone()], vec![]), "{reason}, whole");
        assert_eq!(taught(true, reason).await, whole, "{reason}, streamed");
    }
    let (_, verified) = taught(false, "stop").await;
    assert!(!verified.is_empty(), "control: a clean reply verifies");
}
