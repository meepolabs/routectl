//! The one place an accepted meter reading becomes reading-history rows, for
//! response-header and poll readings alike.
//!
//! The router reports every accepted reading to its installed
//! `ReadingRecorder`; the one here turns it into rows and hands them to the
//! usage writer with a non-blocking send, so a request never waits for its
//! history.
//!
//! The writer decides what the table holds: one row per account, window and
//! 5-minute slot, the highest reading. The recorder only keeps readings that
//! cannot change that off the writer's queue, which request rows share, by
//! remembering what it last sent. One lock covers the look, the send and the
//! remembering, so identical readings reported at once are queued once. A
//! reading is remembered only once it was queued, so one the queue refused is
//! sent again with the next reading.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use routectl_router::{
    AcceptedReading, LengthClass, ReadingRecorder, ReadingSource, ReadingWindow, Router, Started,
};
use routectl_usage::{
    AccountReadingRow, AccountReadingSource, AccountReadingWindow, RefusedAccountReadings,
    UsageHandle, WindowLengthClass, WindowStarted,
};

/// Sends accepted readings to the usage writer, skipping those a reading it
/// already sent covers.
struct UsageReadingRecorder {
    usage: UsageHandle,
    /// Per account, the last row sent for each window, all of one slot. Every
    /// request that reports a reading takes this lock, so nothing that can
    /// wait, logging included, runs under it.
    sent: Mutex<HashMap<String, Vec<AccountReadingRow>>>,
}

impl UsageReadingRecorder {
    fn new(usage: UsageHandle) -> Self {
        Self {
            usage,
            sent: Mutex::new(HashMap::new()),
        }
    }

    /// Queue the rows of `news` that no row already sent covers, and remember
    /// them if the queue took them.
    fn queue_uncovered(
        &self,
        account: &str,
        mut news: Vec<AccountReadingRow>,
    ) -> Result<(), RefusedAccountReadings> {
        let mut sent = self.sent.lock();
        if let Some(held) = sent.get(account) {
            news.retain(|row| !held.iter().any(|earlier| earlier.covers(row)));
        }
        if news.is_empty() {
            return Ok(());
        }
        self.usage.try_send_account_readings(news.clone())?;
        let held = sent.entry(account.to_owned()).or_default();
        for row in news {
            held.retain(|earlier| earlier.is_in_slot_of(&row) && !earlier.is_same_window(&row));
            held.push(row);
        }
        Ok(())
    }
}

impl ReadingRecorder for UsageReadingRecorder {
    fn record(&self, account: &str, reading: &AcceptedReading) {
        if let Err(refused) = self.queue_uncovered(account, rows(account, reading)) {
            refused.warn();
        }
    }

    fn forget(&self, account: &str) {
        self.sent.lock().remove(account);
    }
}

/// Install the reading recorder on the owned Router, before publication.
///
/// A reload needs no call here: the recorder lives in the meter store, which
/// `Router::carry_over_quota_from` shares with every replacement.
pub(super) fn install_reading_recorder(router: Router, usage: &UsageHandle) -> Router {
    router.with_reading_recorder(Arc::new(UsageReadingRecorder::new(usage.clone())))
}

/// The history rows for one accepted reading of `account`: one row per
/// window, or a single `no_windows` row for a complete report that the
/// account has none.
pub fn rows(account: &str, accepted: &AcceptedReading) -> Vec<AccountReadingRow> {
    let row = |window| AccountReadingRow {
        ts_ms: epoch_ms(accepted.observed_at),
        account: account.to_owned(),
        source: match accepted.source {
            ReadingSource::Response => AccountReadingSource::Response,
            ReadingSource::Poll => AccountReadingSource::Poll,
        },
        window,
    };
    if accepted.windows.is_empty() {
        return vec![row(None)];
    }
    accepted
        .windows
        .iter()
        .map(|window| row(Some(history_window(window))))
        .collect()
}

fn history_window(window: &ReadingWindow) -> AccountReadingWindow {
    AccountReadingWindow {
        window_secs: i64::try_from(window.length_secs).unwrap_or(i64::MAX),
        scope: window.scope.clone(),
        length_class: match window.class {
            LengthClass::Short => WindowLengthClass::Short,
            LengthClass::Long => WindowLengthClass::Long,
        },
        used: window.used,
        reset_ms: window.reset.map(epoch_ms),
        started: match window.started {
            Started::Yes => WindowStarted::Yes,
            Started::No => WindowStarted::No,
            Started::Unknown => WindowStarted::Unknown,
        },
    }
}

/// `at` in epoch milliseconds, negative before the epoch, saturating.
pub(super) fn epoch_ms(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
    }
}

#[cfg(test)]
#[path = "reading_history_tests.rs"]
mod tests;
