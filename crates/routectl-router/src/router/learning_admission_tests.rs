//! The learning admission lifetime as Routers publish it: which publications
//! close it, what a Router mints, and how a held re-probe admitted before a
//! disable settles after learning is enabled again.

use super::runtime_gate::{LearnedProbeGuard, ProbeAdmission};
use super::*;
use crate::config::Config;
use crate::learned_capability::{
    BetaLaneReading, GenerationOutcome, LearnKey, LearningAdmission, NegativeEvidence, ProbeClaim,
};
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LANE: &str = "nick";
const KIND: &str = "openai-compat";
const FEATURE: &str = "web_search";

fn config(enabled: bool) -> Arc<Config> {
    let mut config = Config::default();
    config.capability.enabled = enabled;
    config.capability.decay_hours = 1;
    Arc::new(config)
}

/// A replacement for `previous` with learning at `enabled`, carried over and
/// published the way the reload coordinator publishes one.
fn publish(previous: &Router, enabled: bool) -> Arc<Router> {
    let mut next = Router::new(config(enabled));
    next.carry_over_learned_from(previous);
    let next = Arc::new(next);
    let mut stored = None;
    next.publish_probe_incarnation_into(|published| stored = Some(published));
    stored.expect("the publication stores the router")
}

/// A replacement carried over from `previous` but never published: the state
/// a rejected or abandoned reload leaves.
fn carried_only(previous: &Router, enabled: bool) -> Router {
    let mut next = Router::new(config(enabled));
    next.carry_over_learned_from(previous);
    next
}

fn lifetime(router: &Router) -> u64 {
    router.learned_capabilities.learning_lifetime()
}

const fn f1() -> NegativeEvidence<'static> {
    NegativeEvidence {
        tier: SignalTier::SelfIdentifying,
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        evidence_class: None,
    }
}

fn observe_with(router: &Router, stamp: crate::learned_capability::LearningAdmission) -> bool {
    let key = LearnKey {
        state_key: LANE,
        feature_key_raw: FEATURE,
        provider_kind: KIND,
    };
    matches!(
        router
            .learned_capabilities
            .observe_admitted(stamp, key, f1(), Instant::now()),
        Ok(GenerationOutcome::Applied { .. })
    )
}

#[test]
fn a_disabled_router_mints_no_learning_admission() {
    // Arrange
    let disabled = Router::new(config(false));
    let enabled = Router::new(config(true));

    // Act + Assert
    assert_eq!(
        disabled.learning_admission(),
        None,
        "disabled mints nothing"
    );
    assert!(
        enabled.learning_admission().is_some(),
        "enabled mints a stamp"
    );
}

#[test]
fn only_publishing_a_disabled_router_closes_the_lifetime() {
    #[derive(Debug, Clone, Copy)]
    enum Step {
        EnabledPublication,
        DisabledPublication,
        CarryOverOnlyDisabled,
        RejectedReload,
    }
    for (step, closes) in [
        (Step::EnabledPublication, false),
        (Step::DisabledPublication, true),
        (Step::CarryOverOnlyDisabled, false),
        (Step::RejectedReload, false),
    ] {
        // Arrange
        let first = publish(&Router::new(config(true)), true);
        let before = lifetime(&first);

        // Act
        match step {
            Step::EnabledPublication => drop(publish(&first, true)),
            Step::DisabledPublication => drop(publish(&first, false)),
            Step::CarryOverOnlyDisabled => drop(carried_only(&first, false)),
            Step::RejectedReload => {}
        }

        // Assert
        assert_eq!(lifetime(&first) != before, closes, "{step:?}");
    }
}

#[test]
fn a_stamp_from_before_a_disable_stays_refused_after_re_enable() {
    // Arrange
    let admitting = publish(&Router::new(config(true)), true);
    let held = admitting.learning_admission().expect("enabled mints");

    // Act
    let disabled = publish(&admitting, false);
    let reenabled = publish(&disabled, true);
    let fresh = reenabled.learning_admission().expect("re-enabled mints");

    // Assert
    assert!(!observe_with(&reenabled, held), "the held stamp is refused");
    assert!(reenabled.learned_capabilities.snapshot().is_empty());
    assert!(
        observe_with(&reenabled, fresh),
        "a stamp minted after re-enable teaches"
    );
    let generation_and_lifetime = |a: LearningAdmission| (a.generation(), a.lifetime());
    assert_eq!(
        admitting.learning_admission().map(generation_and_lifetime),
        Some(generation_and_lifetime(held)),
        "the admitting router keeps minting its own, now closed, lifetime",
    );
}

#[test]
fn the_public_teaching_methods_read_stale_once_the_lifetime_is_closed() {
    // Arrange
    let admitting = publish(&Router::new(config(true)), true);
    let disabled = publish(&admitting, false);
    let key = LearnKey {
        state_key: LANE,
        feature_key_raw: FEATURE,
        provider_kind: KIND,
    };
    let now = Instant::now();

    // Act
    let on_old = admitting.observe_learned_capability(key, f1(), now);
    let on_disabled = disabled.observe_learned_capability(key, f1(), now);
    let positive = admitting.observe_verified_capability(
        LANE,
        "structured_output",
        KIND,
        EvidenceSource::Live,
        Some("schema_conformant"),
        now,
    );
    let cleared = admitting.clear_learned_capability(LANE, FEATURE, KIND);

    // Assert
    assert_eq!(on_old, GenerationOutcome::Stale);
    assert_eq!(on_disabled, GenerationOutcome::Stale);
    assert_eq!(positive, GenerationOutcome::Stale);
    assert_eq!(cleared, GenerationOutcome::Stale);
    assert!(
        disabled.learned_capabilities.snapshot().is_empty(),
        "nothing recorded"
    );
}

/// A re-probe granted on the enabled Router, held across a disable and a
/// re-enable, then settled with Success: the verdict stays, nothing is
/// cleared, and the slot is free for the next enabled request.
#[test]
fn a_held_re_probe_success_after_a_disable_clears_nothing_and_frees_the_slot() {
    // Arrange: a lapsed negative whose re-probe the admitting router grants.
    let admitting = publish(&Router::new(config(true)), true);
    let t0 = Instant::now();
    admitting.learned_capabilities.observe(
        LearnKey {
            state_key: LANE,
            feature_key_raw: FEATURE,
            provider_kind: KIND,
        },
        f1(),
        t0,
    );
    let probe_at = t0 + Duration::from_hours(1) + Duration::from_secs(1);
    let (reading, generation) =
        admitting.beta_reading_with_generation(LANE, FEATURE, KIND, ProbeClaim::Claim, probe_at);
    let BetaLaneReading::ProbeAdmitted { claim, .. } = reading else {
        panic!("premise: the re-probe is granted, got {reading:?}");
    };
    let mut guard = LearnedProbeGuard::armed(
        Arc::clone(&admitting.learned_capabilities),
        vec![ProbeAdmission {
            state_key: LANE.into(),
            learned_key: LANE.into(),
            feature: FEATURE.into(),
            provider_kind: KIND,
            admission: admitting.probe_admission_at(generation),
            claim,
        }],
        "complete",
    );

    // Act
    let disabled = publish(&admitting, false);
    let reenabled = publish(&disabled, true);
    let cleared = guard.settle_success();
    drop(guard);
    let (next, _) =
        reenabled.beta_reading_with_generation(LANE, FEATURE, KIND, ProbeClaim::Claim, probe_at);

    // Assert
    assert!(cleared.is_empty(), "no cleared event");
    assert_eq!(
        reenabled.learned_capabilities.snapshot().len(),
        1,
        "the verdict stays"
    );
    assert!(
        matches!(next, BetaLaneReading::ProbeAdmitted { .. }),
        "the next enabled request is granted the re-probe, got {next:?}",
    );
}

/// The same held re-probe with an enabled reload in between clears as before.
#[test]
fn a_held_re_probe_success_across_an_enabled_reload_clears() {
    // Arrange
    let admitting = publish(&Router::new(config(true)), true);
    let t0 = Instant::now();
    admitting.learned_capabilities.observe(
        LearnKey {
            state_key: LANE,
            feature_key_raw: FEATURE,
            provider_kind: KIND,
        },
        f1(),
        t0,
    );
    let probe_at = t0 + Duration::from_hours(1) + Duration::from_secs(1);
    let (reading, generation) =
        admitting.beta_reading_with_generation(LANE, FEATURE, KIND, ProbeClaim::Claim, probe_at);
    let BetaLaneReading::ProbeAdmitted { claim, .. } = reading else {
        panic!("premise: the re-probe is granted, got {reading:?}");
    };
    let mut guard = LearnedProbeGuard::armed(
        Arc::clone(&admitting.learned_capabilities),
        vec![ProbeAdmission {
            state_key: LANE.into(),
            learned_key: LANE.into(),
            feature: FEATURE.into(),
            provider_kind: KIND,
            admission: admitting.probe_admission_at(generation),
            claim,
        }],
        "complete",
    );

    // Act
    let reloaded = publish(&admitting, true);
    let cleared = guard.settle_success();

    // Assert
    assert_eq!(cleared.len(), 1, "one cleared event");
    assert!(
        reloaded.learned_capabilities.snapshot().is_empty(),
        "the verdict cleared"
    );
}
