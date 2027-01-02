//! Which evidence may move the re-check deadline of a resident negative.
//!
//! A negative with routing authority (an explicit rejection, or one a probe
//! confirmed) is renewed only by evidence that has routing authority itself. A
//! live suspicion read off a response changes nothing on it, so the lane comes
//! up for its re-check exactly when the last real refusal said it would.
//! Every instant is passed in; nothing here reads the wall clock twice.

use super::*;

use routectl_core::capability::SCHEMA_MISMATCH;

const LANE: &str = "p1#wire-1";
const CAPABILITY: &str = "structured_output";
const KIND: &str = "openai-compat";
const HOUR: Duration = Duration::from_hours(1);
const TICK: Duration = Duration::from_nanos(1);
const DEFAULT_DECAY: Duration = Duration::from_hours(48);
const SHORT_DECAY: Duration = Duration::from_hours(6);

type Evidence = NegativeEvidence<'static>;

const fn evidence(
    tier: SignalTier,
    phase: FailurePhase,
    source: EvidenceSource,
    evidence_class: Option<&'static str>,
) -> Evidence {
    NegativeEvidence {
        tier,
        phase,
        source,
        evidence_class,
    }
}

/// The suspicion a served reply without the requested capability yields.
const SUSPICION: Evidence = evidence(
    SignalTier::Inferred,
    FailurePhase::F3,
    EvidenceSource::Live,
    Some(SCHEMA_MISMATCH),
);
const EXPLICIT: Evidence = evidence(
    SignalTier::SelfIdentifying,
    FailurePhase::F1,
    EvidenceSource::Live,
    None,
);
const PROBE_CONFIRMED: Evidence = evidence(
    SignalTier::SelfIdentifying,
    FailurePhase::F3,
    EvidenceSource::Probe,
    Some(SCHEMA_MISMATCH),
);
const INFERRED_REJECTION: Evidence = evidence(
    SignalTier::Inferred,
    FailurePhase::F1,
    EvidenceSource::Live,
    None,
);

fn registry(decay: Duration) -> LearnedCapabilityRegistry {
    LearnedCapabilityRegistry::new(decay, HOUR, DEFAULT_MAX_ENTRIES)
}

fn observe(reg: &LearnedCapabilityRegistry, evidence: Evidence, at: Instant) -> ObserveOutcome {
    let key = LearnKey {
        state_key: LANE,
        feature_key_raw: CAPABILITY,
        provider_kind: KIND,
    };
    reg.observe(key, evidence, at)
        .expect("a catalog key is not refused")
}

fn state(reg: &LearnedCapabilityRegistry, at: Instant) -> NegativeState {
    reg.negative_state(LANE, CAPABILITY, KIND, at)
}

fn decision(reg: &LearnedCapabilityRegistry, at: Instant) -> RoutingDecision {
    reg.acting_negative_for(LANE, CAPABILITY, KIND, at)
}

fn deadline(reg: &LearnedCapabilityRegistry) -> Instant {
    reg.snapshot()[0].expires_at
}

/// Every stored field of the one resident entry, the probe slot and the
/// refused re-check count included.
fn whole_entry(reg: &LearnedCapabilityRegistry) -> String {
    let entries = reg.export_entries();
    assert_eq!(entries.len(), 1, "premise: one resident entry");
    format!("{:#?}", entries[0])
}

#[test]
fn a_suspicion_leaves_every_field_of_an_authoritative_negative_as_it_was() {
    // (name, seeding that returns when the suspicion lands)
    type Seed = fn(&LearnedCapabilityRegistry, Instant) -> Instant;
    let rows: [(&str, Seed); 7] = [
        ("explicit rejection", |reg, t0| {
            observe(reg, EXPLICIT, t0);
            t0 + HOUR * 47
        }),
        ("feature-naming rejection", |reg, t0| {
            let f2 = NegativeEvidence {
                phase: FailurePhase::F2,
                ..EXPLICIT
            };
            observe(reg, f2, t0);
            t0 + HOUR * 47
        }),
        ("probe-confirmed absence", |reg, t0| {
            observe(reg, PROBE_CONFIRMED, t0);
            t0 + HOUR * 47
        }),
        ("corroborated inferred rejection", |reg, t0| {
            observe(reg, INFERRED_REJECTION, t0);
            observe(reg, INFERRED_REJECTION, t0);
            t0 + HOUR * 47
        }),
        ("uncorroborated inferred rejection", |reg, t0| {
            observe(reg, INFERRED_REJECTION, t0);
            t0 + HOUR / 2
        }),
        ("backed off after a refused re-check", |reg, t0| {
            observe(reg, EXPLICIT, t0);
            let due = t0 + DEFAULT_DECAY;
            assert_eq!(decision(reg, due), RoutingDecision::ProbeAdmitted);
            reg.record_probe_outcome(
                LANE,
                CAPABILITY,
                KIND,
                ProbeOutcome::SameCapabilityRejection,
                due,
            );
            due + HOUR
        }),
        ("lapsed with its re-check in flight", |reg, t0| {
            observe(reg, EXPLICIT, t0);
            let due = t0 + DEFAULT_DECAY;
            assert_eq!(decision(reg, due), RoutingDecision::ProbeAdmitted);
            due + HOUR
        }),
    ];

    for (name, seed) in rows {
        // Arrange
        let reg = registry(DEFAULT_DECAY);
        let at = seed(&reg, Instant::now());
        let before = whole_entry(&reg);

        for repeat in 1..=3u32 {
            // Act
            let outcome = observe(&reg, SUSPICION, at + Duration::from_mins(1) * repeat);

            // Assert
            assert_eq!(whole_entry(&reg), before, "{name}: suspicion {repeat}");
            assert_eq!(
                outcome,
                ObserveOutcome::SuppressedByNegative,
                "{name}: suspicion {repeat}",
            );
        }
    }
}

#[test]
fn a_suspicion_an_hour_before_the_deadline_does_not_move_the_recheck() {
    let refusals = [("explicit", EXPLICIT), ("probe-confirmed", PROBE_CONFIRMED)];
    for (name, refusal) in refusals {
        for decay in [DEFAULT_DECAY, SHORT_DECAY] {
            for suspicions in [0u32, 1, 3] {
                // Arrange
                let row = format!("{name}, decay {decay:?}, {suspicions} suspicions");
                let t0 = Instant::now();
                let reg = registry(decay);
                observe(&reg, refusal, t0);
                let due = t0 + decay;
                let just_before = t0 + decay.saturating_sub(TICK);
                let an_hour_before = t0 + decay.saturating_sub(HOUR);

                // Act
                for n in 0..suspicions {
                    observe(&reg, SUSPICION, an_hour_before + Duration::from_mins(1) * n);
                }

                // Assert: refused until the deadline, then the first request
                // at it is the re-check and a concurrent one still routes away.
                let away = RoutingDecision::RouteAway {
                    signal: refusal.tier,
                    phase: refusal.phase,
                };
                assert_eq!(
                    [just_before, due, due + TICK].map(|at| state(&reg, at)),
                    [
                        NegativeState::Acting,
                        NegativeState::Lapsed,
                        NegativeState::Lapsed,
                    ],
                    "{row}",
                );
                assert_eq!(
                    [just_before, due, due].map(|at| decision(&reg, at)),
                    [away, RoutingDecision::ProbeAdmitted, away],
                    "{row}",
                );
            }
        }
    }
}

#[test]
fn a_fresh_rejection_renews_the_deadline_from_when_it_arrived() {
    let rows = [
        ("explicit on explicit", EXPLICIT, EXPLICIT),
        ("explicit on probe-confirmed", PROBE_CONFIRMED, EXPLICIT),
        ("probe on explicit", EXPLICIT, PROBE_CONFIRMED),
        (
            "inferred rejection on explicit",
            EXPLICIT,
            INFERRED_REJECTION,
        ),
    ];
    for (name, refusal, fresh) in rows {
        for decay in [DEFAULT_DECAY, SHORT_DECAY] {
            // Arrange
            let t0 = Instant::now();
            let reg = registry(decay);
            observe(&reg, refusal, t0);
            let renewed_at = t0 + decay.saturating_sub(HOUR);

            // Act
            let outcome = observe(&reg, fresh, renewed_at);
            observe(&reg, SUSPICION, renewed_at + HOUR);

            // Assert
            assert_eq!(outcome, ObserveOutcome::Acting, "{name}, decay {decay:?}");
            assert_eq!(
                deadline(&reg),
                renewed_at + decay,
                "{name}, decay {decay:?}"
            );
        }
    }
}

#[test]
fn suspicions_alone_still_corroborate_and_refresh_each_other() {
    // Arrange
    let t0 = Instant::now();
    let reg = registry(DEFAULT_DECAY);

    // Act
    let outcomes = [t0, t0 + HOUR / 2, t0 + HOUR * 47]
        .map(|at| (observe(&reg, SUSPICION, at), deadline(&reg)));

    // Assert
    assert_eq!(
        outcomes,
        [
            (ObserveOutcome::Pending, t0),
            (ObserveOutcome::Acting, t0 + HOUR / 2 + DEFAULT_DECAY),
            (ObserveOutcome::Acting, t0 + HOUR * 47 + DEFAULT_DECAY),
        ],
    );
    assert_eq!(reg.snapshot()[0].observations, 3);
    assert_eq!(decision(&reg, t0 + HOUR * 47), RoutingDecision::Allow);
}
