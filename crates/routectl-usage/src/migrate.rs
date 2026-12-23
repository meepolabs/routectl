//! PRAGMA user_version migrate-on-open ladder.
//!
//! On open, read `PRAGMA user_version` and apply forward migrations one
//! step at a time until the DB reaches `SCHEMA_VERSION`. Each step is
//! idempotent (DDL uses `IF NOT EXISTS`), so opening an already-current
//! DB is a no-op. Add a new step by extending the ladder and bumping
//! `SCHEMA_VERSION` in `schema.rs`.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::capability_event::TOMBSTONE_VERDICT;
use crate::schema::{
    CREATE_ACCOUNT_READINGS_TABLE, CREATE_ACCOUNT_READINGS_TS_INDEX, CREATE_AGG_COVERING_INDEX,
    CREATE_CACHE_WRITE_TS_START_INDEX, CREATE_CAPABILITY_EVENTS_TABLE,
    CREATE_CAPABILITY_EVENTS_TS_INDEX, CREATE_CAPABILITY_LEARN_EVENTS_TABLE,
    CREATE_ERROR_ROWS_INDEX, CREATE_LEDGER_GAPS_TABLE, CREATE_LEDGER_GAPS_TS_INDEX,
    CREATE_META_TABLE, CREATE_QUOTA_SEAT_INDEX, CREATE_REQUESTS_TABLE, CREATE_TS_START_INDEX,
    META_CREATED_AT_MS, META_LEGACY_CAPABILITY_PURGE, META_SCHEMA_VERSION, SCHEMA_VERSION,
};

/// Errors raised while migrating the usage DB. The caller can degrade
/// gracefully on any of these rather than crashing the proxy.
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    /// A SQLite operation failed during migration.
    #[error("sqlite migration failed: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// The DB reports a version newer than this build understands. The
    /// caller should refuse to write rather than corrupt a forward-versioned
    /// file. The connection does not know its file, so the restore steps name
    /// it `<ledger>`; `open` turns this into `OpenError::VersionTooNew`, which
    /// names the file.
    #[error(
        "db schema version {found} is newer than supported {supported}. {}",
        crate::db::restore_steps(None, *.found, *.supported)
    )]
    VersionTooNew {
        /// On-disk schema version.
        found: i64,
        /// Highest version this binary understands.
        supported: i64,
    },
}

/// Read the current `PRAGMA user_version`.
fn read_user_version(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
}

/// Apply the v0 -> v1 step atomically: create the tables + index, seed
/// `meta`, and bump `PRAGMA user_version`, all in one transaction. A
/// crash mid-step rolls back, so the DB never lands in a
/// tables-without-version state. Each statement is still idempotent
/// (`IF NOT EXISTS` / `INSERT OR IGNORE`) so a re-run is safe.
///
/// The version literals here are the LITERAL target of this step (1), not
/// `SCHEMA_VERSION`: a later schema bump must not make a v0 DB skip the
/// intervening forward steps. `CREATE_REQUESTS_TABLE` already carries the
/// current (v3) column set, so a fresh DB lands fully-shaped; the
/// `migrate_v1_to_v2` / `migrate_v2_to_v3` `ADD COLUMN` steps are
/// no-op-equivalents on a fresh DB because the loop only reaches them on a
/// DB that started below their target version.
fn migrate_v0_to_v1(conn: &Connection, now_ms: i64) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(CREATE_REQUESTS_TABLE)?;
    tx.execute_batch(CREATE_TS_START_INDEX)?;
    tx.execute_batch(CREATE_META_TABLE)?;
    seed_meta(&tx, now_ms)?;
    tx.execute_batch("PRAGMA user_version = 1")?;
    tx.commit()
}

/// Apply the v1 -> v2 step atomically: add the nullable `strategy` column
/// (the per-request auto-cache decision token), bump `PRAGMA
/// user_version` to 2, and update the human-readable `meta.schema_version`
/// row. All in one transaction so a crash mid-step rolls back rather than
/// landing a column-without-version state. Existing rows survive with
/// `strategy` NULL.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current
/// schema, which already carries `strategy`. The loop still enters this
/// arm (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard the
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v1_to_v2(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "strategy")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN strategy TEXT")?;
    }
    tx.execute_batch("PRAGMA user_version = 2")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "2"],
    )?;
    tx.commit()
}

/// Apply the v2 -> v3 step atomically: add the nullable
/// `reduction_strategy` column (the per-request context-reduction decision
/// token), bump `PRAGMA user_version` to 3, and update the human-readable
/// `meta.schema_version` row. All in one transaction so a crash mid-step
/// rolls back rather than landing a column-without-version state. Existing
/// rows survive with `reduction_strategy` NULL.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current
/// schema, which already carries `reduction_strategy`. The loop still
/// enters this arm (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so
/// guard the `ADD COLUMN` against a pre-existing column to keep the fresh
/// path safe.
fn migrate_v2_to_v3(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "reduction_strategy")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN reduction_strategy TEXT")?;
    }
    tx.execute_batch("PRAGMA user_version = 3")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "3"],
    )?;
    tx.commit()
}

/// Apply the v3 -> v4 step atomically: add the nullable
/// `selection_decision` column (the per-request seat-selection decision
/// token), bump `PRAGMA user_version` to 4, and update the human-readable
/// `meta.schema_version` row. All in one transaction so a crash mid-step
/// rolls back rather than landing a column-without-version state. Existing
/// rows survive with `selection_decision` NULL.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current
/// schema, which already carries `selection_decision`. The loop still
/// enters this arm (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so
/// guard the `ADD COLUMN` against a pre-existing column to keep the fresh
/// path safe.
fn migrate_v3_to_v4(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "selection_decision")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN selection_decision TEXT")?;
    }
    tx.execute_batch("PRAGMA user_version = 4")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "4"],
    )?;
    tx.commit()
}

/// Apply the v4 -> v5 step atomically: add the two nullable steady-state
/// would-trim advisory columns (`would_trim_tokens`, the candidate freed-token
/// count `d`, and `would_trim_break_even_k`, the break-even reuse count K*),
/// bump `PRAGMA user_version` to 5, and update the human-readable
/// `meta.schema_version` row. All in one transaction so a crash mid-step rolls
/// back rather than landing a column-without-version state. Existing rows
/// survive with both new columns NULL.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries both columns. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard each
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v4_to_v5(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "would_trim_tokens")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_tokens INTEGER")?;
    }
    if !column_exists(&tx, "requests", "would_trim_break_even_k")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_break_even_k REAL")?;
    }
    tx.execute_batch("PRAGMA user_version = 5")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "5"],
    )?;
    tx.commit()
}

/// Apply the v5 -> v6 step atomically: add the nullable `would_trim_k_floor`
/// column (the per-session K estimator's lower confidence bound, recorded only
/// for a `Calibrated` estimate), bump `PRAGMA user_version` to 6, and update
/// the human-readable `meta.schema_version` row. All in one transaction so a
/// crash mid-step rolls back rather than landing a column-without-version
/// state. Existing rows survive with the new column NULL.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries the column. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard the
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v5_to_v6(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "would_trim_k_floor")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_k_floor REAL")?;
    }
    tx.execute_batch("PRAGMA user_version = 6")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "6"],
    )?;
    tx.commit()
}

/// Apply the v6 -> v7 step atomically: add the nullable
/// `would_trim_shadow_misfire` column (the shadow misfire monitor advisory:
/// 0 = Stable, 1 = Misfire, NULL = FirstSeen or no session key), bump
/// `PRAGMA user_version` to 7, and update the human-readable
/// `meta.schema_version` row. All in one transaction so a crash mid-step
/// rolls back rather than landing a column-without-version state. Existing
/// rows survive with the new column NULL.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries the column. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard the
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v6_to_v7(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "would_trim_shadow_misfire")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_shadow_misfire INTEGER")?;
    }
    tx.execute_batch("PRAGMA user_version = 7")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "7"],
    )?;
    tx.commit()
}

/// Apply the v7 -> v8 step atomically: add the near-lossless attribution
/// columns (`would_trim_dedup_tokens`, `would_trim_supersession_tokens`, the
/// path-extractability count-pair `would_trim_path_units` /
/// `would_trim_path_extractable`, the recorder-version marker
/// `would_trim_recorder_version`, the capped raw-marks blob
/// `would_trim_raw_marks`, and `would_trim_context_fraction`), bump `PRAGMA
/// user_version` to 8, and update the human-readable `meta.schema_version`
/// row. All in one transaction so a crash mid-step rolls back rather than
/// landing a column-without-version state. Existing rows survive with every
/// new column NULL. Older versions filled these columns; the current writer
/// omits them, so its rows store NULL.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries every column. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard each
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v7_to_v8(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "would_trim_dedup_tokens")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_dedup_tokens INTEGER")?;
    }
    if !column_exists(&tx, "requests", "would_trim_supersession_tokens")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_supersession_tokens INTEGER")?;
    }
    if !column_exists(&tx, "requests", "would_trim_path_units")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_path_units INTEGER")?;
    }
    if !column_exists(&tx, "requests", "would_trim_path_extractable")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_path_extractable INTEGER")?;
    }
    if !column_exists(&tx, "requests", "would_trim_recorder_version")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_recorder_version INTEGER")?;
    }
    if !column_exists(&tx, "requests", "would_trim_raw_marks")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_raw_marks TEXT")?;
    }
    if !column_exists(&tx, "requests", "would_trim_context_fraction")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN would_trim_context_fraction REAL")?;
    }
    tx.execute_batch("PRAGMA user_version = 8")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "8"],
    )?;
    tx.commit()
}

/// Apply the v8 -> v9 step atomically: create the `capability_learn_events`
/// table, bump `PRAGMA user_version` to 9, and update the human-readable
/// `meta.schema_version` row. All in one transaction so a crash mid-step
/// rolls back rather than landing a table-without-version state. The DDL is
/// `CREATE TABLE IF NOT EXISTS`, so a re-run is a no-op.
///
/// Unlike the column-adding steps, this creates a WHOLE NEW TABLE. A fresh
/// DB reaches this arm too (v0->v1 stamps user_version=1, and the loop runs
/// every step up to `SCHEMA_VERSION`), so `IF NOT EXISTS` covers both the
/// fresh-create and the migrated-open paths.
fn migrate_v8_to_v9(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(CREATE_CAPABILITY_LEARN_EVENTS_TABLE)?;
    tx.execute_batch("PRAGMA user_version = 9")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "9"],
    )?;
    tx.commit()
}

/// Apply the v9 -> v10 step atomically: truncate `capability_learn_events`,
/// bump `PRAGMA user_version` to 10, and update `meta.schema_version`. All in
/// one transaction so a crash mid-step rolls back.
///
/// The learned-capability keyspace changed in this cycle: openai-compat
/// negatives were previously keyed by the `error.code` TOKEN
/// (`unsupported_parameter`, ...) but are now keyed by the CANONICAL
/// capability the request carried (`/error/param`, e.g. `web_search`). Any
/// pre-change row would replay under a keyspace that no longer exists, so the
/// forward-only truncate invalidates them. Safe because nothing reads this
/// table yet (it is the warm-rebuild landing pad); `DELETE FROM` is
/// idempotent, so a re-run is a no-op.
fn migrate_v9_to_v10(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch("DELETE FROM capability_learn_events")?;
    tx.execute_batch("PRAGMA user_version = 10")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "10"],
    )?;
    tx.commit()
}

/// Apply the v10 -> v11 step atomically: rename the `capability_learn_events`
/// column `feature_key` to `capability_key`, bump `PRAGMA user_version` to 11,
/// and update `meta.schema_version`. All in one transaction so a crash
/// mid-step rolls back.
///
/// This closes a persisted-vocabulary split: the event tracing, the router
/// carrier, and the writer struct all name this field `capability_key`, but
/// the column lagged at `feature_key`. The v9 -> v10 truncate already emptied
/// the table (the warm-rebuild landing pad nothing reads yet), so the rename
/// moves no data. Guarded so it is idempotent AND fresh-DB-safe: a fresh DB
/// created the table from the current DDL (already `capability_key`), so the
/// rename is skipped and only the version bumps.
fn migrate_v10_to_v11(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if column_exists(&tx, "capability_learn_events", "feature_key")?
        && !column_exists(&tx, "capability_learn_events", "capability_key")?
    {
        tx.execute_batch(
            "ALTER TABLE capability_learn_events RENAME COLUMN feature_key TO capability_key",
        )?;
    }
    tx.execute_batch("PRAGMA user_version = 11")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "11"],
    )?;
    tx.commit()
}

/// Apply the v11 -> v12 step atomically: add the nullable `resolved_class`
/// column (the canonical kebab failure-class token for a dispatch-reached
/// failure, stamped by the CLI capture), bump `PRAGMA user_version` to 12,
/// and update the human-readable `meta.schema_version` row. All in one
/// transaction so a crash mid-step rolls back rather than landing a
/// column-without-version state. Existing rows survive with `resolved_class`
/// NULL -- no backfill.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries the column. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard the
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v11_to_v12(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "resolved_class")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN resolved_class TEXT")?;
    }
    tx.execute_batch("PRAGMA user_version = 12")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "12"],
    )?;
    tx.commit()
}

/// Apply the v12 -> v13 step atomically: create the `capability_events`
/// table + its `ts` index, bump `PRAGMA user_version` to 13, and update
/// the human-readable `meta.schema_version` row. All in one transaction so
/// a crash mid-step rolls back rather than landing a table-without-version
/// state. The DDL is `CREATE TABLE / INDEX IF NOT EXISTS`, so a re-run is a
/// no-op.
///
/// Like the v8 -> v9 step this creates a WHOLE NEW TABLE (the unified
/// capability-event ledger the warm rebuild replays). A fresh DB reaches
/// this arm too (v0->v1 stamps user_version=1, and the loop runs every step
/// up to `SCHEMA_VERSION`), so `IF NOT EXISTS` covers both the fresh-create
/// and the migrated-open paths.
fn migrate_v12_to_v13(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(CREATE_CAPABILITY_EVENTS_TABLE)?;
    tx.execute_batch(CREATE_CAPABILITY_EVENTS_TS_INDEX)?;
    tx.execute_batch("PRAGMA user_version = 13")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "13"],
    )?;
    tx.commit()
}

/// Apply the v13 -> v14 step atomically: add the two nullable
/// token-estimate calibration columns (`calib_estimated_tokens`, routectl's
/// own byte-heuristic estimate of the dispatched payload, and
/// `calib_prompt_tokens`, the upstream's cache-INCLUSIVE prompt total), bump
/// `PRAGMA user_version` to 14, and update the human-readable
/// `meta.schema_version` row. All in one transaction so a crash mid-step
/// rolls back rather than landing a column-without-version state. Existing
/// rows survive with both new columns NULL -- no backfill.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries both columns. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard each
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v13_to_v14(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "calib_estimated_tokens")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN calib_estimated_tokens INTEGER")?;
    }
    if !column_exists(&tx, "requests", "calib_prompt_tokens")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN calib_prompt_tokens INTEGER")?;
    }
    tx.execute_batch("PRAGMA user_version = 14")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "14"],
    )?;
    tx.commit()
}

/// Apply the v14 -> v15 step atomically: add the five nullable
/// context-reduction outcome columns (`reduction_decision`, the
/// dispatch-log-vocabulary outcome token, plus the four effect counters
/// `reduction_strings_compressed` / `reduction_strings_skipped` /
/// `reduction_strings_rejected` / `reduction_bytes_saved`), bump `PRAGMA
/// user_version` to 15, and update the human-readable `meta.schema_version`
/// row. All in one transaction so a crash mid-step rolls back rather than
/// landing a column-without-version state. Existing rows survive with every
/// new column NULL -- no backfill.
///
/// The v3 `reduction_strategy` column is deliberately untouched: it stays
/// write-stopped, and `reduction_decision` is a distinct column so a reader
/// can tell a historical row from a current one.
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries every column. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard each
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v14_to_v15(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "reduction_decision")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN reduction_decision TEXT")?;
    }
    if !column_exists(&tx, "requests", "reduction_strings_compressed")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN reduction_strings_compressed INTEGER")?;
    }
    if !column_exists(&tx, "requests", "reduction_strings_skipped")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN reduction_strings_skipped INTEGER")?;
    }
    if !column_exists(&tx, "requests", "reduction_strings_rejected")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN reduction_strings_rejected INTEGER")?;
    }
    if !column_exists(&tx, "requests", "reduction_bytes_saved")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN reduction_bytes_saved INTEGER")?;
    }
    tx.execute_batch("PRAGMA user_version = 15")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "15"],
    )?;
    tx.commit()
}

/// Apply the v15 -> v16 step atomically: add the three nullable
/// cache-breakpoint decision columns (`cache_front_decision` /
/// `cache_terminal_decision`, the contract-frozen `cache_auto_decision`
/// vocabulary token for each placement region, plus the INTEGER
/// `prefix_epoch_event` fact), bump `PRAGMA user_version` to 16, and update the
/// human-readable `meta.schema_version` row. All in one transaction so a crash
/// mid-step rolls back rather than landing a column-without-version state.
/// Existing rows survive with every new column NULL -- no backfill.
///
/// The v1 `strategy` column is deliberately untouched: it stays write-stopped,
/// and the two decision columns are distinct so a reader can tell a historical
/// row from a current one, and can tell the two placement regions apart (the
/// single legacy column could express neither).
///
/// On a FRESH DB the v0 -> v1 step created `requests` from the current schema,
/// which already carries every column. The loop still enters this arm
/// (v0->v1 stamps user_version=1, not SCHEMA_VERSION), so guard each
/// `ADD COLUMN` against a pre-existing column to keep the fresh path safe.
fn migrate_v15_to_v16(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    if !column_exists(&tx, "requests", "cache_front_decision")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN cache_front_decision TEXT")?;
    }
    if !column_exists(&tx, "requests", "cache_terminal_decision")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN cache_terminal_decision TEXT")?;
    }
    if !column_exists(&tx, "requests", "prefix_epoch_event")? {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN prefix_epoch_event INTEGER")?;
    }
    tx.execute_batch("PRAGMA user_version = 16")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "16"],
    )?;
    tx.commit()
}

/// Apply the v16 -> v17 step atomically: append the two nullable
/// `capability_events` columns `provider_kind TEXT` (the provider kind the
/// lane egressed through) and `vocab_version INTEGER` (the persisted-token
/// vocabulary the row was written under; NULL reads as the legacy v1
/// vocabulary), bump `PRAGMA user_version` to 17, and update the
/// human-readable `meta.schema_version` row. All in one transaction so a crash
/// mid-step rolls back rather than landing a column-without-version state.
/// Existing rows survive with both new columns NULL -- no backfill, no rewrite.
///
/// A FRESH DB reaches this arm too (the loop runs every step up to
/// `SCHEMA_VERSION`), and its `capability_events` was created from the current
/// DDL, which already carries both columns. Each `ADD COLUMN` is therefore
/// guarded by `column_exists`. The table itself is ensured first (`IF NOT
/// EXISTS`, a no-op on any file the v12 -> v13 step created it in) so the step
/// never depends on an earlier step's table.
fn migrate_v16_to_v17(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(CREATE_CAPABILITY_EVENTS_TABLE)?;
    tx.execute_batch(CREATE_CAPABILITY_EVENTS_TS_INDEX)?;
    if !column_exists(&tx, "capability_events", "provider_kind")? {
        tx.execute_batch("ALTER TABLE capability_events ADD COLUMN provider_kind TEXT")?;
    }
    if !column_exists(&tx, "capability_events", "vocab_version")? {
        tx.execute_batch("ALTER TABLE capability_events ADD COLUMN vocab_version INTEGER")?;
    }
    tx.execute_batch("PRAGMA user_version = 17")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "17"],
    )?;
    tx.commit()
}

/// The `requests` columns v18 appends, in physical order, with their declared
/// types. The DDL in `schema.rs` lists the same set last.
pub const V18_REQUESTS_COLUMNS: &[(&str, &str)] = &[
    ("operation", "TEXT"),
    ("probe", "INTEGER"),
    ("harness", "TEXT"),
    ("wire_losses", "INTEGER"),
    ("translation_drops", "INTEGER"),
    ("local_refusals", "INTEGER"),
    ("field_repairs", "INTEGER"),
    ("missing_terminals", "INTEGER"),
];

/// Apply the v17 -> v18 step atomically: append the eight nullable
/// request-observation columns to `requests` (no default, no CHECK), create
/// the `ledger_gaps` table and its covering `ts_ms` index, bump `PRAGMA user_version` to 18, and update the
/// human-readable `meta.schema_version` row. All in one transaction so a crash
/// mid-step rolls back rather than landing a column-without-version state.
/// Existing rows survive with every new column NULL -- no backfill, no rewrite.
///
/// A FRESH DB reaches this arm too, its `requests` already created from the
/// current DDL. Each `ADD COLUMN` is therefore guarded by `column_exists`, and
/// the table and index use `IF NOT EXISTS`.
fn migrate_v17_to_v18(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for (column, declared_type) in V18_REQUESTS_COLUMNS {
        if !column_exists(&tx, "requests", column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE requests ADD COLUMN {column} {declared_type}"
            ))?;
        }
    }
    tx.execute_batch(CREATE_LEDGER_GAPS_TABLE)?;
    tx.execute_batch(CREATE_LEDGER_GAPS_TS_INDEX)?;
    tx.execute_batch("PRAGMA user_version = 18")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "18"],
    )?;
    tx.commit()
}

/// The `requests` columns v19 appends, in physical order, with their declared
/// types: one skip count per eligibility reason token. The DDL in `schema.rs`
/// lists the same set last.
pub const V19_REQUESTS_COLUMNS: &[(&str, &str)] = &[
    ("skip_credential_unusable", "INTEGER"),
    ("skip_account_parked", "INTEGER"),
    ("skip_breaker_open", "INTEGER"),
    ("skip_rate_limited", "INTEGER"),
    ("skip_capability", "INTEGER"),
    ("skip_context_window", "INTEGER"),
];

/// Apply the v18 -> v19 step atomically: append the six nullable skip-count
/// columns to `requests` (no default, no CHECK), bump `PRAGMA user_version`
/// to 19, and update the human-readable `meta.schema_version` row, all in one
/// transaction. Existing rows survive with every new column NULL -- no
/// backfill, no rewrite.
///
/// A FRESH DB reaches this arm too, its `requests` already created from the
/// current DDL. Each `ADD COLUMN` is therefore guarded by `column_exists`.
fn migrate_v18_to_v19(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for (column, declared_type) in V19_REQUESTS_COLUMNS {
        if !column_exists(&tx, "requests", column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE requests ADD COLUMN {column} {declared_type}"
            ))?;
        }
    }
    tx.execute_batch("PRAGMA user_version = 19")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "19"],
    )?;
    tx.commit()
}

/// The `requests` columns v20 appends, in physical order, with their declared
/// types: the request-caused failure count and one exclusion count per scope.
/// The DDL in `schema.rs` lists the same set last.
pub const V20_REQUESTS_COLUMNS: &[(&str, &str)] = &[
    ("request_caused_failures", "INTEGER"),
    ("excluded_endpoint", "INTEGER"),
    ("excluded_model", "INTEGER"),
    ("excluded_target", "INTEGER"),
    ("excluded_probe_run", "INTEGER"),
];

/// Apply the v19 -> v20 step atomically: append the five nullable walk-count
/// columns to `requests` (no default, no CHECK), bump `PRAGMA user_version`
/// to 20, and update the human-readable `meta.schema_version` row, all in one
/// transaction. Existing rows survive with every new column NULL -- no
/// backfill, no rewrite.
///
/// A FRESH DB reaches this arm too, its `requests` already created from the
/// current DDL. Each `ADD COLUMN` is therefore guarded by `column_exists`.
fn migrate_v19_to_v20(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for (column, declared_type) in V20_REQUESTS_COLUMNS {
        if !column_exists(&tx, "requests", column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE requests ADD COLUMN {column} {declared_type}"
            ))?;
        }
    }
    tx.execute_batch("PRAGMA user_version = 20")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "20"],
    )?;
    tx.commit()
}

/// The `requests` columns v21 appends, in physical order, with their declared
/// types: the cache-write total and its per-lifetime JSON split. The DDL in
/// `schema.rs` lists the same pair last.
pub const V21_REQUESTS_COLUMNS: &[(&str, &str)] = &[
    ("cache_write_tokens", "INTEGER"),
    ("cache_write_lifetimes", "TEXT"),
];

/// Apply the v20 -> v21 step atomically: append the two nullable cache-write
/// columns to `requests` (no default, no CHECK), create the partial
/// `ts_start` index over the rows that carry a cache-write total, bump `PRAGMA
/// user_version` to 21, and update the human-readable `meta.schema_version`
/// row, all in one transaction. Existing rows survive with both new columns
/// NULL -- no backfill, no rewrite.
///
/// A FRESH DB reaches this arm too, its `requests` already created from the
/// current DDL. Each `ADD COLUMN` is therefore guarded by `column_exists`, and
/// the index is `IF NOT EXISTS`.
fn migrate_v20_to_v21(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for (column, declared_type) in V21_REQUESTS_COLUMNS {
        if !column_exists(&tx, "requests", column)? {
            tx.execute_batch(&format!(
                "ALTER TABLE requests ADD COLUMN {column} {declared_type}"
            ))?;
        }
    }
    tx.execute_batch(CREATE_CACHE_WRITE_TS_START_INDEX)?;
    tx.execute_batch("PRAGMA user_version = 21")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "21"],
    )?;
    tx.commit()
}

/// The indexes the v21 -> v22 step creates: the partial index over error rows
/// and the partial `(seat, ts_start)` index over quota-bearing rows.
///
/// v22 also introduced the covering index, but v24 replaces it. A ledger
/// climbing through v22 leaves it to that step rather than build it twice; one
/// stopped in between has no covering index, which only makes reads slower.
pub const V22_INDEXES: &[&str] = &[CREATE_ERROR_ROWS_INDEX, CREATE_QUOTA_SEAT_INDEX];

/// Apply the v21 -> v22 step atomically: create [`V22_INDEXES`], bump
/// `PRAGMA user_version` to 22, and update the human-readable
/// `meta.schema_version` row, all in one transaction. No column or row
/// changes.
///
/// Each `CREATE INDEX` build scans the whole `requests` table on its own; a
/// failure or crash rolls back every index with the stamps.
///
/// A FRESH DB reaches this arm too and builds the indexes here, on an empty
/// table.
fn migrate_v21_to_v22(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    for ddl in V22_INDEXES {
        tx.execute_batch(ddl)?;
    }
    tx.execute_batch("PRAGMA user_version = 22")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "22"],
    )?;
    tx.commit()
}

/// Apply the v22 -> v23 step atomically: create the `account_readings`
/// table and its `ts_ms` index, bump `PRAGMA user_version` to 23, and update
/// the human-readable `meta.schema_version` row, all in one transaction.
///
/// The step only creates; it never reads or writes `requests`, so its cost
/// does not grow with the ledger. A fresh file reaches this arm too and
/// creates the table here.
fn migrate_v22_to_v23(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(CREATE_ACCOUNT_READINGS_TABLE)?;
    tx.execute_batch(CREATE_ACCOUNT_READINGS_TS_INDEX)?;
    tx.execute_batch("PRAGMA user_version = 23")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "23"],
    )?;
    tx.commit()
}

/// Apply the v23 -> v24 step atomically: replace the covering index with the
/// one that also holds what the credential source, cache-write and error-class
/// reads need, bump `PRAGMA user_version` to 24, and update the human-readable
/// `meta.schema_version` row, all in one transaction. No column or row
/// changes.
///
/// The old index is dropped first because the new one keeps its name, which
/// `IF NOT EXISTS` would otherwise skip. The build scans the whole `requests`
/// table, so on a large ledger this step is the slow part of the first open
/// after an upgrade; a failure or crash brings the old index back with the
/// stamps.
///
/// A FRESH DB reaches this arm too, as does one that climbed through v22 here:
/// neither has the index yet.
fn migrate_v23_to_v24(conn: &Connection) -> Result<(), rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch("DROP INDEX IF EXISTS idx_requests_agg")?;
    tx.execute_batch(CREATE_AGG_COVERING_INDEX)?;
    tx.execute_batch("PRAGMA user_version = 24")?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_SCHEMA_VERSION, "24"],
    )?;
    tx.commit()
}

/// True if `table` already has a column named `column`. Used so the
/// v1 -> v2 `ADD COLUMN` is safe on a fresh DB (whose `requests` was
/// created from the current schema and already carries the column).
fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, rusqlite::Error> {
    let mut stmt = conn.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?;
    let present = stmt.exists(rusqlite::params![table, column])?;
    Ok(present)
}

/// Insert the creation timestamp and schema version into `meta`. Uses
/// `INSERT OR IGNORE` so a re-run never overwrites the original
/// creation time. Seeds `schema_version` to the v1 literal (the version
/// this step lands); later migration steps update it in lockstep with
/// their own `PRAGMA user_version` bump.
fn seed_meta(conn: &Connection, now_ms: i64) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
        rusqlite::params![META_CREATED_AT_MS, now_ms.to_string()],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)",
        rusqlite::params![META_SCHEMA_VERSION, "1"],
    )?;
    Ok(())
}

/// Advance the DB to `SCHEMA_VERSION`, applying each forward step in
/// turn. Idempotent: an already-current DB performs no DDL and returns
/// the unchanged version. Each step is responsible for bumping
/// `PRAGMA user_version` atomically with its own DDL, so this loop does
/// not set the version itself. `now_ms` seeds the `meta` creation
/// timestamp when the v0 -> v1 step runs. A run that applied any step logs
/// one INFO summary line; a current DB logs nothing. A step that fails after
/// earlier steps of the same run committed logs one WARN naming the version
/// reached, then returns its error.
pub fn migrate_to_current(conn: &Connection, now_ms: i64) -> Result<i64, MigrateError> {
    let from_version = read_user_version(conn)?;
    let mut version = from_version;

    if version > SCHEMA_VERSION {
        return Err(MigrateError::VersionTooNew {
            found: version,
            supported: SCHEMA_VERSION,
        });
    }

    while version < SCHEMA_VERSION {
        if let Err(err) = apply_step(conn, version, now_ms) {
            log_stopped_partway(from_version, version, &err);
            return Err(err.into());
        }
        version = read_user_version(conn)?;
    }

    if version > from_version {
        tracing::info!(
            target: "routectl_usage::migrate",
            from_version,
            to_version = version,
            steps = version - from_version,
            "applied usage schema migrations",
        );
    }

    Ok(version)
}

/// Apply the one forward step that starts at `version`. Each step commits on
/// its own, together with its version stamps.
fn apply_step(conn: &Connection, version: i64, now_ms: i64) -> Result<(), rusqlite::Error> {
    match version {
        0 => migrate_v0_to_v1(conn, now_ms),
        1 => migrate_v1_to_v2(conn),
        2 => migrate_v2_to_v3(conn),
        3 => migrate_v3_to_v4(conn),
        4 => migrate_v4_to_v5(conn),
        5 => migrate_v5_to_v6(conn),
        6 => migrate_v6_to_v7(conn),
        7 => migrate_v7_to_v8(conn),
        8 => migrate_v8_to_v9(conn),
        9 => migrate_v9_to_v10(conn),
        10 => migrate_v10_to_v11(conn),
        11 => migrate_v11_to_v12(conn),
        12 => migrate_v12_to_v13(conn),
        13 => migrate_v13_to_v14(conn),
        14 => migrate_v14_to_v15(conn),
        15 => migrate_v15_to_v16(conn),
        16 => migrate_v16_to_v17(conn),
        17 => migrate_v17_to_v18(conn),
        18 => migrate_v18_to_v19(conn),
        19 => migrate_v19_to_v20(conn),
        20 => migrate_v20_to_v21(conn),
        21 => migrate_v21_to_v22(conn),
        22 => migrate_v22_to_v23(conn),
        23 => migrate_v23_to_v24(conn),
        other => unreachable!("no migration step from version {other}"),
    }
}

/// A run that committed at least one step before a later one failed leaves the
/// file at an intermediate version; say which, since the error does not.
fn log_stopped_partway(from_version: i64, reached_version: i64, error: &rusqlite::Error) {
    if reached_version > from_version {
        tracing::warn!(
            target: "routectl_usage::migrate",
            from_version,
            reached_version,
            error = %error,
            "usage schema migration stopped before the current format",
        );
    }
}

/// Delete the legacy capability observations that precede the replay
/// boundary, once per database.
///
/// A legacy row (NULL `vocab_version`) keys its lane by a retired naming
/// scheme, so no vocabulary step maps it forward; one that sits before the
/// latest tombstone is also never replayed. Such rows are dead weight, and this
/// step removes them. Tombstones (which are written with a NULL vocabulary by
/// design), every row at or after the latest tombstone, and every row carrying
/// a vocabulary version are kept. With no tombstone there is no boundary, so
/// nothing is deleted.
///
/// This is a data step, not a schema step: `user_version` is unchanged, so
/// older readers of the same schema are unaffected. The `meta` marker makes it
/// one-shot -- `None` when it already ran, otherwise
/// `Some(deleted)`. A marker found by a plain read returns `None` without
/// taking the write lock; otherwise the marker re-check, the delete and the
/// marker insert share one transaction, so a failure leaves neither the
/// deletion nor the marker.
pub fn purge_legacy_capability_observations(
    conn: &Connection,
) -> Result<Option<usize>, rusqlite::Error> {
    if purge_marker_present(conn)? {
        return Ok(None);
    }
    // IMMEDIATE takes the write lock before the marker re-check, so a
    // concurrent committer makes this wait on busy_timeout instead of failing
    // the DELETE with a stale read snapshot.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if purge_marker_present(&tx)? {
        return Ok(None);
    }
    let deleted = tx.execute(
        "DELETE FROM capability_events \
         WHERE vocab_version IS NULL \
           AND verdict <> ?1 \
           AND rowid < (SELECT MAX(rowid) FROM capability_events WHERE verdict = ?1)",
        rusqlite::params![TOMBSTONE_VERDICT],
    )?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)",
        rusqlite::params![META_LEGACY_CAPABILITY_PURGE, deleted.to_string()],
    )?;
    tx.commit()?;
    Ok(Some(deleted))
}

fn purge_marker_present(conn: &Connection) -> Result<bool, rusqlite::Error> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM meta WHERE key = ?1",
            rusqlite::params![META_LEGACY_CAPABILITY_PURGE],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

#[cfg(test)]
#[path = "migrate_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "migrate_v22_tests.rs"]
mod v22_tests;

#[cfg(test)]
#[path = "migrate_v24_tests.rs"]
pub mod v24_tests;

#[cfg(test)]
#[path = "migrate_account_readings_tests.rs"]
mod account_readings_tests;
