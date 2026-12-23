//! Tests for the one-time clear as a step of the writer's startup: its place
//! after the retention prune, its log lines, and a writer that keeps working
//! when it fails.

use std::path::Path;

use rusqlite::OpenFlags;
use tracing_test::traced_test;

use super::*;
use crate::capability_batch::BatchCommit;
use crate::speculative_clear::test_support::{
    self as ledgers, Ledger, ROWS_WITH_VALUES, fill, kept, marker, speculative_cells,
};

const DAY_MS: i64 = 86_400_000;

fn usage_row(request_id: &str) -> UsageRecord {
    UsageRecord {
        request_id: request_id.to_string(),
        ..UsageRecord::default()
    }
}

/// One daemon lifetime of the writer with no traffic.
fn restart(path: &Path, retention_days: u32) {
    let (handle, writer) = UsageWriter::start(path.to_path_buf(), CHANNEL_CAPACITY, retention_days);
    until("the clear finishes", || {
        marker(&separate_reader(path)).is_some()
    });
    drop(handle);
    assert_eq!(writer.shutdown(), ShutdownOutcome::Drained);
}

fn until(what: &str, done: impl Fn() -> bool) {
    let limit = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < limit, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Run the clear as an idle writer does, until it finishes or stops.
fn run_to_its_end(state: &mut WriterState) {
    let counters = Arc::new(UsageCounters::default());
    let mut clear = state.pending_clear();
    for _ in 0..1_000 {
        let Some(pending) = clear else { break };
        clear = state.run_clear_unit(pending, &counters);
    }
    assert!(clear.is_none(), "still going after 1000 turns");
    assert_eq!(counters.write_errors(), 0);
}

fn separate_reader(path: &Path) -> Connection {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("read-only open")
}

/// The writer whose clear stopped records `request_id`, a separate
/// connection finds it, and a restart then clears the ledger.
fn same_writer_persists_and_a_restart_completes(
    state: WriterState,
    ledger: &Ledger,
    left_to_clear: usize,
) {
    let mut state = state;
    let counters = Arc::new(UsageCounters::default());
    state.persist(&usage_row("after-the-failure"), &counters);
    assert_eq!((counters.persisted(), counters.write_errors()), (1, 0));
    let found: i64 = separate_reader(&ledger.path)
        .query_row(
            "SELECT COUNT(*) FROM requests WHERE request_id = 'after-the-failure'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(found, 1);
    drop(state);

    restart(&ledger.path, 0);

    let conn = separate_reader(&ledger.path);
    assert_eq!(speculative_cells(&conn), []);
    assert_eq!(marker(&conn), Some(left_to_clear.to_string()));
}

#[test]
fn a_start_clears_once_and_a_second_start_changes_nothing() {
    // Arrange
    let ledger = ledgers::current();
    restart(&ledger.path, 0);
    let conn = ledger.open();
    assert_eq!(speculative_cells(&conn), []);
    assert_eq!(marker(&conn), Some(ROWS_WITH_VALUES.to_string()));
    fill(&conn, "older-release", true);
    let before = (kept(&conn), speculative_cells(&conn));

    // Act
    restart(&ledger.path, 0);

    // Assert
    assert!(!before.1.is_empty());
    assert_eq!((kept(&conn), speculative_cells(&conn)), before);
}

#[test]
fn the_clear_runs_after_the_prune_so_it_counts_only_rows_that_stay() {
    // Arrange: every row is past retention except one that holds values.
    let ledger = ledgers::current();
    ledger
        .open()
        .execute(
            "UPDATE requests SET ts_start = ?1 WHERE rowid = 1",
            [now_epoch_ms() - DAY_MS],
        )
        .expect("recent row");

    // Act
    restart(&ledger.path, 30);

    // Assert
    let conn = ledger.open();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
        .expect("count");
    assert_eq!(rows, 1, "the prune ran");
    assert_eq!(marker(&conn), Some("1".to_string()));
}

#[test]
fn a_failed_prune_does_not_stop_the_clear() {
    // Arrange
    let ledger = ledgers::current();
    ledger
        .open()
        .execute_batch(
            "CREATE TRIGGER keep BEFORE DELETE ON requests \
             BEGIN SELECT RAISE(ABORT, 'injected'); END",
        )
        .expect("trigger");

    // Act
    let (handle, writer) = UsageWriter::start(ledger.path.clone(), CHANNEL_CAPACITY, 30);
    let counters = Arc::clone(handle.counters());
    until("the clear finishes", || {
        marker(&separate_reader(&ledger.path)).is_some()
    });
    drop(handle);
    writer.shutdown();

    // Assert
    assert_eq!(counters.prune_errors(), 1, "the prune failed");
    let conn = ledger.open();
    assert_eq!(speculative_cells(&conn), []);
    assert_eq!(marker(&conn), Some(ROWS_WITH_VALUES.to_string()));
}

/// Cap the file at its present size, with no room left for the marker row, so
/// the clear fails with `SQLITE_FULL` after it has changed every row.
fn leave_no_page_for_the_marker(conn: &Connection) {
    for padding in 0.. {
        let pages: i64 = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .expect("page_count");
        conn.query_row(&format!("PRAGMA max_page_count = {pages}"), [], |_| Ok(()))
            .expect("cap");
        let probe = conn.execute_batch(&format!(
            "BEGIN; INSERT INTO meta VALUES ('{}', '{ROWS_WITH_VALUES}');",
            ledgers::MARKER
        ));
        if !conn.is_autocommit() {
            conn.execute_batch("ROLLBACK").expect("rollback");
        }
        if let Err(error) = probe {
            assert_eq!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DiskFull)
            );
            return;
        }
        conn.query_row("PRAGMA max_page_count = 4294967294", [], |_| Ok(()))
            .expect("uncap");
        conn.execute(
            "INSERT INTO meta VALUES (?1, 'x')",
            [format!("padding-{padding}")],
        )
        .expect("padding");
    }
}

#[test]
#[traced_test]
fn an_injected_full_disk_warns_once_and_the_same_writer_recovers() {
    // Arrange: only the marker needs a page the file cannot have.
    let ledger = ledgers::current();
    let counters = Arc::new(UsageCounters::default());
    let mut state = WriterState::over(crate::db::open(&ledger.path), &counters);
    let conn = state.conn.as_ref().expect("connection");
    leave_no_page_for_the_marker(conn);
    let before = kept(conn);

    // Act
    run_to_its_end(&mut state);
    let conn = state.conn.as_ref().expect("connection kept");

    // Assert: the values went in a unit of their own, the marker did not land.
    assert_eq!(ledger.log_len(), 0, "the log kept the space");
    let separate = separate_reader(&ledger.path);
    assert_eq!(speculative_cells(&separate), []);
    assert_eq!(kept(&separate), before);
    assert_eq!(marker(&separate), None);
    drop(separate);
    let path = ledger.path.display().to_string();
    logs_assert(|lines: &[&str]| {
        let warned: Vec<_> = lines.iter().filter(|l| l.contains(" WARN ")).collect();
        match warned.as_slice() {
            [line]
                if line.contains("speculative measurement clear stopped")
                    && line.contains("database or disk is full")
                    && !line.contains(&path) =>
            {
                Ok(())
            }
            other => Err(format!("want one warning without a path, got {other:?}")),
        }
    });
    conn.query_row("PRAGMA max_page_count = 4294967294", [], |_| Ok(()))
        .expect("space returns");
    same_writer_persists_and_a_restart_completes(state, &ledger, 0);
}

#[test]
#[traced_test]
fn a_connection_in_the_way_is_no_failure_and_the_writer_keeps_recording() {
    // Arrange: a reader whose snapshot holds the log, with rows on both sides.
    let ledger = ledgers::current();
    let counters = Arc::new(UsageCounters::default());
    let mut state = WriterState::over(crate::db::open(&ledger.path), &counters);
    state.persist(&usage_row("before-1"), &counters);
    let reader = separate_reader(&ledger.path);
    reader
        .execute_batch("BEGIN; SELECT COUNT(*) FROM requests;")
        .expect("snapshot");
    state.persist(&usage_row("before-2"), &counters);
    let pending = state.pending_clear().expect("pending");

    // Act
    let started = Instant::now();
    let pending = state
        .run_clear_unit(pending, &counters)
        .expect("still pending");
    let took = started.elapsed();
    let retry_in = pending.due.saturating_duration_since(Instant::now());

    // Assert
    assert!(took < Duration::from_secs(2), "waited {took:?}");
    assert!(retry_in > Duration::from_millis(50), "spins: {retry_in:?}");
    assert_eq!(marker(&separate_reader(&ledger.path)), None);
    state.persist(&usage_row("while-pinned"), &counters);
    assert_eq!((counters.persisted(), counters.write_errors()), (3, 0));
    drop(reader);
    assert!(state.run_clear_unit(pending, &counters).is_some());
    assert_eq!(speculative_cells(&separate_reader(&ledger.path)), []);
    logs_assert(|lines: &[&str]| {
        match lines.iter().filter(|l| l.contains("speculative")).count() {
            0 => Ok(()),
            n => Err(format!("{n} lines before the clear finished")),
        }
    });
}

#[test]
#[traced_test]
fn a_clear_logs_its_count_once() {
    // Arrange
    let ledger = ledgers::current();
    let mut state = WriterState::over(
        crate::db::open(&ledger.path),
        &Arc::new(UsageCounters::default()),
    );

    // Act
    run_to_its_end(&mut state);
    run_to_its_end(&mut state);

    // Assert
    logs_assert(|lines: &[&str]| {
        let told: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("speculative measurement"))
            .collect();
        match told.as_slice() {
            [line] if line.contains(" INFO ") && line.contains("cleared=26") => Ok(()),
            other => Err(format!("want one line with the count, got {other:?}")),
        }
    });
}

fn recorded(path: &Path, prefix: &str) -> i64 {
    separate_reader(path)
        .query_row(
            "SELECT COUNT(*) FROM requests WHERE request_id LIKE ?1 || '%'",
            [prefix],
            |r| r.get(0),
        )
        .expect("count")
}

#[test]
fn a_stop_with_rows_waiting_records_them_all_and_runs_no_unit() {
    // Arrange: every row is queued and every sender gone before the writer starts.
    let ledger = ledgers::current();
    let before = speculative_cells(&ledger.open());
    let counters = Arc::new(UsageCounters::default());
    let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
    for i in 0..50 {
        let record = Box::new(usage_row(&format!("waiting-{i}")));
        assert!(sender.try_send(WriterMessage::request(record)).is_ok());
    }
    drop(sender);

    // Act
    run_writer(
        crate::db::open(&ledger.path),
        0,
        receiver,
        Arc::clone(&counters),
    );

    // Assert
    assert_eq!(recorded(&ledger.path, "waiting-"), 50);
    let conn = ledger.open();
    assert_eq!(speculative_cells(&conn), before);
    assert_eq!(marker(&conn), None);
}

#[test]
fn a_boundary_and_rows_land_mid_clear_and_a_stop_leaves_the_rest_for_the_next_start() {
    // Arrange: enough units that the clear is still running when stopped.
    const DENSE: usize = 60_000;
    let ledger = ledgers::dense(DENSE);
    let left = || {
        separate_reader(&ledger.path)
            .query_row("SELECT COUNT(would_trim_tokens) FROM requests", [], |r| {
                r.get::<_, i64>(0)
            })
            .expect("count")
    };
    let (handle, writer) = UsageWriter::start(ledger.path.clone(), CHANNEL_CAPACITY, 0);
    until("the first unit commits", || left() < DENSE as i64);

    // Act
    let boundary = CapabilityEvent::tombstone(1, 1, 1);
    let answer = handle.commit_capability_events_blocking(vec![boundary], 1);
    let marker_at_answer = marker(&separate_reader(&ledger.path));
    for i in 0..6 {
        handle.try_send(usage_row(&format!("mid-{i}")));
    }
    drop(handle);
    let stopped = writer.shutdown();

    // Assert
    assert_eq!(answer, BatchCommit::Committed { rows: 1 });
    assert_eq!(marker_at_answer, None, "the answer waited for the clear");
    assert_eq!(stopped, ShutdownOutcome::Drained);
    assert_eq!(recorded(&ledger.path, "mid-"), 6);
    let still_held = left();
    assert!(still_held > 0 && still_held < DENSE as i64, "{still_held}");
    assert_eq!(marker(&separate_reader(&ledger.path)), None);
    restart(&ledger.path, 0);
    assert_eq!(left(), 0);
    assert_eq!(recorded(&ledger.path, "dense-"), DENSE as i64);
}

/// Statements the writer ran, in order, as `INSERT table` / `UPDATE table`.
type Ran = Arc<std::sync::Mutex<Vec<String>>>;

/// A writer whose first clear unit stops at its first row until released.
struct Parked {
    thread: std::thread::JoinHandle<()>,
    parked: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
    ran: Ran,
}

const PER_TURN: usize = 5;

fn start_parked(ledger: &Ledger, mut receiver: mpsc::Receiver<WriterMessage>) -> Parked {
    let counters = Arc::new(UsageCounters::default());
    let mut state = WriterState::over(crate::db::open(&ledger.path), &counters);
    let (at_row, parked) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let ran = Ran::default();
    let seen = Arc::clone(&ran);
    state
        .conn
        .as_mut()
        .expect("connection")
        .update_hook(Some(move |action, _: &str, table: &str, _| {
            let mut seen = seen.lock().expect("order");
            let first = seen.is_empty();
            seen.push(format!("{action:?} {table}"));
            drop(seen);
            if first {
                at_row.send(()).expect("signal");
                released.recv().expect("release");
            }
        }))
        .expect("hook");
    let clear = Some(PendingClear {
        clear: SpeculativeClear::with_turn_rows(PER_TURN),
        due: Instant::now(),
    });
    let thread = std::thread::spawn(move || drain(&mut state, clear, &mut receiver, &counters));
    Parked {
        thread,
        parked,
        release,
        ran,
    }
}

#[test]
fn everything_queued_during_a_unit_is_handled_before_the_next_one() {
    // Arrange
    let ledger = ledgers::dense(20);
    let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
    let handle = UsageHandle::new(sender, Arc::new(UsageCounters::default()));
    let writer = start_parked(&ledger, receiver);
    writer.parked.recv().expect("in the first unit");

    // Act
    handle.try_send(usage_row("queued"));
    let event = CapabilityEvent::tombstone(1, 1, 1);
    let acknowledged = handle
        .admit_acknowledged_capability_event(event.clone(), 1, 1)
        .expect("admitted");
    let boundary = handle
        .admit_capability_batch(vec![event], 1)
        .expect("admitted");
    writer.release.send(()).expect("release");
    until("the clear finishes", || {
        marker(&separate_reader(&ledger.path)).is_some()
    });
    drop(handle);
    writer.thread.join().expect("writer");

    // Assert
    let ran = writer.ran.lock().expect("order");
    assert_eq!(ran[..PER_TURN], ["SQLITE_UPDATE requests"; PER_TURN]);
    assert_eq!(
        ran[PER_TURN..PER_TURN + 4],
        [
            "SQLITE_INSERT requests",
            "SQLITE_INSERT capability_events",
            "SQLITE_INSERT capability_events",
            "SQLITE_UPDATE requests",
        ]
    );
    drop((acknowledged, boundary));
}

#[test]
fn a_stop_during_a_unit_runs_no_other_and_still_records_what_is_queued() {
    // Arrange
    let ledger = ledgers::dense(20);
    let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
    let handle = UsageHandle::new(sender, Arc::new(UsageCounters::default()));
    let writer = start_parked(&ledger, receiver);
    writer.parked.recv().expect("in the first unit");

    // Act
    handle.try_send(usage_row("queued"));
    drop(handle);
    writer.release.send(()).expect("release");
    writer.thread.join().expect("writer");

    // Assert
    let conn = ledger.open();
    assert_eq!(speculative_cells(&conn).len(), 20 - PER_TURN);
    assert_eq!(recorded(&ledger.path, "queued"), 1);
    assert_eq!(marker(&conn), None);
}

#[test]
fn a_connection_the_clear_could_not_restore_is_no_longer_used() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};

    // Arrange
    let ledger = ledgers::current();
    let counters = Arc::new(UsageCounters::default());
    let mut state = WriterState::over(crate::db::open(&ledger.path), &counters);
    let pending = state.pending_clear().expect("pending");
    let conn = state.conn.as_mut().expect("connection");
    conn.execute_batch("BEGIN").expect("begin");
    conn.authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Transaction {
            operation: TransactionOperation::Rollback,
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .expect("authorizer");

    // Act
    let left = state.run_clear_unit(pending, &counters);

    // Assert
    assert!(left.is_none());
    assert!(state.conn.is_none());
    assert!(state.degraded);
    assert_eq!(counters.write_errors(), 1);
}

#[test]
fn a_stop_while_a_failed_unit_cleans_up_still_records_every_queued_row() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    // Arrange: a reader pins the log. The unit's first read queues the rows,
    // closes the queue as a stop would, and is refused, so the clean-up follows.
    let ledger = ledgers::current();
    let counters = Arc::new(UsageCounters::default());
    let mut state = WriterState::over(crate::db::open(&ledger.path), &counters);
    state.persist(&usage_row("before-1"), &counters);
    let reader = separate_reader(&ledger.path);
    reader
        .execute_batch("BEGIN; SELECT COUNT(*) FROM requests;")
        .expect("snapshot");
    state.persist(&usage_row("before-2"), &counters);
    let before = speculative_cells(&separate_reader(&ledger.path));
    let clear = state.pending_clear();
    let (sender, mut receiver) = mpsc::channel(CHANNEL_CAPACITY);
    let mut sender = Some(sender);
    state
        .conn
        .as_mut()
        .expect("connection")
        .authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "requests",
                ..
            } => {
                if let Some(sender) = sender.take() {
                    for i in 0..6 {
                        let record = Box::new(usage_row(&format!("queued-{i}")));
                        assert!(sender.try_send(WriterMessage::request(record)).is_ok());
                    }
                }
                Authorization::Deny
            }
            _ => Authorization::Allow,
        }))
        .expect("authorizer");

    // Act
    let started = Instant::now();
    drain(&mut state, clear, &mut receiver, &counters);
    let took = started.elapsed();

    // Assert
    assert!(took < Duration::from_secs(2), "the stop took {took:?}");
    assert_eq!((counters.persisted(), counters.write_errors()), (8, 0));
    drop((state, reader));
    assert_eq!(recorded(&ledger.path, "queued-"), 6);
    let conn = ledger.open();
    assert_eq!(speculative_cells(&conn), before);
    assert_eq!(marker(&conn), None);
}
