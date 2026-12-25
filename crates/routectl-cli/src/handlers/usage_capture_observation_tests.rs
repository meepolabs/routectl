//! The request observation slot reaches the persisted ledger row: each of
//! the five per-request counts, the probe flag, and (when the dispatch meta
//! never arrived) the last target's served identity. Every assertion reads
//! the row back from the database, not the in-memory record, so a column
//! the writer failed to bind would show here.

use super::*;
use routectl_core::{EligibilityReason, Message, MessageContent, Role, WalkCounts};
use routectl_usage::{CHANNEL_CAPACITY, ShutdownOutcome, UsageWriter};
use serde_json::json;

const ROW_ID: &str = "observed-row";

fn request() -> routectl_core::ChatRequest {
    routectl_core::ChatRequest {
        model: "requested".to_string(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

/// A capture over a fresh slot and a readable database.
///
/// [`rig`] creates the schema before the writer starts, so creating and
/// migrating a fresh database is not charged to the drain deadline of a
/// writer shut down moments after it starts. It does blocking IO, so an
/// async test builds it on the blocking pool.
struct Rig {
    capture: UsageCapture,
    slot: RequestObservation,
    handle: UsageHandle,
    writer: UsageWriter,
    _dir: tempfile::TempDir,
    db_path: std::path::PathBuf,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    routectl_usage::open(&db_path)
        .map(drop)
        .expect("create the usage schema before the writer starts");
    let (handle, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);
    let slot = RequestObservation::new();
    let draft = build_usage_draft(
        "anthropic",
        &request(),
        ROW_ID.to_string(),
        routectl_usage::Harness::Other,
    );
    let capture = UsageCapture::new(draft, handle.clone(), "ingress-1".to_string(), slot.clone());
    Rig {
        capture,
        slot,
        handle,
        writer,
        _dir: dir,
        db_path,
    }
}

/// The observation columns of the one persisted row.
#[derive(Debug, PartialEq, Eq)]
struct ObservedRow {
    counts: [Option<i64>; 5],
    probe: Option<i64>,
    operation: Option<String>,
    alias: String,
    model: Option<String>,
    upstream: Option<String>,
    provider: Option<String>,
    provider_kind: Option<String>,
    seat: Option<String>,
}

impl Rig {
    /// Finalize the capture by dropping it (or by `finish`), require the
    /// writer to report a complete drain, and read the row back.
    ///
    /// `UsageWriter::shutdown` blocks, so an async test calls this from the
    /// blocking pool, never on a runtime worker.
    fn persist(self, finish: impl FnOnce(UsageCapture)) -> ObservedRow {
        let Self {
            capture,
            slot: _,
            handle,
            writer,
            _dir,
            db_path,
        } = self;
        finish(capture);
        drop(handle);
        assert_eq!(
            writer.shutdown(),
            ShutdownOutcome::Drained,
            "the usage writer must drain the finalized row before it is read"
        );
        read_row(&db_path)
    }

    /// Finalize and require a complete drain like [`Self::persist`], handing
    /// back the temp dir so the caller reads the database before it is
    /// removed.
    fn persist_keeping_dir(self, finish: impl FnOnce(UsageCapture)) -> tempfile::TempDir {
        let Self {
            capture,
            slot: _,
            handle,
            writer,
            _dir,
            db_path: _,
        } = self;
        finish(capture);
        drop(handle);
        assert_eq!(
            writer.shutdown(),
            ShutdownOutcome::Drained,
            "the usage writer must drain the finalized row before it is read"
        );
        _dir
    }
}

fn read_row(db_path: &std::path::Path) -> ObservedRow {
    let conn = rusqlite::Connection::open(db_path).expect("read open");
    conn.query_row(
        "SELECT wire_losses, translation_drops, local_refusals, field_repairs, \
                missing_terminals, probe, operation, alias, model, upstream, provider, \
                provider_kind, seat \
         FROM requests WHERE request_id = ?1",
        [ROW_ID],
        |r| {
            Ok(ObservedRow {
                counts: [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?],
                probe: r.get(5)?,
                operation: r.get(6)?,
                alias: r.get(7)?,
                model: r.get(8)?,
                upstream: r.get(9)?,
                provider: r.get(10)?,
                provider_kind: r.get(11)?,
                seat: r.get(12)?,
            })
        },
    )
    .expect("exactly one persisted row")
}

fn finalize_ok(mut capture: UsageCapture) {
    capture.finalize(Outcome::Ok);
}

/// Persist a row after `bump` touched the slot; return its five counts.
fn counts_after(bump: impl FnOnce(&RequestObservation)) -> [Option<i64>; 5] {
    let rig = rig();
    bump(&rig.slot);
    rig.persist(finalize_ok).counts
}

#[test]
fn a_wire_loss_on_the_slot_persists_in_wire_losses_only() {
    let counts = counts_after(|slot| slot.add_wire_losses(1));

    assert_eq!(counts, [Some(1), Some(0), Some(0), Some(0), Some(0)]);
}

#[test]
fn a_translation_drop_on_the_slot_persists_in_translation_drops_only() {
    let counts = counts_after(|slot| {
        slot.note_translation_drop("lane", "class");
    });

    assert_eq!(counts, [Some(0), Some(1), Some(0), Some(0), Some(0)]);
}

#[test]
fn a_local_refusal_on_the_slot_persists_in_local_refusals_only() {
    let counts = counts_after(RequestObservation::add_local_refusal);

    assert_eq!(counts, [Some(0), Some(0), Some(1), Some(0), Some(0)]);
}

#[test]
fn a_field_repair_on_the_slot_persists_in_field_repairs_only() {
    let counts = counts_after(|slot| slot.set_field_repairs(1));

    assert_eq!(counts, [Some(0), Some(0), Some(0), Some(1), Some(0)]);
}

#[test]
fn a_missing_terminal_on_the_slot_persists_in_missing_terminals_only() {
    let counts = counts_after(RequestObservation::add_missing_terminal);

    assert_eq!(counts, [Some(0), Some(0), Some(0), Some(0), Some(1)]);
}

#[test]
fn an_untouched_slot_persists_zero_counts_no_probe_and_an_inference() {
    let row = rig().persist(finalize_ok);

    assert_eq!(row.counts, [Some(0); 5], "zero, not NULL");
    assert_eq!(row.probe, Some(0));
    assert_eq!(row.operation.as_deref(), Some("inference"));
}

#[test]
fn a_probe_slot_persists_probe_one() {
    let rig = rig();
    rig.slot.set_probe(true);

    let row = rig.persist(finalize_ok);

    assert_eq!(row.probe, Some(1));
}

fn last_target() -> ServedIdentity {
    ServedIdentity {
        alias: Some("slot-alias".to_string()),
        model: Some("slot-model".to_string()),
        upstream: Some("slot-upstream".to_string()),
        provider: Some("slot-provider".to_string()),
        provider_kind: Some("slot-kind".to_string()),
        seat: Some("slot-seat".to_string()),
    }
}

#[test]
fn a_dropped_capture_without_meta_persists_the_slots_last_target() {
    let rig = rig();
    rig.slot.set_last_target(last_target());

    let row = rig.persist(drop);

    assert_eq!(
        (
            row.alias.as_str(),
            row.model.as_deref(),
            row.upstream.as_deref(),
            row.provider.as_deref(),
            row.provider_kind.as_deref(),
            row.seat.as_deref(),
        ),
        (
            "slot-alias",
            Some("slot-model"),
            Some("slot-upstream"),
            Some("slot-provider"),
            Some("slot-kind"),
            Some("slot-seat"),
        )
    );
}

#[test]
fn a_dropped_capture_with_an_empty_slot_keeps_the_requested_alias() {
    let row = rig().persist(drop);

    assert_eq!(row.alias, "requested");
    assert_eq!(row.provider, None);
}

#[tokio::test]
async fn observed_meta_identity_wins_over_the_slots_last_target() {
    // Arrange: the meta names the target that served; the slot names a
    // different one, so the row shows which source won.
    let meta = super::tests::any_dispatch_meta().await;
    let mut rig = tokio::task::spawn_blocking(rig)
        .await
        .expect("rig construction task");
    rig.slot.set_last_target(last_target());
    rig.capture.observe_meta(&meta, 0, 0);

    // Act
    let row = tokio::task::spawn_blocking(move || rig.persist(finalize_ok))
        .await
        .expect("persist task");

    // Assert
    assert!(
        meta.served_provider.is_some(),
        "the meta names a served target"
    );
    assert_eq!(row.alias, meta.resolved_alias);
    assert_eq!(row.provider, meta.served_provider);
    assert_eq!(row.upstream, meta.served_upstream);
    assert_eq!(row.seat, meta.served_seat);
}

const SKIP_COLUMNS: &str = "skip_credential_unusable, skip_account_parked, skip_breaker_open, \
     skip_rate_limited, skip_capability, skip_context_window";

/// The six skip columns of the one persisted row, in [`SKIP_COLUMNS`] order.
fn read_skips(db_path: &std::path::Path) -> [Option<i64>; 6] {
    let conn = rusqlite::Connection::open(db_path).expect("read open");
    conn.query_row(
        &format!("SELECT {SKIP_COLUMNS} FROM requests WHERE request_id = ?1"),
        [ROW_ID],
        |r| {
            Ok([
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ])
        },
    )
    .expect("exactly one persisted row")
}

#[test]
fn each_skip_reason_on_the_slot_persists_in_its_own_column_only() {
    for (column, reason) in EligibilityReason::ALL.into_iter().enumerate() {
        // Arrange
        let rig = rig();
        rig.slot.add_skip(reason);
        rig.slot.add_skip(reason);
        let db_path = rig.db_path.clone();

        // Act
        let dir = rig.persist_keeping_dir(finalize_ok);

        // Assert
        let mut expected = [Some(0); 6];
        expected[column] = Some(2);
        assert_eq!(read_skips(&db_path), expected, "{reason:?}");
        drop(dir);
    }
}

#[test]
fn the_skip_columns_are_named_for_exactly_the_eligibility_tokens() {
    // Arrange
    let rig = rig();
    let db_path = rig.db_path.clone();
    let dir = rig.persist_keeping_dir(finalize_ok);
    let conn = rusqlite::Connection::open(&db_path).expect("read open");

    // Act
    let mut stmt = conn
        .prepare(
            "SELECT name FROM pragma_table_info('requests') WHERE name LIKE 'skip\\_%' ESCAPE '\\' \
             ORDER BY cid",
        )
        .expect("prepare");
    let suffixes: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .expect("query")
        .map(|name| {
            let name = name.expect("column name");
            name.strip_prefix("skip_")
                .expect("filtered prefix")
                .to_string()
        })
        .collect();

    // Assert
    let tokens: Vec<&str> = EligibilityReason::ALL
        .iter()
        .map(|reason| reason.as_str())
        .collect();
    assert_eq!(suffixes, tokens, "one column per token, in token order");
    for suffix in &suffixes {
        assert!(
            EligibilityReason::from_token(suffix).is_some(),
            "{suffix} names a reason"
        );
    }
    drop(dir);
}

const WALK_COLUMNS: &str = "request_caused_failures, excluded_endpoint, excluded_model, \
     excluded_target, excluded_probe_run";

/// The five walk columns of the one persisted row, in [`WALK_COLUMNS`] order.
fn read_walk(db_path: &std::path::Path) -> [Option<i64>; 5] {
    let conn = rusqlite::Connection::open(db_path).expect("read open");
    conn.query_row(
        &format!("SELECT {WALK_COLUMNS} FROM requests WHERE request_id = ?1"),
        [ROW_ID],
        |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]),
    )
    .expect("exactly one persisted row")
}

#[test]
fn each_walk_count_on_the_slot_persists_in_its_own_column_only() {
    let rows: [(&str, WalkCounts); 5] = [
        ("request_caused", WalkCounts::new(3, 0, 0, 0, 0)),
        ("excluded_endpoint", WalkCounts::new(0, 3, 0, 0, 0)),
        ("excluded_model", WalkCounts::new(0, 0, 3, 0, 0)),
        ("excluded_target", WalkCounts::new(0, 0, 0, 3, 0)),
        ("excluded_probe_run", WalkCounts::new(0, 0, 0, 0, 3)),
    ];
    for (column, (name, walk)) in rows.into_iter().enumerate() {
        // Arrange
        let rig = rig();
        rig.slot.set_walk_counts(walk);
        let db_path = rig.db_path.clone();

        // Act
        let dir = rig.persist_keeping_dir(finalize_ok);

        // Assert
        let mut expected = [Some(0); 5];
        expected[column] = Some(3);
        assert_eq!(read_walk(&db_path), expected, "{name}");
        drop(dir);
    }
}

#[test]
fn an_unstamped_walk_persists_zero_walk_counts_not_null() {
    let rig = rig();
    let db_path = rig.db_path.clone();

    let dir = rig.persist_keeping_dir(finalize_ok);

    assert_eq!(read_walk(&db_path), [Some(0); 5]);
    drop(dir);
}

/// The one persisted row's `translation_drops` and raw `extra` text.
fn read_drops_and_extra(db_path: &std::path::Path) -> (Option<i64>, Option<String>) {
    let conn = rusqlite::Connection::open(db_path).expect("read open");
    conn.query_row(
        "SELECT translation_drops, extra FROM requests WHERE request_id = ?1",
        [ROW_ID],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .expect("exactly one persisted row")
}

/// How a request's capture ends.
type Finish = fn(UsageCapture);

fn cut_mid_stream(mut capture: UsageCapture) {
    capture.mark_stream_stage(StreamStage::MidStream);
    capture.finalize(Outcome::UpstreamError);
}

#[test]
fn a_row_names_each_kind_of_lost_content_once_beside_its_other_extra_keys() {
    type Kinds = &'static [(&'static str, &'static str)];
    type Row = (&'static str, Kinds, Finish, i64, Value);
    let two_lanes: Kinds = &[("lane-b", "class-a"), ("lane-a", "class-b")];
    let rows: [Row; 5] = [
        (
            "one kind",
            &[("lane-a", "class-a")],
            finalize_ok,
            1,
            json!({"translation_kinds": {"dropped": ["lane-a/class-a"]}}),
        ),
        (
            "seen again by a retry, noted out of order",
            &[
                ("lane-a", "class-b"),
                ("lane-a", "class-a"),
                ("lane-a", "class-b"),
            ],
            finalize_ok,
            2,
            json!({"translation_kinds": {"dropped": ["lane-a/class-a", "lane-a/class-b"]}}),
        ),
        (
            "two lanes",
            two_lanes,
            finalize_ok,
            2,
            json!({"translation_kinds": {"dropped": ["lane-a/class-b", "lane-b/class-a"]}}),
        ),
        (
            "a stream cut early",
            two_lanes,
            cut_mid_stream,
            2,
            json!({
                "stream_stage": "mid_stream",
                "translation_kinds": {"dropped": ["lane-a/class-b", "lane-b/class-a"]}
            }),
        ),
        (
            "a capture dropped unfinished",
            two_lanes,
            drop,
            2,
            json!({"translation_kinds": {"dropped": ["lane-a/class-b", "lane-b/class-a"]}}),
        ),
    ];
    for (name, noted, finish, count, expected) in rows {
        // Arrange
        let rig = rig();
        for (lane, class) in noted {
            rig.slot.note_translation_drop(lane, class);
        }
        let db_path = rig.db_path.clone();

        // Act
        let dir = rig.persist_keeping_dir(finish);

        // Assert
        let (drops, extra) = read_drops_and_extra(&db_path);
        let extra: Option<Value> =
            extra.map(|text| serde_json::from_str(&text).expect("extra is JSON"));
        assert_eq!((drops, extra), (Some(count), Some(expected)), "{name}");
        drop(dir);
    }
}

#[test]
fn a_row_names_odd_events_apart_from_what_was_lost_and_outside_the_number() {
    type Pairs = &'static [(&'static str, &'static str)];
    let odd: Pairs = &[
        ("lane-b", "odd-a"),
        ("lane-a", "odd-b"),
        ("lane-b", "odd-a"),
    ];
    let named = json!(["lane-a/odd-b", "lane-b/odd-a"]);
    let rows: [(&str, Pairs, Pairs, i64, Value); 3] = [
        ("alone", odd, &[], 0, json!({"odd_events": named})),
        (
            "beside a loss",
            odd,
            &[("lane-a", "class-a")],
            1,
            json!({"dropped": ["lane-a/class-a"], "odd_events": named}),
        ),
        (
            "none, beside a loss",
            &[],
            &[("lane-a", "class-a")],
            1,
            json!({"dropped": ["lane-a/class-a"]}),
        ),
    ];
    for (name, odd, lost, count, expected) in rows {
        // Arrange
        let rig = rig();
        for (lane, kind) in odd {
            rig.slot.note_odd_event(lane, kind);
        }
        for (lane, class) in lost {
            rig.slot.note_translation_drop(lane, class);
        }
        let db_path = rig.db_path.clone();

        // Act
        let dir = rig.persist_keeping_dir(finalize_ok);

        // Assert
        let (drops, extra) = read_drops_and_extra(&db_path);
        let extra: Option<Value> =
            extra.map(|text| serde_json::from_str(&text).expect("extra is JSON"));
        assert_eq!(
            (drops, extra),
            (Some(count), Some(json!({"translation_kinds": expected}))),
            "{name}"
        );
        drop(dir);
    }
}

#[test]
fn a_row_that_lost_nothing_keeps_the_extra_it_had() {
    let rows: [(&str, Finish, Option<&str>); 3] = [
        ("no other key", finalize_ok, None),
        ("a capture dropped unfinished", drop, None),
        (
            "another key",
            cut_mid_stream,
            Some(r#"{"stream_stage":"mid_stream"}"#),
        ),
    ];
    for (name, finish, expected) in rows {
        // Arrange: a lane that was reached is not a loss.
        let rig = rig();
        rig.slot.note_lane_seen("lane-a");
        let db_path = rig.db_path.clone();

        // Act
        let dir = rig.persist_keeping_dir(finish);

        // Assert
        let (drops, extra) = read_drops_and_extra(&db_path);
        assert_eq!((drops, extra.as_deref()), (Some(0), expected), "{name}");
        drop(dir);
    }
}

#[test]
fn kinds_are_countable_in_sql_beside_rows_that_only_hold_the_number() {
    // Arrange: two rows as written before the kinds were saved, one of them
    // with another `extra` key, and one row that names its kinds.
    let rig = rig();
    for (id, extra) in [
        ("older-bare", None),
        ("older-extra", Some(json!({"stream_stage": "mid_stream"}))),
    ] {
        rig.handle.try_send(UsageRecord {
            request_id: id.to_string(),
            translation_drops: 3,
            extra,
            ..UsageRecord::default()
        });
    }
    rig.slot.note_translation_drop("lane-a", "class-a");
    rig.slot.note_translation_drop("lane-b", "class-a");
    let db_path = rig.db_path.clone();

    // Act
    let dir = rig.persist_keeping_dir(finalize_ok);

    // Assert
    let conn = rusqlite::Connection::open(&db_path).expect("read open");
    let mut query = conn
        .prepare(
            "SELECT value, count(*) FROM requests, \
             json_each(extra, '$.translation_kinds.dropped') GROUP BY value ORDER BY value",
        )
        .expect("prepare");
    let kinds: Vec<(String, i64)> = query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    let total: i64 = conn
        .query_row("SELECT sum(translation_drops) FROM requests", [], |r| {
            r.get(0)
        })
        .expect("sum");
    assert_eq!(
        kinds,
        [
            ("lane-a/class-a".to_string(), 1),
            ("lane-b/class-a".to_string(), 1),
        ]
    );
    assert_eq!(total, 8);
    drop(dir);
}
