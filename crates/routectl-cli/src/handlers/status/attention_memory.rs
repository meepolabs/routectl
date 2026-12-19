//! The attention list's memory across reads: what was on the list before, so a
//! condition that clears shows as recovered for a while instead of vanishing,
//! a condition with no native start keeps the time it was first seen, and a
//! request-row loss counter's rise is told apart from a total that is merely
//! nonzero.
//!
//! The memory is reconciled on every read and nowhere else, so recovery time is
//! the first read that saw the condition gone. It lives in process memory only
//! and is bounded by entry count and by age. Time arrives as the read's
//! `now_ms`; the module reads no clock.
//!
//! Reads observe the daemon before they reach the memory, so concurrent reads
//! can arrive in a different order than they observed. A read carries two
//! observations, each ordered on its own, never by wall time:
//!
//! - its router and daemon sample, ordered by the [`SampleTicket`] taken where
//!   it samples. A sample no newer than the last one reconciled changes no
//!   router or daemon item.
//! - its doctor result, ordered by the [`DoctorGather`] marks taken around its
//!   gather. A result whose gather began before the last applied gather ended
//!   changes no doctor item.
//!
//! A read that may not change a family of items still renders its own
//! observation of it, limited by [`Store::unchanged_view`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::commands::doctor::attention::{
    Attention, AttentionInputs, AttentionItem, AttentionKind, RecordLoss,
    active_items_with_subsumed,
};

/// How long a recovered item stays on the list after its first observed
/// recovery, and how long a doctor item is held unobserved while the doctor
/// report is unavailable. Both boundaries are inclusive.
pub const FORGET_AFTER_MS: i64 = 60 * 60_000;

/// The most entries the memory stores. Items active in the current read are
/// always returned, stored or not.
pub const MAX_ENTRIES: usize = 256;

/// Whether this read's doctor findings describe the doctor's current verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorCoverage {
    /// The findings are this read's report.
    Current,
    /// No report could be built; the findings are empty, not passing.
    Unavailable,
}

/// Where a read sampled the daemon, relative to every other read of one
/// memory: a later sample holds a greater ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SampleTicket(u64);

/// A doctor gather that has begun: the mark taken before its first I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GatherBegan(u64);

/// When one read's doctor gather ran, relative to every other gather of one
/// memory: `began` is taken before the gather's first I/O and `ended` once
/// it returned, both from one counter, so a gather that began after another
/// ended holds a greater `began` than that one's `ended`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoctorGather {
    began: u64,
    ended: u64,
}

/// What a read's doctor gather gave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorRead {
    /// A report, gathered over `DoctorGather`.
    Current(DoctorGather),
    /// No report could be built.
    Unavailable,
}

impl DoctorRead {
    /// The coverage this read reports.
    pub const fn coverage(self) -> DoctorCoverage {
        match self {
            Self::Current(_) => DoctorCoverage::Current,
            Self::Unavailable => DoctorCoverage::Unavailable,
        }
    }
}

/// The per-daemon memory behind the attention list.
#[derive(Debug, Default)]
pub struct AttentionMemory {
    next_ticket: Mutex<u64>,
    next_gather_mark: AtomicU64,
    store: Mutex<Store>,
}

impl AttentionMemory {
    /// An empty memory, as at daemon start.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `sample` and returns it with the read's ticket. The ticket is
    /// issued while `sample` runs under the ticket lock, so a read that takes
    /// its time inside `sample` holds a ticket in the same order as that time.
    /// `sample` must do no I/O.
    pub fn sample_with<T>(&self, sample: impl FnOnce() -> T) -> (SampleTicket, T) {
        // A counter bumped outside the lock could hand the earlier sample the
        // later ticket; held across the sample, ticket order is sample order.
        let mut next = self.next_ticket.lock();
        let sampled = sample();
        let ticket = SampleTicket(*next);
        *next += 1;
        (ticket, sampled)
    }

    /// Marks a doctor gather as begun. Call it before the gather's first I/O.
    pub fn doctor_gather_began(&self) -> GatherBegan {
        GatherBegan(self.next_gather_mark.fetch_add(1, Ordering::SeqCst))
    }

    /// Marks the gather that `began` as ended. Call it once the gather has
    /// returned.
    pub fn doctor_gather_ended(&self, began: GatherBegan) -> DoctorGather {
        DoctorGather {
            began: began.0,
            ended: self.next_gather_mark.fetch_add(1, Ordering::SeqCst),
        }
    }

    /// The list for the read holding `ticket` and `doctor`: the conditions
    /// active in `inputs`, plus the recovered ones still within their hold,
    /// folded into the payload. Each family of items changes only when its
    /// observation is newer than the memory's; see the module doc.
    ///
    /// The whole reconcile runs under one lock, so concurrent reads agree on
    /// each item's first-seen time and on each counter rise.
    pub fn build_sampled(
        &self,
        ticket: SampleTicket,
        inputs: AttentionInputs,
        doctor: DoctorRead,
    ) -> Attention {
        let items = self.store.lock().reconcile_sampled(ticket, inputs, doctor);
        Attention::from_items(items)
    }

    /// [`Self::build_sampled`] for a read that gathered and sampled now.
    #[cfg(test)]
    pub fn build(&self, inputs: AttentionInputs, coverage: DoctorCoverage) -> Attention {
        let doctor = match coverage {
            DoctorCoverage::Current => DoctorRead::Current(self.gathered_now()),
            DoctorCoverage::Unavailable => DoctorRead::Unavailable,
        };
        let (ticket, ()) = self.sample_with(|| ());
        self.build_sampled(ticket, inputs, doctor)
    }

    /// A doctor gather that begins and ends now.
    #[cfg(test)]
    pub fn gathered_now(&self) -> DoctorGather {
        let began = self.doctor_gather_began();
        self.doctor_gather_ended(began)
    }

    #[cfg(test)]
    fn stored_len(&self) -> usize {
        self.store.lock().entries.len()
    }

    /// The whole store, for a test asserting a read left it as it was.
    #[cfg(test)]
    fn stored_debug(&self) -> String {
        format!("{:?}", self.store.lock())
    }

    /// The router and daemon state alone: the entries, the loss counters and
    /// the newest sample, without the doctor gather order.
    #[cfg(test)]
    fn sample_state_debug(&self) -> String {
        let store = self.store.lock();
        format!("{:?} {:?} {:?}", store.entries, store.loss, store.sampled)
    }

    /// The stored entries alone.
    #[cfg(test)]
    fn entries_debug(&self) -> String {
        format!("{:?}", self.store.lock().entries)
    }

    #[cfg(test)]
    fn newest_sample(&self) -> Option<SampleTicket> {
        self.store.lock().sampled
    }
}

#[derive(Debug, Default)]
struct Store {
    entries: BTreeMap<String, Entry>,
    loss: LossTrack,
    /// The newest sample reconciled, `None` before the first.
    sampled: Option<SampleTicket>,
    /// Where the last applied doctor gather ended, `None` before the first.
    doctor_ended: Option<u64>,
}

/// Which of a read's observations may change the memory.
#[derive(Debug, Clone, Copy)]
struct Reach {
    /// The router and daemon sample is newer than every one reconciled.
    sample_fresh: bool,
    doctor: DoctorReach,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DoctorReach {
    /// The gather began after the last applied one ended.
    Applies,
    /// The gather began before the last applied one ended.
    ReadOnly,
    /// No report.
    Unavailable,
}

impl Reach {
    /// Whether this read may change items of `kind`. A read with no doctor
    /// report holds doctor items as before, which only a fresh sample's
    /// instant may age out.
    fn changes(self, kind: AttentionKind) -> bool {
        if kind != AttentionKind::DoctorFailure {
            return self.sample_fresh;
        }
        match self.doctor {
            DoctorReach::Applies => true,
            DoctorReach::ReadOnly => false,
            DoctorReach::Unavailable => self.sample_fresh,
        }
    }

    /// Whether this read may age out or push out items of `kind`. Only a
    /// fresh sample's instant is the latest, so a doctor result that applies
    /// on an older sample changes what it observed and nothing more.
    fn maintains(self, kind: AttentionKind) -> bool {
        self.sample_fresh && self.changes(kind)
    }

    const fn coverage(self) -> DoctorCoverage {
        match self.doctor {
            DoctorReach::Unavailable => DoctorCoverage::Unavailable,
            DoctorReach::Applies | DoctorReach::ReadOnly => DoctorCoverage::Current,
        }
    }

    /// The instant a change is recorded at, for an item whose previous
    /// transition was at `previous_ms`. A doctor result that applies from a
    /// read whose sample is older than the memory's carries that sample's
    /// wall time, which can precede a transition a newer sample recorded; its
    /// change is then dated at that transition, so no transition predates
    /// the one before it.
    fn transition_ms(self, now: i64, previous_ms: i64) -> i64 {
        if self.sample_fresh {
            now
        } else {
            now.max(previous_ms)
        }
    }

    /// The start an item keeps when it recurs at `start_ms` folded under a
    /// worse item, having last shown `stored`. A change dated by
    /// [`Self::transition_ms`] past the read's own instant starts its new
    /// episode there, so the item later unfolds with that start.
    const fn recurrence_since(self, stored: Option<i64>, start_ms: i64) -> Option<i64> {
        if self.sample_fresh {
            stored
        } else {
            Some(start_ms)
        }
    }
}

/// A family of items a read shows without changing them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unchanged {
    /// Router and daemon items of a sample older than the memory's.
    StaleSample,
    /// Doctor items of a result whose gather overlapped an applied one.
    DoctorResult,
    /// Doctor items of a read with no report and a stale sample.
    NoDoctorReport,
}

impl Unchanged {
    /// The families `reach` may not change.
    fn of(reach: Reach) -> Vec<Self> {
        let mut families = Vec::new();
        if !reach.sample_fresh {
            families.push(Self::StaleSample);
        }
        match reach.doctor {
            DoctorReach::ReadOnly => families.push(Self::DoctorResult),
            DoctorReach::Unavailable if !reach.sample_fresh => {
                families.push(Self::NoDoctorReport);
            }
            DoctorReach::Applies | DoctorReach::Unavailable => {}
        }
        families
    }

    fn covers(self, kind: AttentionKind) -> bool {
        (kind == AttentionKind::DoctorFailure) != (self == Self::StaleSample)
    }
}

#[derive(Debug, Clone)]
struct Entry {
    /// The item as last observed active, `since_ms` already filled.
    item: AttentionItem,
    first_seen_ms: i64,
    last_seen_ms: i64,
    recovered_at_ms: Option<i64>,
    /// Held in the last read but named there by a worse item, so left off
    /// the list without being recovered.
    folded: bool,
}

/// The highest loss totals seen so far, when one of them last rose and the
/// totals that rise was seen with. The counters start at zero with the
/// process, as the memory does.
#[derive(Debug, Default, Clone, Copy)]
struct LossTrack {
    dropped_full: u64,
    dropped_closed: u64,
    write_errors: u64,
    last_rise_ms: Option<i64>,
    rise_totals: [u64; 3],
}

impl LossTrack {
    /// This read's totals with the last rise, recording nothing. A read that
    /// sampled the counters before that rise does not carry it: its totals
    /// must reach the ones the rise was seen with.
    fn peek(self, loss: RecordLoss) -> RecordLoss {
        let saw_rise = totals(loss)
            .iter()
            .zip(self.rise_totals)
            .all(|(sampled, risen)| *sampled >= risen);
        RecordLoss {
            last_rise_ms: self.last_rise_ms.filter(|_| saw_rise),
            ..loss
        }
    }

    /// Records this read's totals and returns them with the last rise. A total
    /// below the highest seen comes from a read that sampled the counters
    /// earlier; it is neither a rise nor a new baseline.
    fn observe(&mut self, loss: RecordLoss, now_ms: i64) -> RecordLoss {
        let rose = loss.dropped_full > self.dropped_full
            || loss.dropped_closed > self.dropped_closed
            || loss.write_errors > self.write_errors;
        self.dropped_full = self.dropped_full.max(loss.dropped_full);
        self.dropped_closed = self.dropped_closed.max(loss.dropped_closed);
        self.write_errors = self.write_errors.max(loss.write_errors);
        if rose {
            self.last_rise_ms = Some(now_ms);
            self.rise_totals = totals(loss);
        }
        RecordLoss {
            last_rise_ms: self.last_rise_ms,
            ..loss
        }
    }
}

impl Store {
    /// Reconciles each observation of the read holding `ticket` and `doctor`
    /// that is newer than the memory's, and returns the read's list.
    fn reconcile_sampled(
        &mut self,
        ticket: SampleTicket,
        inputs: AttentionInputs,
        doctor: DoctorRead,
    ) -> Vec<AttentionItem> {
        let reach = Reach {
            sample_fresh: self.sampled.is_none_or(|newest| newest < ticket),
            doctor: match doctor {
                DoctorRead::Unavailable => DoctorReach::Unavailable,
                DoctorRead::Current(gather)
                    if self.doctor_ended.is_none_or(|ended| ended < gather.began) =>
                {
                    DoctorReach::Applies
                }
                DoctorRead::Current(_) => DoctorReach::ReadOnly,
            },
        };
        let items = self.reconcile(inputs, reach);
        if reach.sample_fresh {
            self.sampled = Some(ticket);
        }
        if let (DoctorReach::Applies, DoctorRead::Current(gather)) = (reach.doctor, doctor) {
            self.doctor_ended = Some(gather.ended);
        }
        items
    }

    fn reconcile(&mut self, mut inputs: AttentionInputs, reach: Reach) -> Vec<AttentionItem> {
        let now = inputs.now_ms;
        inputs.record_loss = if reach.sample_fresh {
            self.loss.observe(inputs.record_loss, now)
        } else {
            self.loss.peek(inputs.record_loss)
        };
        let built = active_items_with_subsumed(&inputs);
        let (changed, unchanged): (Vec<AttentionItem>, Vec<AttentionItem>) = built
            .items
            .into_iter()
            .partition(|item| reach.changes(item.kind));
        let active: Vec<AttentionItem> = changed
            .into_iter()
            .map(|item| self.remember_active(item, now, reach))
            .collect();
        let current: BTreeSet<String> = active.iter().map(|item| item.key.clone()).collect();
        self.fold_subsumed(&built.subsumed, now, reach);
        self.settle_absent(&current, &built.subsumed, reach, now);
        self.evict_past_bound(&current, reach);
        let mut items = active;
        items.extend(
            self.entries
                .iter()
                .filter(|(key, entry)| {
                    reach.changes(entry.item.kind)
                        && !current.contains(*key)
                        && !entry.folded
                        && entry.within_hold(now)
                })
                .map(|(_, entry)| entry.shown()),
        );
        for family in Unchanged::of(reach) {
            let own = unchanged
                .iter()
                .filter(|item| family.covers(item.kind))
                .cloned();
            items.extend(self.unchanged_view(family, own.collect(), now));
        }
        if !reach.sample_fresh {
            items = items.into_iter().map(|item| dated_by(item, now)).collect();
        }
        items
    }

    /// What a read shows for a family of items it may not change. It never
    /// shows a state the memory has moved past, and nothing missing from the
    /// memory reads as recovered:
    ///
    /// - a stale sample's item is shown only while the memory holds it active
    ///   too, with the remembered start;
    /// - a read-only doctor result's own findings are shown, undated;
    /// - a read with no report and a stale sample shows the held doctor items
    ///   as a fresh read with no report would;
    /// - every family shows the memory's recoveries still in their hold,
    ///   unless the read lists that item itself.
    ///
    /// A date after the read's own instant is never shown.
    fn unchanged_view(
        &self,
        family: Unchanged,
        own: Vec<AttentionItem>,
        now: i64,
    ) -> Vec<AttentionItem> {
        let mut shown: Vec<AttentionItem> = match family {
            Unchanged::StaleSample => own
                .into_iter()
                .filter_map(|item| {
                    let held = self
                        .entries
                        .get(&item.key)
                        .filter(|entry| entry.recovered_at_ms.is_none() && !entry.folded)?;
                    Some(AttentionItem {
                        since_ms: held.item.since_ms,
                        ..item
                    })
                })
                .collect(),
            Unchanged::DoctorResult => own
                .into_iter()
                .map(|item| AttentionItem {
                    since_ms: None,
                    recovered_at_ms: None,
                    ..item
                })
                .collect(),
            Unchanged::NoDoctorReport => Vec::new(),
        };
        let listed: BTreeSet<String> = shown.iter().map(|item| item.key.clone()).collect();
        let remembered = self
            .entries
            .iter()
            .filter(|(key, entry)| {
                family.covers(entry.item.kind) && !entry.folded && !listed.contains(*key)
            })
            .filter_map(|(_, entry)| match entry.recovered_at_ms {
                Some(at_ms) => {
                    (at_ms <= now && now - at_ms <= FORGET_AFTER_MS).then(|| entry.shown())
                }
                None => (family == Unchanged::NoDoctorReport
                    && now - entry.last_seen_ms <= FORGET_AFTER_MS)
                    .then(|| entry.item.clone()),
            });
        shown.extend(remembered);
        shown.into_iter().map(|item| dated_by(item, now)).collect()
    }

    /// Stores an active item, keeping its first-seen time and its start
    /// across reads while every other field follows this read, and returns it
    /// with `since_ms`. An item still unrecovered keeps the start it was
    /// first listed with, so a native start that a later read reports a
    /// millisecond off, or re-dated, never moves it.
    fn remember_active(
        &mut self,
        mut item: AttentionItem,
        now: i64,
        reach: Reach,
    ) -> AttentionItem {
        let stored = self.entries.get(&item.key);
        let held = stored.filter(|entry| entry.recovered_at_ms.is_none());
        let first_seen_ms = match held {
            Some(entry) => entry.first_seen_ms,
            None => stored
                .and_then(|entry| entry.recovered_at_ms)
                .map_or(now, |at_ms| reach.transition_ms(now, at_ms)),
        };
        let last_seen_ms = stored.map_or(now, |entry| {
            reach.transition_ms(now, entry.last_seen_ms.max(first_seen_ms))
        });
        let held_since = held.and_then(|entry| entry.item.since_ms);
        item.since_ms = if has_native_since(item.kind) {
            held_since.or(item.since_ms).or(Some(first_seen_ms))
        } else {
            Some(first_seen_ms)
        };
        let crowded = stored.is_none() && self.entries.len() >= MAX_ENTRIES;
        if crowded && !reach.maintains(item.kind) {
            return item;
        }
        self.entries.insert(
            item.key.clone(),
            Entry {
                item: item.clone(),
                first_seen_ms,
                last_seen_ms,
                recovered_at_ms: None,
                folded: false,
            },
        );
        item
    }

    /// Hides the stored items this read left out because a worse item names
    /// them. Their condition still holds, so they are not recovered: one
    /// shown recovered has returned, and recovers anew once it clears.
    fn fold_subsumed(&mut self, subsumed: &BTreeSet<String>, now: i64, reach: Reach) {
        for key in subsumed {
            let Some(entry) = self
                .entries
                .get_mut(key)
                .filter(|entry| reach.changes(entry.item.kind))
            else {
                continue;
            };
            if let Some(at_ms) = entry.recovered_at_ms.take() {
                entry.first_seen_ms = reach.transition_ms(now, at_ms);
                entry.item.since_ms =
                    reach.recurrence_since(entry.item.since_ms, entry.first_seen_ms);
            }
            entry.folded = true;
            entry.last_seen_ms = reach.transition_ms(now, entry.last_seen_ms);
        }
    }

    /// Marks stored items neither active nor folded in this read as
    /// recovered, holds doctor items while the doctor report is unavailable,
    /// and forgets what has outlived its hold. Items this read may not change
    /// are left as they are, and only a read that maintains an item forgets
    /// it.
    fn settle_absent(
        &mut self,
        current: &BTreeSet<String>,
        subsumed: &BTreeSet<String>,
        reach: Reach,
        now: i64,
    ) {
        let coverage = reach.coverage();
        self.entries.retain(|key, entry| {
            if current.contains(key) || subsumed.contains(key) || !reach.changes(entry.item.kind) {
                return true;
            }
            let held = coverage == DoctorCoverage::Unavailable
                && entry.item.kind == AttentionKind::DoctorFailure
                && entry.recovered_at_ms.is_none();
            if held {
                return now - entry.last_seen_ms <= FORGET_AFTER_MS;
            }
            entry.folded = false;
            let cleared_at = reach.transition_ms(now, entry.episode_mark_ms());
            entry.recovered_at_ms.get_or_insert(cleared_at);
            !reach.maintains(entry.item.kind) || entry.within_hold(now)
        });
    }

    /// Drops the stalest entries past `MAX_ENTRIES` among those this read may
    /// maintain: entries not active in this read go first, oldest last change
    /// first. The store was within the bound before the read, the read adds
    /// only entries it may change, and one that may not maintain them adds
    /// none at the bound, so they always suffice.
    fn evict_past_bound(&mut self, current: &BTreeSet<String>, reach: Reach) {
        let excess = self.entries.len().saturating_sub(MAX_ENTRIES);
        if excess == 0 {
            return;
        }
        let mut order: Vec<(bool, i64, String)> = self
            .entries
            .iter()
            .filter(|(_, entry)| reach.maintains(entry.item.kind))
            .map(|(key, entry)| {
                let changed = entry.recovered_at_ms.unwrap_or(entry.last_seen_ms);
                (current.contains(key), changed, key.clone())
            })
            .collect();
        order.sort_unstable();
        for (_, _, key) in order.into_iter().take(excess) {
            self.entries.remove(&key);
        }
    }
}

impl Entry {
    /// Whether a recovered entry is still within its hold at `now`. An
    /// unrecovered one always is.
    fn within_hold(&self, now: i64) -> bool {
        self.recovered_at_ms
            .is_none_or(|at_ms| now - at_ms <= FORGET_AFTER_MS)
    }

    /// The latest instant the current episode records: its start or its
    /// last sighting, whichever is later.
    fn episode_mark_ms(&self) -> i64 {
        let since = self.item.since_ms.unwrap_or(i64::MIN);
        self.last_seen_ms.max(self.first_seen_ms).max(since)
    }

    fn shown(&self) -> AttentionItem {
        match self.recovered_at_ms {
            Some(at_ms) => self.item.clone().into_recovered(at_ms),
            None => self.item.clone(),
        }
    }
}

const fn totals(loss: RecordLoss) -> [u64; 3] {
    [loss.dropped_full, loss.dropped_closed, loss.write_errors]
}

/// `item` without a date after `now`.
fn dated_by(item: AttentionItem, now: i64) -> AttentionItem {
    AttentionItem {
        since_ms: item.since_ms.filter(|at_ms| *at_ms <= now),
        recovered_at_ms: item.recovered_at_ms.filter(|at_ms| *at_ms <= now),
        ..item
    }
}

/// Whether the builder's `since_ms` is the condition's own start. A loss
/// item's builder since is the latest rise, so a run of rises would otherwise
/// look newer on every rise.
const fn has_native_since(kind: AttentionKind) -> bool {
    !matches!(kind, AttentionKind::RecordsDropped)
}

#[cfg(test)]
#[path = "attention_memory_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "attention_order_tests.rs"]
mod order_tests;

#[cfg(test)]
#[path = "attention_mixed_tests.rs"]
mod mixed_tests;
