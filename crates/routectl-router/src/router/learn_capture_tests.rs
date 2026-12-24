//! End-to-end coverage for the learn-event capture point
//! (`observe_for_learning`): the full eligibility gate, per-request
//! dedupe, registry wiring, structured WARN, and the
//! `DispatchMeta.learned_capabilities` ride-along -- driven through the
//! REAL dispatch error arms (complete + stream), so the classifier,
//! matcher, guardrail, and registry all participate.

use super::*;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::stream::BoxStream;
use routectl_core::ToolDef;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use routectl_core::failure_class::FailureClass;
use routectl_core::{ChatChunk, ChatResponse, Provider, Result};
use routectl_testkit::{CapturedEvent, capture_events, with_capture};
use serde_json::json;

use crate::config::Config;
use crate::resolved::ResolvedModel;
use crate::router::RouterOptions;

/// A provider whose complete/stream always fail with a fixed upstream
/// status plus optional type/code, so a test drives a precise
/// classifier outcome (a self-identifying token or an inferred body).
/// Counts calls so a test can prove a same-provider retry did fire.
struct CapabilityRejectingProvider {
    id: &'static str,
    status: u16,
    body: String,
    upstream_type: Option<String>,
    upstream_code: Option<String>,
    calls: AtomicUsize,
}

impl CapabilityRejectingProvider {
    fn err(&self) -> Error {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Error::upstream_full(
            self.id,
            self.status,
            self.body.clone(),
            None,
            self.upstream_type.clone(),
            self.upstream_code.clone(),
        )
    }
}

#[async_trait::async_trait]
impl Provider for CapabilityRejectingProvider {
    fn id(&self) -> &str {
        self.id
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response(self.id, "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(self.err())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(self.err())
    }
}

/// Self-identifying openai-compat rejection: a 400 whose `error.code`
/// is `unsupported_parameter` (the classifier lifts it to
/// `FeatureUnsupported`) and whose `/error/param` names the real
/// capability `computer_use` -- the field the shared resolver reads.
fn self_identifying_provider() -> Arc<CapabilityRejectingProvider> {
    Arc::new(CapabilityRejectingProvider {
            id: "p1",
            status: 400,
            body: r#"{"error":{"type":"invalid_request_error","code":"unsupported_parameter","param":"computer_use","message":"Unsupported parameter."}}"#.into(),
            upstream_type: Some("invalid_request_error".into()),
            upstream_code: Some("unsupported_parameter".into()),
            calls: AtomicUsize::new(0),
        })
}

/// A self-identifying openai-compat 400 whose `/error/param` resolves to
/// `computer_use` once the resolver trims it, but whose RAW field is an
/// oversized, control-char-laden blob (`computer_use` followed by 80
/// newlines). Models a buggy or adversarial upstream: the closed-set
/// resolver still attributes the capability, yet the raw param must never
/// reach the operator log verbatim.
fn oversized_param_provider() -> Arc<CapabilityRejectingProvider> {
    let param = format!("computer_use{}", "\n".repeat(80));
    let body = json!({
        "error": {
            "type": "invalid_request_error",
            "code": "unsupported_parameter",
            "param": param,
            "message": "Unsupported parameter."
        }
    })
    .to_string();
    Arc::new(CapabilityRejectingProvider {
        id: "p1",
        status: 400,
        body,
        upstream_type: Some("invalid_request_error".into()),
        upstream_code: Some("unsupported_parameter".into()),
        calls: AtomicUsize::new(0),
    })
}

/// A self-identifying openai-compat 400 whose `error.code` lifts to
/// `FeatureUnsupported` but whose body carries NO `/error/param`: the
/// resolver can attribute no capability, so nothing is learned.
fn paramless_unsupported_provider() -> Arc<CapabilityRejectingProvider> {
    Arc::new(CapabilityRejectingProvider {
        id: "p1",
        status: 400,
        body: "{}".into(),
        upstream_type: Some("invalid_request_error".into()),
        upstream_code: Some("unsupported_parameter".into()),
        calls: AtomicUsize::new(0),
    })
}

/// A self-identifying openai-compat 400 whose `/error/param` canonicalizes
/// to the well-known tool-type key `web_search` -- but the triggering
/// request carries NO web_search tool. Models a misbehaving or compromised
/// upstream naming an off-request capability.
fn poisoned_param_provider() -> Arc<CapabilityRejectingProvider> {
    Arc::new(CapabilityRejectingProvider {
            id: "p1",
            status: 400,
            body: r#"{"error":{"type":"invalid_request_error","code":"unsupported_parameter","param":"web_search_20250305","message":"Unsupported parameter."}}"#.into(),
            upstream_type: Some("invalid_request_error".into()),
            upstream_code: Some("unsupported_parameter".into()),
            calls: AtomicUsize::new(0),
        })
}

/// An anthropic-api 400 carrying the verbatim prefill-unsupported phrase
/// in free-text `error.message` -- a generic BadRequest the resolver's
/// inferred arm maps to `prefill`.
fn prefill_inferred_provider() -> Arc<CapabilityRejectingProvider> {
    Arc::new(CapabilityRejectingProvider {
            id: "p1",
            status: 400,
            body: r#"{"type":"error","error":{"type":"invalid_request_error","message":"Prefilling assistant messages is not supported for this model."}}"#.into(),
            upstream_type: Some("invalid_request_error".into()),
            upstream_code: None,
            calls: AtomicUsize::new(0),
        })
}

fn router_with(toml_text: &str, provider: Arc<dyn Provider>) -> Router {
    let config: Config = toml::from_str(toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    models.insert(
        "m1".to_string(),
        Arc::new(ResolvedModel::new("m1", "p1", provider, "wire-model")),
    );
    router.install_resolved_models(models);
    router
}

/// A minimal openai-compat provider config (capability subsystem left
/// at its default: enabled).
const OPENAI_P1: &str = r#"
[providers.p1]
format = "openai-chat"
base_url = "https://example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;

/// A minimal anthropic-api provider config (capability subsystem left at
/// its default: enabled). Serves the inferred-arm dormancy test.
const ANTHROPIC_P1: &str = r#"
[providers.p1]
format = "anthropic-messages"
base_url = "https://api.anthropic.com"
credential = "env://ANTHROPIC_API_KEY"
auth = "x-api-key"
"#;

fn req_with_tool(tool_type: &str) -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        tools: Some(vec![ToolDef::Other(json!({ "type": tool_type }))]),
        ..Default::default()
    }
}

/// A request that grounds the ONE closed-table field key (via the
/// `reasoning.exclude` carrier) and carries no tool, no `provider_extras`,
/// and no `response_format` -- so the catalog-only vocabulary is empty
/// while the field-widened vocabulary is not.
fn req_grounding_a_field_key_only() -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        reasoning: Some(routectl_core::ReasoningConfig {
            effort: None,
            max_tokens: None,
            exclude: Some(true),
            enabled: Some(true),
        }),
        ..Default::default()
    }
}

fn learn_warns(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| e.message == "learned-capability negative observed")
        .collect()
}

#[tokio::test]
async fn eligible_self_identifying_records_warns_and_populates_meta() {
    // Arrange: a self-identifying 400 whose capability token is also
    // the request's derived feature -> the guardrail admits it.
    let router = router_with(OPENAI_P1, self_identifying_provider());

    // Act
    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    // Assert: the request still fails (learning never changes the
    // per-request outcome), but the meta ride-along carries the event.
    assert!(dispatched.result.is_err());
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    let ev = &dispatched.meta.learned_capabilities[0];
    assert_eq!(ev.state_key, WIRE_LANE);
    assert_eq!(ev.capability_key, "computer_use");
    assert_eq!(ev.provider_kind, "openai-compat");
    assert_eq!(ev.signal_tier, SignalTier::SelfIdentifying);
    assert_eq!(ev.observations, 1);
    assert_eq!(ev.upstream_status, 400);
    assert!(!ev.remapped);
    assert_eq!(ev.request_features, vec!["computer_use".to_string()]);

    // The structured WARN carries only the safe fields.
    let warns = learn_warns(&events);
    assert_eq!(warns.len(), 1);
    let warn = warns[0];
    assert_eq!(warn.field("event"), Some("learn"));
    assert_eq!(warn.field("state_key"), Some("m1"));
    assert_eq!(warn.field("capability_key"), Some("computer_use"));
    assert_eq!(warn.field("provider_kind"), Some("openai-compat"));
    assert_eq!(warn.field("upstream_status"), Some("400"));
    assert_eq!(warn.field("upstream_code"), Some("unsupported_parameter"));
    assert_eq!(warn.field("upstream_param"), Some("computer_use"));
    assert_eq!(warn.field("signal_tier"), Some("self-identifying"));
    assert_eq!(warn.field("observations"), Some("1"));
    assert_eq!(warn.field("acting"), Some("true"));
    assert_eq!(warn.field("body"), None, "no body/message/prompt fields");
    assert_eq!(warn.field("message"), None);

    // The registry now holds an acting negative for the target.
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "computer_use",
            "openai-compat",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::RouteAway {
            signal: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
        },
    );
}

#[tokio::test]
async fn oversized_upstream_param_is_dropped_from_the_learn_warn() {
    // Arrange: a self-identifying 400 whose raw `/error/param` is oversized
    // and control-char-laden but trims to the canonical `computer_use` key.
    let router = router_with(OPENAI_P1, oversized_param_provider());

    // Act
    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    // Assert: the capability is still learned (the resolver trims the raw
    // field to a closed-set key), so the safe fields log unchanged.
    assert!(dispatched.result.is_err());
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    assert_eq!(
        dispatched.meta.learned_capabilities[0].capability_key,
        "computer_use"
    );
    let warns = learn_warns(&events);
    assert_eq!(warns.len(), 1);
    let warn = warns[0];
    assert_eq!(warn.field("capability_key"), Some("computer_use"));
    assert_eq!(warn.field("upstream_code"), Some("unsupported_parameter"));
    // The unbounded, control-char-laden raw param is dropped entirely --
    // the field is absent, not blank, so no injected text reaches the log.
    assert_eq!(warn.field("upstream_param"), None);
}

#[tokio::test]
async fn eligible_self_identifying_captures_on_the_stream_arm_too() {
    // The stream error arm is wired identically to the complete arm.
    let router = router_with(OPENAI_P1, self_identifying_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.stream_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    assert_eq!(learn_warns(&events).len(), 1);
}

#[tokio::test]
async fn a_raised_retry_cap_never_resends_a_learned_rejection() {
    // Arrange: an operator overlay raises the feature-unsupported retry
    // cap. A native 400 is scoped past its own target, so the cap only
    // narrows and the request records one observation from one dispatch.
    let toml = r#"
[retry]
max_attempts = 3

[retry.classes]
feature-unsupported = 2

[providers.p1]
format = "openai-chat"
base_url = "https://example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;
    let provider = self_identifying_provider();
    let router = router_with(toml, provider.clone());

    // Act
    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    // Assert
    assert!(dispatched.result.is_err());
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "a raised retry cap does not resend a request-rejecting 400",
    );
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    assert_eq!(dispatched.meta.learned_capabilities[0].observations, 1);
    assert_eq!(learn_warns(&events).len(), 1);
}

#[tokio::test]
async fn kill_switch_off_skips_the_learn_path() {
    let toml = r#"
[capability]
enabled = false

[providers.p1]
format = "openai-chat"
base_url = "https://example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;
    let router = router_with(toml, self_identifying_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
    assert!(router.learned_capabilities.is_empty());
}

/// The suppression WARN a masked-cell rejection emits.
const MASK_SUPPRESSION_MSG: &str =
    "force_supported override contradicted: masked capability still rejected upstream";

fn suppression_warns(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| e.message == MASK_SUPPRESSION_MSG)
        .collect()
}

#[tokio::test]
async fn masked_reject_emits_suppression_warn_and_counter_and_skips_learn() {
    // A force_supported override masks `computer_use` on m1: the
    // mask lets the target dispatch (act side short-circuits to Allow),
    // upstream still rejects it, and the learn side suppresses the observe
    // -- one suppression WARN + one counter, no learned negative, no learn
    // event.
    let toml = format!(
        "{OPENAI_P1}\n\
             [capability.overrides.\"p1:m1\"]\n\
             force_supported = [\"computer_use\"]\n"
    );
    let router = router_with(&toml, self_identifying_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    // The request still fails; nothing was learned and the ordinary learn
    // WARN / meta event never fired.
    assert!(dispatched.result.is_err());
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
    assert!(
        router.learned_capabilities.is_empty(),
        "a masked cell must never create a learned negative",
    );

    // Exactly one suppression WARN, carrying only the safe fields.
    let supp = suppression_warns(&events);
    assert_eq!(supp.len(), 1);
    assert_eq!(supp[0].field("event"), Some("suppression"));
    assert_eq!(supp[0].field("state_key"), Some("m1"));
    assert_eq!(supp[0].field("capability_key"), Some("computer_use"));
    assert_eq!(supp[0].field("body"), None, "no body/message/prompt fields");
    assert_eq!(supp[0].field("message"), None);

    // ...and exactly one dedicated counter increment.
    assert_eq!(router.metrics.mask_suppressed_total(), 1);
}

#[tokio::test]
async fn masked_cell_rejection_does_not_refresh_resident_entry() {
    // With an ALREADY-resident learned negative, a masked-cell rejection
    // must neither refresh (expires_at) nor increment (observations) the
    // entry -- its wall-clock decay continues on the original clock.
    let toml = format!(
        "{OPENAI_P1}\n\
             [capability.overrides.\"p1:m1\"]\n\
             force_supported = [\"computer_use\"]\n"
    );
    let router = router_with(&toml, self_identifying_provider());

    // Plant a resident acting negative at a fixed instant.
    let t0 = Instant::now();
    router.learned_capabilities.observe(
        crate::learned_capability::LearnKey {
            state_key: WIRE_LANE,
            feature_key_raw: "computer_use",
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
    let before = router.learned_capabilities.snapshot();
    assert_eq!(before.len(), 1);

    let (dispatched, _events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    // No learn event, and the resident entry is untouched: neither
    // incremented nor refreshed by the masked rejection.
    assert!(dispatched.meta.learned_capabilities.is_empty());
    let after = router.learned_capabilities.snapshot();
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].observations, before[0].observations,
        "masked rejection must not increment observations",
    );
    assert_eq!(
        after[0].expires_at, before[0].expires_at,
        "masked rejection must not refresh the decay clock",
    );
    assert_eq!(router.metrics.mask_suppressed_total(), 1);
}

#[tokio::test]
async fn non_request_fault_status_is_never_learned() {
    // A 500 is ServerError, not a 400/422 request fault: the status
    // gate rejects it before the matcher ever runs.
    let provider = Arc::new(CapabilityRejectingProvider {
        id: "p1",
        status: 500,
        body: "{}".into(),
        upstream_type: None,
        upstream_code: None,
        calls: AtomicUsize::new(0),
    });
    let router = router_with(OPENAI_P1, provider);

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
}

#[tokio::test]
async fn unresolvable_openai_rejection_is_not_learned() {
    // A self-identifying 400 whose body carries NO `/error/param`: the
    // resolver can attribute no canonical capability, so nothing is
    // learned. (The old cross-namespace gate is gone; the resolver's
    // no-learn-on-unresolvable is the replacement guardrail.)
    let router = router_with(OPENAI_P1, paramless_unsupported_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
}

#[tokio::test]
async fn off_request_param_is_not_learned() {
    // Poisoning guard: the upstream names `web_search` in `/error/param`
    // (the resolver canonicalizes the dated variant to the well-known
    // key), but the triggering request carried only `computer_use` -- so
    // `web_search` is NOT in the request's derived feature set. The
    // capture membership gate blocks the learn: a misbehaving upstream
    // cannot teach a capability the request never sent, and no registry
    // entry is planted.
    let router = router_with(OPENAI_P1, poisoned_param_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(
        dispatched.meta.learned_capabilities.is_empty(),
        "an off-request param must never produce a learn event",
    );
    assert!(learn_warns(&events).is_empty());
    assert!(
        router.learned_capabilities.is_empty(),
        "an off-request param must never create a registry entry",
    );
}

#[tokio::test]
async fn inferred_prefill_is_dormant_and_not_learned() {
    // The inferred arm resolves the anthropic prefill phrase to `prefill`,
    // but `derive_feature_keys` never produces that key, so a request's
    // derived feature set can never contain it. The capture membership
    // gate blocks the learn end-to-end: the inferred table ships dormant
    // until an act-side derivation for `prefill` exists.
    let router = router_with(ANTHROPIC_P1, prefill_inferred_provider());

    // A prefill request carries no built-in tool / output_config, so its
    // derived feature set is empty.
    let req = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        ..Default::default()
    };

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req, RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(
        dispatched.meta.learned_capabilities.is_empty(),
        "inferred prefill is dormant: nothing derives it act-side, so it must not learn",
    );
    assert!(learn_warns(&events).is_empty());
    assert!(router.learned_capabilities.is_empty());
}

/// The committed first-party 400 refusing a `computer_20250124` tool.
fn anthropic_tool_type_provider() -> Arc<CapabilityRejectingProvider> {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/rejections/anthropic-api/tool-type-computer-unsupported-messages.json"
    ))
    .expect("valid tool-type fixture");
    Arc::new(CapabilityRejectingProvider {
        id: "p1",
        status: 400,
        body: fixture["body"].as_str().expect("fixture body").into(),
        upstream_type: fixture["lifted_type"].as_str().map(str::to_string),
        upstream_code: None,
        calls: AtomicUsize::new(0),
    })
}

#[tokio::test]
async fn anthropic_refused_tool_type_is_learned_when_the_request_carries_it() {
    let router = router_with(ANTHROPIC_P1, anthropic_tool_type_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_20250124"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    let ev = &dispatched.meta.learned_capabilities[0];
    assert_eq!(ev.capability_key, "computer_use");
    assert_eq!(ev.provider_kind, "anthropic-api");
    assert_eq!(ev.signal_tier, SignalTier::SelfIdentifying);
    assert_eq!(ev.phase, FailurePhase::F1);
    assert_eq!(learn_warns(&events).len(), 1);
    assert!(!router.learned_capabilities.is_empty());
}

#[tokio::test]
async fn anthropic_refused_tool_type_absent_from_the_request_is_not_learned() {
    // The rejection names `computer_use`, but the request carried a
    // different tool: the membership gate refuses a capability that was not
    // in flight.
    let router = router_with(ANTHROPIC_P1, anthropic_tool_type_provider());

    let (dispatched, events) = Box::pin(with_capture(router.complete_with_options(
        req_with_tool("web_search_20250305"),
        RouterOptions::default(),
    )))
    .await;

    assert!(dispatched.result.is_err());
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
    assert!(router.learned_capabilities.is_empty());
}

/// A provider whose `complete` always succeeds with a minimal response,
/// so a re-probe dispatched to it settles as a success.
struct SuccessProvider {
    id: &'static str,
}

#[async_trait::async_trait]
impl Provider for SuccessProvider {
    fn id(&self) -> &str {
        self.id
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response(self.id, "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        Ok(ChatResponse {
            model: req.model,
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream(self.id, 500, "unused"))
    }
}

/// A generic 400 that names NO capability (openai-compat has no inferred
/// matcher), so the matcher yields `None` and a re-probe against it settles
/// as an OtherError rather than a same-capability rejection.
fn other_error_provider() -> Arc<CapabilityRejectingProvider> {
    Arc::new(CapabilityRejectingProvider {
        id: "p1",
        status: 400,
        body: "{}".into(),
        upstream_type: None,
        upstream_code: None,
        calls: AtomicUsize::new(0),
    })
}

/// Seed an already-expired, still-acting self-identifying negative so the
/// next dispatch's filter claims the single re-probe slot. A past
/// `expires_at` (rather than a zero decay) keeps the registry's real decay
/// intact, so a same-capability settle can be observed backing off.
fn seed_expired_negative(router: &Router, state_key: &str, feature: &str) {
    let past = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("test clock is well past boot");
    router
        .learned_capabilities
        .import_entries(vec![crate::learned_capability::ExportedEntry {
            provider_kind: router.provider_kind_for_state_key(state_key).to_string(),
            state_key: state_key.into(),
            feature_key: feature.into(),
            verdict: crate::learned_capability::EntryVerdict::Negative,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: past,
            last_seen: past,
            expires_at: past,
            evidence_class: None,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
        }]);
}

#[tokio::test]
async fn probe_success_clears_the_learned_negative() {
    // Arrange: an expired negative for the very feature the request asks
    // for; the target's provider then succeeds on the admitted re-probe.
    let router = router_with(OPENAI_P1, Arc::new(SuccessProvider { id: "p1" }));
    seed_expired_negative(&router, WIRE_LANE, "computer_use");

    // Act
    let dispatched = router
        .complete_with_options(req_with_tool("computer_use"), RouterOptions::default())
        .await;

    // Assert: the probe was admitted, the 2xx cleared the entry, and a
    // subsequent lookup now allows the target.
    assert!(dispatched.result.is_ok());
    assert_eq!(router.metrics.probe_attempts_total(), 1);
    assert!(router.learned_capabilities.is_empty());
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "computer_use",
            "openai-compat",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::Allow,
    );
}

#[tokio::test]
async fn probe_same_capability_rejection_refreshes_with_backoff() {
    // Arrange: an expired negative; the probe target re-rejects the SAME
    // capability (self-identifying 400).
    let router = router_with(OPENAI_P1, self_identifying_provider());
    seed_expired_negative(&router, WIRE_LANE, "computer_use");
    let before = router.learned_capabilities.snapshot()[0].expires_at;

    // Act
    let dispatched = router
        .complete_with_options(req_with_tool("computer_use"), RouterOptions::default())
        .await;

    // Assert: the request still fails (a probe is a real user request),
    // the probe failure was counted, and the entry re-acts on a fresh,
    // later window with a bumped observation -- in_flight released.
    assert!(dispatched.result.is_err());
    assert_eq!(router.metrics.probe_attempts_total(), 1);
    assert_eq!(router.metrics.probe_failures_total(), 1);
    // A probe re-rejection settles the probe and is not learned afresh: the
    // one event is the refused re-probe, so a restart keeps the backoff.
    let events: Vec<_> = dispatched
        .meta
        .learned_capabilities
        .iter()
        .map(|e| (e.evidence_class, e.observations))
        .collect();
    assert_eq!(
        events,
        [(Some(routectl_core::capability::RECHECK_REFUSED), 2)]
    );

    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].observations, 2);
    assert!(
        snap[0].expires_at > before,
        "same-capability rejection must push expiry into the future with backoff",
    );
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "computer_use",
            "openai-compat",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::RouteAway {
            signal: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
        },
        "the refreshed negative is non-expired and in_flight released -> route away",
    );
}

#[tokio::test]
async fn probe_other_error_releases_slot_and_re_probes_next_request() {
    // Arrange: an expired negative; the probe target fails with an error
    // that is NOT the same-capability rejection.
    let router = router_with(OPENAI_P1, other_error_provider());
    seed_expired_negative(&router, WIRE_LANE, "computer_use");

    // Act
    let dispatched = router
        .complete_with_options(req_with_tool("computer_use"), RouterOptions::default())
        .await;

    // Assert: the probe was admitted but a transient must NOT clear a valid
    // negative or count as a same-capability failure. The entry survives
    // unchanged and expired, so the NEXT request re-probes -- the
    // repeat-re-probe property broken before this wiring.
    assert!(dispatched.result.is_err());
    assert_eq!(router.metrics.probe_attempts_total(), 1);
    assert_eq!(router.metrics.probe_failures_total(), 0);
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(
        snap[0].observations, 1,
        "OtherError leaves observations untouched"
    );
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "computer_use",
            "openai-compat",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::ProbeAdmitted,
        "in_flight released + still expired -> the next request admits a NEW probe",
    );
}

#[tokio::test]
async fn stream_probe_same_capability_rejection_settles_on_the_stream_arm() {
    // The stream loop wires the settle guard identically to the complete
    // loop: a pre-first-chunk same-capability rejection settles the probe.
    let router = router_with(OPENAI_P1, self_identifying_provider());
    seed_expired_negative(&router, WIRE_LANE, "computer_use");
    let before = router.learned_capabilities.snapshot()[0].expires_at;

    let dispatched = router
        .stream_with_options(req_with_tool("computer_use"), RouterOptions::default())
        .await;

    assert!(dispatched.result.is_err());
    assert_eq!(router.metrics.probe_attempts_total(), 1);
    assert_eq!(router.metrics.probe_failures_total(), 1);
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].observations, 2);
    assert!(
        snap[0].expires_at > before,
        "same-capability rejection must push expiry into the future with backoff",
    );
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "computer_use",
            "openai-compat",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::RouteAway {
            signal: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
        },
    );
}

#[tokio::test]
async fn count_tokens_releases_admitted_probe_without_latching() {
    // A probe admitted while filtering a count_tokens request is released
    // (OtherError): the token-count path is not a messages-capability test,
    // so the entry must not latch in_flight.
    let router = router_with(OPENAI_P1, self_identifying_provider());
    seed_expired_negative(&router, WIRE_LANE, "computer_use");

    // openai-compat cannot count_tokens, so the walk terminates without
    // touching the provider -- but the filter still admitted the probe.
    let result = router.count_tokens(req_with_tool("computer_use")).await;

    assert!(matches!(result, Err(Error::NotImplemented(..))));
    assert_eq!(router.metrics.probe_attempts_total(), 1);
    assert_eq!(router.metrics.probe_failures_total(), 0);
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "computer_use",
            "openai-compat",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::ProbeAdmitted,
        "in_flight released -> the next request re-probes rather than latching",
    );
}

/// A minimal native-Bedrock provider config. The resolved model is
/// installed directly (no factory build), so no AWS credential resolution
/// happens; only `kind_str()` -> "bedrock" is exercised on the dispatch
/// target.
#[cfg(feature = "bedrock")]
const BEDROCK_P1: &str = r#"
[providers.p1]
format = "bedrock-invoke"
cloud = { name = "aws", region = "us-east-1" }
credential = "aws://chain"
auth = "aws-sigv4"
"#;

#[cfg(feature = "bedrock")]
fn bedrock_400_provider(
    body: &str,
    upstream_type: Option<&str>,
) -> Arc<CapabilityRejectingProvider> {
    Arc::new(CapabilityRejectingProvider {
        id: "p1",
        status: 400,
        body: body.into(),
        upstream_type: upstream_type.map(str::to_string),
        upstream_code: None,
        calls: AtomicUsize::new(0),
    })
}

#[cfg(feature = "bedrock")]
fn bedrock_unmatched_warns(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| e.message == "bedrock validation rejection matched no capability template")
        .collect()
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn unmatched_bedrock_validation_warns_and_counts_once() {
    // A flat AWS ValidationException the shipped-empty template table cannot
    // match: the drift signal fires exactly once (WARN + counter), carrying
    // only the token-free safe fields, and nothing is learned.
    // The REAL native-lane shape: the namespaced wire form rides in the body
    // byte-exact, and the lift lands the stripped `ValidationException` on
    // `upstream_type` -- exactly what the bedrock lane's error mapper produces for a
    // Bedrock 400. The drift predicate reads the lifted token, so this proves
    // the signal fires on production input, not a synthetic unnamespaced body.
    let body = r#"{"__type":"com.amazon.coral.validate#ValidationException","message":"The parameter response_schema is not supported for this model."}"#;
    let router = router_with(
        BEDROCK_P1,
        bedrock_400_provider(body, Some("ValidationException")),
    );

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());

    let drift = bedrock_unmatched_warns(&events);
    assert_eq!(drift.len(), 1);
    assert_eq!(
        drift[0].field("event"),
        Some("bedrock_validation_unmatched")
    );
    assert_eq!(drift[0].field("state_key"), Some("m1"));
    assert_eq!(drift[0].field("provider_kind"), Some("bedrock"));
    assert_eq!(
        drift[0].field("body"),
        None,
        "no body/message/prompt fields"
    );
    assert_eq!(drift[0].field("message"), None);
    assert_eq!(router.metrics.bedrock_validation_unmatched_total(), 1);
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn non_validation_bedrock_400_does_not_warn_or_count() {
    // A bedrock 400 that is NOT a ValidationException (a nested envelope with
    // no lifted validation type): the matcher still yields None, but the drift
    // predicate is false, so no WARN and no counter bump.
    let body = r#"{"error":{"type":"invalid_request_error","message":"nested"}}"#;
    let router = router_with(BEDROCK_P1, bedrock_400_provider(body, None));

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(bedrock_unmatched_warns(&events).is_empty());
    assert_eq!(router.metrics.bedrock_validation_unmatched_total(), 0);
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn non_bedrock_match_leaves_bedrock_unmatched_counter_untouched() {
    // A successful openai-compat match learns computer_use; the bedrock drift
    // counter stays zero -- the drift signal is bedrock-only and fires only
    // on the matcher's None branch.
    let router = router_with(OPENAI_P1, self_identifying_provider());

    let (dispatched, _events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("computer_use"), RouterOptions::default()),
    ))
    .await;

    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    assert_eq!(router.metrics.bedrock_validation_unmatched_total(), 0);
}

// --- F2 feature-naming mint gates ---

/// The F2 mint-eligibility predicate is self-identifying-tier AND a
/// deterministic request-fault class. Both sides pinned directly: an inferred
/// tier never mints (no inferred F2 ever), and a transient / server-side class
/// -- anything a config class-override could derive from a non-feature fault
/// -- never mints even at self-identifying tier.
#[test]
fn f2_evidence_mintable_predicate_accepts_and_rejects() {
    // Accept: self-identifying evidence of a deterministic request fault.
    assert!(f2_evidence_is_mintable(
        SignalTier::SelfIdentifying,
        &FailureClass::BadRequest
    ));
    assert!(f2_evidence_is_mintable(
        SignalTier::SelfIdentifying,
        &FailureClass::FeatureUnsupported {
            capability: "web_search".to_string(),
        }
    ));

    // Reject: an inferred tier never mints an F2 regardless of class.
    assert!(!f2_evidence_is_mintable(
        SignalTier::Inferred,
        &FailureClass::BadRequest
    ));

    // Reject: a transient / server-side class never mints, even at
    // self-identifying tier (a remapped transient must not plant an F2).
    for class in [
        FailureClass::RateLimited,
        FailureClass::Auth,
        FailureClass::ContentPolicy,
        FailureClass::ContextWindow,
        FailureClass::ServerError,
        FailureClass::NetworkError,
        FailureClass::Overloaded,
        FailureClass::Timeout,
        FailureClass::Unknown,
    ] {
        assert!(
            !f2_evidence_is_mintable(SignalTier::SelfIdentifying, &class),
            "class {class:?} must not be F2-mintable"
        );
    }
}

/// The deterministic-class predicate accepts exactly the two request-fault
/// classes and rejects everything else.
#[test]
fn f2_deterministic_class_predicate_accepts_only_request_faults() {
    assert!(f2_class_is_deterministic(&FailureClass::BadRequest));
    assert!(f2_class_is_deterministic(
        &FailureClass::FeatureUnsupported {
            capability: "x".to_string(),
        }
    ));
    for class in [
        FailureClass::RateLimited,
        FailureClass::Auth,
        FailureClass::ContentPolicy,
        FailureClass::ContextWindow,
        FailureClass::ServerError,
        FailureClass::NetworkError,
        FailureClass::Overloaded,
        FailureClass::Timeout,
        FailureClass::Unknown,
    ] {
        assert!(
            !f2_class_is_deterministic(&class),
            "class {class:?} must be rejected"
        );
    }
}

/// A minimal anthropic-api dispatch target for driving the mint pipeline
/// directly with a provisional F2 resolution -- `expand_chain_to_targets`
/// stamps `provider_kind = "anthropic-api"` from the config, which carries
/// the (empty) feature-naming table.
fn anthropic_target(router: &Router) -> DispatchTarget {
    let p: Arc<dyn Provider> = Arc::new(SuccessProvider { id: "p1" });
    let model = ResolvedModel::new("m1", "p1", p, "claude-x");
    router
        .expand_chain_to_targets(vec![Arc::new(model)], None)
        .pop()
        .expect("one target for a non-seat model")
}

/// The learned lane an [`anthropic_target`] keys its catalog facts on.
const M1_LANE: &str = "p1#claude-x";

/// The learned lane the `m1` model [`router_with`] installs keys on, which
/// every test dispatching through the router learns under.
const WIRE_LANE: &str = "p1#wire-model";

/// A generic 400 upstream error for driving the mint pipeline (the resolution
/// is supplied provisionally, so the body is never parsed for a capability).
fn generic_400() -> Error {
    Error::upstream_full("p1", 400, "{}".to_string(), None, None, None)
}

#[test]
fn f2_all_gates_pass_mints_a_phase_f2_negative() {
    // A provisional F2 resolution (the production tables ship empty) whose
    // capability the request carried, at self-identifying tier of a
    // deterministic fault, with no same-chain F1: the mint pipeline records a
    // phase-F2 acting negative, rides a phase-F2 event out on meta, bumps the
    // F2-phase counter (not the F1 one), and the learn WARN carries phase=f2.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    let events = capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F2,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });

    assert_eq!(meta.learned_capabilities.len(), 1);
    assert_eq!(meta.learned_capabilities[0].phase, FailurePhase::F2);
    assert_eq!(meta.learned_capabilities[0].capability_key, "web_search");
    assert_eq!(router.metrics.learned_negatives_f2_total(), 1);
    assert_eq!(router.metrics.learned_negatives_f1_total(), 0);

    let warns = learn_warns(&events);
    assert_eq!(warns.len(), 1);
    assert_eq!(warns[0].field("phase"), Some("f2"));
    assert_eq!(warns[0].field("capability_key"), Some("web_search"));

    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            M1_LANE,
            "web_search",
            "anthropic-api",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::RouteAway {
            signal: SignalTier::SelfIdentifying,
            phase: FailurePhase::F2,
        },
    );
}

/// A config key past the log-field cap, carrying printable non-ASCII and a
/// control char -- the shape `sanitize_for_log` must bound and escape.
fn hostile_state_key() -> String {
    format!("m1-{}\u{7}{}", "caf\u{e9}".repeat(60), "k".repeat(60))
}

#[test]
fn learn_warn_renders_the_state_key_through_the_log_sanitizer() {
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let raw_key = hostile_state_key();
    assert!(raw_key.chars().count() > 300);
    let target = DispatchTarget {
        state_key: raw_key.clone(),
        ..anthropic_target(&router)
    };
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    let events = capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F2,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });

    let warns = learn_warns(&events);
    assert_eq!(warns.len(), 1);
    assert_eq!(warns[0].field("upstream_param"), None);
    assert_eq!(
        warns[0].field("state_key"),
        Some(routectl_core::sanitize_for_log(&raw_key).as_str())
    );
}

#[test]
fn commit_emits_its_own_captured_count_despite_a_sibling_observation_during_the_pause() {
    // Arrange -- a mint-eligible F1 rejection, plus a hook that runs a sibling
    // observation on the SAME (state_key, feature, provider) after this
    // commit's own guarded observe has returned but before it builds its
    // emitted event.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();
    let sibling_registry = Arc::clone(&router.learned_capabilities);
    let state_key = target
        .learned_key("web_search")
        .expect("the target has a lane")
        .to_string();
    let generation = router.registry_generation();
    router
        .learned_capabilities
        .set_post_observe_test_hook(Box::new({
            let state_key = state_key.clone();
            move || {
                let _ = sibling_registry.observe_in_generation_with_observations(
                    generation,
                    crate::learned_capability::LearnKey {
                        state_key: &state_key,
                        feature_key_raw: "web_search",
                        provider_kind: "anthropic-api",
                    },
                    crate::learned_capability::NegativeEvidence {
                        tier: SignalTier::SelfIdentifying,
                        phase: FailurePhase::F1,
                        source: EvidenceSource::Live,
                        evidence_class: None,
                    },
                    Instant::now(),
                );
            }
        }));

    // Act
    router.commit_learned_observation(
        (
            "web_search".to_string(),
            SignalTier::SelfIdentifying,
            FailurePhase::F1,
        ),
        &FailureClass::BadRequest,
        &err,
        400,
        None,
        "anthropic-api",
        &target,
        &req,
        &mut dedupe,
        &mut meta,
        &mut guard,
    );

    // Assert -- the emitted event keeps its own captured count, while the
    // resident count reflects the sibling's later bump.
    assert_eq!(meta.learned_capabilities.len(), 1);
    assert_eq!(
        meta.learned_capabilities[0].observations, 1,
        "the emitted event must retain its own captured count"
    );
    let resident = router
        .learned_capabilities
        .snapshot()
        .into_iter()
        .find(|entry| entry.state_key == state_key && entry.feature_key == "web_search")
        .expect("a resident entry after both observations");
    assert_eq!(
        resident.observations, 2,
        "the sibling observation must have bumped the resident count"
    );
}

#[test]
fn a_reserved_refusal_removes_the_dedupe_key_so_a_released_retry_applies() {
    // Arrange -- a prior, unrelated commit leaves a resident row for the
    // target capability, then a purge lease reserves that same key so this
    // request's own observe attempt is refused.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let state_key = target
        .learned_key("web_search")
        .expect("the target has a lane")
        .to_string();

    let mut seed_dedupe = HashSet::new();
    let mut seed_meta = DispatchMeta::for_alias("m1");
    let mut seed_guard = LearnedProbeGuard::inert();
    router.commit_learned_observation(
        (
            "web_search".to_string(),
            SignalTier::SelfIdentifying,
            FailurePhase::F1,
        ),
        &FailureClass::BadRequest,
        &err,
        400,
        None,
        "anthropic-api",
        &target,
        &req,
        &mut seed_dedupe,
        &mut seed_meta,
        &mut seed_guard,
    );
    assert_eq!(
        seed_meta.learned_capabilities.len(),
        1,
        "the seed commit must leave a resident row for the purge to reserve"
    );

    let lease = match router.learned_capabilities.prepare_purge(
        router.registry_generation(),
        &state_key,
        "web_search",
        "anthropic-api",
    ) {
        crate::learned_capability::PurgePreparation::Reserved(lease) => lease,
        other => panic!("expected the resident row to reserve a lease, got {other:?}"),
    };

    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    // Act -- the request's own attempt hits the lease and is refused.
    router.commit_learned_observation(
        (
            "web_search".to_string(),
            SignalTier::SelfIdentifying,
            FailurePhase::F1,
        ),
        &FailureClass::BadRequest,
        &err,
        400,
        None,
        "anthropic-api",
        &target,
        &req,
        &mut dedupe,
        &mut meta,
        &mut guard,
    );

    // Assert -- the refusal emits no event and leaves no dedupe entry behind
    // to block a retry once the lease clears.
    assert!(
        meta.learned_capabilities.is_empty(),
        "a lease-refused observe must emit no event"
    );
    assert!(
        !dedupe.contains(&LearnDedupeKey::Capability {
            learned_key: state_key.clone(),
            feature_key: "web_search".to_string(),
        }),
        "a refused mutation must not leave the dedupe key installed"
    );

    router.learned_capabilities.restore_purge(lease);

    // Act -- the SAME request retries the SAME key against the SAME dedupe
    // set once the lease releases.
    router.commit_learned_observation(
        (
            "web_search".to_string(),
            SignalTier::SelfIdentifying,
            FailurePhase::F1,
        ),
        &FailureClass::BadRequest,
        &err,
        400,
        None,
        "anthropic-api",
        &target,
        &req,
        &mut dedupe,
        &mut meta,
        &mut guard,
    );

    // Assert -- the retry applies and emits its own event.
    assert_eq!(
        meta.learned_capabilities.len(),
        1,
        "the retry must apply and emit its own event once the lease releases"
    );
}

/// Exhaustion control for the same dedupe-on-refusal fix: the incarnation
/// sequence refuses the mutation before any entry is touched, so this
/// refusal must ALSO leave no dedupe entry and no resident row behind.
///
/// A generation-mismatch (`Stale`) control is not exercised here: the
/// commit path reads the current registry generation immediately before
/// calling the guarded observe, so the two can never disagree on this call
/// path outside of a live cross-thread race, which this synchronous test
/// cannot construct deterministically.
#[test]
fn an_exhausted_refusal_removes_the_dedupe_key_and_leaves_no_resident_row() {
    // Arrange
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let state_key = target
        .learned_key("web_search")
        .expect("the target has a lane")
        .to_string();
    router
        .learned_capabilities
        .force_incarnation_ceiling_for_tests();

    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    // Act
    router.commit_learned_observation(
        (
            "web_search".to_string(),
            SignalTier::SelfIdentifying,
            FailurePhase::F1,
        ),
        &FailureClass::BadRequest,
        &err,
        400,
        None,
        "anthropic-api",
        &target,
        &req,
        &mut dedupe,
        &mut meta,
        &mut guard,
    );

    // Assert
    assert!(
        meta.learned_capabilities.is_empty(),
        "an exhausted observe must emit no event"
    );
    assert!(
        !dedupe.contains(&LearnDedupeKey::Capability {
            learned_key: state_key.clone(),
            feature_key: "web_search".to_string(),
        }),
        "an exhausted refusal must not leave the dedupe key installed"
    );
    assert!(
        router.learned_capabilities.snapshot().is_empty(),
        "an exhausted mutation must leave no resident row"
    );
}

#[test]
fn f2_candidate_with_same_chain_f1_is_suppressed_not_minted() {
    // An F1 negative for `web_search` was already minted earlier in this
    // attempt chain (F1Seen is resident in the dedupe set). A later F2
    // candidate for the SAME capability on a DIFFERENT lane is dropped: no
    // observe, no learn WARN, no F2-phase counter -- one deduped suppression
    // WARN carrying only the safe fields, and one suppression counter bump,
    // deduped cross-lane (feature-only) so N demoted lanes surface exactly one.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target_a = anthropic_target(&router);
    let p: Arc<dyn Provider> = Arc::new(SuccessProvider { id: "p1" });
    let target_b = router
        .expand_chain_to_targets(
            vec![Arc::new(ResolvedModel::new("m2", "p1", p, "claude-y"))],
            None,
        )
        .pop()
        .expect("one target");
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    dedupe.insert(LearnDedupeKey::F1Seen {
        feature_key: "web_search".to_string(),
    });
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    let events = capture_events(|| {
        // Two DISTINCT lanes in one chain both reject the same capability: the
        // suppression WARN must fire exactly once (cross-lane dedupe).
        for target in [&target_a, &target_b] {
            router.commit_learned_observation(
                (
                    "web_search".to_string(),
                    SignalTier::SelfIdentifying,
                    FailurePhase::F2,
                ),
                &FailureClass::BadRequest,
                &err,
                400,
                None,
                "anthropic-api",
                target,
                &req,
                &mut dedupe,
                &mut meta,
                &mut guard,
            );
        }
    });

    assert!(
        meta.learned_capabilities.is_empty(),
        "a same-chain-F1 F2 candidate must never mint",
    );
    assert!(learn_warns(&events).is_empty());
    assert!(
        router.learned_capabilities.is_empty(),
        "no registry entry for a suppressed F2 candidate",
    );
    assert_eq!(router.metrics.learned_negatives_f2_total(), 0);

    let supp = suppression_warns_f2(&events);
    assert_eq!(
        supp.len(),
        1,
        "suppression WARN must be deduped to once per request even across lanes",
    );
    assert_eq!(supp[0].field("event"), Some("suppression"));
    assert_eq!(supp[0].field("capability_key"), Some("web_search"));
    assert_eq!(supp[0].field("phase"), Some("f2"));
    assert_eq!(supp[0].field("body"), None, "no body/message/prompt fields");
    assert_eq!(supp[0].field("message"), None);
    assert_eq!(router.metrics.f2_same_chain_suppressed_total(), 1);
}

#[test]
fn f2_inferred_tier_never_mints_through_the_pipeline() {
    // Gate (a) end-to-end: an F2 candidate at inferred tier is dropped by the
    // mint gate -- no observe, no event, no counter.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    let events = capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::Inferred,
                FailurePhase::F2,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });

    assert!(meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
    assert!(router.learned_capabilities.is_empty());
    assert_eq!(router.metrics.learned_negatives_f2_total(), 0);
}

#[test]
fn f2_transient_derived_class_never_mints_through_the_pipeline() {
    // Gate (b) end-to-end: an F2 candidate whose class is a transient (a
    // config class-override could derive it) is dropped by the mint gate.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    let events = capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F2,
            ),
            &FailureClass::RateLimited,
            &err,
            400,
            None,
            "anthropic-api",
            &target,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });

    assert!(meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
    assert!(router.learned_capabilities.is_empty());
    assert_eq!(router.metrics.learned_negatives_f2_total(), 0);
}

#[test]
fn f1_mint_inserts_the_cross_lane_f1_seen_marker() {
    // An F1 negative mint records F1Seen (feature-key only) in the dedupe set,
    // so a later cross-lane F2 candidate for the same capability is caught.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });

    assert_eq!(router.metrics.learned_negatives_f1_total(), 1);
    assert!(
        dedupe.contains(&LearnDedupeKey::F1Seen {
            feature_key: "web_search".to_string(),
        }),
        "an F1 mint must record the cross-lane F1Seen marker",
    );
}

/// Seed an already-expired, still-acting negative of the given phase so the
/// next dispatch would claim the single re-probe slot; used to drive the
/// probe-settle branch of `commit_learned_observation` directly.
fn seed_expired_phase_negative(router: &Router, feature: &str, phase: FailurePhase) {
    let past = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("test clock is well past boot");
    router
        .learned_capabilities
        .import_entries(vec![crate::learned_capability::ExportedEntry {
            provider_kind: router.provider_kind_for_state_key(M1_LANE).to_string(),
            state_key: M1_LANE.into(),
            feature_key: feature.into(),
            verdict: crate::learned_capability::EntryVerdict::Negative,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: past,
            last_seen: past,
            expires_at: past,
            evidence_class: None,
            phase,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
        }]);
}

/// An armed probe guard holding a single admission for `(m1, feature)`, with
/// the re-probe slot of its lapsed negative claimed.
fn armed_guard_for(router: &Router, feature: &str) -> LearnedProbeGuard {
    let registry = &router.learned_capabilities;
    let kind = router.provider_kind_for_state_key(M1_LANE);
    assert_eq!(
        registry.acting_negative_for(M1_LANE, feature, kind, Instant::now()),
        crate::learned_capability::RoutingDecision::ProbeAdmitted,
        "premise: the re-probe is granted",
    );
    let claim = registry
        .held_claim_for_tests(M1_LANE, feature, kind)
        .expect("premise: the slot is claimed");
    LearnedProbeGuard::armed(
        router.learned_capabilities.clone(),
        vec![super::super::runtime_gate::ProbeAdmission {
            state_key: "m1".into(),
            learned_key: M1_LANE.into(),
            feature: feature.into(),
            provider_kind: "anthropic-api",
            admission: router.probe_admission_at(1),
            claim,
        }],
        "complete",
    )
}

#[test]
fn settle_success_emits_one_cleared_event_per_held_probe() {
    // A successful re-probe clears the resident negative in memory AND yields
    // one cleared event per held probe so the caller can ride it out on the
    // dispatch meta -- the only settlement arm that produces a clear.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    seed_expired_phase_negative(&router, "web_search", FailurePhase::F1);
    let mut guard = armed_guard_for(&router, "web_search");

    let cleared = guard.settle_success();

    assert_eq!(cleared.len(), 1, "one cleared event per held probe");
    assert_eq!(cleared[0].state_key, M1_LANE);
    assert_eq!(cleared[0].capability_key, "web_search");
    assert_eq!(cleared[0].provider_kind, "anthropic-api");
}

#[test]
fn same_capability_settle_emits_no_cleared_event() {
    // A same-capability rejection refreshes the entry with backoff and drops it
    // from the held set -- it clears nothing, so it produces no cleared event.
    // A following settle_success then has no held probe left to clear either,
    // pinning that a clear rides ONLY on a genuine success settlement.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    seed_expired_phase_negative(&router, "web_search", FailurePhase::F1);
    let mut guard = armed_guard_for(&router, "web_search");

    let matched = guard.settle_same_capability(M1_LANE, "web_search", "anthropic-api");
    assert_eq!(
        matched,
        super::super::runtime_gate::SameCapabilitySettlement::Applied,
        "the held probe matched the same-capability rejection and applied"
    );

    let cleared = guard.settle_success();
    assert!(
        cleared.is_empty(),
        "a same-capability settle leaves no probe to clear",
    );
}

#[test]
fn probe_settle_of_an_f1_negative_records_f1_seen() {
    // A re-probe that reconfirms a resident F1 negative is F1 evidence for the
    // capability in this attempt chain: the settle path must record F1Seen so a
    // later cross-lane F2 candidate is suppressed, not blind-minted.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    seed_expired_phase_negative(&router, "web_search", FailurePhase::F1);
    let mut guard = armed_guard_for(&router, "web_search");
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");

    capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });

    assert_eq!(
        router.metrics.probe_failures_total(),
        1,
        "the re-probe rejection settled",
    );
    assert!(
        dedupe.contains(&LearnDedupeKey::F1Seen {
            feature_key: "web_search".to_string(),
        }),
        "a reconfirmed-F1 re-probe must record the cross-lane F1Seen marker",
    );
}

/// A refused re-probe whose hold was dropped while it was out books no failure,
/// reports nothing for the ledger and says it settled nothing. Neither it nor
/// the same request's retry teaches the refusal as a new observation. The held
/// re-probe is the control.
#[test]
fn a_refused_reprobe_that_lost_its_hold_is_consumed_without_a_trace() {
    for (is_held, observations, failures, rows, settlement) in [
        (true, 2, 1, 1, "probe_settlement"),
        (false, 1, 0, 0, "probe_settlement_stale"),
    ] {
        // Arrange
        let router = router_with(ANTHROPIC_P1, self_identifying_provider());
        let target = anthropic_target(&router);
        seed_expired_phase_negative(&router, "web_search", FailurePhase::F1);
        let mut guard = armed_guard_for(&router, "web_search");
        if !is_held {
            assert!(router.learned_capabilities.expire_keyed(
                M1_LANE,
                "web_search",
                "anthropic-api",
                Instant::now(),
            ));
        }
        let mut dedupe = HashSet::new();
        let mut meta = DispatchMeta::for_alias("m1");

        // Act: the refusal, then the same refusal of the request's own retry.
        let events = capture_events(|| {
            for _ in 0..2 {
                router.commit_learned_observation(
                    (
                        "web_search".to_string(),
                        SignalTier::SelfIdentifying,
                        FailurePhase::F1,
                    ),
                    &FailureClass::BadRequest,
                    &generic_400(),
                    400,
                    None,
                    "anthropic-api",
                    &target,
                    &req_with_tool("web_search"),
                    &mut dedupe,
                    &mut meta,
                    &mut guard,
                );
            }
        });

        // Assert
        let settlements: Vec<_> = events
            .iter()
            .filter_map(|event| event.field("event"))
            .filter(|event| event.starts_with("probe_settlement"))
            .collect();
        assert_eq!(
            (
                router.learned_capabilities.snapshot()[0].observations,
                router.metrics.probe_failures_total(),
                meta.learned_capabilities.len(),
                settlements,
            ),
            (observations, failures, rows, vec![settlement]),
            "held: {is_held}",
        );
        assert!(learn_warns(&events).is_empty(), "held: {is_held}");
        assert_eq!(router.metrics.learned_negatives_f1_total(), 0);
        assert!(
            dedupe.contains(&LearnDedupeKey::F1Seen {
                feature_key: "web_search".to_string(),
            }),
            "held: {is_held}: a sibling lane's feature-naming rejection stays suppressed",
        );
    }
}

#[test]
fn probe_settle_of_an_f2_negative_does_not_record_f1_seen() {
    // A re-probe that reconfirms a resident F2 negative is NOT F1 evidence:
    // recording F1Seen would wrongly suppress a sibling lane's own F2 mint.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target = anthropic_target(&router);
    seed_expired_phase_negative(&router, "web_search", FailurePhase::F2);
    let mut guard = armed_guard_for(&router, "web_search");
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");

    capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F2,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });

    assert_eq!(router.metrics.probe_failures_total(), 1);
    assert!(
        !dedupe.contains(&LearnDedupeKey::F1Seen {
            feature_key: "web_search".to_string(),
        }),
        "a reconfirmed-F2 re-probe must NOT record an F1Seen marker",
    );
}

#[test]
fn reverse_order_f2_then_f1_both_mint_self_healing() {
    // The reverse ordering is left self-healing: an F2 mint records NO F1Seen,
    // so a later F1 mint for the same capability on another lane proceeds
    // normally -- no deferred-commit state machine blocks it.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target_a = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    // Lane A mints an F2 first.
    capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F2,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target_a,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });
    assert_eq!(router.metrics.learned_negatives_f2_total(), 1);
    assert!(
        !dedupe.contains(&LearnDedupeKey::F1Seen {
            feature_key: "web_search".to_string(),
        }),
        "an F2 mint must not record F1Seen (reverse order self-heals)",
    );

    // Lane B (a distinct state_key) then mints an F1 for the same capability.
    let p: Arc<dyn Provider> = Arc::new(SuccessProvider { id: "p1" });
    let model_b = ResolvedModel::new("m2", "p1", p, "claude-y");
    let target_b = router
        .expand_chain_to_targets(vec![Arc::new(model_b)], None)
        .pop()
        .expect("one target");
    let mut guard_b = LearnedProbeGuard::inert();
    capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target_b,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard_b,
        );
    });

    assert_eq!(
        router.metrics.learned_negatives_f1_total(),
        1,
        "the later F1 on another lane mints normally",
    );
    assert_eq!(meta.learned_capabilities.len(), 2);
}

#[test]
fn pending_inferred_f1_does_not_suppress_a_later_f2() {
    // An inferred F1 is PENDING on its first observation (below the acting
    // threshold), so it must NOT record F1Seen -- otherwise weak, unconfirmed
    // evidence would mask a later self-identifying F2 and the request would
    // learn no acting negative at all. The stronger F2 must mint.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    let target_a = anthropic_target(&router);
    let req = req_with_tool("web_search");
    let err = generic_400();
    let mut dedupe = HashSet::new();
    let mut meta = DispatchMeta::for_alias("m1");
    let mut guard = LearnedProbeGuard::inert();

    // Lane A: an inferred F1 -- pending, not acting.
    capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::Inferred,
                FailurePhase::F1,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target_a,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard,
        );
    });
    assert!(
        !dedupe.contains(&LearnDedupeKey::F1Seen {
            feature_key: "web_search".to_string(),
        }),
        "a pending (non-acting) inferred F1 must not record F1Seen",
    );
    assert!(
        meta.learned_capabilities.is_empty(),
        "an inferred F1 is pending on its first observation, not acting",
    );

    // Lane B: a self-identifying F2 for the same capability -> MINTS.
    let p: Arc<dyn Provider> = Arc::new(SuccessProvider { id: "p1" });
    let target_b = router
        .expand_chain_to_targets(
            vec![Arc::new(ResolvedModel::new("m2", "p1", p, "claude-y"))],
            None,
        )
        .pop()
        .expect("one target");
    let mut guard_b = LearnedProbeGuard::inert();
    capture_events(|| {
        router.commit_learned_observation(
            (
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F2,
            ),
            &FailureClass::BadRequest,
            &err,
            400,
            None,
            "anthropic-api",
            &target_b,
            &req,
            &mut dedupe,
            &mut meta,
            &mut guard_b,
        );
    });

    assert_eq!(
        router.metrics.learned_negatives_f2_total(),
        1,
        "strong self-identifying F2 evidence mints past a weak pending inferred F1",
    );
    assert_eq!(meta.learned_capabilities.len(), 1);
    assert_eq!(meta.learned_capabilities[0].phase, FailurePhase::F2);
}

// --- Feature-naming drift observability ---

fn feature_naming_unmatched_events(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| {
            e.message
                == "deterministic feature-carrying rejection matched no feature-naming template"
        })
        .collect()
}

fn suppression_warns_f2(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| {
            e.message
                == "f2 feature-naming negative suppressed: same-chain f1 already observed for this capability"
        })
        .collect()
}

fn generic_anthropic_400_provider() -> Arc<CapabilityRejectingProvider> {
    Arc::new(CapabilityRejectingProvider {
        id: "p1",
        status: 400,
        body: "{}".into(),
        upstream_type: Some("invalid_request_error".into()),
        upstream_code: None,
        calls: AtomicUsize::new(0),
    })
}

#[tokio::test]
async fn unmatched_feature_naming_logs_at_debug_and_counts_once() {
    // A deterministic anthropic-api 400 on a feature-carrying request that the
    // shipped-empty feature-naming table cannot attribute: the drift signal
    // fires exactly once (DEBUG + counter), carrying only the token-free safe
    // fields, and nothing is learned.
    let router = router_with(ANTHROPIC_P1, generic_anthropic_400_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("web_search"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());

    let drift = feature_naming_unmatched_events(&events);
    assert_eq!(drift.len(), 1);
    assert_eq!(drift[0].level, tracing::Level::DEBUG);
    assert_eq!(drift[0].field("event"), Some("feature_naming_unmatched"));
    assert_eq!(drift[0].field("state_key"), Some("m1"));
    assert_eq!(drift[0].field("provider_kind"), Some("anthropic-api"));
    assert_eq!(
        drift[0].field("body"),
        None,
        "no body/message/prompt fields"
    );
    assert_eq!(drift[0].field("message"), None);
    assert_eq!(router.metrics.feature_naming_unmatched_total(), 1);
}

/// This module's own source, for the source-level guard below. `capability_learn.rs`
/// sits one directory level up from this file's own module tree in the same
/// directory, so the relative include matches the one `field_repair.rs`
/// already uses for its own production-body guard.
const CAPABILITY_LEARN_SOURCE: &str = include_str!("capability_learn.rs");

/// The body of `observe_feature_naming_drift`, from its signature's opening
/// brace to the closing brace at its own (method) indentation.
///
/// # Panics
///
/// If the signature or the closing brace is absent -- failing closed, since a
/// locator that returned an empty body would make the guard below pass
/// vacuously.
fn observe_feature_naming_drift_body(source: &str) -> &str {
    const SIGNATURE: &str = "fn observe_feature_naming_drift(";
    const OPEN: &str = "    ) {";
    let sig_at = source
        .find(SIGNATURE)
        .expect("observe_feature_naming_drift must exist under this exact name");
    let after_sig = &source[sig_at..];
    let open = after_sig
        .find(OPEN)
        .expect("the signature must be followed by its body");
    let body = &after_sig[open + OPEN.len()..];
    let end = body
        .find("\n    }")
        .expect("the body must close at its own method indentation");
    &body[..end]
}

#[test]
fn observe_feature_naming_drift_never_widens_through_the_field_vocabulary() {
    // The diagnostic must stay catalog-only: it can call the pure
    // `derive_feature_keys`, but never the field-widened helpers -- reading
    // either name in its body is exactly the regression this fixes.
    let body = observe_feature_naming_drift_body(CAPABILITY_LEARN_SOURCE);
    assert!(
        !body.contains("request_feature_keys"),
        "observe_feature_naming_drift must never call the catalog+field helper; body was: \
         {body}",
    );
    assert!(
        !body.contains("grounded_field_feature_keys"),
        "observe_feature_naming_drift must never call the field-key widener directly either; \
         body was: {body}",
    );
    // Positive control: the guarded body is not vacuous -- it does call the
    // catalog-only derivation, so the negatives above are about the field
    // widening and not about a locator that found an empty function.
    assert!(
        body.contains("derive_feature_keys"),
        "control: the body must still derive the catalog-only feature keys; body was: {body}",
    );
}

#[tokio::test]
async fn unmatched_feature_naming_skips_non_feature_carrying_request() {
    // A deterministic 400 with NO derived features is not a feature-naming
    // candidate: the drift signal stays silent.
    let router = router_with(ANTHROPIC_P1, generic_anthropic_400_provider());
    let req = ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        ..Default::default()
    };

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req, RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(feature_naming_unmatched_events(&events).is_empty());
    assert_eq!(router.metrics.feature_naming_unmatched_total(), 0);
}

#[tokio::test]
async fn unmatched_feature_naming_ignores_a_request_that_only_grounds_a_field_key() {
    // A request whose only derivable feature is the closed-table field key
    // (never a feature-naming-table candidate) hits a deterministic 400 the
    // catalog table cannot attribute either. The diagnostic must judge this
    // request as carrying NO feature at all, not treat the grounded field
    // key as membership: the drift signal is catalog-scoped only and must
    // stay silent.
    let router = router_with(ANTHROPIC_P1, generic_anthropic_400_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_grounding_a_field_key_only(), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(
        feature_naming_unmatched_events(&events).is_empty(),
        "a request that grounds only a closed-table field key must not fire the \
         catalog feature-naming-drift line",
    );
    assert_eq!(
        router.metrics.feature_naming_unmatched_total(),
        0,
        "the field-grounded-only request must not count as a feature-naming-drift candidate",
    );
}

#[tokio::test]
async fn unmatched_feature_naming_skips_provider_without_a_table() {
    // openai-compat carries no feature-naming table, so an unresolved
    // deterministic 400 there never bumps the feature-naming drift counter.
    let router = router_with(OPENAI_P1, paramless_unsupported_provider());

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("web_search"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(feature_naming_unmatched_events(&events).is_empty());
    assert_eq!(router.metrics.feature_naming_unmatched_total(), 0);
}

// --- Bedrock F1 loop-close: 400 once, learn, next request acts ---
//
// The full capability-learn loop for a real, mappable Bedrock capability,
// driven through the UNCHANGED dispatch + observe gates against the REAL
// captured envelope bodies (never inline .rs literals): a request carrying
// `advisor` hits a native-lane Bedrock 400 whose lifted discriminator is
// `ValidationException` and whose flat `{"message"}` body is the byte-exact
// advisor-tool capture, learns exactly one self-identifying negative, and the
// next request strips the droppable `advisor` tool and proceeds. The two
// must-not-learn captures (unknown beta flag, bad model id) and a
// valid-discriminator drift body close the negative-control and drift legs.

#[cfg(feature = "bedrock")]
const BEDROCK_CAPTURE_FIXTURE: &str =
    include_str!("../../tests/fixtures/bedrock_validation_capture.json");

#[cfg(feature = "bedrock")]
fn bedrock_capture_fixture() -> serde_json::Value {
    serde_json::from_str(BEDROCK_CAPTURE_FIXTURE).expect("valid bedrock capture fixture json")
}

/// The byte-exact captured body for a named canary, straight from the wire
/// fixture -- never an inline literal.
#[cfg(feature = "bedrock")]
fn canary_body(fx: &serde_json::Value, name: &str) -> String {
    fx["canaries"][name]["body"]
        .as_str()
        .expect("canary body")
        .to_string()
}

/// The lifted, namespace-stripped discriminator the native lane lands on
/// `Error::Upstream.upstream_type` for a `ValidationException`.
#[cfg(feature = "bedrock")]
fn lifted_type(fx: &serde_json::Value) -> String {
    fx["lifted_type"]
        .as_str()
        .expect("fixture lifted_type")
        .to_string()
}

/// A flat AWS validation envelope carrying a drift `message` the templates
/// cannot attribute. The message text is sourced from the fixture's captured
/// near-miss set; only the minimal envelope wrapper is synthesized.
#[cfg(feature = "bedrock")]
fn flat_validation_body(message: &str) -> String {
    json!({ "message": message }).to_string()
}

/// A bedrock-kind provider that rejects any request still carrying an
/// `advisor` tool with the captured advisor-tool 400 (flat validation body +
/// lifted `ValidationException`), and succeeds once the tool has been stripped
/// -- so the same provider drives both legs of the loop: the learn-triggering
/// rejection and the post-strip success.
#[cfg(feature = "bedrock")]
struct AdvisorGatedProvider {
    reject_body: String,
    reject_type: String,
    reject_calls: AtomicUsize,
    proceeded_without_advisor: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "bedrock")]
#[async_trait::async_trait]
impl Provider for AdvisorGatedProvider {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let keys = crate::feature_keys::derive_feature_keys(
            req.tools.as_deref().unwrap_or(&[]),
            req.provider_extras.as_ref(),
            req.response_format.as_ref(),
        );
        if keys.iter().any(|k| k == "advisor") {
            self.reject_calls.fetch_add(1, Ordering::SeqCst);
            return Err(Error::upstream_full(
                "p1",
                400,
                self.reject_body.clone(),
                None,
                Some(self.reject_type.clone()),
                None,
            ));
        }
        self.proceeded_without_advisor.store(true, Ordering::SeqCst);
        Ok(ChatResponse {
            model: req.model,
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("p1", 500, "unused"))
    }
}

#[cfg(feature = "bedrock")]
fn advisor_gated_provider(fx: &serde_json::Value) -> Arc<AdvisorGatedProvider> {
    Arc::new(AdvisorGatedProvider {
        reject_body: canary_body(fx, "advisor-tool"),
        reject_type: lifted_type(fx),
        reject_calls: AtomicUsize::new(0),
        proceeded_without_advisor: std::sync::atomic::AtomicBool::new(false),
    })
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn bedrock_advisor_400_learns_one_self_identifying_negative() {
    // Arrange: an advisor-carrying request against a bedrock-kind provider that
    // returns the real captured advisor-tool 400 (flat validation body + lifted
    // ValidationException).
    let fx = bedrock_capture_fixture();
    let router = router_with(BEDROCK_P1, advisor_gated_provider(&fx));

    // Act
    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("advisor"), RouterOptions::default()),
    ))
    .await;

    // Assert: exactly one self-identifying negative, carrying the normalized
    // key, the bedrock kind, and the request's derived feature set.
    assert!(dispatched.result.is_err());
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    let ev = &dispatched.meta.learned_capabilities[0];
    assert_eq!(ev.state_key, WIRE_LANE);
    assert_eq!(ev.capability_key, "advisor");
    assert_eq!(ev.provider_kind, "bedrock");
    assert_eq!(ev.signal_tier, SignalTier::SelfIdentifying);
    assert_eq!(ev.phase, FailurePhase::F1);
    assert_eq!(ev.observations, 1);
    assert_eq!(ev.upstream_status, 400);
    assert!(!ev.remapped);
    assert_eq!(ev.request_features, vec!["advisor".to_string()]);

    // Exactly one learn WARN, and the drift counter never fired (the matcher
    // attributed a capability, so this is not an unmatched validation fault).
    assert_eq!(learn_warns(&events).len(), 1);
    assert_eq!(router.metrics.bedrock_validation_unmatched_total(), 0);

    // The registry now holds an acting negative for the target.
    assert_eq!(
        router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "advisor",
            "bedrock",
            Instant::now(),
        ),
        crate::learned_capability::RoutingDecision::RouteAway {
            signal: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
        },
    );
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn bedrock_advisor_next_request_strips_and_proceeds() {
    // Arrange: learn the advisor negative from the real 400 (request one).
    let fx = bedrock_capture_fixture();
    let provider = advisor_gated_provider(&fx);
    let router = router_with(BEDROCK_P1, provider.clone());
    let first = router
        .complete_with_options(req_with_tool("advisor"), RouterOptions::default())
        .await;
    assert!(first.result.is_err(), "the first request learns via a 400");
    assert_eq!(provider.reject_calls.load(Ordering::SeqCst), 1);
    assert_eq!(router.metrics.strip_total(), 0, "no strip before the learn");

    // Act: a second advisor-carrying request now meets the acting negative.
    let second = router
        .complete_with_options(req_with_tool("advisor"), RouterOptions::default())
        .await;

    // Assert: `advisor` is droppable, so the interceptor strips the tool in
    // place and the request proceeds without it -- the provider is reached with
    // no advisor tool, succeeds, and the strip counter bumps exactly once. No
    // second rejection: the strip removed the offending capability before
    // dispatch.
    assert!(
        second.result.is_ok(),
        "the stripped request proceeds and succeeds",
    );
    assert_eq!(router.metrics.strip_total(), 1);
    assert_eq!(
        provider.reject_calls.load(Ordering::SeqCst),
        1,
        "the second request never rejects -- advisor was stripped pre-dispatch",
    );
    assert!(
        provider.proceeded_without_advisor.load(Ordering::SeqCst),
        "the provider was reached with the advisor tool stripped",
    );
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn bedrock_force_supported_masks_the_advisor_learn() {
    // Arrange: an operator force_supported override masks `advisor` on m1. The
    // mask short-circuits the act side to Allow, so the request dispatches WITH
    // the tool, upstream still rejects it, and the learn side suppresses.
    let fx = bedrock_capture_fixture();
    let toml = format!(
        "{BEDROCK_P1}\n\
             [capability.overrides.\"p1:m1\"]\n\
             force_supported = [\"advisor\"]\n"
    );
    let router = router_with(
        &toml,
        bedrock_400_provider(&canary_body(&fx, "advisor-tool"), Some(&lifted_type(&fx))),
    );

    // Act
    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("advisor"), RouterOptions::default()),
    ))
    .await;

    // Assert: nothing learned, one suppression WARN + one counter, no negative.
    assert!(dispatched.result.is_err());
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
    assert!(
        router.learned_capabilities.is_empty(),
        "a masked cell must never create a learned negative",
    );
    let supp = suppression_warns(&events);
    assert_eq!(supp.len(), 1);
    assert_eq!(supp[0].field("capability_key"), Some("advisor"));
    assert_eq!(router.metrics.mask_suppressed_total(), 1);
}

#[cfg(feature = "bedrock")]
struct ControlObservingProvider {
    reject_body: String,
    reject_type: String,
    advisor_calls: AtomicUsize,
    total_calls: AtomicUsize,
}

#[cfg(feature = "bedrock")]
#[async_trait::async_trait]
impl Provider for ControlObservingProvider {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.total_calls.fetch_add(1, Ordering::SeqCst);
        let keys = crate::feature_keys::derive_feature_keys(
            req.tools.as_deref().unwrap_or(&[]),
            req.provider_extras.as_ref(),
            req.response_format.as_ref(),
        );
        if keys.iter().any(|k| k == "advisor") {
            self.advisor_calls.fetch_add(1, Ordering::SeqCst);
        }
        // The control body names no attributable capability, so every
        // advisor-carrying request keeps getting the same 400.
        Err(Error::upstream_full(
            "p1",
            400,
            self.reject_body.clone(),
            None,
            Some(self.reject_type.clone()),
            None,
        ))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("p1", 500, "unused"))
    }
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn bedrock_negative_controls_do_not_learn_or_route() {
    // The two must-not-learn captures share the exact flat shape AND the valid
    // ValidationException discriminator of the learnable advisor rejection, yet
    // name no attributable capability: no learn event, no registry entry, and a
    // following request neither strips nor routes away. The rejection IS a
    // validation fault the templates cannot attribute, so the drift counter
    // fires once per request -- the visible, recoverable non-learn the design
    // intends. Behavior-level: a SECOND advisor-carrying request reaches the
    // provider UNCHANGED (advisor still present, no strip) since nothing was
    // learned to route away from.
    let fx = bedrock_capture_fixture();
    for control in ["unknown-beta", "supp-bad-model-id"] {
        let provider = Arc::new(ControlObservingProvider {
            reject_body: canary_body(&fx, control),
            reject_type: lifted_type(&fx),
            advisor_calls: AtomicUsize::new(0),
            total_calls: AtomicUsize::new(0),
        });
        let router = router_with(BEDROCK_P1, provider.clone());

        let (dispatched, events) = Box::pin(with_capture(
            router.complete_with_options(req_with_tool("advisor"), RouterOptions::default()),
        ))
        .await;

        assert!(dispatched.result.is_err(), "control {control}");
        assert!(
            dispatched.meta.learned_capabilities.is_empty(),
            "control {control} must not learn",
        );
        assert!(learn_warns(&events).is_empty(), "control {control}");
        assert!(
            router.learned_capabilities.is_empty(),
            "control {control} plants no negative -> no route-away",
        );
        assert_eq!(
            router.metrics.strip_total(),
            0,
            "control {control} triggers no strip",
        );
        assert_eq!(
            router.metrics.bedrock_validation_unmatched_total(),
            1,
            "control {control} is a valid but unattributable validation fault",
        );

        // A second advisor-carrying request meets no acting negative, so the
        // interceptor leaves the tool in place and the provider is reached
        // UNCHANGED -- both dispatches observed the advisor tool and nothing
        // was ever stripped.
        let second = router
            .complete_with_options(req_with_tool("advisor"), RouterOptions::default())
            .await;
        assert!(second.result.is_err(), "control {control} still rejects");
        assert_eq!(
            router.metrics.strip_total(),
            0,
            "control {control} strips nothing on the second request",
        );
        assert_eq!(
            provider.total_calls.load(Ordering::SeqCst),
            2,
            "control {control} reached the provider on both requests",
        );
        assert_eq!(
            provider.advisor_calls.load(Ordering::SeqCst),
            2,
            "control {control} carried the advisor tool UNCHANGED to the provider both times",
        );
    }
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn bedrock_drift_body_bumps_only_the_unmatched_counter() {
    // A 400 with the valid ValidationException discriminator whose message
    // matches no template (a wording-drift variant of the real advisor
    // rejection): the drift counter bumps exactly once and NOTHING else moves
    // -- no learn, no F1 negative, no strip, no registry entry.
    let fx = bedrock_capture_fixture();
    let drift_body = flat_validation_body(
        fx["near_miss_messages"]["advisor_wording_drift"]
            .as_str()
            .expect("near-miss drift message"),
    );
    let router = router_with(
        BEDROCK_P1,
        bedrock_400_provider(&drift_body, Some(&lifted_type(&fx))),
    );

    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req_with_tool("advisor"), RouterOptions::default()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(learn_warns(&events).is_empty());
    assert!(router.learned_capabilities.is_empty());
    assert_eq!(router.metrics.strip_total(), 0);
    assert_eq!(bedrock_unmatched_warns(&events).len(), 1);
    assert_eq!(router.metrics.bedrock_validation_unmatched_total(), 1);
    assert_eq!(router.metrics.learned_negatives_f1_total(), 0);
}

/// A same-capability re-rejection whose admission straddles a generation change
/// is booked like any other, driven through the production settlement path the
/// caller switches on: no key is catalog-scoped, so the settlement reports
/// Applied, books the probe failure, and refreshes the backoff.
///
/// The guard is staged rather than driven through a full dispatch: advancing the
/// generation from inside the guarded-read pause hook deadlocks, because the hook
/// runs while the generation read guard is held.
#[tokio::test]
async fn a_same_capability_probe_settlement_across_a_generation_change_is_booked() {
    // Arrange: an expired negative and a guard holding its re-probe admission.
    let router = router_with(ANTHROPIC_P1, self_identifying_provider());
    seed_expired_phase_negative(&router, "web_search", FailurePhase::F1);
    let before = router.learned_capabilities.snapshot()[0].expires_at;
    let mut guard = armed_guard_for(&router, "web_search");

    // The reload lands between the admission and the rejection.
    router.learned_capabilities.advance_generation();

    // Act: the production settlement path.
    let settled = guard.settle_same_capability(M1_LANE, "web_search", "anthropic-api");

    // Assert
    assert_eq!(
        settled,
        super::super::runtime_gate::SameCapabilitySettlement::Applied,
    );
    let snap = router.learned_capabilities.snapshot();
    assert_eq!(snap.len(), 1, "the entry is still resident");
    assert!(snap[0].expires_at > before, "the backoff is refreshed");
}

/// A minimal openai-responses provider config (capability subsystem left at
/// its default: enabled).
#[cfg(feature = "openai-responses")]
const RESPONSES_P1: &str = r#"
[providers.p1]
format = "openai-responses"
base_url = "https://api.openai.com/v1"
credential = "literal:k"
auth = "bearer"
"#;

/// A request whose tool answer carries a file, the part an upstream may
/// reject by its `input_file` wire name. It also carries a `web_search` tool,
/// so a learnable capability is in the request's feature set and the
/// membership gate alone cannot keep the registry empty.
#[cfg(feature = "openai-responses")]
fn req_with_tool_result_file() -> ChatRequest {
    use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent, Role};
    let tool_answer = Message {
        refusal: None,
        role: Role::Tool,
        content: MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::File {
            file: json!({"filename": "notes.txt", "file_data": "data:text/plain;base64,S0lURQ=="}),
            cache_control: None,
            extras: serde_json::Map::new(),
        })]),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: Some("call_1".into()),
        tool_calls: None,
        extras: serde_json::Map::new(),
    };
    let tool_call = Message {
        refusal: None,
        role: Role::Assistant,
        content: MessageContent::Null,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![json!({
            "id": "call_1",
            "type": "function",
            "function": {"name": "read_file", "arguments": "{}"}
        })]),
        extras: serde_json::Map::new(),
    };
    ChatRequest {
        model: "m1".into(),
        messages: vec![tool_call, tool_answer].into(),
        tools: Some(vec![ToolDef::Other(json!({"type": "web_search"}))]),
        ..Default::default()
    }
}

#[cfg(feature = "openai-responses")]
#[tokio::test]
async fn an_input_file_rejection_on_the_responses_lane_learns_no_capability() {
    // Arrange: both 400 shapes an upstream could name `input_file` in -- a
    // plain invalid_request_error, and one carrying a feature-unsupported
    // code token with `input_file` as its param.
    let bodies = [
        (
            r#"{"error":{"type":"invalid_request_error","code":null,"param":"input[2].output[0]","message":"Invalid value: 'input_file'. Supported values are: 'input_text' and 'input_image'."}}"#,
            None,
        ),
        (
            r#"{"error":{"type":"invalid_request_error","code":"unsupported_value","param":"input_file","message":"Unsupported value: 'input_file'."}}"#,
            Some("unsupported_value"),
        ),
    ];
    for (body, code) in bodies {
        let provider = Arc::new(CapabilityRejectingProvider {
            id: "p1",
            status: 400,
            body: body.into(),
            upstream_type: Some("invalid_request_error".into()),
            upstream_code: code.map(str::to_string),
            calls: AtomicUsize::new(0),
        });
        let router = router_with(RESPONSES_P1, provider.clone());

        // Act
        let (dispatched, events) = Box::pin(with_capture(
            router.complete_with_options(req_with_tool_result_file(), RouterOptions::default()),
        ))
        .await;

        // Assert: the rejection reached dispatch and nothing was learned.
        assert!(dispatched.result.is_err());
        assert!(provider.calls.load(Ordering::SeqCst) >= 1);
        assert!(
            dispatched.meta.learned_capabilities.is_empty(),
            "an input_file rejection must not produce a learn event: {body}",
        );
        assert!(learn_warns(&events).is_empty());
        assert!(
            router.learned_capability_snapshot().is_empty(),
            "an input_file rejection must not create a registry entry: {body}",
        );
    }
}
