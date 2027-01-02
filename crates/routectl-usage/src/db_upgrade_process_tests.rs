//! Tests of an upgrade that meets another process, or is killed. The other
//! process is this test binary, started again as one of the roles in
//! [`child_role`]: SQLite does not lock two connections of one process against
//! each other the way it locks two processes.

use super::*;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const ROLE: &str = "LEDGER_CHILD_ROLE";
const LEDGER: &str = "LEDGER_CHILD_PATH";
const LIMIT: Duration = Duration::from_secs(30);

/// Signals that count: one byte for each try of an upgrade, and for each row
/// the active writer has written.
const TRIES: &str = "tries";
const ROWS: &str = "rows";

/// Fewest tries to judge an upgrade by. One wait makes more, unless a slow
/// disk or a busy machine uses it up.
const ENOUGH_TRIES: u64 = 6;

/// A started role, killed and reaped when dropped.
struct Other {
    child: Child,
    ledger: PathBuf,
}

impl Drop for Other {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for name in ["ready", TRIES, ROWS] {
            let _ = std::fs::remove_file(signal(&self.ledger, name));
        }
    }
}

/// A file in another directory than the ledger, so the ledger's stays clean.
fn signal(ledger: &Path, name: &str) -> PathBuf {
    let mut dir = ledger.parent().expect("parent").as_os_str().to_owned();
    dir.push(format!("-{name}"));
    PathBuf::from(dir)
}

fn count_one(ledger: &Path, name: &str) {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(signal(ledger, name))
        .and_then(|mut file| file.write_all(b"."))
        .expect(name);
}

fn counted(ledger: &Path, name: &str) -> u64 {
    std::fs::metadata(signal(ledger, name)).map_or(0, |file| file.len())
}

/// Wait until the active writer has written a row it began after this call:
/// the first new one may have been under way.
fn until_a_new_row(ledger: &Path) {
    let enough = counted(ledger, ROWS) + 2;
    let limit = Instant::now() + LIMIT;
    while counted(ledger, ROWS) < enough {
        assert!(Instant::now() < limit, "the writer cannot write");
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Other {
    fn start(role: &str, ledger: &Path) -> Self {
        let child = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "db::copy_aside_tests::process::child_role",
                "--nocapture",
            ])
            .env(ROLE, role)
            .env(LEDGER, ledger)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("child");
        Self {
            child,
            ledger: ledger.to_owned(),
        }
    }

    /// Start `role` and wait until it says it is in place.
    fn ready(role: &str, ledger: &Path) -> Self {
        let mut other = Self::start(role, ledger);
        let ready = signal(ledger, "ready");
        let limit = Instant::now() + LIMIT;
        while !ready.exists() {
            assert!(other.child.try_wait().expect("state").is_none(), "{role}");
            assert!(Instant::now() < limit, "{role} was never ready");
            std::thread::sleep(Duration::from_millis(5));
        }
        other
    }

    /// Let the role finish and return what it reported.
    fn leave(mut self) -> String {
        drop(self.child.stdin.take());
        assert!(self.child.wait().expect("exit").success());
        std::fs::read_to_string(signal(&self.ledger, "report")).unwrap_or_default()
    }

    fn kill(mut self) {
        self.child.kill().expect("kill");
        self.child.wait().expect("reap");
    }
}

fn insert(conn: &Connection, id: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
         requested_model, alias, stream, outcome, latency_ms, tool_count, msg_count, \
         attempt_count, fallback_count) \
         VALUES (1, 2, ?1, 'anthropic', 'm', 'a', 0, 'ok', 5, 0, 1, 1, 0)",
        [id],
    )
}

fn park() -> ! {
    loop {
        std::thread::park();
    }
}

/// Checks nothing by itself: each role is the other process of a test below.
#[test]
fn child_role() {
    let (Ok(role), Ok(ledger)) = (std::env::var(ROLE), std::env::var(LEDGER)) else {
        return;
    };
    let ledger = PathBuf::from(ledger);
    let ready = signal(&ledger, "ready");
    let say_ready = move || std::fs::write(&ready, b"").expect("ready");
    let until_told = || drop(std::io::stdin().read(&mut [0]));
    match role.as_str() {
        "idle writer" => {
            let conn = Connection::open(&ledger).expect("open");
            insert(&conn, "from-idle").expect("insert");
            say_ready();
            until_told();
        }
        "idle reader" => {
            let conn = Connection::open_with_flags(&ledger, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .expect("open");
            conn.query_row("SELECT COUNT(*) FROM requests", [], |r| r.get::<_, i64>(0))
                .expect("read");
            say_ready();
            until_told();
        }
        "active writer" => write_until_told(&ledger, say_ready),
        "one insert" => {
            let conn = Connection::open(&ledger).expect("open");
            conn.busy_timeout(Duration::ZERO).expect("timeout");
            let outcome = match insert(&conn, &format!("one-{}", std::process::id())) {
                Ok(_) => "written".to_owned(),
                Err(error) => format!("{:?}", error.sqlite_error_code()),
            };
            std::fs::write(signal(&ledger, "report"), outcome).expect("report");
        }
        stop => upgrade_and_park(&ledger, stop, say_ready),
    }
}

/// Insert a row every few milliseconds until told, then report the number
/// written, the number refused and the number of tries of the upgrade during
/// which another connection held the lock an insert needed.
fn write_until_told(ledger: &Path, say_ready: impl Fn()) {
    let mut conn = Connection::open(ledger).expect("open");
    let met = Arc::new(Mutex::new(BTreeSet::new()));
    note_held_locks(&mut conn, ledger, &met);
    let (told_tx, told) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0]);
        drop(told_tx);
    });
    let (mut written, mut refused) = (0, 0);
    while told.try_recv() != Err(std::sync::mpsc::TryRecvError::Disconnected) {
        match insert(&conn, &format!("active-{}", written + refused)) {
            Ok(_) => {
                written += 1;
                count_one(ledger, ROWS);
            }
            Err(_) => refused += 1,
        }
        if written == 1 {
            say_ready();
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    let report = format!("{written} {refused} {}", met.lock().expect("met").len());
    std::fs::write(signal(ledger, "report"), report).expect("report");
}

/// Wait for a held lock as long as the ledger's own connections do, and note
/// in `met` during which try of the upgrade it was held. SQLite calls this for
/// a lock only, never for a slow disk.
fn note_held_locks(conn: &mut Connection, ledger: &Path, met: &Arc<Mutex<BTreeSet<u64>>>) {
    let (ledger, met) = (ledger.to_owned(), Arc::clone(met));
    let mut since = Instant::now();
    conn.busy_handler(Some(move |calls| {
        if calls == 0 {
            since = Instant::now();
        }
        met.lock().expect("met").insert(counted(&ledger, TRIES));
        std::thread::sleep(Duration::from_millis(1));
        since.elapsed() < Duration::from_millis(BUSY_TIMEOUT_MS)
    }))
    .expect("handler");
}

/// Upgrade the ledger, and stop for good at `stop`.
fn upgrade_and_park(ledger: &Path, stop: &str, say_ready: impl Fn() + Clone + Send + 'static) {
    let reached = |stage, conn: &mut Connection| {
        let say_ready = say_ready.clone();
        match (stop, stage) {
            // The copy is written but not checked, so still unfinished.
            ("in the copy", Stage::CopyOpened) => conn.progress_handler(
                1,
                Some(move || {
                    say_ready();
                    park()
                }),
            ),
            ("in a step", Stage::Copied) => {
                conn.update_hook(Some(move |_, _: &str, _: &str, _| {
                    say_ready();
                    park()
                }))
            }
            ("before the commit", Stage::Copied) => conn.commit_hook(Some(move || {
                say_ready();
                park()
            })),
            ("before the prune", Stage::Upgraded) => {
                say_ready();
                park()
            }
            _ => Ok(()),
        }
    };
    let opened = open_with(
        ledger,
        &Attempt {
            now: at(0),
            reached: &reached,
            ..Attempt::default()
        },
    );
    panic!("{stop}: never stopped: {:?}", opened.err());
}

fn attempt_waiting(path: &Path, wait: Duration) -> Result<UsageDb, OpenError> {
    open_with(
        path,
        &Attempt {
            now: at(0),
            wait,
            ..Attempt::default()
        },
    )
}

fn insert_from_another_process(ledger: &Path) -> String {
    Other::start("one insert", ledger).leave()
}

#[test]
fn an_upgrade_is_refused_while_another_process_has_the_ledger_open() {
    for holder in ["idle writer", "active writer", "idle reader"] {
        // Arrange
        let (dir, path) = temp_db_path();
        previous_ledger(&path);
        let other = Other::ready(holder, &path);
        let wait = Duration::from_millis(1500);
        let writing = holder == "active writer";
        let at_each_try = |stage, _: &mut Connection| {
            if stage == Stage::Due {
                if writing {
                    until_a_new_row(&path);
                }
                count_one(&path, TRIES);
            }
            Ok(())
        };
        let attempt = Attempt {
            now: at(0),
            wait,
            reached: &at_each_try,
            ..Attempt::default()
        };

        // Act
        let refused = loop {
            let from = Instant::now();
            let refused = open_with(&path, &attempt).err().expect(holder);
            assert!(from.elapsed() >= wait, "{holder}: {:?}", from.elapsed());
            if counted(&path, TRIES) >= ENOUGH_TRIES {
                break refused;
            }
        };

        // Assert
        assert!(
            matches!(refused, OpenError::InUse { .. }),
            "{holder}: {refused:?}"
        );
        let message = refused.to_string();
        for phrase in [
            "another process still had",
            path.to_str().expect("utf-8"),
            "usage is not being recorded",
            "stop the other routectl, then restart",
        ] {
            assert!(message.contains(phrase), "{phrase:?} in {message}");
        }
        assert_eq!(
            entries_beside(dir.path(), "usage.db"),
            Vec::<String>::new(),
            "{holder}"
        );
        if writing {
            until_a_new_row(&path);
        }
        let tries = counted(&path, TRIES);
        let report = other.leave();
        assert_eq!(user_version_of(&path), PREVIOUS, "{holder}");
        if writing {
            let figures: Vec<u64> = report
                .split(' ')
                .map(|n| n.parse().expect("figure"))
                .collect();
            let [written, refused, met] = figures[..] else {
                panic!("{report}");
            };
            let kept: u64 = Connection::open(&path)
                .expect("raw")
                .query_row(
                    "SELECT COUNT(*) FROM requests WHERE request_id LIKE 'active-%'",
                    [],
                    |r| r.get(0),
                )
                .expect("count");
            assert_eq!((refused, kept), (0, written), "{report}");
            // A try may need the lock for an instant while it reads the
            // ledger, however long a busy machine stretches that. Only a lock
            // kept after the try is met in most of them.
            assert!(
                met * 2 <= tries,
                "the writer met a held lock in {met} of {tries} tries"
            );
        }
    }
}

#[test]
fn an_upgrade_goes_on_once_the_other_process_leaves() {
    // Arrange
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let other = Other::ready("idle writer", &path);
    let leaving = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        other.leave();
    });

    // Act
    let opened = attempt_waiting(&path, LIMIT);

    // Assert
    leaving.join().expect("holder");
    drop(opened.expect("upgraded"));
    assert_eq!(user_version_of(&path), SCHEMA_VERSION);
    let copy = Connection::open(dir.path().join(&bak_names(dir.path())[0])).expect("copy");
    assert!(
        copy.prepare("SELECT 1 FROM requests WHERE request_id = 'from-idle'")
            .expect("prepare")
            .exists([])
            .expect("row"),
        "the copy holds what the other process wrote"
    );
}

/// Try an insert from another process each time `conn` reads the schema
/// version, which the ladder does outside any transaction: before its first
/// step, between two steps and after the last one.
fn try_inserts_between_steps(
    conn: &mut Connection,
    ledger: &Path,
    seen: &Arc<Mutex<Vec<String>>>,
) -> rusqlite::Result<()> {
    let (ledger, seen) = (ledger.to_owned(), Arc::clone(seen));
    conn.authorizer(Some(move |context: AuthContext<'_>| {
        let version_read = AuthAction::Pragma {
            pragma_name: "user_version",
            pragma_value: None,
        };
        if context.action == version_read {
            let outcome = insert_from_another_process(&ledger);
            seen.lock().expect("seen").push(outcome);
        }
        Authorization::Allow
    }))
}

#[test]
fn no_other_process_can_write_from_the_copy_to_the_last_step() {
    // Arrange: two steps are due.
    let (_dir, path) = temp_db_path();
    previous_ledger(&path);
    Connection::open(&path)
        .expect("raw")
        .execute_batch(&format!("PRAGMA user_version = {}", PREVIOUS - 1))
        .expect("lower");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reached = |stage, conn: &mut Connection| match stage {
        Stage::CopyOpened => {
            let outcome = insert_from_another_process(&path);
            seen.lock().expect("seen").push(outcome);
            Ok(())
        }
        Stage::Copied => try_inserts_between_steps(conn, &path, &seen),
        Stage::Due | Stage::Upgraded => Ok(()),
    };

    // Act
    let opened = open_with(
        &path,
        &Attempt {
            reached: &reached,
            ..Attempt::default()
        },
    );

    // Assert: during the copy, before, between and after the steps, and at
    // the check before older copies are removed.
    let _open = opened.expect("upgraded");
    let busy = format!("{:?}", Some(rusqlite::ErrorCode::DatabaseBusy));
    assert_eq!(*seen.lock().expect("seen"), vec![busy; 5]);
    assert_eq!(insert_from_another_process(&path), "written");
}

#[test]
fn a_failed_attempt_leaves_the_ledger_writable_for_other_processes() {
    for failing in [Stage::Due, Stage::CopyOpened, Stage::Copied] {
        // Arrange
        let (_dir, path) = temp_db_path();
        previous_ledger(&path);
        let fail = |stage, _: &mut Connection| {
            if stage == failing {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(())
        };

        // Act
        let failed = open_with(
            &path,
            &Attempt {
                reached: &fail,
                ..Attempt::default()
            },
        );

        // Assert
        assert!(failed.is_err(), "{failing:?}");
        assert_eq!(insert_from_another_process(&path), "written", "{failing:?}");
    }
}

#[test]
fn a_current_ledger_opens_beside_another_process_at_once() {
    let (_dir, path) = temp_db_path();
    drop(open(&path).expect("seed"));
    let _other = Other::ready("idle writer", &path);

    let opened = attempt_waiting(&path, Duration::ZERO);

    let _open = opened.expect("no hold is needed");
    assert_eq!(insert_from_another_process(&path), "written");
}

#[test]
fn a_killed_upgrade_loses_no_copy_and_the_next_one_finishes() {
    // Each row: (where it is killed, the version left, a copy was completed).
    let cases = [
        ("in the copy", PREVIOUS, false),
        ("in a step", PREVIOUS, true),
        ("before the commit", PREVIOUS, true),
        ("before the prune", SCHEMA_VERSION, true),
    ];
    for (stop, version, copied) in cases {
        // Arrange
        let (dir, path) = temp_db_path();
        previous_ledger(&path);
        let mut expected = vec![
            copy_name(PREVIOUS - 2, "20250101T000000Z"),
            copy_name(PREVIOUS - 1, "20250201T000000Z"),
        ];
        for name in &expected {
            std::fs::write(dir.path().join(name), name).expect("older copy");
        }
        let other = Other::ready(stop, &path);
        assert_eq!(partial_files(dir.path()).is_empty(), copied, "{stop}");

        // Act
        other.kill();

        // Assert
        assert_eq!(insert_from_another_process(&path), "written", "{stop}");
        assert_eq!(user_version_of(&path), version, "{stop}");
        if copied {
            expected.push(copy_name(PREVIOUS, "20261208T101500Z"));
        }
        expected.sort();
        assert_eq!(bak_names(dir.path()), expected, "{stop}");

        let db = open_at(&path, at(60), no_prepare).expect(stop);
        assert_eq!(requests_contents(db.conn()).len(), 3, "{stop}");
        assert_eq!(partial_files(dir.path()), Vec::<String>::new(), "{stop}");
        let kept = if version == SCHEMA_VERSION { 3 } else { 2 };
        assert_eq!(bak_names(dir.path()).len(), kept, "{stop}");
    }
}
