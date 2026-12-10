//! A usage writer stopped while a producer handle is still alive reports its
//! drain as timed out with what it saw queued at the deadline, and the
//! daemon's closing line warns only when rows were or may have been lost.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use routectl_testkit::{CapturedEvent, capture_events};
use routectl_usage::{
    CHANNEL_CAPACITY, QueueAtDeadline, ShutdownOutcome, UsageCounters, UsageHandle, UsageRecord,
    UsageWriter, WriterMessage,
};
use rusqlite::Connection;
use tokio::sync::mpsc;
use tracing::Level;

use super::log_usage_drain_outcome;

const TEST_DRAIN_DEADLINE: Duration = Duration::from_millis(200);
const QUEUED_ROWS: u64 = 3;
const WRITER_TARGET: &str = "routectl_usage::writer";
const SERVE_TARGET: &str = "routectl_cli::server::serve";

fn row(request_id: &str) -> UsageRecord {
    UsageRecord {
        request_id: request_id.to_string(),
        ..UsageRecord::default()
    }
}

fn wait_persisted(handle: &UsageHandle, want: u64) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while handle.counters().persisted() < want {
        assert!(
            Instant::now() < deadline,
            "the writer never persisted a row"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Shut the writer down while `keep_alive` holds the channel open, and log the
/// daemon's closing line for the outcome, capturing every event.
fn shut_down_held_open<T>(
    writer: UsageWriter,
    keep_alive: T,
) -> (ShutdownOutcome, Vec<CapturedEvent>) {
    let writer = writer.with_drain_deadline(TEST_DRAIN_DEADLINE);
    let mut outcome = None;
    let events = capture_events(|| {
        let result = writer.shutdown();
        log_usage_drain_outcome(result);
        outcome = Some(result);
    });
    drop(keep_alive);
    (outcome.expect("shutdown ran"), events)
}

fn only_event<'a>(events: &'a [CapturedEvent], target: &str, prefix: &str) -> &'a CapturedEvent {
    let matching: Vec<&CapturedEvent> = events
        .iter()
        .filter(|e| e.target == target && e.message.starts_with(prefix))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "want exactly one `{prefix}` event from {target}, got {:?}",
        messages(events)
    );
    matching[0]
}

fn writer_deadline_line(events: &[CapturedEvent]) -> &CapturedEvent {
    only_event(
        events,
        WRITER_TARGET,
        "usage writer drain deadline exceeded",
    )
}

fn serve_stop_line(events: &[CapturedEvent]) -> &CapturedEvent {
    only_event(
        events,
        SERVE_TARGET,
        "usage writer stopped at its drain deadline",
    )
}

fn messages(events: &[CapturedEvent]) -> Vec<(Level, &str)> {
    events
        .iter()
        .map(|e| (e.level, e.message.as_str()))
        .collect()
}

fn assert_never_logs_drained(events: &[CapturedEvent]) {
    assert!(
        !events
            .iter()
            .any(|e| e.message.starts_with("usage writer drained")),
        "a timed-out drain must never log drained, got {:?}",
        messages(events)
    );
}

#[test]
fn deadline_with_an_empty_queue_logs_info_and_no_warning() {
    // Arrange: the consumer has written its one row and waits on an open,
    // empty channel.
    let dir = tempfile::tempdir().expect("tempdir");
    let (handle, writer) = UsageWriter::start(dir.path().join("usage.db"), CHANNEL_CAPACITY, 0);
    handle.try_send(row("before-shutdown"));
    wait_persisted(&handle, 1);

    // Act
    let (outcome, events) = shut_down_held_open(writer, handle);

    // Assert
    assert_eq!(
        outcome,
        ShutdownOutcome::TimedOut {
            queue: QueueAtDeadline::Empty
        }
    );
    let writer_line = writer_deadline_line(&events);
    assert_eq!(
        (writer_line.level, writer_line.message.as_str()),
        (
            Level::INFO,
            "usage writer drain deadline exceeded -- senders still open, queue empty"
        )
    );
    let stop_line = serve_stop_line(&events);
    assert_eq!(
        (stop_line.level, stop_line.message.as_str()),
        (
            Level::INFO,
            "usage writer stopped at its drain deadline; no queued rows were lost"
        )
    );
    assert!(
        events.iter().all(|e| e.level != Level::WARN),
        "no row was lost, so nothing may warn: {:?}",
        messages(&events)
    );
    assert_never_logs_drained(&events);
}

/// A writer whose consumer cannot reach the channel: another connection holds
/// the write lock, so its startup work waits in the busy handler, and every
/// row sent stays queued.
fn writer_with_queued_rows(path: &Path) -> (UsageHandle, UsageWriter, Connection) {
    drop(routectl_usage::open(path).expect("seed db"));
    let lock = Connection::open(path).expect("lock connection");
    lock.execute_batch("BEGIN IMMEDIATE")
        .expect("take the write lock");
    let (handle, writer) = UsageWriter::start(path.to_path_buf(), CHANNEL_CAPACITY, 1);
    for i in 0..QUEUED_ROWS {
        handle.try_send(row(&format!("queued-{i}")));
    }
    (handle, writer, lock)
}

#[test]
fn deadline_with_queued_rows_warns_with_the_abandoned_count() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let (handle, writer, lock) = writer_with_queued_rows(&dir.path().join("usage.db"));

    // Act
    let (outcome, events) = shut_down_held_open(writer, (handle, lock));

    // Assert
    assert_eq!(
        outcome,
        ShutdownOutcome::TimedOut {
            queue: QueueAtDeadline::Abandoned(QUEUED_ROWS)
        }
    );
    let writer_line = writer_deadline_line(&events);
    assert_eq!(
        (
            writer_line.level,
            writer_line.message.as_str(),
            writer_line.field("abandoned")
        ),
        (
            Level::WARN,
            "usage writer drain deadline exceeded -- queued rows abandoned",
            Some(QUEUED_ROWS.to_string().as_str())
        )
    );
    let stop_line = serve_stop_line(&events);
    assert_eq!(
        (
            stop_line.level,
            stop_line.message.as_str(),
            stop_line.field("abandoned")
        ),
        (
            Level::WARN,
            "usage writer stopped at its drain deadline; queued rows were abandoned",
            Some(QUEUED_ROWS.to_string().as_str())
        )
    );
    assert_never_logs_drained(&events);
}

fn wait_handling(handle: &UsageHandle, want: bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while handle.counters().is_handling_message() != want {
        assert!(
            Instant::now() < deadline,
            "the writer never reached handling={want}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn deadline_while_the_writer_holds_the_last_row_warns_it_abandoned() {
    // Arrange: an idle writer takes one row off the channel and waits in the
    // busy handler, because another connection holds the write lock. The
    // channel is empty, but that row is not written.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.db");
    drop(routectl_usage::open(&path).expect("seed db"));
    let (handle, writer) = UsageWriter::start(path.clone(), CHANNEL_CAPACITY, 0);
    handle.try_send(row("before-lock"));
    wait_persisted(&handle, 1);
    wait_handling(&handle, false);
    let lock = Connection::open(&path).expect("lock connection");
    lock.execute_batch("BEGIN IMMEDIATE")
        .expect("take the write lock");
    handle.try_send(row("held-by-the-writer"));
    wait_handling(&handle, true);

    // Act
    let (outcome, events) = shut_down_held_open(writer, (handle, lock));

    // Assert
    assert_eq!(
        outcome,
        ShutdownOutcome::TimedOut {
            queue: QueueAtDeadline::Abandoned(1)
        }
    );
    let writer_line = writer_deadline_line(&events);
    assert_eq!(
        (writer_line.level, writer_line.field("abandoned")),
        (Level::WARN, Some("1"))
    );
    let stop_line = serve_stop_line(&events);
    assert_eq!(
        (stop_line.level, stop_line.field("abandoned")),
        (Level::WARN, Some("1"))
    );
}

#[test]
fn deadline_without_a_queue_view_warns_rows_may_be_lost() {
    // Arrange: a writer over a channel the test owns cannot read the queue
    // depth, and the held sender keeps the drain from finishing.
    let dir = tempfile::tempdir().expect("tempdir");
    let (tx, rx) = mpsc::channel::<WriterMessage>(CHANNEL_CAPACITY);
    let writer = UsageWriter::start_over_channel(
        dir.path().join("usage.db"),
        0,
        rx,
        Arc::new(UsageCounters::default()),
    );

    // Act
    let (outcome, events) = shut_down_held_open(writer, tx);

    // Assert
    assert_eq!(
        outcome,
        ShutdownOutcome::TimedOut {
            queue: QueueAtDeadline::Unknown
        }
    );
    let writer_line = writer_deadline_line(&events);
    assert_eq!(
        (writer_line.level, writer_line.message.as_str()),
        (
            Level::WARN,
            "usage writer drain deadline exceeded -- queued rows abandoned, count unknown"
        )
    );
    let stop_line = serve_stop_line(&events);
    assert_eq!(
        (
            stop_line.level,
            stop_line.message.as_str(),
            stop_line.field("abandoned")
        ),
        (
            Level::WARN,
            "usage writer stopped at its drain deadline; queued rows may be lost",
            None
        )
    );
    assert_never_logs_drained(&events);
}
