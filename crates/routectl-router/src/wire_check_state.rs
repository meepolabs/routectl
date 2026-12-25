//! Process-lifetime state of the live wire check: which successful attempts
//! get checked, what every check found, and the content-free findings the
//! status surface reads.
//!
//! Three parts behind one [`WireCheckState`], shared by `Arc` and carried
//! across a hot reload so counts survive a config swap:
//!
//! - the sampler: the first `first_n` successful attempts of each
//!   (lane, client version) since boot are checked, then one in
//!   `sample_one_in`. An attempt is charged when it starts and the charge
//!   is released if it does not succeed. At most [`MAX_TRACKED_VERSIONS_PER_LANE`] versions are
//!   tracked per lane; any further version shares one per-lane 1-in-M
//!   counter, so a client rotating version strings cannot buy unbounded
//!   full checks or unbounded memory;
//! - the counters `rc_wire_loss_total{lane,path_class}`,
//!   `rc_wire_check_total{lane,outcome}` and
//!   `rc_request_refused_local_total{lane,reason}`, each key holding a count and the
//!   unix second it was last bumped. Every label is a closed enum, so the key
//!   space is bounded by the product of the enums;
//! - the newest [`FINDINGS_RING_CAPACITY`] findings of each kind (loss and
//!   rejection), each naming a lane, leg, sanitized path and closed labels --
//!   never a body value.
//! - the per learned-lane transit tally of the response leg: comparisons
//!   that finished (`checked`), those with at least one finding (`changed`),
//!   and the finding count per sanitized path. Learned lanes are operator
//!   configuration that a reload can rename, so the lanes are bounded by
//!   [`TRANSIT_LANE_CAP`] with one overflow bucket, and each lane tracks at
//!   most [`TRANSIT_PATH_SLOTS`] paths (a Space-Saving heavy-hitter summary)
//!   and names the [`TRANSIT_PATH_CAP`] most changed of them; `started_ms`
//!   stamps when the state was built, which is the daemon start because the
//!   state is carried across reloads.
//!
//! A loss WARNs once per (lane, path, class) and an unrepaired rejection once
//! per (lane, path), each kind through its own [`CappedWarnSet`]; the
//! counters increment on every call regardless. Rejection paths are chosen by
//! whatever the client sends, so the two kinds never share a ring or a dedup
//! set: no volume of rejections can evict a loss finding or silence a loss
//! WARN. Locks are held only for the map or ring update and never
//! across a `tracing` call or an await.

use std::collections::{HashMap, VecDeque};
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::state_key::StateKey;

use routectl_core::warn_dedup::{CappedWarnSet, WarnDecision};
use routectl_core::wire_check::{Lane, Leg, PathClass, RejectionProvenance, WirePath};
use routectl_core::{RefusalReason, is_safe_token};

/// Most client versions the sampler tracks per lane for first-N checking.
pub const MAX_TRACKED_VERSIONS_PER_LANE: usize = 8;

/// Most findings of each kind retained; the oldest of that kind is dropped
/// first.
pub const FINDINGS_RING_CAPACITY: usize = 128;

/// Most learned lanes the transit tally names individually. A lane first seen
/// once this many are named counts under [`TransitLane::Other`]. A code
/// constant, never a config knob.
pub const TRANSIT_LANE_CAP: usize = 256;

/// Most paths one lane's transit row names; the findings of every other path
/// count in that lane's `other_paths`.
pub const TRANSIT_PATH_CAP: usize = 16;

/// Paths one lane's transit tally tracks, the fixed per-lane memory bound
/// (each path at most `MAX_WIRE_PATH_LEN` bytes). Once every slot holds a
/// path, a new path takes the slot with the fewest findings (Space-Saving),
/// so a path with more than `1/TRANSIT_PATH_SLOTS` of the lane's findings
/// is always tracked. A tracked path's count is exact since it took its
/// slot; one admitted into a full tally may miss up to `findings /
/// TRANSIT_PATH_SLOTS` of its earlier findings, and never over-counts.
pub const TRANSIT_PATH_SLOTS: usize = 64;

/// Distinct WARN keys each kind's dedup set remembers before it stops
/// recording. Paths are client-influenced, so the set needs a bound;
/// past it a new key stays silent while its counters still increment.
const WARN_DEDUP_CAP: usize = 1024;

const LOG_TARGET: &str = "routectl_router::wire_check";

/// Successful attempts checked per (lane, client version) before sampling
/// starts.
pub const DEFAULT_FIRST_N: u32 = 8;

/// After the first [`DEFAULT_FIRST_N`], one successful attempt in this many
/// is checked.
pub const DEFAULT_SAMPLE_ONE_IN: NonZeroU32 = NonZeroU32::new(100).expect("non-zero literal");

/// How far back, in seconds, a counter's last sighting still counts as
/// current on the status surface.
pub const DEFAULT_WINDOW_SECS: NonZeroU64 = NonZeroU64::new(86_400).expect("non-zero literal");

/// How the sampler admits successful attempts and how wide the status window
/// is. [`Default`] carries the named consts above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireCheckParams {
    /// Successful attempts checked per (lane, client version) since boot
    /// before sampling starts.
    pub first_n: u32,
    /// After the first `first_n`, one successful attempt in this many is
    /// checked.
    pub sample_one_in: NonZeroU32,
    /// The status window, in seconds.
    pub window_secs: NonZeroU64,
}

impl Default for WireCheckParams {
    fn default() -> Self {
        Self {
            first_n: DEFAULT_FIRST_N,
            sample_one_in: DEFAULT_SAMPLE_ONE_IN,
            window_secs: DEFAULT_WINDOW_SECS,
        }
    }
}

impl WireCheckParams {
    /// Sampling with the given counts and the default window. Panics when
    /// `sample_one_in` is zero.
    #[cfg(any(test, feature = "test-utils"))]
    #[must_use]
    pub const fn sampling_for_tests(first_n: u32, sample_one_in: u32) -> Self {
        let Some(sample_one_in) = NonZeroU32::new(sample_one_in) else {
            panic!("sample_one_in must be non-zero");
        };
        Self {
            first_n,
            sample_one_in,
            window_secs: DEFAULT_WINDOW_SECS,
        }
    }
}

/// How one check ended. Closed; it is the `outcome` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckOutcome {
    /// The comparison finished and found no unexplained difference.
    Clean,
    /// The comparison finished and found at least one unexplained
    /// difference.
    Loss,
    /// The comparison stopped at its node budget, so it is not known to be
    /// clean.
    Budget,
    /// There was nothing complete to compare.
    Incomplete,
}

impl CheckOutcome {
    /// Every outcome, in declaration order.
    pub const ALL: [Self; 4] = [Self::Clean, Self::Loss, Self::Budget, Self::Incomplete];

    /// Static label for logs and counters.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Loss => "loss",
            Self::Budget => "budget",
            Self::Incomplete => "incomplete",
        }
    }
}

/// What field repair made of an upstream rejection. Closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldRepairOutcome {
    /// Repaired, and the repair kept the client's intent.
    Repaired,
    /// Repaired by dropping or replacing what the client asked for.
    RepairedLossy,
    /// Not repaired: no repair answered the rejection, or the repaired retry
    /// failed. A later attempt or another target may still have answered the
    /// client.
    Unrepaired,
}

impl FieldRepairOutcome {
    /// Every outcome, in declaration order.
    pub const ALL: [Self; 3] = [Self::Repaired, Self::RepairedLossy, Self::Unrepaired];

    /// Static label for logs and the status surface.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Repaired => "repaired",
            Self::RepairedLossy => "repaired_lossy",
            Self::Unrepaired => "unrepaired",
        }
    }
}

/// A counter's value and the unix second it was last bumped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CounterReading {
    /// Cumulative count since boot.
    pub count: u64,
    /// Unix seconds of the most recent bump.
    pub last_seen_unix_secs: u64,
}

impl CounterReading {
    /// Whether the last bump falls within `window_secs` before `now_unix_secs`.
    pub const fn seen_within(&self, window_secs: u64, now_unix_secs: u64) -> bool {
        now_unix_secs.saturating_sub(self.last_seen_unix_secs) <= window_secs
    }

    const fn bump(&mut self, now_unix_secs: u64) {
        self.count = self.count.saturating_add(1);
        self.last_seen_unix_secs = now_unix_secs;
    }
}

/// One content-free finding: a path a check flagged as lost, or a path an
/// upstream rejection named. A loss carries `class`; a rejection carries
/// `provenance` and `field_repair_outcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WireFinding {
    /// Unix seconds when the finding was recorded.
    pub ts_unix_secs: u64,
    /// The attempt's lane.
    pub lane: Lane,
    /// Which body the path is in.
    pub leg: Leg,
    /// The sanitized pointer.
    pub path: WirePath,
    /// How the path differed, for a loss.
    pub class: Option<PathClass>,
    /// Where the rejected path came from, for a rejection.
    pub provenance: Option<RejectionProvenance>,
    /// What field repair made of the rejection, for a rejection.
    pub field_repair_outcome: Option<FieldRepairOutcome>,
}

/// One `rc_wire_loss_total{lane,path_class}` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WireLossCounter {
    /// The lane the loss was found on.
    pub lane: Lane,
    /// How the path differed.
    pub path_class: PathClass,
    /// Count and last sighting.
    pub reading: CounterReading,
}

/// One `rc_wire_check_total{lane,outcome}` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct WireCheckCounter {
    /// The lane the check ran on.
    pub lane: Lane,
    /// How the check ended.
    pub outcome: CheckOutcome,
    /// Count and last sighting.
    pub reading: CounterReading,
}

/// One `rc_request_refused_local_total{lane,reason}` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct LocalRefusalCounter {
    /// The lane the refusal was counted on.
    pub lane: Lane,
    /// Why routectl refused the request.
    pub reason: RefusalReason,
    /// Count and last sighting.
    pub reading: CounterReading,
}

/// A point-in-time copy of every counter and the findings ring. Counter
/// lists are sorted by their labels; findings are oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WireCheckSnapshot {
    /// The configured status window, in seconds.
    pub window_secs: u64,
    /// `rc_wire_loss_total` keys.
    pub loss: Vec<WireLossCounter>,
    /// `rc_wire_check_total` keys.
    pub checks: Vec<WireCheckCounter>,
    /// `rc_request_refused_local_total` keys.
    pub local_refusals: Vec<LocalRefusalCounter>,
    /// The retained findings, oldest first.
    pub findings: Vec<WireFinding>,
}

/// Which learned-lane bucket a transit row counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitLane {
    /// One learned lane named individually.
    Lane(StateKey),
    /// Every lane first seen once [`TRANSIT_LANE_CAP`] lanes were named.
    Other,
}

/// The response-leg transit counts of one learned-lane bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LaneTransitRow {
    /// The bucket counted.
    pub lane: TransitLane,
    /// Response comparisons that finished, clean or with findings.
    pub checked: u64,
    /// The subset of `checked` with at least one finding.
    pub changed: u64,
    /// The [`TRANSIT_PATH_CAP`] tracked paths with the most findings, most
    /// first, then by path. Each count is a lower bound, exact for a path
    /// tracked since its first finding (see [`TRANSIT_PATH_SLOTS`]).
    pub paths: Vec<(WirePath, u64)>,
    /// The lane's findings not counted in `paths`, so `paths` and
    /// `other_paths` sum to every finding recorded.
    pub other_paths: u64,
}

/// A point-in-time copy of the transit tally: named lanes in lane-key
/// order, then the overflow bucket when it has counted anything.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WireTransitSnapshot {
    /// Unix milliseconds when the state was built.
    pub started_ms: u64,
    /// One row per counted bucket.
    pub lanes: Vec<LaneTransitRow>,
}

/// Sampler, counters, findings ring and WARN dedup for the live wire check.
/// Share one instance by `Arc`; every method takes `&self`.
#[derive(Debug)]
pub struct WireCheckState {
    sampler: [Mutex<LaneSampler>; Lane::COUNT],
    registry: Mutex<Registry>,
    transit: Mutex<TransitTally>,
    started_ms: u64,
    loss_warned: CappedWarnSet<(Lane, WirePath, PathClass)>,
    rejection_warned: CappedWarnSet<(Lane, WirePath)>,
}

impl Default for WireCheckState {
    fn default() -> Self {
        Self {
            sampler: std::array::from_fn(|_| Mutex::default()),
            registry: Mutex::default(),
            transit: Mutex::default(),
            started_ms: unix_now_ms(),
            loss_warned: CappedWarnSet::new(WARN_DEDUP_CAP),
            rejection_warned: CappedWarnSet::new(WARN_DEDUP_CAP),
        }
    }
}

#[derive(Debug, Default)]
struct TransitTally {
    by_lane: HashMap<StateKey, LaneTransit>,
    other: LaneTransit,
}

#[derive(Debug, Default)]
struct LaneTransit {
    checked: u64,
    changed: u64,
    findings: u64,
    slots: Vec<PathSlot>,
}

/// One tracked path. `count` is the Space-Saving estimate (an upper bound on
/// the path's findings, what eviction ranks by); `inherited` is the part of
/// it the path took over from the slot's previous holder, so `count -
/// inherited` is exactly the findings since the path took the slot.
#[derive(Debug)]
struct PathSlot {
    path: WirePath,
    count: u64,
    inherited: u64,
}

impl PathSlot {
    const fn counted(&self) -> u64 {
        self.count - self.inherited
    }
}

impl TransitTally {
    /// The bucket `lane` counts in, naming it while there is room.
    fn bucket(&mut self, lane: &StateKey) -> &mut LaneTransit {
        if !self.by_lane.contains_key(lane) && self.by_lane.len() >= TRANSIT_LANE_CAP {
            return &mut self.other;
        }
        self.by_lane.entry(lane.clone()).or_default()
    }

    fn rows(&self) -> Vec<LaneTransitRow> {
        let mut named: Vec<(&StateKey, &LaneTransit)> = self.by_lane.iter().collect();
        named.sort_by(|(a, _), (b, _)| a.as_lane_key().cmp(b.as_lane_key()));
        let mut rows: Vec<LaneTransitRow> = named
            .into_iter()
            .map(|(lane, counts)| counts.row(TransitLane::Lane(lane.clone())))
            .collect();
        if self.other.checked > 0 {
            rows.push(self.other.row(TransitLane::Other));
        }
        rows
    }
}

impl LaneTransit {
    fn count_path(&mut self, path: &WirePath) {
        self.findings = self.findings.saturating_add(1);
        if let Some(slot) = self.slots.iter_mut().find(|slot| &slot.path == path) {
            slot.count = slot.count.saturating_add(1);
        } else if self.slots.len() < TRANSIT_PATH_SLOTS {
            self.slots.push(PathSlot {
                path: path.clone(),
                count: 1,
                inherited: 0,
            });
        } else if let Some(fewest) = self.slots.iter_mut().min_by_key(|slot| slot.count) {
            let inherited = fewest.count;
            *fewest = PathSlot {
                path: path.clone(),
                count: inherited.saturating_add(1),
                inherited,
            };
        }
    }

    fn row(&self, lane: TransitLane) -> LaneTransitRow {
        let mut paths: Vec<(WirePath, u64)> = self
            .slots
            .iter()
            .map(|slot| (slot.path.clone(), slot.counted()))
            .collect();
        paths.sort_by(|(pa, ca), (pb, cb)| cb.cmp(ca).then_with(|| pa.cmp(pb)));
        paths.truncate(TRANSIT_PATH_CAP);
        let named: u64 = paths.iter().map(|(_, count)| count).sum();
        LaneTransitRow {
            lane,
            checked: self.checked,
            changed: self.changed,
            paths,
            other_paths: self.findings.saturating_sub(named),
        }
    }
}

#[derive(Debug, Default)]
struct LaneSampler {
    versions: Vec<(Option<Box<str>>, u64)>,
    overflow_seen: u64,
}

#[derive(Debug, Default)]
struct Registry {
    loss: HashMap<(Lane, PathClass), CounterReading>,
    checks: HashMap<(Lane, CheckOutcome), CounterReading>,
    local_refusals: HashMap<(Lane, RefusalReason), CounterReading>,
    loss_findings: FindingRing,
    rejection_findings: FindingRing,
    next_seq: u64,
}

/// Findings of one kind, each tagged with a registry-wide sequence number so
/// the two kinds merge back into recording order.
type FindingRing = VecDeque<(u64, WireFinding)>;

impl Registry {
    fn push_loss(&mut self, finding: WireFinding) {
        let seq = self.take_seq();
        push_bounded(&mut self.loss_findings, seq, finding);
    }

    fn push_rejection(&mut self, finding: WireFinding) {
        let seq = self.take_seq();
        push_bounded(&mut self.rejection_findings, seq, finding);
    }

    const fn take_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = seq.wrapping_add(1);
        seq
    }

    /// Both rings, oldest first.
    fn findings(&self) -> Vec<WireFinding> {
        let mut merged: Vec<&(u64, WireFinding)> = self
            .loss_findings
            .iter()
            .chain(self.rejection_findings.iter())
            .collect();
        merged.sort_by_key(|(seq, _)| *seq);
        merged.into_iter().map(|(_, f)| f.clone()).collect()
    }
}

fn push_bounded(ring: &mut FindingRing, seq: u64, finding: WireFinding) {
    while ring.len() >= FINDINGS_RING_CAPACITY {
        ring.pop_front();
    }
    ring.push_back((seq, finding));
}

/// Define a method `pub` in test and `test-utils` builds, where the cli's
/// tests and bench drive the state directly, and `pub(crate)` otherwise, so
/// production code outside this crate reads the state only through
/// [`WireCheckState::snapshot`].
macro_rules! test_utils_pub {
    ($(#[$meta:meta])* fn $($rest:tt)*) => {
        #[cfg(any(test, feature = "test-utils"))]
        $(#[$meta])*
        pub fn $($rest)*

        #[cfg(not(any(test, feature = "test-utils")))]
        $(#[$meta])*
        pub(crate) fn $($rest)*
    };
}

/// Recover a poisoned lock rather than propagate it: nothing here panics
/// while holding one, and a counter must never fail a request.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// One admit decision against a running count of prior sightings: the
/// first `first_n` admit, then every `sample_one_in`-th.
const fn admit_nth(seen_before: u64, first_n: u64, sample_one_in: u64) -> bool {
    if seen_before < first_n {
        return true;
    }
    (seen_before - first_n)
        .saturating_add(1)
        .is_multiple_of(sample_one_in)
}

impl WireCheckState {
    test_utils_pub! {
        /// Whether a successful attempt on `lane` from `client_version` gets a
        /// full check. A version that is not a safe token counts as no version,
        /// so a hostile or oversized string is never stored. Allocates only the
        /// first time a (lane, version) is tracked, and only attempts on the
        /// same lane contend for a lock.
        fn admit(
            &self,
            lane: Lane,
            client_version: Option<&str>,
            params: &WireCheckParams,
        ) -> bool {
            let first_n = u64::from(params.first_n);
            let sample_one_in = u64::from(params.sample_one_in.get());
            let client_version = client_version.filter(|v| is_safe_token(v));
            let Some(shard) = self.sampler.get(lane.index()) else {
                return false;
            };
            let mut entry = lock(shard);
            if let Some((_, seen)) = entry
                .versions
                .iter_mut()
                .find(|(version, _)| version.as_deref() == client_version)
            {
                let admitted = admit_nth(*seen, first_n, sample_one_in);
                *seen = seen.saturating_add(1);
                return admitted;
            }
            if entry.versions.len() < MAX_TRACKED_VERSIONS_PER_LANE {
                entry.versions.push((client_version.map(Box::from), 1));
                return admit_nth(0, first_n, sample_one_in);
            }
            let seen = entry.overflow_seen;
            entry.overflow_seen = seen.saturating_add(1);
            admit_nth(seen, 0, sample_one_in)
        }
    }

    /// Give back the charge one [`Self::admit`] call for `lane` and
    /// `client_version` made, for an attempt that did not succeed: only
    /// successful attempts count toward first-N and one-in-M. Decrements the
    /// same counter that call bumped, saturating at zero. A tracked version
    /// is never untracked and the tracked list only fills, so a version
    /// absent from a full list was charged to the overflow counter; one
    /// absent from a list with room was never charged, and nothing changes.
    pub(crate) fn release(&self, lane: Lane, client_version: Option<&str>) {
        let client_version = client_version.filter(|v| is_safe_token(v));
        let Some(shard) = self.sampler.get(lane.index()) else {
            return;
        };
        let mut entry = lock(shard);
        if let Some((_, seen)) = entry
            .versions
            .iter_mut()
            .find(|(version, _)| version.as_deref() == client_version)
        {
            *seen = seen.saturating_sub(1);
            return;
        }
        if entry.versions.len() >= MAX_TRACKED_VERSIONS_PER_LANE {
            entry.overflow_seen = entry.overflow_seen.saturating_sub(1);
        }
    }

    test_utils_pub! {
        /// Record a check that had nothing complete to compare.
        fn record_incomplete(&self, lane: Lane) {
            self.record_incomplete_at(lane, unix_now_secs());
        }
    }

    fn record_incomplete_at(&self, lane: Lane, now: u64) {
        lock(&self.registry)
            .checks
            .entry((lane, CheckOutcome::Incomplete))
            .or_default()
            .bump(now);
    }

    test_utils_pub! {
        /// Record a finished comparison on `leg`: every finding bumps its loss
        /// counter and enters the ring, and the check counts once under the
        /// outcome it earned. A `truncated` comparison is `budget` whatever it
        /// found, so it is never counted `clean`. Returns that outcome.
        fn record_compared<'p, I>(
            &self,
            lane: Lane,
            leg: Leg,
            findings: I,
            truncated: bool,
        ) -> CheckOutcome
        where
            I: IntoIterator<Item = (&'p WirePath, PathClass)>,
        {
            self.record_compared_at(lane, leg, findings, truncated, unix_now_secs())
        }
    }

    fn record_compared_at<'p, I>(
        &self,
        lane: Lane,
        leg: Leg,
        findings: I,
        truncated: bool,
        now: u64,
    ) -> CheckOutcome
    where
        I: IntoIterator<Item = (&'p WirePath, PathClass)>,
    {
        let mut found_any = false;
        for (path, class) in findings {
            found_any = true;
            self.record_loss_at(lane, leg, path, class, now);
        }
        let outcome = match (truncated, found_any) {
            (true, _) => CheckOutcome::Budget,
            (false, true) => CheckOutcome::Loss,
            (false, false) => CheckOutcome::Clean,
        };
        lock(&self.registry)
            .checks
            .entry((lane, outcome))
            .or_default()
            .bump(now);
        outcome
    }

    fn record_loss_at(&self, lane: Lane, leg: Leg, path: &WirePath, class: PathClass, now: u64) {
        {
            let mut registry = lock(&self.registry);
            registry.loss.entry((lane, class)).or_default().bump(now);
            registry.push_loss(WireFinding {
                ts_unix_secs: now,
                lane,
                leg,
                path: path.clone(),
                class: Some(class),
                provenance: None,
                field_repair_outcome: None,
            });
        }
        if should_warn(&self.loss_warned, (lane, path.clone(), class), "loss") {
            tracing::warn!(
                target: LOG_TARGET,
                lane = lane.label(),
                leg = leg.label(),
                path = path.as_str(),
                path_class = class.label(),
                "wire check found an unexplained difference"
            );
        }
    }

    test_utils_pub! {
        /// Count one response-leg comparison that ended as `outcome` on the
        /// learned lane `learned_lane`, with `paths` its findings. `clean`
        /// bumps `checked`; `loss` bumps `checked`, `changed` and each
        /// finding's path, once per finding; `budget` and `incomplete` count
        /// nothing, since neither finished a comparison. A target with no
        /// learned lane counts nowhere.
        fn record_transit<'p, I>(
            &self,
            learned_lane: Option<&StateKey>,
            outcome: CheckOutcome,
            paths: I,
        ) where
            I: IntoIterator<Item = &'p WirePath>,
        {
            let Some(learned_lane) = learned_lane else {
                return;
            };
            let changed = match outcome {
                CheckOutcome::Clean => false,
                CheckOutcome::Loss => true,
                CheckOutcome::Budget | CheckOutcome::Incomplete => return,
            };
            let mut tally = lock(&self.transit);
            let bucket = tally.bucket(learned_lane);
            bucket.checked = bucket.checked.saturating_add(1);
            if changed {
                bucket.changed = bucket.changed.saturating_add(1);
                for path in paths {
                    bucket.count_path(path);
                }
            }
        }
    }

    /// Copy the transit tally and the state's start stamp. Reads only.
    pub fn transit_snapshot(&self) -> WireTransitSnapshot {
        let lanes = lock(&self.transit).rows();
        WireTransitSnapshot {
            started_ms: self.started_ms,
            lanes,
        }
    }

    test_utils_pub! {
        /// Record a path an upstream rejection named, with its provenance and
        /// what field repair made of it. An unrepaired rejection WARNs once per
        /// (lane, path).
        fn record_rejection(
            &self,
            lane: Lane,
            leg: Leg,
            path: &WirePath,
            provenance: RejectionProvenance,
            field_repair_outcome: FieldRepairOutcome,
        ) {
            self.record_rejection_at(
                lane,
                leg,
                path,
                provenance,
                field_repair_outcome,
                unix_now_secs(),
            );
        }
    }

    fn record_rejection_at(
        &self,
        lane: Lane,
        leg: Leg,
        path: &WirePath,
        provenance: RejectionProvenance,
        field_repair_outcome: FieldRepairOutcome,
        now: u64,
    ) {
        lock(&self.registry).push_rejection(WireFinding {
            ts_unix_secs: now,
            lane,
            leg,
            path: path.clone(),
            class: None,
            provenance: Some(provenance),
            field_repair_outcome: Some(field_repair_outcome),
        });
        if field_repair_outcome == FieldRepairOutcome::Unrepaired
            && should_warn(&self.rejection_warned, (lane, path.clone()), "rejection")
        {
            tracing::warn!(
                target: LOG_TARGET,
                lane = lane.label(),
                leg = leg.label(),
                path = path.as_str(),
                provenance = provenance.label(),
                field_repair_outcome = field_repair_outcome.label(),
                "upstream rejected a request field and it was not repaired"
            );
        }
    }

    test_utils_pub! {
        /// Count one request routectl refused locally on `lane` for `reason`.
        fn record_local_refusal(&self, lane: Lane, reason: RefusalReason) {
            self.record_local_refusal_at(lane, reason, unix_now_secs());
        }
    }

    fn record_local_refusal_at(&self, lane: Lane, reason: RefusalReason, now: u64) {
        lock(&self.registry)
            .local_refusals
            .entry((lane, reason))
            .or_default()
            .bump(now);
    }

    /// Copy every counter and the ring. Reads only: the sampler is not
    /// touched and nothing is reset.
    pub fn snapshot(&self, params: &WireCheckParams) -> WireCheckSnapshot {
        let registry = lock(&self.registry);
        let mut loss: Vec<WireLossCounter> = registry
            .loss
            .iter()
            .map(|(&(lane, path_class), &reading)| WireLossCounter {
                lane,
                path_class,
                reading,
            })
            .collect();
        let mut checks: Vec<WireCheckCounter> = registry
            .checks
            .iter()
            .map(|(&(lane, outcome), &reading)| WireCheckCounter {
                lane,
                outcome,
                reading,
            })
            .collect();
        let mut local_refusals: Vec<LocalRefusalCounter> = registry
            .local_refusals
            .iter()
            .map(|(&(lane, reason), &reading)| LocalRefusalCounter {
                lane,
                reason,
                reading,
            })
            .collect();
        let findings = registry.findings();
        drop(registry);
        loss.sort_by_key(|c| (c.lane.label(), c.path_class.label()));
        checks.sort_by_key(|c| (c.lane.label(), c.outcome.label()));
        local_refusals.sort_by_key(|c| (c.lane.label(), c.reason.as_str()));
        WireCheckSnapshot {
            window_secs: params.window_secs.get(),
            loss,
            checks,
            local_refusals,
            findings,
        }
    }
}

/// Whether a WARN for `key` should be emitted: once per key, and never once
/// `set` is full. The first key past the cap emits one notice naming `kind`.
fn should_warn<K: Eq + std::hash::Hash>(
    set: &CappedWarnSet<K>,
    key: K,
    kind: &'static str,
) -> bool {
    match set.admit(key) {
        WarnDecision::Emit => true,
        WarnDecision::AlreadyWarned | WarnDecision::CapReached { notice: false } => false,
        WarnDecision::CapReached { notice: true } => {
            tracing::warn!(
                target: LOG_TARGET,
                kind,
                cap = set.cap(),
                "wire check warning dedup is full; new paths are counted but no longer \
                 warned"
            );
            false
        }
    }
}

/// Label-only renderings of the three counter families for the metrics log
/// line: `(lane, label, count)` triples, sorted. A local refusal's label is
/// its reason token.
#[derive(Debug)]
pub(crate) struct CounterLog {
    pub(crate) loss: Vec<(&'static str, &'static str, u64)>,
    pub(crate) checks: Vec<(&'static str, &'static str, u64)>,
    pub(crate) local_refusals: Vec<(&'static str, &'static str, u64)>,
}

impl WireCheckSnapshot {
    pub(crate) fn counter_log(&self) -> CounterLog {
        CounterLog {
            loss: self
                .loss
                .iter()
                .map(|c| (c.lane.label(), c.path_class.label(), c.reading.count))
                .collect(),
            checks: self
                .checks
                .iter()
                .map(|c| (c.lane.label(), c.outcome.label(), c.reading.count))
                .collect(),
            local_refusals: self
                .local_refusals
                .iter()
                .map(|c| (c.lane.label(), c.reason.as_str(), c.reading.count))
                .collect(),
        }
    }
}

#[cfg(test)]
#[path = "wire_check_state_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "wire_check_transit_tests.rs"]
mod transit_tests;
