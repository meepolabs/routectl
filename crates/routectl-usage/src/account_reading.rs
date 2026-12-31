//! The account reading history: accepted account-meter observations, from
//! response headers and the usage poll alike, as the `account_readings` table
//! stores them.
//!
//! The table keeps one row per account, window and 5-minute slot, holding the
//! highest reading of that slot: usage only rises inside a window, so the
//! highest does not depend on arrival order. A slot in which the window reset
//! holds a second row, so the ended window keeps its peak. The rule reads the
//! stored row, never memory, so it holds across a restart.
//!
//! Each token enum here is the source of truth for one closed CHECK set in
//! `schema::CREATE_ACCOUNT_READINGS_TABLE`: its `as_str` values are exactly the
//! tokens that column accepts. Add a variant only alongside a schema step that
//! widens the CHECK.
//!
//! History is best effort: the writer handles one observation's rows in one
//! transaction or changes nothing, counts the outcome, and never reports back to
//! the producer. Nothing reads this table to rebuild in-memory state.

use rusqlite::{Connection, ToSql, Transaction, TransactionBehavior};

use crate::handle::UsageCounters;

/// Where a reading came from. Column `source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountReadingSource {
    /// Quota headers on a proxied response.
    Response,
    /// The background usage poll.
    Poll,
}

impl AccountReadingSource {
    /// Every variant, for the CHECK-token weld.
    pub const ALL: [Self; 2] = [Self::Response, Self::Poll];

    /// The stored token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Response => "response",
            Self::Poll => "poll",
        }
    }
}

/// What the observation reported. Column `report`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountReadingReport {
    /// The row carries one window.
    Windows,
    /// A complete report that the account has no windows; every window column
    /// is NULL.
    NoWindows,
}

impl AccountReadingReport {
    /// Every variant, for the CHECK-token weld.
    pub const ALL: [Self; 2] = [Self::Windows, Self::NoWindows];

    /// The stored token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::NoWindows => "no_windows",
        }
    }
}

/// A window's horizon class. Column `length_class`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLengthClass {
    /// At most one day.
    Short,
    /// Longer than one day.
    Long,
}

impl WindowLengthClass {
    /// Every variant, for the CHECK-token weld.
    pub const ALL: [Self; 2] = [Self::Short, Self::Long];

    /// The stored token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Long => "long",
        }
    }
}

/// Whether a window's clock was running. Column `started`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowStarted {
    /// Running.
    Yes,
    /// Not started; nothing used.
    No,
    /// The source does not say.
    Unknown,
}

impl WindowStarted {
    /// Every variant, for the CHECK-token weld.
    pub const ALL: [Self; 3] = [Self::Yes, Self::No, Self::Unknown];

    /// The stored token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown => "unknown",
        }
    }
}

/// The window columns of a `windows` row.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountReadingWindow {
    /// Reported window length in seconds; positive.
    pub window_secs: i64,
    /// Vendor scope tag, or `None` for an account-wide window.
    pub scope: Option<String>,
    /// The class the length falls in.
    pub length_class: WindowLengthClass,
    /// Used fraction in `[0.0, 1.0]`.
    pub used: f64,
    /// Reset instant (epoch ms), or `None` when the source reported none.
    pub reset_ms: Option<i64>,
    /// Whether the window was running.
    pub started: WindowStarted,
}

/// One `account_readings` row. The `report` column is derived from `window`,
/// so a `no_windows` row cannot carry window values.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountReadingRow {
    /// When the observation was read (epoch ms).
    pub ts_ms: i64,
    /// The account the reading is for.
    pub account: String,
    /// Where it came from.
    pub source: AccountReadingSource,
    /// The window, or `None` for a `no_windows` row.
    pub window: Option<AccountReadingWindow>,
}

impl AccountReadingRow {
    /// The `report` token this row is stored with.
    #[must_use]
    pub const fn report(&self) -> AccountReadingReport {
        match self.window {
            Some(_) => AccountReadingReport::Windows,
            None => AccountReadingReport::NoWindows,
        }
    }
}

/// How long one history slot is: the table keeps one row per account, window
/// and slot. Slots start on multiples of this since the epoch.
const SLOT_MS: i64 = 300_000;

/// Resets of one window this close together are the same reset, reported with
/// clock skew, rounding, or a window that has not started and slides.
const SAME_RESET_MS: u64 = 300_000;

/// Most rows one slot holds for one window: the series that was running and
/// the one a reset started.
const MAX_SERIES_PER_SLOT: usize = 2;

impl AccountReadingRow {
    const fn slot_start(&self) -> i64 {
        self.ts_ms.saturating_sub(self.ts_ms.rem_euclid(SLOT_MS))
    }

    fn used(&self) -> Option<f64> {
        self.window.as_ref().map(|window| window.used)
    }

    fn reset_ms(&self) -> Option<i64> {
        self.window.as_ref().and_then(|window| window.reset_ms)
    }

    /// The window's length and scope, or `None` for a `no_windows` row.
    fn window_key(&self) -> Option<(i64, Option<&str>)> {
        self.window
            .as_ref()
            .map(|window| (window.window_secs, window.scope.as_deref()))
    }

    /// Whether both rows belong to one slot.
    #[must_use]
    pub const fn is_in_slot_of(&self, other: &Self) -> bool {
        self.slot_start() == other.slot_start()
    }

    /// Whether both rows are for one account's window of the same length and
    /// scope, or both say the account has none.
    #[must_use]
    pub fn is_same_window(&self, other: &Self) -> bool {
        self.account == other.account && self.window_key() == other.window_key()
    }

    /// Whether `other` adds nothing to this row: the same window and slot, the
    /// same reset, and no higher a reading. A known and an unknown reset are
    /// not the same one here, since the known one may start a series.
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool {
        self.is_in_slot_of(other)
            && self.is_same_window(other)
            && self.reset_ms().is_some() == other.reset_ms().is_some()
            && reset_distance(self.reset_ms(), other.reset_ms()) <= SAME_RESET_MS
            && !is_higher(other.used(), self.used())
    }
}

/// How far apart two resets are; an unknown one is as near as any.
const fn reset_distance(a: Option<i64>, b: Option<i64>) -> u64 {
    match (a, b) {
        (Some(a), Some(b)) => a.abs_diff(b),
        _ => 0,
    }
}

/// Whether `used` is above `stored`; a `no_windows` row has no fraction and
/// is never above anything.
fn is_higher(used: Option<f64>, stored: Option<f64>) -> bool {
    matches!((used, stored), (Some(used), Some(stored)) if used > stored)
}

const SLOT_ROWS_SQL: &str = "SELECT id, used, reset_ms FROM account_readings \
     WHERE ts_ms BETWEEN ?1 AND ?2 AND account = ?3 AND window_secs IS ?4 AND scope IS ?5 \
     ORDER BY id";

const INSERT_SQL: &str = "INSERT INTO account_readings \
     (ts_ms, account, source, report, window_secs, scope, length_class, used, reset_ms, started) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)";

const REPLACE_SQL: &str = "UPDATE account_readings SET \
     ts_ms = ?1, account = ?2, source = ?3, report = ?4, window_secs = ?5, scope = ?6, \
     length_class = ?7, used = ?8, reset_ms = ?9, started = ?10 \
     WHERE id = ?11";

/// Log a history write failure at most this often (every Nth failure); the
/// first one always logs.
const WRITE_ERROR_LOG_INTERVAL: u64 = 1024;

/// One stored row a new reading may join.
struct SlotRow {
    id: i64,
    used: Option<f64>,
    reset_ms: Option<i64>,
}

/// The rows the slot of `row` already holds for its account and window.
fn slot_rows(tx: &Transaction<'_>, row: &AccountReadingRow) -> rusqlite::Result<Vec<SlotRow>> {
    let start = row.slot_start();
    let window = row.window.as_ref();
    tx.prepare_cached(SLOT_ROWS_SQL)?
        .query_map(
            rusqlite::params![
                start,
                start.saturating_add(SLOT_MS - 1),
                row.account,
                window.map(|w| w.window_secs),
                window.and_then(|w| w.scope.as_deref()),
            ],
            |stored| {
                Ok(SlotRow {
                    id: stored.get(0)?,
                    used: stored.get(1)?,
                    reset_ms: stored.get(2)?,
                })
            },
        )?
        .collect()
}

/// Store one row under the slot rule; returns whether the table changed.
///
/// The row joins the stored row with the nearest reset when that is the same
/// reset, or when the slot already holds as many series as it may; there the
/// higher reading stands, with all of its columns. Otherwise it starts a
/// series of its own, so the peak of a window that ended is kept.
fn store_row(tx: &Transaction<'_>, row: &AccountReadingRow) -> rusqlite::Result<bool> {
    let stored = slot_rows(tx, row)?;
    let distance = |held: &SlotRow| reset_distance(held.reset_ms, row.reset_ms());
    let joined = stored
        .iter()
        .min_by_key(|held| distance(held))
        .filter(|held| distance(held) <= SAME_RESET_MS || stored.len() >= MAX_SERIES_PER_SLOT);
    if joined.is_some_and(|held| !is_higher(row.used(), held.used)) {
        return Ok(false);
    }
    let window = row.window.as_ref();
    let source = row.source.as_str();
    let report = row.report().as_str();
    let window_secs = window.map(|w| w.window_secs);
    let scope = window.and_then(|w| w.scope.as_deref());
    let length_class = window.map(|w| w.length_class.as_str());
    let used = row.used();
    let reset_ms = row.reset_ms();
    let started = window.map(|w| w.started.as_str());
    let mut values: Vec<&dyn ToSql> = vec![
        &row.ts_ms,
        &row.account,
        &source,
        &report,
        &window_secs,
        &scope,
        &length_class,
        &used,
        &reset_ms,
        &started,
    ];
    let sql = match joined {
        Some(held) => {
            values.push(&held.id);
            REPLACE_SQL
        }
        None => INSERT_SQL,
    };
    tx.prepare_cached(sql)?.execute(values.as_slice())?;
    Ok(true)
}

/// Store one observation's rows under the slot rule in a single transaction:
/// either all of them are handled or nothing changes. Returns how many rows
/// were inserted or replaced.
///
/// The transaction takes the write lock before it looks up the slot. One that
/// read first could not start writing once another connection had committed,
/// and SQLite reports that at once instead of waiting.
pub fn store_account_readings(
    conn: &Connection,
    rows: &[AccountReadingRow],
) -> Result<usize, rusqlite::Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let mut changed = 0;
    for row in rows {
        changed += usize::from(store_row(&tx, row)?);
    }
    tx.commit()?;
    Ok(changed)
}

/// What one history write did, for the writer's health bookkeeping.
#[derive(Debug)]
pub enum HistoryWrite {
    /// The observation committed and changed the table.
    Committed,
    /// The slots already held readings at least as high, so nothing was
    /// written. Says nothing about whether the database takes writes.
    Unchanged,
    /// The observation was dropped for a reason that says nothing about the
    /// database's ability to take writes: no connection (the open failure was
    /// already counted on the shared counter), or a row the table refused.
    Dropped,
    /// The observation was dropped because SQLite stopped accepting writes;
    /// the writer routes this through its shared failure path.
    StorageFailed(rusqlite::Error),
}

/// The writer's handling of one observation: store its rows and count the
/// outcome; one that changed nothing counts as persisted too. A missing
/// connection (the writer is running degraded) or a failed write drops the
/// observation and counts one history write error.
///
/// Only a storage failure is handed back for the shared `write_errors`, which
/// gates capability pre-flight and the ledger health reading: a full, read-only
/// or broken database fails every later write too, while a refused row says
/// nothing about either.
pub fn persist_account_readings(
    conn: Option<&Connection>,
    rows: &[AccountReadingRow],
    counters: &UsageCounters,
) -> HistoryWrite {
    let Some(conn) = conn else {
        note_write_error(None, rows.len(), counters);
        return HistoryWrite::Dropped;
    };
    match store_account_readings(conn, rows) {
        Ok(changed) => {
            counters.incr_account_readings_persisted();
            if changed == 0 {
                HistoryWrite::Unchanged
            } else {
                HistoryWrite::Committed
            }
        }
        Err(err) => {
            note_write_error(Some(&err), rows.len(), counters);
            if is_storage_failure(&err) {
                HistoryWrite::StorageFailed(err)
            } else {
                HistoryWrite::Dropped
            }
        }
    }
}

/// Whether `err` says the database itself cannot take writes, as opposed to
/// refusing one row. BUSY and LOCKED count: they surface only after the
/// connection's busy timeout has run out.
fn is_storage_failure(err: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode;
    matches!(
        err.sqlite_error_code(),
        Some(
            ErrorCode::DiskFull
                | ErrorCode::SystemIoFailure
                | ErrorCode::ReadOnly
                | ErrorCode::DatabaseCorrupt
                | ErrorCode::NotADatabase
                | ErrorCode::CannotOpen
                | ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::PermissionDenied
                | ErrorCode::FileLockingProtocolFailed
                | ErrorCode::NoLargeFileSupport
        )
    )
}

fn note_write_error(err: Option<&rusqlite::Error>, rows: usize, counters: &UsageCounters) {
    let prior = counters.incr_account_readings_write_errors();
    if prior == 0 || (prior + 1).is_multiple_of(WRITE_ERROR_LOG_INTERVAL) {
        tracing::warn!(
            target: "routectl_usage::account_reading",
            error = err.map(ToString::to_string).unwrap_or_default(),
            rows,
            write_errors = prior + 1,
            "account reading history write failed -- observation dropped"
        );
    }
}

#[cfg(test)]
#[path = "account_reading_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "account_reading_writer_tests.rs"]
mod writer_tests;

#[cfg(test)]
#[path = "account_reading_slot_tests.rs"]
mod slot_tests;

#[cfg(test)]
#[path = "account_reading_bench_tests.rs"]
mod bench_tests;
