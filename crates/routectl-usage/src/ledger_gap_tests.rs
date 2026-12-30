use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tokio::sync::mpsc;

use super::{GapTracker, QUEUE_FULL_CAUSE, WRITE_ERROR_CAUSE};
use crate::handle::{UsageCounters, UsageHandle};
use crate::record::UsageRecord;
use crate::schema::CREATE_LEDGER_GAPS_TABLE;
use crate::test_support::{
    Losses, WRITER_HANG_LIMIT, drain_writer, drain_writer_with_losses, start_writer,
};
use crate::writer::{UsageWriter, WriterMessage};

/// Bound on any send loop below: a regression that blocks fails here
/// instead of hanging the suite.
const BOUND: Duration = Duration::from_secs(5);

fn record(request_id: &str) -> UsageRecord {
    UsageRecord {
        request_id: request_id.to_string(),
        ..UsageRecord::default()
    }
}

fn handle_over(tx: mpsc::Sender<WriterMessage>, counters: &Arc<UsageCounters>) -> UsageHandle {
    UsageHandle::new(tx, Arc::clone(counters))
}

/// Send `n` records from another thread and fail if the loop does not finish
/// within `BOUND` of the thread running, so a blocking `try_send` is a
/// failure, not a hang.
fn send_within_bound(handle: &UsageHandle, prefix: &str, n: usize) {
    let (running_tx, running_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = handle.clone();
    let prefix = prefix.to_string();
    std::thread::spawn(move || {
        let _ = running_tx.send(());
        for i in 0..n {
            handle.try_send(record(&format!("{prefix}-{i}")));
        }
        let _ = done_tx.send(());
    });
    running_rx
        .recv_timeout(WRITER_HANG_LIMIT)
        .expect("the sending thread never ran");
    done_rx
        .recv_timeout(BOUND)
        .expect("try_send blocked: the send loop did not finish within the bound");
}

fn gap_rows(path: &Path) -> Vec<(String, i64)> {
    let conn = Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare("SELECT cause, dropped FROM ledger_gaps ORDER BY rowid")
        .expect("prepare");
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn queue_full(records: usize) -> Losses {
    Losses {
        requests_queue_full: records as u64,
        ..Losses::default()
    }
}

fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + WRITER_HANG_LIMIT;
    while !done() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Fill a capacity-`capacity` channel and overflow it by `overflow`, then take
/// the queued messages back out so the receiver is empty. Returns the
/// receiver with every sender dropped (closed) and the counters carrying
/// exactly `overflow` full drops.
fn overflowed_then_drained(
    capacity: usize,
    overflow: usize,
) -> (mpsc::Receiver<WriterMessage>, Arc<UsageCounters>) {
    let (tx, mut rx) = mpsc::channel::<WriterMessage>(capacity);
    let counters = Arc::new(UsageCounters::default());
    let handle = handle_over(tx, &counters);
    send_within_bound(&handle, "burst", capacity + overflow);
    drop(handle);
    while rx.try_recv().is_ok() {}
    (rx, counters)
}

#[test]
fn saturated_channel_counts_only_full_drops_without_blocking() {
    // Arrange: a capacity-N channel whose receiver is held and never polled.
    let capacity = 4;
    let overflow = 3;
    let (tx, _held_rx) = mpsc::channel::<WriterMessage>(capacity);
    let counters = Arc::new(UsageCounters::default());
    let handle = handle_over(tx, &counters);

    // Act
    send_within_bound(&handle, "sat", capacity + overflow);

    // Assert
    assert_eq!(counters.enqueued(), capacity as u64);
    assert_eq!(counters.dropped_full(), overflow as u64);
    assert_eq!(counters.dropped_closed(), 0);
}

#[test]
fn closed_channel_counts_closed_drops_and_leaves_full_unchanged() {
    // Arrange: overflow first so the full counter has a nonzero baseline,
    // then close the channel by dropping the receiver.
    let capacity = 2;
    let overflow = 3;
    let after_close = 4;
    let (tx, rx) = mpsc::channel::<WriterMessage>(capacity);
    let counters = Arc::new(UsageCounters::default());
    let handle = handle_over(tx, &counters);
    send_within_bound(&handle, "pre", capacity + overflow);
    drop(rx);

    // Act
    send_within_bound(&handle, "post", after_close);

    // Assert
    assert_eq!(counters.dropped_closed(), after_close as u64);
    assert_eq!(counters.dropped_full(), overflow as u64);
}

#[test]
fn next_drain_writes_one_gap_row_and_a_drain_without_new_drops_writes_none() {
    // Arrange: overflow a held channel before the writer consumes it.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let capacity = 4;
    let overflow = 3;
    let (tx, rx) = mpsc::channel::<WriterMessage>(capacity);
    let counters = Arc::new(UsageCounters::default());
    let handle = handle_over(tx, &counters);
    send_within_bound(&handle, "held", capacity + overflow);

    // Act 1: the writer drains the queued rows.
    let writer = UsageWriter::start_over_channel(path.clone(), 0, rx, Arc::clone(&counters));
    assert!(wait_until(|| counters.persisted() == capacity as u64));

    // Assert 1: one gap row with the whole delta, written while the writer
    // is still running (not by the shutdown check).
    assert!(
        wait_until(|| !gap_rows(&path).is_empty()),
        "no gap row while running"
    );
    let expected = vec![(QUEUE_FULL_CAUSE.to_string(), overflow as i64)];
    assert_eq!(gap_rows(&path), expected);

    // Act 2: a later drain with no new drops, then shutdown.
    handle.try_send(record("later"));
    assert!(wait_until(|| counters.persisted() == capacity as u64 + 1));
    let rows_before_shutdown = gap_rows(&path);
    drop(handle);
    assert_eq!(drain_writer_with_losses(writer), queue_full(overflow));

    // Assert 2: neither the later drain nor shutdown added a row.
    assert_eq!(rows_before_shutdown, expected);
    assert_eq!(gap_rows(&path), expected);
}

#[test]
fn drops_followed_by_shutdown_with_no_further_message_still_write_the_gap_row() {
    // Arrange: every queued message already taken back out, so the writer
    // receives nothing and only its after-loop check can see the drops.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let overflow = 5;
    let (rx, counters) = overflowed_then_drained(2, overflow);

    // Act
    let writer = UsageWriter::start_over_channel(path.clone(), 0, rx, Arc::clone(&counters));
    assert_eq!(drain_writer_with_losses(writer), queue_full(overflow));

    // Assert
    assert_eq!(
        gap_rows(&path),
        vec![(QUEUE_FULL_CAUSE.to_string(), overflow as i64)]
    );
}

#[test]
fn gap_row_survives_a_writer_restart_on_the_same_file() {
    // Arrange: a first writer records a gap and stops.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let overflow = 3;
    let (rx, counters) = overflowed_then_drained(2, overflow);
    let losses = drain_writer_with_losses(UsageWriter::start_over_channel(
        path.clone(),
        0,
        rx,
        counters,
    ));
    assert_eq!(losses, queue_full(overflow));
    let expected = vec![(QUEUE_FULL_CAUSE.to_string(), overflow as i64)];
    assert_eq!(
        gap_rows(&path),
        expected,
        "premise: the first writer recorded the gap"
    );

    // Act: a second writer opens the same file, writes a row, stops.
    let (handle, writer) = start_writer(path.clone(), 4, 0);
    handle.try_send(record("after-restart"));
    assert!(wait_until(|| writer.counters().persisted() == 1));
    drop(handle);
    drain_writer(writer);

    // Assert
    assert_eq!(gap_rows(&path), expected);
}

type GapRow = (i64, String, i64);

fn conn_with_table() -> Connection {
    let conn = Connection::open_in_memory().expect("in-memory db");
    conn.execute_batch(CREATE_LEDGER_GAPS_TABLE)
        .expect("create table");
    conn
}

fn stamped_rows(conn: &Connection) -> Vec<GapRow> {
    conn.prepare("SELECT ts_ms, cause, dropped FROM ledger_gaps ORDER BY rowid")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn lost(ts_ms: i64, dropped: i64) -> GapRow {
    (ts_ms, WRITE_ERROR_CAUSE.to_string(), dropped)
}

fn full(ts_ms: i64, dropped: i64) -> GapRow {
    (ts_ms, QUEUE_FULL_CAUSE.to_string(), dropped)
}

#[test]
fn each_distinct_start_of_the_failed_inserts_gets_one_row_with_its_count() {
    let cases: [(&str, Vec<i64>, Vec<GapRow>); 3] = [
        (
            "two starts one millisecond apart",
            vec![1_000, 1_001],
            vec![lost(1_000, 1), lost(1_001, 1)],
        ),
        ("equal starts", vec![1_000, 1_000], vec![lost(1_000, 2)]),
        (
            "lost out of start order",
            vec![1_007, 1_900, 1_100, 1_007],
            vec![lost(1_007, 2), lost(1_100, 1), lost(1_900, 1)],
        ),
    ];
    for (name, starts, want) in cases {
        // Arrange
        let conn = conn_with_table();
        let mut tracker = GapTracker::default();
        for ts_start in &starts {
            tracker.record_lost_write(*ts_start);
        }

        // Act: recorded a day later.
        let recorded = tracker
            .persist_new_losses(&conn, 0, 86_400_000, true)
            .expect("insert");

        // Assert
        assert_eq!(recorded, Some(starts.len() as u64), "{name}");
        assert_eq!(stamped_rows(&conn), want, "{name}");
    }
}

#[test]
fn a_failed_gap_write_keeps_every_loss_pending_and_counts_none_twice() {
    // Arrange: the table refuses the last of the three rows, so the two
    // before it are inserted and have to be rolled back.
    let conn = conn_with_table();
    conn.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON ledger_gaps WHEN NEW.dropped = 1
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .expect("trigger");
    let mut tracker = GapTracker::default();
    tracker.record_lost_write(10);
    tracker.record_lost_write(10);
    tracker.record_lost_write(11);

    // Act
    let refused = tracker.persist_new_losses(&conn, 4, 1, true);
    let after_refusal = stamped_rows(&conn);
    conn.execute_batch("DROP TRIGGER refuse").expect("drop");
    let recorded = tracker
        .persist_new_losses(&conn, 6, 2, true)
        .expect("insert");
    let repeat = tracker
        .persist_new_losses(&conn, 6, 3, true)
        .expect("no-op");

    // Assert: the retry carries every loss, the refused attempt included.
    assert!(refused.is_err());
    assert_eq!(after_refusal, []);
    assert_eq!(recorded, Some(9));
    assert_eq!(repeat, None);
    assert_eq!(stamped_rows(&conn), [full(2, 6), lost(10, 2), lost(11, 1)]);
}

#[test]
fn failed_inserts_alone_wait_until_writing_works() {
    // Arrange
    let conn = conn_with_table();
    let mut tracker = GapTracker::default();
    tracker.record_lost_write(10);

    // Act
    let waiting = tracker
        .persist_new_losses(&conn, 0, 20, false)
        .expect("no-op");
    let with_new_drops = tracker
        .persist_new_losses(&conn, 3, 30, false)
        .expect("insert");

    // Assert: new queue-full drops are attempted anyway, and carry them along.
    assert_eq!(waiting, None);
    assert_eq!(with_new_drops, Some(4));
    assert_eq!(stamped_rows(&conn), [full(30, 3), lost(10, 1)]);
}
