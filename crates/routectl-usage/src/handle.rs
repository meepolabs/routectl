//! The Clone producer handle plus shared health counters.
//!
//! `UsageHandle` is the only surface request handlers touch. It is
//! `Clone` (cheap -- a few `Arc`s and a bounded `Sender`), and its sole
//! hot-path method, [`UsageHandle::try_send`], never blocks, never
//! awaits, and never panics. When the bounded channel is full or closed the
//! record is dropped and the counter for that cause is bumped. Either way the
//! caller returns immediately.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tokio::sync::mpsc::Sender;

use crate::account_reading::AccountReadingRow;
use crate::capability_address::AddressBook;
use crate::capability_event::CapabilityEvent;
use crate::record::UsageRecord;
use crate::writer::WriterMessage;

/// Shared, lock-free health counters. The producer side bumps
/// `enqueued` / `dropped_full` / `dropped_closed`; the consumer thread bumps the persist /
/// error / prune counters. The counters are relaxed snapshots for
/// observability. `handling_message` is the exception: the shutdown drain
/// reads it to count the message the consumer has in hand. The address book
/// rides along because it is shared by the same two sides.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct UsageCounters {
    enqueued: AtomicU64,
    dropped_full: AtomicU64,
    /// Records the channel refused because it was CLOSED: the writer is gone
    /// (shutting down, or never started). Kept apart from `dropped_full`
    /// because full is load and closed is teardown, and a closed drop is never
    /// persisted as a gap row: a closed channel has no writer left to persist
    /// anything.
    dropped_closed: AtomicU64,
    persisted: AtomicU64,
    write_errors: AtomicU64,
    prune_errors: AtomicU64,
    capability_events_enqueued: AtomicU64,
    /// Capability events the writer dropped because a committed clear of the same
    /// key had already superseded them: an operator purge, or any other durable
    /// `cleared` row, including a live-traffic or probe clear. Also those learned
    /// before their provider entry got another address.
    ///
    /// Expected to be zero on a daemon that never clears a key, and small on one
    /// that does: it counts genuinely delayed metadata from before the clear, not
    /// failures. A LARGE value means events are queueing for long enough to
    /// straddle clears, which is a throughput signal rather than a correctness
    /// one -- the drop itself is the protection working.
    capability_events_superseded: AtomicU64,
    /// Capability writes the channel refused because it was FULL: the writer is
    /// alive but behind, so the row never reached it.
    ///
    /// Distinct from the unavailable counter below, and the distinction is not
    /// cosmetic: full is LOAD and closed is TEARDOWN, so an operator reading a
    /// nonzero value needs to know which. Both mean the same thing for
    /// capability-persistence health -- the row is not on disk -- so both are read
    /// by it, but labelling a closed channel as full would misreport a shutting-down
    /// daemon as a saturated one.
    capability_events_dropped_full: AtomicU64,
    /// Capability writes the channel refused because it was CLOSED: the writer is
    /// gone (shutting down, or never started).
    ///
    /// Its own counter rather than a second meaning for the full one, for the reason
    /// above. Counted for every capability-write class alike -- best-effort events,
    /// acknowledged single events, and acknowledged batches (a purge, a canary clear,
    /// a boot tombstone) -- because capability-persistence health asks one question
    /// of all of them and a class whose refusal went uncounted would be invisible
    /// to it.
    capability_writer_unavailable: AtomicU64,
    capability_events_persisted: AtomicU64,
    /// Account-reading history counters, one unit per observation sent (one
    /// message, however many rows it carries). A reading the sender holds back
    /// because it could change nothing is not counted. Kept apart from the request
    /// and capability counters: history is best effort, and its loss must
    /// neither read as ledger loss nor suspend capability pre-flight.
    account_readings_enqueued: AtomicU64,
    account_readings_dropped_full: AtomicU64,
    account_readings_dropped_closed: AtomicU64,
    account_readings_persisted: AtomicU64,
    account_readings_write_errors: AtomicU64,
    /// Set while the consumer holds a message it took off the channel and has
    /// not finished handling. The channel frees a message's slot when the
    /// consumer receives it, so the queue depth alone cannot see that message.
    handling_message: AtomicBool,
    addresses: AddressBook,
}

impl UsageCounters {
    /// The provider addresses handed to the writer.
    pub(crate) const fn addresses(&self) -> &AddressBook {
        &self.addresses
    }

    /// Records accepted into the channel by `try_send`.
    pub fn enqueued(&self) -> u64 {
        self.enqueued.load(Ordering::Relaxed)
    }

    /// Records dropped because the bounded channel was full.
    pub fn dropped_full(&self) -> u64 {
        self.dropped_full.load(Ordering::Relaxed)
    }

    /// Records dropped because the channel was closed (writer gone).
    pub fn dropped_closed(&self) -> u64 {
        self.dropped_closed.load(Ordering::Relaxed)
    }

    /// Rows successfully persisted by the consumer thread.
    pub fn persisted(&self) -> u64 {
        self.persisted.load(Ordering::Relaxed)
    }

    /// Write failures (INSERT errors, degraded/no-DB drops) seen by the
    /// consumer thread.
    pub fn write_errors(&self) -> u64 {
        self.write_errors.load(Ordering::Relaxed)
    }

    /// Startup-prune failures (best-effort; never blocks serving).
    pub fn prune_errors(&self) -> u64 {
        self.prune_errors.load(Ordering::Relaxed)
    }

    /// Capability events accepted into the channel by
    /// `try_send_capability_event`.
    pub fn capability_events_enqueued(&self) -> u64 {
        self.capability_events_enqueued.load(Ordering::Relaxed)
    }

    /// Capability events dropped because the bounded channel was full or
    /// closed.
    pub fn capability_events_dropped_full(&self) -> u64 {
        self.capability_events_dropped_full.load(Ordering::Relaxed)
    }

    /// Capability-event rows successfully persisted by the consumer thread.
    /// Capability events dropped as superseded by a committed clear of the same
    /// key. See the field's own note on how to read a nonzero value.
    pub fn capability_events_superseded(&self) -> u64 {
        self.capability_events_superseded.load(Ordering::Relaxed)
    }

    pub fn capability_events_persisted(&self) -> u64 {
        self.capability_events_persisted.load(Ordering::Relaxed)
    }

    /// Capability writes refused because the writer channel was CLOSED. See the
    /// field's own note for why this is not the full counter.
    pub fn capability_writer_unavailable(&self) -> u64 {
        self.capability_writer_unavailable.load(Ordering::Relaxed)
    }

    /// Account-reading observations accepted into the channel.
    pub fn account_readings_enqueued(&self) -> u64 {
        self.account_readings_enqueued.load(Ordering::Relaxed)
    }

    /// Account-reading observations dropped because the channel was full.
    pub fn account_readings_dropped_full(&self) -> u64 {
        self.account_readings_dropped_full.load(Ordering::Relaxed)
    }

    /// Account-reading observations dropped because the channel was closed.
    pub fn account_readings_dropped_closed(&self) -> u64 {
        self.account_readings_dropped_closed.load(Ordering::Relaxed)
    }

    /// Account-reading observations the writer handled: stored, or found
    /// already covered by their slot's rows.
    pub fn account_readings_persisted(&self) -> u64 {
        self.account_readings_persisted.load(Ordering::Relaxed)
    }

    /// Account-reading observations the writer dropped: no connection, or a
    /// failed write that rolled back every row of the observation.
    pub fn account_readings_write_errors(&self) -> u64 {
        self.account_readings_write_errors.load(Ordering::Relaxed)
    }

    /// True while the consumer is handling a message it already took off the
    /// channel.
    pub fn is_handling_message(&self) -> bool {
        self.handling_message.load(Ordering::Acquire)
    }

    /// Mark a received message as in hand until the returned guard drops,
    /// including when its handling unwinds.
    pub(crate) fn begin_handling_message(&self) -> HandlingMessage<'_> {
        self.handling_message.store(true, Ordering::Release);
        HandlingMessage { counters: self }
    }

    pub(crate) fn incr_account_readings_enqueued(&self) {
        self.account_readings_enqueued
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_account_readings_dropped_full(&self) -> u64 {
        self.account_readings_dropped_full
            .fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn incr_account_readings_dropped_closed(&self) -> u64 {
        self.account_readings_dropped_closed
            .fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn incr_account_readings_persisted(&self) {
        self.account_readings_persisted
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_account_readings_write_errors(&self) -> u64 {
        self.account_readings_write_errors
            .fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn incr_enqueued(&self) {
        self.enqueued.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_dropped_full(&self) -> u64 {
        self.dropped_full.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn incr_dropped_closed(&self) -> u64 {
        self.dropped_closed.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn incr_persisted(&self) {
        self.persisted.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_write_errors(&self) -> u64 {
        self.write_errors.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn incr_prune_errors(&self) {
        self.prune_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_capability_events_enqueued(&self) {
        self.capability_events_enqueued
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_capability_events_superseded(&self) {
        self.capability_events_superseded
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_capability_events_dropped_full(&self) -> u64 {
        self.capability_events_dropped_full
            .fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn incr_capability_events_persisted(&self) {
        self.capability_events_persisted
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn incr_capability_writer_unavailable(&self) -> u64 {
        self.capability_writer_unavailable
            .fetch_add(1, Ordering::Relaxed)
    }
}

/// Clears [`UsageCounters::is_handling_message`] when dropped.
pub struct HandlingMessage<'a> {
    counters: &'a UsageCounters,
}

impl Drop for HandlingMessage<'_> {
    fn drop(&mut self) {
        self.counters
            .handling_message
            .store(false, Ordering::Release);
    }
}

/// WARN about overflow drops at most this often (every Nth drop). The
/// first drop always warns; thereafter every `DROP_WARN_INTERVAL`-th
/// drop warns. Keeps a wedged or saturated channel from flooding logs.
const DROP_WARN_INTERVAL: u64 = 1024;

/// The cheap, `Clone` producer handle wired into request handlers.
///
/// Holds the bounded `Sender` and the shared counters. Cloning is cheap; clone freely into per-request
/// state.
#[derive(Clone)]
pub struct UsageHandle {
    sender: Sender<WriterMessage>,
    counters: Arc<UsageCounters>,
}

impl UsageHandle {
    pub(crate) const fn new(sender: Sender<WriterMessage>, counters: Arc<UsageCounters>) -> Self {
        Self { sender, counters }
    }

    /// Hand a record to the writer without ever blocking, awaiting, or
    /// panicking.
    ///
    /// Returns immediately in every case. When the bounded channel is full
    /// the record is dropped and the full counter is bumped; when it is already closed the record
    /// is dropped and the closed counter is bumped. Each cause has its own
    /// rate-limited WARN. Safe to call from any context, including a `Drop`
    /// impl.
    pub fn try_send(&self, record: UsageRecord) {
        match self
            .sender
            .try_send(WriterMessage::request(Box::new(record)))
        {
            Ok(()) => self.counters.incr_enqueued(),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => self.note_overflow_drop(),
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                self.note_writer_closed_drop();
            }
        }
    }

    /// Hand a capability event to the writer without ever blocking,
    /// awaiting, or panicking. Mirrors [`UsageHandle::try_send`]: a full or
    /// closed channel drops the event with its own counter and rate-limited
    /// WARN. Routing never depends on this landing -- it is best-effort; the
    /// warm-rebuild replayer tolerates the gap.
    /// Hand a capability event to the writer, stamped with the registry
    /// generation that produced it.
    ///
    /// THE only way to enqueue a capability event. There is deliberately no
    /// generation-free wrapper: an unstamped event would default to a generation
    /// older than every boundary, so the writer would drop it -- silently losing
    /// a real observation. Requiring the argument makes the caller state which
    /// generation the event belongs to.
    ///
    /// Best effort like every usage write (a full or closed channel drops with
    /// a counter).
    /// The generation is transient sequencing: the writer drops the event if a
    /// boundary batch has since committed at a NEWER generation, because such
    /// an event predates that boundary and would otherwise be replayed after
    /// its tombstone -- restoring state the boundary evicted. Nothing about the
    /// generation is persisted.
    pub fn try_send_capability_event_in_generation(&self, event: CapabilityEvent, generation: u64) {
        self.try_send_capability_event_at(event, generation, 0);
    }

    /// [`Self::try_send_capability_event_in_generation`] carrying the event's own
    /// INCARNATION, so the writer can drop it if a committed clear of the same
    /// key has since superseded it. Every producer that has an incarnation
    /// passes it; zero means "no per-key ordering claim", which the floor treats
    /// as superseded by any committed clear of the key.
    pub fn try_send_capability_event_at(
        &self,
        event: CapabilityEvent,
        generation: u64,
        incarnation: u64,
    ) {
        match self.sender.try_send(WriterMessage::capability_event(
            event,
            crate::writer::EventStamp {
                generation,
                incarnation,
            },
        )) {
            Ok(()) => self.counters.incr_capability_events_enqueued(),
            // FULL and CLOSED are counted SEPARATELY, on the one shared classifier
            // below: the two are load versus teardown, and capability-persistence
            // health reads both while an operator needs to tell them apart.
            Err(refusal) => self.note_capability_refusal(&refusal),
        }
    }

    /// Hand one account-meter observation's history rows to the writer
    /// without ever blocking, awaiting, or panicking.
    ///
    /// Best effort: a full or closed channel drops the observation and counts
    /// it on its own counter, and the caller's in-memory reading stands either
    /// way. The writer handles the rows in one transaction, so history never
    /// holds part of an observation.
    ///
    /// Nothing is logged here, because the log sink can wait: the caller calls
    /// [`RefusedAccountReadings::warn`] once it holds no lock.
    pub fn try_send_account_readings(
        &self,
        rows: Vec<AccountReadingRow>,
    ) -> Result<(), RefusedAccountReadings> {
        let (prior, channel_state) =
            match self.sender.try_send(WriterMessage::account_readings(rows)) {
                Ok(()) => {
                    self.counters.incr_account_readings_enqueued();
                    return Ok(());
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    (self.counters.incr_account_readings_dropped_full(), "full")
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => (
                    self.counters.incr_account_readings_dropped_closed(),
                    "closed",
                ),
            };
        Err(RefusedAccountReadings {
            prior,
            channel_state,
        })
    }

    /// The producer end of the writer channel. Crate-internal so the
    /// acknowledged capability batch can send its own message variant
    /// without duplicating the handle's construction.
    pub(crate) const fn sender(&self) -> &Sender<WriterMessage> {
        &self.sender
    }

    /// Read-only view of the shared health counters.
    #[doc(hidden)]
    pub const fn counters(&self) -> &Arc<UsageCounters> {
        &self.counters
    }

    fn note_overflow_drop(&self) {
        let prior = self.counters.incr_dropped_full();
        if prior == 0 || (prior + 1).is_multiple_of(DROP_WARN_INTERVAL) {
            tracing::warn!(
                target: "routectl_usage::handle",
                dropped_total = prior + 1,
                "usage channel full -- dropping record (capture lags writer)"
            );
        }
    }

    /// Count and (bounded) warn about a record refused by a CLOSED channel.
    fn note_writer_closed_drop(&self) {
        let prior = self.counters.incr_dropped_closed();
        if prior == 0 || (prior + 1).is_multiple_of(DROP_WARN_INTERVAL) {
            tracing::warn!(
                target: "routectl_usage::handle",
                dropped_total = prior + 1,
                "usage writer channel closed -- dropping record (writer stopped)"
            );
        }
    }

    /// Classify and count ONE refused capability write, by the channel's own
    /// reason, and (bounded) warn about it.
    ///
    /// THE single classifier for every capability-write class -- best-effort events,
    /// acknowledged single events, and acknowledged batches -- and that is the whole
    /// point of it being one function: capability-persistence health reads these
    /// counters, so a class whose refusal went uncounted, or landed on the wrong
    /// counter, would be invisible to the gate. A second copy per call site is
    /// exactly how one of three classes comes to be missed.
    ///
    /// `Full` means the writer is alive but behind; `Closed` means it is gone. Both
    /// mean the row is not on disk, which is what health asks -- but they are
    /// different operator situations, so they are counted apart.
    ///
    /// Generic over the refused message type because the three call sites send three
    /// different payloads and none of them is inspected here; only the variant is.
    pub(crate) fn note_capability_refusal<T>(
        &self,
        refusal: &tokio::sync::mpsc::error::TrySendError<T>,
    ) {
        match refusal {
            tokio::sync::mpsc::error::TrySendError::Full(_) => {
                self.note_capability_event_overflow_drop();
            }
            tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                self.note_capability_writer_unavailable();
            }
        }
    }

    /// Count and (bounded) warn about a capability write refused by a CLOSED
    /// channel: the writer is shutting down or was never started.
    fn note_capability_writer_unavailable(&self) {
        let prior = self.counters.incr_capability_writer_unavailable();
        if prior == 0 || (prior + 1).is_multiple_of(DROP_WARN_INTERVAL) {
            tracing::warn!(
                target: "routectl_usage::handle",
                unavailable_total = prior + 1,
                "usage writer channel closed -- dropping capability write (no durable \
                 capability persistence)"
            );
        }
    }

    /// Count and (bounded) warn about a capability write refused by a FULL channel.
    fn note_capability_event_overflow_drop(&self) {
        let prior = self.counters.incr_capability_events_dropped_full();
        if prior == 0 || (prior + 1).is_multiple_of(DROP_WARN_INTERVAL) {
            tracing::warn!(
                target: "routectl_usage::handle",
                dropped_total = prior + 1,
                "usage channel full -- dropping capability event (capture lags writer)"
            );
        }
    }
}

/// An account-reading observation the writer's channel refused: dropped and
/// counted, not yet logged.
#[derive(Debug)]
#[must_use = "a refused observation is logged only by calling `warn`"]
pub struct RefusedAccountReadings {
    /// The cause's counter before this drop.
    prior: u64,
    channel_state: &'static str,
}

impl RefusedAccountReadings {
    /// Log the drop: the first of its cause, then every
    /// `DROP_WARN_INTERVAL`-th.
    pub fn warn(&self) {
        if self.prior == 0 || (self.prior + 1).is_multiple_of(DROP_WARN_INTERVAL) {
            tracing::warn!(
                target: "routectl_usage::handle",
                channel_state = self.channel_state,
                dropped_total = self.prior + 1,
                "usage channel refused account reading history -- dropping observation"
            );
        }
    }
}
