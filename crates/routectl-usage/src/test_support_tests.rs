//! The drain helper names what went wrong, and a prepared ledger is what a
//! real open leaves behind.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Instant;

use rusqlite::Connection;
use tempfile::TempDir;

use super::*;
use crate::{CHANNEL_CAPACITY, UsageHandle, UsageRecord};

/// Passes for a hang here, so a case that ends in one does not wait
/// [`WRITER_HANG_LIMIT`].
const SHORT_LIMIT: Duration = Duration::from_millis(200);

fn row(request_id: &str) -> UsageRecord {
    UsageRecord {
        request_id: request_id.to_string(),
        ..UsageRecord::default()
    }
}

fn write_lock(path: &Path) -> Connection {
    let lock = Connection::open(path).expect("lock connection");
    lock.execute_batch("BEGIN IMMEDIATE")
        .expect("take the write lock");
    lock
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + WRITER_HANG_LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What the strict drain says when it fails; `None` when it passes.
fn complaint(writer: UsageWriter, limit: Duration) -> Option<String> {
    let panic = catch_unwind(AssertUnwindSafe(|| drain_writer_within(writer, limit))).err()?;
    Some(
        panic
            .downcast::<String>()
            .map_or_else(|_| "not a formatted message".to_string(), |text| *text),
    )
}

fn request_ids(path: &Path) -> Vec<String> {
    let conn = Connection::open(path).expect("read open");
    conn.prepare("SELECT request_id FROM requests ORDER BY rowid")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("ids")
}

#[test]
fn a_drain_returns_once_every_queued_row_is_on_disk() {
    // Arrange
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    handle.try_send(row("first"));
    handle.try_send(row("second"));
    drop(handle);

    // Act
    drain_writer(writer);

    // Assert
    assert_eq!(request_ids(&path), ["first", "second"]);
}

/// A sender the test never releases, with nothing queued behind it and with
/// rows the writer cannot get to.
#[test]
fn a_sender_that_is_never_released_is_named() {
    for (name, queued, want) in [
        ("nothing queued", 0, "queue is empty"),
        ("rows queued", 3, "3 messages are not written"),
    ] {
        // Arrange: with rows queued, a held write lock keeps the writer in
        // its startup prune, so it takes none of them.
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("usage.db");
        prepare_ledger(&path);
        let lock = (queued > 0).then(|| write_lock(&path));
        let (handle, writer) = UsageWriter::start(path, CHANNEL_CAPACITY, 1);
        for n in 0..queued {
            handle.try_send(row(&format!("queued-{n}")));
        }
        if queued == 0 {
            handle.try_send(row("written"));
            wait_until("the writer is idle", || {
                handle.counters().persisted() == 1 && !handle.counters().is_handling_message()
            });
        }

        // Act
        let said = complaint(writer, SHORT_LIMIT).expect(name);
        drop((handle, lock));

        // Assert
        assert!(
            said.contains("a UsageHandle is still alive"),
            "{name}: {said}"
        );
        assert!(said.contains(want), "{name}: {said}");
    }
}

#[test]
fn a_writer_still_working_after_its_last_sender_is_named() {
    // Arrange: a held write lock keeps the writer busy.
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    prepare_ledger(&path);
    let lock = write_lock(&path);
    let (handle, writer) = UsageWriter::start(path, CHANNEL_CAPACITY, 1);
    handle.try_send(row("queued"));
    drop(handle);

    // Act
    let said = complaint(writer, SHORT_LIMIT).expect("the drain hangs");
    drop(lock);

    // Assert
    assert!(said.contains("no UsageHandle is left"), "{said}");
    assert!(said.contains("still working"), "{said}");
}

#[test]
fn a_writer_thread_that_panicked_is_named() {
    let said = unfinished(ShutdownOutcome::Panicked, SHORT_LIMIT).expect("a failure");

    assert!(said.contains("panicked"), "{said}");
}

type Lose = fn(&Path) -> (UsageHandle, UsageWriter);

/// The queue holds one row and the writer, kept at its startup prune, takes
/// none, so the second row is refused.
fn lose_to_a_full_queue(path: &Path) -> (UsageHandle, UsageWriter) {
    prepare_ledger(path);
    let lock = write_lock(path);
    let (handle, writer) = UsageWriter::start(path.to_path_buf(), 1, 1);
    handle.try_send(row("kept"));
    handle.try_send(row("refused"));
    drop(lock);
    (handle, writer)
}

fn lose_to_a_failed_insert(path: &Path) -> (UsageHandle, UsageWriter) {
    prepare_ledger(path);
    Connection::open(path)
        .expect("open")
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON requests \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .expect("trigger");
    let (handle, writer) = UsageWriter::start(path.to_path_buf(), CHANNEL_CAPACITY, 0);
    handle.try_send(row("failed"));
    (handle, writer)
}

/// The drain itself ends well in both cases, so only the counters tell.
#[test]
fn a_lost_record_fails_the_drain_and_is_named() {
    let cases: [(&str, Lose, Losses, &str); 2] = [
        (
            "a full queue",
            lose_to_a_full_queue,
            Losses {
                requests_queue_full: 1,
                ..Losses::default()
            },
            "requests_queue_full: 1",
        ),
        (
            "a failed insert",
            lose_to_a_failed_insert,
            Losses {
                write_errors: 1,
                ..Losses::default()
            },
            "write_errors: 1",
        ),
    ];
    for (name, lose, losses, want) in cases {
        // Arrange
        let dir = TempDir::new().expect("tempdir");
        let strict = dir.path().join("strict.db");
        let expected = dir.path().join("expected.db");

        // Act
        let (handle, writer) = lose(&strict);
        drop(handle);
        let said = complaint(writer, WRITER_HANG_LIMIT).expect(name);
        let (handle, writer) = lose(&expected);
        drop(handle);
        let reported = drain_writer_with_losses(writer);

        // Assert
        assert!(said.contains("lost records"), "{name}: {said}");
        assert!(said.contains(want), "{name}: {said}");
        assert_eq!(reported, losses, "{name}");
    }
}

/// Each counter is bumped a different number of times, so two swapped ones
/// change the result.
#[test]
fn every_loss_counter_is_reported_under_its_own_name() {
    // Arrange
    let counters = UsageCounters::default();
    let bump = |times: u64, once: &dyn Fn(&UsageCounters)| (0..times).for_each(|_| once(&counters));
    bump(1, &|c| {
        c.incr_dropped_full();
    });
    bump(2, &|c| {
        c.incr_dropped_closed();
    });
    bump(3, &|c| {
        c.incr_capability_events_dropped_full();
    });
    bump(4, &|c| {
        c.incr_capability_writer_unavailable();
    });
    bump(5, &|c| {
        c.incr_account_readings_dropped_full();
    });
    bump(6, &|c| {
        c.incr_account_readings_dropped_closed();
    });
    bump(7, &|c| {
        c.incr_account_readings_write_errors();
    });
    bump(8, &|c| {
        c.incr_write_errors();
    });

    // Act
    let losses = Losses::counted(&counters);

    // Assert
    assert_eq!(
        losses,
        Losses {
            requests_queue_full: 1,
            requests_writer_gone: 2,
            capability_events_queue_full: 3,
            capability_events_writer_gone: 4,
            account_readings_queue_full: 5,
            account_readings_writer_gone: 6,
            account_readings_write_errors: 7,
            write_errors: 8,
        }
    );
}

/// Everything a ledger's file holds: its version, its objects and its rows
/// outside the creation time.
fn contents(path: &Path) -> (i64, Vec<String>, Vec<(String, String)>) {
    let conn = Connection::open(path).expect("open");
    let version = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    let objects = conn
        .prepare("SELECT type || ' ' || name || ' ' || ifnull(sql, '') FROM sqlite_master")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("objects");
    let meta = conn
        .prepare("SELECT key, value FROM meta WHERE key <> 'created_at_ms' ORDER BY key")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("meta");
    (version, objects, meta)
}

#[test]
fn a_prepared_ledger_is_what_a_real_open_leaves_behind() {
    // Arrange: two, since the first of a process is the one that is copied.
    let dir = TempDir::new().expect("tempdir");
    let created = dir.path().join("created.db");
    drop(crate::open(&created).expect("real open"));
    let prepared = [dir.path().join("a.db"), dir.path().join("b.db")];

    // Act
    for path in &prepared {
        prepare_ledger(path);
    }

    // Assert
    for path in &prepared {
        for sidecar in ["-wal", "-shm"] {
            let mut name = path.clone().into_os_string();
            name.push(sidecar);
            assert!(!Path::new(&name).exists(), "{}", path.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).expect("metadata").permissions();
            assert_eq!(mode.mode() & 0o777, 0o600);
        }
        let journal: String = Connection::open(path)
            .expect("open")
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("journal mode");
        assert_eq!(journal, "wal");
        assert_eq!(contents(path), contents(&created));
    }
}

#[test]
fn preparing_an_existing_ledger_keeps_its_rows() {
    // Arrange
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    handle.try_send(row("before"));
    drop(handle);
    drain_writer(writer);

    // Act
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    handle.try_send(row("after"));
    drop(handle);
    drain_writer(writer);

    // Assert
    assert_eq!(request_ids(&path), ["before", "after"]);
}
