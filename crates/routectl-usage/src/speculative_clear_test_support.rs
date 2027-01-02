//! Ledgers holding speculative values, and digests of what they store.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension};
use tempfile::TempDir;

pub const CLEARED: [&str; 11] = [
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

pub const MARKER: &str = "speculative_measurements_cleared";

/// Rows one [`fill`] adds, and how many of them hold a speculative value.
pub const ROWS: usize = 28;
pub const ROWS_WITH_VALUES: usize = 26;

pub struct Ledger {
    pub name: String,
    pub path: PathBuf,
    _dir: TempDir,
}

impl Ledger {
    fn new(name: impl Into<String>) -> Self {
        let dir = TempDir::new().expect("tempdir");
        Self {
            name: name.into(),
            path: dir.path().join("usage.db"),
            _dir: dir,
        }
    }

    pub fn open(&self) -> Connection {
        crate::db::open(&self.path).expect("open").into_conn()
    }

    /// Bytes in the write-ahead log, zero when there is no file.
    pub fn log_len(&self) -> u64 {
        std::fs::metadata(format!("{}-wal", self.path.display())).map_or(0, |m| m.len())
    }
}

/// The value of row `i` in cleared column `c`: rows 0-1 hold every column,
/// 2-3 hold zero in every column, 4-5 hold none, then each column alone holds
/// a zero in one row and a one in another.
fn speculative(i: usize, c: usize) -> Option<i64> {
    match i {
        0 | 1 => Some(10 + (i * 20 + c) as i64),
        2 | 3 => Some(0),
        4 | 5 => None,
        6..=16 => (i - 6 == c).then_some(0),
        _ => (i - 17 == c).then_some(1),
    }
}

fn typed(declared: &str, n: i64, text: String) -> Value {
    match declared {
        "INTEGER" => Value::Integer(n),
        "REAL" => Value::Real(n as f64),
        _ => Value::Text(text),
    }
}

fn cell(column: &str, declared: &str, cid: usize, prefix: &str, i: usize, values: bool) -> Value {
    if let Some(c) = CLEARED.iter().position(|name| *name == column) {
        return speculative(i, c)
            .filter(|_| values)
            .map_or(Value::Null, |v| typed(declared, v, v.to_string()));
    }
    if column == "outcome" {
        return Value::Text("ok".into());
    }
    let n = 1_000_000 + (cid * 1_000 + i) as i64;
    typed(declared, n, format!("{prefix}-{column}-{i}"))
}

/// Add [`ROWS`] rows with a distinct value in every kept column the table has,
/// and the speculative pattern when `values`.
pub fn fill(conn: &Connection, prefix: &str, values: bool) {
    let columns = columns(conn, "requests");
    let names: Vec<&str> = columns.iter().map(|(n, _)| n.as_str()).collect();
    let sql = format!(
        "INSERT INTO requests ({}) VALUES ({})",
        names.join(", "),
        vec!["?"; names.len()].join(", ")
    );
    for i in 0..ROWS {
        let row = columns
            .iter()
            .enumerate()
            .map(|(cid, (name, declared))| cell(name, declared, cid, prefix, i, values));
        conn.execute(&sql, rusqlite::params_from_iter(row))
            .expect("fixture row");
    }
}

fn fill_side_tables(conn: &Connection) {
    conn.execute_batch(
        "INSERT INTO capability_events
             (ts, lane_key, capability, verdict, phase, source, tier, evidence_class,
              upstream_token, catalog_version, overlay_revision, provider_kind, vocab_version)
             VALUES (1, 'lane', 'tools', 'broken', 'f1', 'live', 'inferred', 'e', 'tok', 5, 6, 'kind', 2);
         INSERT INTO capability_learn_events VALUES
             (7, 'state', 'cap', 'kind', 'inferred', 2, 400, 0, '[]');
         INSERT INTO ledger_gaps VALUES (8, 'queue_full', 3);
         INSERT INTO account_readings
             (ts_ms, account, source, report, window_secs, scope, length_class, used, reset_ms, started)
             VALUES (9, 'acct', 'poll', 'windows', 18000, 's', 'short', 0.5, 10, 'yes');
         INSERT INTO meta VALUES ('unrelated_key', 'unrelated value');",
    )
    .expect("side tables");
}

pub fn current() -> Ledger {
    let ledger = Ledger::new("current");
    let conn = ledger.open();
    fill(&conn, "cur", true);
    fill_side_tables(&conn);
    ledger
}

/// A ledger of `rows` minimal rows that all hold a value.
pub fn dense(rows: usize) -> Ledger {
    let ledger = Ledger::new("dense");
    ledger
        .open()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect,
                 requested_model, alias, stream, outcome, latency_ms, tool_count, msg_count,
                 attempt_count, fallback_count, would_trim_tokens)
             SELECT i, i, 'dense-' || i, 'd', 'm', 'a', 0, 'ok', 1, 0, 1, 1, 0, i FROM n",
            [rows as i64],
        )
        .expect("dense rows");
    ledger
}

pub fn nothing_to_clear() -> Ledger {
    let ledger = Ledger::new("nothing to clear");
    fill(&ledger.open(), "cur", false);
    ledger
}

pub fn empty() -> Ledger {
    let ledger = Ledger::new("empty");
    drop(ledger.open());
    ledger
}

/// The last `requests` column of each older version tested.
const LAST_COLUMN: [(i64, &str); 9] = [
    (1, "extra"),
    (4, "selection_decision"),
    (5, "would_trim_break_even_k"),
    (6, "would_trim_k_floor"),
    (7, "would_trim_shadow_misfire"),
    (8, "would_trim_context_fraction"),
    (15, "reduction_bytes_saved"),
    (22, "cache_write_lifetimes"),
    (23, "cache_write_lifetimes"),
];

/// The version that introduced each table after v1.
const TABLE_SINCE: [(i64, &str); 4] = [
    (9, "capability_learn_events"),
    (13, "capability_events"),
    (18, "ledger_gaps"),
    (23, "account_readings"),
];

/// The indexes on `requests` after v1, and the version that gave each its
/// current shape.
const INDEX_SINCE: [(i64, &str); 4] = [
    (21, "idx_requests_cache_write_ts_start"),
    (24, "idx_requests_agg"),
    (22, "idx_requests_errors"),
    (22, "idx_requests_quota_seat"),
];

/// Cut an empty current file back to the shape `version` had: remove what came
/// later, and give v22 and v23 their own covering index.
fn cut_back(conn: &Connection, version: i64, last_column: &str) {
    for (_, index) in INDEX_SINCE.iter().filter(|(since, _)| *since > version) {
        conn.execute_batch(&format!("DROP INDEX {index}"))
            .expect("drop index");
    }
    let names: Vec<String> = columns(conn, "requests")
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let last = names
        .iter()
        .position(|n| n == last_column)
        .expect("last column");
    for name in names[last + 1..].iter().rev() {
        conn.execute_batch(&format!("ALTER TABLE requests DROP COLUMN {name}"))
            .expect("drop column");
    }
    for (_, table) in TABLE_SINCE.iter().filter(|(since, _)| *since > version) {
        conn.execute_batch(&format!("DROP TABLE {table}"))
            .expect("drop table");
    }
    if (22..24).contains(&version) {
        crate::migrate::v24_tests::restore_v23_index(conn);
    }
    conn.execute_batch(&format!(
        "UPDATE meta SET value = '{version}' WHERE key = 'schema_version';
         PRAGMA user_version = {version};"
    ))
    .expect("stamp");
}

/// A ledger filled at `version` and upgraded by the product's own open; with
/// `mixed`, rows added at the current version sit beside the old ones.
fn upgraded(version: i64, last_column: &str, mixed: bool) -> Ledger {
    let ledger = Ledger::new(format!("upgraded from v{version}, mixed: {mixed}"));
    let conn = ledger.open();
    cut_back(&conn, version, last_column);
    fill(&conn, "old", true);
    drop(conn);
    let conn = ledger.open();
    let now: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(now, crate::schema::SCHEMA_VERSION, "{}", ledger.name);
    if mixed {
        fill(&conn, "cur", true);
        fill_side_tables(&conn);
    }
    ledger
}

pub fn all() -> Vec<Ledger> {
    let mut ledgers = vec![current(), nothing_to_clear(), empty()];
    for (version, last_column) in LAST_COLUMN {
        for mixed in [false, true] {
            ledgers.push(upgraded(version, last_column, mixed));
        }
    }
    ledgers
}

fn columns(conn: &Connection, table: &str) -> Vec<(String, String)> {
    conn.prepare("SELECT name, type FROM pragma_table_info(?1) ORDER BY cid")
        .expect("prepare")
        .query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("columns")
}

pub type Digest = BTreeMap<String, String>;

/// Every stored cell outside the eleven columns with its rowid and type, plus
/// every schema object and header version.
pub fn kept(conn: &Connection) -> Digest {
    let mut out = Digest::new();
    let mut add = |sql: &str| {
        let mut stmt = conn.prepare(sql).expect("prepare");
        let mut rows = stmt.query([]).expect("query");
        while let Some(row) = rows.next().expect("row") {
            out.insert(row.get(0).expect("key"), row.get(1).expect("value"));
        }
    };
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table'")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("tables");
    for table in tables {
        for (column, _) in columns(conn, &table) {
            if table == "requests" && CLEARED.contains(&column.as_str()) {
                continue;
            }
            add(&format!(
                "SELECT '{table}/' || rowid || '/{column}', \
                 typeof({column}) || ' ' || quote({column}) FROM {table}"
            ));
        }
    }
    add(
        "SELECT 'schema/' || name, type || ' ' || rootpage || ' ' || COALESCE(sql, '') \
         FROM sqlite_schema",
    );
    for pragma in ["user_version", "schema_version", "application_id"] {
        add(&format!(
            "SELECT 'pragma/{pragma}', CAST({pragma} AS TEXT) FROM pragma_{pragma}"
        ));
    }
    out
}

/// Every entry that differs, as `key: before -> after`.
pub fn diff(before: &Digest, after: &Digest) -> Vec<String> {
    let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
    keys.sort_unstable();
    keys.dedup();
    keys.into_iter()
        .filter(|k| before.get(*k) != after.get(*k))
        .map(|k| format!("{k}: {:?} -> {:?}", before.get(k), after.get(k)))
        .collect()
}

/// `(rowid, value)` of every non-NULL cell of the eleven columns.
pub fn speculative_cells(conn: &Connection) -> Vec<(String, i64, Value)> {
    CLEARED
        .iter()
        .flat_map(|column| {
            conn.prepare(&format!(
                "SELECT rowid, {column} FROM requests WHERE {column} IS NOT NULL ORDER BY rowid"
            ))
            .expect("prepare")
            .query_map([], |r| Ok(((*column).to_string(), r.get(0)?, r.get(1)?)))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("cells")
        })
        .collect()
}

pub fn marker(conn: &Connection) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [MARKER], |r| {
        r.get(0)
    })
    .optional()
    .expect("marker")
}

/// What a ledger must still hold after a clear that did not finish.
#[derive(Debug, PartialEq)]
pub struct Untouched {
    kept: Digest,
    speculative: Vec<(String, i64, Value)>,
}

pub fn untouched(conn: &Connection) -> Untouched {
    assert_eq!(marker(conn), None);
    Untouched {
        kept: kept(conn),
        speculative: speculative_cells(conn),
    }
}
