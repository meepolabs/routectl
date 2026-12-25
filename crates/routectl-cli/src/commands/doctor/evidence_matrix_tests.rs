//! The learned evidence strength on the capability matrix: the `evidence`
//! token on each cell's JSON beside the unchanged verdict, source, layer,
//! action and value, the word the CLI grid leads a learned cell with, and
//! the cells of every other layer rendering as they did before.

use std::time::{Duration, Instant};

use routectl_core::capability::{
    COMPUTER_USE, EvidenceSource, FailurePhase, PROMPT_CACHING, STRUCTURED_OUTPUT, SignalTier,
    THINKING, Verdict, WEB_SEARCH,
};
use routectl_router::{CapabilityMatrixPanel, LearnedRegistryEntry, MatrixCell, VerdictValue};
use serde_json::{Value, json};

use super::lane_matrix_tests::{ago, available, cell, context, negative};
use super::matrix::build_capability_matrix_panel;
use super::value_matrix_tests::{field_key, present};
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
/// them; each nullable one must be present, as an explicit `null` when
/// unset.
fn wire(cell: &MatrixCell) -> Value {
    let v = serde_json::to_value(cell).expect("cell serializes");
    json!({
        "verdict": v["verdict"],
        "supported": v["supported"],
        "source": v["source"],
        "layer": v["layer"],
        "action": v["action"],
        "value": present(&v, "value"),
        "evidence": present(&v, "evidence"),
        "ceiling": present(&v, "ceiling"),
        "ceiling_usable": present(&v, "ceiling_usable"),
    })
}

/// Each learned state keeps its verdict, polarity, source, layer, action and
/// value on the wire, gains its evidence token, and leads its grid cell with
/// its word; both suspicions say routing is unaffected.
///
/// Mutation check: give the advisory arm of `signal_word` the pending word ->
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
            "ceiling": null, "ceiling_usable": null,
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
                "ceiling": null, "ceiling_usable": null,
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
    let v = serde_json::to_value(shown).expect("cell serializes");
    assert_eq!(
        [
            present(&v, "evidence"),
            present(&v, "ceiling"),
            present(&v, "ceiling_usable")
        ],
        [&Value::Null, &Value::Null, &Value::Null]
    );
}

/// [`config`] plus nickname `beta` on the same lane, which alone
/// force-supports `cap`.
fn shared_lane_forcing(cap: &str) -> Config {
    config(&format!(
        "[models.beta]\n\
         provider = \"p\"\n\
         upstream = \"up\"\n\
         [capability.overrides.\"p:beta\"]\n\
         force_supported = [\"{cap}\"]\n"
    ))
}

/// An explicit learned output ceiling of `tokens` on [`LANE`].
fn ceiling(tokens: u32, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        value: Some(VerdictValue::Ceiling(tokens)),
        ..explicit(&field_key("max_tokens"), now)
    }
}

/// A cell whose nicknames disagree lists each one with the same word a
/// single-signal cell would lead with: a learned suspicion reads its
/// evidence words and says routing is unaffected, a refusal reads
/// `refused`, a positive `verified`, and an output ceiling its limit, never
/// `refused`, with the note of that nickname's own action. Each
/// nickname entry carries its own evidence on the wire; the cell's verdict,
/// action and evidence stay `mixed`, `mixed` and null.
///
/// Mutation checks: render `n.verdict` instead of `nickname_word(n, cell)`
/// in the mixed branch of `signal_token` -> red at every row; drop the
/// ceiling branch from `nickname_word` -> red at every ceiling row; add the
/// fallback note on any action -> red at the lapsed row.
#[test]
fn a_mixed_cell_names_each_nicknames_evidence_words() {
    // Arrange
    let now = Instant::now();
    let rows = [
        ("pending", pending(WEB_SEARCH, now)),
        ("advisory", advisory(WEB_SEARCH, now)),
        ("explicit rejection", explicit(WEB_SEARCH, now)),
        ("verified", verified(WEB_SEARCH, now)),
        ("usable ceiling 8192", ceiling(8_192, now)),
        ("unusable ceiling 1000", ceiling(1_000, now)),
        (
            "lapsed ceiling 8192",
            LearnedRegistryEntry {
                expires_at: ago(now, Duration::from_secs(1)),
                ..ceiling(8_192, now)
            },
        ),
    ];

    // Act
    let got: Vec<_> = rows
        .into_iter()
        .map(|(name, entry)| {
            let cap = entry.feature_key.clone();
            let panel = panel(shared_lane_forcing(&cap), vec![entry]);
            let shown = cell(&panel, LANE, &cap);
            let v = serde_json::to_value(shown).expect("cell serializes");
            let wire = json!([
                v["verdict"],
                v["action"],
                v["evidence"],
                v["nickname_actions"][0]["evidence"],
                v["nickname_actions"][1]["evidence"],
            ]);
            (name, wire, cell_token(shown))
        })
        .collect();

    // Assert
    let want = [
        (
            "pending",
            json!(["mixed", "mixed", null, "pending", null]),
            "mixed(alpha=none[suspected (1 observation) routing unaffected],\
             beta=allow[forced_supported]) value=-",
        ),
        (
            "advisory",
            json!(["mixed", "mixed", null, "advisory", null]),
            "mixed(alpha=none[possibly ignored routing unaffected],\
             beta=allow[forced_supported]) value=-",
        ),
        (
            "explicit rejection",
            json!(["mixed", "mixed", null, "authoritative", null]),
            "mixed(alpha=route_away[refused],beta=allow[forced_supported]) value=-",
        ),
        (
            "verified",
            json!(["mixed", "allow", null, "verified", null]),
            "mixed(alpha=allow[verified],beta=allow[forced_supported]) value=-",
        ),
        (
            "usable ceiling 8192",
            json!(["mixed", "mixed", null, "authoritative", null]),
            "mixed(alpha=adjust[limit 8,192 tokens higher limits are normally lowered to 8,192],\
             beta=allow[forced_supported]) value=ceiling:8192",
        ),
        (
            "unusable ceiling 1000",
            json!(["mixed", "mixed", null, "authoritative", null]),
            "mixed(alpha=route_away[unusable limit may use fallback when a limit is sent],\
             beta=allow[forced_supported]) value=ceiling:1000",
        ),
        (
            "lapsed ceiling 8192",
            json!(["mixed", "mixed", null, "authoritative", null]),
            "mixed(alpha=reprobe[limit 8,192 tokens],beta=allow[forced_supported]) \
             value=ceiling:8192",
        ),
    ];
    let want: Vec<_> = want
        .iter()
        .map(|(name, wire, token)| (*name, wire.clone(), (*token).to_string()))
        .collect();
    assert_eq!(got, want);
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
