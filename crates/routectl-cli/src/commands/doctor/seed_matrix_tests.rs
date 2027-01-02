//! The shipped beta seed as its own matrix layer: seeded columns on lanes of
//! the seed's kind, the seed cell's source and action, a cleared seed from a
//! replayed marker, a learned beta negative's withhold action, and an
//! override in another spelling of a flag folding into every learned spelling
//! of that flag.

use std::time::{Duration, Instant};

use routectl_core::capability::{FailurePhase, SignalTier};
use routectl_router::{
    BetaSeedScope, CapabilityMatrixPanel, FROZEN_CATALOG_VERSION, LearnedRegistryEntry,
    beta_capability_key,
};
use routectl_usage::CapabilityEvent;

use super::gather::gather_capability_matrix;
use super::lane_matrix_tests::{available, cell, context, negative, now_ms, seeded_ledger};
use super::matrix::build_capability_matrix_panel;
use super::*;
use crate::commands::doctor_panels::cell_token;

const SEED_KIND: &str = "bedrock";
const SEEDED: &str = "fx-seeded";
const SEED: &[&str] = &[SEEDED];
const BEDROCK_LANE: &str = "aws#up";
const OTHER_LANE: &str = "p#up";

fn seed_scope(flags: &'static [&'static str]) -> BetaSeedScope {
    BetaSeedScope::new(SEED_KIND, flags)
}

fn beta(flag: &str) -> String {
    beta_capability_key(flag).expect("a well-formed flag")
}

/// One Bedrock lane and one OpenAI-compatible lane, each on upstream `up`.
fn seed_config() -> Config {
    toml::from_str(
        "version = 3\n\
         [providers.aws]\n\
         format = \"bedrock-invoke\"\n\
         cloud = { name = \"aws\", region = \"us-east-1\" }\n\
         credential = \"aws://chain\"\n\
         auth = \"aws-sigv4\"\n\
         [providers.p]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://example.invalid\"\n\
         credential = \"literal:k\"\n\
         auth = \"bearer\"\n\
         [models.claude]\n\
         provider = \"aws\"\n\
         upstream = \"up\"\n\
         [models.gpt]\n\
         provider = \"p\"\n\
         upstream = \"up\"\n",
    )
    .expect("seed config parses")
}

fn empty_source() -> CapabilityMatrixSource {
    CapabilityMatrixSource::Empty {
        replay: Some(MatrixReplaySummary::default()),
        seed_clears: Vec::new(),
    }
}

fn panel_with(
    config: Config,
    source: CapabilityMatrixSource,
    seed: BetaSeedScope,
) -> CapabilityMatrixPanel {
    build_capability_matrix_panel(&DoctorContext {
        beta_seed: seed,
        ..context(config, source)
    })
}

#[test]
fn a_seeded_flag_is_a_seed_cell_on_a_bedrock_lane_with_no_ledger_row() {
    let panel = panel_with(seed_config(), empty_source(), seed_scope(SEED));

    let seeded = cell(&panel, BEDROCK_LANE, &beta(SEEDED));
    assert_eq!(seeded.verdict, "broken");
    assert_eq!(seeded.supported, Some(false));
    assert_eq!(seeded.source, Some("seed"));
    assert_eq!(seeded.layer, Some("seed"));
    assert_eq!(seeded.action, "withhold");
    assert_eq!(seeded.expires_at_ms, None, "the seed never decays");
    assert_eq!(
        seeded.first_seen_ms, None,
        "no ledger row backs a seed cell"
    );
    assert_eq!(seeded.age_ms, None);

    let other = cell(&panel, OTHER_LANE, &beta(SEEDED));
    assert_eq!(other.verdict, "unknown");
    assert_eq!(other.source, None, "the seed applies to bedrock lanes only");
    assert_eq!(other.action, "none");
}

/// The shipped seed's withhold is a default, not a provider's refusal, so
/// its grid cell says so; an actual learned refusal of the same flag on the
/// same lane still reads `refused`. Neither changes a wire token: the seed
/// cell keeps verdict `broken` and carries no evidence.
///
/// Mutation check: drop the seed arm from `signal_word` -> red at the seed row.
#[test]
fn a_seed_withhold_reads_withheld_by_default_and_a_learned_refusal_reads_refused() {
    // Arrange
    let now = Instant::now();
    let refusal = negative(
        BEDROCK_LANE,
        &beta(SEEDED),
        FailurePhase::F1,
        now,
        now + Duration::from_mins(1),
    );

    // Act
    let seeded = panel_with(seed_config(), empty_source(), seed_scope(SEED));
    let learned = panel_with(
        seed_config(),
        available(vec![refusal], now, 0),
        seed_scope(SEED),
    );

    // Assert
    let seed_cell = cell(&seeded, BEDROCK_LANE, &beta(SEEDED));
    let learned_cell = cell(&learned, BEDROCK_LANE, &beta(SEEDED));
    assert_eq!(
        (seed_cell.verdict, seed_cell.layer, seed_cell.evidence),
        ("broken", Some("seed"), None)
    );
    assert_eq!(
        [cell_token(seed_cell), cell_token(learned_cell)],
        [
            "withheld by default[seed]->withhold",
            "refused[live]->withhold value=-",
        ]
    );
}

/// A learned F3 suspicion of `flag` on the Bedrock lane, from
/// `observations` inferred live sightings: one is pending, two advisory.
fn suspicion(flag: &str, observations: u32, now: Instant) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        signal_tier: SignalTier::Inferred,
        observations,
        ..negative(
            BEDROCK_LANE,
            &beta(flag),
            FailurePhase::F3,
            now,
            now + Duration::from_hours(1),
        )
    }
}

/// A learned suspicion holds no routing opinion, so on a flag the shipped
/// seed covers the seed still decides the cell. The grid says the suspicion
/// leaves routing unaffected and names the seed's withhold (or its clear) as
/// a separate fact; the wire tokens keep the learned layer, its evidence and
/// the seed's action. Controls: the seed alone and the suspicion alone.
///
/// Mutation check: drop the `seed_word` branch from `word_token` -> red at
/// both suspicion-plus-seed rows and the cleared row.
#[test]
fn a_suspicion_over_the_seed_leaves_routing_to_the_seed_and_says_so() {
    // Arrange
    let now = Instant::now();
    let with_seed = |entry: LearnedRegistryEntry| {
        panel_with(
            seed_config(),
            available(vec![entry], now, 0),
            seed_scope(SEED),
        )
    };
    let cleared_marker = SeedClearMarker {
        state_key: BEDROCK_LANE.to_string(),
        provider_kind: SEED_KIND.to_string(),
        feature_key: beta(SEEDED),
    };
    let cleared = CapabilityMatrixSource::Available {
        refusal_answers: LearnedRefusalAnswers::default(),
        entries: vec![suspicion(SEEDED, 1, now)],
        now,
        now_ms: 0,
        replay: Some(MatrixReplaySummary::default()),
        seed_clears: vec![cleared_marker],
    };

    // Act
    let panels = [
        ("pending + seed", with_seed(suspicion(SEEDED, 1, now))),
        ("advisory + seed", with_seed(suspicion(SEEDED, 2, now))),
        (
            "pending + cleared seed",
            panel_with(seed_config(), cleared, seed_scope(SEED)),
        ),
        (
            "seed alone",
            panel_with(seed_config(), empty_source(), seed_scope(SEED)),
        ),
        (
            "pending alone",
            panel_with(
                seed_config(),
                available(vec![suspicion(SEEDED, 1, now)], now, 0),
                BetaSeedScope::EMPTY,
            ),
        ),
        (
            "advisory alone",
            panel_with(
                seed_config(),
                available(vec![suspicion(SEEDED, 2, now)], now, 0),
                BetaSeedScope::EMPTY,
            ),
        ),
    ];

    // Assert
    let got: Vec<_> = panels
        .iter()
        .map(|(name, panel)| {
            let c = cell(panel, BEDROCK_LANE, &beta(SEEDED));
            (
                *name,
                (c.verdict, c.layer, c.evidence, c.action),
                cell_token(c),
            )
        })
        .collect();
    let learned = |evidence, action| ("broken", Some("learned"), Some(evidence), action);
    let want = [
        (
            "pending + seed",
            learned("pending", "withhold"),
            "suspected (1 observation)[live] routing unaffected; \
             withheld by default[seed]->withhold value=-",
        ),
        (
            "advisory + seed",
            learned("advisory", "withhold"),
            "possibly ignored[live] routing unaffected; \
             withheld by default[seed]->withhold value=-",
        ),
        (
            "pending + cleared seed",
            learned("pending", "allow"),
            "suspected (1 observation)[live] routing unaffected; cleared[seed]->allow value=-",
        ),
        (
            "seed alone",
            ("broken", Some("seed"), None, "withhold"),
            "withheld by default[seed]->withhold",
        ),
        (
            "pending alone",
            learned("pending", "none"),
            "suspected (1 observation)[live] routing unaffected value=-",
        ),
        (
            "advisory alone",
            learned("advisory", "none"),
            "possibly ignored[live] routing unaffected value=-",
        ),
    ];
    let want: Vec<_> = want
        .iter()
        .map(|(name, wire, token)| (*name, *wire, (*token).to_string()))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn the_seed_withholds_with_the_capability_switch_off() {
    let mut config = seed_config();
    config.capability.enabled = false;

    let panel = panel_with(config, empty_source(), seed_scope(SEED));

    assert_eq!(cell(&panel, BEDROCK_LANE, &beta(SEEDED)).action, "withhold");
}

/// With learning off, the learned tier holds no routing opinion, so a
/// learned refusal or suspicion on a flag the shipped seed covers leaves the
/// seed's withhold in charge. The rendered report's grid says the learned
/// signal is not in use and names the seed's withhold as its own fact; the
/// wire tokens keep the learned layer, its evidence and the action.
/// Controls: the same refusal with learning on still reads `refused`, the
/// seed alone reads `withheld by default`, and a learned refusal the seed
/// does not cover (action `none`) keeps its plain token.
///
/// Mutation check: drop the learning-off arm of `cell_token_for` -> red at
/// both learning-off rows over the seed.
#[test]
fn learning_off_names_the_seed_withhold_under_a_learned_cell() {
    // Arrange
    let now = Instant::now();
    let refusal = || {
        negative(
            BEDROCK_LANE,
            &beta(SEEDED),
            FailurePhase::F1,
            now,
            now + Duration::from_mins(1),
        )
    };
    let report_of = |enabled: bool, entries: Vec<LearnedRegistryEntry>, seed| {
        let mut config = seed_config();
        config.capability.enabled = enabled;
        let source = if entries.is_empty() {
            empty_source()
        } else {
            available(entries, now, 0)
        };
        build_report(&DoctorContext {
            beta_seed: seed,
            ..context(config, source)
        })
    };

    // Act
    let reports = [
        (
            "refusal, off",
            report_of(false, vec![refusal()], seed_scope(SEED)),
        ),
        (
            "pending, off",
            report_of(false, vec![suspicion(SEEDED, 1, now)], seed_scope(SEED)),
        ),
        (
            "refusal, on",
            report_of(true, vec![refusal()], seed_scope(SEED)),
        ),
        (
            "seed alone, off",
            report_of(false, Vec::new(), seed_scope(SEED)),
        ),
        (
            "refusal without seed, off",
            report_of(false, vec![refusal()], BetaSeedScope::EMPTY),
        ),
    ];

    // Assert
    let learned = |evidence, action| ("broken", Some("learned"), Some(evidence), action);
    let want = [
        (
            learned("authoritative", "withhold"),
            "refused[live] not in use; withheld by default[seed]->withhold value=-",
        ),
        (
            learned("pending", "withhold"),
            "suspected (1 observation)[live] not in use; \
             withheld by default[seed]->withhold value=-",
        ),
        (
            learned("authoritative", "withhold"),
            "refused[live]->withhold value=-",
        ),
        (
            ("broken", Some("seed"), None, "withhold"),
            "withheld by default[seed]->withhold",
        ),
        (learned("authoritative", "none"), "refused[live] value=-"),
    ];
    for ((name, report), (wire, token)) in reports.iter().zip(want) {
        let panel = report
            .panels
            .capability_matrix
            .as_ref()
            .expect("a matrix panel");
        let c = cell(panel, BEDROCK_LANE, &beta(SEEDED));
        assert_eq!((c.verdict, c.layer, c.evidence, c.action), wire, "{name}");
        let human = render::render_human(report).join("\n");
        let row = human
            .lines()
            .find(|line| line.trim_start().starts_with(BEDROCK_LANE))
            .unwrap_or_else(|| panic!("{name}: no {BEDROCK_LANE} row: {human}"));
        assert!(row.contains(token), "{name}: want `{token}` in `{row}`");
        if !token.contains("not in use") {
            assert!(!row.contains("not in use"), "{name}: `{row}`");
        }
    }
}

#[test]
fn no_seed_column_appears_without_a_lane_of_the_seed_kind() {
    let mut config = seed_config();
    config.models.remove("claude");
    config.providers.remove("aws");

    let panel = panel_with(config, empty_source(), seed_scope(SEED));

    assert!(
        !panel.columns.contains(&beta(SEEDED)),
        "columns: {:?}",
        panel.columns
    );
}

#[test]
fn every_seeded_flag_renders_as_a_column() {
    const ELEVEN: &[&str] = &[
        "fx-00", "fx-01", "fx-02", "fx-03", "fx-04", "fx-05", "fx-06", "fx-07", "fx-08", "fx-09",
        "fx-10",
    ];

    let panel = panel_with(seed_config(), empty_source(), seed_scope(ELEVEN));

    let seeded: Vec<String> = ELEVEN.iter().map(|flag| beta(flag)).collect();
    let shown = panel
        .columns
        .iter()
        .filter(|column| seeded.contains(column))
        .count();
    assert_eq!(shown, ELEVEN.len());
}

#[test]
fn a_learned_beta_negative_withholds_with_its_age_and_expiry() {
    let now = Instant::now();
    let entry = negative(
        BEDROCK_LANE,
        &beta(SEEDED),
        FailurePhase::F1,
        now.checked_sub(Duration::from_secs(5))
            .expect("the monotonic clock reaches back this far"),
        now + Duration::from_mins(1),
    );

    let panel = panel_with(
        seed_config(),
        available(vec![entry], now, 1_000_000),
        seed_scope(SEED),
    );

    let learned = cell(&panel, BEDROCK_LANE, &beta(SEEDED));
    assert_eq!(learned.verdict, "broken");
    assert_eq!(
        learned.source,
        Some("live"),
        "a learned verdict beats the seed"
    );
    assert_eq!(learned.layer, Some("learned"));
    assert_eq!(learned.action, "withhold");
    assert_eq!(learned.age_ms, Some(5_000));
    assert_eq!(learned.expires_at_ms, Some(1_060_000));
}

/// A `cleared` row for a beta key on the Bedrock lane.
fn cleared_row(flag: &str) -> CapabilityEvent {
    CapabilityEvent {
        ts: now_ms(),
        lane_key: BEDROCK_LANE.to_string(),
        capability: beta(flag),
        verdict: "cleared".to_string(),
        phase: String::new(),
        source: "live".to_string(),
        tier: String::new(),
        evidence_class: None,
        upstream_token: None,
        catalog_version: i64::from(FROZEN_CATALOG_VERSION),
        overlay_revision: 0,
        provider_kind: Some(SEED_KIND.to_string()),
        vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
    }
}

#[test]
fn a_replayed_seed_clear_renders_a_cleared_seed_cell() {
    let (_dir, path) = seeded_ledger(&[cleared_row(SEEDED)]);
    let mut config = seed_config();
    config.usage.db_path = path;

    let source = gather_capability_matrix(&config, false, seed_scope(SEED));
    let panel = panel_with(config, source, seed_scope(SEED));

    let cleared = cell(&panel, BEDROCK_LANE, &beta(SEEDED));
    assert_eq!(cleared.verdict, "cleared");
    assert_eq!(cleared.supported, Some(true));
    assert_eq!(cleared.source, Some("seed"));
    assert_eq!(cleared.layer, Some("seed"));
    assert_eq!(cleared.action, "allow");
    assert_eq!(cleared.evidence, None);
    assert_eq!(cell_token(cleared), "cleared[seed]->allow");
}

#[test]
fn a_seed_clear_on_another_lane_leaves_the_seed_withholding() {
    let marker = SeedClearMarker {
        state_key: "aws#elsewhere".to_string(),
        provider_kind: SEED_KIND.to_string(),
        feature_key: beta(SEEDED),
    };
    let source = CapabilityMatrixSource::Empty {
        replay: Some(MatrixReplaySummary::default()),
        seed_clears: vec![marker],
    };

    let panel = panel_with(seed_config(), source, seed_scope(SEED));

    assert_eq!(cell(&panel, BEDROCK_LANE, &beta(SEEDED)).action, "withhold");
}

const LEARNED_SPELLING: &str = "Context-1M-2025-08-07";
const OVERRIDE_SPELLING: &str = "context-1m-2025-08-07";

/// `seed_config` plus a provider-scoped `unsupported` override on `p`.
fn config_overriding(flag: &str) -> Config {
    let mut config = seed_config();
    let extra: Config = toml::from_str(&format!(
        "version = 3\n\
         [capability.overrides.p]\n\
         unsupported = [\"{}\"]\n",
        beta(flag)
    ))
    .expect("override config parses");
    config.capability.overrides = extra.capability.overrides;
    config
}

fn columns_for_flag(panel: &CapabilityMatrixPanel, flag: &str) -> Vec<String> {
    panel
        .columns
        .iter()
        .filter(|column| column.eq_ignore_ascii_case(&beta(flag)))
        .cloned()
        .collect()
}

#[test]
fn an_override_in_another_spelling_renders_in_the_learned_column() {
    let now = Instant::now();
    let entry = negative(
        OTHER_LANE,
        &beta(LEARNED_SPELLING),
        FailurePhase::F1,
        now,
        now + Duration::from_mins(1),
    );

    let panel = panel_with(
        config_overriding(OVERRIDE_SPELLING),
        available(vec![entry], now, 1_000_000),
        BetaSeedScope::EMPTY,
    );

    assert_eq!(
        columns_for_flag(&panel, LEARNED_SPELLING),
        [beta(LEARNED_SPELLING)]
    );
    let overridden = cell(&panel, OTHER_LANE, &beta(LEARNED_SPELLING));
    assert_eq!(overridden.verdict, "forced_unsupported");
    assert_eq!(overridden.source, Some("override"));
    assert_eq!(overridden.layer, Some("override"));
}

#[test]
fn an_override_with_no_other_spelling_renders_its_own_column() {
    let panel = panel_with(
        config_overriding(OVERRIDE_SPELLING),
        empty_source(),
        BetaSeedScope::EMPTY,
    );

    assert_eq!(
        columns_for_flag(&panel, OVERRIDE_SPELLING),
        [beta(OVERRIDE_SPELLING)]
    );
    let overridden = cell(&panel, OTHER_LANE, &beta(OVERRIDE_SPELLING));
    assert_eq!(overridden.verdict, "forced_unsupported");
    assert_eq!(overridden.source, Some("override"));
}

#[test]
fn learned_spellings_differing_in_case_keep_their_own_columns_under_one_override() {
    const SHOUTED_SPELLING: &str = "CONTEXT-1M-2025-08-07";
    let now = Instant::now();
    let learned = |flag: &str| {
        negative(
            OTHER_LANE,
            &beta(flag),
            FailurePhase::F1,
            now,
            now + Duration::from_mins(1),
        )
    };

    let panel = panel_with(
        config_overriding(OVERRIDE_SPELLING),
        available(
            vec![learned(LEARNED_SPELLING), learned(SHOUTED_SPELLING)],
            now,
            1_000_000,
        ),
        BetaSeedScope::EMPTY,
    );

    let mut expected = vec![beta(LEARNED_SPELLING), beta(SHOUTED_SPELLING)];
    expected.sort();
    let mut shown = columns_for_flag(&panel, OVERRIDE_SPELLING);
    shown.sort();
    assert_eq!(shown, expected);
    for flag in [LEARNED_SPELLING, SHOUTED_SPELLING] {
        let overridden = cell(&panel, OTHER_LANE, &beta(flag));
        assert_eq!(overridden.verdict, "forced_unsupported", "{flag}");
        assert_eq!(overridden.source, Some("override"), "{flag}");
    }
}
