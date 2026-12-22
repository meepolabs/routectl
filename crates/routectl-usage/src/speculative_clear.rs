//! One-time removal of the speculative trim measurements earlier releases
//! recorded on `requests`, in small units the usage writer runs between its
//! messages.
//!
//! Progress is kept in memory only: `requests` has no INTEGER PRIMARY KEY, so
//! SQLite does not promise that another process's VACUUM keeps its rowids, and a
//! stored position could skip rows. A restart reads the table from the start.

use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior};

use crate::db::{BUSY_TIMEOUT_MS, FASTFAIL_BUSY_TIMEOUT_MS};
use crate::schema::META_SPECULATIVE_CLEAR;

/// Rows one turn looks at, whether or not they hold a value.
pub const TURN_ROWS: usize = 1_000;

/// Whether a row holds any of the eleven values.
macro_rules! holds_a_value {
    () => {
        "(would_trim_tokens IS NOT NULL
    OR would_trim_break_even_k IS NOT NULL
    OR would_trim_k_floor IS NOT NULL
    OR would_trim_shadow_misfire IS NOT NULL
    OR would_trim_dedup_tokens IS NOT NULL
    OR would_trim_supersession_tokens IS NOT NULL
    OR would_trim_path_units IS NOT NULL
    OR would_trim_path_extractable IS NOT NULL
    OR would_trim_recorder_version IS NOT NULL
    OR would_trim_raw_marks IS NOT NULL
    OR would_trim_context_fraction IS NOT NULL)"
    };
}

/// The last rowid of the next `?2` rows after `?1`, NULL when there are none,
/// and whether any of them holds a value. The limit counts rows, not rowids,
/// and applies before the values are looked at, so neither a gap in the rowids
/// nor a run of empty rows makes one read longer.
const LOOK_SQL: &str = concat!(
    "SELECT MAX(id), MAX(held) FROM (SELECT rowid AS id, ",
    holds_a_value!(),
    " AS held FROM requests WHERE rowid > ?1 ORDER BY rowid LIMIT ?2)"
);

/// The same range end alone.
const RANGE_END_SQL: &str = "SELECT MAX(id) FROM \
    (SELECT rowid AS id FROM requests WHERE rowid > ?1 ORDER BY rowid LIMIT ?2)";

const CLEAR_SQL: &str = concat!(
    "UPDATE requests SET
    would_trim_tokens = NULL,
    would_trim_break_even_k = NULL,
    would_trim_k_floor = NULL,
    would_trim_shadow_misfire = NULL,
    would_trim_dedup_tokens = NULL,
    would_trim_supersession_tokens = NULL,
    would_trim_path_units = NULL,
    would_trim_path_extractable = NULL,
    would_trim_recorder_version = NULL,
    would_trim_raw_marks = NULL,
    would_trim_context_fraction = NULL
WHERE rowid > ?1 AND rowid <= ?2 AND ",
    holds_a_value!()
);

/// What one [`SpeculativeClear::turn`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The range held no value, so nothing was written. More remains.
    Scanned,
    /// The range's values are gone. More remains.
    Cleared,
    /// Another connection was in the way, so nothing was written. Not a failure.
    Blocked,
    /// The pass found nothing, but another connection committed during it, so
    /// the next turn starts over.
    PassVoided,
    /// The marker is recorded. `cleared` counts the rows this process changed.
    Finished { cleared: usize },
}

/// Why the clear cannot go on in this process.
#[derive(Debug, thiserror::Error)]
pub enum Stopped {
    /// The connection is as it was before the turn.
    #[error(transparent)]
    Failed(#[from] rusqlite::Error),
    /// A transaction stayed open or the busy timeout stayed changed, so the
    /// connection must not be used again.
    #[error("connection state not restored: {0}")]
    ConnectionLost(rusqlite::Error),
}

/// One pass over the table, from the lowest rowid up.
struct Pass {
    after: i64,
    changed: bool,
    /// `PRAGMA data_version` when the pass began: it moves when another
    /// connection commits, a VACUUM included, and not for this connection.
    data_version: i64,
}

pub struct SpeculativeClear {
    turn_rows: usize,
    pass: Option<Pass>,
    cleared: usize,
}

impl SpeculativeClear {
    /// The clear this database still needs, `None` once the marker exists.
    pub fn pending(conn: &Connection) -> Result<Option<Self>, rusqlite::Error> {
        Ok((!marker_present(conn)?).then(|| Self::with_turn_rows(TURN_ROWS)))
    }

    pub const fn with_turn_rows(turn_rows: usize) -> Self {
        Self {
            turn_rows,
            pass: None,
            cleared: 0,
        }
    }

    /// Do one bounded piece of the work, and leave no statement or transaction
    /// open. Each wait for a lock, the clean-up after a failure included, is
    /// limited to `FASTFAIL_BUSY_TIMEOUT_MS`; a turn can wait for several, and a
    /// checkpoint's own reads and writes have no limit.
    ///
    /// The marker is written only after a whole pass that changed no row and
    /// during which no other connection committed: rows that moved below the
    /// position, or values an older release added there, would otherwise stay
    /// for good.
    pub fn turn(&mut self, conn: &Connection) -> Result<Turn, Stopped> {
        let outcome = conn
            .busy_timeout(Duration::from_millis(FASTFAIL_BUSY_TIMEOUT_MS))
            .and_then(|()| self.step(conn));
        let outcome = match outcome {
            Err(err) if err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                Ok(Turn::Blocked)
            }
            other => other,
        };
        let rolled_back = roll_back(conn);
        if outcome.is_err() && rolled_back.is_ok() {
            tidy_log(conn);
        }
        let timeout_restored = conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS));
        rolled_back
            .and(timeout_restored)
            .map_err(Stopped::ConnectionLost)?;
        Ok(outcome?)
    }

    fn step(&mut self, conn: &Connection) -> Result<Turn, rusqlite::Error> {
        if marker_present(conn)? {
            return Ok(Turn::Finished {
                cleared: self.cleared,
            });
        }
        let pass = match &mut self.pass {
            Some(pass) => pass,
            none => none.insert(Pass {
                after: i64::MIN,
                changed: false,
                data_version: data_version(conn)?,
            }),
        };
        let (end, held): (Option<i64>, Option<bool>) =
            conn.query_row(LOOK_SQL, (pass.after, self.turn_rows as i64), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        match end {
            None if pass.changed => {
                self.pass = None;
                Ok(Turn::Scanned)
            }
            None => self.finish(conn),
            Some(end) if held != Some(true) => {
                pass.after = end;
                Ok(Turn::Scanned)
            }
            Some(_) => self.clear_range(conn),
        }
    }

    /// Clear the next range. The log is emptied first, so a turn never adds to
    /// a log another connection is holding, and again after.
    fn clear_range(&mut self, conn: &Connection) -> Result<Turn, rusqlite::Error> {
        let Some(pass) = &mut self.pass else {
            return Ok(Turn::Scanned);
        };
        if release_log_space(conn)? {
            return Ok(Turn::Blocked);
        }
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        // Looked up again under the lock: a VACUUM since the first look can have
        // put many more rows inside the same rowids.
        let end: Option<i64> =
            tx.query_row(RANGE_END_SQL, (pass.after, self.turn_rows as i64), |r| {
                r.get(0)
            })?;
        let Some(end) = end else {
            return Ok(Turn::Scanned);
        };
        let changed = tx.execute(CLEAR_SQL, (pass.after, end))?;
        tx.commit()?;
        pass.after = end;
        pass.changed |= changed > 0;
        self.cleared += changed;
        tidy_log(conn);
        Ok(Turn::Cleared)
    }

    fn finish(&mut self, conn: &Connection) -> Result<Turn, rusqlite::Error> {
        if release_log_space(conn)? {
            return Ok(Turn::Blocked);
        }
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let began_at = self.pass.take().map(|pass| pass.data_version);
        if began_at != Some(data_version(&tx)?) {
            return Ok(Turn::PassVoided);
        }
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)",
            rusqlite::params![META_SPECULATIVE_CLEAR, self.cleared.to_string()],
        )?;
        tx.commit()?;
        tidy_log(conn);
        Ok(Turn::Finished {
            cleared: self.cleared,
        })
    }
}

/// Checkpoint the write-ahead log and cut it to zero bytes. Returns SQLite's
/// `busy` column: `true` when another connection kept that from finishing.
/// SQLite otherwise keeps the log file at its largest size until the last
/// connection closes.
fn release_log_space(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get("busy"))
}

/// [`release_log_space`] where its failure changes nothing: the log is valid at
/// any size, and the next turn that would write runs the checkpoint again first.
fn tidy_log(conn: &Connection) {
    if let Err(err) = release_log_space(conn) {
        tracing::debug!(
            target: "routectl_usage::writer",
            error = %err,
            "usage log checkpoint after a clear step failed"
        );
    }
}

/// End any transaction a failure left open.
fn roll_back(conn: &Connection) -> Result<(), rusqlite::Error> {
    if conn.is_autocommit() {
        return Ok(());
    }
    conn.execute_batch("ROLLBACK")
}

fn data_version(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
}

fn marker_present(conn: &Connection) -> Result<bool, rusqlite::Error> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM meta WHERE key = ?1",
            [META_SPECULATIVE_CLEAR],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

#[cfg(test)]
#[path = "speculative_clear_test_support.rs"]
pub mod test_support;

#[cfg(test)]
#[path = "speculative_clear_tests.rs"]
mod tests;
