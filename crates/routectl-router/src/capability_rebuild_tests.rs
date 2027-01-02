use super::*;
use crate::learned_capability::{DEFAULT_MAX_ENTRIES, RoutingDecision};
use std::time::Duration;

const CV: u32 = 7;

/// The serialized learned lane every fixture row is keyed on.
const LANE: &str = "nn#upstream";
const OV: u64 = 42;

/// A reader that hands back a fixed tombstone and row set, ignoring nothing
/// (the rebuild owns filtering and ordering).
struct FakeReader {
    tombstone: Option<ReplayTombstone>,
    rows: Vec<CapabilityEventRow>,
}

impl CapabilityLedgerReader for FakeReader {
    fn tombstone(&self) -> Option<ReplayTombstone> {
        self.tombstone
    }

    fn read_events(&self) -> Vec<CapabilityEventRow> {
        self.rows.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn row(
    rowid: i64,
    at: Instant,
    verdict: &str,
    phase: Option<&str>,
    source: &str,
    tier: Option<&str>,
    evidence_class: Option<&str>,
    capability: &str,
) -> CapabilityEventRow {
    CapabilityEventRow::new(
        rowid,
        at,
        verdict.to_string(),
        phase.map(str::to_string),
        source.to_string(),
        tier.map(str::to_string),
        evidence_class.map(str::to_string),
        capability.to_string(),
        LANE.to_string(),
        "openai-compat".to_string(),
        CV,
        OV,
    )
    .with_vocab_version(Some(crate::capability_vocab::CURRENT_VOCAB_VERSION))
}

/// A `broken` (F1 self-identifying, live) row -- the common negative shape,
/// which carries no evidence class.
fn broken(rowid: i64, at: Instant, capability: &str) -> CapabilityEventRow {
    row(
        rowid,
        at,
        "broken",
        Some("f1"),
        "live",
        Some("self-identifying"),
        None,
        capability,
    )
}

/// A `cleared` (live) row.
fn cleared(rowid: i64, at: Instant, capability: &str) -> CapabilityEventRow {
    row(rowid, at, "cleared", None, "live", None, None, capability)
}

/// A `broken` (F1 self-identifying, probe) row -- the probe-sourced negative.
fn probe_broken(rowid: i64, at: Instant, capability: &str) -> CapabilityEventRow {
    row(
        rowid,
        at,
        "broken",
        Some("f1"),
        "probe",
        Some("self-identifying"),
        None,
        capability,
    )
}

/// A `cleared` (probe) row.
fn probe_cleared(rowid: i64, at: Instant, capability: &str) -> CapabilityEventRow {
    row(rowid, at, "cleared", None, "probe", None, None, capability)
}

/// The `[providers]` table that owns [`LANE`] under the fixture rows' kind.
fn providers() -> BTreeMap<String, crate::config::ProviderEntry> {
    BTreeMap::from([(
        "nn".to_string(),
        crate::config::ProviderEntry::openai_compat("https://nn.example.test/v1", "literal:k"),
    )])
}

fn registry() -> LearnedCapabilityRegistry {
    // A large decay keeps every replayed negative acting at query time so the
    // ordering assertions read the replayed state, not a lapse.
    LearnedCapabilityRegistry::new(
        Duration::from_hours(1),
        Duration::from_mins(1),
        DEFAULT_MAX_ENTRIES,
    )
}

#[test]
fn should_replay_skips_rows_at_or_before_the_tombstone() {
    let base = Instant::now();
    let tombstone = ReplayTombstone::new(5, CV, OV);

    let at_boundary = broken(5, base, "x");
    let before = broken(3, base, "x");
    let after = broken(6, base, "x");

    assert_eq!(
        should_replay(&at_boundary, &tombstone),
        ReplayDecision::SkipBoundary
    );
    assert_eq!(
        should_replay(&before, &tombstone),
        ReplayDecision::SkipBoundary
    );
    assert_eq!(should_replay(&after, &tombstone), ReplayDecision::Replay);
}

/// No key is catalog-scoped, so a post-tombstone row replays whatever
/// revision it was stamped with: a field key, a former catalog capability, a
/// beta key and an unrecognized namespace each carry across a catalog or an
/// overlay difference. One row per key class, so a predicate that still
/// scoped any one class fails on that row.
#[test]
fn should_replay_carries_every_key_class_across_a_revision_difference() {
    let base = Instant::now();
    let tombstone = ReplayTombstone::new(5, CV, OV);
    let field_key = crate::field_capability::field_capability_key("thinking.enabled.display")
        .expect("a qualified dotted path mints a key");
    let beta = beta_key("zz-flag-a");
    let cases = [
        ("field key", field_key.as_str()),
        ("former catalog capability", "web_search"),
        ("beta key", beta.as_str()),
        ("unrecognized namespace", "some_future_namespace:x"),
    ];

    for (name, capability) in cases {
        let mut stale_catalog = broken(6, base, capability);
        stale_catalog.catalog_version = CV + 1;
        let mut stale_overlay = broken(7, base, capability);
        stale_overlay.overlay_revision = OV + 1;

        assert_eq!(
            should_replay(&stale_catalog, &tombstone),
            ReplayDecision::Replay,
            "{name}: a catalog version difference evicts nothing",
        );
        assert_eq!(
            should_replay(&stale_overlay, &tombstone),
            ReplayDecision::Replay,
            "{name}: an overlay revision difference evicts nothing",
        );
    }
}

/// The rowid boundary applies to a wire-shape key like any other, because it
/// guards against double-replaying an event this boot has already accounted
/// for -- a guarantee the field namespace needs.
#[test]
fn should_replay_applies_the_rowid_boundary_to_field_keys() {
    let base = Instant::now();
    let tombstone = ReplayTombstone::new(5, CV, OV);
    let field_key = crate::field_capability::field_capability_key("thinking.enabled.display")
        .expect("a qualified dotted path mints a key");

    // Both at-or-before the boundary, one of them also revision-stale, so
    // the rowid rule is what decides in each case.
    let mut at_boundary = broken(5, base, &field_key);
    at_boundary.catalog_version = CV + 1;
    let before = broken(4, base, &field_key);
    let after = broken(6, base, &field_key);

    assert_eq!(
        should_replay(&at_boundary, &tombstone),
        ReplayDecision::SkipBoundary
    );
    assert_eq!(
        should_replay(&before, &tombstone),
        ReplayDecision::SkipBoundary
    );
    assert_eq!(should_replay(&after, &tombstone), ReplayDecision::Replay);
}

/// A rebuild over stale-revision rows counts no revision skip, and keeps the
/// rowid-boundary and unrecognized-token skips apart: every stale row replays.
#[test]
fn rebuild_replays_stale_revision_rows_and_counts_no_revision_skip() {
    let base = Instant::now();
    let field_key = crate::field_capability::field_capability_key("thinking.enabled.display")
        .expect("a qualified dotted path mints a key");

    let mut stale_catalog = broken(2, base, "web_search");
    stale_catalog.catalog_version = CV + 1;
    let mut stale_overlay = broken(3, base, "computer_use");
    stale_overlay.overlay_revision = OV + 1;
    let mut stale_field = broken(4, base, &field_key);
    stale_field.catalog_version = CV + 1;

    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(1, CV, OV)),
        rows: vec![
            // At the boundary: a rowid skip, not a revision skip.
            broken(1, base, "prompt_caching"),
            stale_catalog,
            stale_overlay,
            stale_field,
            // Post-boundary, current revision, unrecognized verdict token.
            row(5, base, "nonsense", None, "live", None, None, "thinking"),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.skipped_revision, 0);
    assert_eq!(summary.skipped_unknown, 1);
    assert_eq!(
        summary.replayed_negative, 3,
        "every stale-revision row replayed"
    );
    let at = base + Duration::from_secs(1);
    for capability in ["web_search", "computer_use", field_key.as_str()] {
        assert!(
            matches!(
                reg.acting_negative_for(LANE, capability, "openai-compat", at),
                RoutingDecision::RouteAway { .. }
            ),
            "{capability} is acting after the rebuild",
        );
    }
    assert_eq!(
        reg.acting_negative_for(LANE, "prompt_caching", "openai-compat", at),
        RoutingDecision::Allow,
        "the row at the boundary did not replay",
    );
}

#[test]
fn negative_then_cleared_ts_ordered_clears_the_negative() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            // Delivered out of ts order to prove the rebuild sorts.
            cleared(2, base + Duration::from_secs(2), "web_search"),
            broken(1, base + Duration::from_secs(1), "web_search"),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.replayed_cleared, 1);
    assert_eq!(
        reg.acting_negative_for(
            LANE,
            "web_search",
            "openai-compat",
            base + Duration::from_secs(3)
        ),
        RoutingDecision::Allow,
    );
}

#[test]
fn cleared_then_negative_ts_ordered_leaves_the_negative_acting() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            cleared(1, base + Duration::from_secs(1), "web_search"),
            broken(2, base + Duration::from_secs(2), "web_search"),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    // The cleared event finds nothing resident (a no-op); the later negative
    // then acts -- deterministic under ts ordering.
    assert_eq!(summary.cleared_noop, 1);
    assert_eq!(summary.replayed_negative, 1);
    assert!(matches!(
        reg.acting_negative_for(
            LANE,
            "web_search",
            "openai-compat",
            base + Duration::from_secs(3)
        ),
        RoutingDecision::RouteAway { .. },
    ));
}

#[test]
fn same_instant_rows_tie_break_by_rowid() {
    let base = Instant::now();
    let at = base + Duration::from_secs(1);
    let query = base + Duration::from_secs(2);

    // negative(rowid=1) + cleared(rowid=2) at the SAME instant, inserted
    // cleared-first: rowid order -- not vec order -- must place the negative
    // before the cleared, so the cleared removes it -> Allow.
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![cleared(2, at, "web_search"), broken(1, at, "web_search")],
    };
    let reg = registry();
    let summary = rebuild_capabilities_into(&reader, &reg, &providers());
    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.replayed_cleared, 1);
    assert_eq!(
        reg.acting_negative_for(LANE, "web_search", "openai-compat", query),
        RoutingDecision::Allow,
    );

    // Reverse the rowids at the same instant: cleared(rowid=1) sorts before
    // negative(rowid=2), so the cleared no-ops and the negative acts.
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![broken(2, at, "web_search"), cleared(1, at, "web_search")],
    };
    let reg = registry();
    let summary = rebuild_capabilities_into(&reader, &reg, &providers());
    assert_eq!(summary.cleared_noop, 1);
    assert_eq!(summary.replayed_negative, 1);
    assert!(matches!(
        reg.acting_negative_for(LANE, "web_search", "openai-compat", query),
        RoutingDecision::RouteAway { .. },
    ));
}

#[test]
fn verified_row_replays_as_a_positive() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![row(
            1,
            base,
            "verified",
            None,
            "live",
            None,
            Some("search_blocks"),
            "web_search",
        )],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.replayed_verified, 1);
    assert!(reg.is_verified_working(
        LANE,
        "web_search",
        "openai-compat",
        base + Duration::from_secs(1)
    ));
}

#[test]
fn suspect_row_with_f3_phase_replays_as_a_negative() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![row(
            1,
            base,
            "suspect",
            Some("f3"),
            "live",
            Some("inferred"),
            Some("schema_mismatch"),
            "structured_output",
        )],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.skipped_unknown, 0);
}

/// A ledger may hold suspicions recorded after a refusal. Replaying them
/// yields the entry the refusal alone yields, deadline included, so a restart
/// does not depend on whether those rows were written.
#[test]
fn suspect_rows_after_a_refusal_replay_to_the_refusal_alone() {
    let refused_at = Instant::now();
    let capability = "structured_output";
    let refusals: [(&str, CapabilityEventRow); 2] = [
        ("explicit", broken(1, refused_at, capability)),
        (
            "probe-confirmed",
            row(
                1,
                refused_at,
                "broken",
                Some("f3"),
                "probe",
                Some("self-identifying"),
                Some("schema_mismatch"),
                capability,
            ),
        ),
    ];
    for (name, refusal) in refusals {
        let replay = |suspicions: i64| {
            let mut rows = vec![refusal.clone()];
            rows.extend((0..suspicions).map(|n| {
                row(
                    2 + n,
                    refused_at + Duration::from_mins(59),
                    "suspect",
                    Some("f3"),
                    "live",
                    Some("inferred"),
                    Some("schema_mismatch"),
                    capability,
                )
            }));
            let reader = FakeReader {
                tombstone: Some(ReplayTombstone::new(0, CV, OV)),
                rows,
            };
            let reg = registry();
            let summary = rebuild_capabilities_into(&reader, &reg, &providers());
            assert_eq!(summary.skipped_unknown, 0, "premise: every row replayed");
            reg.snapshot()
        };

        let alone = replay(0);

        assert_eq!(alone.len(), 1, "{name}: premise: the refusal resides");
        assert_eq!(alone[0].expires_at, refused_at + registry().decay());
        assert_eq!(replay(1), alone, "{name}: one suspicion");
        assert_eq!(replay(3), alone, "{name}: three suspicions");
    }
}

#[test]
fn suspect_row_with_non_f3_phase_skips() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![row(
            1,
            base,
            "suspect",
            Some("f1"),
            "live",
            Some("inferred"),
            Some("schema_mismatch"),
            "structured_output",
        )],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    // The live path always mints suspect at F3; a suspect row carrying any
    // other phase is malformed -- skip, fail closed.
    assert_eq!(summary.replayed_negative, 0);
    assert_eq!(summary.skipped_unknown, 1);
}

#[test]
fn probe_source_rows_replay_through_the_shared_arms() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![row(
            1,
            base,
            "broken",
            Some("f1"),
            "probe",
            Some("self-identifying"),
            None,
            "web_search",
        )],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    // A probe negative replays through the same admission the live path uses:
    // the by-verdict counter and the by-source probe tally both bump, and the
    // negative acts (RouteAway).
    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.replayed_probe, 1);
    assert!(matches!(
        reg.acting_negative_for(
            LANE,
            "web_search",
            "openai-compat",
            base + Duration::from_secs(1)
        ),
        RoutingDecision::RouteAway { .. },
    ));
}

#[test]
fn probe_cleared_row_removes_a_resident_negative() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            // A resident probe negative, then a later probe-sourced clear:
            // the clear now reaches the source-agnostic cleared arm and
            // removes the negative.
            probe_broken(1, base + Duration::from_secs(1), "web_search"),
            probe_cleared(2, base + Duration::from_secs(2), "web_search"),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.replayed_cleared, 1);
    // Both probe rows counted in the by-source tally alongside their
    // by-verdict counters.
    assert_eq!(summary.replayed_probe, 2);
    assert_eq!(
        reg.acting_negative_for(
            LANE,
            "web_search",
            "openai-compat",
            base + Duration::from_secs(3)
        ),
        RoutingDecision::Allow,
    );
}

#[test]
fn equal_ts_live_and_probe_rows_tie_break_by_rowid() {
    let base = Instant::now();
    let at = base + Duration::from_secs(1);
    let query = base + Duration::from_secs(2);

    // A probe negative (rowid=1) and a live clear (rowid=2) at the SAME
    // instant, delivered clear-first: rowid order -- not vec order -- places
    // the negative before the clear across sources, so the clear removes it.
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            cleared(2, at, "web_search"),
            probe_broken(1, at, "web_search"),
        ],
    };
    let reg = registry();
    let summary = rebuild_capabilities_into(&reader, &reg, &providers());
    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.replayed_cleared, 1);
    assert_eq!(summary.replayed_probe, 1);
    assert_eq!(
        reg.acting_negative_for(LANE, "web_search", "openai-compat", query),
        RoutingDecision::Allow,
    );

    // Reverse the rowids at the same instant across sources: live clear
    // (rowid=1) sorts before the probe negative (rowid=2), so the clear
    // no-ops and the probe negative acts.
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            probe_broken(2, at, "web_search"),
            cleared(1, at, "web_search"),
        ],
    };
    let reg = registry();
    let summary = rebuild_capabilities_into(&reader, &reg, &providers());
    assert_eq!(summary.cleared_noop, 1);
    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.replayed_probe, 1);
    assert!(matches!(
        reg.acting_negative_for(LANE, "web_search", "openai-compat", query),
        RoutingDecision::RouteAway { .. },
    ));
}

#[test]
fn unknown_tokens_skip_without_panic() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            // Unknown verdict.
            row(1, base, "teleported", None, "live", None, None, "a"),
            // Unknown source.
            row(
                2,
                base,
                "broken",
                Some("f1"),
                "martian",
                Some("self-identifying"),
                None,
                "b",
            ),
            // Unknown tier.
            row(
                3,
                base,
                "broken",
                Some("f1"),
                "live",
                Some("psychic"),
                None,
                "c",
            ),
            // Missing phase.
            row(
                4,
                base,
                "broken",
                None,
                "live",
                Some("self-identifying"),
                None,
                "d",
            ),
            // Verified with a NULL evidence class (the live path always sets
            // one).
            row(5, base, "verified", None, "live", None, None, "e"),
            // Verified with an unrecognized evidence class.
            row(
                6,
                base,
                "verified",
                None,
                "live",
                None,
                Some("bogus_class"),
                "f",
            ),
            // Suspect with an unrecognized evidence class.
            row(
                7,
                base,
                "suspect",
                Some("f3"),
                "live",
                Some("inferred"),
                Some("bogus_class"),
                "g",
            ),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    // Every malformed token -- verdict, source, tier, phase, evidence class --
    // skips its row, none replay, and nothing panics.
    assert_eq!(summary.skipped_unknown, 7);
    assert_eq!(summary.replayed_probe, 0);
    assert_eq!(summary.replayed_negative, 0);
    assert_eq!(summary.replayed_verified, 0);
}

/// Rows are mapped to the current vocabulary before decoding: a current-version
/// row replays, a legacy (NULL) row -- keyed by a model nickname under the old
/// lane grammar -- and an unknown version are skipped whole and counted in
/// `skipped_vocab` (not `skipped_unknown`), and a pre-boundary row in an
/// unknown vocabulary stays uncounted bookkeeping.
#[test]
fn rebuild_maps_vocab_versions_and_counts_unmappable_rows() {
    let base = Instant::now();
    let current = crate::capability_vocab::CURRENT_VOCAB_VERSION;
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(1, CV, OV)),
        rows: vec![
            broken(1, base, "pre_boundary").with_vocab_version(Some(current + 7)),
            broken(2, base, "legacy_cap").with_vocab_version(None),
            broken(3, base, "current_cap").with_vocab_version(Some(current)),
            broken(4, base, "future_cap").with_vocab_version(Some(current + 1)),
            broken(5, base, "zero_cap").with_vocab_version(Some(0)),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.skipped_vocab, 3);
    assert_eq!(summary.skipped_unknown, 0);
    let at = base + Duration::from_secs(1);
    for (capability, acting) in [
        ("legacy_cap", false),
        ("current_cap", true),
        ("future_cap", false),
        ("zero_cap", false),
        ("pre_boundary", false),
    ] {
        let decision = reg.acting_negative_for(LANE, capability, "openai-compat", at);
        assert_eq!(
            matches!(decision, RoutingDecision::RouteAway { .. }),
            acting,
            "{capability}: {decision:?}",
        );
    }
}

#[test]
fn no_tombstone_replays_nothing() {
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: None,
        rows: vec![broken(1, base, "web_search")],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary, CapabilityRebuildSummary::default());
    assert_eq!(
        reg.acting_negative_for(
            LANE,
            "web_search",
            "openai-compat",
            base + Duration::from_secs(1)
        ),
        RoutingDecision::Allow,
    );
}

/// Replay precedence is APPEND order (rowid), never the mapped instant.
///
/// The reader derives `observed_at` from the persisted wall-clock `ts`, so a
/// clock rollback between two appends can map a later-appended row to an
/// earlier instant. Sorting by instant would then replay a settled
/// negative-then-cleared pair backwards and leave the negative resident --
/// resurrecting a verdict the clear had settled. The fixture inverts instant
/// order against rowid order on purpose, so an instant-sorted implementation
/// cannot pass.
#[test]
fn replay_precedence_follows_rowid_when_mapped_instants_disagree() {
    let base = Instant::now();
    let late = base + Duration::from_mins(1);

    // The negative is appended FIRST (rowid 1) but carries the LATER instant;
    // the clear is appended second (rowid 2) with the earlier instant.
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            broken(1, late, "web_search"),
            cleared(2, base, "web_search"),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    // Append order wins: the clear ran last and removed the negative.
    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(
        summary.replayed_cleared, 1,
        "the clear must find the negative resident, i.e. replay after it",
    );
    assert_eq!(summary.cleared_noop, 0);
    assert_eq!(
        reg.acting_negative_for(LANE, "web_search", "openai-compat", late),
        RoutingDecision::Allow,
        "a settled clear must not be inverted by a clock rollback",
    );
}

/// An INFERRED negative's acting state is decided by how many observations
/// replay, so the row count a restatement emits is a routing decision.
///
/// One row replays as a single pending observation -- resident, and NOT acting.
/// Two replay as corroborated, which acts. This is the router-owned half of the
/// restatement contract: it pins the mechanism on the real replay path
/// (`rebuild_capabilities_into`), while the CLI's real-ledger test pins that the
/// boundary actually emits the right number of rows end to end.
///
/// Owned here rather than in the CLI because the assertion is a `RoutingDecision`
/// -- a routing-internal type that should not become public API just to be named
/// by an acceptance test in another crate.
#[test]
fn one_replayed_inferred_row_stays_pending_while_two_act() {
    let base = Instant::now();
    let query = base + Duration::from_secs(1);

    /// An inferred (not self-identifying) F1 negative -- the shape that needs
    /// corroboration before it acts.
    fn inferred(rowid: i64, at: Instant, capability: &str) -> CapabilityEventRow {
        row(
            rowid,
            at,
            "broken",
            Some("f1"),
            "live",
            Some("inferred"),
            None,
            capability,
        )
    }

    // A single restated row: pending, so routing must still ALLOW.
    let one = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![inferred(1, base, "web_search")],
    };
    let reg = registry();
    let summary = rebuild_capabilities_into(&one, &reg, &providers());
    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(
        reg.acting_negative_for(LANE, "web_search", "openai-compat", query),
        RoutingDecision::Allow,
        "one inferred observation must replay as PENDING and not route away",
    );

    // Two restated rows: corroborated, so routing must ROUTE AWAY.
    let two = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            inferred(1, base, "web_search"),
            inferred(2, base + Duration::from_millis(1), "web_search"),
        ],
    };
    let reg = registry();
    let summary = rebuild_capabilities_into(&two, &reg, &providers());
    assert_eq!(summary.replayed_negative, 2);
    assert!(
        matches!(
            reg.acting_negative_for(LANE, "web_search", "openai-compat", query),
            RoutingDecision::RouteAway { .. }
        ),
        "two inferred observations must replay as CORROBORATED and route away",
    );
}

/// A current-vocabulary row keyed by something that is not a learned lane --
/// the shape an earlier build wrote with a model nickname -- is skipped whole
/// and counted, in BOTH namespaces: a non-lane key names no provider entry the
/// owner check could hold it to. Skipped before the owner and revision checks,
/// so it never counts there. A lane-keyed row in the same slice still replays.
#[test]
fn a_row_whose_lane_does_not_parse_is_skipped_and_counted() {
    let base = Instant::now();
    let field_key = crate::field_capability::field_capability_key("thinking.enabled.display")
        .expect("a qualified dotted path mints a key");
    let mut nickname_field = broken(2, base, &field_key);
    nickname_field.state_key = "opus".to_string();
    let mut nickname_catalog = broken(3, base, "web_search");
    nickname_catalog.state_key = "opus".to_string();
    let mut nickname_stale = broken(4, base, "computer_use");
    nickname_stale.state_key = "opus".to_string();
    nickname_stale.catalog_version = CV + 1;
    nickname_stale.provider_kind = "anthropic-api".to_string();
    let lane_field = broken(5, base, &field_key);
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(1, CV, OV)),
        rows: vec![nickname_field, nickname_catalog, nickname_stale, lane_field],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.skipped_lane, 3, "every nickname-keyed row");
    assert_eq!(summary.skipped_owner, 0);
    assert_eq!(summary.skipped_revision, 0);
    assert_eq!(summary.replayed_negative, 1);
    let resident: Vec<(String, String)> = reg
        .snapshot()
        .into_iter()
        .map(|e| (e.state_key, e.feature_key))
        .collect();
    assert_eq!(resident, vec![(LANE.to_string(), field_key)]);
}

/// A lane-keyed row is replayed only while the provider entry its lane names
/// still exists under the kind the row recorded. A row with no recorded kind
/// is skipped rather than attached to whatever the entry is now.
#[test]
fn a_row_its_provider_entry_no_longer_owns_is_skipped_and_counted() {
    let base = Instant::now();
    let owned = broken(2, base, "web_search");
    let mut flipped = broken(3, base, "computer_use");
    flipped.provider_kind = "anthropic-api".to_string();
    let mut unrecorded = broken(4, base, "prompt_caching");
    unrecorded.provider_kind = String::new();
    let mut removed = broken(5, base, "web_search");
    removed.state_key = "gone#upstream".to_string();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(1, CV, OV)),
        rows: vec![owned, flipped, unrecorded, removed],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.skipped_owner, 3);
    assert_eq!(summary.replayed_negative, 1);
    let resident: Vec<(String, String)> = reg
        .snapshot()
        .into_iter()
        .map(|e| (e.state_key, e.feature_key))
        .collect();
    assert_eq!(resident, vec![(LANE.to_string(), "web_search".to_string())]);
}

#[test]
fn an_accepted_beta_row_replaces_the_negative_it_settled() {
    // The live path replaced a lapsed beta negative with a positive when the
    // re-probe was accepted; replay must end in the same state, rather than
    // letting the earlier `broken` row suppress the later positive.
    let key = crate::beta_capability::beta_capability_key("zz-flag-a").expect("well formed");
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            broken(1, base, &key),
            row(
                2,
                base + Duration::from_secs(1),
                "verified",
                None,
                "live",
                None,
                Some(routectl_core::capability::BETA_ACCEPTED),
                &key,
            ),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.replayed_verified, 1);
    let at = base + Duration::from_secs(2);
    assert!(reg.is_verified_working(LANE, &key, "openai-compat", at));
    assert_eq!(
        reg.acting_negative_for(LANE, &key, "openai-compat", at),
        RoutingDecision::Allow,
    );
}

#[test]
fn a_passive_verified_row_after_a_negative_stays_suppressed() {
    // Control for the accepted-beta replacement: any other verified row keeps
    // today's rule, where a resident negative suppresses a passive positive.
    let base = Instant::now();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            broken(1, base, "web_search"),
            row(
                2,
                base + Duration::from_secs(1),
                "verified",
                None,
                "live",
                None,
                Some("search_blocks"),
                "web_search",
            ),
        ],
    };
    let reg = registry();

    let _ = rebuild_capabilities_into(&reader, &reg, &providers());

    let at = base + Duration::from_secs(2);
    assert!(!reg.is_verified_working(LANE, "web_search", "openai-compat", at));
    assert!(matches!(
        reg.acting_negative_for(LANE, "web_search", "openai-compat", at),
        RoutingDecision::RouteAway { .. }
    ));
}

#[test]
fn replayed_beta_negatives_past_the_lane_bound_evict_the_youngest_resident() {
    // A ledger holding more beta rejections on one lane than the live bound
    // allows rebuilds to the same bounded set the live registry would hold.
    use crate::learned_capability::MAX_BETA_ENTRIES_PER_LANE;
    let base = Instant::now();
    let key = |n: usize| {
        crate::beta_capability::beta_capability_key(&format!("zz-flag-{n}")).expect("well formed")
    };
    let rows = (0..=MAX_BETA_ENTRIES_PER_LANE)
        .map(|n| {
            let offset = u64::try_from(n).expect("small index");
            let rowid = i64::try_from(n).expect("small index") + 1;
            broken(rowid, base + Duration::from_secs(offset), &key(n))
        })
        .collect();
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows,
    };
    let reg = registry();

    let _ = rebuild_capabilities_into(&reader, &reg, &providers());

    let resident: Vec<String> = reg.snapshot().into_iter().map(|e| e.feature_key).collect();
    assert_eq!(resident.len(), MAX_BETA_ENTRIES_PER_LANE);
    assert!(
        !resident.contains(&key(MAX_BETA_ENTRIES_PER_LANE - 1)),
        "the youngest resident beta is evicted"
    );
    assert!(resident.contains(&key(0)));
    assert!(resident.contains(&key(MAX_BETA_ENTRIES_PER_LANE)));
}

fn beta_key(flag: &str) -> String {
    crate::beta_capability::beta_capability_key(flag).expect("well formed")
}

/// A registry whose seed scope covers every flag the marker tests clear.
fn seeded_registry() -> LearnedCapabilityRegistry {
    let reg = registry();
    reg.set_seed_scope(crate::beta_capability::BetaSeedScope::new(
        "openai-compat",
        &["zz-flag-a", "zz-relearned", "zz-lifted"],
    ));
    reg
}

fn seed_cleared(reg: &LearnedCapabilityRegistry, key: &str) -> bool {
    reg.seed_cleared(LANE, key, "openai-compat")
}

#[test]
fn a_cleared_beta_row_with_no_entry_marks_the_seed_and_counts_a_noop() {
    // Arrange
    let base = Instant::now();
    let beta = beta_key("zz-flag-a");
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![cleared(1, base, &beta), cleared(2, base, "web_search")],
    };
    let reg = seeded_registry();

    // Act
    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    // Assert
    assert_eq!(summary.cleared_noop, 2);
    assert_eq!(summary.replayed_cleared, 0);
    assert!(seed_cleared(&reg, &beta));
    assert!(
        !seed_cleared(&reg, "web_search"),
        "a non-beta row marks nothing"
    );
    assert_eq!(reg.seed_clear_snapshot().len(), 1);
}

#[test]
fn replayed_beta_clear_and_negative_resolve_by_rowid() {
    // Arrange -- one cell cleared then re-learned, one learned then cleared.
    let base = Instant::now();
    let relearned = beta_key("zz-relearned");
    let lifted = beta_key("zz-lifted");
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![
            cleared(1, base, &relearned),
            broken(2, base, &relearned),
            broken(3, base, &lifted),
            cleared(4, base, &lifted),
        ],
    };
    let reg = seeded_registry();

    // Act
    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    // Assert -- the newer row wins each cell.
    assert_eq!(summary.replayed_cleared, 1);
    assert_eq!(summary.cleared_noop, 1);
    let at = base + Duration::from_secs(1);
    assert!(matches!(
        reg.acting_negative_for(LANE, &relearned, "openai-compat", at),
        RoutingDecision::RouteAway { .. }
    ));
    assert!(
        !seed_cleared(&reg, &relearned),
        "the later negative lifts the marker"
    );
    assert_eq!(
        reg.acting_negative_for(LANE, &lifted, "openai-compat", at),
        RoutingDecision::Allow,
    );
    assert!(seed_cleared(&reg, &lifted));
}

#[test]
fn a_cleared_beta_row_from_another_revision_still_marks_the_seed() {
    let base = Instant::now();
    let beta = beta_key("zz-flag-a");
    let mut stale = cleared(1, base, &beta);
    stale.overlay_revision = OV + 1;
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(0, CV, OV)),
        rows: vec![stale],
    };
    let reg = seeded_registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.skipped_revision, 0);
    assert!(seed_cleared(&reg, &beta));
}

/// One malformed row per skip reason the rebuild recognizes, paired with the
/// reason token it logs and the tally it should produce.
fn skip_reason_cases() -> Vec<(&'static str, CapabilityEventRow, CapabilityRebuildSummary)> {
    let base = Instant::now();
    let future_vocab = crate::capability_vocab::CURRENT_VOCAB_VERSION + 1;
    let mut nickname_lane = broken(1, base, "web_search");
    nickname_lane.state_key = "opus".to_string();
    let mut removed_owner = broken(1, base, "web_search");
    removed_owner.state_key = "gone#upstream".to_string();
    let unknown = CapabilityRebuildSummary {
        skipped_unknown: 1,
        ..CapabilityRebuildSummary::default()
    };
    vec![
        (
            "unknown_vocab_version",
            broken(1, base, "web_search").with_vocab_version(Some(future_vocab)),
            CapabilityRebuildSummary {
                skipped_vocab: 1,
                ..CapabilityRebuildSummary::default()
            },
        ),
        (
            "unparseable_lane",
            nickname_lane,
            CapabilityRebuildSummary {
                skipped_lane: 1,
                ..CapabilityRebuildSummary::default()
            },
        ),
        (
            "owner_entry_removed",
            removed_owner,
            CapabilityRebuildSummary {
                skipped_owner: 1,
                ..CapabilityRebuildSummary::default()
            },
        ),
        (
            "memory_only_key",
            broken(1, base, routectl_core::capability::MODEL_ACCESS),
            CapabilityRebuildSummary {
                skipped_namespace: 1,
                ..CapabilityRebuildSummary::default()
            },
        ),
        (
            "unknown_source",
            row(
                1,
                base,
                "broken",
                Some("f1"),
                "martian",
                Some("self-identifying"),
                None,
                "b",
            ),
            unknown,
        ),
        (
            "unknown_evidence_class",
            row(
                1,
                base,
                "verified",
                None,
                "live",
                None,
                Some("bogus_class"),
                "f",
            ),
            unknown,
        ),
        (
            "unknown_tier",
            row(
                1,
                base,
                "broken",
                Some("f1"),
                "live",
                Some("psychic"),
                None,
                "c",
            ),
            unknown,
        ),
        (
            "unknown_phase",
            row(
                1,
                base,
                "broken",
                None,
                "live",
                Some("self-identifying"),
                None,
                "d",
            ),
            unknown,
        ),
        (
            "unexpected_suspect_phase",
            row(
                1,
                base,
                "suspect",
                Some("f1"),
                "live",
                Some("inferred"),
                Some("schema_mismatch"),
                "structured_output",
            ),
            unknown,
        ),
        (
            "unknown_verdict",
            row(1, base, "teleported", None, "live", None, None, "a"),
            unknown,
        ),
    ]
}

/// A skipped row is per-row detail, not an operator action: a vocabulary bump
/// or a removed provider can skip thousands of rows on one boot, and the
/// aggregated warm line already carries every count. Each reason must log
/// exactly one `rebuild_skip` event at DEBUG, nothing at WARN or above, and
/// still bump its counter.
#[test]
fn each_skip_reason_logs_one_debug_event_and_bumps_its_counter() {
    for (reason, skipped_row, expected) in skip_reason_cases() {
        // Arrange
        let reader = FakeReader {
            tombstone: Some(ReplayTombstone::new(0, CV, OV)),
            rows: vec![skipped_row],
        };
        let reg = registry();

        // Act
        let mut summary = CapabilityRebuildSummary::default();
        let events = routectl_testkit::capture_events(|| {
            summary = rebuild_capabilities_into(&reader, &reg, &providers());
        });

        // Assert
        assert_eq!(summary, expected, "{reason}: tally");
        assert!(reg.snapshot().is_empty(), "{reason}: nothing resident");
        let skips: Vec<_> = events
            .iter()
            .filter(|e| e.field("event") == Some("rebuild_skip"))
            .collect();
        assert_eq!(skips.len(), 1, "{reason}: exactly one rebuild_skip event");
        assert_eq!(skips[0].level, tracing::Level::DEBUG, "{reason}: level");
        assert_eq!(skips[0].field("reason"), Some(reason), "{reason}: reason");
        assert!(
            !events.iter().any(|e| e.level <= tracing::Level::WARN),
            "{reason}: no WARN or ERROR event: {events:?}",
        );
    }
}

/// A `[providers]` table owning [`LANE`] as a bedrock entry.
#[cfg(feature = "bedrock")]
fn bedrock_providers() -> BTreeMap<String, crate::config::ProviderEntry> {
    let config: crate::config::Config = toml::from_str(
        "[providers.nn]\nformat = \"bedrock-invoke\"\ncloud = { name = \"aws\", region = \"us-east-1\" }\ncredential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
    )
    .expect("valid test toml");
    config.providers
}

/// A bedrock `broken` row on [`LANE`].
#[cfg(feature = "bedrock")]
fn bedrock_broken(rowid: i64, at: Instant, capability: &str) -> CapabilityEventRow {
    let mut row = broken(rowid, at, capability);
    row.provider_kind = "bedrock".to_string();
    row
}

/// A row whose capability string enters the field namespace only after the
/// lane's normalization did not come from a field-repair guard, which writes
/// the exact key it minted. It is skipped, counted, and logged at WARN; a row
/// carrying an exact field key on the same lane still replays.
///
/// Mutation check: remove the normalized arm of `field_namespace_skip` -> red
/// (the poisoned row is resident as a field key and nothing is counted).
#[cfg(feature = "bedrock")]
#[test]
fn a_row_normalized_into_the_field_namespace_is_skipped_and_counted() {
    let base = Instant::now();
    let field_key =
        crate::field_capability::field_capability_key("thinking.enabled.display").expect("path");
    let poisoned = bedrock_broken(2, base, &format!("toolConfig.{field_key}"));
    let legitimate = bedrock_broken(3, base, &field_key);
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(1, CV, OV)),
        rows: vec![poisoned, legitimate],
    };
    let reg = registry();

    let mut summary = CapabilityRebuildSummary::default();
    let events = routectl_testkit::capture_events(|| {
        summary = rebuild_capabilities_into(&reader, &reg, &bedrock_providers());
    });

    assert_eq!(summary.skipped_namespace, 1);
    assert_eq!(summary.replayed_negative, 1);
    let resident: Vec<String> = reg.snapshot().into_iter().map(|e| e.feature_key).collect();
    assert_eq!(resident, vec![field_key]);
    let skip = events
        .iter()
        .find(|e| e.field("reason") == Some("normalized_field_namespace"))
        .expect("the skip is logged");
    assert_eq!(skip.level, tracing::Level::WARN);
}

/// A field verdict is only ever written from a live request, so an exact
/// field-namespace row with any other source did not come from a field-repair
/// guard. It is skipped and counted; the live row for the same key replays.
///
/// Mutation check: drop the non-live arm of `field_namespace_skip` -> red
/// (nothing is counted and the probe row replays).
#[test]
fn a_non_live_exact_field_row_is_skipped_and_counted() {
    let base = Instant::now();
    let live_key =
        crate::field_capability::field_capability_key("thinking.enabled.display").expect("path");
    let probe_key =
        crate::field_capability::field_capability_key("thinking.enabled.budget").expect("path");
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(1, CV, OV)),
        rows: vec![
            broken(2, base, &live_key),
            probe_broken(3, base, &probe_key),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.skipped_namespace, 1);
    assert_eq!(summary.replayed_negative, 1);
    assert_eq!(summary.replayed_probe, 0);
    let resident: Vec<String> = reg.snapshot().into_iter().map(|e| e.feature_key).collect();
    assert_eq!(resident, vec![live_key]);
}

/// A routectl-issued re-check probe retracts a field verdict with a
/// probe-sourced `cleared` row, so the replay admits that row and the negative
/// stays retracted across a restart. A probe-sourced field NEGATIVE on the same
/// replay is still skipped: a probe never mints a field verdict.
///
/// Mutation checks: skip every non-live field row again -> red on the resident
/// set (the live negative comes back) and on both counters; admit probe-sourced
/// field negatives -> red (the probe negative is resident and nothing is
/// counted).
#[test]
fn a_probe_cleared_field_row_replays_while_a_probe_field_negative_is_skipped() {
    let base = Instant::now();
    let cleared_key =
        crate::field_capability::field_capability_key("thinking.enabled.display").expect("path");
    let probe_key =
        crate::field_capability::field_capability_key("thinking.enabled.budget").expect("path");
    let reader = FakeReader {
        tombstone: Some(ReplayTombstone::new(1, CV, OV)),
        rows: vec![
            broken(2, base, &cleared_key),
            probe_cleared(3, base, &cleared_key),
            probe_broken(4, base, &probe_key),
        ],
    };
    let reg = registry();

    let summary = rebuild_capabilities_into(&reader, &reg, &providers());

    assert_eq!(summary.replayed_cleared, 1, "the probe's clear replayed");
    assert_eq!(
        summary.skipped_namespace, 1,
        "only the probe negative is skipped"
    );
    let resident: Vec<String> = reg.snapshot().into_iter().map(|e| e.feature_key).collect();
    assert!(
        resident.is_empty(),
        "neither the retracted negative nor the probe negative is resident: {resident:?}",
    );
}

/// A live `verified` row whose key is a field key is refused by the registry's
/// namespace screen on both positive arms: it is not resident and does not
/// count as replayed. The paired catalog row on the same arm replays.
///
/// Mutation checks: count `replayed_verified` regardless of the outcome -> red
/// on the field rows' tally; switch either positive door back to an unscreened
/// target -> red on that arm's field row (resident and counted).
#[test]
fn a_verified_field_row_is_refused_and_not_counted() {
    let field_key =
        crate::field_capability::field_capability_key("thinking.enabled.display").expect("path");
    let beta_accepted = routectl_core::capability::BETA_ACCEPTED;
    // (name, evidence class, capability, replayed_verified, resident)
    let rows = [
        (
            "plain positive, field key",
            "search_blocks",
            field_key.as_str(),
            0,
            false,
        ),
        (
            "plain positive, catalog key",
            "search_blocks",
            "web_search",
            1,
            true,
        ),
        (
            "accepted beta, field key",
            beta_accepted,
            field_key.as_str(),
            0,
            false,
        ),
        (
            "accepted beta, catalog key",
            beta_accepted,
            "web_search",
            1,
            true,
        ),
    ];
    for (name, class, capability, want_verified, want_resident) in rows {
        let base = Instant::now();
        let reader = FakeReader {
            tombstone: Some(ReplayTombstone::new(0, CV, OV)),
            rows: vec![row(
                1,
                base,
                "verified",
                None,
                "live",
                None,
                Some(class),
                capability,
            )],
        };
        let reg = registry();

        let summary = rebuild_capabilities_into(&reader, &reg, &providers());

        assert_eq!(summary.replayed_verified, want_verified, "{name}: tally");
        assert_eq!(
            summary.skipped_unknown, 0,
            "{name}: the row reached the door"
        );
        assert_eq!(
            summary.skipped_namespace, 0,
            "{name}: not a pre-replay skip"
        );
        let resident: Vec<String> = reg.snapshot().into_iter().map(|e| e.feature_key).collect();
        assert_eq!(
            resident == vec![capability.to_string()],
            want_resident,
            "{name}: resident {resident:?}",
        );
    }
}

/// A refused re-probe's row backs off only an acting negative with routing
/// authority. Over anything else it is the ordinary refusal it would be without
/// its class, and the entry it leaves keeps no class to restate.
#[test]
fn a_refused_recheck_row_backs_off_only_an_acting_restriction() {
    const KEY: &str = "structured_output";
    let decay = Duration::from_hours(1);
    let base = Instant::now();
    let later = base + Duration::from_mins(61);
    let suspect = |rowid| {
        row(
            rowid,
            base,
            "suspect",
            Some("f3"),
            "live",
            Some("inferred"),
            Some("schema_mismatch"),
            KEY,
        )
    };
    let verified = row(
        2,
        base,
        "verified",
        Some("f3"),
        "live",
        Some("self-identifying"),
        Some("schema_parse"),
        KEY,
    );
    let mut inferred = broken(2, base, KEY);
    inferred.tier = Some("inferred".to_string());
    // (name, rows before, whether the refused row backs off)
    let cases = [
        ("acting restriction", vec![broken(2, base, KEY)], true),
        ("nothing resident", vec![], false),
        ("pending refusal", vec![inferred], false),
        ("pending suspicion", vec![suspect(2)], false),
        ("advisory suspicion", vec![suspect(2), suspect(3)], false),
        ("verified", vec![verified], false),
    ];
    for (name, before, backs_off) in cases {
        let replay = |class: Option<&str>| {
            let mut last = broken(9, later, KEY);
            last.evidence_class = class.map(str::to_string);
            let reg = registry();
            let summary = rebuild_capabilities_into(
                &FakeReader {
                    tombstone: Some(ReplayTombstone::new(1, CV, OV)),
                    rows: before.iter().cloned().chain([last]).collect(),
                },
                &reg,
                &providers(),
            );
            (summary, reg.snapshot().pop().expect("resident"))
        };

        // Act
        let (tally, refused) = replay(Some(RECHECK_REFUSED));
        let (plain_tally, plain) = replay(None);

        // Assert
        assert_eq!(tally, plain_tally, "{name}: counted as a refusal");
        assert_eq!(refused.observations, plain.observations, "{name}");
        assert_eq!(refused.evidence_class, None, "{name}: no class kept");
        assert_eq!(plain.expires_at, later + decay, "{name}: premise");
        if backs_off {
            assert!(refused.expires_at > later + decay * 3 / 2, "{name}");
        } else {
            assert_eq!(refused, plain, "{name}: an ordinary refusal");
        }
    }
}

/// A refused re-probe's row backs a restriction off only when it is newer than
/// everything the restriction already saw. At the same instant, or older, it
/// was settled before an ordinary refusal that has since replaced its backoff:
/// it adds its observation and leaves the deadline, the last refusal and the
/// failure count alone. An ordinary row takes effect whatever its time.
#[test]
fn a_refused_recheck_row_backs_off_only_when_newer_than_the_last_refusal() {
    const KEY: &str = "structured_output";
    let decay = Duration::from_hours(1);
    let minute = Duration::from_mins(1);
    let base = Instant::now();
    let earlier = base + Duration::from_mins(119);
    let last = base + decay * 2;
    let refused = |rowid, at| {
        let mut row = broken(rowid, at, KEY);
        row.evidence_class = Some(RECHECK_REFUSED.to_string());
        row
    };
    let replay = |rows: Vec<CapabilityEventRow>| {
        let reg = registry();
        rebuild_capabilities_into(
            &FakeReader {
                tombstone: Some(ReplayTombstone::new(1, CV, OV)),
                rows,
            },
            &reg,
            &providers(),
        );
        reg.snapshot().pop().expect("resident")
    };
    let before = || vec![broken(2, base, KEY), broken(3, last, KEY)];
    let then = |row: CapabilityEventRow| [before(), vec![row]].concat();
    let next = last + decay * 3;

    for (name, at, backs_off) in [
        ("older", earlier, false),
        ("the same instant", last, false),
        ("newer", last + minute, true),
    ] {
        // Act
        let settled = replay(then(refused(4, at)));
        let rechecked_again = replay([then(refused(4, at)), vec![refused(5, next)]].concat());

        // Assert
        assert_eq!(settled.observations, 3, "{name}: the observation counts");
        if backs_off {
            assert!(settled.expires_at > at + decay * 3 / 2, "{name}: backoff");
            assert!(
                rechecked_again.expires_at > next + decay * 3,
                "{name}: a second refusal in a row backs off further",
            );
        } else {
            let unmoved = replay(before());
            assert_eq!(settled.expires_at, unmoved.expires_at, "{name}: deadline");
            assert_eq!(settled.last_seen, last, "{name}: last refusal");
            assert_eq!(
                rechecked_again.expires_at,
                replay(then(refused(5, next))).expires_at,
                "{name}: no failure was counted",
            );
        }
    }

    let ordinary = replay(then(broken(4, earlier, KEY)));
    assert_eq!(
        ordinary.expires_at,
        earlier + decay,
        "an older ordinary refusal still sets the deadline",
    );
}

/// Two refused re-probes whose rows were written in the other order count both
/// observations and back off once, from the later one: an earlier re-probe than
/// the two steps of backoff they give in order.
#[test]
fn refused_recheck_rows_in_the_wrong_order_only_bring_the_next_recheck_forward() {
    const KEY: &str = "structured_output";
    let base = Instant::now();
    let (first, second) = (
        base + Duration::from_hours(2),
        base + Duration::from_hours(6),
    );
    let replay = |times: &[Instant]| {
        let mut rows = vec![broken(2, base, KEY)];
        rows.extend((3..).zip(times).map(|(rowid, &at)| {
            let mut row = broken(rowid, at, KEY);
            row.evidence_class = Some(RECHECK_REFUSED.to_string());
            row
        }));
        let reg = registry();
        rebuild_capabilities_into(
            &FakeReader {
                tombstone: Some(ReplayTombstone::new(1, CV, OV)),
                rows,
            },
            &reg,
            &providers(),
        );
        reg.snapshot().pop().expect("resident")
    };

    // Act
    let in_order = replay(&[first, second]);
    let swapped = replay(&[second, first]);

    // Assert
    assert_eq!((in_order.observations, swapped.observations), (3, 3));
    assert_eq!(swapped.last_seen, second);
    assert_eq!(swapped.expires_at, replay(&[second]).expires_at);
    assert!(swapped.expires_at < in_order.expires_at);
}
