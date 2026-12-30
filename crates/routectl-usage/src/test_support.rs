//! Test-only: stop a usage writer and hear what went wrong, and start one on
//! a ledger that needs no migration. Never compiled into a release build.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::{QueueAtDeadline, ShutdownOutcome, UsageCounters, UsageHandle, UsageWriter};

/// How long a test waits for the usage writer before it calls the wait a hang.
///
/// More than ten times the slowest start measured under load: 9.4 s to create
/// a ledger, and 3.4 s to open a copied one, with four `routectl-cli` library
/// suites running at once at 24 test threads each on 24 processors.
pub const WRITER_HANG_LIMIT: Duration = Duration::from_mins(2);

/// Records that never reached the ledger, by the counter that saw them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Losses {
    /// Request rows a full queue refused.
    pub requests_queue_full: u64,
    /// Request rows sent after the writer was gone.
    pub requests_writer_gone: u64,
    /// Capability events a full queue refused.
    pub capability_events_queue_full: u64,
    /// Capability events sent after the writer was gone.
    pub capability_events_writer_gone: u64,
    /// Account readings a full queue refused.
    pub account_readings_queue_full: u64,
    /// Account readings sent after the writer was gone.
    pub account_readings_writer_gone: u64,
    /// Account readings the writer could not store.
    pub account_readings_write_errors: u64,
    /// Everything else the writer could not store, a failed open included.
    pub write_errors: u64,
}

impl Losses {
    fn counted(counters: &UsageCounters) -> Self {
        Self {
            requests_queue_full: counters.dropped_full(),
            requests_writer_gone: counters.dropped_closed(),
            capability_events_queue_full: counters.capability_events_dropped_full(),
            capability_events_writer_gone: counters.capability_writer_unavailable(),
            account_readings_queue_full: counters.account_readings_dropped_full(),
            account_readings_writer_gone: counters.account_readings_dropped_closed(),
            account_readings_write_errors: counters.account_readings_write_errors(),
            write_errors: counters.write_errors(),
        }
    }
}

/// Stop `writer` and wait until every record it was sent is on disk.
///
/// Drop every [`UsageHandle`] first: one still alive keeps the writer waiting
/// for more. Blocks, so an async test calls it through [`on_the_blocking_pool`].
///
/// # Panics
///
/// When the writer does not finish within [`WRITER_HANG_LIMIT`], when its
/// thread panicked, and when it lost a record; the message says which. A test
/// that loses records on purpose uses [`drain_writer_with_losses`].
pub fn drain_writer(writer: UsageWriter) {
    drain_writer_within(writer, WRITER_HANG_LIMIT);
}

/// [`drain_writer`], returning what was lost instead of failing on it.
#[must_use = "a test that loses records on purpose asserts which"]
pub fn drain_writer_with_losses(writer: UsageWriter) -> Losses {
    losses_after_drain(writer, WRITER_HANG_LIMIT)
}

fn drain_writer_within(writer: UsageWriter, limit: Duration) {
    let losses = losses_after_drain(writer, limit);
    assert!(
        losses == Losses::default(),
        "the usage writer finished but lost records: {losses:?}"
    );
}

fn losses_after_drain(writer: UsageWriter, limit: Duration) -> Losses {
    let counters = std::sync::Arc::clone(writer.counters());
    let outcome = writer.with_drain_deadline(limit).shutdown();
    if let Some(cause) = unfinished(outcome, limit) {
        panic!("the usage writer did not finish: {cause}");
    }
    Losses::counted(&counters)
}

/// Run a blocking `drain` from an async test, off the runtime's workers; its
/// panic becomes the caller's, message included.
pub async fn on_the_blocking_pool<T: Send + 'static>(
    drain: impl FnOnce() -> T + Send + 'static,
) -> T {
    match tokio::task::spawn_blocking(drain).await {
        Ok(drained) => drained,
        Err(failed) => std::panic::resume_unwind(failed.into_panic()),
    }
}

/// Why a drain did not finish; `None` when it did.
fn unfinished(outcome: ShutdownOutcome, limit: Duration) -> Option<String> {
    let held = |queue: &str| {
        format!(
            "a UsageHandle is still alive after {limit:?}, so the writer waits for more; {queue}"
        )
    };
    match outcome {
        ShutdownOutcome::Drained => None,
        ShutdownOutcome::Panicked => Some("its thread panicked".to_string()),
        ShutdownOutcome::TimedOut { queue } => Some(match queue {
            QueueAtDeadline::Empty => held("its queue is empty"),
            QueueAtDeadline::Abandoned(messages) => {
                held(&format!("{messages} messages are not written"))
            }
            QueueAtDeadline::Unknown => format!(
                "it is still working after {limit:?} and no UsageHandle is left (over a channel \
                 the test made itself, a sender may still be alive: the writer cannot see it)"
            ),
        }),
    }
}

/// [`UsageWriter::start`] over a ledger [`prepare_ledger`] put in place, for
/// tests that are not about creating or upgrading one.
///
/// # Panics
///
/// As [`prepare_ledger`]. A test of a ledger that cannot be opened calls
/// [`UsageWriter::start`].
pub fn start_writer(
    path: PathBuf,
    capacity: usize,
    retention_days: u32,
) -> (UsageHandle, UsageWriter) {
    prepare_ledger(&path);
    UsageWriter::start(path, capacity, retention_days)
}

/// Put an empty ledger of the current schema at `path`; anything already
/// there stays as it is. Safe to call for one path from several threads.
///
/// Every ledger is a copy of one [`crate::open`] made for this process, which
/// spares each test the whole migration ladder. A copy keeps the creation time
/// of that first ledger, so a test of `created_at_ms` uses a real open.
///
/// # Panics
///
/// When the ledger cannot be written, or its folder's file system has no hard
/// links.
pub fn prepare_ledger(path: &Path) {
    static EMPTY_LEDGER: OnceLock<Vec<u8>> = OnceLock::new();

    if path.exists() {
        return;
    }
    crate::db::ensure_parent_dir(path).expect("create the ledger's folder");
    let image = EMPTY_LEDGER.get_or_init(|| {
        ledger_image(path, |staged| {
            drop(crate::open(staged).expect("create the first ledger"));
        })
    });
    publish(path, image);
}

/// The bytes of the ledger `create` makes beside `path`. `path` itself is
/// never touched, so a `create` that fails leaves nothing there.
fn ledger_image(path: &Path, create: impl FnOnce(&Path) + Send) -> Vec<u8> {
    let staged = StagedFile::beside(path);
    // On a thread of its own, so a test that captures its own thread's log
    // lines never sees these.
    std::thread::scope(|scope| {
        scope
            .spawn(|| create(&staged.0))
            .join()
            .expect("the thread that creates the first ledger");
    });
    // Closing the only connection emptied the write-ahead log into the file
    // and removed it, so the file alone is the whole ledger.
    std::fs::read(&staged.0).expect("read the first ledger")
}

/// Put `image` at `path` whole, or leave the file that is already there: a
/// hard link never replaces one.
fn publish(path: &Path, image: &[u8]) {
    let staged = StagedFile::beside(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
        .open(&staged.0)
        .and_then(|mut file| file.write_all(image))
        .expect("write the empty ledger");
    match std::fs::hard_link(&staged.0, path) {
        Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => {
            panic!("hard-link the empty ledger to {}: {err}", path.display())
        }
        _ => {}
    }
}

/// A name beside a ledger that no other caller uses. Dropping it removes the
/// file and what SQLite may have left next to it.
struct StagedFile(PathBuf);

impl StagedFile {
    fn beside(path: &Path) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(with_suffix(
            path,
            &format!(".staged-{}-{n}", std::process::id()),
        ))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            // Most of these never existed, and a second panic during an
            // unwind would abort the whole test process.
            let _ = std::fs::remove_file(with_suffix(&self.0, suffix));
        }
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
#[path = "test_support_tests.rs"]
mod tests;
