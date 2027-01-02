//! Shared read-only bridge from the usage capability-event ledger to the
//! router-side learned-capability replay.
//!
//! Two callers construct the SAME reader against the SAME clock map and
//! lane-key contract: the serve bootstrap warm
//! ([`super::capability_rebuild`]) and the offline doctor gather
//! ([`crate::commands::doctor`]). Lifting the bridge here keeps a single
//! replay-and-clock-map implementation -- a second copy would let the two
//! surfaces drift on the future-clamp, the row cap, or the lane-key map.
//!
//! # Read posture and boundary
//!
//! The ledger is opened read-only per call (never created or migrated -- the
//! daemon is the sole writer and may be live). A tombstone row marks the
//! correctness boundary: the replayer trusts only rows after it, and only
//! when its stamped revision matches the caller's catalog / overlay revision.
//! `classify_boundary` resolves this read-only and PURELY (no logging, no
//! writes): the serve warm collapses every non-`Replay` outcome to a fresh
//! tombstone write, while the doctor maps each to a first-class availability
//! state. Neither action lives here -- this module owns the read, not the
//! reaction.
//!
//! # Clock map
//!
//! The persisted `ts` is epoch-milliseconds; the registry keys decay on the
//! monotonic [`Instant`] clock. The reader owns both clocks, captured once at
//! construction (so every mapped row shares one `now`), and maps each event:
//! `event_instant = now - (now_ms - event_ms)`, with the age clamped to zero
//! so a future-dated row lands at `now` (never underflowing the duration). An
//! event older than its decay window maps to a far-past instant and so to an
//! already-expired entry.
//!
//! Where an [`Instant`] cannot be earlier than the machine's start, `now` is
//! taken ahead of the process's clock by the time since the epoch, so every
//! row keeps its age and its order. `LedgerCapabilityReader::clock_lead` is
//! that distance, and zero everywhere else. A row from before the epoch then
//! maps to the epoch.
//!
//! # Address
//!
//! A row counts only for the address its provider entry has in the caller's
//! config: the database records, per entry, a digest of the address and the
//! last row of the previous one. An entry with no record keeps every row. A
//! skipped row never reaches the replay, so a skipped `cleared` row lifts no
//! shipped beta seed.
//!
//! # Lane-key contract
//!
//! The ledger stores `lane_key` + normalized `capability`; the router's
//! registry key is `(state_key, normalized_feature_key)`. `lane_key` IS the
//! `state_key`, and the persisted `capability` is already the normalized
//! feature key, so the map is direct. The persisted `provider_kind` is carried
//! through (empty when the column is NULL): the replay's owner check compares
//! it against the kind the lane's provider entry has today, and the router's
//! capability normalization is idempotent on the already-normalized key.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use routectl_router::{
    CapabilityEventRow as ReplayRow, CapabilityLedgerReader, ProviderEntry, ReplayTombstone,
    StateKey, address_digests,
};
use routectl_usage::{
    CapabilityEventRow as LedgerRow, OpenError, TombstoneRow, latest_tombstone, open_readonly,
    read_address_records, read_capability_events_after,
};

/// Upper bound on the number of ledger rows a single rebuild reads. A plain
/// compile-time cap (never derived from runtime input), matching the
/// calibration warm's cap. A full result is treated as possibly truncated
/// and warned by the warm caller.
pub(crate) const REBUILD_ROW_LIMIT: usize = 5000;

/// The read-only outcome of resolving the replay boundary against a target
/// revision. Pure classification: it preserves WHY a boundary did not match
/// so the diagnostic surface can distinguish a cold ledger from an unreadable
/// one, where the serve boot only needs "replay or fail closed".
pub(crate) enum BoundaryOutcome {
    /// A tombstone stamped the target's exact revision: replay its post-slice.
    Replay(ReplayTombstone),
    /// No ledger yet (`NoData`): the legitimately-cold ledger.
    Cold,
    /// An otherwise-readable ledger carrying no tombstone at all.
    NoTombstone,
    /// A tombstone stamped a revision other than the target's. Carries that
    /// stale tombstone's rowid: the rows after it are where the verdicts a
    /// new boundary must restate are read from.
    RevisionMismatch {
        /// Ledger rowid of the stale-revision tombstone.
        stale_rowid: i64,
    },
    /// The ledger could not be opened, or its boundary could not be read; the
    /// token is a path-free failure class (see [`open_error_class`], plus the
    /// `tombstone_read` class for a boundary-query failure).
    Unreadable(&'static str),
}

/// Path-free class token for a usage-DB open failure. Several `OpenError`
/// variants embed the DB PATH in their Display, so any logging or diagnostic
/// site must emit this fixed class rather than the Display. A new variant is a
/// compile error here, forcing a deliberate log-hygiene decision for any new
/// failure mode.
///
/// `VersionTooOld` gets its own token rather than folding into `NoData`'s
/// `"expected"`: a too-old schema and a genuinely cold ledger are different
/// states with different remedies (wait for the writer to migrate vs. wait for
/// traffic), and a diagnostic surface that cannot tell them apart from this
/// token would hide the real cause behind a benign-sounding label.
pub(crate) const fn open_error_class(err: &OpenError) -> &'static str {
    match err {
        OpenError::CreateDir { .. } => "create_dir",
        OpenError::Open { .. } => "open",
        OpenError::Pragma(_) => "pragma",
        OpenError::Permissions { .. } => "permissions",
        OpenError::Migrate(_) => "migrate",
        OpenError::VersionTooNew { .. } => "version_too_new",
        OpenError::VersionTooOld { .. } => "version_too_old",
        OpenError::NotWal { .. } => "not_wal",
        OpenError::NoData { .. } => "expected",
        OpenError::CopyAside { .. } => "copy_aside",
        OpenError::InUse { .. } => "in_use",
        OpenError::NoRoomForCopy { .. } => "no_room_for_copy",
        OpenError::NoRoomForBuild { .. } => "no_room_for_build",
    }
}

/// Resolve the replay boundary read-only, classifying it against the target
/// `catalog_version` / `overlay_revision`. Opens the ledger read-only (never
/// creating or migrating -- the daemon is the sole writer and may be live)
/// and reads its latest tombstone. The classification is pure so each caller
/// applies its own action (write a fresh tombstone / render an availability
/// state).
pub(crate) fn classify_boundary(
    db_path: &Path,
    catalog_version: u32,
    overlay_revision: u64,
) -> BoundaryOutcome {
    let db = match open_readonly(db_path) {
        Ok(db) => db,
        Err(OpenError::NoData { .. }) => return BoundaryOutcome::Cold,
        Err(e) => return BoundaryOutcome::Unreadable(open_error_class(&e)),
    };

    match latest_tombstone(db.conn()) {
        Ok(Some(t)) if tombstone_matches(&t, catalog_version, overlay_revision) => {
            BoundaryOutcome::Replay(ReplayTombstone::new(
                t.rowid,
                catalog_version,
                overlay_revision,
            ))
        }
        Ok(Some(t)) => BoundaryOutcome::RevisionMismatch {
            stale_rowid: t.rowid,
        },
        Ok(None) => BoundaryOutcome::NoTombstone,
        Err(_) => BoundaryOutcome::Unreadable("tombstone_read"),
    }
}

/// Whether a persisted tombstone was stamped with the target revision. A
/// `NULL` or unrepresentable stored revision never matches (fail closed).
fn tombstone_matches(t: &TombstoneRow, catalog_version: u32, overlay_revision: u64) -> bool {
    t.catalog_version == Some(i64::from(catalog_version))
        && t.overlay_revision == i64::try_from(overlay_revision).ok()
}

/// Bridges the leaf usage ledger to the router-side [`CapabilityLedgerReader`]
/// seam for the matching-tombstone replay path.
///
/// Holds the resolved boundary and the two clock anchors captured once at
/// construction (so every mapped row shares one `now`), and opens a fresh
/// read-only connection per `read_events` call -- both callers read once, so
/// a per-call open avoids holding a connection open beyond the read.
pub(crate) struct LedgerCapabilityReader {
    db_path: PathBuf,
    tombstone: ReplayTombstone,
    /// The caller's provider addresses, as digests by entry name.
    addresses: BTreeMap<String, String>,
    now: Instant,
    now_ms: i64,
    clock_lead: Duration,
    loaded_rows: AtomicUsize,
}

impl LedgerCapabilityReader {
    pub(crate) fn new(
        db_path: PathBuf,
        tombstone: ReplayTombstone,
        providers: &BTreeMap<String, ProviderEntry>,
    ) -> Self {
        let (now, now_ms) = (Instant::now(), epoch_ms_now());
        let clock_lead = lead_to_epoch(now, now_ms);
        Self {
            db_path,
            tombstone,
            addresses: address_digests(providers),
            now: now + clock_lead,
            now_ms,
            clock_lead,
            loaded_rows: AtomicUsize::new(0),
        }
    }

    /// The single `Instant` anchor every mapped row was taken against. A
    /// consumer deriving cell ages MUST use this same anchor so one skew-free
    /// basis covers the whole snapshot: it can run ahead of `Instant::now`.
    pub(crate) const fn now(&self) -> Instant {
        self.now
    }

    /// The epoch-millisecond anchor paired with [`Self::now`].
    pub(crate) const fn now_ms(&self) -> i64 {
        self.now_ms
    }

    /// The number of rows the most recent `read_events` loaded, for the warm
    /// caller's row-cap observability.
    pub(crate) fn loaded_rows(&self) -> usize {
        self.loaded_rows.load(Ordering::Relaxed)
    }

    /// Map one ledger row into the router-side replay row, applying the clock
    /// map and the lane-key contract. A row missing a required column
    /// (`lane_key` / `capability` / `verdict` / `source` / revision) is
    /// malformed and dropped -- the replayer stays open-set tolerant on token
    /// VALUES, but cannot construct a row from absent identity columns.
    fn map_row(&self, row: LedgerRow) -> Option<ReplayRow> {
        let state_key = row.lane_key?;
        let capability = row.capability?;
        let verdict = row.verdict?;
        let source = row.source?;
        let catalog_version = row.catalog_version.and_then(|v| u32::try_from(v).ok())?;
        let overlay_revision = row.overlay_revision.and_then(|v| u64::try_from(v).ok())?;
        let observed_at = map_instant(self.now, self.now_ms, row.ts);

        Some(
            ReplayRow::new(
                row.rowid,
                observed_at,
                verdict,
                row.phase,
                source,
                row.tier,
                row.evidence_class,
                capability,
                state_key,
                row.provider_kind.unwrap_or_default(),
                catalog_version,
                overlay_revision,
            )
            .with_vocab_version(row.vocab_version)
            .with_upstream_token(row.upstream_token),
        )
    }
}

impl CapabilityLedgerReader for LedgerCapabilityReader {
    fn tombstone(&self) -> Option<ReplayTombstone> {
        Some(self.tombstone)
    }

    /// Infallible view for the matching-boundary replay: a failed read yields
    /// no rows and the rebuild degrades to an empty registry. Callers that
    /// must not act on an empty slice use [`Self::try_read_events`].
    fn read_events(&self) -> Vec<ReplayRow> {
        self.try_read_events().unwrap_or_else(|failure| {
            tracing::warn!(
                reason = failure.as_str(),
                "capability event read failed after the boundary read; leaving registry empty"
            );
            Vec::new()
        })
    }

    fn clock_lead(&self) -> Duration {
        self.clock_lead
    }
}

impl LedgerCapabilityReader {
    /// Read and map the post-boundary slice, distinguishing a failed read
    /// from a genuinely empty slice.
    ///
    /// The fresh open here can race the classify-time open (the daemon is the
    /// sole writer and may be live), so the ledger may have become unreadable
    /// since the boundary was classified.
    ///
    /// # Errors
    ///
    /// [`ReadFailure::OpenFailed`] when the read-only open fails, and
    /// [`ReadFailure::QueryFailed`] when the event query or a row decode fails.
    pub(crate) fn try_read_events(&self) -> Result<Vec<ReplayRow>, ReadFailure> {
        let db = open_readonly(&self.db_path).map_err(|_| ReadFailure::OpenFailed)?;
        let rows = read_capability_events_after(db.conn(), self.tombstone.rowid, REBUILD_ROW_LIMIT)
            .map_err(|_| ReadFailure::QueryFailed)?;
        let records = read_address_records(db.conn()).map_err(|_| ReadFailure::QueryFailed)?;
        let loaded = rows.len();
        self.loaded_rows.store(loaded, Ordering::Relaxed);
        // An entry the config no longer has is the replay's owner check to skip.
        let learned_here = |row: &LedgerRow| {
            let Some(lane) = row.lane_key.as_deref().and_then(StateKey::parse) else {
                return true;
            };
            let entry = lane.provider_entry();
            match (records.get(entry), self.addresses.get(entry)) {
                (Some(record), Some(digest)) => record.admits(digest, row.rowid),
                _ => true,
            }
        };
        let kept: Vec<LedgerRow> = rows.into_iter().filter(learned_here).collect();
        if kept.len() < loaded {
            tracing::debug!(
                skipped_address = loaded - kept.len(),
                "skipped capability rows learned at another address of their provider entry"
            );
        }
        Ok(kept.into_iter().filter_map(|r| self.map_row(r)).collect())
    }
}

/// Why a post-boundary event read failed. A path-free class: the underlying
/// errors embed the DB path in their Display, so every logging or diagnostic
/// site renders [`Self::as_str`] instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadFailure {
    /// The read-only open of the ledger failed.
    OpenFailed,
    /// The event query, or decoding one of its rows, failed.
    QueryFailed,
}

impl ReadFailure {
    /// The stable class token for this failure.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::OpenFailed => "open_failed",
            Self::QueryFailed => "query_failed",
        }
    }
}

/// An already-read post-boundary slice served as a replay source. A caller
/// that must tell a failed read from an empty one reads through
/// [`LedgerCapabilityReader::try_read_events`] first and replays only a slice
/// that was actually read, so no failure can reach the replay disguised as
/// zero rows.
pub(crate) struct SliceReader {
    tombstone: ReplayTombstone,
    rows: Vec<ReplayRow>,
    clock_lead: Duration,
}

impl SliceReader {
    /// `rows` as `reader` read them.
    pub(crate) const fn new(reader: &LedgerCapabilityReader, rows: Vec<ReplayRow>) -> Self {
        Self {
            tombstone: reader.tombstone,
            rows,
            clock_lead: reader.clock_lead,
        }
    }
}

impl CapabilityLedgerReader for SliceReader {
    fn tombstone(&self) -> Option<ReplayTombstone> {
        Some(self.tombstone)
    }

    fn read_events(&self) -> Vec<ReplayRow> {
        self.rows.clone()
    }

    fn clock_lead(&self) -> Duration {
        self.clock_lead
    }
}

/// Map an epoch-millisecond event timestamp onto the monotonic clock relative
/// to `now`. The age is clamped to zero (a future-dated row lands at `now`,
/// never underflowing the duration); an older event maps into the past (an
/// already-expired entry). An age beyond the monotonic origin maps to the
/// epoch, which `now` reaches by [`lead_to_epoch`].
pub(crate) fn map_instant(now: Instant, now_ms: i64, event_ms: i64) -> Instant {
    now.checked_sub(age(now_ms, event_ms))
        .or_else(|| now.checked_sub(age(now_ms, 0)))
        .unwrap_or(now)
}

fn age(now_ms: i64, event_ms: i64) -> Duration {
    Duration::from_millis(u64::try_from(now_ms.saturating_sub(event_ms)).unwrap_or(0))
}

/// How far ahead of `now` the anchor must be for the epoch to have an
/// [`Instant`]; zero where it already has one.
fn lead_to_epoch(now: Instant, now_ms: i64) -> Duration {
    let since_epoch = age(now_ms, 0);
    if now.checked_sub(since_epoch).is_some() {
        Duration::ZERO
    } else {
        since_epoch
    }
}

/// Current wall-clock time in epoch milliseconds, saturating rather than
/// panicking on a pre-epoch or overflowing clock. Shared with the hot-reload
/// tombstone seam so both replay boundaries stamp the same clock basis.
pub(super) fn epoch_ms_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
#[path = "ledger_reader_tests.rs"]
mod tests;
