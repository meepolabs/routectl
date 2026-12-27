//! What the count surface changes about the engine, driven through the engine
//! directly: it mints no generic verdict, counts a rejection the field parser
//! did not localize without running the generic drift observers, settles a
//! repaired replay carry by drop, and admits its
//! field carry in whatever settlement mode its caller names. Each count case
//! runs beside a complete control on the identical target and rejection, so
//! the surface is the only input that differs.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use futures::stream::BoxStream;
use routectl_core::capability::{FailurePhase, SignalTier};
#[cfg(feature = "openai-responses")]
use routectl_core::{
    CODEX_OAUTH, Message, MessageContent, ReasoningDetail, ReasoningDetailKind, Role,
};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Error, Provider, ReplayScheme, Result, ToolDef,
};
use serde_json::json;

use super::super::super::capability_observe::UntranslatedCapabilities;
use super::super::super::class_observe::DispatchSurface;
use super::super::super::field_repair::{FieldSettlementMode, TEST_UNSUPPORTED_SENTINEL};
use super::super::super::repair_budget::RepairBudget;
use super::super::super::runtime_gate::LearnedProbeGuard;
use super::super::{AttemptLearning, FailureDecision, Rejection};
use crate::config::Config;
use crate::learned_capability::RoutingDecision;
use crate::resolved::ResolvedModel;
use crate::router::{DispatchMeta, DispatchTarget, Router};

const NICKNAME: &str = "m1";
/// The learned lane the fixture's one model keys its verdicts on.
const WIRE_LANE: &str = "p1#wire-model";
const OPENAI_COMPAT: &str = "[providers.p1]\nformat = \"openai-chat\"\n\
    base_url = \"https://example.test/v1\"\n\
    credential = \"literal:k\"\n\
    auth = \"bearer\"\n";
const ANTHROPIC: &str = "[providers.p1]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"literal:k\"\nauth = \"x-api-key\"\n";
/// The one provider kind the replay-rejection classifier is fixture-backed for.
#[cfg(feature = "openai-responses")]
const OPENAI_RESPONSES: &str = "[providers.p1]\nformat = \"openai-responses\"\n\
    base_url = \"https://api.openai.com/v1\"\n\
    credential = \"literal:k\"\n\
    auth = \"bearer\"\n";
/// The proven replay-rejection body a mantle lane answers a foreign artifact
/// with.
#[cfg(feature = "openai-responses")]
const REPLAY_REJECT_BODY: &str = r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#;

const SURFACES: [DispatchSurface; 2] = [DispatchSurface::Complete, DispatchSurface::CountTokens];

/// A provider the engine never dispatches through; it only declares the
/// replay lane the carry admission reads.
struct LaneProvider(ReplayScheme);

#[async_trait::async_trait]
impl Provider for LaneProvider {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    fn replay_lane(&self) -> ReplayScheme {
        self.0
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::normalize_response("p1", "unused"))
    }
}

fn router(toml_text: &str, lane: ReplayScheme) -> Router {
    let config: Config = toml::from_str(toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let provider: Arc<dyn Provider> = Arc::new(LaneProvider(lane));
    let model = ResolvedModel::new(NICKNAME, "p1", provider, "wire-model");
    router.install_resolved_models(BTreeMap::from([(NICKNAME.to_string(), Arc::new(model))]));
    router
}

/// The one target `req` walks, built for the complete surface on every row so
/// the chain itself cannot differ between the surfaces under comparison.
fn target(router: &Router, req: &ChatRequest) -> DispatchTarget {
    router
        .dispatch_chain_for_request(req, DispatchSurface::Complete)
        .expect("the fixture chain resolves")
        .0
        .pop()
        .expect("one target")
}

fn request() -> ChatRequest {
    ChatRequest {
        model: NICKNAME.into(),
        messages: vec![].into(),
        ..Default::default()
    }
}

/// A self-identifying openai-compat refusal naming `web_search`, which the
/// generic capability resolver attributes.
fn web_search_rejection() -> Error {
    Error::upstream_full(
        "p1",
        400,
        r#"{"error":{"type":"invalid_request_error","code":"unsupported_parameter","param":"web_search","message":"Unsupported parameter."}}"#,
        None,
        Some("invalid_request_error".into()),
        Some("unsupported_parameter".into()),
    )
}

/// An anthropic-api 400 whose message names no closed-table path.
fn unlocalized_rejection() -> Error {
    let body = json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": "the request is malformed"},
    });
    Error::upstream("p1", 400, body.to_string())
}

#[cfg(feature = "openai-responses")]
fn assistant_with_codex_artifact() -> Message {
    Message {
        role: Role::Assistant,
        content: MessageContent::Text("prior answer".into()),
        reasoning: None,
        reasoning_details: vec![ReasoningDetail {
            kind: ReasoningDetailKind::Encrypted,
            id: Some("rs_1".into()),
            format: Some(CODEX_OAUTH.to_string()),
            index: None,
            payload: json!({"encrypted_content": "opaque"}),
        }],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

/// Arbitrate `err` and then run the generic observation, as the walk's error
/// path does after a rejection that took no repair.
fn reject_and_observe(
    learning: &mut AttemptLearning<'_>,
    err: &Error,
    target: &DispatchTarget,
    req: &ChatRequest,
    meta: &mut DispatchMeta,
) {
    let mut attempt_req = req.clone();
    let cf = learning.classify(err, target.provider_kind);
    let native = cf.class.clone();
    let rejection = Rejection {
        err,
        class: &cf,
        native_class: &native,
        target,
        client_req: req,
        site: None,
        transcript_rejection: false,
        beta_assembly: None,
    };
    let decision = learning.on_rejection(
        rejection,
        &mut attempt_req,
        meta,
        &mut RepairBudget::per_request(),
        &mut HashSet::new(),
    );
    assert!(
        matches!(decision, FailureDecision::Proceed),
        "premise: the rejection takes no repair"
    );
    learning.observe_generic(
        err,
        &cf,
        target,
        req,
        &UntranslatedCapabilities::default(),
        &mut HashSet::new(),
        meta,
    );
}

#[test]
fn count_tokens_engine_never_mints_a_generic_verdict() {
    for surface in SURFACES {
        // Arrange
        let router = router(OPENAI_COMPAT, ReplayScheme::Gray);
        let mut req = request();
        req.tools = Some(vec![ToolDef::Other(json!({"type": "web_search"}))]);
        let target = target(&router, &req);
        let mut learning = AttemptLearning::new(&router, surface, LearnedProbeGuard::inert());
        let mut meta = DispatchMeta::for_alias(NICKNAME);

        // Act
        reject_and_observe(
            &mut learning,
            &web_search_rejection(),
            &target,
            &req,
            &mut meta,
        );

        // Assert
        let learned: Vec<&str> = meta
            .learned_capabilities
            .iter()
            .map(|event| event.capability_key.as_str())
            .collect();
        let decision = router.learned_capabilities.acting_negative_for(
            WIRE_LANE,
            "web_search",
            "openai-compat",
            Instant::now(),
        );
        let route_away = RoutingDecision::RouteAway {
            signal: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
        };
        if surface == DispatchSurface::Complete {
            assert_eq!(learned, ["web_search"], "{surface:?}: the control mints");
            assert_eq!(decision, route_away, "{surface:?}: and the negative acts");
        } else {
            assert!(learned.is_empty(), "{surface:?}: no verdict: {learned:?}");
            assert_ne!(decision, route_away, "{surface:?}: and no negative acts");
        }
    }
}

#[test]
fn count_tokens_engine_counts_an_unlocalized_rejection() {
    // Arrange
    let router = router(ANTHROPIC, ReplayScheme::Gray);
    let req = request();
    let target = target(&router, &req);
    let mut learning = AttemptLearning::new(
        &router,
        DispatchSurface::CountTokens,
        LearnedProbeGuard::inert(),
    );
    let mut meta = DispatchMeta::for_alias(NICKNAME);

    // Act
    reject_and_observe(
        &mut learning,
        &unlocalized_rejection(),
        &target,
        &req,
        &mut meta,
    );

    // Assert
    assert_eq!(router.field_repair_counters().parser_unlocalized, 1);
    assert!(meta.learned_capabilities.is_empty());
}

/// An anthropic-api 400 whose message locates a field path no closed-table
/// row repairs: the parser sees the field, routectl has no repair for it.
fn named_no_row_rejection() -> Error {
    let body = json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "message": "unrepaired_knob: Extra inputs are not permitted",
        },
    });
    Error::upstream("p1", 400, body.to_string())
}

/// A field-eligible rejection that resolves no repair row is counted by WHY,
/// once, in exactly one counter: no path located is parser blindness, a
/// located path with no repair row is not. Each row is the other's control,
/// so a counter that rose on every unresolved rejection fails one of them.
///
/// Mutation check: swap the two counts in `observe_field_parser_blindness`
/// -> red on both rows.
#[test]
fn an_unresolved_field_rejection_counts_in_the_counter_for_its_cause() {
    type Row = (&'static str, fn() -> Error, (u64, u64));
    let rows: [Row; 2] = [
        ("unlocated", unlocalized_rejection, (1, 0)),
        ("named no row", named_no_row_rejection, (0, 1)),
    ];
    let mut mismatches = Vec::new();
    for surface in SURFACES {
        for (row, rejection, expected) in rows {
            // Arrange
            let router = router(ANTHROPIC, ReplayScheme::Gray);
            let req = request();
            let target = target(&router, &req);
            let mut learning = AttemptLearning::new(&router, surface, LearnedProbeGuard::inert());
            let mut meta = DispatchMeta::for_alias(NICKNAME);

            // Act
            reject_and_observe(&mut learning, &rejection(), &target, &req, &mut meta);

            // Assert, collected so one run reports every row that is wrong.
            let counters = router.field_repair_counters();
            let got = (counters.parser_unlocalized, counters.field_named_no_row);
            if got != expected {
                mismatches.push(format!("{surface:?} {row}: got {got:?}, want {expected:?}"));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "(parser_unlocalized, field_named_no_row) per row: {mismatches:#?}",
    );
}

#[test]
fn count_tokens_engine_skips_the_generic_drift_observers() {
    for surface in SURFACES {
        // Arrange: a feature-carrying request whose anthropic-api rejection
        // no capability template attributes, the input the feature-naming
        // drift observer fires on.
        let router = router(ANTHROPIC, ReplayScheme::Gray);
        let mut req = request();
        req.tools = Some(vec![ToolDef::Other(json!({"type": "web_search"}))]);
        let target = target(&router, &req);
        let mut learning = AttemptLearning::new(&router, surface, LearnedProbeGuard::inert());
        let mut meta = DispatchMeta::for_alias(NICKNAME);

        // Act
        reject_and_observe(
            &mut learning,
            &unlocalized_rejection(),
            &target,
            &req,
            &mut meta,
        );

        // Assert
        let drift = router.metrics.feature_naming_unmatched_total();
        assert_eq!(
            router.field_repair_counters().parser_unlocalized,
            1,
            "{surface:?}: the rejection counts as unlocalized"
        );
        if surface == DispatchSurface::Complete {
            assert_eq!(drift, 1, "{surface:?}: the control's drift signal fires");
        } else {
            assert_eq!(drift, 0, "{surface:?}: no drift signal");
        }
    }
}

#[cfg(feature = "openai-responses")]
#[test]
fn count_tokens_engine_drops_a_repaired_replay_carry() {
    let disabled = format!("[capability]\nenabled = false\n{OPENAI_RESPONSES}");
    let rows = SURFACES
        .into_iter()
        .flat_map(|surface| [(surface, true), (surface, false)]);
    for (surface, enabled) in rows {
        // Arrange: a codex artifact carried toward a mantle lane, refused with
        // the proven replay rejection, with capability learning on or off.
        let toml_text = if enabled { OPENAI_RESPONSES } else { &disabled };
        let router = router(toml_text, ReplayScheme::Mantle);
        let mut req = request();
        req.messages = vec![assistant_with_codex_artifact()].into();
        let target = target(&router, &req);
        let mut learning = AttemptLearning::new(&router, surface, LearnedProbeGuard::inert());
        let mut meta = DispatchMeta::for_alias(NICKNAME);
        let mut attempt_req = req.clone();
        learning.admit_carries(
            &target,
            &mut attempt_req,
            &mut meta,
            FieldSettlementMode::NonSettling,
            Instant::now(),
        );
        let err = Error::upstream("p1", 400, REPLAY_REJECT_BODY);
        let cf = learning.classify(&err, target.provider_kind);
        let native = cf.class.clone();
        let rejection = Rejection {
            err: &err,
            class: &cf,
            native_class: &native,
            target: &target,
            client_req: &req,
            site: None,
            transcript_rejection: false,
            beta_assembly: None,
        };
        let decision = learning.on_rejection(
            rejection,
            &mut attempt_req,
            &mut meta,
            &mut RepairBudget::per_request(),
            &mut HashSet::new(),
        );
        assert!(
            matches!(decision, FailureDecision::Retry { .. }),
            "{surface:?} enabled={enabled}: premise: the strip repair took"
        );

        // Act
        let _scope = learning.on_success(
            &UntranslatedCapabilities::default(),
            &target,
            &attempt_req,
            &attempt_req,
            &mut HashSet::new(),
            &mut meta,
        );

        // Assert: a second learner on the same lane, while the first is
        // still alive, reads what the first left in the replay slots.
        let mut sibling = AttemptLearning::new(&router, surface, LearnedProbeGuard::inert());
        let mut sibling_req = req.clone();
        sibling.admit_carries(
            &target,
            &mut sibling_req,
            &mut DispatchMeta::for_alias(NICKNAME),
            FieldSettlementMode::NonSettling,
            Instant::now(),
        );
        let sibling_carries = sibling.replay_plan.is_some();
        drop(sibling);
        drop(learning);
        assert_eq!(
            meta.replay_degradations.len(),
            1,
            "{surface:?} enabled={enabled}: one repair, one record"
        );
        let degradation = &meta.replay_degradations[0];
        assert!(
            degradation.repair_succeeded,
            "{surface:?} enabled={enabled}: repair served"
        );
        let committed = !meta.learned_capabilities.is_empty();
        let resident = !router.learned_capability_snapshot().is_empty();
        if surface == DispatchSurface::Complete && enabled {
            assert!(
                degradation.learned,
                "{surface:?} enabled={enabled}: the control learns"
            );
            assert!(
                committed,
                "{surface:?} enabled={enabled}: and commits the negative"
            );
            assert!(resident, "{surface:?} enabled={enabled}: into the registry");
            assert!(
                !sibling_carries,
                "{surface:?} enabled={enabled}: the negative now acts"
            );
        } else {
            assert!(
                !degradation.learned,
                "{surface:?} enabled={enabled}: nothing learned"
            );
            assert!(
                !committed,
                "{surface:?} enabled={enabled}: nothing committed"
            );
            assert!(!resident, "{surface:?} enabled={enabled}: nothing resident");
            assert!(
                sibling_carries,
                "{surface:?} enabled={enabled}: success released the slot, so a sibling claims it"
            );
        }
    }
}

#[test]
fn admit_carries_honors_non_settling_mode() {
    // Arrange: one target whose request carries a closed-table row.
    let router = router(ANTHROPIC, ReplayScheme::Gray);
    let mut req = request();
    req.user = Some(TEST_UNSUPPORTED_SENTINEL.to_string());
    let target = target(&router, &req);
    let admit = |mode| {
        let mut learning = AttemptLearning::new(
            &router,
            DispatchSurface::Complete,
            LearnedProbeGuard::inert(),
        );
        let mut attempt_req = req.clone();
        let mut meta = DispatchMeta::for_alias(NICKNAME);
        learning.admit_carries(&target, &mut attempt_req, &mut meta, mode, Instant::now());
        learning
    };

    // Act
    let non_settling = admit(FieldSettlementMode::NonSettling);
    let settling = admit(FieldSettlementMode::Settling);
    let sibling = admit(FieldSettlementMode::Settling);

    // Assert
    assert!(
        non_settling.field_plan.is_some(),
        "a non-settling walk still admits the row for its own repair"
    );
    assert!(
        settling.field_plan.is_some(),
        "the non-settling admission held no slot, so a settling one claims it"
    );
    assert!(
        sibling
            .field_plan
            .as_ref()
            .is_some_and(|plan| plan.claimed_paths().is_empty()),
        "the settling admission holds the slot against its sibling, whose plan holds no guard"
    );
}

#[test]
fn on_success_yields_an_evidence_scope_only_where_response_evidence_may_be_read() {
    const KILLED: &str = "[capability]\nenabled = false\n\n[providers.p1]\n\
        format = \"openai-chat\"\nbase_url = \"https://example.test/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n";
    const FORWARDED: &str = "[providers.p1]\nformat = \"anthropic-messages\"\n\
        base_url = \"https://api.anthropic.com\"\n\
        credential = \"forwarded\"\n\
        auth = \"bearer\"\n";
    enum Target {
        Expanded,
        WithoutProviderKind,
    }
    // (name, config, surface, target, scope expected)
    let rows = [
        (
            "complete on an own-credential lane (positive control)",
            OPENAI_COMPAT,
            DispatchSurface::Complete,
            Target::Expanded,
            true,
        ),
        (
            "stream on an own-credential lane (positive control)",
            OPENAI_COMPAT,
            DispatchSurface::Stream,
            Target::Expanded,
            true,
        ),
        (
            "count_tokens",
            OPENAI_COMPAT,
            DispatchSurface::CountTokens,
            Target::Expanded,
            false,
        ),
        (
            "forwarded credential",
            FORWARDED,
            DispatchSurface::Complete,
            Target::Expanded,
            false,
        ),
        (
            "kill switch off",
            KILLED,
            DispatchSurface::Complete,
            Target::Expanded,
            false,
        ),
        (
            "no provider kind",
            OPENAI_COMPAT,
            DispatchSurface::Complete,
            Target::WithoutProviderKind,
            false,
        ),
    ];
    for (name, config, surface, shape, want_scope) in rows {
        // Arrange
        let router = router(config, ReplayScheme::Gray);
        let req = request();
        let target =
            match shape {
                Target::Expanded => target(&router, &req),
                Target::WithoutProviderKind => {
                    let provider: Arc<dyn Provider> = Arc::new(LaneProvider(ReplayScheme::Gray));
                    super::super::super::chain::into_one_dispatch_target(Arc::new(
                        ResolvedModel::new(NICKNAME, "p1", provider, "wire-model"),
                    ))
                }
            };
        assert_eq!(
            target.provider_kind.is_none(),
            matches!(shape, Target::WithoutProviderKind),
            "{name}: premise: the fixture carries the provider kind under test"
        );
        let mut learning = AttemptLearning::new(&router, surface, LearnedProbeGuard::inert());
        let mut meta = DispatchMeta::for_alias(NICKNAME);

        // Act
        let scope = learning.on_success(
            &UntranslatedCapabilities::default(),
            &target,
            &req,
            &req,
            &mut HashSet::new(),
            &mut meta,
        );

        // Assert
        assert_eq!(scope.is_some(), want_scope, "{name}");
    }
}

/// A replay strip in the same attempt as a field repair: on a local lane the
/// success commits no replay negative and frees the slot, on a remote lane it
/// commits one.
#[cfg(feature = "openai-responses")]
#[test]
fn a_replay_strip_beside_a_local_field_repair_commits_nothing() {
    use super::super::super::field_repair::provisional;
    use super::super::super::rejection_parser::RejectionValue;

    const EFFORT_PATH: &str = "output_config.effort.minimal";
    let local = OPENAI_RESPONSES.replace("https://api.openai.com", "http://localhost:18080");
    // The rank bit of `low`, the level next to the refused one.
    let accepts_low = RejectionValue::Levels(1 << 1);
    for (name, toml_text, field_repair, learns) in [
        ("local, repaired", local.as_str(), true, false),
        ("local, no field repair", local.as_str(), false, true),
        ("remote, repaired", OPENAI_RESPONSES, true, true),
    ] {
        // Arrange
        let router = router(toml_text, ReplayScheme::Mantle);
        let mut req = request();
        req.messages = vec![assistant_with_codex_artifact()].into();
        req.reasoning = Some(routectl_core::ReasoningConfig {
            effort: Some("minimal".into()),
            max_tokens: None,
            exclude: None,
            enabled: None,
        });
        let target = target(&router, &req);
        let mut learning = AttemptLearning::new(
            &router,
            DispatchSurface::Complete,
            LearnedProbeGuard::inert(),
        );
        let mut meta = DispatchMeta::for_alias(NICKNAME);
        let mut attempt_req = req.clone();
        learning.admit_carries(
            &target,
            &mut attempt_req,
            &mut meta,
            FieldSettlementMode::Settling,
            Instant::now(),
        );
        let mut budget = RepairBudget::per_request();
        let mut reject = |learning: &mut AttemptLearning<'_>, body: &str| {
            let err = Error::upstream("p1", 400, body);
            let cf = learning.classify(&err, target.provider_kind);
            let native = cf.class.clone();
            let decision = learning.on_rejection(
                Rejection {
                    err: &err,
                    class: &cf,
                    native_class: &native,
                    target: &target,
                    client_req: &req,
                    site: None,
                    transcript_rejection: false,
                    beta_assembly: None,
                },
                &mut attempt_req,
                &mut meta,
                &mut budget,
                &mut HashSet::new(),
            );
            assert!(
                matches!(decision, FailureDecision::Retry { .. }),
                "{name}: premise: {body} is repaired"
            );
        };
        if field_repair {
            let _injection = provisional::inject_value(EFFORT_PATH, accepts_low);
            reject(&mut learning, r#"{"error":{"message":"refused"}}"#);
        }
        reject(&mut learning, REPLAY_REJECT_BODY);

        // Act
        let scope = learning.on_success(
            &UntranslatedCapabilities::default(),
            &target,
            &req,
            &attempt_req,
            &mut HashSet::new(),
            &mut meta,
        );

        // Assert
        assert_eq!(
            meta.field_repairs.len(),
            usize::from(field_repair),
            "{name}"
        );
        assert_eq!(meta.replay_degradations.len(), 1, "{name}: one strip");
        assert!(meta.replay_degradations[0].repair_succeeded, "{name}");
        assert_eq!(meta.replay_degradations[0].learned, learns, "{name}");
        assert_eq!(scope.is_some(), learns, "{name}");
        assert_eq!(!meta.learned_capabilities.is_empty(), learns, "{name}");
        assert_eq!(
            !router.learned_capability_snapshot().is_empty(),
            learns,
            "{name}"
        );
    }
}

/// A retest clears the verdict only when the body that succeeded carried the
/// field; a success without it proves nothing and leaves the slot free.
///
/// Mutation check: settle the canary as disproved whatever `sent` carries ->
/// red on the row without the field.
#[test]
fn a_retest_success_clears_the_verdict_only_when_the_field_was_sent() {
    const FIELD: &str = "temperature";
    for carried in [true, false] {
        // Arrange
        let router = router(OPENAI_COMPAT, ReplayScheme::Gray)
            .with_capability_writes_assumed_durable_for_tests();
        crate::plant_acting_field_verdict_for_tests(&router, WIRE_LANE, FIELD, 1);
        crate::make_field_canary_due_for_tests(&router, WIRE_LANE, FIELD);
        let mut req = request();
        req.temperature = Some(0.5);
        let target = target(&router, &req);
        let (mut sent, _, plan) =
            router.plan_field_preflight(&req, &req, &target, DispatchSurface::Complete);
        assert!(plan.canary_surface().is_some(), "premise: a retest");
        let mut learning = AttemptLearning::new(
            &router,
            DispatchSurface::Complete,
            LearnedProbeGuard::inert(),
        );
        learning.hold_preflight(plan);
        if !carried {
            sent.temperature = None;
        }
        let mut meta = DispatchMeta::for_alias(NICKNAME);

        // Act
        let _scope = learning.on_success(
            &UntranslatedCapabilities::default(),
            &target,
            &req,
            &sent,
            &mut HashSet::new(),
            &mut meta,
        );

        // Assert
        assert_eq!(
            meta.cleared_capabilities.len(),
            usize::from(carried),
            "carried {carried}"
        );
        assert_eq!(
            router.field_verdicts().snapshot_len(),
            usize::from(!carried),
            "carried {carried}"
        );
    }
}
