//! The first-opened age a status view dates an outage from: set when a
//! closed circuit opens, kept while it stays open however often it re-trips,
//! cleared with the circuit.

use super::*;

const SEC: Duration = Duration::from_secs(1);

fn gate(threshold: u32, cooldown: Duration) -> GateTuning {
    GateTuning {
        threshold: std::num::NonZeroU32::new(threshold)
            .map_or(BreakerThreshold::Disabled, BreakerThreshold::After),
        cooldown,
        rpm_limit: None,
    }
}

type Open = fn(&mut ProviderState, Instant);

/// The two ways a closed circuit opens: a failure-driven trip and a park.
const OPENINGS: [(&str, Open); 2] = [
    ("failure-driven trip", |s, t0| {
        assert_eq!(s.try_dispatch(t0), GateDecision::Allow);
        assert!(s.record_failure(t0, LastOutcome::Http5xx));
    }),
    ("forced park", |s, t0| s.force_open(t0, SEC)),
];

#[test]
fn a_closed_circuit_reads_no_first_opened_age() {
    let s = ProviderState::from_gate(gate(1, SEC));

    assert_eq!(s.gate_status(Instant::now()).first_opened_elapsed, None);
}

#[test]
fn a_failed_probe_keeps_the_first_opened_age_while_the_window_restarts() {
    for (row, open) in OPENINGS {
        // Arrange
        let mut s = ProviderState::from_gate(gate(1, SEC));
        let t0 = Instant::now();
        open(&mut s, t0);
        let t2 = t0 + 2 * SEC;
        assert_eq!(s.try_dispatch(t2), GateDecision::Allow, "{row}: the probe");

        // Act
        assert!(s.record_failure(t2, LastOutcome::Http5xx), "{row}");

        // Assert
        let half = SEC / 2;
        let status = s.gate_status(t2 + half);
        assert_eq!(status.circuit, CircuitPhase::Open, "{row}");
        assert_eq!(status.circuit_open_elapsed, Some(half), "{row}: re-tripped");
        assert_eq!(status.first_opened_elapsed, Some(2 * SEC + half), "{row}");
    }
}

/// A debit or a park landing on a circuit that is already open re-arms its
/// window but does not start a new outage.
#[test]
fn a_trip_or_park_on_an_open_circuit_keeps_the_first_opened_age() {
    type Again = fn(&mut ProviderState, Instant);
    let rows: [(&str, Again); 2] = [
        ("failure past the threshold", |s, at| {
            assert!(s.record_failure(at, LastOutcome::Http5xx));
        }),
        ("forced park", |s, at| s.force_open(at, SEC)),
    ];
    for (row, again) in rows {
        // Arrange
        let mut s = ProviderState::from_gate(gate(1, 10 * SEC));
        let t0 = Instant::now();
        assert_eq!(s.try_dispatch(t0), GateDecision::Allow);
        assert!(s.record_failure(t0, LastOutcome::Http5xx));

        // Act
        again(&mut s, t0 + 2 * SEC);

        // Assert
        let status = s.gate_status(t0 + 3 * SEC);
        assert_eq!(status.circuit_open_elapsed, Some(SEC), "{row}: re-armed");
        assert_eq!(status.first_opened_elapsed, Some(3 * SEC), "{row}");
    }
}

#[test]
fn a_success_clears_the_first_opened_age_and_the_next_trip_starts_anew() {
    // Arrange
    let mut s = ProviderState::from_gate(gate(1, SEC));
    let t0 = Instant::now();
    assert_eq!(s.try_dispatch(t0), GateDecision::Allow);
    assert!(s.record_failure(t0, LastOutcome::Http5xx));
    let t2 = t0 + 2 * SEC;
    assert_eq!(s.try_dispatch(t2), GateDecision::Allow);

    // Act
    s.record_success(t2);

    // Assert
    assert_eq!(s.gate_status(t2).first_opened_elapsed, None);
    assert_eq!(s.try_dispatch(t2), GateDecision::Allow);
    assert!(s.record_failure(t2, LastOutcome::Http5xx));
    assert_eq!(
        s.gate_status(t2 + SEC).first_opened_elapsed,
        Some(SEC),
        "a new outage dates from its own opening"
    );
}

/// A circuit left open by a reload that turned the breaker off closes on its
/// failed probe, and the outage it dated ends with it.
#[test]
fn a_breaker_turned_off_clears_the_first_opened_age_when_its_probe_fails() {
    for (row, open) in OPENINGS {
        // Arrange
        let mut s = ProviderState::from_gate(gate(1, SEC));
        let t0 = Instant::now();
        open(&mut s, t0);
        s.retune(gate(0, SEC));
        let t2 = t0 + 2 * SEC;
        assert_eq!(s.try_dispatch(t2), GateDecision::Allow, "{row}");

        // Act
        let _ = s.record_failure_debit(t2, LastOutcome::Http5xx, s.epoch());

        // Assert
        let status = s.gate_status(t2);
        assert_eq!(status.circuit, CircuitPhase::Closed, "{row}");
        assert_eq!(status.first_opened_elapsed, None, "{row}");
    }
}
