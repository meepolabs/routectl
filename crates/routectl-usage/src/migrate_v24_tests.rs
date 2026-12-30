//! Tests for the v23 -> v24 step, which rebuilds the covering index.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::Value;
use tempfile::TempDir;

use super::*;
use crate::db::open;
use crate::query::{CredentialSource, aggregate_with_cache_lifetimes};
use crate::record::{Operation, UsageRecord};
use crate::test_support::{WRITER_HANG_LIMIT, drain_writer};
use crate::writer::UsageWriter;

/// The covering index as v0.10.0 created it, at v22 and v23. Never edit it to
/// follow the current index.
const V23_COVERING_INDEX: &str = "\
CREATE INDEX idx_requests_agg ON requests (
    ts_start, operation,
    model, requested_model, provider, upstream, alias, provider_kind, seat,
    outcome, stream, fallback_count, latency_ms, ttfb_ms,
    input_tokens, output_tokens, reasoning_tokens, cache_read,
    cache_write_5m, cache_write_1h, cache_write_tokens, server_tool_use
)";

/// Put the covering index of a v22 or v23 ledger back.
pub fn restore_v23_index(conn: &Connection) {
    conn.execute_batch(&format!(
        "DROP INDEX IF EXISTS idx_requests_agg; {V23_COVERING_INDEX};"
    ))
    .expect("restore the v23 index");
}

/// Take a current file back to what v0.10.0 leaves behind.
pub fn lower_to_v23(conn: &Connection) {
    restore_v23_index(conn);
    conn.execute_batch(
        "UPDATE meta SET value = '23' WHERE key = 'schema_version';
         PRAGMA user_version = 23;",
    )
    .expect("stamp v23");
}

const FORWARDED: &str = r#"{"credential_source":"forwarded"}"#;

/// `(request id, extra, the row's source)` of the rows in [`v23_file`].
const V23_ROWS: [(&str, Option<&str>, CredentialSource); 4] = [
    ("null", None, CredentialSource::ConfiguredCredential),
    ("marker", Some(FORWARDED), CredentialSource::ClientProvided),
    (
        "malformed",
        Some(r#"{"credential_source":"#),
        CredentialSource::ConfiguredCredential,
    ),
    (
        "not an object",
        Some(r#"["forwarded"]"#),
        CredentialSource::ConfiguredCredential,
    ),
];

fn temp_db_path() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    (dir, path)
}

fn v23_file(path: &Path) -> Connection {
    drop(open(path).expect("open fresh"));
    let conn = Connection::open(path).expect("raw open");
    lower_to_v23(&conn);
    for (id, extra, _) in V23_ROWS {
        conn.execute(
            "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
             requested_model, alias, model, provider, stream, outcome, latency_ms, tool_count, \
             msg_count, attempt_count, fallback_count, operation, extra, cache_write_tokens, \
             cache_write_lifetimes) \
             VALUES (1, 2, ?1, 'anthropic', 'm', ?1, 'm', 'p', 0, 'ok', 5, 0, 1, 1, 0, \
             'inference', ?2, 9, '{\"300\":9}')",
            rusqlite::params![id, extra],
        )
        .expect("v23 row");
    }
    conn
}

fn stamps(conn: &Connection) -> (i64, String) {
    let version = read_user_version(conn).expect("user_version");
    let meta = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [META_SCHEMA_VERSION],
            |r| r.get(0),
        )
        .expect("meta schema_version");
    (version, meta)
}

fn current_stamps() -> (i64, String) {
    (SCHEMA_VERSION, SCHEMA_VERSION.to_string())
}

/// Every object of the file as `(type, name, sql)`, in name order.
fn schema_objects(conn: &Connection) -> Vec<(String, String, Option<String>)> {
    conn.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("objects")
}

fn covering_index(conn: &Connection) -> Option<String> {
    schema_objects(conn)
        .into_iter()
        .find(|(_, name, _)| name == "idx_requests_agg")
        .and_then(|(_, _, sql)| sql)
}

/// Every `requests` row, rowid first, in rowid order.
fn requests_contents(conn: &Connection) -> Vec<Vec<Value>> {
    let mut stmt = conn
        .prepare("SELECT rowid, * FROM requests ORDER BY rowid")
        .expect("prepare");
    let width = stmt.column_count();
    stmt.query_map([], |r| (0..width).map(|i| r.get(i)).collect())
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("contents")
}

fn wait_persisted(writer: &UsageWriter, want: u64) {
    let deadline = Instant::now() + WRITER_HANG_LIMIT;
    while writer.counters().persisted() < want && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(writer.counters().persisted(), want, "rows persisted");
}

#[test]
fn a_v23_ledger_upgraded_by_the_writer_keeps_its_rows_and_is_read_and_written_again() {
    // Arrange
    let (_dir, path) = temp_db_path();
    let conn = v23_file(&path);
    let before = requests_contents(&conn);
    assert_eq!(before.len(), V23_ROWS.len());
    drop(conn);

    // Act: the production writer upgrades the file, then writes one row.
    let (handle, writer) = UsageWriter::start(path.clone(), 4, 0);
    handle.try_send(UsageRecord {
        ts_start: 3,
        request_id: "after".to_string(),
        alias: "after".to_string(),
        provider: Some("p".to_string()),
        attempt_count: 1,
        operation: Operation::Inference,
        extra: serde_json::from_str(FORWARDED).expect("json"),
        cache_write_tokens: Some(9),
        ..UsageRecord::default()
    });
    wait_persisted(&writer, 1);
    drop(handle);
    drain_writer(writer);

    // Assert
    let db = open(&path).expect("reopen");
    assert_eq!(stamps(db.conn()), current_stamps());
    let after = requests_contents(db.conn());
    assert_eq!(after[..before.len()], before);
    assert_eq!(after.len(), before.len() + 1);
    let mut read: Vec<_> = aggregate_with_cache_lifetimes(&db, 0, 10)
        .expect("priced read")
        .into_iter()
        .map(|row| (row.key.alias, row.key.source, row.cache_write_tokens))
        .collect();
    read.sort();
    let mut expected: Vec<_> = V23_ROWS
        .iter()
        .map(|(id, _, source)| ((*id).to_string(), Some(*source), 9))
        .collect();
    expected.push((
        "after".to_string(),
        Some(CredentialSource::ClientProvided),
        9,
    ));
    expected.sort();
    assert_eq!(read, expected);
}

/// Take a v23 file back to v21, which had none of the read indexes and no
/// `account_readings`.
fn lower_to_v21(conn: &Connection) {
    conn.execute_batch(
        "DROP INDEX idx_requests_agg;
         DROP INDEX idx_requests_errors;
         DROP INDEX idx_requests_quota_seat;
         DROP TABLE account_readings;
         UPDATE meta SET value = '21' WHERE key = 'schema_version';
         PRAGMA user_version = 21;",
    )
    .expect("lower to v21");
}

#[test]
fn every_upgrade_builds_the_covering_index_once_and_ends_as_a_fresh_file() {
    type Prepare = fn(&Connection);
    let cases: [(&str, Prepare); 3] = [
        ("v23", |_| {}),
        ("v23 that lost the index", |conn| {
            conn.execute_batch("DROP INDEX idx_requests_agg")
                .expect("drop");
        }),
        ("v21", lower_to_v21),
    ];
    let (_fresh_dir, fresh_path) = temp_db_path();
    let fresh = open(&fresh_path).expect("fresh");

    for (name, prepare) in cases {
        // Arrange
        let (_dir, path) = temp_db_path();
        let mut conn = v23_file(&path);
        prepare(&conn);
        let builds = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&builds);
        conn.authorizer(Some(move |ctx: AuthContext<'_>| {
            if let AuthAction::CreateIndex {
                index_name: "idx_requests_agg",
                ..
            } = ctx.action
            {
                seen.fetch_add(1, Ordering::SeqCst);
            }
            Authorization::Allow
        }))
        .expect("authorizer");

        // Act
        migrate_to_current(&conn, 0).expect(name);

        // Assert
        assert_eq!(builds.load(Ordering::SeqCst), 1, "{name}");
        assert_eq!(stamps(&conn), current_stamps(), "{name}");
        assert_eq!(
            schema_objects(&conn),
            schema_objects(fresh.conn()),
            "{name}"
        );
    }
}

#[test]
fn a_failed_v24_step_leaves_the_v23_index_rows_and_stamps_and_can_be_retried() {
    type Refuse = fn(&AuthAction<'_>) -> bool;
    let cases: [(&str, Refuse); 2] = [
        ("the index build", |action| {
            matches!(action, AuthAction::CreateIndex { .. })
        }),
        ("the meta stamp", |action| {
            matches!(action, AuthAction::Insert { table_name: "meta" })
        }),
    ];
    for (name, refused) in cases {
        // Arrange
        let (_dir, path) = temp_db_path();
        let mut conn = v23_file(&path);
        let before = requests_contents(&conn);
        conn.authorizer(Some(move |ctx: AuthContext<'_>| {
            if refused(&ctx.action) {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))
        .expect("authorizer");

        // Act
        let result = migrate_to_current(&conn, 0);

        // Assert
        assert!(result.is_err(), "{name}: {result:?}");
        conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .expect("clear authorizer");
        assert_eq!(stamps(&conn), (23, "23".to_string()), "{name}");
        assert_eq!(
            covering_index(&conn).as_deref(),
            Some(V23_COVERING_INDEX),
            "{name}"
        );
        assert_eq!(requests_contents(&conn), before, "{name}");

        // Assert: with the fault gone the same file upgrades.
        migrate_to_current(&conn, 0).expect("retry");
        assert_eq!(stamps(&conn), current_stamps(), "{name}");
        assert_ne!(
            covering_index(&conn).as_deref(),
            Some(V23_COVERING_INDEX),
            "{name}"
        );
        assert_eq!(requests_contents(&conn), before, "{name}");
    }
}
