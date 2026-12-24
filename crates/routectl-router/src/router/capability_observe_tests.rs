//! Coverage for the response-evidence observer (`observe_capabilities`): the
//! kill switch, `DetectorContext` derivation, stage-two admission with the
//! `Live` source, per-request dedupe, the acting-only ride-along on
//! `DispatchMeta`, the dedicated counters + WARNs, and the streaming arm
//! (reads nothing inline; its evidence waits on the stream carrier). The admission path is exercised through the real
//! registry so detector output, admission, and the read-model verdict all
//! participate.

use super::*;

use std::sync::Arc;
use std::time::Instant;

use futures::stream::{BoxStream, StreamExt};
use routectl_core::capability::{
    CACHE_HIT, PROMPT_CACHING, SCHEMA_MISMATCH, SCHEMA_PARSE, SEARCH_ABSENT_FORCED, SEARCH_BLOCKS,
    THINKING, THINKING_BLOCKS, Verdict,
};
use routectl_core::{
    ChatChunk, ChatResponse, Choice, CustomTool, Error, Message, MessageContent, Provider,
    ReasoningConfig, Result, Role, Usage,
};
use routectl_testkit::{CapturedEvent, capture_events};
use serde_json::json;

use crate::config::{Auth, Config, ProviderEntry};
use crate::resolved::ResolvedModel;
use crate::router::{DispatchMeta, RouterOptions};

// --- provider stubs ----------------------------------------------------

/// A provider used only to expand a dispatch target; the observer never
/// invokes it (it reads an already-assembled response).
struct NoopProvider {
    id: &'static str,
}

impl NoopProvider {
    fn new() -> Arc<Self> {
        Arc::new(Self { id: "p1" })
    }
}

#[async_trait::async_trait]
impl Provider for NoopProvider {
    fn id(&self) -> &str {
        self.id
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(Error::upstream("p1", 500, "unused"))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("p1", 500, "unused"))
    }
}

/// A provider whose stream yields one Ok chunk, so a real streaming dispatch
/// reaches the streaming success arm.
struct StreamOkProvider {
    id: &'static str,
}

impl StreamOkProvider {
    fn new() -> Arc<Self> {
        Arc::new(Self { id: "p1" })
    }
}

#[async_trait::async_trait]
impl Provider for StreamOkProvider {
    fn id(&self) -> &str {
        self.id
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(Error::upstream("p1", 500, "unused"))
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        let s = futures::stream::once(async move {
            Ok(ChatChunk {
                id: "c0".into(),
                model: req.model,
                choices: vec![routectl_core::ChunkChoice {
                    index: 0,
                    delta: routectl_core::ChunkDelta {
                        content: Some("ok".into()),
                        ..Default::default()
                    },
                    finish_reason: None,
                    matched_stop_sequence: None,
                }],
                usage: None,
                opaque_events: Vec::new(),
                upstream_meta: None,
            })
        });
        Ok(s.boxed())
    }
}

// --- builders ----------------------------------------------------------

/// A minimal openai-compat provider config; the capability subsystem is left
/// at its default (enabled).
const OPENAI_P1: &str = r#"
[providers.p1]
format = "openai-chat"
base_url = "https://example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;

/// The same config with the capability subsystem killed.
const OPENAI_P1_DISABLED: &str = r#"
[capability]
enabled = false

[providers.p1]
format = "openai-chat"
base_url = "https://example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;

fn router_with(toml_text: &str, provider: Arc<dyn Provider>) -> Router {
    let config: Config = toml::from_str(toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let mut models: std::collections::BTreeMap<String, Arc<ResolvedModel>> =
        std::collections::BTreeMap::new();
    models.insert(
        "m1".to_string(),
        Arc::new(ResolvedModel::new("m1", "p1", provider, "wire-model")),
    );
    router.install_resolved_models(models);
    router
}

fn openai_target(router: &Router) -> DispatchTarget {
    let p: Arc<dyn Provider> = NoopProvider::new();
    let model = ResolvedModel::new("m1", "p1", p, "wire-model");
    router
        .expand_chain_to_targets(vec![Arc::new(model)], None)
        .pop()
        .expect("one target for a non-seat model")
}

fn assistant_text(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

fn clean_response(message: Message, usage: Option<Usage>) -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            index: 0,
            message,
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        usage,
        ..Default::default()
    }
}

/// A request declaring an Anthropic structured-output format whose schema
/// carries the given top-level required keys.
fn structured_output_request(required: &[&str]) -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        provider_extras: Some(json!({
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "schema": { "type": "object", "required": required }
                }
            }
        })),
        ..Default::default()
    }
}

fn observe_warns(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| e.message == "response-evidence capability observation acted")
        .collect()
}

// --- kill switch -------------------------------------------------------

#[test]
fn kill_switch_fully_disables_observation() {
    // Arrange: capability subsystem off, but the response carries clean
    // verified structured-output evidence that WOULD admit if enabled.
    let router = router_with(OPENAI_P1_DISABLED, NoopProvider::new());
    let target = openai_target(&router);
    let req = structured_output_request(&["name"]);
    let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
    let mut meta = DispatchMeta::for_alias("m1");

    // Act
    let events = capture_events(|| {
        router.observe_capabilities(
            &req,
            &resp,
            &target,
            &UntranslatedCapabilities::default(),
            &mut meta,
            Instant::now(),
        );
    });

    // Assert: zero writes, zero ride-alongs, zero counters, zero WARNs.
    assert!(meta.capability_observations.is_empty());
    assert!(router.learned_capabilities.snapshot().is_empty());
    assert_eq!(router.metrics.verified_working_total(), 0);
    assert!(observe_warns(&events).is_empty());
}

// --- forwarded-credential gate -----------------------------------------

/// A router with one `anthropic-api` provider entry `a1` that relays the
/// client's credential when `forwarded`, else sends its own, and the
/// dispatch target chain expansion builds for it.
fn anthropic_router_and_target(forwarded: bool) -> (Router, DispatchTarget) {
    let entry = if forwarded {
        ProviderEntry::anthropic_api("forwarded").with_auth(Auth::Bearer)
    } else {
        ProviderEntry::anthropic_api("literal:k")
    };
    let mut config = Config::default();
    config.providers.insert("a1".to_string(), entry);
    let router = Router::new(Arc::new(config));
    let p: Arc<dyn Provider> = NoopProvider::new();
    let target = router
        .expand_chain_to_targets(
            vec![Arc::new(ResolvedModel::new("m1", "a1", p, "wire-model"))],
            None,
        )
        .pop()
        .expect("one target for a non-seat model");
    (router, target)
}

#[test]
fn a_forwarded_credential_target_never_learns_a_positive() {
    struct Case {
        name: &'static str,
        forwarded: bool,
        expect_learns: bool,
    }
    let cases = [
        Case {
            name: "forwarded credential",
            forwarded: true,
            expect_learns: false,
        },
        Case {
            name: "own credential (positive control)",
            forwarded: false,
            expect_learns: true,
        },
    ];
    for case in cases {
        // Arrange: the same verified structured-output evidence on each.
        let (router, target) = anthropic_router_and_target(case.forwarded);
        assert_eq!(
            target.use_forwarded_credential, case.forwarded,
            "{}: fixture must carry the credential source under test",
            case.name,
        );
        let req = structured_output_request(&["name"]);
        let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
        let mut meta = DispatchMeta::for_alias("m1");

        // Act
        let events = capture_events(|| {
            router.observe_capabilities(
                &req,
                &resp,
                &target,
                &UntranslatedCapabilities::default(),
                &mut meta,
                Instant::now(),
            );
        });

        // Assert: registry entry, ledger ride-along, counter, and WARN move
        // together.
        let expected = usize::from(case.expect_learns);
        assert_eq!(
            router.learned_capabilities.snapshot().len(),
            expected,
            "{}",
            case.name
        );
        assert_eq!(
            meta.capability_observations.len(),
            expected,
            "{}",
            case.name
        );
        assert_eq!(
            router.metrics.verified_working_total(),
            expected as u64,
            "{}",
            case.name
        );
        assert_eq!(observe_warns(&events).len(), expected, "{}", case.name);
        if case.expect_learns {
            assert_eq!(meta.capability_observations[0].state_key, "a1#wire-model");
            assert_eq!(
                meta.capability_observations[0].provider_kind,
                "anthropic-api"
            );
        }
    }
}

// --- verified admission + ride-along -----------------------------------

#[test]
fn verified_structured_output_admits_and_rides_along() {
    // Arrange: strict request + a JSON body carrying the required key.
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = structured_output_request(&["name"]);
    let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
    let mut meta = DispatchMeta::for_alias("m1");

    // Act
    let events = capture_events(|| {
        router.observe_capabilities(
            &req,
            &resp,
            &target,
            &UntranslatedCapabilities::default(),
            &mut meta,
            Instant::now(),
        );
    });

    // Assert: one acting positive rode out with the replay columns.
    assert_eq!(meta.capability_observations.len(), 1);
    let ev = &meta.capability_observations[0];
    assert_eq!(ev.state_key, "p1#wire-model");
    assert_eq!(ev.capability_key, STRUCTURED_OUTPUT);
    assert_eq!(ev.provider_kind, "openai-compat");
    assert_eq!(ev.evidence_class, SCHEMA_PARSE);
    assert_eq!(ev.direction, ObservationDirection::Verified);
    assert_eq!(ev.signal_tier, SignalTier::SelfIdentifying);
    assert_eq!(ev.source, EvidenceSource::Live);
    assert!(ev.request_features.contains(&STRUCTURED_OUTPUT.to_string()));

    // The registry now carries a VerifiedWorking entry, the counter bumped,
    // and the WARN carries only closed-set tokens + the state key.
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].verdict, Verdict::VerifiedWorking);
    assert_eq!(router.metrics.verified_working_total(), 1);
    let warns = observe_warns(&events);
    assert_eq!(warns.len(), 1);
    assert_eq!(warns[0].field("capability_key"), Some(STRUCTURED_OUTPUT));
    assert_eq!(warns[0].field("evidence_class"), Some(SCHEMA_PARSE));
    assert_eq!(warns[0].field("direction"), Some("verified"));
    assert_eq!(warns[0].field("source"), Some("live"));
}

#[test]
fn verified_positive_no_ops_when_a_negative_resides() {
    // Arrange: a resident self-identifying negative owns the key.
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    router.learned_capabilities.observe(
        crate::learned_capability::LearnKey {
            state_key: "p1#wire-model",
            feature_key_raw: STRUCTURED_OUTPUT,
            provider_kind: "openai-compat",
        },
        crate::learned_capability::NegativeEvidence {
            tier: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            evidence_class: None,
        },
        Instant::now(),
    );
    let req = structured_output_request(&["name"]);
    let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
    let mut meta = DispatchMeta::for_alias("m1");

    // Act
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut meta,
        Instant::now(),
    );

    // Assert: the passive positive is suppressed -- no ride-along, no counter,
    // the negative stays resident.
    assert!(meta.capability_observations.is_empty());
    assert_eq!(router.metrics.verified_working_total(), 0);
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].verdict, Verdict::LearnedBroken(FailurePhase::F1));
}

#[test]
fn only_a_positive_verdict_transition_rides_out_for_the_ledger() {
    enum Prior {
        Empty,
        ResidentPositive,
        NegativeClearedByReprobe,
    }
    // (name, prior, ride-alongs expected from the observed positive)
    let rows = [
        ("fresh insert", Prior::Empty, 1),
        ("same-verdict refresh", Prior::ResidentPositive, 0),
        (
            "positive replacing a re-probe-cleared negative",
            Prior::NegativeClearedByReprobe,
            1,
        ),
    ];
    for (name, prior, want) in rows {
        // Arrange
        let router = router_with(OPENAI_P1, NoopProvider::new());
        let target = openai_target(&router);
        let req = structured_output_request(&["name"]);
        let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
        let t0 = Instant::now();
        let now = match prior {
            Prior::Empty => t0,
            Prior::ResidentPositive => {
                let mut seed = DispatchMeta::for_alias("m1");
                router.observe_capabilities(
                    &req,
                    &resp,
                    &target,
                    &UntranslatedCapabilities::default(),
                    &mut seed,
                    t0,
                );
                assert_eq!(seed.capability_observations.len(), 1, "{name}: seed");
                t0
            }
            Prior::NegativeClearedByReprobe => {
                router.learned_capabilities.observe(
                    crate::learned_capability::LearnKey {
                        state_key: "p1#wire-model",
                        feature_key_raw: STRUCTURED_OUTPUT,
                        provider_kind: "openai-compat",
                    },
                    crate::learned_capability::NegativeEvidence {
                        tier: SignalTier::SelfIdentifying,
                        phase: FailurePhase::F1,
                        source: EvidenceSource::Live,
                        evidence_class: None,
                    },
                    t0,
                );
                let expired = router.learned_capabilities.snapshot()[0].expires_at
                    + std::time::Duration::from_secs(1);
                router.learned_capabilities.acting_negative_for(
                    "p1#wire-model",
                    STRUCTURED_OUTPUT,
                    "openai-compat",
                    expired,
                );
                router.learned_capabilities.record_probe_outcome(
                    "p1#wire-model",
                    STRUCTURED_OUTPUT,
                    "openai-compat",
                    crate::learned_capability::ProbeOutcome::Success,
                    expired,
                );
                assert!(router.learned_capabilities.snapshot().is_empty(), "{name}");
                expired
            }
        };
        let mut meta = DispatchMeta::for_alias("m1");

        // Act
        router.observe_capabilities(
            &req,
            &resp,
            &target,
            &UntranslatedCapabilities::default(),
            &mut meta,
            now,
        );

        // Assert: the positive acts either way, but only a transition rides out.
        assert_eq!(meta.capability_observations.len(), want, "{name}");
        let snap = router.learned_capabilities.snapshot();
        assert_eq!(snap.len(), 1, "{name}");
        assert_eq!(snap[0].verdict, Verdict::VerifiedWorking, "{name}");
    }
}

#[test]
fn a_same_verdict_refresh_still_counts_as_an_acting_positive() {
    // Arrange: a resident positive from a first observation.
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = structured_output_request(&["name"]);
    let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
    let now = Instant::now();
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut DispatchMeta::for_alias("m1"),
        now,
    );

    // Act
    let mut meta = DispatchMeta::for_alias("m1");
    let events = capture_events(|| {
        router.observe_capabilities(
            &req,
            &resp,
            &target,
            &UntranslatedCapabilities::default(),
            &mut meta,
            now,
        )
    });

    // Assert: the counter tracks acting traffic; the WARN and the ledger
    // ride-along stay with transitions.
    assert!(meta.capability_observations.is_empty());
    assert_eq!(router.metrics.verified_working_total(), 2);
    assert!(observe_warns(&events).is_empty());
}

// --- F3 suspected absence ----------------------------------------------

#[test]
fn forced_search_absent_is_f3_and_needs_corroboration() {
    // Arrange: a forced web-search request whose clean response carries no
    // search evidence -> an inferred F3 suspected absence.
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        tools: Some(vec![ToolDef::Other(json!({"type": "web_search_20250305"}))]),
        tool_choice: Some(json!({"type": "any"})),
        ..Default::default()
    };
    let resp = clean_response(assistant_text("no search happened"), None);
    let now = Instant::now();

    // Act 1 -- a single inferred observation is pending, not acting: it rides
    // out once for persistence, with no WARN and no metric.
    let mut meta1 = DispatchMeta::for_alias("m1");
    let first_events = capture_events(|| {
        router.observe_capabilities(
            &req,
            &resp,
            &target,
            &UntranslatedCapabilities::default(),
            &mut meta1,
            now,
        )
    });
    assert_eq!(
        meta1
            .capability_observations
            .iter()
            .map(|ev| (ev.direction, ev.signal_tier, ev.incarnation > 0))
            .collect::<Vec<_>>(),
        vec![(
            ObservationDirection::SuspectAbsence,
            SignalTier::Inferred,
            true
        )],
        "a first inferred observation persists once"
    );
    assert!(
        observe_warns(&first_events).is_empty(),
        "a pending observation does not warn"
    );
    assert_eq!(router.metrics.f3_suspect_total(), 0);
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            &meta1.capability_observations[0].state_key,
            WEB_SEARCH,
            &meta1.capability_observations[0].provider_kind,
            now,
        ),
        crate::learned_capability::RoutingDecision::Allow,
        "a pending observation routes nothing",
    );

    // Act 2 -- a second (corroborating) observation within the window acts.
    let mut meta2 = DispatchMeta::for_alias("m1");
    let events = capture_events(|| {
        router.observe_capabilities(
            &req,
            &resp,
            &target,
            &UntranslatedCapabilities::default(),
            &mut meta2,
            now,
        )
    });

    // Assert: the corroborated F3 rode out, advisory-only in the registry.
    assert_eq!(meta2.capability_observations.len(), 1);
    let ev = &meta2.capability_observations[0];
    assert_eq!(ev.capability_key, WEB_SEARCH);
    assert_eq!(ev.evidence_class, SEARCH_ABSENT_FORCED);
    assert_eq!(ev.direction, ObservationDirection::SuspectAbsence);
    assert_eq!(ev.signal_tier, SignalTier::Inferred);
    assert_eq!(router.metrics.f3_suspect_total(), 1);
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap[0].verdict, Verdict::LearnedBroken(FailurePhase::F3));
    assert_eq!(snap[0].source, EvidenceSource::Live);
    assert_eq!(observe_warns(&events).len(), 1);
}

/// A suspicion that lands on an explicit refusal changed nothing, so nothing
/// announces it: no WARN, no metric and no row for the ledger. The same two
/// replies on an empty lane are the control that they are suspicions.
#[test]
fn a_suspicion_on_an_explicit_refusal_is_neither_announced_nor_persisted() {
    // (name, refused first, events per reply, metric, WARNs)
    let rows = [
        ("empty lane (control)", false, vec![1, 1], 1, 1),
        ("explicit refusal", true, vec![0, 0], 0, 0),
    ];
    for (name, refused, want_events, want_metric, want_warns) in rows {
        // Arrange
        let router = router_with(OPENAI_P1, NoopProvider::new());
        let target = openai_target(&router);
        let req = structured_output_request(&["name"]);
        let resp = clean_response(assistant_text("plain prose"), None);
        let now = Instant::now();
        if refused {
            router.learned_capabilities.observe(
                crate::learned_capability::LearnKey {
                    state_key: "p1#wire-model",
                    feature_key_raw: STRUCTURED_OUTPUT,
                    provider_kind: "openai-compat",
                },
                NegativeEvidence {
                    tier: SignalTier::SelfIdentifying,
                    phase: FailurePhase::F1,
                    source: EvidenceSource::Live,
                    evidence_class: None,
                },
                now,
            );
        }

        // Act
        let mut events_per_reply = Vec::new();
        let logged = capture_events(|| {
            for _ in 0..2 {
                let mut meta = DispatchMeta::for_alias("m1");
                router.observe_capabilities(
                    &req,
                    &resp,
                    &target,
                    &UntranslatedCapabilities::default(),
                    &mut meta,
                    now,
                );
                events_per_reply.push(meta.capability_observations.len());
            }
        });

        // Assert
        assert_eq!(router.learned_capabilities.snapshot().len(), 1, "{name}");
        assert_eq!(
            (
                events_per_reply,
                router.metrics.f3_suspect_total(),
                observe_warns(&logged).len(),
            ),
            (want_events, want_metric, want_warns),
            "{name}",
        );
    }
}

// --- multiple capabilities, one event each -----------------------------

#[test]
fn distinct_capabilities_each_ride_exactly_once() {
    // Arrange: a response carrying verified web-search, prompt-cache, and
    // thinking evidence at once, on a reasoning request.
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        reasoning: Some(ReasoningConfig {
            enabled: Some(true),
            effort: None,
            max_tokens: None,
            exclude: None,
        }),
        ..Default::default()
    };
    let usage = Usage {
        reasoning_tokens: Some(12),
        cache_read_input_tokens: Some(5),
        server_tool_use: Some(json!({"web_search_requests": 1})),
        ..Default::default()
    };
    let resp = clean_response(assistant_text("done"), Some(usage));
    let mut meta = DispatchMeta::for_alias("m1");

    // Act
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut meta,
        Instant::now(),
    );

    // Assert: exactly one event per distinct capability, no double-count.
    let mut keys: Vec<&str> = meta
        .capability_observations
        .iter()
        .map(|e| e.capability_key.as_str())
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, vec![PROMPT_CACHING, THINKING, WEB_SEARCH]);
    assert_eq!(router.metrics.verified_working_total(), 3);

    // A verified web-search evidence class is search_blocks / cache_hit /
    // thinking_blocks respectively.
    let by_key = |k: &str| {
        meta.capability_observations
            .iter()
            .find(|e| e.capability_key == k)
            .map(|e| e.evidence_class.as_str())
    };
    assert_eq!(by_key(WEB_SEARCH), Some(SEARCH_BLOCKS));
    assert_eq!(by_key(PROMPT_CACHING), Some(CACHE_HIT));
    assert_eq!(by_key(THINKING), Some(THINKING_BLOCKS));
}

#[test]
fn schema_mismatch_body_is_f3_suspect() {
    // Arrange: strict request, but a prose body that does not parse as JSON.
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = structured_output_request(&["name"]);
    let resp = clean_response(assistant_text("here is your answer, plainly"), None);
    let now = Instant::now();

    // Act -- two observations to corroborate the inferred suspect absence.
    let mut meta = DispatchMeta::for_alias("m1");
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut meta,
        now,
    );
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut meta,
        now,
    );

    // Assert: the pending first observation and the acting second each ride
    // out once; only the second counts.
    assert_eq!(meta.capability_observations.len(), 2);
    assert_eq!(router.metrics.f3_suspect_total(), 1);
    assert_eq!(
        meta.capability_observations[0].evidence_class,
        SCHEMA_MISMATCH
    );
    assert_eq!(
        meta.capability_observations[0].direction,
        ObservationDirection::SuspectAbsence
    );
}

// --- streaming reads nothing inline ------------------------------------

#[tokio::test]
async fn streaming_success_records_no_observation() {
    // Arrange: a real streaming dispatch that succeeds, on a request that
    // WOULD produce evidence on the non-streaming path.
    let router = router_with(OPENAI_P1, StreamOkProvider::new());
    let req = structured_output_request(&["name"]);

    // Act
    let dispatched = router
        .stream_with_options(req, RouterOptions::default())
        .await;

    // Assert: the stream succeeded, but no evidence is read at first content:
    // the ride-along is empty and no positive counter bumped until the
    // stream's carrier is settled.
    assert!(dispatched.result.is_ok());
    assert!(dispatched.meta.capability_observations.is_empty());
    assert_eq!(router.metrics.verified_working_total(), 0);
    assert!(router.learned_capabilities.snapshot().is_empty());
}

// --- DetectorContext derivation ----------------------------------------

#[test]
fn detector_context_derives_strict_and_schema_keys_from_output_config() {
    let req = structured_output_request(&["name", "age"]);
    let features =
        crate::feature_keys::derive_feature_keys(&[], req.provider_extras.as_ref(), None);
    let ctx = detector_context(&req, &features);
    assert!(ctx.strict_output_requested);
    assert_eq!(
        ctx.requested_schema_required_keys,
        vec!["name".to_string(), "age".to_string()]
    );
}

#[test]
fn detector_context_derives_schema_keys_from_strict_tool() {
    let req = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "lookup".into(),
            description: None,
            input_schema: json!({"type": "object", "required": ["q"]}),
            cache_control: None,
            defer_loading: None,
            strict: Some(true),
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        ..Default::default()
    };
    let features =
        crate::feature_keys::derive_feature_keys(req.tools.as_deref().unwrap_or(&[]), None, None);
    let ctx = detector_context(&req, &features);
    assert!(ctx.strict_output_requested);
    assert_eq!(ctx.requested_schema_required_keys, vec!["q".to_string()]);
}

fn web_search_tool() -> ToolDef {
    ToolDef::Other(json!({"type": "web_search_20250305", "name": "web_search"}))
}

fn function_tool(name: &str) -> ToolDef {
    serde_json::from_value(json!({
        "type": "function",
        "function": {"name": name, "parameters": {"type": "object"}}
    }))
    .expect("a Chat function tool")
}

#[test]
fn forces_web_search_covers_directive_shapes() {
    let search_only = [web_search_tool()];
    let search_and_function = [web_search_tool(), function_tool("lookup")];
    for (row, tool_choice, tools, want) in [
        // General forces over web search alone.
        (
            "bare required",
            Some(json!("required")),
            &search_only[..],
            true,
        ),
        ("bare any", Some(json!("any")), &search_only[..], true),
        (
            "typed any",
            Some(json!({"type": "any"})),
            &search_only[..],
            true,
        ),
        (
            "typed required",
            Some(json!({"type": "required"})),
            &search_only[..],
            true,
        ),
        // A general force with another tool on offer: calling that tool
        // satisfies it.
        (
            "any with a function tool",
            Some(json!({"type": "any"})),
            &search_and_function[..],
            false,
        ),
        (
            "required with a function tool",
            Some(json!("required")),
            &search_and_function[..],
            false,
        ),
        (
            "any with no tools",
            Some(json!({"type": "any"})),
            &[][..],
            false,
        ),
        // A specific-tool force naming web search (dated id tolerated) holds
        // whatever else is offered.
        (
            "named dated web search",
            Some(json!({"type": "tool", "name": "web_search_20250305"})),
            &search_and_function[..],
            true,
        ),
        (
            "named function web search",
            Some(json!({"type": "function", "function": {"name": "web_search"}})),
            &search_and_function[..],
            true,
        ),
        // A specific-tool force naming a DIFFERENT tool does not force search.
        (
            "named other tool",
            Some(json!({"type": "tool", "name": "calculator"})),
            &search_only[..],
            false,
        ),
        // Auto / none / absent never force.
        ("auto", Some(json!("auto")), &search_only[..], false),
        ("none", Some(json!("none")), &search_only[..], false),
        ("absent", None, &search_only[..], false),
    ] {
        assert_eq!(
            forces_web_search(tool_choice.as_ref(), tools),
            want,
            "{row}"
        );
    }
}

#[test]
fn reasoning_requested_reads_the_config() {
    let requested = |r: ReasoningConfig| reasoning_requested(Some(&r));
    let cfg = |enabled, effort: Option<&str>, max_tokens| ReasoningConfig {
        enabled,
        effort: effort.map(str::to_string),
        max_tokens,
        exclude: None,
    };
    assert!(requested(cfg(Some(true), None, None)));
    assert!(requested(cfg(None, Some("high"), None)));
    assert!(requested(cfg(None, None, Some(1024))));
    assert!(!requested(cfg(None, Some("none"), None)));
    // A "none" effort is off whatever `enabled` says, as every egress reads it.
    assert!(!requested(cfg(Some(true), Some("none"), None)));
    // An explicit disable wins over any other field.
    assert!(!requested(cfg(Some(false), Some("high"), Some(1024))));
    assert!(!reasoning_requested(None));
}

#[test]
fn cache_requested_reads_top_level_and_tool_markers() {
    // Top-level auto-cache breakpoint.
    let top = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        cache_control: Some(
            serde_json::from_value(json!({"type": "ephemeral"})).expect("valid cache_control"),
        ),
        ..Default::default()
    };
    assert!(cache_requested(&top));

    // Tool-definition breakpoint.
    let tooled = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        tools: Some(vec![ToolDef::Other(json!({
            "type": "web_search_20250305",
            "cache_control": {"type": "ephemeral"}
        }))]),
        ..Default::default()
    };
    assert!(cache_requested(&tooled));

    // Nothing set.
    let plain = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        ..Default::default()
    };
    assert!(!cache_requested(&plain));
}

/// The RESIDENT entry retains the evidence class the observation was admitted
/// on -- not merely the ride-along event and the WARN.
///
/// Load-bearing beyond forensics: the warm rebuild fails closed on a
/// `verified` / `suspect` row whose class is absent or unrecognized, so an
/// entry that cannot state its own class cannot be re-appended past a later
/// replay boundary. It would be skipped on the next boot and the verdict would
/// be evicted. Asserting only the ride-along leaves the retention unpinned,
/// because the ledger write and the resident entry are separate paths.
#[test]
fn an_admitted_positive_retains_its_evidence_class_on_the_resident_entry() {
    // Arrange
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = structured_output_request(&["name"]);
    let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
    let mut meta = DispatchMeta::for_alias("m1");

    // Act
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut meta,
        Instant::now(),
    );

    // Assert
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].verdict, Verdict::VerifiedWorking);
    assert_eq!(
        snap[0].evidence_class.as_deref(),
        Some(SCHEMA_PARSE),
        "the resident entry must carry the class it was admitted on",
    );
}

/// The same retention for a suspected-absence F3 negative, the other verdict
/// the rebuild requires a class for. Pinning only the positive would leave
/// half the evidence-bearing surface uncovered.
#[test]
fn an_admitted_suspect_absence_retains_its_evidence_class_on_the_resident_entry() {
    // Arrange: two observations inside the inferred window, since an inferred
    // signal acts only once corroborated.
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = structured_output_request(&["name"]);
    // A body that parses but omits the required key: schema mismatch.
    let resp = clean_response(assistant_text(r#"{"other":"x"}"#), None);
    let now = Instant::now();

    // Act
    let mut meta = DispatchMeta::for_alias("m1");
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut meta,
        now,
    );
    let mut meta2 = DispatchMeta::for_alias("m1");
    router.observe_capabilities(
        &req,
        &resp,
        &target,
        &UntranslatedCapabilities::default(),
        &mut meta2,
        now,
    );

    // Assert
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(
        snap[0].evidence_class.as_deref(),
        Some(SCHEMA_MISMATCH),
        "a suspect-absence entry must carry its class too",
    );
}

// --- evidence policy and scope generation ------------------------------

/// A forced web-search request whose clean response carries no search
/// evidence: the input that yields a suspected-absence observation.
fn forced_search_request() -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        tools: Some(vec![ToolDef::Other(json!({"type": "web_search_20250305"}))]),
        tool_choice: Some(json!({"type": "any"})),
        ..Default::default()
    }
}

#[test]
fn a_policy_without_suspects_admits_verified_evidence_only() {
    // (name, admit_suspect, F3 suspects expected after two corroborating reads)
    let rows = [
        ("suspects admitted (positive control)", true, 1),
        ("verified only", false, 0),
    ];
    for (name, admit_suspect, want_suspects) in rows {
        // Arrange
        let router = router_with(OPENAI_P1, NoopProvider::new());
        let target = openai_target(&router);
        let scope = || {
            router
                .evidence_scope(
                    &forced_search_request(),
                    &forced_search_request(),
                    &target,
                    &UntranslatedCapabilities::default(),
                )
                .expect("an own-credential lane with the subsystem on yields a scope")
        };
        let resp = clean_response(assistant_text("no search happened"), None);
        let policy = EvidencePolicy { admit_suspect };
        let now = Instant::now();
        let mut events = Vec::new();

        // Act: two attempts, each settling its own scope, since an inferred
        // suspect acts only once corroborated.
        router.observe_response_evidence_at(scope(), &resp, policy, &mut events, now);
        router.observe_response_evidence_at(scope(), &resp, policy, &mut events, now);

        // Assert
        let suspects = events
            .iter()
            .filter(|e| e.direction == ObservationDirection::SuspectAbsence)
            .count();
        // The pending first read and the corroborating second both ride out.
        assert_eq!(
            suspects,
            2 * want_suspects,
            "{name}: suspects on the ride-out"
        );
        assert_eq!(
            router.metrics.f3_suspect_total(),
            want_suspects as u64,
            "{name}: suspect counter"
        );
        assert_eq!(
            router.learned_capabilities.snapshot().len(),
            want_suspects,
            "{name}: resident entries"
        );
    }
}

#[test]
fn a_verified_only_policy_still_admits_a_verified_positive() {
    // Arrange
    let router = router_with(OPENAI_P1, NoopProvider::new());
    let target = openai_target(&router);
    let req = structured_output_request(&["name"]);
    let scope = router
        .evidence_scope(&req, &req, &target, &UntranslatedCapabilities::default())
        .expect("a scope");
    let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
    let mut events = Vec::new();

    // Act
    router.observe_response_evidence(
        scope,
        &resp,
        EvidencePolicy {
            admit_suspect: false,
        },
        &mut events,
    );

    // Assert
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].capability_key, STRUCTURED_OUTPUT);
    assert_eq!(events[0].direction, ObservationDirection::Verified);
    assert_eq!(router.metrics.verified_working_total(), 1);
}

#[test]
fn a_scope_taken_before_a_reload_still_admits() {
    // (name, scope taken on the superseded router, events expected)
    let rows = [
        ("scope taken on the live router", false, 1),
        ("scope taken on the superseded router", true, 1),
    ];
    for (name, scope_on_old, want) in rows {
        // Arrange: two Routers sharing one registry across a boundary.
        let config: Config = toml::from_str(OPENAI_P1).expect("valid test toml");
        let (old, live) =
            super::super::generation_barrier_tests::superseded_pair_with(Arc::new(config));
        let scoping = if scope_on_old { &old } else { &live };
        let req = structured_output_request(&["name"]);
        let scope = scoping
            .evidence_scope(
                &req,
                &req,
                &openai_target(scoping),
                &UntranslatedCapabilities::default(),
            )
            .expect("a scope");
        let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
        let mut events = Vec::new();

        // Act: the live router reads the response, as a settle after the
        // reload would.
        live.observe_response_evidence(
            scope,
            &resp,
            EvidencePolicy {
                admit_suspect: true,
            },
            &mut events,
        );

        // Assert
        assert_eq!(events.len(), want, "{name}: events");
        assert_eq!(
            live.learned_capabilities.snapshot().len(),
            want,
            "{name}: resident entries"
        );
        assert_eq!(
            live.metrics.verified_working_total(),
            want as u64,
            "{name}: counter"
        );
    }
}

/// A config-only reload (no catalog or overlay revision change) does not
/// advance the registry generation, so the generation barrier cannot refuse a
/// scope taken before it. The reading Router re-checks its own config.
#[test]
fn a_scope_taken_before_a_config_only_reload_obeys_the_new_config() {
    const ANTHROPIC_P1: &str = r#"
[providers.p1]
format = "anthropic-messages"
base_url = "https://example.test"
credential = "literal:k"
auth = "x-api-key"
"#;
    const ANTHROPIC_P1_FORWARDED: &str = r#"
[providers.p1]
format = "anthropic-messages"
base_url = "https://example.test"
credential = "forwarded"
auth = "bearer"
"#;
    const OPENAI_P2: &str = r#"
[providers.p2]
format = "openai-chat"
base_url = "https://example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;
    // (name, config before, config after, events expected)
    let rows = [
        (
            "unchanged config (positive control)",
            OPENAI_P1,
            OPENAI_P1,
            1,
        ),
        (
            "unchanged anthropic config (positive control)",
            ANTHROPIC_P1,
            ANTHROPIC_P1,
            1,
        ),
        ("kill switch turned off", OPENAI_P1, OPENAI_P1_DISABLED, 0),
        (
            "credential now forwarded",
            ANTHROPIC_P1,
            ANTHROPIC_P1_FORWARDED,
            0,
        ),
        ("provider kind changed", ANTHROPIC_P1, OPENAI_P1, 0),
        ("provider entry removed", OPENAI_P1, OPENAI_P2, 0),
    ];
    for (name, before, after, want) in rows {
        // Arrange: the scope is taken on the outgoing Router, then a reload
        // that changes only the config publishes the live Router.
        let old = Router::new(Arc::new(
            toml::from_str::<Config>(before).expect("valid test toml"),
        ));
        let mut live = Router::new(Arc::new(
            toml::from_str::<Config>(after).expect("valid test toml"),
        ));
        live.carry_over_learned_from(&old);
        assert_eq!(
            live.registry_generation(),
            old.registry_generation(),
            "{name}: a config-only reload keeps the generation"
        );
        let scope = old
            .evidence_scope(
                &structured_output_request(&["name"]),
                &structured_output_request(&["name"]),
                &openai_target(&old),
                &UntranslatedCapabilities::default(),
            )
            .expect("the outgoing config admits evidence");
        let resp = clean_response(assistant_text(r#"{"name":"ok"}"#), None);
        let mut events = Vec::new();

        // Act
        live.observe_response_evidence(
            scope,
            &resp,
            EvidencePolicy {
                admit_suspect: true,
            },
            &mut events,
        );

        // Assert
        assert_eq!(events.len(), want, "{name}: events");
        assert_eq!(
            live.learned_capabilities.snapshot().len(),
            want,
            "{name}: resident entries"
        );
        assert_eq!(
            live.metrics.verified_working_total(),
            want as u64,
            "{name}: counter"
        );
    }
}

// --- field namespace ---------------------------------------------------

/// A suspected-absence observation keyed in the envelope-field namespace is
/// refused at admission, however often it is corroborated: no ride-out, no
/// counter, nothing resident. The paired catalog observation on the same scope
/// acts once corroborated.
#[test]
fn a_field_namespace_suspect_absence_is_refused_and_a_catalog_one_is_admitted() {
    // The observation carries a `&'static str` key, as detector output does.
    let field_key: &'static str = String::leak(
        crate::field_capability::field_capability_key("thinking").expect("a qualified path"),
    );
    // (name, capability key, acting events, resident keys); each admitted
    // read rides out, the pending first one included.
    let rows: [(&str, &'static str, usize, &[&str]); 2] = [
        ("field-namespace key", field_key, 0, &[]),
        ("catalog key (control)", WEB_SEARCH, 1, &[WEB_SEARCH]),
    ];
    for (name, capability_key, want_events, want_resident) in rows {
        // Arrange
        let router = router_with(OPENAI_P1, NoopProvider::new());
        let target = openai_target(&router);
        let scope = router
            .evidence_scope(
                &forced_search_request(),
                &forced_search_request(),
                &target,
                &UntranslatedCapabilities::default(),
            )
            .expect("an own-credential lane with the subsystem on yields a scope");
        let lane = scope
            .learned_key(WEB_SEARCH)
            .expect("the served target has a web_search lane")
            .to_string();
        let obs = CapabilityObservation {
            capability_key,
            evidence_class: SEARCH_ABSENT_FORCED,
            direction: ObservationDirection::SuspectAbsence,
            tier: SignalTier::Inferred,
        };
        let now = Instant::now();
        let mut events = Vec::new();

        // Act: two observations, since an inferred suspect acts only once
        // corroborated.
        router.admit_observation(&obs, &lane, &scope, &mut events, now);
        router.admit_observation(&obs, &lane, &scope, &mut events, now);

        // Assert
        assert_eq!(events.len(), 2 * want_events, "{name}: events");
        assert_eq!(
            router.metrics.f3_suspect_total(),
            want_events as u64,
            "{name}: suspect counter"
        );
        let resident: Vec<String> = router
            .learned_capabilities
            .snapshot()
            .into_iter()
            .map(|e| e.feature_key)
            .collect();
        assert_eq!(resident, want_resident, "{name}: resident keys");
    }
}
