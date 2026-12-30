//! Column placement of the `requests` INSERT: every column `UsageRecord`
//! writes, read back by name, and the v0.10.0 INSERT against a ledger this
//! build opened.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::Connection;
use rusqlite::types::Value;
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::record::{Harness, Operation, Outcome};
use crate::test_support::drain_writer;

/// The `requests` columns the DDL keeps but this build never writes.
pub(super) const WRITE_STOPPED: [&str; 14] = [
    "strategy",
    "reduction_strategy",
    "selection_decision",
    "would_trim_tokens",
    "would_trim_break_even_k",
    "would_trim_k_floor",
    "would_trim_shadow_misfire",
    "would_trim_dedup_tokens",
    "would_trim_supersession_tokens",
    "would_trim_path_units",
    "would_trim_path_extractable",
    "would_trim_recorder_version",
    "would_trim_raw_marks",
    "would_trim_context_fraction",
];

/// The INSERT of the v0.10.0 release, which wrote the v23 ledgers this build
/// upgrades, and which a v0.10.0 process that opened its ledger before the
/// upgrade keeps running. Verbatim `INSERT_SQL` from
/// `git show v0.10.0:crates/routectl-usage/src/writer.rs`; never edit it to
/// follow the current writer.
const V0_10_0_INSERT_SQL: &str = "\
INSERT OR IGNORE INTO requests (
    ts_start, ts_end, request_id, ingress_dialect, requested_model, alias,
    model, upstream, provider, provider_kind, seat, session_id,
    stream, max_tokens_req, tool_count, thinking_req, thinking_req_kind,
    msg_count, service_tier,
    outcome, http_status, error_class, finish_reason, attempt_count, fallback_count,
    latency_ms, ttfb_ms,
    input_tokens, output_tokens, reasoning_tokens, cache_read, cache_write_5m,
    cache_write_1h, server_tool_use,
    quota_claim, quota_status, quota_overage_status, quota_utilization,
    quota_overage_utilization, quota_reset, quota_extras,
    extra,
    would_trim_tokens,
    would_trim_break_even_k,
    would_trim_k_floor,
    would_trim_shadow_misfire,
    would_trim_dedup_tokens,
    would_trim_supersession_tokens,
    would_trim_path_units,
    would_trim_path_extractable,
    would_trim_recorder_version,
    would_trim_context_fraction,
    resolved_class,
    calib_estimated_tokens,
    calib_prompt_tokens,
    reduction_decision,
    reduction_strings_compressed,
    reduction_strings_skipped,
    reduction_strings_rejected,
    reduction_bytes_saved,
    cache_front_decision,
    cache_terminal_decision,
    prefix_epoch_event,
    operation, probe, harness,
    wire_losses, translation_drops, local_refusals, field_repairs, missing_terminals,
    skip_credential_unusable, skip_account_parked, skip_breaker_open,
    skip_rate_limited, skip_capability, skip_context_window,
    request_caused_failures, excluded_endpoint, excluded_model,
    excluded_target, excluded_probe_run,
    cache_write_tokens, cache_write_lifetimes
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6,
    ?7, ?8, ?9, ?10, ?11, ?12,
    ?13, ?14, ?15, ?16, ?17,
    ?18, ?19,
    ?20, ?21, ?22, ?23, ?24, ?25,
    ?26, ?27,
    ?28, ?29, ?30, ?31, ?32,
    ?33, ?34,
    ?35, ?36, ?37, ?38,
    ?39, ?40, ?41,
    ?42,
    ?43,
    ?44,
    ?45,
    ?46,
    ?47,
    ?48,
    ?49,
    ?50,
    ?51,
    ?52,
    ?53,
    ?54,
    ?55,
    ?56,
    ?57,
    ?58,
    ?59,
    ?60,
    ?61,
    ?62,
    ?63,
    ?64, ?65, ?66,
    ?67, ?68, ?69, ?70, ?71,
    ?72, ?73, ?74,
    ?75, ?76, ?77,
    ?78, ?79, ?80,
    ?81, ?82,
    ?83, ?84
)";

/// The four columns v0.10.0 already left out of its INSERT.
const V0_10_0_OMITTED: [&str; 4] = [
    "strategy",
    "reduction_strategy",
    "selection_decision",
    "would_trim_raw_marks",
];

/// How many `requests` columns v0.10.0 knew.
const V0_10_0_COLUMN_COUNT: usize = 88;

fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

/// A record with a value in every field. No `..`, so a new field does not
/// compile until it is given a value here.
fn full_record() -> UsageRecord {
    UsageRecord {
        ts_start: 1_001,
        ts_end: 1_002,
        request_id: "v-request-id".into(),
        ingress_dialect: "v-dialect".into(),
        requested_model: "v-requested-model".into(),
        alias: "v-alias".into(),
        model: Some("v-model".into()),
        upstream: Some("v-upstream".into()),
        provider: Some("v-provider".into()),
        provider_kind: Some("v-provider-kind".into()),
        seat: Some("v-seat".into()),
        session_id: Some("v-session".into()),
        stream: true,
        max_tokens_req: Some(1_003),
        tool_count: 1_004,
        thinking_req: Some(1_005),
        thinking_req_kind: Some("v-thinking-kind".into()),
        msg_count: 1_006,
        service_tier: Some("v-tier".into()),
        outcome: Outcome::Timeout,
        http_status: Some(504),
        error_class: Some("v-error-class".into()),
        resolved_class: Some("v-resolved-class".into()),
        finish_reason: Some("v-finish".into()),
        attempt_count: 1_007,
        fallback_count: 1_008,
        calib_estimated_tokens: Some(1_009),
        calib_prompt_tokens: Some(1_010),
        reduction_decision: Some("v-reduction".into()),
        reduction_strings_compressed: Some(1_011),
        reduction_strings_skipped: Some(1_012),
        reduction_strings_rejected: Some(1_013),
        reduction_bytes_saved: Some(1_014),
        cache_front_decision: Some("v-front".into()),
        cache_terminal_decision: Some("v-terminal".into()),
        prefix_epoch_event: Some(2),
        operation: Operation::CountTokens,
        probe: false,
        harness: Harness::CodexCli,
        wire_losses: 1_015,
        translation_drops: 1_016,
        local_refusals: 1_017,
        field_repairs: 1_018,
        missing_terminals: 1_019,
        skip_credential_unusable: 1_020,
        skip_account_parked: 1_021,
        skip_breaker_open: 1_022,
        skip_rate_limited: 1_023,
        skip_capability: 1_024,
        skip_context_window: 1_025,
        request_caused_failures: 1_026,
        excluded_endpoint: 1_027,
        excluded_model: 1_028,
        excluded_target: 1_029,
        excluded_probe_run: 1_030,
        latency_ms: 1_031,
        ttfb_ms: Some(1_032),
        input_tokens: Some(1_033),
        output_tokens: Some(1_034),
        reasoning_tokens: Some(1_035),
        cache_read: Some(1_036),
        cache_write_5m: Some(1_037),
        cache_write_1h: Some(1_038),
        cache_write_tokens: Some(1_039),
        cache_write_lifetimes: Some(BTreeMap::from([(300, 1_000), (3_600, 39)])),
        server_tool_use: Some(json!({"web_search": 3})),
        quota_claim: Some("v-claim".into()),
        quota_status: Some("v-quota-status".into()),
        quota_overage_status: Some("v-overage-status".into()),
        quota_utilization: Some(0.25),
        quota_overage_utilization: Some(0.75),
        quota_reset: Some(1_040),
        quota_extras: Some(json!({"plan": "pro"})),
        extra: Some(json!({"note": "n"})),
    }
}

/// What [`full_record`] persists, by column name.
fn full_row() -> Vec<(&'static str, Value)> {
    vec![
        ("ts_start", Value::Integer(1_001)),
        ("ts_end", Value::Integer(1_002)),
        ("request_id", text("v-request-id")),
        ("ingress_dialect", text("v-dialect")),
        ("requested_model", text("v-requested-model")),
        ("alias", text("v-alias")),
        ("model", text("v-model")),
        ("upstream", text("v-upstream")),
        ("provider", text("v-provider")),
        ("provider_kind", text("v-provider-kind")),
        ("seat", text("v-seat")),
        ("session_id", text("v-session")),
        ("stream", Value::Integer(1)),
        ("max_tokens_req", Value::Integer(1_003)),
        ("tool_count", Value::Integer(1_004)),
        ("thinking_req", Value::Integer(1_005)),
        ("thinking_req_kind", text("v-thinking-kind")),
        ("msg_count", Value::Integer(1_006)),
        ("service_tier", text("v-tier")),
        ("outcome", text("timeout")),
        ("http_status", Value::Integer(504)),
        ("error_class", text("v-error-class")),
        ("finish_reason", text("v-finish")),
        ("attempt_count", Value::Integer(1_007)),
        ("fallback_count", Value::Integer(1_008)),
        ("latency_ms", Value::Integer(1_031)),
        ("ttfb_ms", Value::Integer(1_032)),
        ("input_tokens", Value::Integer(1_033)),
        ("output_tokens", Value::Integer(1_034)),
        ("reasoning_tokens", Value::Integer(1_035)),
        ("cache_read", Value::Integer(1_036)),
        ("cache_write_5m", Value::Integer(1_037)),
        ("cache_write_1h", Value::Integer(1_038)),
        ("server_tool_use", text(r#"{"web_search":3}"#)),
        ("quota_claim", text("v-claim")),
        ("quota_status", text("v-quota-status")),
        ("quota_overage_status", text("v-overage-status")),
        ("quota_utilization", Value::Real(0.25)),
        ("quota_overage_utilization", Value::Real(0.75)),
        ("quota_reset", Value::Integer(1_040)),
        ("quota_extras", text(r#"{"plan":"pro"}"#)),
        ("extra", text(r#"{"note":"n"}"#)),
        ("resolved_class", text("v-resolved-class")),
        ("calib_estimated_tokens", Value::Integer(1_009)),
        ("calib_prompt_tokens", Value::Integer(1_010)),
        ("reduction_decision", text("v-reduction")),
        ("reduction_strings_compressed", Value::Integer(1_011)),
        ("reduction_strings_skipped", Value::Integer(1_012)),
        ("reduction_strings_rejected", Value::Integer(1_013)),
        ("reduction_bytes_saved", Value::Integer(1_014)),
        ("cache_front_decision", text("v-front")),
        ("cache_terminal_decision", text("v-terminal")),
        ("prefix_epoch_event", Value::Integer(2)),
        ("operation", text("count_tokens")),
        ("probe", Value::Integer(0)),
        ("harness", text("codex_cli")),
        ("wire_losses", Value::Integer(1_015)),
        ("translation_drops", Value::Integer(1_016)),
        ("local_refusals", Value::Integer(1_017)),
        ("field_repairs", Value::Integer(1_018)),
        ("missing_terminals", Value::Integer(1_019)),
        ("skip_credential_unusable", Value::Integer(1_020)),
        ("skip_account_parked", Value::Integer(1_021)),
        ("skip_breaker_open", Value::Integer(1_022)),
        ("skip_rate_limited", Value::Integer(1_023)),
        ("skip_capability", Value::Integer(1_024)),
        ("skip_context_window", Value::Integer(1_025)),
        ("request_caused_failures", Value::Integer(1_026)),
        ("excluded_endpoint", Value::Integer(1_027)),
        ("excluded_model", Value::Integer(1_028)),
        ("excluded_target", Value::Integer(1_029)),
        ("excluded_probe_run", Value::Integer(1_030)),
        ("cache_write_tokens", Value::Integer(1_039)),
        ("cache_write_lifetimes", text(r#"{"300":1000,"3600":39}"#)),
    ]
}

/// Persist `record` through a real writer on `path`, then stop the writer.
fn persist_through_writer(path: &Path, record: UsageRecord) {
    let (handle, writer) = UsageWriter::start(path.to_path_buf(), CHANNEL_CAPACITY, 0);
    let counters = Arc::clone(handle.counters());
    handle.try_send(record);
    drop(handle);
    drain_writer(writer);
    assert_eq!(counters.write_errors(), 0, "the insert failed");
    assert_eq!(counters.persisted(), 1, "row not persisted");
}

/// Every column of one row, by name.
fn row_by_name(conn: &Connection, request_id: &str) -> BTreeMap<String, Value> {
    let mut stmt = conn
        .prepare("SELECT * FROM requests WHERE request_id = ?1")
        .expect("prepare");
    let names: Vec<String> = stmt.column_names().map(str::to_string).collect();
    stmt.query_row([request_id], |r| {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| Ok((name.clone(), r.get(i)?)))
            .collect()
    })
    .expect("row")
}

/// `(name, declared type)` of every physical `requests` column, in table order.
fn physical_columns(conn: &Connection) -> Vec<(String, String)> {
    conn.prepare("SELECT name, type FROM pragma_table_info('requests') ORDER BY cid")
        .expect("prepare table_info")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("table_info")
        .collect::<Result<_, _>>()
        .expect("columns")
}

#[tokio::test]
async fn every_written_column_round_trips_its_own_value() {
    // Arrange: no two columns share a value, so any misplaced binding shows.
    let want = full_row();
    for (i, (column, value)) in want.iter().enumerate() {
        for (other, other_value) in &want[i + 1..] {
            assert_ne!(value, other_value, "{column} and {other} share a value");
        }
    }
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");

    // Act
    persist_through_writer(&path, full_record());

    // Assert: every physical column is either checked here or write-stopped.
    let conn = Connection::open(&path).expect("read");
    let physical: BTreeSet<String> = physical_columns(&conn)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let accounted: BTreeSet<String> = want
        .iter()
        .map(|(column, _)| *column)
        .chain(WRITE_STOPPED)
        .map(str::to_string)
        .collect();
    assert_eq!(accounted, physical);
    let row = row_by_name(&conn, "v-request-id");
    let misplaced: Vec<_> = want
        .iter()
        .filter(|(column, value)| row[*column] != *value)
        .map(|(column, value)| (column, value, &row[*column]))
        .collect();
    assert!(misplaced.is_empty(), "(column, want, got): {misplaced:?}");
    for column in WRITE_STOPPED {
        assert_eq!(row[column], Value::Null, "{column} must stay NULL");
    }
}

/// The columns an INSERT statement names, in order.
fn insert_columns(sql: &str) -> Vec<String> {
    let (_, rest) = sql.split_once('(').expect("column list");
    let (columns, _) = rest.split_once(')').expect("column list end");
    columns.split(',').map(|c| c.trim().to_string()).collect()
}

/// The placeholders an INSERT statement binds, in order.
fn insert_placeholders(sql: &str) -> Vec<String> {
    let (_, values) = sql.split_once("VALUES (").expect("values list");
    let values = values.trim_end().trim_end_matches(')');
    values.split(',').map(|p| p.trim().to_string()).collect()
}

/// A value of the column's declared type, distinct per position.
fn typed_value(position: i64, name: &str, declared: &str) -> Value {
    match (name, declared) {
        ("outcome", _) => text("ok"),
        (_, "TEXT") => Value::Text(format!("old-{name}")),
        (_, "INTEGER") => Value::Integer(5_000 + position),
        (_, "REAL") => Value::Real(position as f64 + 0.5),
        (_, other) => panic!("{name}: unexpected declared type {other}"),
    }
}

#[tokio::test]
async fn the_v0_10_0_insert_lands_every_value_on_a_cleared_ledger_and_an_upgrade_keeps_them() {
    // Arrange: a v0.10.0 file.
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    persist_through_writer(&path, full_record());
    let conn = Connection::open(&path).expect("open");
    crate::migrate::v24_tests::lower_to_v23(&conn);
    // v0.10.0 bound every column it knew, in table order, except four; a copy
    // that lost, gained or reordered one no longer matches the table.
    let bound: Vec<(String, String)> = physical_columns(&conn)
        .into_iter()
        .take(V0_10_0_COLUMN_COUNT)
        .filter(|(name, _)| !V0_10_0_OMITTED.contains(&name.as_str()))
        .collect();
    let names: Vec<String> = bound.iter().map(|(name, _)| name.clone()).collect();
    assert_eq!(insert_columns(V0_10_0_INSERT_SQL), names);
    let placeholders: Vec<String> = (1..=bound.len()).map(|n| format!("?{n}")).collect();
    assert_eq!(insert_placeholders(V0_10_0_INSERT_SQL), placeholders);
    let values: Vec<Value> = (0i64..)
        .zip(&bound)
        .map(|(position, (name, declared))| typed_value(position, name, declared))
        .collect();
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, '0')",
        [crate::schema::META_SPECULATIVE_CLEAR],
    )
    .expect("the clear already ran");

    // Act: the older release writes, then this build upgrades the file.
    let inserted = conn
        .execute(V0_10_0_INSERT_SQL, rusqlite::params_from_iter(&values))
        .expect("the v0.10.0 insert succeeds");
    drop(conn);
    let (handle, writer) = UsageWriter::start(path.clone(), CHANNEL_CAPACITY, 0);
    drop(handle);
    drain_writer(writer);
    let conn = Connection::open(&path).expect("reopen");

    // Assert: every value is still there, the would_trim ones included.
    assert_eq!(inserted, 1);
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(version, crate::schema::SCHEMA_VERSION);
    let row = row_by_name(&conn, "old-request_id");
    for (name, value) in names.iter().zip(&values) {
        assert_eq!(&row[name], value, "{name}");
    }
}

/// The covering index evaluates an expression over `extra`, so a value that
/// is no JSON reaches SQLite's JSON functions on every insert.
#[test]
fn a_row_is_inserted_whatever_its_extra_holds() {
    // Arrange
    let dir = TempDir::new().expect("tempdir");
    let db = crate::db::open(dir.path().join("usage.db")).expect("open");
    let columns = insert_columns(INSERT_SQL);
    let declared: BTreeMap<String, String> = physical_columns(db.conn()).into_iter().collect();
    let extras = [
        "",
        "{",
        "credential_source=forwarded",
        r#"{"credential_source":"forwarded""#,
        r#"["forwarded"]"#,
        r#"{"credential_source":7}"#,
    ];
    for extra in extras {
        let values = (0i64..).zip(&columns).map(|(position, name)| {
            if name == "extra" || name == "request_id" {
                text(extra)
            } else {
                typed_value(position, name, &declared[name])
            }
        });

        // Act
        let inserted = db
            .conn()
            .execute(INSERT_SQL, rusqlite::params_from_iter(values));

        // Assert
        assert_eq!(inserted, Ok(1), "{extra:?}");
        assert_eq!(row_by_name(db.conn(), extra)["extra"], text(extra));
    }
}

#[test]
fn values_v0_10_0_adds_before_the_clear_finishes_are_cleared_too() {
    use crate::speculative_clear::test_support::{self as ledgers, marker, speculative_cells};
    use crate::speculative_clear::{SpeculativeClear, Turn};

    // Arrange: one row before the clear starts, one between two of its turns.
    let conn = ledgers::empty().open();
    let bound: Vec<(String, String)> = physical_columns(&conn)
        .into_iter()
        .take(V0_10_0_COLUMN_COUNT)
        .filter(|(name, _)| !V0_10_0_OMITTED.contains(&name.as_str()))
        .collect();
    let insert = |request_id: &str| {
        let values = (0i64..).zip(&bound).map(|(position, (name, declared))| {
            if name == "request_id" {
                text(request_id)
            } else {
                typed_value(position, name, declared)
            }
        });
        conn.execute(V0_10_0_INSERT_SQL, rusqlite::params_from_iter(values))
            .expect("the v0.10.0 insert succeeds");
    };
    insert("before");
    let mut clear = SpeculativeClear::pending(&conn)
        .expect("look")
        .expect("pending");
    assert_eq!(clear.turn(&conn).expect("turn"), Turn::Cleared);
    insert("between");

    // Act
    while !matches!(clear.turn(&conn).expect("turn"), Turn::Finished { .. }) {}

    // Assert
    assert_eq!(speculative_cells(&conn), []);
    assert_eq!(marker(&conn), Some("2".to_string()));
    let row = row_by_name(&conn, "between");
    assert_eq!(
        row["cache_front_decision"],
        text("old-cache_front_decision")
    );
}
