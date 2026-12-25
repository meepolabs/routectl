//! The learning admission lifetime at the registry: every stamped teaching
//! door applies under a current stamp and is refused under a closed one,
//! refusing without consuming an incarnation, moving a seed-clear marker or
//! changing an entry; and the close is atomic with an operation in progress.

use super::*;
use crate::beta_capability::beta_capability_key;
use crate::field_verdict::FieldVerdictKey;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};

const DECAY: Duration = Duration::from_hours(1);
const WINDOW: Duration = Duration::from_hours(1);
const LANE: &str = "bed#upstream";
const KIND: &str = "bedrock";
const FLAG: &str = "fx-door";

fn registry() -> LearnedCapabilityRegistry {
    let reg = LearnedCapabilityRegistry::new(DECAY, WINDOW, DEFAULT_MAX_ENTRIES);
    reg.set_seed_scope(BetaSeedScope::new(KIND, &[FLAG]));
    reg
}

fn beta() -> String {
    beta_capability_key(FLAG).expect("well-formed flag")
}

fn field_key() -> FieldVerdictKey {
    FieldVerdictKey::new(
        &crate::state_key::StateKey::fixture("bed"),
        "temperature",
        "anthropic-api",
    )
    .expect("a qualified path mints a key")
}

fn learn_key(feature: &str) -> LearnKey<'_> {
    LearnKey {
        state_key: LANE,
        feature_key_raw: feature,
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

/// A resident acting negative on `feature`, with its re-probe slot claimed.
fn claimed_negative(reg: &LearnedCapabilityRegistry, feature: &str, at: Instant) -> Instant {
    reg.observe(learn_key(feature), f1(), at);
    let probe_at = at + DECAY + Duration::from_secs(1);
    assert_eq!(
        reg.acting_negative_for(LANE, feature, KIND, probe_at),
        RoutingDecision::ProbeAdmitted,
        "premise: the probe slot is claimed",
    );
    probe_at
}

/// The claim holding `feature`'s re-probe slot.
fn held_claim(reg: &LearnedCapabilityRegistry, feature: &str) -> ProbeClaimId {
    reg.held_claim_for_tests(LANE, feature, KIND)
        .expect("premise: the slot is claimed")
}

/// Every stamped teaching door, each with the state it starts from.
#[derive(Debug, Clone, Copy)]
enum Door {
    Observe,
    ObserveCounted,
    ObserveFieldVerdict,
    ObservePositive,
    AcceptedBeta,
    RemoveKeyed,
    RemoveFieldVerdict,
    ProbeSuccess,
    ProbeSameCapability,
}

const DOORS: [Door; 9] = [
    Door::Observe,
    Door::ObserveCounted,
    Door::ObserveFieldVerdict,
    Door::ObservePositive,
    Door::AcceptedBeta,
    Door::RemoveKeyed,
    Door::RemoveFieldVerdict,
    Door::ProbeSuccess,
    Door::ProbeSameCapability,
];

/// Prepare the starting state for `door` and return the time to call it at.
fn arrange(reg: &LearnedCapabilityRegistry, door: Door, t0: Instant) -> Instant {
    match door {
        Door::Observe
        | Door::ObserveCounted
        | Door::ObservePositive
        | Door::ObserveFieldVerdict => t0,
        Door::AcceptedBeta | Door::ProbeSuccess | Door::ProbeSameCapability => {
            claimed_negative(reg, &beta(), t0)
        }
        Door::RemoveKeyed => {
            reg.observe(learn_key("web_search"), f1(), t0);
            t0
        }
        Door::RemoveFieldVerdict => {
            reg.observe_field_verdict(&field_key(), f1(), t0);
            t0
        }
    }
}

/// Call `door` under `admission`; `true` when it was refused as closed.
fn call(
    reg: &LearnedCapabilityRegistry,
    door: Door,
    admission: LearningAdmission,
    now: Instant,
) -> bool {
    let beta = beta();
    let fk = field_key();
    match door {
        Door::Observe => reg
            .observe_admitted(admission, learn_key("web_search"), f1(), now)
            .is_err(),
        Door::ObserveCounted => reg
            .observe_counted_admitted(admission, learn_key("web_search"), f1(), now)
            .is_err(),
        Door::ObserveFieldVerdict => reg
            .observe_field_verdict_admitted(admission, &fk, f1(), now)
            .is_err(),
        Door::ObservePositive => reg
            .observe_positive_admitted(
                admission,
                learn_key("structured_output"),
                EvidenceSource::Live,
                Some("schema_conformant"),
                now,
            )
            .is_err(),
        Door::AcceptedBeta => reg
            .observe_accepted_beta_admitted(admission, LANE, &beta, KIND, now)
            .is_err(),
        Door::RemoveKeyed => reg
            .remove_keyed_admitted(admission, LANE, "web_search", KIND)
            .is_err(),
        Door::RemoveFieldVerdict => reg.remove_field_verdict_admitted(admission, &fk).is_err(),
        Door::ProbeSuccess => reg
            .record_probe_outcome_admitted(
                admission,
                held_claim(reg, &beta),
                LANE,
                &beta,
                KIND,
                ProbeOutcome::Success,
                now,
            )
            .is_err(),
        Door::ProbeSameCapability => reg
            .record_probe_outcome_admitted(
                admission,
                held_claim(reg, &beta),
                LANE,
                &beta,
                KIND,
                ProbeOutcome::SameCapabilityRejection,
                now,
            )
            .is_err(),
    }
}

/// What a test can observe of the registry, minus the probe slot.
fn observable(reg: &LearnedCapabilityRegistry) -> (Vec<String>, u64, Vec<String>) {
    let entries = reg
        .snapshot()
        .into_iter()
        .map(|e| {
            format!(
                "{}|{}|{:?}|{}|{:?}",
                e.state_key, e.feature_key, e.verdict, e.observations, e.expires_at
            )
        })
        .collect();
    let markers = reg
        .seed_clear_snapshot()
        .into_iter()
        .map(|m| m.feature_key)
        .collect();
    (entries, *reg.next_incarnation.read(), markers)
}

#[test]
fn every_stamped_door_applies_under_a_current_stamp() {
    for door in DOORS {
        // Arrange
        let reg = registry();
        let now = arrange(&reg, door, Instant::now());
        let before = observable(&reg);

        // Act
        let refused = call(&reg, door, reg.current_admission_for_tests(), now);

        // Assert: accepted, and it changed what it teaches.
        assert!(!refused, "{door:?}: a current stamp is accepted");
        assert_ne!(
            observable(&reg),
            before,
            "{door:?}: the door changed learned state"
        );
    }
}

#[test]
fn every_stamped_door_refuses_a_closed_stamp_and_changes_nothing() {
    for door in DOORS {
        // Arrange: a stamp taken before a disable publication closed it.
        let reg = registry();
        let now = arrange(&reg, door, Instant::now());
        let stamp = reg.current_admission_for_tests();
        reg.close_learning_lifetime();
        let before = observable(&reg);

        // Act
        let refused = call(&reg, door, stamp, now);

        // Assert: refused, with no entry, incarnation or marker change.
        assert!(refused, "{door:?}: a closed stamp is refused");
        assert_eq!(observable(&reg), before, "{door:?}: nothing moved");
    }
}

#[test]
fn a_refused_probe_settlement_frees_the_slot_for_a_later_admission() {
    for outcome in [ProbeOutcome::Success, ProbeOutcome::SameCapabilityRejection] {
        // Arrange
        let reg = registry();
        let probe_at = claimed_negative(&reg, "web_search", Instant::now());
        let stamp = reg.current_admission_for_tests();
        reg.close_learning_lifetime();

        // Act
        let settled = reg.record_probe_outcome_admitted(
            stamp,
            held_claim(&reg, "web_search"),
            LANE,
            "web_search",
            KIND,
            outcome,
            probe_at,
        );

        // Assert: refused, the verdict stays, and the slot is free again.
        assert_eq!(settled, Err(LearningClosed), "{outcome:?}: refused");
        assert_eq!(reg.snapshot().len(), 1, "{outcome:?}: the verdict stays");
        assert_eq!(
            reg.acting_negative_for(LANE, "web_search", KIND, probe_at),
            RoutingDecision::ProbeAdmitted,
            "{outcome:?}: the next request is granted the re-probe",
        );
    }
}

#[test]
fn an_other_error_release_applies_under_a_closed_stamp() {
    // Arrange
    let reg = registry();
    let probe_at = claimed_negative(&reg, "web_search", Instant::now());
    let stamp = reg.current_admission_for_tests();
    reg.close_learning_lifetime();

    // Act
    let released = reg.record_probe_outcome_admitted(
        stamp,
        held_claim(&reg, "web_search"),
        LANE,
        "web_search",
        KIND,
        ProbeOutcome::OtherError,
        probe_at,
    );

    // Assert
    assert!(matches!(released, Ok(GenerationOutcome::Applied { .. })));
    assert_eq!(
        reg.acting_negative_for(LANE, "web_search", KIND, probe_at),
        RoutingDecision::ProbeAdmitted,
    );
}

#[test]
fn a_stamp_minted_after_the_close_is_accepted() {
    // Arrange
    let reg = registry();
    reg.close_learning_lifetime();

    // Act
    let outcome = reg.observe_admitted(
        reg.current_admission_for_tests(),
        learn_key("web_search"),
        f1(),
        Instant::now(),
    );

    // Assert
    assert!(matches!(outcome, Ok(GenerationOutcome::Applied { .. })));
}

/// A close that starts while a stamped mutation holds the guard waits for it,
/// so the mutation lands under the lifetime it validated; a mutation that
/// starts after the close is refused.
#[test]
fn closing_the_lifetime_waits_for_a_stamped_mutation_in_progress() {
    // Arrange: pause inside the guarded op and start a close on a sibling.
    let reg = Arc::new(registry());
    let stamp = reg.current_admission_for_tests();
    let closer: Arc<std::sync::Mutex<Option<std::thread::JoinHandle<u64>>>> = Arc::default();
    let closed_during_pause = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (reg_for_hook, closer, closed) = (
            Arc::clone(&reg),
            Arc::clone(&closer),
            Arc::clone(&closed_during_pause),
        );
        reg.set_generation_pause_hook(Box::new(move || {
            let (sibling_reg, sibling_closed) = (Arc::clone(&reg_for_hook), Arc::clone(&closed));
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let handle = std::thread::spawn(move || {
                started_tx.send(()).expect("signal start");
                let lifetime = sibling_reg.close_learning_lifetime();
                sibling_closed.store(true, std::sync::atomic::Ordering::SeqCst);
                lifetime
            });
            started_rx.recv().expect("sibling started");
            std::thread::sleep(Duration::from_millis(100));
            *closer.lock().expect("closer slot") = Some(handle);
        }));
    }

    // Act
    let first = reg.observe_admitted(stamp, learn_key("web_search"), f1(), Instant::now());
    let closed_while_held = closed_during_pause.load(std::sync::atomic::Ordering::SeqCst);
    let handle = closer
        .lock()
        .expect("closer slot")
        .take()
        .expect("sibling spawned");
    handle.join().expect("closer joins");
    *reg.pause_hook.lock() = None;
    let second = reg.observe_admitted(stamp, learn_key("web_search"), f1(), Instant::now());

    // Assert
    assert!(
        !closed_while_held,
        "the close waits while the mutation holds the guard"
    );
    assert!(
        matches!(first, Ok(GenerationOutcome::Applied { .. })),
        "the held mutation lands"
    );
    assert_eq!(
        second,
        Err(LearningClosed),
        "a mutation after the close is refused"
    );
    assert_eq!(
        reg.snapshot()[0].observations,
        1,
        "only the first observation counted"
    );
}

/// A purge that reserved before its provider entry got another address: however
/// it ends, the old fact is gone and the key is free for the new address.
#[test]
fn a_purge_in_progress_does_not_keep_a_fact_across_an_address_change() {
    #[derive(Debug, Clone, Copy)]
    enum End {
        Committed,
        Failed,
        Abandoned,
    }
    const OWNED: &str = "p1#m";
    let key = LearnKey {
        state_key: OWNED,
        feature_key_raw: "web_search",
        provider_kind: KIND,
    };
    for end in [End::Committed, End::Failed, End::Abandoned] {
        // Arrange
        let reg = registry();
        reg.observe(key, f1(), Instant::now());
        let super::PurgePreparation::Reserved(lease) =
            reg.prepare_purge(reg.generation(), OWNED, "web_search", KIND)
        else {
            panic!("premise: the entry reserves");
        };

        // Act
        let change = reg.begin_addresses(&std::collections::BTreeSet::from(["p1"]));
        let mut removed = false;
        let events = routectl_testkit::capture_events(|| match end {
            End::Committed => removed = reg.finalize_purge(lease),
            End::Failed => reg.restore_purge(lease),
            End::Abandoned => drop(lease),
        });

        // Assert
        assert_eq!(change.dropped.len(), 1, "{end:?}");
        assert!(!removed, "{end:?}: the address change removed it");
        assert!(reg.snapshot().is_empty(), "{end:?}");
        assert!(
            events.iter().all(|e| e.level != tracing::Level::ERROR),
            "{end:?}: an expected end is no error",
        );
        let relearned =
            reg.observe_admitted(reg.current_admission_for_tests(), key, f1(), Instant::now());
        assert!(
            matches!(relearned, Ok(GenerationOutcome::Applied { .. })),
            "{end:?}: the lease is released",
        );
    }
}
