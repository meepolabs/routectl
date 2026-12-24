//! A re-probe claim has an identity. Once an override expiry or a relearn
//! drops the claim a request holds and a later request claims the slot again,
//! the first request's release, on any path, leaves the later claim held.

use super::runtime_gate::{
    LearnedProbeGuard, ProbeAdmission, ProbeAdmissionSet, SameCapabilitySettlement,
};
use super::*;
use crate::config::Config;
use crate::learned_capability::{
    BetaLaneReading, GenerationOutcome, LearnKey, NegativeEvidence, ProbeClaim, ProbeClaimId,
    ProbeOutcome,
};
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LANE: &str = "nick";
const KIND: &str = "openai-compat";
const FEATURE: &str = "web_search";
const DECAY: Duration = Duration::from_hours(1);

fn config(enabled: bool) -> Arc<Config> {
    let mut config = Config::default();
    config.capability.enabled = enabled;
    config.capability.decay_hours = 1;
    Arc::new(config)
}

/// A replacement for `previous`, carried over and published the way the reload
/// coordinator publishes one.
fn publish(previous: &Router, enabled: bool) -> Arc<Router> {
    let mut next = Router::new(config(enabled));
    next.carry_over_learned_from(previous);
    let next = Arc::new(next);
    let mut stored = None;
    next.publish_probe_incarnation_into(|published| stored = Some(published));
    stored.expect("the publication stores the router")
}

const fn key() -> LearnKey<'static> {
    LearnKey {
        state_key: LANE,
        feature_key_raw: FEATURE,
        provider_kind: KIND,
    }
}

const fn f1() -> NegativeEvidence<'static> {
    NegativeEvidence {
        tier: SignalTier::SelfIdentifying,
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        evidence_class: None,
    }
}

/// Learn an acting negative at `at` and return the first instant it has lapsed.
fn learn_negative(router: &Router, at: Instant) -> Instant {
    router.learned_capabilities.observe(key(), f1(), at);
    at + DECAY + Duration::from_secs(1)
}

/// The dispatch read a request makes, claiming the slot when it is free.
fn read(router: &Router, now: Instant) -> (BetaLaneReading, u64) {
    router.beta_reading_with_generation(LANE, FEATURE, KIND, ProbeClaim::Claim, now)
}

/// A request's claim on the lapsed negative, as the feature filter records it.
fn claim(router: &Router, now: Instant) -> ProbeAdmission {
    let (reading, generation) = read(router, now);
    let BetaLaneReading::ProbeAdmitted { claim, .. } = reading else {
        panic!("premise: the re-probe is granted, got {reading:?}");
    };
    ProbeAdmission {
        state_key: LANE.into(),
        learned_key: LANE.into(),
        feature: FEATURE.into(),
        provider_kind: KIND,
        admission: router.probe_admission_at(generation),
        claim,
    }
}

fn held(router: &Router) -> Option<ProbeClaimId> {
    router
        .learned_capabilities
        .held_claim_for_tests(LANE, FEATURE, KIND)
}

/// What drops the first request's claim so a later request can claim again.
#[derive(Debug, Clone, Copy)]
enum Interruption {
    /// The operator override governing the key changed at a reload.
    OverrideExpiry,
    /// The negative was cleared, the capability was verified working, and a
    /// self-identifying rejection then replaced that positive with a new
    /// negative.
    Relearn,
}

const INTERRUPTIONS: [Interruption; 2] = [Interruption::OverrideExpiry, Interruption::Relearn];

/// Apply `interruption` and return when the entry is lapsed again.
fn interrupt(router: &Router, interruption: Interruption, at: Instant) -> Instant {
    let registry = &router.learned_capabilities;
    match interruption {
        Interruption::OverrideExpiry => {
            assert!(matches!(
                registry.expire_keyed_in_generation(
                    router.registry_generation(),
                    LANE,
                    FEATURE,
                    KIND,
                    at,
                ),
                GenerationOutcome::Applied { value: true, .. }
            ));
            at
        }
        Interruption::Relearn => {
            assert!(registry.remove_keyed(LANE, FEATURE, KIND));
            registry.observe_positive(LANE, FEATURE, KIND, EvidenceSource::Live, None, at);
            learn_negative(router, at)
        }
    }
}

/// How the first request lets go of its claim.
#[derive(Debug, Clone, Copy)]
enum Release {
    /// Its target guard drops: fallback, terminal error or cancellation.
    GuardDrop,
    /// Its target was never reached and the request's admission set drops.
    UnreachedSetDrop,
    /// The count-tokens walk settles its admissions as a transient up front.
    TransientSettlement,
    /// Its target answered with the same capability rejection.
    SameCapability,
}

const RELEASES: [Release; 4] = [
    Release::GuardDrop,
    Release::UnreachedSetDrop,
    Release::TransientSettlement,
    Release::SameCapability,
];

fn release(router: &Router, release: Release, admission: ProbeAdmission) {
    let registry = Arc::clone(&router.learned_capabilities);
    match release {
        Release::GuardDrop => drop(LearnedProbeGuard::armed(
            registry,
            vec![admission],
            "complete",
        )),
        Release::UnreachedSetDrop => {
            drop(ProbeAdmissionSet::new(
                registry,
                vec![admission],
                "complete",
            ));
        }
        Release::TransientSettlement => {
            let settled = registry.record_probe_outcome_admitted(
                admission.admission,
                admission.claim,
                &admission.learned_key,
                &admission.feature,
                admission.provider_kind,
                ProbeOutcome::OtherError,
                Instant::now(),
            );
            assert!(matches!(settled, Ok(GenerationOutcome::Applied { .. })));
        }
        Release::SameCapability => {
            let expected = if held(router) == Some(admission.claim) {
                SameCapabilitySettlement::Applied
            } else {
                SameCapabilitySettlement::HoldLost
            };
            let mut guard = LearnedProbeGuard::armed(registry, vec![admission], "complete");
            assert_eq!(guard.settle_same_capability(LANE, FEATURE, KIND), expected,);
        }
    }
}

#[test]
fn an_earlier_release_leaves_a_later_claim_held() {
    for interruption in INTERRUPTIONS {
        for path in RELEASES {
            // Arrange: R1 holds the claim, the interruption drops it, R2 claims.
            let router = publish(&Router::new(config(true)), true);
            let probe_at = learn_negative(&router, Instant::now());
            let first = claim(&router, probe_at);
            let again = interrupt(&router, interruption, probe_at);
            let second = claim(&router, again);
            let case = format!("{interruption:?} {path:?}");
            assert_ne!(
                first.claim, second.claim,
                "{case}: a later grant gets a new id"
            );

            // Act
            release(&router, path, first);
            let (third, _) = read(&router, again);

            // Assert
            assert_eq!(held(&router), Some(second.claim), "{case}: R2 still holds");
            assert!(
                !matches!(third, BetaLaneReading::ProbeAdmitted { .. }),
                "{case}: a third request must not be granted the slot, got {third:?}",
            );
        }
    }
}

/// Who holds the re-probe when the first request's refusal arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// The first request still does.
    First,
    /// An override change dropped its hold and nobody claimed since.
    Nobody,
    /// Another request claimed the re-probe and is still out.
    Another,
    /// Another request claimed the re-probe and was refused.
    AnotherSettled,
}

/// Everything the registry stores for the entry, its version included.
fn stored(router: &Router) -> String {
    let registry = &router.learned_capabilities;
    format!(
        "{:?} at {}",
        registry.export_entries(),
        registry.resident_incarnation_for_tests(LANE, FEATURE, KIND),
    )
}

/// A refusal backs the entry off, and reports a negative to persist, only for
/// the request that still holds the re-probe. Any other late refusal leaves the
/// entry exactly as it was, so a dropped hold stays due for the next request.
#[test]
fn a_refusal_backs_the_entry_off_only_while_its_request_holds_the_reprobe() {
    for (holder, is_backed_off, is_next_granted) in [
        (Holder::First, true, false),
        (Holder::Nobody, false, true),
        (Holder::Another, false, false),
        (Holder::AnotherSettled, false, false),
    ] {
        // Arrange
        let router = publish(&Router::new(config(true)), true);
        let probe_at = learn_negative(&router, Instant::now());
        let first = claim(&router, probe_at);
        if holder != Holder::First {
            interrupt(&router, Interruption::OverrideExpiry, probe_at);
        }
        if matches!(holder, Holder::Another | Holder::AnotherSettled) {
            let second = claim(&router, probe_at);
            if holder == Holder::AnotherSettled {
                release(&router, Release::SameCapability, second);
            }
        }
        let before = stored(&router);
        let mut guard = LearnedProbeGuard::armed(
            Arc::clone(&router.learned_capabilities),
            vec![first],
            "complete",
        );

        // Act
        let (_, refused) = guard.settle_refused(LANE, FEATURE, KIND);

        // Assert
        assert_eq!(
            refused.map(|applied| applied.value.observations),
            is_backed_off.then_some(2),
            "{holder:?}: the negative reported",
        );
        let after = stored(&router);
        assert_eq!(
            after != before,
            is_backed_off,
            "{holder:?}: {before} -> {after}"
        );
        let (next, _) = read(&router, probe_at);
        assert_eq!(
            matches!(next, BetaLaneReading::ProbeAdmitted { .. }),
            is_next_granted,
            "{holder:?}: the next request read {next:?}",
        );
    }
}

/// A settlement refused because learning was disabled releases its claim; when
/// that claim was dropped and another request claimed since, the later claim
/// stays held.
#[test]
fn a_refused_settlement_after_a_disable_leaves_a_later_claim_held() {
    for interruption in INTERRUPTIONS {
        for outcome in [ProbeOutcome::Success, ProbeOutcome::SameCapabilityRejection] {
            // Arrange
            let admitting = publish(&Router::new(config(true)), true);
            let probe_at = learn_negative(&admitting, Instant::now());
            let first = claim(&admitting, probe_at);
            let disabled = publish(&admitting, false);
            let reenabled = publish(&disabled, true);
            let again = interrupt(&reenabled, interruption, probe_at);
            let second = claim(&reenabled, again);
            let case = format!("{interruption:?} {outcome:?}");

            // Act
            let settled = reenabled
                .learned_capabilities
                .record_probe_outcome_admitted(
                    first.admission,
                    first.claim,
                    LANE,
                    FEATURE,
                    KIND,
                    outcome,
                    again,
                );
            let (third, _) = read(&reenabled, again);

            // Assert
            assert!(settled.is_err(), "{case}: the settlement is refused");
            assert_eq!(
                held(&reenabled),
                Some(second.claim),
                "{case}: R2 still holds"
            );
            assert!(
                !matches!(third, BetaLaneReading::ProbeAdmitted { .. }),
                "{case}: a third request must not be granted the slot, got {third:?}",
            );
        }
    }
}

/// The paired control: the same releases by the request that holds the claim
/// free the slot, so the assertions above can tell a held claim from a freed
/// one.
#[test]
fn the_holders_release_frees_the_slot_for_the_next_request() {
    for interruption in INTERRUPTIONS {
        for path in RELEASES {
            // Arrange
            let router = publish(&Router::new(config(true)), true);
            let probe_at = learn_negative(&router, Instant::now());
            let first = claim(&router, probe_at);
            let again = interrupt(&router, interruption, probe_at);
            let second = claim(&router, again);
            let case = format!("{interruption:?} {path:?}");
            assert_ne!(first.claim, second.claim, "{case}");

            // Act
            release(&router, path, second);
            let after = match path {
                // A same-capability rejection backs the negative off first.
                Release::SameCapability => again + DECAY * 4,
                _ => again,
            };
            let (third, _) = read(&router, after);

            // Assert
            assert!(
                matches!(third, BetaLaneReading::ProbeAdmitted { .. }),
                "{case}: the next request is granted the re-probe, got {third:?}",
            );
        }
    }
}

/// A request admitted before a disable whose drop lands after learning is on
/// again releases its own claim: nothing else claimed, so nothing is stranded.
#[test]
fn a_claim_from_before_a_disable_released_after_re_enable_frees_the_slot() {
    for path in [Release::GuardDrop, Release::UnreachedSetDrop] {
        // Arrange
        let admitting = publish(&Router::new(config(true)), true);
        let probe_at = learn_negative(&admitting, Instant::now());
        let first = claim(&admitting, probe_at);
        let disabled = publish(&admitting, false);
        let reenabled = publish(&disabled, true);

        // Act
        release(&reenabled, path, first);
        let (next, _) = read(&reenabled, probe_at);

        // Assert
        assert!(
            matches!(next, BetaLaneReading::ProbeAdmitted { .. }),
            "{path:?}: the next enabled request is granted the re-probe, got {next:?}",
        );
    }
}

/// A claim granted after an expiry still keeps an operator purge out until it
/// settles.
#[test]
fn a_purge_on_a_reclaimed_entry_stays_busy_after_the_earlier_release() {
    // Arrange
    let router = publish(&Router::new(config(true)), true);
    let probe_at = learn_negative(&router, Instant::now());
    let first = claim(&router, probe_at);
    let again = interrupt(&router, Interruption::OverrideExpiry, probe_at);
    let _second = claim(&router, again);
    release(&router, Release::GuardDrop, first);

    // Act
    let purge = router.learned_capabilities.prepare_purge(
        router.registry_generation(),
        LANE,
        FEATURE,
        KIND,
    );

    // Assert
    assert!(
        matches!(purge, crate::learned_capability::PurgePreparation::Busy),
        "got {purge:?}",
    );
}
