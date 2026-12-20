//! The two sidecars beside the shared registry that a settlement refused by
//! a disable must leave alone: the value a field commit would retire, and a
//! canary's settlement (its suspension, its charge to the wrong-repair alarm,
//! and its claim). Driven on the field facade directly, so each refusal is
//! pinned at the call that makes it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use routectl_core::capability::SignalTier;

use super::{ANTHROPIC_BASE, ANTHROPIC_KIND, CEILING_PATH, DROP_PATH, negative};
use crate::VerdictValue;
use crate::field_verdict::{FieldVerdictKey, FieldVerdictRegistry};
use crate::learned_capability::{DEFAULT_MAX_ENTRIES, LearnedCapabilityRegistry};

fn facade() -> FieldVerdictRegistry {
    FieldVerdictRegistry::new(Arc::new(LearnedCapabilityRegistry::new(
        Duration::from_hours(48),
        Duration::from_hours(1),
        DEFAULT_MAX_ENTRIES,
    )))
}

fn facade_key(path: &str) -> FieldVerdictKey {
    FieldVerdictKey::new(
        &crate::state_key::StateKey::fixture("t"),
        path,
        ANTHROPIC_KIND,
    )
    .expect("a qualified path mints a key")
}

fn plant_on(reg: &FieldVerdictRegistry, key: &FieldVerdictKey, expires_at: Instant) -> u64 {
    reg.learned().import_entries(vec![negative(
        key.state_key(),
        key.capability_key().to_string(),
        key.provider_kind(),
        expires_at,
    )]);
    reg.learned().resident_incarnation_for_tests(
        key.state_key(),
        key.capability_key(),
        key.provider_kind(),
    )
}

/// A lapsed ceiling verdict recorded at one value, re-learned at another by a
/// repair admitted before a disable: the refused commit retires nothing, so
/// the resident verdict keeps its value and its canary state.
#[test]
fn a_refused_commit_of_a_new_value_keeps_the_resident_value_and_canary_state() {
    for closed in [true, false] {
        // Arrange
        let label = format!("closed={closed}");
        let reg = facade();
        let key = facade_key(CEILING_PATH);
        let incarnation = plant_on(&reg, &key, Instant::now());
        reg.seed_value_from_rebuild(&key, incarnation, Some(VerdictValue::Ceiling(64_000)));
        reg.canaries()
            .seed_from_rebuild(&key, incarnation, 3, false);
        let canary_before = reg.canaries().snapshot(&key);
        let stamp = reg.learned().current_admission_for_tests();
        let guard = reg
            .admit_provisional_as(&key, ANTHROPIC_BASE, stamp, Instant::now())
            .admitted()
            .expect("premise: a lapsed verdict admits one repair");
        if closed {
            reg.learned().close_learning_lifetime();
        }

        // Act
        let learned = guard.commit(
            SignalTier::SelfIdentifying,
            Some(VerdictValue::Ceiling(32_000)),
            400,
            Vec::new(),
            Instant::now(),
        );

        // Assert
        if !closed {
            assert!(learned.is_some(), "{label}: control: the commit lands");
            assert_eq!(
                reg.canaries().snapshot(&key).map(|s| s.confirmations),
                None,
                "{label}: control: the value change retired the canary state",
            );
            continue;
        }
        assert!(learned.is_none(), "{label}: nothing learned");
        assert_eq!(
            reg.canaries().snapshot(&key),
            canary_before,
            "{label}: the canary state is untouched",
        );
        assert_eq!(
            reg.verdict_value(&key, incarnation),
            Some(VerdictValue::Ceiling(64_000)),
            "{label}: the resident verdict keeps its value",
        );
        assert_eq!(
            reg.learned().resident_incarnation_for_tests(
                key.state_key(),
                key.capability_key(),
                key.provider_kind(),
            ),
            incarnation,
            "{label}: the verdict itself is untouched",
        );
    }
}

// ---------------------------------------------------------------------------
// A canary disproof against a concurrent disable
// ---------------------------------------------------------------------------

/// An acting, pre-flight eligible verdict with one repaired request charged
/// to it, and the canary claim a disproof settles.
fn eligible_with_charge(reg: &FieldVerdictRegistry, key: &FieldVerdictKey) -> u64 {
    let incarnation = plant_on(reg, key, Instant::now() + Duration::from_hours(1));
    reg.canaries().acknowledge_confirmation(key, incarnation, 1);
    drop(reg.canaries().begin_modified_request(key, incarnation));
    incarnation
}

/// A disable publication that starts while a disproof settles waits for it,
/// so the disproof lands whole under the lifetime it checked. A disproof that
/// starts after the disable settles nothing: no suspension, no charge to the
/// wrong-repair alarm, and its claim is free again.
#[test]
fn a_canary_disproof_and_a_disable_are_ordered_never_interleaved() {
    // Arrange: a disproof whose settlement tries to close the lifetime.
    let reg = Arc::new(facade());
    let key = facade_key(DROP_PATH);
    let incarnation = eligible_with_charge(&reg, &key);
    let stamp = reg.learned().current_admission_for_tests();
    let closed_inside: Arc<Mutex<Option<Option<u64>>>> = Arc::default();
    {
        let (learned, slot) = (Arc::clone(reg.learned_arc()), Arc::clone(&closed_inside));
        reg.set_canary_settle_pause_hook(Box::new(move || {
            *slot.lock() = Some(learned.try_close_learning_lifetime());
        }));
    }
    let claim = reg
        .canaries()
        .claim_due_canary(&key, incarnation)
        .expect("premise: the canary claims");

    // Act
    let held = reg.record_canary_disproof(&key, claim, stamp);
    let close_attempt = closed_inside.lock().take().expect("the hook ran");
    let charged_once = reg.canaries().disproved_requests_total();
    reg.learned().close_learning_lifetime();
    let relearned = plant_on(&reg, &key, Instant::now() + Duration::from_hours(1));
    reg.canaries().seed_from_rebuild(&key, relearned, 1, false);
    drop(reg.canaries().begin_modified_request(&key, relearned));
    let before_late = reg.canaries().snapshot(&key);
    let late_claim = reg
        .canaries()
        .claim_due_canary(&key, relearned)
        .expect("premise: the relearned verdict claims a canary");
    let late = reg.record_canary_disproof(&key, late_claim, stamp);

    // Assert
    assert_eq!(
        close_attempt, None,
        "the close cannot start while the disproof holds the guard",
    );
    assert!(held.is_some(), "the disproof that held the guard clears");
    assert_eq!(charged_once, 1, "its one repaired request is charged");
    assert!(late.is_none(), "the late disproof clears nothing");
    let after_late = reg.canaries().snapshot(&key).expect("still resident");
    assert!(!after_late.preflight_suspended, "nothing suspended");
    assert_eq!(
        after_late.last_outcome,
        before_late.and_then(|s| s.last_outcome)
    );
    assert_eq!(
        reg.canaries().disproved_requests_total(),
        charged_once,
        "the late disproof charges nothing",
    );
    assert!(
        reg.canaries().claim_due_canary(&key, relearned).is_some(),
        "the late claim is released",
    );
    assert_eq!(
        reg.learned().snapshot().len(),
        1,
        "the relearned verdict stays"
    );
}

/// A canary confirmation admitted before a disable and settled after it
/// records nothing and settles nothing, not even inconclusive: the cadence,
/// the tally and the last outcome stay as they were, and the claim is free.
#[test]
fn a_closed_canary_confirmation_releases_its_claim_without_settling() {
    // Arrange
    let reg = facade();
    let key = facade_key(DROP_PATH);
    let incarnation = eligible_with_charge(&reg, &key);
    let stamp = reg.learned().current_admission_for_tests();
    let claim = reg
        .canaries()
        .claim_due_canary(&key, incarnation)
        .expect("premise: the canary claims");
    let before = reg.canaries().snapshot(&key).expect("resident");
    let rows_before = reg.learned().snapshot();
    reg.learned().close_learning_lifetime();

    // Act
    let confirmed = reg.record_canary_confirmation(
        &key,
        claim,
        stamp,
        SignalTier::SelfIdentifying,
        400,
        Vec::new(),
        Instant::now(),
    );

    // Assert
    assert!(confirmed.is_none(), "nothing confirmed");
    let after = reg.canaries().snapshot(&key).expect("resident");
    assert_eq!(
        after.last_outcome, before.last_outcome,
        "no outcome recorded"
    );
    assert_eq!(after.cadence, before.cadence, "no new interval scheduled");
    assert_eq!(
        after.modified_since_confirmation, before.modified_since_confirmation,
        "the tally is neither vouched nor dropped",
    );
    assert!(!after.canary_claimed, "the claim is released");
    assert_eq!(
        reg.learned().snapshot(),
        rows_before,
        "the verdict is untouched"
    );
}
