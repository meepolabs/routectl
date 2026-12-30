//! The drain helper names what went wrong, and a prepared ledger is what a
//! real open leaves behind.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, Barrier};
use std::task::{Context, Wake, Waker};
use std::thread::ScopedJoinHandle;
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

/// Panics on the thread that wakes it.
struct PanicWhenWoken;

impl Wake for PanicWhenWoken {
    fn wake(self: Arc<Self>) {
        panic!("woken on purpose");
    }
}

/// The writer wakes whoever waits for an acknowledged write, on its own
/// thread, so a waiter that panics when woken takes that thread down.
#[test]
fn a_writer_thread_that_panicked_is_named() {
    // Arrange: the waiter is in place before the writer takes the write.
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    prepare_ledger(&path);
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let counters = Arc::new(UsageCounters::default());
    let handle = UsageHandle::new(tx, Arc::clone(&counters));
    let receipt = handle
        .admit_capability_batch(Vec::new(), 1)
        .expect("the queue has room");
    drop(handle);
    let mut outcome = pin!(receipt.await_outcome());
    let waker = Waker::from(Arc::new(PanicWhenWoken));
    assert!(
        outcome
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending(),
        "premise: nothing is acknowledged yet"
    );
    let writer = UsageWriter::start_over_channel(path, 0, rx, counters);

    // Act
    let said = complaint(writer, WRITER_HANG_LIMIT).expect("the drain fails");

    // Assert
    assert!(said.contains("did not finish"), "{said}");
    assert!(said.contains("its thread panicked"), "{said}");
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
    // Arrange: two, since the first call of a process also makes the image.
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

fn names_in(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("read the folder")
        .map(|entry| {
            let name = entry.expect("entry").file_name();
            name.to_string_lossy().into_owned()
        })
        .collect()
}

/// Every caller reads the file as soon as its own call returns, so one that
/// was sent away while another still wrote shows as a shorter file.
#[test]
fn callers_that_prepare_one_new_path_at_once_all_get_the_whole_ledger() {
    const CALLERS: usize = 64;
    const ROUNDS: usize = 20;

    // Arrange
    let created_dir = TempDir::new().expect("tempdir");
    let created = created_dir.path().join("created.db");
    drop(crate::open(&created).expect("real open"));
    let want = contents(&created);

    for round in 0..ROUNDS {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("usage.db");
        let at_once = Barrier::new(CALLERS);

        // Act
        let seen: Vec<_> = std::thread::scope(|scope| {
            let callers: Vec<_> = (0..CALLERS)
                .map(|_| {
                    scope.spawn(|| {
                        at_once.wait();
                        prepare_ledger(&path);
                        std::fs::read(&path).expect("read the ledger")
                    })
                })
                .collect();
            callers.into_iter().map(ScopedJoinHandle::join).collect()
        });

        // Assert
        let failed = seen.iter().filter(|caller| caller.is_err()).count();
        assert_eq!(failed, 0, "round {round}: callers that panicked");
        let whole = std::fs::read(&path).expect("read the ledger");
        let short = seen
            .iter()
            .filter(|caller| caller.as_ref().is_ok_and(|bytes| *bytes != whole))
            .count();
        assert_eq!(short, 0, "round {round}: callers that saw part of it");
        assert_eq!(names_in(dir.path()), ["usage.db"], "round {round}");
        assert_eq!(contents(&path), want, "round {round}");
    }
}

#[test]
fn a_first_ledger_that_fails_leaves_nothing_a_later_call_takes_for_one() {
    // Arrange
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");

    // Act
    let failed = catch_unwind(AssertUnwindSafe(|| {
        ledger_image(&path, |staged| {
            std::fs::write(staged, b"half a ledger").expect("write half");
            panic!("stopped halfway on purpose");
        })
    }));
    let left = names_in(dir.path());
    prepare_ledger(&path);

    // Assert
    assert!(failed.is_err(), "premise: the first ledger failed");
    assert_eq!(left, Vec::<String>::new());
    let version: i64 = Connection::open(&path)
        .expect("open")
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(version, crate::schema::SCHEMA_VERSION);
}

/// The file appears between a caller's look at the path and its publication.
#[test]
fn publishing_over_a_file_that_appeared_meanwhile_leaves_it_alone() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    std::fs::write(&path, b"someone else's").expect("write");

    publish(&path, b"an empty ledger");

    assert_eq!(std::fs::read(&path).expect("read"), b"someone else's");
    assert_eq!(names_in(dir.path()), ["usage.db"]);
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
