//! The off-hot-path bounded writer task.
//!
//! A dedicated OS thread owns the (blocking) `rusqlite` connection and is
//! the single writer to the usage DB. It receives `UsageRecord`s over a
//! bounded `tokio::sync::mpsc` channel via `blocking_recv` -- so the
//! blocking SQLite writes never run on a tokio runtime worker, and the
//! async producer side never blocks. A DB failure degrades the subsystem
//! (log + count + keep draining) rather than crashing the proxy. On
//! shutdown the sender is dropped, the thread drains the already-queued
//! rows under a bounded deadline, and the thread is joined.

#![expect(
    clippy::redundant_pub_crate,
    reason = "this module is private, so a crate-wide visibility reads as \
              redundant -- but the acknowledged capability paths and this \
              crate's own tests have to name the transport envelope and the \
              writer state, and widening either to `pub` would publish the \
              actor's connection"
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use tokio::sync::mpsc;

use crate::cache_writes::cache_write_columns;
use crate::capability_address::store_addresses;
use crate::capability_event::{CapabilityEvent, insert_capability_event};
use crate::db::{self, OpenError, UsageDb};
use crate::handle::{UsageCounters, UsageHandle};
use crate::ledger_gap::GapTracker;
use crate::record::UsageRecord;
use crate::retention::{self, PruneOutcome};
use crate::speculative_clear::{SpeculativeClear, Stopped, Turn};

/// A message on the producer -> writer channel, as an OPAQUE envelope.
///
/// Nameable from outside the crate (a test supplying its own channel has to
/// spell the item type) but neither constructible nor inspectable there: the
/// payload vocabulary and every payload type are crate-private. That asymmetry
/// is deliberate. This channel is the actor's transport, and a downstream crate
/// able to build a variant could forge any write the writer performs --
/// including an acknowledged boundary batch, which evicts routing state. A type
/// that can be named costs nothing; a type that can be built hands out the
/// writer's authority.
pub struct WriterMessage(WriterCommand);

impl WriterMessage {
    /// Wrap a command for transport.
    const fn new(command: WriterCommand) -> Self {
        Self(command)
    }

    /// Unwrap the command on the writer thread.
    fn into_command(self) -> WriterCommand {
        self.0
    }
}

/// What a [`WriterMessage`] actually asks the writer to do. One channel, one
/// actor, one SQLite connection serves every row kind -- the command selects the
/// destination table. The `UsageRecord` is boxed so the variants stay close in
/// size (the record dwarfs a capability event), keeping the channel's per-slot
/// footprint small.
enum WriterCommand {
    /// A usage-accounting row bound for the `requests` table.
    Request(Box<UsageRecord>),
    /// A capability event bound for the unified `capability_events` ledger,
    /// stamped with the registry generation that produced it.
    ///
    /// The generation is transient in-memory sequencing: the writer drops an
    /// event older than the generation a boundary batch has committed, because
    /// such an event predates the boundary and, appended after the tombstone,
    /// would restore on the next boot exactly the state the boundary evicted.
    /// Nothing about it is persisted.
    CapabilityEvent(CapabilityEvent, EventStamp),
    /// ONE capability event whose outcome is reported back to the sender.
    ///
    /// Same destination and same admission checks as
    /// [`Self::CapabilityEvent`]; the difference is only that the caller LEARNS
    /// whether the row landed. That exists for one consumer: a field verdict's
    /// pre-flight eligibility may advance only once its event write is durable,
    /// so the router needs the acknowledgment rather than a best-effort send.
    ///
    /// NOT the batch variant below, and the distinction is load-bearing: this
    /// carries one ordinary event, so it must pass the boundary-generation check
    /// and the per-key purge floor exactly as a best-effort event does. The batch
    /// ESTABLISHES a boundary and raises floors, which an ordinary event has no
    /// business doing.
    AcknowledgedCapabilityEvent(crate::capability_ack::AcknowledgedCapabilityEvent),
    /// An ACKNOWLEDGED batch of capability events, committed in one
    /// transaction and reported back to the sender.
    ///
    /// Unlike every other variant this one is not best effort: the batch
    /// carries a boundary tombstone plus the entries that must survive past
    /// it, so a partial application would evict live routing state. See the
    /// `capability_batch` module for the acknowledged-commit contract.
    CapabilityBatch(crate::capability_batch::CapabilityBatch),
    /// One account-meter observation's history rows, stored under the slot
    /// rule together or not at all. Best effort: the outcome is counted, never reported back.
    AccountReadings(Vec<crate::account_reading::AccountReadingRow>),
    /// Nothing to write itself: wakes the writer to store the address changes
    /// waiting in the shared address book.
    AddressesChanged,
}

impl WriterMessage {
    /// A usage-accounting row.
    pub(crate) const fn request(record: Box<UsageRecord>) -> Self {
        Self::new(WriterCommand::Request(record))
    }

    /// A unified-ledger capability event, stamped with its producing generation.
    pub(crate) const fn capability_event(event: CapabilityEvent, stamp: EventStamp) -> Self {
        Self::new(WriterCommand::CapabilityEvent(event, stamp))
    }

    /// One capability event whose outcome is reported back to the sender.
    pub(crate) const fn acknowledged_capability_event(
        command: crate::capability_ack::AcknowledgedCapabilityEvent,
    ) -> Self {
        Self::new(WriterCommand::AcknowledgedCapabilityEvent(command))
    }

    /// An acknowledged atomic capability-event batch.
    pub(crate) const fn capability_batch(batch: crate::capability_batch::CapabilityBatch) -> Self {
        Self::new(WriterCommand::CapabilityBatch(batch))
    }

    /// One account-meter observation's history rows.
    pub(crate) const fn account_readings(
        rows: Vec<crate::account_reading::AccountReadingRow>,
    ) -> Self {
        Self::new(WriterCommand::AccountReadings(rows))
    }

    /// A wake-up for pending address changes.
    pub(crate) const fn addresses_changed() -> Self {
        Self::new(WriterCommand::AddressesChanged)
    }
}

/// Bounded capacity of the producer -> writer channel. Sized to absorb a
/// short burst without back-pressuring callers; overflow drops a row
/// rather than blocking the hot path.
pub const CHANNEL_CAPACITY: usize = 2048;

/// Upper bound on how long shutdown waits for the consumer thread to
/// drain queued rows before abandoning them. Keeps a wedged DB from
/// hanging daemon shutdown.
const SHUTDOWN_DRAIN_DEADLINE: Duration = Duration::from_secs(5);

/// How [`UsageWriter::shutdown`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownOutcome {
    /// The consumer thread finished: every queued row was handled before the
    /// drain deadline. A writer that never had a consumer thread (the degraded
    /// form built when the thread could not be spawned) also reports this,
    /// because it has nothing to drain.
    Drained,
    /// The drain deadline passed first. The consumer thread is left detached;
    /// any row it had not handled yet may never be written.
    TimedOut {
        /// What the writer saw queued when the deadline passed.
        queue: QueueAtDeadline,
    },
    /// The consumer thread panicked. Rows still queued were lost.
    Panicked,
}

/// What a timed-out drain left queued, as the writer saw it at the deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueAtDeadline {
    /// Producers were still attached, nothing was queued and the writer held
    /// no message it had not finished: no row was lost.
    Empty,
    /// This many writer messages were not written: those still queued plus
    /// the one the writer was handling, if any. It counts messages, not rows:
    /// a batch or an account-readings message counts once.
    Abandoned(u64),
    /// No producer was attached to read the queue depth, so rows may have
    /// been abandoned.
    Unknown,
}

/// Log an ERROR about write failures at most this often (every Nth
/// error), in addition to the always-logged degraded-state transition.
const WRITE_ERROR_LOG_INTERVAL: u64 = 1024;

/// Shutdown handle for the writer subsystem. Not `Clone` -- the daemon
/// owns exactly one and calls [`UsageWriter::shutdown`] once on teardown.
///
/// When the consumer thread could not be spawned the writer is
/// constructed in a degraded form (`done`/`join` are `None`); both
/// `shutdown` and `Drop` then no-op.
pub struct UsageWriter {
    sender: Option<mpsc::Sender<WriterMessage>>,
    /// Observes the channel after `sender` is dropped, without keeping it open,
    /// so a timed-out drain can say whether producers were still attached and
    /// how many messages it left queued.
    queue_view: Option<mpsc::WeakSender<WriterMessage>>,
    done: Option<std::sync::mpsc::Receiver<()>>,
    join: Option<std::thread::JoinHandle<()>>,
    counters: Arc<UsageCounters>,
    drain_deadline: Duration,
}

impl UsageWriter {
    /// Start a writer that consumes an ALREADY-CREATED channel, returning the writer
    /// and the counters it shares with the handle the caller built over the sender.
    ///
    /// # Why this seam exists
    ///
    /// A deterministic test of "the row has not committed yet" needs the writer's
    /// scheduling under the test's control, and the only honest way to get that is to
    /// hold the receiving end until the test is ready. `start` creates the channel
    /// itself, so it cannot be parked from outside; this takes the receiver instead.
    ///
    /// Everything downstream is the PRODUCTION path -- the same `run_writer`, the same
    /// boundary-generation check, the same purge floors, the same inserts -- so a test
    /// over it is a test of real durability rather than of a stand-in. Only when the
    /// thread begins consuming is the caller's.
    ///
    /// `cfg(any(test, feature = "test-utils"))`: a release build cannot reach it, so no
    /// deployment can start a writer over a channel it does not own.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn start_over_channel(
        db_path: PathBuf,
        retention_days: u32,
        rx: mpsc::Receiver<WriterMessage>,
        counters: Arc<UsageCounters>,
    ) -> Self {
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let thread_counters = Arc::clone(&counters);
        let join = std::thread::Builder::new()
            .name("routectl-usage-writer".to_string())
            .spawn(move || {
                run_writer(db::open(&db_path), retention_days, rx, thread_counters);
                let _ = done_tx.send(());
            })
            .expect("a test fixture must be able to spawn the writer thread");
        Self {
            // No sender: the caller owns the producing end, so this writer cannot
            // close the channel from its side and `shutdown` waits on the drain
            // signal alone.
            sender: None,
            queue_view: None,
            done: Some(done_rx),
            join: Some(join),
            counters,
            drain_deadline: SHUTDOWN_DRAIN_DEADLINE,
        }
    }

    /// Start the writer subsystem.
    ///
    /// Opens the DB at `db_path` (degrading to a no-DB drain loop if the
    /// open fails -- construction never hard-fails), runs the one-shot
    /// startup retention prune, spawns the dedicated consumer thread, and
    /// returns the `Clone` [`UsageHandle`] for callers plus this shutdown
    /// handle.
    pub fn start(db_path: PathBuf, capacity: usize, retention_days: u32) -> (UsageHandle, Self) {
        Self::spawn(move || db::open(&db_path), capacity, retention_days)
    }

    /// Start the writer subsystem over an open that already ran.
    ///
    /// Like [`Self::start`], except that a failed open is final: the writer
    /// reports it and drops records, and never opens the ledger itself.
    pub fn start_opened(
        opened: Result<UsageDb, OpenError>,
        capacity: usize,
        retention_days: u32,
    ) -> (UsageHandle, Self) {
        Self::spawn(move || opened, capacity, retention_days)
    }

    /// Spawn the consumer thread; `open` runs on it.
    fn spawn(
        open: impl FnOnce() -> Result<UsageDb, OpenError> + Send + 'static,
        capacity: usize,
        retention_days: u32,
    ) -> (UsageHandle, Self) {
        let counters = Arc::new(UsageCounters::default());
        let (tx, rx) = mpsc::channel::<WriterMessage>(capacity.max(1));
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        let thread_counters = Arc::clone(&counters);
        let spawn_result = std::thread::Builder::new()
            .name("routectl-usage-writer".to_string())
            .spawn(move || {
                run_writer(open(), retention_days, rx, thread_counters);
                let _ = done_tx.send(());
            });

        let join = match spawn_result {
            Ok(join) => join,
            Err(err) => {
                counters.incr_write_errors();
                tracing::error!(
                    target: "routectl_usage::writer",
                    error = %err,
                    "usage writer thread spawn failed -- running degraded (records will be dropped)"
                );
                return Self::degraded(tx, counters);
            }
        };

        let handle = UsageHandle::new(tx.clone(), Arc::clone(&counters));
        let writer = Self {
            queue_view: Some(tx.downgrade()),
            sender: Some(tx),
            done: Some(done_rx),
            join: Some(join),
            counters,
            drain_deadline: SHUTDOWN_DRAIN_DEADLINE,
        };
        (handle, writer)
    }

    /// Build a degraded handle/writer pair with no consumer thread.
    ///
    /// Used when the OS refuses to spawn the writer thread. The handle's
    /// `try_send` accepts-and-drops (the receiver `rx` was already moved
    /// into the failed spawn closure and dropped, so the channel is
    /// closed); the writer's `shutdown`/`Drop` no-op because there is no
    /// thread to drain or join.
    fn degraded(
        sender: mpsc::Sender<WriterMessage>,
        counters: Arc<UsageCounters>,
    ) -> (UsageHandle, Self) {
        let handle = UsageHandle::new(sender, Arc::clone(&counters));
        let writer = Self {
            sender: None,
            queue_view: None,
            done: None,
            join: None,
            counters,
            drain_deadline: SHUTDOWN_DRAIN_DEADLINE,
        };
        (handle, writer)
    }

    /// Read-only view of the shared health counters.
    #[doc(hidden)]
    pub const fn counters(&self) -> &Arc<UsageCounters> {
        &self.counters
    }

    /// Replace the drain deadline, so a test that holds a producer handle on
    /// purpose need not wait out the production deadline.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn with_drain_deadline(mut self, deadline: Duration) -> Self {
        self.drain_deadline = deadline;
        self
    }

    /// Close the channel, drain queued rows under a bounded deadline, and
    /// join the consumer thread, returning how the drain ended.
    ///
    /// Dropping the sender lets the consumer's `blocking_recv` return
    /// `None` once the queue empties, so a healthy DB drains fully. If the
    /// DB is wedged the drain is abandoned after `SHUTDOWN_DRAIN_DEADLINE`
    /// and the thread is left detached so shutdown never hangs.
    ///
    /// # Blocking
    ///
    /// This performs a blocking drain of up to `SHUTDOWN_DRAIN_DEADLINE`
    /// and MUST be called from a blocking context. The daemon dispatches it
    /// via `tokio::task::spawn_blocking`; it must NEVER be called directly
    /// on an async runtime worker, or it can stall that worker for the full
    /// deadline. (`Drop` is non-blocking and is the safe fallback if an
    /// explicit shutdown was missed.)
    ///
    /// The drain finishes only once every producer handle is dropped too: a
    /// [`UsageHandle`] still alive keeps the channel open, and the drain then
    /// waits out its deadline and reports [`ShutdownOutcome::TimedOut`].
    pub fn shutdown(self) -> ShutdownOutcome {
        self.shutdown_with(std::sync::mpsc::Receiver::recv_timeout)
    }

    /// [`Self::shutdown`], with `wait` as the wait for the drain's end.
    fn shutdown_with(
        mut self,
        wait: impl Fn(&std::sync::mpsc::Receiver<()>, Duration) -> Result<(), RecvTimeoutError>,
    ) -> ShutdownOutcome {
        self.sender.take();
        // A degraded writer (no thread) has nothing to drain or join.
        let Some(done) = self.done.take() else {
            return ShutdownOutcome::Drained;
        };
        let persisted_before = self.counters.persisted();

        match wait(&done, self.drain_deadline) {
            Ok(()) => {
                self.join_once();
                tracing::info!(
                    target: "routectl_usage::writer",
                    flushed = self.counters.persisted() - persisted_before,
                    "usage writer drained and stopped"
                );
                ShutdownOutcome::Drained
            }
            Err(RecvTimeoutError::Disconnected) => self.join_after_lost_done_signal(),
            Err(RecvTimeoutError::Timeout) => {
                let queue = self.queue_at_deadline();
                self.log_drain_timed_out(queue, self.counters.persisted() - persisted_before);
                ShutdownOutcome::TimedOut { queue }
            }
        }
    }

    /// The thread ended without signalling done, which only a panic does.
    /// Joining is instant (the thread is gone) and surfaces the panic instead
    /// of silently abandoning it.
    fn join_after_lost_done_signal(&mut self) -> ShutdownOutcome {
        match self.join.take().map(std::thread::JoinHandle::join) {
            Some(Err(_)) => {
                tracing::error!(
                    target: "routectl_usage::writer",
                    "usage writer thread panicked during drain"
                );
                ShutdownOutcome::Panicked
            }
            Some(Ok(())) | None => ShutdownOutcome::Drained,
        }
    }

    /// Unwritten messages are counted only while a producer is still
    /// attached, because only a live sender can read the queue depth. The
    /// count adds the message the consumer already took off the channel and
    /// is still handling: receiving it freed its slot, but it is not written.
    /// A message received in the instant between the channel releasing its
    /// slot and the flag being set is not counted, and a receive between the
    /// two reads can count one message twice.
    fn queue_at_deadline(&self) -> QueueAtDeadline {
        let live_sender = self.queue_view.as_ref().and_then(mpsc::WeakSender::upgrade);
        let Some(tx) = live_sender else {
            return QueueAtDeadline::Unknown;
        };
        let queued = u64::try_from(tx.max_capacity() - tx.capacity()).unwrap_or(u64::MAX);
        let in_hand = u64::from(self.counters.is_handling_message());
        match queued.saturating_add(in_hand) {
            0 => QueueAtDeadline::Empty,
            unwritten => QueueAtDeadline::Abandoned(unwritten),
        }
    }

    /// Say why the drain ran out of time; only a lost or possibly lost row
    /// warns.
    fn log_drain_timed_out(&self, queue: QueueAtDeadline, flushed: u64) {
        let deadline_ms = u64::try_from(self.drain_deadline.as_millis()).unwrap_or(u64::MAX);
        match queue {
            QueueAtDeadline::Empty => tracing::info!(
                target: "routectl_usage::writer",
                deadline_ms,
                flushed,
                "usage writer drain deadline exceeded -- senders still open, queue empty"
            ),
            QueueAtDeadline::Abandoned(abandoned) => tracing::warn!(
                target: "routectl_usage::writer",
                deadline_ms,
                flushed,
                abandoned,
                "usage writer drain deadline exceeded -- queued rows abandoned"
            ),
            QueueAtDeadline::Unknown => tracing::warn!(
                target: "routectl_usage::writer",
                deadline_ms,
                flushed,
                "usage writer drain deadline exceeded -- queued rows abandoned, count unknown"
            ),
        }
    }

    /// Join the consumer thread at most once. Safe to call after a prior
    /// shutdown took the handle (double-shutdown / shutdown-then-Drop).
    fn join_once(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for UsageWriter {
    /// Non-blocking teardown: signal the consumer to stop by dropping the
    /// sender, then return immediately. Rows still queued at drop may be
    /// lost -- at-most-once durability is the accepted contract. The 5s
    /// drain + join lives only in the explicit [`UsageWriter::shutdown`],
    /// so dropping a writer on a runtime worker never stalls it.
    fn drop(&mut self) {
        self.sender.take();
    }
}

/// Current wall-clock time as epoch milliseconds (saturating).
fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Log one retention prune's outcome; a failure bumps the prune-error
/// counter and the writer carries on. `table` prefixes the message, so the
/// rendered text stays the documented "<table> retention prune ..." line.
fn report_prune(
    table: &'static str,
    outcome: Result<PruneOutcome, rusqlite::Error>,
    retention_days: u32,
    counters: &UsageCounters,
) {
    match outcome {
        Ok(PruneOutcome::Pruned { deleted }) => tracing::info!(
            target: "routectl_usage::writer",
            deleted,
            retention_days,
            "{table} retention prune complete"
        ),
        Ok(PruneOutcome::Skipped) => {}
        Err(err) => {
            counters.incr_prune_errors();
            tracing::warn!(
                target: "routectl_usage::writer",
                error = %err,
                "{table} retention prune failed -- continuing"
            );
        }
    }
}

/// Consumer-thread entry point: take the opened DB (or degrade), prune once, then
/// handle messages until all senders are gone. The one-time clear, while it is
/// pending, runs between messages; see [`drain`].
fn run_writer(
    opened: Result<UsageDb, OpenError>,
    retention_days: u32,
    mut rx: mpsc::Receiver<WriterMessage>,
    counters: Arc<UsageCounters>,
) {
    let mut state = WriterState::over(opened, &counters);
    state.prune_once(retention_days, &counters);
    let clear = state.pending_clear();
    drain(&mut state, clear, &mut rx, &counters);
}

/// Handle messages until all senders are gone, and run `clear` in between.
///
/// A look at the queue that finds it empty and still open is the decision to
/// run one unit. A message or a close that arrives after that look can wait
/// behind that one unit, and never behind a second one without a new look.
fn drain(
    state: &mut WriterState,
    mut clear: Option<PendingClear>,
    rx: &mut mpsc::Receiver<WriterMessage>,
    counters: &Arc<UsageCounters>,
) {
    loop {
        let received = match clear.take() {
            None => rx.blocking_recv(),
            Some(pending) => match receive_until(rx, pending.due) {
                Err(Due) => {
                    clear = state.run_clear_unit(pending, counters);
                    continue;
                }
                Ok(received) => {
                    clear = Some(pending);
                    received
                }
            },
        };
        let Some(msg) = received else { break };
        let _handling = counters.begin_handling_message();
        // Before every message, whatever it carries: a capability row must find
        // the pending changes stored, and a change whose wake-up the full queue
        // refused is stored with the next message.
        state.store_addresses(counters);
        match msg.into_command() {
            WriterCommand::Request(record) => state.persist(&record, counters),
            WriterCommand::CapabilityEvent(event, stamp) => {
                // Best effort: the outcome is discarded, because nothing waits on
                // it. The ACKNOWLEDGED variant below is the one whose caller acts
                // on the answer.
                let _ = state.persist_capability_event(&event, stamp, counters);
            }
            WriterCommand::AcknowledgedCapabilityEvent(command) => {
                let outcome =
                    state.persist_capability_event(&command.event, command.stamp, counters);
                // A dropped receiver (the caller left) makes this fail silently,
                // which is correct: the writer must never block on a caller that
                // is gone, and the row it wrote stays written either way.
                let _ = command.ack.send(outcome);
            }
            WriterCommand::CapabilityBatch(batch) => state.commit_capability_batch(batch, counters),
            WriterCommand::AccountReadings(rows) => {
                state.persist_account_readings(&rows, counters);
            }
            WriterCommand::AddressesChanged => {}
        }
        state.persist_ledger_gaps(state.last_write_landed, counters);
    }
    // The last chance for losses still pending: a burst of drops right before
    // shutdown, or failed inserts no later write followed.
    state.persist_ledger_gaps(true, counters);
    state.store_addresses(counters);
}

/// The in-memory sequencing metadata a capability event carries to the writer.
///
/// Two independent floors, because they answer different questions and neither
/// subsumes the other:
///
/// - `generation` is REGISTRY-WIDE and moves on a reload boundary. It drops an
///   event produced against a superseded catalog revision.
/// - `incarnation` is PER KEY and moves on every mutation of that key. It drops
///   an event superseded by a purge of the same key -- which the generation
///   cannot see, because a purge and a later relearn of one key both happen
///   inside a single generation and therefore carry the same generation value.
///
/// Transient in-memory sequencing only. Neither is persisted, and neither needs
/// to be: a restart loses every in-flight message along with the process, so
/// there is nothing left for a floor to adjudicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventStamp {
    /// The registry generation the producing mutation ran under.
    pub generation: u64,
    /// The incarnation of the key's state the event describes.
    pub incarnation: u64,
}

/// What one capability-event write attempt ESTABLISHED.
///
/// Closed set, and only [`Self::Committed`] means a row is on disk. Every other
/// variant means NOTHING was appended by that attempt, and each names its own
/// cause because they are operationally different: a superseded event is the
/// barrier working as designed, while a write failure is storage an operator needs
/// to know is broken.
///
/// There is deliberately NO "unknown" or "timed out" variant, for the same reason
/// [`crate::capability_batch::BatchCommit`] has none: an ambiguous answer would
/// leave a consumer unable to choose -- treating an unlanded row as durable is the
/// failure the acknowledgment exists to prevent, and treating a landed one as lost
/// is merely conservative. Admission is bounded instead, so an outcome is only
/// produced for an event whose fate is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityEventWrite {
    /// The row is durably appended.
    Committed,
    /// The event predates the newest committed replay boundary, so appending it
    /// would restore state that boundary evicted. Nothing was written, and
    /// nothing should be: the event describes a catalog revision the daemon left.
    SupersededByBoundary,
    /// A committed clear of the same key (an operator purge, or any other durable
    /// `cleared` row) has already superseded this event's incarnation. Nothing
    /// was written, and nothing should be: that verdict is already recorded as
    /// removed.
    SupersededByPurge,
    /// The event was learned before its provider entry got another address.
    /// Nothing was written, and nothing should be: it describes the old one.
    SupersededByAddressChange,
    /// The durable write was attempted and did not land, or could not be
    /// submitted at all (no connection, a saturated channel, a closed channel).
    ///
    /// The four collapse into one variant because a consumer's action is identical
    /// for each -- the row is not known to be durable -- and each remains
    /// separately visible on its own health counter.
    WriteFailed,
}

impl CapabilityEventWrite {
    /// Whether a row is durably on disk.
    ///
    /// THE one predicate every consumer of an acknowledgment asks, so "the write
    /// landed" cannot be restated as a different condition at a second site.
    #[must_use]
    pub const fn is_durable(self) -> bool {
        matches!(self, Self::Committed)
    }

    /// Closed-set log token for this outcome. Carries no key, count, or path --
    /// a caller logs those from its own fields.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::SupersededByBoundary => "superseded_by_boundary",
            Self::SupersededByPurge => "superseded_by_purge",
            Self::SupersededByAddressChange => "superseded_by_address_change",
            Self::WriteFailed => "write_failed",
        }
    }
}

/// The `cleared` verdict token, as this crate writes it.
///
/// A local constant rather than a dependency on the capability vocabulary crate:
/// `routectl-usage` deliberately has NO internal crate dependencies (the row
/// shape is dumb on purpose), and the token is already a persisted open-set
/// string this crate reads and writes. Pinned equal to the producer's spelling by
/// a test in the crate that owns it.
const CLEARED_VERDICT: &str = "cleared";

/// An empty per-key purge-floor map.
///
/// A plain map, NEVER evicting. An LRU was wrong here: eviction is a correctness
/// hole, not a memory trade-off -- once a key's floor is gone, an event delayed
/// past the eviction is admitted again and re-appends the negative the clear
/// removed. An entry exists for every key a committed `cleared` row named during
/// the life of the process, whichever producer wrote it: an operator purge or
/// seed lift, a boundary batch's seed-clear restatement, or a clear from the
/// best-effort live drain (a settled probe, a disproved canary, a successful
/// replay carry). So the map holds one small entry per distinct cleared key, and
/// nothing caps it at a fixed size: lanes and provider kinds come from config,
/// but beta-flag capability keys are open-ended. What paces its growth is that
/// each live clear needs a resident negative to remove, so a new key costs an
/// upstream rejection that taught the negative and a later success that cleared
/// it. A daemon that never clears a key holds none, and a restart empties it.
fn fresh_purge_floors() -> std::collections::HashMap<PurgeFloorKey, u64> {
    std::collections::HashMap::new()
}

/// `(lane_key, provider_kind, capability)`: the resident identity a purge clears.
///
/// The kind is part of the key because a purge clears only the entry its current
/// owner kind wrote; another kind's version of the same lane and capability is
/// untouched, so its delayed events must not fall under that floor. A `None`
/// kind is its own key, never a wildcard.
type PurgeFloorKey = (String, Option<String>, String);

fn purge_floor_key(event: &CapabilityEvent) -> PurgeFloorKey {
    (
        event.lane_key.clone(),
        event.provider_kind.clone(),
        event.capability.clone(),
    )
}

/// Per-thread mutable state: the (optional) connection plus the
/// healthy/degraded flag for transition logging.
///
/// `pub(crate)` only so this crate's own tests can drive the two contracts that
/// are invisible from outside the thread (the health edge, and the ordering of a
/// reservation's commit against its acknowledgement). Every field stays private.
pub(crate) struct WriterState {
    conn: Option<Connection>,
    degraded: bool,
    /// The last write tried landed. Unlike `degraded`, this turns on a row that
    /// landed even while an address store keeps failing.
    last_write_landed: bool,
    /// Per-key purge floors: the newest incarnation each key was cleared at.
    ///
    /// NEVER evicted (see `fresh_purge_floors`) and updated ONLY after a
    /// `cleared` row has committed, from a batch or a single event alike -- a
    /// floor recorded for a clear that failed would suppress events describing
    /// state that is still live.
    purge_floors: std::collections::HashMap<PurgeFloorKey, u64>,
    /// The newest registry generation whose boundary batch has COMMITTED.
    ///
    /// The writer is the one place that sees every capability write in append
    /// order, so it is the only place that can drop a pre-boundary event that
    /// was still in flight when the boundary landed. Starts at zero: before any
    /// boundary commits, nothing is stale.
    boundary_generation: u64,
    /// Lost request rows not yet recorded as `ledger_gaps` rows.
    gaps: GapTracker,
    /// The last [`Self::store_addresses`] failed. No capability row may land
    /// then: the next start could not tell which address it was learned at.
    is_address_store_failing: bool,
}

/// Run the one-shot legacy capability purge on a freshly opened DB.
/// Best-effort: a failure logs a WARN and the writer keeps the connection,
/// because the rows it would remove are already ignored by replay.
fn purge_legacy_capability_rows(conn: &Connection) {
    match crate::migrate::purge_legacy_capability_observations(conn) {
        Ok(Some(deleted)) => tracing::info!(
            target: "routectl_usage::writer",
            deleted,
            "legacy capability observations purged"
        ),
        Ok(None) => {}
        Err(err) => tracing::warn!(
            target: "routectl_usage::writer",
            error = %err,
            "legacy capability purge failed -- continuing without it"
        ),
    }
}

/// After a unit that wrote, so another process waiting for the write lock gets it.
const PAUSE_AFTER_WRITING: Duration = Duration::from_millis(10);

/// Before trying again after another connection was in the way.
const PAUSE_WHEN_BLOCKED: Duration = Duration::from_millis(250);

/// Before reading the whole table again because another process wrote to it.
const PAUSE_BEFORE_A_NEW_PASS: Duration = Duration::from_secs(5);

/// A clear that still has units to run, the next one not before `due`.
struct PendingClear {
    clear: SpeculativeClear,
    due: Instant,
}

fn warn_clear_stopped(err: &rusqlite::Error) {
    tracing::warn!(
        target: "routectl_usage::writer",
        error = %err,
        "speculative measurement clear stopped -- continuing at the next start"
    );
}

/// The queue was still empty when the time came.
struct Due;

struct UnparkOnWake(std::thread::Thread);

impl std::task::Wake for UnparkOnWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait until `due` for the next message, or for `None` once every sender is
/// gone and the queue is empty. A waiting message always wins, even when `due`
/// has passed.
fn receive_until(
    rx: &mut mpsc::Receiver<WriterMessage>,
    due: Instant,
) -> Result<Option<WriterMessage>, Due> {
    let waker = Arc::new(UnparkOnWake(std::thread::current())).into();
    let mut context = std::task::Context::from_waker(&waker);
    loop {
        if let std::task::Poll::Ready(message) = rx.poll_recv(&mut context) {
            return Ok(message);
        }
        let left = due.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Due);
        }
        std::thread::park_timeout(left);
    }
}

impl WriterState {
    /// Take the opened DB, degrading to a no-connection drain loop on failure.
    /// A failed open is logged once and counted; the thread keeps running
    /// so callers are never affected.
    fn over(opened: Result<UsageDb, OpenError>, counters: &Arc<UsageCounters>) -> Self {
        match opened {
            Ok(db) => {
                let conn = UsageDb::into_conn(db);
                purge_legacy_capability_rows(&conn);
                Self {
                    conn: Some(conn),
                    degraded: false,
                    last_write_landed: false,
                    boundary_generation: 0,
                    purge_floors: fresh_purge_floors(),
                    gaps: GapTracker::default(),
                    is_address_store_failing: false,
                }
            }
            Err(err) => {
                counters.incr_write_errors();
                tracing::error!(
                    target: "routectl_usage::writer",
                    error = %err,
                    "usage db open failed -- running degraded (records will be dropped)"
                );
                Self {
                    conn: None,
                    degraded: true,
                    last_write_landed: false,
                    boundary_generation: 0,
                    purge_floors: fresh_purge_floors(),
                    gaps: GapTracker::default(),
                    is_address_store_failing: false,
                }
            }
        }
    }

    /// Run the one-shot startup retention prune. Best-effort: failures log
    /// a WARN and bump a counter but never abort the writer. Prunes the
    /// `requests` table, the `capability_events` ledger (the latter exempts
    /// the tombstone boundary and everything after it), `ledger_gaps`, and
    /// `account_readings`.
    fn prune_once(&self, retention_days: u32, counters: &Arc<UsageCounters>) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        let now = now_epoch_ms();
        report_prune(
            "usage",
            retention::prune(conn, retention_days, now),
            retention_days,
            counters,
        );
        report_prune(
            "capability ledger",
            retention::prune_capability_events(conn, retention_days, now),
            retention_days,
            counters,
        );
        report_prune(
            "ledger gap",
            retention::prune_ledger_gaps(conn, retention_days, now),
            retention_days,
            counters,
        );
        report_prune(
            "account reading",
            retention::prune_account_readings(conn, retention_days, now),
            retention_days,
            counters,
        );
    }

    /// The clear of the speculative measurements earlier releases recorded, or
    /// `None` when this database has had it. A prune that failed does not stop
    /// it: it does not depend on which rows were removed.
    fn pending_clear(&self) -> Option<PendingClear> {
        let clear = SpeculativeClear::pending(self.conn.as_ref()?).unwrap_or_else(|err| {
            warn_clear_stopped(&err);
            None
        })?;
        Some(PendingClear {
            clear,
            due: Instant::now(),
        })
    }

    /// Run one unit of `pending` and return what remains. After an error
    /// nothing does until the next start; the connection stays usable.
    fn run_clear_unit(
        &mut self,
        mut pending: PendingClear,
        counters: &Arc<UsageCounters>,
    ) -> Option<PendingClear> {
        let pause = match pending.clear.turn(self.conn.as_ref()?) {
            Ok(Turn::Scanned) => Duration::ZERO,
            Ok(Turn::Cleared) => PAUSE_AFTER_WRITING,
            Ok(Turn::Blocked) => PAUSE_WHEN_BLOCKED,
            Ok(Turn::PassVoided) => PAUSE_BEFORE_A_NEW_PASS,
            Ok(Turn::Finished { cleared }) => {
                tracing::info!(
                    target: "routectl_usage::writer",
                    cleared,
                    "speculative measurements cleared"
                );
                return None;
            }
            Err(Stopped::Failed(err)) => {
                warn_clear_stopped(&err);
                return None;
            }
            Err(Stopped::ConnectionLost(err)) => {
                self.conn = None;
                self.record_failure(Some(err), counters);
                return None;
            }
        };
        pending.due = Instant::now() + pause;
        Some(pending)
    }

    /// Persist one record, tracking degraded-state transitions. A real
    /// insert (1 row) bumps `persisted`; an `INSERT OR IGNORE` no-op (0
    /// rows -- duplicate request_id) is healthy but not counted. A write
    /// error (or a missing connection) drops the row, counts the error,
    /// and -- on the healthy->degraded edge -- logs once at ERROR. The row is
    /// never retried; one a write error lost is counted for `ledger_gaps`
    /// under the time its request started.
    fn persist(&mut self, record: &UsageRecord, counters: &Arc<UsageCounters>) {
        let Some(conn) = self.conn.as_ref() else {
            self.record_failure(None, counters);
            return;
        };
        match insert_record(conn, record) {
            Ok(1) => {
                counters.incr_persisted();
                self.mark_healthy();
            }
            Ok(0) => {
                // Duplicate request_id collapsed by INSERT OR IGNORE: the
                // write succeeded (DB is healthy) but no new row landed, so
                // it must not inflate the persisted counter.
                self.mark_healthy();
                tracing::debug!(
                    target: "routectl_usage::writer",
                    "usage writer ignored duplicate request_id"
                );
            }
            Ok(n) => {
                // A single-row INSERT can only affect 0 or 1 rows; anything
                // else is impossible. Treat defensively in production.
                debug_assert!(false, "insert_record affected {n} rows");
                self.mark_healthy();
                tracing::error!(
                    target: "routectl_usage::writer",
                    rows = n,
                    "usage writer insert affected unexpected row count"
                );
            }
            Err(err) => {
                self.gaps.record_lost_write(record.ts_start);
                self.record_failure(Some(err), counters);
            }
        }
    }

    /// Persist one capability event to the unified `capability_events`
    /// ledger. Append-only (no duplicate collapsing), so any success bumps
    /// the capability-event persisted counter. A missing connection or an
    /// insert error drops the event and routes through the shared DB-health
    /// failure path (write-error counter + degraded-transition log).
    ///
    /// Returns what the attempt ESTABLISHED, which the best-effort caller
    /// discards and the acknowledged caller reports back. Both go through this
    /// one body deliberately: the boundary-generation check, the per-key purge
    /// floor, and the health transition must be identical on both paths, and a
    /// second copy for the acknowledged one is how an acknowledgment comes to
    /// claim a row a floor would have dropped.
    fn persist_capability_event(
        &mut self,
        event: &CapabilityEvent,
        stamp: EventStamp,
        counters: &Arc<UsageCounters>,
    ) -> CapabilityEventWrite {
        // Reject an event that predates the newest committed boundary. It was
        // produced against a superseded registry generation, so appending it
        // after that boundary's tombstone would make the next boot replay state
        // the boundary deliberately evicted. Dropping it is the whole point of
        // the barrier, so it is a debug-level fact rather than a failure.
        if stamp.generation < self.boundary_generation {
            tracing::debug!(
                target: "routectl_usage::writer",
                event_generation = stamp.generation,
                boundary_generation = self.boundary_generation,
                "dropped a capability event older than the committed replay boundary"
            );
            return CapabilityEventWrite::SupersededByBoundary;
        }
        // The PER-KEY floor, which the boundary check above cannot substitute
        // for: a purge and a later relearn of one key both happen inside a single
        // generation, so a pre-purge event delayed past the clear carries a
        // generation the boundary admits. Appending it after the clear would make
        // the next boot replay the negative the operator was told was removed.
        //
        // `<=` because the floor IS the cleared incarnation: an event describing
        // that same version is exactly what the purge superseded. A genuine
        // post-purge relearn allocated a strictly greater incarnation and passes.
        //
        // A `cleared` row AT the floor is the exception: it restates the clear
        // that set the floor, so a caller retrying an acknowledged clear whose
        // answer it never received is told durable rather than superseded. An
        // OLDER clear stays refused -- appended after a relearn, it would make the
        // next boot remove the newer negative.
        let key = purge_floor_key(event);
        let is_clear = event.verdict == CLEARED_VERDICT;
        if let Some(&floor) = self.purge_floors.get(&key)
            && (stamp.incarnation < floor || (stamp.incarnation == floor && !is_clear))
        {
            counters.incr_capability_events_superseded();
            tracing::debug!(
                target: "routectl_usage::writer",
                event_incarnation = stamp.incarnation,
                purge_floor = floor,
                "dropped a capability event superseded by a committed clear of the same key"
            );
            return CapabilityEventWrite::SupersededByPurge;
        }
        if self.is_address_store_failing {
            return CapabilityEventWrite::WriteFailed;
        }
        // Looked for after the store at the start of the message, not before: a
        // change arriving in between would otherwise be stored with a cutoff
        // below the late row it supersedes.
        if counters
            .addresses()
            .supersedes(&event.lane_key, stamp.incarnation)
        {
            counters.incr_capability_events_superseded();
            tracing::debug!(
                target: "routectl_usage::writer",
                event_incarnation = stamp.incarnation,
                "dropped a capability event learned before its provider entry's address changed"
            );
            return CapabilityEventWrite::SupersededByAddressChange;
        }
        let Some(conn) = self.conn.as_ref() else {
            self.record_failure(None, counters);
            return CapabilityEventWrite::WriteFailed;
        };
        match insert_capability_event(conn, event) {
            Ok(_) => {
                counters.incr_capability_events_persisted();
                self.mark_healthy();
                // Raised before the caller's acknowledgement is sent, on the same
                // thread: a negative for the cleared version still queued behind
                // this clear is refused, rather than appended after it for the
                // next boot to replay.
                if is_clear {
                    self.raise_purge_floor(key, stamp.incarnation);
                }
                CapabilityEventWrite::Committed
            }
            Err(err) => {
                self.record_failure(Some(err), counters);
                CapabilityEventWrite::WriteFailed
            }
        }
    }

    /// Commit an acknowledged capability-event batch in ONE transaction and
    /// report the outcome to the caller.
    ///
    /// The only non-best-effort write in this crate: the batch carries a
    /// replay-boundary tombstone plus the entries that must survive past it,
    /// so all-or-nothing is a correctness requirement (a committed tombstone
    /// with dropped survivors evicts live routing state).
    ///
    /// A dropped ack receiver (the caller's budget expired) is ignored: the
    /// writer never blocks on a caller that left, and the rows it committed
    /// stay committed.
    fn commit_capability_batch(
        &mut self,
        mut batch: crate::capability_batch::CapabilityBatch,
        counters: &Arc<UsageCounters>,
    ) {
        use crate::capability_batch::BatchCommit;

        if self.is_address_store_failing {
            let _ = batch.ack.send(BatchCommit::WriteFailed);
            return;
        }
        let submitted = batch.events.len();
        batch.events.retain(|event| {
            !counters
                .addresses()
                .supersedes(&event.lane_key, batch.incarnation)
        });
        let rows = batch.events.len();
        for _ in rows..submitted {
            counters.incr_capability_events_superseded();
        }
        if rows == 0 && submitted > 0 {
            let _ = batch.ack.send(BatchCommit::Superseded);
            return;
        }
        let Some(conn) = self.conn.as_ref() else {
            self.record_failure(None, counters);
            let _ = batch.ack.send(BatchCommit::WriteFailed);
            return;
        };
        match crate::capability_event::insert_capability_events_atomic(conn, &batch.events) {
            Ok(committed) => {
                for _ in 0..committed {
                    counters.incr_capability_events_persisted();
                }
                self.mark_healthy();
                // Only a COMMITTED boundary raises the bar. A failed batch
                // leaves it where it was, so events from the generation that
                // failed to move the boundary stay valid.
                self.boundary_generation = self.boundary_generation.max(batch.generation);
                // Per-key purge floors, raised in the SAME step as the commit.
                // Atomic from the writer's perspective: this thread processes one
                // message at a time, so the floor is in place before any later
                // queued event is examined -- there is no window in which a
                // superseded event could slip past a floor whose clear had
                // already committed.
                //
                // Only a `cleared` row raises a floor, and only from a batch that
                // committed. A boundary batch's survivors are restatements of
                // state that still holds, so treating them as floors would drop
                // the very events the boundary exists to preserve.
                for event in &batch.events {
                    if event.verdict == CLEARED_VERDICT {
                        self.raise_purge_floor(purge_floor_key(event), batch.incarnation);
                    }
                }
                let _ = batch.ack.send(BatchCommit::Committed { rows: committed });
            }
            Err(err) => {
                tracing::error!(
                    target: "routectl_usage::writer",
                    error = %err,
                    batch_rows = rows,
                    "capability boundary batch failed; no row committed"
                );
                self.record_failure(Some(err), counters);
                let _ = batch.ack.send(BatchCommit::WriteFailed);
            }
        }
    }

    /// Store every address change still pending, in one attempt. A missing
    /// connection is not counted here; the write that needed it counts it.
    fn store_addresses(&mut self, counters: &Arc<UsageCounters>) {
        self.is_address_store_failing = false;
        let pending = counters.addresses().unstored();
        if pending.is_empty() {
            return;
        }
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        match store_addresses(conn, &pending) {
            Ok(()) => {
                counters.addresses().mark_stored(&pending);
                self.mark_healthy();
            }
            Err(err) => {
                self.is_address_store_failing = true;
                self.record_failure(Some(err), counters);
            }
        }
    }

    /// Record that a `cleared` row for `key` at `incarnation` has COMMITTED.
    ///
    /// MAX, never overwrite: a later clear of the same key at a lower incarnation
    /// must not lower the floor, or events the earlier clear superseded would be
    /// admitted again.
    fn raise_purge_floor(&mut self, key: PurgeFloorKey, incarnation: u64) {
        let floor = self.purge_floors.entry(key).or_insert(incarnation);
        *floor = (*floor).max(incarnation);
    }

    /// Record the request rows lost since the last gap row, to a full queue or
    /// to a failed insert, as new `ledger_gaps` rows; see
    /// [`GapTracker::persist_new_losses`] for `can_write`. Without a
    /// connection there is nowhere to write them; the losses stay pending and
    /// `write_errors` already marks the window incomplete. A failed gap insert
    /// is a write failure like any other and leaves the losses pending for a
    /// later check.
    fn persist_ledger_gaps(&mut self, can_write: bool, counters: &Arc<UsageCounters>) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        match self
            .gaps
            .persist_new_losses(conn, counters.dropped_full(), now_epoch_ms(), can_write)
        {
            Ok(None) => {}
            Ok(Some(_)) => self.mark_healthy(),
            Err(err) => self.record_failure(Some(err), counters),
        }
    }

    /// Persist one account-reading observation. History keeps its own error
    /// counter for every drop; a storage failure also goes through the shared
    /// failure path, so a database that stopped taking writes turns the
    /// writer's health red even while no request or capability row is written.
    fn persist_account_readings(
        &mut self,
        rows: &[crate::account_reading::AccountReadingRow],
        counters: &Arc<UsageCounters>,
    ) {
        use crate::account_reading::{HistoryWrite, persist_account_readings};
        match persist_account_readings(self.conn.as_ref(), rows, counters) {
            HistoryWrite::Committed => self.mark_healthy(),
            HistoryWrite::Unchanged | HistoryWrite::Dropped => {}
            HistoryWrite::StorageFailed(err) => self.record_failure(Some(err), counters),
        }
    }

    /// Count a write failure, emit a rate-limited ERROR, and log the
    /// healthy->degraded transition exactly once on its leading edge.
    fn record_failure(&mut self, err: Option<rusqlite::Error>, counters: &Arc<UsageCounters>) {
        let prior = counters.incr_write_errors();
        self.last_write_landed = false;
        if !self.degraded {
            self.degraded = true;
            tracing::error!(
                target: "routectl_usage::writer",
                error = err.as_ref().map(std::string::ToString::to_string).unwrap_or_default(),
                "usage writer degraded -- dropping rows it cannot persist"
            );
        } else if (prior + 1).is_multiple_of(WRITE_ERROR_LOG_INTERVAL) {
            tracing::error!(
                target: "routectl_usage::writer",
                write_errors = prior + 1,
                "usage writer still degraded"
            );
        }
    }

    /// Note a write that landed and log the degraded->healthy recovery edge
    /// exactly once. A row that landed is no recovery while an address change
    /// still cannot be stored.
    fn mark_healthy(&mut self) {
        self.last_write_landed = true;
        if self.degraded && !self.is_address_store_failing {
            self.degraded = false;
            tracing::info!(
                target: "routectl_usage::writer",
                "usage writer recovered -- persisting rows again"
            );
        }
    }
}

/// Serialize an optional JSON value column to owned TEXT, or `None` for a
/// SQL NULL. A serialization failure degrades to NULL rather than failing
/// the whole row.
fn json_text(value: &Option<serde_json::Value>) -> Option<String> {
    value.as_ref().and_then(|v| serde_json::to_string(v).ok())
}

/// `INSERT OR IGNORE` one record, binding every column `UsageRecord`
/// carries. The write-stopped legacy columns (listed in the `schema.rs`
/// header) are intentionally omitted, so a newly inserted row stores NULL
/// for them.
/// Duplicate `request_id`s are silently ignored (the idempotency
/// contract). All values are bound parameters. Returns the number of rows
/// actually inserted (1 for a new row, 0 for an ignored duplicate).
fn insert_record(conn: &Connection, r: &UsageRecord) -> Result<usize, rusqlite::Error> {
    let server_tool_use = json_text(&r.server_tool_use);
    let cache_writes = cache_write_columns(r.cache_write_tokens, r.cache_write_lifetimes.as_ref());
    let quota_extras = json_text(&r.quota_extras);
    let extra = json_text(&r.extra);
    conn.execute(
        INSERT_SQL,
        rusqlite::params![
            r.ts_start,
            r.ts_end,
            r.request_id,
            r.ingress_dialect,
            r.requested_model,
            r.alias,
            r.model,
            r.upstream,
            r.provider,
            r.provider_kind,
            r.seat,
            r.session_id,
            r.stream as i64,
            r.max_tokens_req,
            r.tool_count,
            r.thinking_req,
            r.thinking_req_kind,
            r.msg_count,
            r.service_tier,
            r.outcome.as_str(),
            r.http_status,
            r.error_class,
            r.finish_reason,
            r.attempt_count,
            r.fallback_count,
            r.latency_ms,
            r.ttfb_ms,
            r.input_tokens,
            r.output_tokens,
            r.reasoning_tokens,
            r.cache_read,
            r.cache_write_5m,
            r.cache_write_1h,
            server_tool_use,
            r.quota_claim,
            r.quota_status,
            r.quota_overage_status,
            r.quota_utilization,
            r.quota_overage_utilization,
            r.quota_reset,
            quota_extras,
            extra,
            r.resolved_class,
            r.calib_estimated_tokens,
            r.calib_prompt_tokens,
            r.reduction_decision,
            r.reduction_strings_compressed,
            r.reduction_strings_skipped,
            r.reduction_strings_rejected,
            r.reduction_bytes_saved,
            r.cache_front_decision,
            r.cache_terminal_decision,
            r.prefix_epoch_event,
            r.operation.as_str(),
            r.probe as i64,
            r.harness.as_str(),
            r.wire_losses,
            r.translation_drops,
            r.local_refusals,
            r.field_repairs,
            r.missing_terminals,
            r.skip_credential_unusable,
            r.skip_account_parked,
            r.skip_breaker_open,
            r.skip_rate_limited,
            r.skip_capability,
            r.skip_context_window,
            r.request_caused_failures,
            r.excluded_endpoint,
            r.excluded_model,
            r.excluded_target,
            r.excluded_probe_run,
            cache_writes.tokens,
            cache_writes.lifetimes,
        ],
    )
}

/// The bound `INSERT OR IGNORE`. `?1..?74` positions match the params list
/// above, in the same order as the column list.
/// The DDL's write-stopped legacy columns are absent from this list on
/// purpose -- an omitted nullable column stores NULL. That
/// includes `reduction_strategy`: the current context-reduction outcome
/// lands in `reduction_decision`, so a NULL in the legacy column keeps
/// meaning write-stopped. Same for `strategy`: the cache-injection decisions
/// land in `cache_front_decision` / `cache_terminal_decision`.
const INSERT_SQL: &str = "\
INSERT OR IGNORE INTO requests (
    ts_start, ts_end, request_id, ingress_dialect, requested_model, alias,
    model, upstream, provider, provider_kind, seat, session_id,
    stream, max_tokens_req, tool_count, thinking_req, thinking_req_kind,
    msg_count, service_tier,
    outcome, http_status, error_class, finish_reason, attempt_count, fallback_count,
    latency_ms, ttfb_ms,
    input_tokens, output_tokens, reasoning_tokens, cache_read, cache_write_5m,
    cache_write_1h, server_tool_use,
    quota_claim, quota_status, quota_overage_status, quota_utilization,
    quota_overage_utilization, quota_reset, quota_extras,
    extra,
    resolved_class,
    calib_estimated_tokens,
    calib_prompt_tokens,
    reduction_decision,
    reduction_strings_compressed,
    reduction_strings_skipped,
    reduction_strings_rejected,
    reduction_bytes_saved,
    cache_front_decision,
    cache_terminal_decision,
    prefix_epoch_event,
    operation, probe, harness,
    wire_losses, translation_drops, local_refusals, field_repairs, missing_terminals,
    skip_credential_unusable, skip_account_parked, skip_breaker_open,
    skip_rate_limited, skip_capability, skip_context_window,
    request_caused_failures, excluded_endpoint, excluded_model,
    excluded_target, excluded_probe_run,
    cache_write_tokens, cache_write_lifetimes
) VALUES (
    ?1, ?2, ?3, ?4, ?5, ?6,
    ?7, ?8, ?9, ?10, ?11, ?12,
    ?13, ?14, ?15, ?16, ?17,
    ?18, ?19,
    ?20, ?21, ?22, ?23, ?24, ?25,
    ?26, ?27,
    ?28, ?29, ?30, ?31, ?32,
    ?33, ?34,
    ?35, ?36, ?37, ?38,
    ?39, ?40, ?41,
    ?42,
    ?43,
    ?44,
    ?45,
    ?46,
    ?47,
    ?48,
    ?49,
    ?50,
    ?51,
    ?52,
    ?53,
    ?54, ?55, ?56,
    ?57, ?58, ?59, ?60, ?61,
    ?62, ?63, ?64,
    ?65, ?66, ?67,
    ?68, ?69, ?70,
    ?71, ?72,
    ?73, ?74
)";

#[cfg(test)]
#[path = "writer_address_tests.rs"]
mod address_tests;

#[cfg(test)]
#[path = "writer_gap_tests.rs"]
mod gap_tests;

#[cfg(test)]
#[path = "writer_history_tests.rs"]
mod history_tests;

#[cfg(test)]
#[path = "writer_clear_tests.rs"]
mod clear_tests;

#[cfg(test)]
#[path = "writer_columns_tests.rs"]
mod columns_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Outcome;
    use crate::test_support::{
        Losses, WRITER_HANG_LIMIT, drain_writer, drain_writer_with_losses, start_writer,
    };
    use rusqlite::Connection;
    use serde_json::json;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// Build a minimal valid record with the given id; `enrich` lets a
    /// test populate the columns it asserts on.
    fn record(request_id: &str) -> UsageRecord {
        UsageRecord {
            ts_start: 0,
            ts_end: 0,
            request_id: request_id.to_string(),
            ingress_dialect: "openai".to_string(),
            requested_model: "m".to_string(),
            alias: "a".to_string(),
            model: None,
            upstream: None,
            provider: None,
            provider_kind: None,
            seat: None,
            session_id: None,
            stream: false,
            max_tokens_req: None,
            tool_count: 0,
            thinking_req: None,
            thinking_req_kind: None,
            msg_count: 1,
            service_tier: None,
            outcome: Outcome::Ok,
            http_status: None,
            error_class: None,
            resolved_class: None,
            finish_reason: None,
            attempt_count: 1,
            fallback_count: 0,
            latency_ms: 0,
            ttfb_ms: None,
            input_tokens: None,
            output_tokens: None,
            reasoning_tokens: None,
            cache_read: None,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_tokens: None,
            cache_write_lifetimes: None,
            server_tool_use: None,
            quota_claim: None,
            quota_status: None,
            quota_overage_status: None,
            quota_utilization: None,
            quota_overage_utilization: None,
            quota_reset: None,
            quota_extras: None,
            extra: None,
            calib_estimated_tokens: None,
            calib_prompt_tokens: None,
            reduction_decision: None,
            reduction_strings_compressed: None,
            reduction_strings_skipped: None,
            reduction_strings_rejected: None,
            reduction_bytes_saved: None,
            cache_front_decision: None,
            cache_terminal_decision: None,
            prefix_epoch_event: None,
            operation: crate::record::Operation::Inference,
            probe: false,
            harness: crate::record::Harness::Other,
            wire_losses: 0,
            translation_drops: 0,
            local_refusals: 0,
            field_repairs: 0,
            missing_terminals: 0,
            skip_credential_unusable: 0,
            skip_account_parked: 0,
            skip_breaker_open: 0,
            skip_rate_limited: 0,
            skip_capability: 0,
            skip_context_window: 0,
            request_caused_failures: 0,
            excluded_endpoint: 0,
            excluded_model: 0,
            excluded_target: 0,
            excluded_probe_run: 0,
        }
    }

    fn temp_path() -> (TempDir, PathBuf) {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("usage.db");
        (dir, path)
    }

    fn row_count(path: &PathBuf) -> i64 {
        let conn = Connection::open(path).expect("read open");
        conn.query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
            .expect("count")
    }

    /// Spin until the persisted counter reaches `want` or a deadline
    /// passes; returns whether it was reached.
    fn wait_persisted(counters: &Arc<UsageCounters>, want: u64) -> bool {
        let deadline = std::time::Instant::now() + WRITER_HANG_LIMIT;
        while counters.persisted() < want {
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[test]
    fn start_purges_legacy_capability_observations_before_the_boundary() {
        // Arrange: legacy observations on both sides of a tombstone, plus a
        // versioned row before it.
        let (_dir, path) = temp_path();
        {
            let db = db::open(&path).expect("seed open");
            let insert = |verdict: &str, vocab: Option<i64>| {
                db.conn()
                    .execute(
                        "INSERT INTO capability_events (ts, lane_key, capability, verdict, \
                         phase, source, tier, catalog_version, overlay_revision, vocab_version) \
                         VALUES (1, 'lane', 'tools', ?1, 'observed', 'live', 'inferred', 1, 1, ?2)",
                        rusqlite::params![verdict, vocab],
                    )
                    .expect("seed row");
            };
            insert("supported", None);
            insert("supported", None);
            insert("supported", Some(2));
            insert(crate::capability_event::TOMBSTONE_VERDICT, None);
            insert("supported", None);
        }

        // Act
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        drop(handle);
        drain_writer(writer);

        // Assert: the two pre-boundary legacy observations are gone; the
        // versioned row, the tombstone and the post-boundary row remain.
        let conn = Connection::open(&path).expect("read");
        let pre_boundary_legacy: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM capability_events \
                 WHERE vocab_version IS NULL AND verdict = 'supported' AND rowid < 4",
                [],
                |r| r.get(0),
            )
            .expect("count legacy");
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM capability_events", [], |r| r.get(0))
            .expect("count all");
        assert_eq!(pre_boundary_legacy, 0);
        assert_eq!(remaining, 3);
    }

    #[test]
    fn try_send_round_trips_a_representative_row() {
        // Arrange: `resolved_class` is the first column bound after the
        // write-stopped legacy gap and `cache_write_tokens` is next to last,
        // so distinct values in both catch a placeholder shift.
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        let mut rec = record("rt-1");
        rec.outcome = Outcome::Timeout;
        rec.stream = true;
        rec.input_tokens = Some(42);
        rec.quota_extras = Some(json!({"plan": "pro"}));
        rec.cache_write_tokens = Some(31_337);
        rec.resolved_class = Some("upstream-timeout".into());

        // Act
        handle.try_send(rec);
        assert!(wait_persisted(handle.counters(), 1), "row not persisted");
        drop(handle);
        drain_writer(writer);

        // Assert: exact bound values for the representative row.
        let conn = Connection::open(&path).expect("read");
        let (outcome, stream, input, extras, cache_write_tokens, resolved_class): (
            String,
            i64,
            i64,
            String,
            i64,
            String,
        ) = conn
            .query_row(
                "SELECT outcome, stream, input_tokens, quota_extras, cache_write_tokens, resolved_class FROM requests WHERE request_id='rt-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .expect("row");
        assert_eq!(outcome, "timeout");
        assert_eq!(stream, 1);
        assert_eq!(input, 42);
        assert_eq!(extras, "{\"plan\":\"pro\"}");
        assert_eq!(cache_write_tokens, 31_337);
        assert_eq!(resolved_class, "upstream-timeout");
    }

    /// The write-stopped legacy columns survive in the DDL but are no longer
    /// bound by the INSERT, so every newly written row stores NULL, never 0.
    /// Fails loudly if a binding is ever re-added.
    #[test]
    fn insert_leaves_write_stopped_legacy_columns_null() {
        // Arrange
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);

        // Act
        handle.try_send(record("ws-1"));
        assert!(wait_persisted(handle.counters(), 1), "row not persisted");
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("read");
        for column in columns_tests::WRITE_STOPPED {
            let value: rusqlite::types::Value = conn
                .query_row(
                    &format!("SELECT {column} FROM requests WHERE request_id='ws-1'"),
                    [],
                    |r| r.get(0),
                )
                .expect(column);
            assert_eq!(
                value,
                rusqlite::types::Value::Null,
                "{column} must be write-stopped"
            );
        }
    }

    #[test]
    fn try_send_round_trips_resolved_class() {
        // Arrange: a row carrying the v12 resolved_class token.
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        let mut rec = record("rt-v12");
        rec.outcome = Outcome::UpstreamError;
        rec.resolved_class = Some("rate-limited".to_string());

        // Act
        handle.try_send(rec);
        assert!(wait_persisted(handle.counters(), 1), "row not persisted");
        drop(handle);
        drain_writer(writer);

        // Assert: the token binds at the last column position and reads back.
        let conn = Connection::open(&path).expect("read");
        let resolved_class: Option<String> = conn
            .query_row(
                "SELECT resolved_class FROM requests WHERE request_id='rt-v12'",
                [],
                |r| r.get(0),
            )
            .expect("row");
        assert_eq!(resolved_class, Some("rate-limited".to_string()));
    }

    #[test]
    fn try_send_round_trips_the_calibration_evidence_pair() {
        // Arrange: the pair binds at the two LAST column positions, so
        // distinct values catch a placeholder shift at the tail.
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        let mut rec = record("rt-calib");
        rec.calib_estimated_tokens = Some(48_120);
        rec.calib_prompt_tokens = Some(51_003);

        // Act
        handle.try_send(rec);
        assert!(wait_persisted(handle.counters(), 1), "row not persisted");
        drop(handle);
        drain_writer(writer);

        // Assert: both raw values read back exactly, never pre-averaged.
        let conn = Connection::open(&path).expect("read");
        let (estimated, prompt): (i64, i64) = conn
            .query_row(
                "SELECT calib_estimated_tokens, calib_prompt_tokens \
                 FROM requests WHERE request_id='rt-calib'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("row");
        assert_eq!(estimated, 48_120);
        assert_eq!(prompt, 51_003);
    }

    /// The v15 reduction set binds at the five LAST column positions and must
    /// land in the NEW `reduction_decision` column while the write-stopped v3
    /// `reduction_strategy` column stays NULL. Distinct counter values catch a
    /// placeholder shift at the tail; the NULL assertion fails loudly if a
    /// future change ever re-points the outcome token at the legacy column.
    #[test]
    fn try_send_writes_reduction_decision_and_leaves_reduction_strategy_null() {
        // Arrange
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        let mut rec = record("rt-v15");
        rec.reduction_decision = Some("applied".to_string());
        rec.reduction_strings_compressed = Some(11);
        rec.reduction_strings_skipped = Some(22);
        rec.reduction_strings_rejected = Some(33);
        rec.reduction_bytes_saved = Some(44_444);

        // Act
        handle.try_send(rec);
        assert!(wait_persisted(handle.counters(), 1), "row not persisted");
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("read");
        let (decision, compressed, skipped, rejected, bytes_saved, legacy): (
            Option<String>,
            i64,
            i64,
            i64,
            i64,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT reduction_decision, reduction_strings_compressed, \
                 reduction_strings_skipped, reduction_strings_rejected, \
                 reduction_bytes_saved, reduction_strategy \
                 FROM requests WHERE request_id='rt-v15'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .expect("row");
        assert_eq!(decision, Some("applied".to_string()));
        assert_eq!(compressed, 11);
        assert_eq!(skipped, 22);
        assert_eq!(rejected, 33);
        assert_eq!(bytes_saved, 44_444);
        assert_eq!(
            legacy, None,
            "legacy reduction_strategy must stay write-stopped"
        );
    }

    /// The v16 decision set must land in the NEW `cache_front_decision` /
    /// `cache_terminal_decision` columns while the write-stopped v1 `strategy`
    /// column stays NULL.
    ///
    /// Distinct values are set before the write-stopped gap (`input_tokens`),
    /// just after it (`calib_estimated_tokens`) and in the three decision
    /// columns, and all five are asserted together: adding or removing
    /// placeholders shifts every later index if the VALUES list and the params
    /// list ever disagree, and a shift is only detectable when the surrounding
    /// columns carry values distinct from each other.
    #[test]
    fn try_send_writes_cache_decisions_without_shifting_earlier_columns() {
        // Arrange
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        let mut rec = record("rt-v16");
        rec.input_tokens = Some(7_101);
        rec.calib_estimated_tokens = Some(8_202);
        rec.cache_front_decision = Some("auto_emitted".to_string());
        rec.cache_terminal_decision = Some("auto_skipped:breakpoint_cap".to_string());
        rec.prefix_epoch_event = Some(2);

        // Act
        handle.try_send(rec);
        assert!(wait_persisted(handle.counters(), 1), "row not persisted");
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("read");
        let (input_tokens, calib_estimated, front, terminal, epoch, legacy): (
            i64,
            i64,
            Option<String>,
            Option<String>,
            i64,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT input_tokens, calib_estimated_tokens, cache_front_decision, \
                 cache_terminal_decision, prefix_epoch_event, strategy \
                 FROM requests WHERE request_id='rt-v16'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .expect("row");
        assert_eq!(input_tokens, 7_101);
        assert_eq!(calib_estimated, 8_202);
        assert_eq!(front, Some("auto_emitted".to_string()));
        assert_eq!(
            terminal,
            Some("auto_skipped:breakpoint_cap".to_string()),
            "the two placement regions must not collapse into one value"
        );
        assert_eq!(epoch, 2);
        assert_eq!(legacy, None, "legacy strategy must stay write-stopped");
    }

    /// The v18 request-observation columns, read back in column order.
    type ObservationRow = (String, i64, String, i64, i64, i64, i64, i64);

    fn observation_row(conn: &Connection, request_id: &str) -> ObservationRow {
        conn.query_row(
            "SELECT operation, probe, harness, wire_losses, translation_drops, \
             local_refusals, field_repairs, missing_terminals \
             FROM requests WHERE request_id = ?1",
            [request_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .expect("row")
    }

    /// One row per v18 field, each carrying a non-default value in exactly
    /// that field, so a bind landing in the wrong column (or not at all)
    /// fails the row that names it. The all-default row pins what a record
    /// with nothing observed persists: values, never NULL.
    #[test]
    fn try_send_round_trips_each_request_observation_field() {
        // Arrange
        let defaults: ObservationRow = ("inference".into(), 0, "other".into(), 0, 0, 0, 0, 0);
        type Setter = fn(&mut UsageRecord);
        let cases: [(&str, Setter, ObservationRow); 9] = [
            ("obs-default", |_| {}, defaults.clone()),
            (
                "obs-operation",
                |r| r.operation = crate::record::Operation::CountTokens,
                ("count_tokens".into(), 0, "other".into(), 0, 0, 0, 0, 0),
            ),
            (
                "obs-probe",
                |r| r.probe = true,
                ("inference".into(), 1, "other".into(), 0, 0, 0, 0, 0),
            ),
            (
                "obs-harness",
                |r| r.harness = crate::record::Harness::CodexCli,
                ("inference".into(), 0, "codex_cli".into(), 0, 0, 0, 0, 0),
            ),
            (
                "obs-wire-losses",
                |r| r.wire_losses = 11,
                ("inference".into(), 0, "other".into(), 11, 0, 0, 0, 0),
            ),
            (
                "obs-translation-drops",
                |r| r.translation_drops = 12,
                ("inference".into(), 0, "other".into(), 0, 12, 0, 0, 0),
            ),
            (
                "obs-local-refusals",
                |r| r.local_refusals = 13,
                ("inference".into(), 0, "other".into(), 0, 0, 13, 0, 0),
            ),
            (
                "obs-field-repairs",
                |r| r.field_repairs = 14,
                ("inference".into(), 0, "other".into(), 0, 0, 0, 14, 0),
            ),
            (
                "obs-missing-terminals",
                |r| r.missing_terminals = 15,
                ("inference".into(), 0, "other".into(), 0, 0, 0, 0, 15),
            ),
        ];
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);

        // Act
        for (request_id, set, _) in &cases {
            let mut rec = record(request_id);
            rec.prefix_epoch_event = Some(2);
            set(&mut rec);
            handle.try_send(rec);
        }
        assert!(
            wait_persisted(handle.counters(), cases.len() as u64),
            "rows not persisted"
        );
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("read");
        for (request_id, _, want) in &cases {
            assert_eq!(&observation_row(&conn, request_id), want, "{request_id}");
            let epoch: i64 = conn
                .query_row(
                    "SELECT prefix_epoch_event FROM requests WHERE request_id = ?1",
                    [request_id],
                    |r| r.get(0),
                )
                .expect("epoch");
            assert_eq!(epoch, 2, "{request_id}: an earlier column shifted");
        }
    }

    /// The v19 skip-count columns, read back in column order.
    type SkipRow = [i64; 6];

    fn skip_row(conn: &Connection, request_id: &str) -> SkipRow {
        conn.query_row(
            "SELECT skip_credential_unusable, skip_account_parked, skip_breaker_open, \
             skip_rate_limited, skip_capability, skip_context_window \
             FROM requests WHERE request_id = ?1",
            [request_id],
            |r| {
                Ok([
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ])
            },
        )
        .expect("row")
    }

    /// One row per skip field, each carrying a non-zero value in exactly that
    /// field, so a bind landing in the wrong column (or not at all) fails the
    /// row that names it. The all-default row pins that a record with nothing
    /// skipped persists 0s, never NULL.
    #[test]
    fn try_send_round_trips_each_skip_count_field() {
        // Arrange
        type Setter = fn(&mut UsageRecord);
        let cases: [(&str, Setter, SkipRow); 7] = [
            ("skip-default", |_| {}, [0, 0, 0, 0, 0, 0]),
            (
                "skip-credential-unusable",
                |r| r.skip_credential_unusable = 21,
                [21, 0, 0, 0, 0, 0],
            ),
            (
                "skip-account-parked",
                |r| r.skip_account_parked = 22,
                [0, 22, 0, 0, 0, 0],
            ),
            (
                "skip-breaker-open",
                |r| r.skip_breaker_open = 23,
                [0, 0, 23, 0, 0, 0],
            ),
            (
                "skip-rate-limited",
                |r| r.skip_rate_limited = 24,
                [0, 0, 0, 24, 0, 0],
            ),
            (
                "skip-capability",
                |r| r.skip_capability = 25,
                [0, 0, 0, 0, 25, 0],
            ),
            (
                "skip-context-window",
                |r| r.skip_context_window = 26,
                [0, 0, 0, 0, 0, 26],
            ),
        ];
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);

        // Act
        for (request_id, set, _) in &cases {
            let mut rec = record(request_id);
            rec.missing_terminals = 9;
            set(&mut rec);
            handle.try_send(rec);
        }
        assert!(
            wait_persisted(handle.counters(), cases.len() as u64),
            "rows not persisted"
        );
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("read");
        for (request_id, _, want) in &cases {
            assert_eq!(&skip_row(&conn, request_id), want, "{request_id}");
            let missing_terminals: i64 = conn
                .query_row(
                    "SELECT missing_terminals FROM requests WHERE request_id = ?1",
                    [request_id],
                    |r| r.get(0),
                )
                .expect("missing_terminals");
            assert_eq!(
                missing_terminals, 9,
                "{request_id}: an earlier column shifted"
            );
        }
    }

    /// The v20 walk-count columns, read back in column order; `None` is NULL.
    type WalkRow = [Option<i64>; 5];

    fn walk_row(conn: &Connection, request_id: &str) -> WalkRow {
        conn.query_row(
            "SELECT request_caused_failures, excluded_endpoint, excluded_model, \
             excluded_target, excluded_probe_run \
             FROM requests WHERE request_id = ?1",
            [request_id],
            |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?]),
        )
        .expect("row")
    }

    /// The all-default row pins that a record with nothing counted persists
    /// 0s, never NULL (NULL is reserved for rows written before the columns
    /// existed). Each other row carries a non-zero value in exactly one walk
    /// field, so a bind landing in the wrong column, or not at all, fails the
    /// row that names it.
    #[test]
    fn the_writer_binds_zero_not_null_for_a_default_record() {
        // Arrange
        type Setter = fn(&mut UsageRecord);
        let some = |v: [i64; 5]| v.map(Some);
        let cases: [(&str, Setter, WalkRow); 6] = [
            ("walk-default", |_| {}, some([0, 0, 0, 0, 0])),
            (
                "walk-request-caused",
                |r| r.request_caused_failures = 31,
                some([31, 0, 0, 0, 0]),
            ),
            (
                "walk-excluded-endpoint",
                |r| r.excluded_endpoint = 32,
                some([0, 32, 0, 0, 0]),
            ),
            (
                "walk-excluded-model",
                |r| r.excluded_model = 33,
                some([0, 0, 33, 0, 0]),
            ),
            (
                "walk-excluded-target",
                |r| r.excluded_target = 34,
                some([0, 0, 0, 34, 0]),
            ),
            (
                "walk-excluded-probe-run",
                |r| r.excluded_probe_run = 35,
                some([0, 0, 0, 0, 35]),
            ),
        ];
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);

        // Act
        for (request_id, set, _) in &cases {
            let mut rec = record(request_id);
            rec.skip_context_window = 9;
            set(&mut rec);
            handle.try_send(rec);
        }
        assert!(
            wait_persisted(handle.counters(), cases.len() as u64),
            "rows not persisted"
        );
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("read");
        for (request_id, _, want) in &cases {
            assert_eq!(&walk_row(&conn, request_id), want, "{request_id}");
            let skip_context_window: i64 = conn
                .query_row(
                    "SELECT skip_context_window FROM requests WHERE request_id = ?1",
                    [request_id],
                    |r| r.get(0),
                )
                .expect("skip_context_window");
            assert_eq!(
                skip_context_window, 9,
                "{request_id}: an earlier column shifted"
            );
        }
    }

    #[test]
    fn duplicate_request_id_persists_one_row() {
        // Arrange
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        let counters = Arc::clone(handle.counters());

        // Act
        handle.try_send(record("dup"));
        handle.try_send(record("dup"));
        assert!(wait_persisted(&counters, 1), "first not persisted");
        drop(handle);
        drain_writer(writer);

        // Assert: INSERT OR IGNORE collapsed the duplicate, and the
        // persisted counter reflects the single real insert (not the
        // ignored duplicate).
        assert_eq!(row_count(&path), 1);
        assert_eq!(counters.persisted(), 1);
    }

    #[test]
    fn unopenable_db_degrades_but_handle_still_accepts() {
        // Arrange: point at a path whose parent is a file, so open fails.
        let dir = TempDir::new().expect("tempdir");
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").expect("write blocker");
        let bad_path = blocker.join("usage.db");
        let (handle, writer) = UsageWriter::start(bad_path, CHANNEL_CAPACITY, 0);
        let counters = Arc::clone(handle.counters());

        // Act: try_send must not panic or error even with no DB.
        handle.try_send(record("degraded"));
        let deadline = std::time::Instant::now() + WRITER_HANG_LIMIT;
        while counters.write_errors() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "no write error counted"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(handle);
        let losses = drain_writer_with_losses(writer);

        // Assert: open failure + dropped row both counted; nothing persisted.
        assert_eq!(
            losses,
            Losses {
                write_errors: 2,
                ..Losses::default()
            }
        );
        assert_eq!(counters.persisted(), 0);
    }

    #[test]
    fn shutdown_drains_queued_rows() {
        // Arrange
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);

        // Act: enqueue many, then shut down and let the bounded drain run.
        let n = 200;
        for i in 0..n {
            handle.try_send(record(&format!("drain-{i}")));
        }
        drop(handle);
        let outcome = writer.with_drain_deadline(WRITER_HANG_LIMIT).shutdown();

        // Assert: a healthy DB drains every queued row before stopping.
        assert_eq!(outcome, ShutdownOutcome::Drained);
        assert_eq!(row_count(&path), n as i64);
    }

    /// What `call` returns. It runs on a thread of its own, so that one that
    /// waits for good fails the test instead of hanging it.
    fn returned_by<T: Send + 'static>(call: impl FnOnce() -> T + Send + 'static) -> T {
        let (returns, returned) = std::sync::mpsc::channel();
        std::thread::spawn(move || returns.send(call()));
        returned
            .recv_timeout(WRITER_HANG_LIMIT)
            .expect("the call returns and does not block")
    }

    #[tokio::test]
    async fn drop_without_shutdown_is_non_blocking() {
        // Arrange: a writer with rows queued behind it that stands still until
        // the test ends, and whose drain has no deadline to give up at.
        let (_dir, path) = temp_path();
        let (_lets_go, stands_still) = std::sync::mpsc::channel::<()>();
        let opened = db::open(&path);
        let open = move || {
            let _ = stands_still.recv();
            opened
        };
        let (handle, writer) = UsageWriter::spawn(open, CHANNEL_CAPACITY, 0);
        let writer = writer.with_drain_deadline(Duration::MAX);
        for i in 0..100 {
            handle.try_send(record(&format!("drop-{i}")));
        }

        // Act: drop the writer on a runtime instead of calling shutdown. Drop
        // must signal-and-detach, never drain or join: either would wait for
        // the writer for good.
        let runtime = tokio::runtime::Handle::current();
        returned_by(move || runtime.block_on(async move { drop(writer) }));

        // Assert: every row was still queued; at-most-once durability means
        // they may be lost.
        assert_eq!(handle.counters().enqueued(), 100);
        assert_eq!(handle.counters().persisted(), 0);
    }

    /// A writer as the daemon starts it. It goes on until the handle is dropped.
    fn running_writer() -> (TempDir, UsageHandle, UsageWriter) {
        let (dir, path) = temp_path();
        let (handle, writer) = UsageWriter::start_opened(db::open(&path), CHANNEL_CAPACITY, 0);
        (dir, handle, writer)
    }

    #[test]
    fn shutdown_waits_once_for_five_seconds_and_leaves_a_writer_that_goes_on() {
        // Arrange
        let (_dir, _handle, writer) = running_writer();
        let (asks, asked) = std::sync::mpsc::channel();

        // Act: every wait ends at once, as if its limit had passed.
        let outcome = returned_by(move || {
            writer.shutdown_with(|_, limit| {
                let _ = asks.send(limit);
                Err(RecvTimeoutError::Timeout)
            })
        });

        // Assert
        let limits: Vec<Duration> = asked.iter().collect();
        assert_eq!(limits, [Duration::from_secs(5)]);
        let queue = QueueAtDeadline::Empty;
        assert_eq!(outcome, ShutdownOutcome::TimedOut { queue });
    }

    #[test]
    fn shutdown_ends_at_its_deadline_while_the_writer_goes_on() {
        // Arrange
        let (_dir, _handle, writer) = running_writer();
        let writer = writer.with_drain_deadline(Duration::ZERO);

        // Act
        let outcome = returned_by(move || writer.shutdown());

        // Assert
        let queue = QueueAtDeadline::Empty;
        assert_eq!(outcome, ShutdownOutcome::TimedOut { queue });
    }

    #[test]
    fn shutdown_then_drop_does_not_double_join() {
        // Arrange
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path, CHANNEL_CAPACITY, 0);
        handle.try_send(record("once"));
        assert!(wait_persisted(handle.counters(), 1), "row not persisted");

        // Act + Assert: explicit shutdown takes the join handle and
        // sender; the implicit Drop that runs as `shutdown` returns must
        // not panic or re-join (join/sender already taken).
        drop(handle);
        drain_writer(writer);
    }

    #[test]
    fn degraded_writer_shutdown_is_noop() {
        // Arrange: a degraded pair as produced on thread-spawn failure.
        // The receiver is dropped to mirror the real path, where `rx` was
        // moved into the spawn closure that never ran -- so the channel is
        // closed and sends accept-and-drop.
        let (tx, rx) = mpsc::channel::<WriterMessage>(2);
        drop(rx);
        let counters = Arc::new(UsageCounters::default());
        let (handle, writer) = UsageWriter::degraded(tx, counters);
        let writer = writer.with_drain_deadline(Duration::MAX);

        // Act: try_send accepts-and-drops (channel closed, not full);
        // shutdown has no thread to join and no drain to wait for, which
        // would never reach its deadline.
        handle.try_send(record("degraded"));
        let outcome = returned_by(move || writer.shutdown());

        // Assert
        assert_eq!(outcome, ShutdownOutcome::Drained);
        assert_eq!(handle.counters().dropped_closed(), 1);
        assert_eq!(handle.counters().dropped_full(), 0);
    }

    #[test]
    fn startup_prune_deletes_old_keeps_new() {
        // Arrange: seed an old and a new row directly, then start the
        // writer with a retention window that should drop the old one.
        let (_dir, path) = temp_path();
        {
            let db = crate::db::open(&path).expect("seed open");
            let now = now_epoch_ms();
            let day = 86_400_000i64;
            for (id, ts) in [("old", now - 40 * day), ("new", now - day)] {
                db.conn()
                    .execute(
                        "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                         requested_model, alias, stream, outcome, latency_ms, tool_count, \
                         msg_count, attempt_count, fallback_count) \
                         VALUES (?1, ?1, ?2, 'openai', 'm', 'a', 0, 'ok', 0, 0, 0, 1, 0)",
                        rusqlite::params![ts, id],
                    )
                    .expect("seed insert");
            }
        }

        // Act: 30-day retention prunes "old" at startup.
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 30);
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("read");
        let survivor: String = conn
            .query_row("SELECT request_id FROM requests", [], |r| r.get(0))
            .expect("survivor");
        assert_eq!(survivor, "new");
        assert_eq!(row_count(&path), 1);
    }

    #[test]
    fn startup_prune_drops_old_gap_rows_and_keeps_in_window_ones() {
        // Arrange: one gap row past a 30-day retention and one inside it.
        let (_dir, path) = temp_path();
        {
            let db = crate::db::open(&path).expect("seed open");
            let now = now_epoch_ms();
            let day = 86_400_000i64;
            for (ts, dropped) in [(now - 40 * day, 7), (now - day, 3)] {
                db.conn()
                    .execute(
                        "INSERT INTO ledger_gaps (ts_ms, cause, dropped) \
                         VALUES (?1, 'queue_full', ?2)",
                        rusqlite::params![ts, dropped],
                    )
                    .expect("seed gap");
            }
        }

        // Act
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 30);
        drop(handle);
        drain_writer(writer);

        // Assert: only the in-window row survives.
        let conn = Connection::open(&path).expect("read");
        let survivors: Vec<i64> = conn
            .prepare("SELECT dropped FROM ledger_gaps")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("collect");
        assert_eq!(survivors, vec![3]);
    }

    #[test]
    fn retention_zero_keeps_everything_at_startup() {
        // Arrange
        let (_dir, path) = temp_path();
        {
            let db = crate::db::open(&path).expect("seed open");
            db.conn()
                .execute(
                    "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                     requested_model, alias, stream, outcome, latency_ms, tool_count, \
                     msg_count, attempt_count, fallback_count) \
                     VALUES (0, 0, 'ancient', 'openai', 'm', 'a', 0, 'ok', 0, 0, 0, 1, 0)",
                    [],
                )
                .expect("seed insert");
        }

        // Act
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
        drop(handle);
        drain_writer(writer);

        // Assert: retention=0 means no prune.
        assert_eq!(row_count(&path), 1);
    }

    /// Build a representative capability event.
    fn capability_event(capability: &str) -> CapabilityEvent {
        CapabilityEvent {
            ts: 456,
            lane_key: "gpt-nick".to_string(),
            capability: capability.to_string(),
            verdict: "verified".to_string(),
            phase: "f3".to_string(),
            source: "live".to_string(),
            tier: "self-identifying".to_string(),
            evidence_class: Some("probe_ok".to_string()),
            upstream_token: None,
            catalog_version: 8,
            overlay_revision: 2,
            provider_kind: None,
            vocab_version: None,
        }
    }

    fn capability_event_row_count(path: &PathBuf) -> i64 {
        let conn = Connection::open(path).expect("read open");
        conn.query_row("SELECT COUNT(*) FROM capability_events", [], |r| r.get(0))
            .expect("count")
    }

    /// Spin until the capability-event persisted counter reaches `want` or a
    /// deadline passes; returns whether it was reached.
    fn wait_capability_events_persisted(counters: &Arc<UsageCounters>, want: u64) -> bool {
        let deadline = std::time::Instant::now() + WRITER_HANG_LIMIT;
        while counters.capability_events_persisted() < want {
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[test]
    fn capability_event_round_trips_through_the_shared_writer() {
        // Arrange
        let (_dir, path) = temp_path();
        let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);

        // Act
        handle.try_send_capability_event_in_generation(capability_event("web_search"), 1);
        assert!(
            wait_capability_events_persisted(handle.counters(), 1),
            "capability event not persisted"
        );
        drop(handle);
        drain_writer(writer);

        // Assert: the row round-trips through the one actor / one connection
        // with every column intact, and request rows are untouched.
        assert_eq!(capability_event_row_count(&path), 1);
        assert_eq!(row_count(&path), 0);
        let conn = Connection::open(&path).expect("read");
        let rows = crate::query::read_capability_events_after(&conn, 0, 10).expect("read back");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.ts, 456);
        assert_eq!(row.lane_key.as_deref(), Some("gpt-nick"));
        assert_eq!(row.capability.as_deref(), Some("web_search"));
        assert_eq!(row.verdict.as_deref(), Some("verified"));
        assert_eq!(row.phase.as_deref(), Some("f3"));
        assert_eq!(row.source.as_deref(), Some("live"));
        assert_eq!(row.tier.as_deref(), Some("self-identifying"));
        assert_eq!(row.evidence_class.as_deref(), Some("probe_ok"));
        assert_eq!(row.upstream_token, None);
        assert_eq!(row.catalog_version, Some(8));
        assert_eq!(row.overlay_revision, Some(2));
    }

    #[tokio::test]
    async fn full_channel_drops_capability_events_without_blocking() {
        // Arrange: a handle over a channel whose receiver is never polled.
        let capacity = 2usize;
        let (tx, _rx) = mpsc::channel::<WriterMessage>(capacity);
        let counters = Arc::new(UsageCounters::default());
        let handle = UsageHandle::new(tx, Arc::clone(&counters));

        // Act: send well past capacity on a runtime. An enqueue that waited for
        // a free slot would wait for good.
        let sends = 50usize;
        let runtime = tokio::runtime::Handle::current();
        returned_by(move || {
            runtime.block_on(async move {
                for i in 0..sends {
                    let event = capability_event(&format!("cap-{i}"));
                    handle.try_send_capability_event_in_generation(event, 1);
                }
            });
        });

        // Assert: exact split of enqueued (capacity) vs overflow drops (the
        // rest), tracked on the capability-event counters.
        assert_eq!(counters.capability_events_enqueued(), capacity as u64);
        assert_eq!(
            counters.capability_events_dropped_full(),
            (sends - capacity) as u64
        );
    }
}
