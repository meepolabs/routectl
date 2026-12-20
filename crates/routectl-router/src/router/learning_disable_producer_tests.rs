//! Every in-request producer of learned state, held mid-request across a
//! publication that disables learning, then released.
//!
//! Each family dispatches one real request on an enabled Router whose seat
//! holds the attempt that settles it. The test then publishes replacements
//! the way the reload coordinator does (carry-over, then
//! `publish_probe_incarnation_into` into a test-owned slot), releases the
//! attempt, and reads what the request left behind: the shared registry,
//! the three dispatch-meta ride-alongs, the learning counters, and the
//! single-flight slots. `Disable` and `DisableThenEnable` must teach nothing
//! and still serve as the request would have; `EnabledReload` must teach,
//! which proves the family reached the gate.
//!
//! The two sidecars a refused settlement must not move are pinned on the
//! field facade in `learning_disable_sidecar_tests.rs`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use routectl_core::ChatRequest;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use tokio::sync::oneshot;

use super::{Dispatched, Router, RouterOptions};
use crate::config::Config;
use crate::field_canary::CanaryStateSnapshot;
use crate::field_verdict::{FieldAdmission, FieldVerdictKey};
#[cfg(feature = "bedrock")]
use crate::learned_capability::RoutingDecision;
use crate::learned_capability::{EntryVerdict, ExportedEntry, LearnedRegistryEntry};

const ANTHROPIC_KIND: &str = "anthropic-api";
const ANTHROPIC_BASE: &str = "https://seat0.example.test";
const ANTHROPIC_TOML: &str = r#"
[retry]
max_attempts = 2
initial_backoff_ms = 0
jitter_ms = 0

[providers.p0]
format = "anthropic-messages"
base_url = "https://seat0.example.test"
credential = "literal:k"
auth = "x-api-key"
"#;

const COMPAT_TOML: &str = r#"
[providers.p0]
format = "openai-chat"
base_url = "https://example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;

const BEDROCK_TOML: &str = r#"
[retry]
max_attempts = 2
initial_backoff_ms = 0
jitter_ms = 0

[providers.p0]
format = "bedrock-invoke"
cloud = { name = "aws", region = "us-east-1" }
credential = "aws://chain"
auth = "aws-sigv4"
"#;

/// The model every family dispatches, installed on provider `p0` over
/// `wire-0`, so its learned lane is `p0#wire-0`.
const MODEL: &str = "m0";
const LANE: &str = "p0#wire-0";
const BEDROCK_WIRE: &str = "anthropic.wire-model";
#[cfg(feature = "bedrock")]
const BEDROCK_LANE: &str = "p0#anthropic.wire-model";

/// A grounded Drop row on the anthropic lane, refused as a field.
const DROP_PATH: &str = "temperature";
const EFFORT_PATH: &str = "output_config.effort.high";
const THINKING_TYPE_PATH: &str = "thinking.type.adaptive";
const CEILING_PATH: &str = "max_tokens";
#[cfg(feature = "bedrock")]
const FLAG: &str = "zz-flag-a";

const FIELD_REJECT_BODY: &str = r#"{"error":{"type":"invalid_request_error","message":"temperature: Input should be less than or equal to 1"}}"#;
const WEB_SEARCH_REJECT_BODY: &str = r#"{"error":{"type":"invalid_request_error","code":"unsupported_parameter","param":"web_search","message":"Unsupported parameter."}}"#;

/// What the reload does between the hold and the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Disable,
    DisableThenEnable,
    EnabledReload,
}

const STEPS: [Step; 3] = [Step::Disable, Step::DisableThenEnable, Step::EnabledReload];

impl Family {
    /// The (learned, cleared, observed) rows the family rides out when it
    /// teaches.
    const fn teaches_as(self) -> (usize, usize, usize) {
        match self {
            Self::FieldCommit | Self::GenericNegative | Self::ToolChangeNegative => (1, 0, 0),
            #[cfg(feature = "bedrock")]
            Self::BetaNegative => (1, 0, 0),
            Self::CanaryConfirmation => (1, 0, 0),
            Self::FieldClear
            | Self::EffortClear
            | Self::ThinkingTypeClear
            | Self::CanaryDisproof => (0, 1, 0),
            #[cfg(feature = "bedrock")]
            Self::AcceptedBeta => (0, 0, 1),
            Self::VerifiedEvidence | Self::SuspectEvidence => (0, 0, 1),
        }
    }
}

impl Step {
    const fn teaches(self) -> bool {
        matches!(self, Self::EnabledReload)
    }
}

// ---------------------------------------------------------------------------
// Planting
// ---------------------------------------------------------------------------

fn field_key(path: &str) -> FieldVerdictKey {
    FieldVerdictKey::new(
        &crate::router::probe_test_support::seat_chain_lane(MODEL),
        path,
        ANTHROPIC_KIND,
    )
    .expect("a qualified path mints a key")
}

fn capability_key(path: &str) -> String {
    crate::field_capability::field_capability_key(path).expect("a qualified path")
}

fn negative(
    state_key: &str,
    feature_key: String,
    provider_kind: &str,
    expires_at: Instant,
) -> ExportedEntry {
    let stamped = Instant::now();
    ExportedEntry {
        provider_kind: provider_kind.to_string(),
        state_key: state_key.to_string(),
        feature_key,
        verdict: EntryVerdict::Negative,
        signal: SignalTier::SelfIdentifying,
        observations: 1,
        first_seen: stamped,
        last_seen: stamped,
        expires_at,
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        in_flight: false,
        consecutive_failed_probes: 0,
        evidence_class: None,
    }
}

fn plant_field(router: &Router, path: &str, expires_at: Instant) {
    router.learned_capabilities.import_entries(vec![negative(
        LANE,
        capability_key(path),
        ANTHROPIC_KIND,
        expires_at,
    )]);
}

#[cfg(feature = "bedrock")]
fn plant_lapsed_beta(router: &Router) {
    let past = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("test clock is well past boot");
    router.learned_capabilities.import_entries(vec![negative(
        BEDROCK_LANE,
        flag_key(),
        "bedrock",
        past,
    )]);
}

#[cfg(feature = "bedrock")]
fn flag_key() -> String {
    crate::beta_capability::beta_capability_key(FLAG).expect("the fixture flag is well formed")
}

/// A resident acting `temperature` verdict, pre-flight eligible, whose
/// canary is due on the next eligible complete request.
fn plant_canary_due(router: &Router) -> u64 {
    plant_field(router, DROP_PATH, Instant::now() + Duration::from_hours(1));
    let incarnation = router.learned_capabilities.resident_incarnation_for_tests(
        LANE,
        &capability_key(DROP_PATH),
        ANTHROPIC_KIND,
    );
    router.field_verdicts().canaries().seed_from_rebuild(
        &field_key(DROP_PATH),
        incarnation,
        1,
        true,
    );
    incarnation
}

// ---------------------------------------------------------------------------
// Families
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    FieldCommit,
    FieldClear,
    EffortClear,
    ThinkingTypeClear,
    GenericNegative,
    #[cfg(feature = "bedrock")]
    BetaNegative,
    #[cfg(feature = "bedrock")]
    AcceptedBeta,
    ToolChangeNegative,
    VerifiedEvidence,
    SuspectEvidence,
    CanaryDisproof,
    CanaryConfirmation,
}

const FAMILIES: &[Family] = &[
    Family::FieldCommit,
    Family::FieldClear,
    Family::EffortClear,
    Family::ThinkingTypeClear,
    Family::GenericNegative,
    #[cfg(feature = "bedrock")]
    Family::BetaNegative,
    #[cfg(feature = "bedrock")]
    Family::AcceptedBeta,
    Family::ToolChangeNegative,
    Family::VerifiedEvidence,
    Family::SuspectEvidence,
    Family::CanaryDisproof,
    Family::CanaryConfirmation,
];

/// A family's held request: the admitting Router, the request, the attempt
/// that settles it, whether it serves, and how many requests run to
/// completion before it.
struct Fixture {
    router: Router,
    seat: Arc<HeldSeat>,
    reached: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
    req: ChatRequest,
    serves: bool,
    warmups: usize,
    /// The field identity whose single-flight slot the request claims.
    field_slot: Option<FieldVerdictKey>,
    /// The canary identity whose claim the request takes, at its incarnation.
    canary: Option<(FieldVerdictKey, u64)>,
}

fn fixture(family: Family) -> Fixture {
    let (toml_text, wire, respond, response, hold_at, req, serves, warmups) = match family {
        Family::FieldCommit => (
            ANTHROPIC_TOML,
            "wire-0",
            reject_temperature as Respond,
            response_text("ok"),
            1,
            anthropic_req(),
            true,
            0,
        ),
        Family::FieldClear | Family::CanaryDisproof => (
            ANTHROPIC_TOML,
            "wire-0",
            serve as Respond,
            response_text("ok"),
            0,
            anthropic_req(),
            true,
            0,
        ),
        Family::CanaryConfirmation => (
            ANTHROPIC_TOML,
            "wire-0",
            reject_temperature as Respond,
            response_text("ok"),
            1,
            anthropic_req(),
            true,
            0,
        ),
        Family::EffortClear => (
            ANTHROPIC_TOML,
            "wire-0",
            serve as Respond,
            response_text("ok"),
            0,
            thinking_req(Some("high")),
            true,
            0,
        ),
        Family::ThinkingTypeClear => (
            ANTHROPIC_TOML,
            "wire-0",
            serve as Respond,
            response_text("ok"),
            0,
            thinking_req(None),
            true,
            0,
        ),
        Family::GenericNegative => (
            COMPAT_TOML,
            "wire-0",
            reject_web_search as Respond,
            response_text("ok"),
            0,
            tool_req(),
            false,
            0,
        ),
        #[cfg(feature = "bedrock")]
        Family::BetaNegative => (
            BEDROCK_TOML,
            BEDROCK_WIRE,
            reject_flag_unless_withheld as Respond,
            response_text("ok"),
            1,
            beta_req(),
            true,
            0,
        ),
        #[cfg(feature = "bedrock")]
        Family::AcceptedBeta => (
            BEDROCK_TOML,
            BEDROCK_WIRE,
            serve as Respond,
            response_text("ok"),
            0,
            beta_req(),
            true,
            0,
        ),
        Family::ToolChangeNegative => (
            BEDROCK_TOML,
            BEDROCK_WIRE,
            reject_tool_change_blocks as Respond,
            response_text("ok"),
            1,
            tool_change_req(),
            true,
            0,
        ),
        Family::VerifiedEvidence => (
            COMPAT_TOML,
            "wire-0",
            serve as Respond,
            response_text(r#"{"name":"ok"}"#),
            0,
            structured_output_req(),
            true,
            0,
        ),
        // The first inferred suspicion is pending and acts on nothing; the
        // held request is the corroborating second.
        Family::SuspectEvidence => (
            COMPAT_TOML,
            "wire-0",
            serve as Respond,
            response_text("no search happened"),
            1,
            forced_search_req(),
            true,
            1,
        ),
    };
    let (seat, reached, release) = HeldSeat::new(respond, response, hold_at);
    #[allow(unused_mut)]
    let mut router = router_on(toml_text, wire, Arc::clone(&seat));
    let mut field_slot = None;
    let mut canary = None;
    match family {
        Family::FieldCommit => field_slot = Some(field_key(DROP_PATH)),
        Family::FieldClear => {
            plant_field(&router, DROP_PATH, Instant::now());
            field_slot = Some(field_key(DROP_PATH));
        }
        Family::EffortClear => {
            plant_field(
                &router,
                EFFORT_PATH,
                Instant::now() + Duration::from_hours(1),
            );
        }
        Family::ThinkingTypeClear => plant_field(
            &router,
            THINKING_TYPE_PATH,
            Instant::now() + Duration::from_hours(1),
        ),
        #[cfg(feature = "bedrock")]
        Family::AcceptedBeta => {
            router.set_beta_seed_for_tests(&[FLAG]);
            plant_lapsed_beta(&router);
        }
        Family::CanaryDisproof | Family::CanaryConfirmation => {
            router = router.with_capability_writes_assumed_durable_for_tests();
            let incarnation = plant_canary_due(&router);
            canary = Some((field_key(DROP_PATH), incarnation));
        }
        _ => {}
    }
    Fixture {
        router,
        seat,
        reached,
        release,
        req,
        serves,
        warmups,
        field_slot,
        canary,
    }
}

// ---------------------------------------------------------------------------
// What a row reads
// ---------------------------------------------------------------------------

/// The learning counters a producer moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Taught {
    verdicts_learned: u64,
    learned_negatives: u64,
    verified_working: u64,
    f3_suspect: u64,
    disproved_requests: u64,
}

fn taught(router: &Router) -> Taught {
    let field = router.field_repair_counters();
    Taught {
        verdicts_learned: field.verdicts_learned,
        learned_negatives: router.metrics.learned_negatives_total(),
        verified_working: router.metrics.verified_working_total(),
        f3_suspect: router.metrics.f3_suspect_total(),
        disproved_requests: field.disproved_requests,
    }
}

fn meta_events(dispatched: &Dispatched) -> (usize, usize, usize) {
    (
        dispatched.meta.learned_capabilities.len(),
        dispatched.meta.cleared_capabilities.len(),
        dispatched.meta.capability_observations.len(),
    )
}

struct Before {
    snapshot: Vec<LearnedRegistryEntry>,
    taught: Taught,
    canary: Option<CanaryStateSnapshot>,
}

/// One released row: the family's fixture, the Router that admitted the
/// request, the live Router after the reload, the state read at the hold, and
/// what the request returned.
struct Row {
    fx: Fixture,
    admitting: Arc<Router>,
    live: Arc<Router>,
    before: Before,
    dispatched: Dispatched,
}

/// Run `family` through `step`: hold its settling attempt, publish, release.
async fn run_row(family: Family, step: Step) -> Row {
    let _injection = super::field_repair::provisional::inject(DROP_PATH);
    let mut fx = fixture(family);
    let admitting = Arc::new(std::mem::replace(
        &mut fx.router,
        Router::new(Arc::new(Config::default())),
    ));
    for _ in 0..fx.warmups {
        let warm = admitting
            .complete_with_options(fx.req.clone(), RouterOptions::new())
            .await;
        assert!(warm.result.is_ok(), "{family:?}: the warmup serves");
        assert_eq!(
            meta_events(&warm),
            (0, 0, 1),
            "{family:?}: the pending first suspicion persists one observation",
        );
    }
    let held = tokio::spawn({
        let admitting = Arc::clone(&admitting);
        let req = fx.req.clone();
        async move {
            admitting
                .complete_with_options(req, RouterOptions::new())
                .await
        }
    });
    (&mut fx.reached)
        .await
        .expect("the settling attempt reaches the seat");
    let before = Before {
        snapshot: admitting.learned_capabilities.snapshot(),
        taught: taught(&admitting),
        canary: fx
            .canary
            .as_ref()
            .and_then(|(key, _)| admitting.field_verdicts().canaries().snapshot(key)),
    };

    let live = reload(&admitting, step);
    let release = std::mem::replace(&mut fx.release, oneshot::channel().0);
    release.send(()).expect("the held attempt is waiting");
    let dispatched = held.await.expect("the held request completes");

    Row {
        fx,
        admitting,
        live,
        before,
        dispatched,
    }
}

/// The identity's single-flight repair slot is free: a fresh admission
/// under an open stamp is granted the guard.
fn assert_field_slot_free(live: &Router, key: &FieldVerdictKey, label: &str) {
    let stamp = live.learned_capabilities.current_admission_for_tests();
    let admission =
        live.field_verdicts()
            .admit_provisional_as(key, ANTHROPIC_BASE, stamp, Instant::now());
    assert!(
        matches!(admission, FieldAdmission::Admitted(_)),
        "{label}: the field slot is free for a fresh enabled request",
    );
}

#[tokio::test]
async fn every_producer_held_across_a_disable_teaches_nothing_and_still_serves() {
    for &family in FAMILIES {
        for step in STEPS {
            let label = format!("{family:?} {step:?}");
            let Row {
                fx,
                admitting,
                live,
                before,
                dispatched,
            } = run_row(family, step).await;

            assert_eq!(
                dispatched.result.is_ok(),
                fx.serves,
                "{label}: the request ends as it would have",
            );
            let events = meta_events(&dispatched);
            let after = live.learned_capabilities.snapshot();
            if step.teaches() {
                assert_eq!(events, family.teaches_as(), "{label}: the producer teaches");
                assert_ne!(after, before.snapshot, "{label}: the registry moves");
                continue;
            }
            assert_eq!(
                events,
                (0, 0, 0),
                "{label}: no learned, cleared or observed row"
            );
            assert_eq!(after, before.snapshot, "{label}: the registry is unchanged");
            assert_eq!(
                taught(&admitting),
                before.taught,
                "{label}: no learning counter moved",
            );
            assert!(
                dispatched
                    .meta
                    .field_repairs
                    .iter()
                    .all(|record| !record.learned),
                "{label}: no repair record claims learning",
            );
            if let Some(key) = fx.field_slot.as_ref() {
                assert_field_slot_free(&live, key, &label);
            }
            #[cfg(feature = "bedrock")]
            if family == Family::AcceptedBeta {
                assert_eq!(
                    live.learned_capabilities.acting_negative_for(
                        BEDROCK_LANE,
                        &flag_key(),
                        "bedrock",
                        Instant::now(),
                    ),
                    RoutingDecision::ProbeAdmitted,
                    "{label}: the re-probe slot is free for a fresh enabled request",
                );
            }
            if let Some((key, incarnation)) = fx.canary.as_ref() {
                assert_canary_untouched(&live, key, *incarnation, before.canary, &label);
            }
            drop(fx.seat);
        }
    }
}

/// A canary that settled after the disable moved nothing a settlement moves,
/// and its claim is free for a canary on the live Router.
fn assert_canary_untouched(
    live: &Router,
    key: &FieldVerdictKey,
    incarnation: u64,
    before: Option<CanaryStateSnapshot>,
    label: &str,
) {
    let before = before.expect("premise: canary state resident at the hold");
    assert!(
        before.canary_claimed,
        "{label}: premise: the canary was claimed"
    );
    let after = live
        .field_verdicts()
        .canaries()
        .snapshot(key)
        .expect("the canary state stays resident");
    assert!(!after.preflight_suspended, "{label}: nothing suspended");
    assert_eq!(
        after.last_outcome, before.last_outcome,
        "{label}: no outcome"
    );
    assert_eq!(after.incarnation, before.incarnation, "{label}");
    assert_eq!(after.confirmations, before.confirmations, "{label}");
    assert_eq!(after.cadence, before.cadence, "{label}: no new interval");
    assert_eq!(
        after.modified_since_confirmation, before.modified_since_confirmation,
        "{label}: no tally charged or vouched",
    );
    assert!(!after.canary_claimed, "{label}: the claim is released");
    assert!(
        live.field_verdicts()
            .canaries()
            .claim_due_canary(key, incarnation)
            .is_some(),
        "{label}: a canary on the live Router may claim the identity",
    );
}

/// The enabled control of each canary settlement moves the canary state the
/// way it always has, so the refused rows above are a refusal, not a canary
/// that never ran.
#[tokio::test]
async fn a_canary_held_across_an_enabled_reload_still_settles() {
    for (family, expected) in [
        (Family::CanaryDisproof, None),
        (
            Family::CanaryConfirmation,
            Some(crate::field_canary::CanaryOutcome::Confirmed),
        ),
    ] {
        let Row {
            fx,
            live,
            dispatched,
            ..
        } = run_row(family, Step::EnabledReload).await;
        let (key, _) = fx.canary.expect("a canary family");
        assert!(dispatched.result.is_ok(), "{family:?}");
        let after = live.field_verdicts().canaries().snapshot(&key);
        assert_eq!(
            after.and_then(|snapshot| snapshot.last_outcome),
            expected,
            "{family:?}: a disproof clears the identity, a confirmation records itself",
        );
    }
}

#[path = "learning_disable_seat_tests.rs"]
mod seat;

#[path = "learning_disable_sidecar_tests.rs"]
mod sidecars;

use seat::*;
