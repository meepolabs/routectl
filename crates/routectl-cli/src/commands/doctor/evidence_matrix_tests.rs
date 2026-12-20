//! The learned evidence strength on the capability matrix: the `evidence`
//! token on each cell's JSON beside the unchanged verdict, source, layer,
//! action and value, the word the CLI grid leads a learned cell with, and
//! the cells of every other layer rendering as they did before.

use std::time::{Duration, Instant};

use routectl_core::capability::{
    COMPUTER_USE, EvidenceSource, FailurePhase, PROMPT_CACHING, STRUCTURED_OUTPUT, SignalTier,
    THINKING, Verdict, WEB_SEARCH,
};
use routectl_router::{CapabilityMatrixPanel, LearnedRegistryEntry, MatrixCell};
use serde_json::{Value, json};

use super::lane_matrix_tests::{available, cell, context, negative};
use super::matrix::build_capability_matrix_panel;
use super::*;
use crate::commands::doctor_panels::cell_token;

const LANE: &str = "p#up";

/// One OpenAI-compatible lane `p#up` behind nickname `alpha`, plus `extra`.
fn config(extra: &str) -> Config {
    toml::from_str(&format!(
        "version = 3\n\
         [providers.p]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://example.invalid\"\n\
         credential = \"literal:k\"\n\
         auth = \"bearer\"\n\
         [models.alpha]\n\
         provider = \"p\"\n\
         upstream = \"up\"\n\
         {extra}"
    ))
    .expect("fixture config parses")
}

/// A learned negative on [`LANE`] with the given tier, count and source.
fn learned(
    cap: &str,
    phase: FailurePhase,
    tier: SignalTier,
    observations: u32,
    source: EvidenceSource,
    now: Instant,
) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        signal_tier: tier,
        observations,
        source,
        ..negative(LANE, cap, phase, now, now + Duration::from_hours(1))
    }
}

fn pending(cap: &str, now: Instant) -> LearnedRegistryEntry {
    let live = EvidenceSource::Live;
    learned(cap, FailurePhase::F3, SignalTier::Inferred, 1, live, now)
}

fn advisory(cap: &str, now: Instant) -> LearnedRegistryEntry {
    let live = EvidenceSource::Live;
    learned(cap, FailurePhase::F3, SignalTier::Inferred, 2, live, now)
}

fn explicit(cap: &str, now: Instant) -> LearnedRegistryEntry {
    let live = EvidenceSource::Live;
    learned(
        cap,
        FailurePhase::F1,
        SignalTier::SelfIdentifying,
        1,
        live,
        now,
    )
}

fn probe_confirmed(cap: &str, now: Instant) -> LearnedRegistryEntry {
    let probe = EvidenceSource::Probe;
    learned(cap, FailurePhase::F3, SignalTier::Inferred, 2, probe, now)
}

fn verified(cap: &str, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        verdict: Verdict::VerifiedWorking,
        ..explicit(cap, now)
    }
}

fn panel(config: Config, entries: Vec<LearnedRegistryEntry>) -> CapabilityMatrixPanel {
    build_capability_matrix_panel(&context(config, available(entries, Instant::now(), 0)))
}

/// The serialized cell's wire fields, as `--json` and `/status/doctor` carry
/// them.
fn wire(cell: &MatrixCell) -> Value {
    let v = serde_json::to_value(cell).expect("cell serializes");
    json!({
        "verdict": v["verdict"],
        "supported": v["supported"],
        "source": v["source"],
        "layer": v["layer"],
        "action": v["action"],
        "value": v["value"],
        "evidence": v["evidence"],
    })
}

/// Each learned state keeps its verdict, polarity, source, layer, action and
/// value on the wire, gains its evidence token, and leads its grid cell with
/// its word; both suspicions say routing is unaffected.
///
/// Mutation check: give the advisory arm of `cell_word` the pending word ->
/// red at the advisory row.
#[test]
fn each_learned_state_carries_its_evidence_token_and_grid_word() {
    // Arrange
    let now = Instant::now();
    let entries = vec![
        pending(WEB_SEARCH, now),
        advisory(COMPUTER_USE, now),
        explicit(STRUCTURED_OUTPUT, now),
        probe_confirmed(PROMPT_CACHING, now),
        verified(THINKING, now),
    ];

    // Act
    let panel = panel(config(""), entries);

    // Assert
    let negative = |source: &str, action: &str, evidence: &str| {
        json!({
            "verdict": "broken", "supported": false, "source": source, "layer": "learned",
            "action": action, "value": null, "evidence": evidence,
        })
    };
    let rows = [
        (
            "pending",
            WEB_SEARCH,
            negative("live", "none", "pending"),
            "suspected (1 observation)[live] routing unaffected value=-",
        ),
        (
            "advisory",
            COMPUTER_USE,
            negative("live", "none", "advisory"),
            "possibly ignored[live] routing unaffected value=-",
        ),
        (
            "explicit rejection",
            STRUCTURED_OUTPUT,
            negative("live", "route_away", "authoritative"),
            "refused[live]->route_away value=-",
        ),
        (
            "probe-confirmed",
            PROMPT_CACHING,
            negative("probe", "route_away", "authoritative"),
            "refused[probe]->route_away value=-",
        ),
        (
            "verified",
            THINKING,
            json!({
                "verdict": "verified", "supported": true, "source": "live", "layer": "learned",
                "action": "allow", "value": null, "evidence": "verified",
            }),
            "verified[live]->allow value=-",
        ),
    ];
    let got: Vec<_> = rows
        .iter()
        .map(|(name, cap, _, _)| {
            let shown = cell(&panel, LANE, cap);
            (*name, wire(shown), cell_token(shown))
        })
        .collect();
    let want: Vec<_> = rows
        .iter()
        .map(|(name, _, wire, token)| (*name, wire.clone(), (*token).to_string()))
        .collect();
    assert_eq!(got, want);
}

/// An operator `unsupported` override over an advisory learned cell shows
/// the override: no evidence token and the override's own grid token. The
/// learned entry still backs the cell, so its value slot stays.
#[test]
fn an_override_over_an_advisory_cell_carries_no_evidence() {
    // Arrange
    let now = Instant::now();
    let overriding = config("[capability.overrides.p]\nunsupported = [\"computer_use\"]\n");

    // Act
    let panel = panel(overriding, vec![advisory(COMPUTER_USE, now)]);

    // Assert
    let shown = cell(&panel, LANE, COMPUTER_USE);
    assert_eq!(
        (shown.layer, shown.overrode_layer, shown.evidence),
        (Some("override"), None, None),
        "an advisory negative holds no routing opinion for the override to beat"
    );
    assert_eq!(
        cell_token(shown),
        "forced_unsupported[override]->drop value=-"
    );
}

/// A stale verified cell keeps its `(stale)` marker after the new word.
#[test]
fn a_stale_verified_cell_keeps_its_stale_marker() {
    // Arrange
    let now = Instant::now();
    let seen = now
        .checked_sub(Duration::from_hours(24 * 20))
        .expect("the monotonic clock reaches back this far");
    let old = LearnedRegistryEntry {
        first_seen: seen,
        last_seen: seen,
        ..verified(THINKING, now)
    };

    // Act
    let panel = panel(config(""), vec![old]);

    // Assert
    assert_eq!(
        cell_token(cell(&panel, LANE, THINKING)),
        "verified[live]->allow (stale) value=-"
    );
}
