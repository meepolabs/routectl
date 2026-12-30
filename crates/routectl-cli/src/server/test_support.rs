//! Shared unit-test helpers used by more than one server sidecar.

use std::path::PathBuf;

use routectl_router::Config;
use routectl_usage::test_support::{Losses, drain_writer, drain_writer_with_losses, start_writer};
use routectl_usage::{CHANNEL_CAPACITY, UsageHandle, UsageWriter};
use tokio::sync::watch;

/// Point a config's usage DB at a per-test tempdir so server tests
/// never touch the real `~/.config/routectl/usage.db` (the
/// `UsageConfig` default). Returns the `TempDir` guard the caller
/// MUST keep alive for the test's duration. Isolating the path --
/// rather than disabling usage -- keeps the writer wiring exercised.
pub(super) fn isolate_usage_db(config: &mut Config) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("usage tempdir");
    config.usage.db_path = dir.path().join("usage.db");
    dir
}

/// [`drain_writer`] from an async test: stop `writer`, wait until every record
/// it was sent is on disk, and fail naming the cause when that does not happen.
///
/// Drop every `UsageHandle` clone first. The tempdir guard returned by
/// [`isolate_usage_db`] can be dropped afterwards, since the writer is gone.
pub async fn drain_usage_writer_strict(writer: UsageWriter) {
    on_the_blocking_pool(move || drain_writer(writer)).await;
}

/// [`drain_writer_with_losses`] from an async test, for one that loses records
/// on purpose and asserts which.
#[must_use = "a test that loses records on purpose asserts which"]
pub async fn drain_usage_writer_with_losses(writer: UsageWriter) -> Losses {
    on_the_blocking_pool(move || drain_writer_with_losses(writer)).await
}

/// Run `drain` off the runtime's workers; its panic is the caller's.
async fn on_the_blocking_pool<T: Send + 'static>(drain: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(drain).await {
        Ok(drained) => drained,
        Err(failed) => std::panic::resume_unwind(failed.into_panic()),
    }
}

/// A shutdown receiver that never fires, for reload tests whose subject is not
/// the shutdown race. The sender is leaked deliberately: dropping it would make
/// `changed()` resolve immediately and abandon every boundary under test.
pub(super) fn never_shutdown() -> watch::Receiver<()> {
    let (tx, rx) = watch::channel(());
    std::mem::forget(tx);
    rx
}

/// A live writer over a fresh database, plus the tempdir guard and the path a
/// second connection reads through.
///
/// The file is brought to its settled state HERE, by a full start-and-drain
/// cycle of a throwaway writer, before the returned writer starts. The writer
/// performs its one-time open steps on its own thread, which a reader racing it
/// sees as a still-changing file -- so a fixture that skipped this could count a
/// row the open wrote as one the behavior under test added. After the cycle,
/// the returned writer's open changes nothing a second connection can see.
///
/// The settle cycle's blocking shutdown runs on the blocking pool, so a caller
/// on a current-thread runtime does not stall its only worker.
pub(super) async fn live_usage_writer() -> (tempfile::TempDir, PathBuf, UsageHandle, UsageWriter) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let (settle_handle, settle_writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    drop(settle_handle);
    drain_usage_writer_strict(settle_writer).await;
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    (dir, path, handle, writer)
}

/// The drain returns only once a queued row is durable: a reader opening the
/// database right after it sees the row, with no polling in between.
#[tokio::test]
async fn drain_usage_writer_strict_persists_a_queued_row_before_returning() {
    // Arrange: a writer over a database it has not created yet, one row queued,
    // and the only producer handle released so the channel can close.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.db");
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    handle.try_send(routectl_usage::UsageRecord {
        request_id: "drained-row".to_string(),
        outcome: routectl_usage::Outcome::Ok,
        ..routectl_usage::UsageRecord::default()
    });
    drop(handle);

    // Act
    drain_usage_writer_strict(writer).await;

    // Assert
    let db = routectl_usage::open_readonly(&path).expect("read-only open");
    let ids: Vec<String> = db
        .conn()
        .prepare("SELECT request_id FROM requests")
        .expect("prepare")
        .query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("request ids");
    assert_eq!(ids, vec!["drained-row".to_string()]);
}

/// What the drain found reaches the test that awaits it: here a record the
/// ledger refuses. Why a drain fails is covered beside [`drain_writer`].
#[tokio::test]
#[should_panic(expected = "lost records")]
async fn drain_usage_writer_strict_fails_when_a_record_is_lost() {
    // Arrange: the path is a directory, so the writer has no ledger.
    let dir = tempfile::tempdir().expect("tempdir");
    let (handle, writer) = UsageWriter::start(dir.path().to_path_buf(), CHANNEL_CAPACITY, 0);
    handle.try_send(routectl_usage::UsageRecord::default());
    drop(handle);

    // Act + Assert
    drain_usage_writer_strict(writer).await;
}
