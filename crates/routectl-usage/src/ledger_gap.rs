//! Persisting lost request rows as `ledger_gaps` rows.
//!
//! Two losses are recorded, each under its own cause. The producer never
//! touches the DB: a full queue only bumps the in-memory `dropped_full`
//! counter, which the writer thread compares with the total it has already
//! persisted. A request row whose insert failed is reported to the tracker by
//! the writer itself. Either way the count waits in memory until a gap row
//! carrying it commits, so the window stays visibly incomplete after a
//! restart. A count still waiting when the process stops is lost.

use std::collections::BTreeMap;

use rusqlite::Connection;

/// `ledger_gaps.cause` for request rows dropped because the writer channel
/// was full.
pub const QUEUE_FULL_CAUSE: &str = "queue_full";

/// `ledger_gaps.cause` for request rows whose insert failed.
pub const WRITE_ERROR_CAUSE: &str = "write_error";

/// Failed inserts are counted per UTC quarter of an hour. Time zone offsets in
/// use today are whole quarters, so local midnight falls on a bucket edge.
const LOSS_BUCKET_MS: i64 = 15 * 60 * 1000;

/// The failed inserts of one bucket.
#[derive(Debug)]
struct LostWrites {
    first_ms: i64,
    dropped: u64,
}

/// The writer's in-memory view of which losses `ledger_gaps` does not hold
/// yet.
///
/// The queue-full total starts at zero rather than at the counter's value
/// when the writer began: any drop counted before the writer's first check is
/// still a lost row.
#[derive(Debug, Default)]
pub struct GapTracker {
    persisted_full: u64,
    /// Failed inserts no gap row carries yet, by bucket number.
    lost_writes: BTreeMap<i64, LostWrites>,
}

impl GapTracker {
    /// Count one request row whose insert failed at `now_ms`.
    pub fn record_lost_write(&mut self, now_ms: i64) {
        self.lost_writes
            .entry(now_ms.div_euclid(LOSS_BUCKET_MS))
            .or_insert(LostWrites {
                first_ms: now_ms,
                dropped: 0,
            })
            .dropped += 1;
    }

    /// Append the gap rows for every loss not yet recorded, in one
    /// transaction: one `queue_full` row stamped `now_ms` for the drops
    /// counted since the last one, and one `write_error` row per bucket
    /// stamped with the bucket's first loss. Returns the number of lost
    /// request rows they carry, or `None` when nothing was attempted.
    ///
    /// Failed inserts alone are attempted only when `can_write`: a database
    /// that still refuses writes can hold each attempt for the whole busy
    /// timeout. New queue-full drops are always attempted, and then the
    /// failed inserts share that attempt.
    ///
    /// The losses are forgotten only after the commit, so a failed write is
    /// retried in full on a later check.
    pub fn persist_new_losses(
        &mut self,
        conn: &Connection,
        dropped_full: u64,
        now_ms: i64,
        can_write: bool,
    ) -> Result<Option<u64>, rusqlite::Error> {
        let new_full = dropped_full.saturating_sub(self.persisted_full);
        if new_full == 0 && (self.lost_writes.is_empty() || !can_write) {
            return Ok(None);
        }
        let mut recorded = new_full;
        let tx = conn.unchecked_transaction()?;
        if new_full > 0 {
            insert_gap(&tx, now_ms, QUEUE_FULL_CAUSE, new_full)?;
        }
        for lost in self.lost_writes.values() {
            insert_gap(&tx, lost.first_ms, WRITE_ERROR_CAUSE, lost.dropped)?;
            recorded += lost.dropped;
        }
        tx.commit()?;
        self.persisted_full = dropped_full;
        self.lost_writes.clear();
        Ok(Some(recorded))
    }
}

fn insert_gap(
    conn: &Connection,
    ts_ms: i64,
    cause: &str,
    dropped: u64,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO ledger_gaps (ts_ms, cause, dropped) VALUES (?1, ?2, ?3)",
        rusqlite::params![ts_ms, cause, i64::try_from(dropped).unwrap_or(i64::MAX)],
    )?;
    Ok(())
}

#[cfg(test)]
#[path = "ledger_gap_tests.rs"]
mod tests;
