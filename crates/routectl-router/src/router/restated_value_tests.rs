//! Which value a boundary restatement, and every surface snapshot row, carries
//! for a resident entry: only a field verdict whose repair row writes one, and
//! only the value recorded for the exact incarnation the row was captured at.

use super::super::*;

use std::sync::Arc;
use std::time::Instant;

use crate::capability_rebuild::{CapabilityEventRow, CapabilityLedgerReader, ReplayTombstone};
use crate::field_verdict::FieldVerdictKey;
use crate::field_verdict_value::VerdictValue;
use crate::learned_capability::{LearnedRegistryEntry, RecordedLearnedEntry};

const KIND: &str = "openai-compat";
const LANE: &str = "alpha#model-x";

const ALPHA: &str = r#"
[providers.alpha]
format = "openai-chat"
base_url = "https://alpha.example.test/v1"
credential = "literal:k"
auth = "bearer"
"#;

struct Ledger(Vec<CapabilityEventRow>);

impl CapabilityLedgerReader for Ledger {
    fn tombstone(&self) -> Option<ReplayTombstone> {
        Some(ReplayTombstone::new(0, crate::FROZEN_CATALOG_VERSION, 0))
    }

    fn read_events(&self) -> Vec<CapabilityEventRow> {
        self.0.clone()
    }
}

/// Rows mapped onto a clock so far ahead that none has a time on this one.
struct AheadLedger(Ledger);

impl CapabilityLedgerReader for AheadLedger {
    fn tombstone(&self) -> Option<ReplayTombstone> {
        self.0.tombstone()
    }

    fn read_events(&self) -> Vec<CapabilityEventRow> {
        self.0.read_events()
    }

    fn clock_lead(&self) -> std::time::Duration {
        std::time::Duration::MAX
    }
}

fn field_key(path: &str) -> String {
    crate::field_capability::field_capability_key(path).expect("a qualified path")
}

fn broken(rowid: i64, capability: &str, token: Option<String>) -> CapabilityEventRow {
    CapabilityEventRow::new(
        rowid,
        Instant::now(),
        "broken".to_string(),
        Some("f1".to_string()),
        "live".to_string(),
        Some("self-identifying".to_string()),
        None,
        capability.to_string(),
        LANE.to_string(),
        KIND.to_string(),
        crate::FROZEN_CATALOG_VERSION,
        0,
    )
    .with_vocab_version(Some(crate::capability_vocab::CURRENT_VOCAB_VERSION))
    .with_upstream_token(token)
}

const MEMBER: &str = crate::router::field_repair::TEST_REWRITE_ACCEPTED[1];

/// A router whose registry holds a rewrite verdict restored with [`MEMBER`],
/// a drop verdict, and a catalog verdict, all on [`LANE`].
fn router_with_three_verdicts() -> Router {
    let router = Router::new(Arc::new(toml::from_str(ALPHA).expect("valid test toml")));
    let summary = router.rebuild_learned_from_ledger(&Ledger(vec![
        broken(
            1,
            &field_key(crate::router::field_repair::TEST_REWRITE_PATH),
            Some(format!("shape:{MEMBER}")),
        ),
        broken(
            2,
            &field_key(crate::router::field_repair::TEST_UNSUPPORTED_PATH),
            None,
        ),
        broken(3, "web_search", None),
    ]));
    assert_eq!(summary.replayed_negative, 3, "premise: all three replayed");
    router
}

fn recorded(router: &Router, capability: &str) -> RecordedLearnedEntry {
    router
        .learned_capabilities
        .recorded_snapshot()
        .into_iter()
        .find(|row| row.entry.feature_key == capability)
        .expect("the verdict is resident")
}

/// Plant `value` in the value store for `recorded`'s identity at its own
/// incarnation -- the state a restatement would carry if it read the store
/// without consulting the repair row.
fn plant_value(router: &Router, recorded: &RecordedLearnedEntry, value: VerdictValue) {
    let key = FieldVerdictKey::from_capability_key(
        crate::state_key::StateKey::parse(LANE).expect("a lane"),
        recorded.entry.feature_key.clone(),
        recorded.provider_kind.clone(),
    );
    router
        .field_verdicts
        .seed_value_from_rebuild(&key, recorded.incarnation, Some(value));
}

/// Mutation check: make `with_restated_value` return `recorded` unchanged ->
/// red on the rewrite row.
#[test]
fn a_restated_rewrite_verdict_carries_the_value_of_its_snapshotted_incarnation() {
    let router = router_with_three_verdicts();
    let rewrite = recorded(
        &router,
        &field_key(crate::router::field_repair::TEST_REWRITE_PATH),
    );

    let restated = router.with_restated_value(rewrite);

    assert_eq!(restated.entry.value, Some(VerdictValue::Shape(MEMBER)));
}

/// A value recorded for another lifecycle is not this one's: a snapshot whose
/// incarnation the store does not hold restates with no value.
///
/// Mutation check: read `latest` instead of `verdict_value` at the snapshotted
/// incarnation -> red.
#[test]
fn a_restatement_never_carries_a_value_recorded_for_another_incarnation() {
    let router = router_with_three_verdicts();
    let mut rewrite = recorded(
        &router,
        &field_key(crate::router::field_repair::TEST_REWRITE_PATH),
    );
    rewrite.incarnation += 1;

    let restated = router.with_restated_value(rewrite);

    assert_eq!(restated.entry.value, None);
}

/// A drop row and a catalog row restate with no value even when the store
/// holds one for their identity at their own incarnation: the repair row
/// decides whether a value is carried at all, never the store.
///
/// Mutation check: answer true for every row in
/// `RecordedLearnedEntry::writes_value` -> red on both rows.
#[test]
fn drop_and_catalog_rows_restate_without_a_value_even_when_one_is_planted() {
    let router = router_with_three_verdicts();
    let planted = VerdictValue::Shape(MEMBER);
    let rows = [
        field_key(crate::router::field_repair::TEST_UNSUPPORTED_PATH),
        "web_search".to_string(),
    ];

    for capability in &rows {
        let row = recorded(&router, capability);
        plant_value(&router, &row, planted);
        assert_eq!(
            router.field_verdicts.verdict_value(
                &FieldVerdictKey::from_capability_key(
                    crate::state_key::StateKey::parse(LANE).expect("a lane"),
                    capability.clone(),
                    KIND.to_string(),
                ),
                row.incarnation,
            ),
            Some(planted),
            "control: the planted value is readable for {capability}",
        );

        let restated = router.with_restated_value(row);

        assert_eq!(restated.entry.value, None, "{capability}");
    }
}

// ---------------------------------------------------------------------------
// The surface snapshot carries each row's value at its own incarnation
// ---------------------------------------------------------------------------

fn snapshot_row(router: &Router, capability: &str) -> LearnedRegistryEntry {
    router
        .learned_capability_snapshot()
        .into_iter()
        .find(|row| row.feature_key == capability)
        .expect("the verdict is resident in the surface snapshot")
}

fn lane_key(capability: &str) -> FieldVerdictKey {
    FieldVerdictKey::from_capability_key(
        crate::state_key::StateKey::parse(LANE).expect("a lane"),
        capability.to_string(),
        KIND.to_string(),
    )
}

/// The surface snapshot carries the rewrite verdict's value for the
/// incarnation the row was captured at.
///
/// Mutation check: map the owned rows with `into_entry` alone, skipping
/// `with_restated_value`, in `learned_capability_snapshot` -> red.
#[test]
fn a_surface_snapshot_row_carries_the_value_recorded_at_its_incarnation() {
    let router = router_with_three_verdicts();
    let capability = field_key(crate::router::field_repair::TEST_REWRITE_PATH);

    let row = snapshot_row(&router, &capability);

    assert_eq!(row.value, Some(VerdictValue::Shape(MEMBER)));
}

/// The value store has moved on to the next lifecycle (incarnation N+1, a
/// different value) while the resident row is still at N: the row captured
/// at N must not show N+1's value. The store keeps one value per identity,
/// so N's own value is gone and the row honestly carries none.
///
/// Mutation check: read `latest` by key instead of `verdict_value` at the
/// row's incarnation in `with_restated_value` -> red (the row shows N+1's
/// value).
#[test]
fn a_surface_snapshot_row_never_shows_a_value_recorded_for_a_later_incarnation() {
    let router = router_with_three_verdicts();
    let capability = field_key(crate::router::field_repair::TEST_REWRITE_PATH);
    let captured = recorded(&router, &capability);
    let later = VerdictValue::Shape(crate::router::field_repair::TEST_REWRITE_ACCEPTED[0]);
    assert_ne!(
        later,
        VerdictValue::Shape(MEMBER),
        "premise: a different value"
    );

    router.field_verdicts.seed_value_from_rebuild(
        &lane_key(&capability),
        captured.incarnation + 1,
        Some(later),
    );
    let row = snapshot_row(&router, &capability);

    assert_eq!(
        recorded(&router, &capability).incarnation,
        captured.incarnation,
        "premise: the resident row is still at N",
    );
    assert_eq!(row.value, None);
}

/// Drop rows and catalog rows reach the surface with no value even when the
/// store holds one for their identity at their own incarnation.
///
/// Mutation check: answer true for every row in
/// `RecordedLearnedEntry::writes_value` -> red on both rows.
#[test]
fn drop_and_catalog_rows_reach_the_surface_snapshot_without_a_value() {
    let router = router_with_three_verdicts();
    let planted = VerdictValue::Shape(MEMBER);
    let rows = [
        field_key(crate::router::field_repair::TEST_UNSUPPORTED_PATH),
        "web_search".to_string(),
    ];

    for capability in &rows {
        let captured = recorded(&router, capability);
        plant_value(&router, &captured, planted);
        assert_eq!(
            router
                .field_verdicts
                .verdict_value(&lane_key(capability), captured.incarnation),
            Some(planted),
            "control: the planted value is readable for {capability}",
        );

        let row = snapshot_row(&router, capability);

        assert_eq!(row.value, None, "{capability}");
    }
}

/// Only a row whose repair writes a value asks the value store for one, so a
/// snapshot of dropped fields and catalog keys never locks it.
///
/// Mutation check: drop the `writes_value` check in `with_restated_value` ->
/// red on both counts.
#[test]
fn a_surface_snapshot_reads_the_value_store_only_for_a_row_that_writes_a_value() {
    let router = router_with_three_verdicts();
    let rows_and_value_reads = || {
        let before = router.field_verdicts.value_reads();
        let rows = router.learned_capability_snapshot().len();
        (rows, router.field_verdicts.value_reads() - before)
    };

    let with_the_rewrite = rows_and_value_reads();
    assert!(router.learned_capabilities.remove_keyed(
        LANE,
        &field_key(crate::router::field_repair::TEST_REWRITE_PATH),
        KIND,
    ));
    let without_it = rows_and_value_reads();

    assert_eq!([with_the_rewrite, without_it], [(3, 1), (2, 0)]);
}

// ---------------------------------------------------------------------------
// The restated value lives in the row's single value slot
// ---------------------------------------------------------------------------

/// A restated field verdict carries, in its entry's value slot, exactly what
/// the store holds at the snapshotted incarnation; a catalog row restated
/// beside it carries none although the store holds one for its identity.
///
/// Mutation check: make `with_restated_value` return `recorded` unchanged ->
/// red on the field row.
#[test]
fn a_restated_field_verdict_holds_the_store_value_in_its_entry_slot() {
    let router = router_with_three_verdicts();
    let field = recorded(
        &router,
        &field_key(crate::router::field_repair::TEST_REWRITE_PATH),
    );
    let catalog = recorded(&router, "web_search");
    plant_value(&router, &catalog, VerdictValue::Shape(MEMBER));
    let stored_field = router
        .field_verdicts
        .verdict_value(&lane_key(&field.entry.feature_key), field.incarnation);
    let stored_catalog = router
        .field_verdicts
        .verdict_value(&lane_key("web_search"), catalog.incarnation);
    assert!(
        stored_field.is_some(),
        "premise: the store holds the field value"
    );
    assert!(
        stored_catalog.is_some(),
        "control: the planted catalog value is readable",
    );

    let restated_field = router.with_restated_value(field);
    let restated_catalog = router.with_restated_value(catalog);

    assert_eq!(restated_field.entry.value, stored_field);
    assert_eq!(restated_field.into_entry().value, stored_field);
    assert_eq!(restated_catalog.entry.value, None);
}

/// What a replay leaves of a rewrite refusal that expired long ago:
/// its value and canary state, on a clock that can hold the refusal's time or
/// on one that began after it.
#[test]
fn an_expired_refusal_keeps_its_value_and_canary_only_with_its_entry() {
    const COUNTED: &str = r#"
[providers.counted]
format = "anthropic-messages"
base_url = "https://counted.example.test"
credential = "literal:k"
auth = "x-api-key"
"#;
    let capability = field_key(crate::router::field_repair::TEST_REWRITE_PATH);
    let left = |lane: &str, kind: &str, is_ahead: bool| {
        let config = format!("{ALPHA}{COUNTED}");
        let router = Router::new(Arc::new(toml::from_str(&config).expect("valid test toml")));
        let mut row = broken(1, &capability, Some(format!("shape:{MEMBER}")));
        row.state_key = lane.to_string();
        row.provider_kind = kind.to_string();
        let summary = if is_ahead {
            router.rebuild_learned_from_ledger(&AheadLedger(Ledger(vec![row])))
        } else {
            row.observed_at -= std::time::Duration::from_hours(1000);
            router.rebuild_learned_from_ledger(&Ledger(vec![row]))
        };
        assert_eq!(summary.replayed_negative, 1, "premise: the row replayed");
        let key = FieldVerdictKey::from_capability_key(
            crate::state_key::StateKey::parse(lane).expect("a lane"),
            capability.clone(),
            kind.to_string(),
        );
        (
            router.learned_capabilities.recorded_snapshot().len(),
            router.field_verdicts.values_held_for_tests(&key),
            router.field_verdicts.canaries().snapshot(&key),
        )
    };

    let ordinary = left(LANE, KIND, false);
    assert_eq!(ordinary.0, 1);
    assert_eq!(ordinary.1, Some(VerdictValue::Shape(MEMBER)));
    assert!(ordinary.2.is_some());
    assert_eq!(left(LANE, KIND, true), ordinary);

    let counted = ("counted#claude-sonnet-4-5", "anthropic-api");
    let held = left(counted.0, counted.1, false);
    assert_eq!((held.0, held.1), (1, Some(VerdictValue::Shape(MEMBER))));
    assert_eq!(left(counted.0, counted.1, true), (0, None, None));
}
