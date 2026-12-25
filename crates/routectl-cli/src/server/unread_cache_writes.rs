//! Repeated prompt-cache writes that nothing read, counted per provider and
//! upstream model, so that a pattern warns and a single write does not.
//!
//! Owned by `AppState`, which outlives router hot-swaps, so a config reload
//! neither loses a count nor warns again. In memory only: a restart starts
//! over.
//!
//! A cache read on the same pair does not reset its count: other
//! conversations read the cache all along beside a pattern that never does.
//!
//! The hour rule is exact, because each pair keeps the times of as many of
//! its last writes as the threshold counts. Time is monotonic, and on Linux
//! that clock stands still while the machine is suspended.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use routectl_core::sanitize_for_log;

/// Unread writes within [`WARN_WINDOW`] that make a pattern. The first request
/// of any conversation writes an entry it cannot read, which in ordinary use
/// comes to about two an hour; a client repeating a one-off request makes well
/// over a hundred.
const WARN_THRESHOLD: usize = 20;
const WARN_WINDOW: Duration = Duration::from_hours(1);

/// Least time between two warnings for one pair: often enough to show that a
/// pattern goes on, rare enough not to bury other warnings. A pair silent for
/// this long starts over.
const WARN_INTERVAL: Duration = Duration::from_hours(24);

/// Most pairs remembered, far more than one gateway serves in a day. A request
/// can name the model, so the number is not bounded by the config. The least
/// recently seen pair is dropped for a new one; it loses its count and its
/// last warning, so if it returns it needs a full threshold again and may
/// then warn sooner than [`WARN_INTERVAL`] after the last time.
const MAX_PAIRS: usize = 256;

/// The unread writes of every pair seen lately.
#[derive(Debug, Default)]
pub struct UnreadCacheWrites {
    /// Keyed by provider and upstream model as the log shows them, which also
    /// bounds the length of what is kept.
    pairs: Mutex<HashMap<(String, String), Pair>>,
}

/// What a due warning reports: the pair's unread writes since its last
/// warning, or since the first one counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnreadRun {
    pub(crate) writes: u64,
    pub(crate) tokens: u64,
    /// From the first of these writes to the last.
    pub(crate) span: Duration,
}

impl UnreadCacheWrites {
    /// Count one unread write of `tokens` now. `Some` when it makes the pair's
    /// warning due; the caller logs it. Concurrent calls get one `Some`
    /// between them, since counting and deciding share one lock.
    pub(crate) fn record(&self, provider: &str, model: &str, tokens: u64) -> Option<UnreadRun> {
        self.record_at(provider, model, tokens, Instant::now)
    }

    /// [`Self::record`] with the clock to read, private so that only this
    /// module's tests can supply another one.
    fn record_at(
        &self,
        provider: &str,
        model: &str,
        tokens: u64,
        clock: impl FnOnce() -> Instant,
    ) -> Option<UnreadRun> {
        let key = (sanitize_for_log(provider), sanitize_for_log(model));
        let mut pairs = self.pairs.lock();
        // Read under the lock, so that writes are counted in the order of
        // their times: `Instant` never runs backwards, whichever thread asks.
        let now = clock();
        if pairs.len() >= MAX_PAIRS && !pairs.contains_key(&key) {
            let oldest = pairs.iter().min_by_key(|(_, pair)| pair.last_seen);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                pairs.remove(&oldest);
            }
        }
        pairs
            .entry(key)
            .or_insert_with(|| Pair::starting(now))
            .record(tokens, now)
    }
}

#[derive(Debug)]
struct Pair {
    /// Times of the last writes, at most [`WARN_THRESHOLD`], oldest first.
    recent: VecDeque<Instant>,
    last_seen: Instant,
    warned_at: Option<Instant>,
    /// The writes a warning would report, and when the first of them came.
    writes: u64,
    tokens: u64,
    since: Instant,
}

impl Pair {
    fn starting(now: Instant) -> Self {
        Self {
            recent: VecDeque::with_capacity(WARN_THRESHOLD),
            last_seen: now,
            warned_at: None,
            writes: 0,
            tokens: 0,
            since: now,
        }
    }

    fn record(&mut self, tokens: u64, now: Instant) -> Option<UnreadRun> {
        if now.duration_since(self.last_seen) >= WARN_INTERVAL {
            *self = Self::starting(now);
        }
        self.last_seen = now;
        if self.writes == 0 {
            self.since = now;
        }
        self.writes += 1;
        self.tokens = self.tokens.saturating_add(tokens);
        if self.recent.len() == WARN_THRESHOLD {
            self.recent.pop_front();
        }
        self.recent.push_back(now);

        let is_repeating = self.recent.len() == WARN_THRESHOLD
            && now.duration_since(self.recent[0]) <= WARN_WINDOW;
        let is_due = self
            .warned_at
            .is_none_or(|at| now.duration_since(at) >= WARN_INTERVAL);
        if !(is_repeating && is_due) {
            return None;
        }
        let run = UnreadRun {
            writes: self.writes,
            tokens: self.tokens,
            span: now.duration_since(self.since),
        };
        self.warned_at = Some(now);
        self.writes = 0;
        self.tokens = 0;
        Some(run)
    }
}

#[cfg(test)]
#[path = "unread_cache_writes_tests.rs"]
mod tests;
