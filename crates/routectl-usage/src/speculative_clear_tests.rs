//! Tests for the one-time clear on a connection of its own: what it changes,
//! what it keeps, and what an interrupted run leaves.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
use tracing_test::traced_test;

use super::test_support::{
    self as ledgers, CLEARED, Ledger, MARKER, ROWS_WITH_VALUES, diff, kept, marker,
    speculative_cells, untouched,
};
use super::*;
use crate::db::BUSY_TIMEOUT_MS;

fn integrity(conn: &Connection) -> String {
    conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .expect("integrity")
}

fn rows_with_values(conn: &Connection) -> usize {
    let any = CLEARED.map(|c| format!("{c} IS NOT NULL")).join(" OR ");
    conn.query_row(
        &format!("SELECT COUNT(*) FROM requests WHERE {any}"),
        [],
        |r| r.get::<_, i64>(0),
    )
    .expect("count") as usize
}

fn advanced(turn: Turn) -> bool {
    matches!(turn, Turn::Scanned | Turn::Cleared)
}

/// Small enough that every fixture takes several units.
const FEW: usize = 5;

fn clear_with(conn: &Connection, turn_rows: usize) -> usize {
    let mut clear = SpeculativeClear::with_turn_rows(turn_rows);
    for _ in 0..1_000 {
        match clear.turn(conn).expect("turn") {
            Turn::Scanned | Turn::Cleared => {}
            Turn::Finished { cleared } => return cleared,
            Turn::Blocked | Turn::PassVoided => panic!("nothing else uses the ledger"),
        }
    }
    panic!("never finished");
}

fn completes(conn: &Connection) {
    let held = rows_with_values(conn);
    assert_eq!(clear_with(conn, FEW), held);
    assert_eq!(speculative_cells(conn), []);
    assert_eq!(marker(conn), Some(held.to_string()));
}

#[test]
fn only_the_eleven_columns_and_the_marker_change() {
    for ledger in ledgers::all() {
        // Arrange
        let conn = ledger.open();
        let held = rows_with_values(&conn);
        let before = kept(&conn);

        // Act
        let cleared = clear_with(&conn, FEW);

        // Assert
        assert_eq!(cleared, held, "{}", ledger.name);
        assert_eq!(speculative_cells(&conn), [], "{}", ledger.name);
        let row: i64 = conn
            .query_row("SELECT rowid FROM meta WHERE key = ?1", [MARKER], |r| {
                r.get(0)
            })
            .expect("marker row");
        assert_eq!(
            diff(&before, &kept(&conn)),
            [
                format!("meta/{row}/key: None -> Some(\"text '{MARKER}'\")"),
                format!("meta/{row}/value: None -> Some(\"text '{held}'\")"),
            ],
            "{}",
            ledger.name
        );
        assert_eq!(integrity(&conn), "ok", "{}", ledger.name);
    }
}

#[test]
fn a_unit_touches_only_its_own_rows_and_records_nothing_else() {
    // Arrange: a gap in the rowids does not use up the unit.
    let conn = ledgers::current().open();
    conn.execute_batch("DELETE FROM requests WHERE rowid BETWEEN 2 AND 3")
        .expect("gap");
    let before = kept(&conn);
    let mut later = speculative_cells(&conn);
    later.retain(|(_, rowid, _)| *rowid > 7);

    // Act
    let turn = SpeculativeClear::with_turn_rows(FEW).turn(&conn);

    // Assert
    assert_eq!(turn.expect("turn"), Turn::Cleared);
    assert_eq!(speculative_cells(&conn), later);
    assert_eq!(kept(&conn), before);
}

/// Turn until the pass that clears values has ended.
fn after_the_first_pass(conn: &Connection) -> SpeculativeClear {
    let mut clear = SpeculativeClear::with_turn_rows(FEW);
    while !speculative_cells(conn).is_empty() {
        assert!(advanced(clear.turn(conn).expect("turn")));
    }
    clear
}

#[test]
fn the_marker_waits_for_a_whole_pass_that_found_nothing() {
    // Arrange: a value lands behind the cursor, as a renumbering could put it.
    let conn = ledgers::current().open();
    let mut clear = after_the_first_pass(&conn);
    assert_eq!(marker(&conn), None);
    conn.execute_batch("UPDATE requests SET would_trim_tokens = 0 WHERE rowid = 1")
        .expect("value");

    // Act
    let cleared = loop {
        if let Turn::Finished { cleared } = clear.turn(&conn).expect("turn") {
            break cleared;
        }
    };

    // Assert
    assert_eq!(speculative_cells(&conn), []);
    assert_eq!(cleared, ROWS_WITH_VALUES + 1);
}

#[test]
fn the_fixture_fills_every_kept_column_and_every_cleared_one() {
    // The preservation check above can only see a column that holds a value.
    let conn = ledgers::current().open();
    assert_eq!(rows_with_values(&conn), ROWS_WITH_VALUES);
    let columns: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('requests')")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("columns");
    for column in columns {
        let filled: i64 = conn
            .query_row(&format!("SELECT COUNT({column}) FROM requests"), [], |r| {
                r.get(0)
            })
            .expect("count");
        assert!(filled > 0, "{column} holds nothing");
    }
}

/// Refuse any statement that reads or writes `requests`.
fn refuse_requests(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Read {
            table_name: "requests",
            ..
        }
        | AuthAction::Update {
            table_name: "requests",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }
}

#[test]
fn a_recorded_clear_neither_reads_requests_nor_takes_the_write_lock() {
    // Arrange: refusing the table does stop a clear that still has to run.
    let ledger = ledgers::current();
    let mut conn = ledger.open();
    conn.authorizer(Some(refuse_requests)).expect("authorizer");
    SpeculativeClear::with_turn_rows(FEW)
        .turn(&conn)
        .expect_err("a unit reads the table");
    conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .expect("authorizer");
    completes(&conn);
    conn.authorizer(Some(refuse_requests)).expect("authorizer");
    conn.busy_timeout(Duration::ZERO).expect("timeout");
    let rival = Connection::open(&ledger.path).expect("rival");
    rival.execute_batch("BEGIN IMMEDIATE").expect("lock");

    // Act + Assert
    assert!(SpeculativeClear::pending(&conn).expect("look").is_none());
}

#[test]
fn a_marker_another_process_recorded_ends_the_clear() {
    // Arrange
    let conn = ledgers::current().open();
    let mut clear = SpeculativeClear::with_turn_rows(FEW);
    assert!(advanced(clear.turn(&conn).expect("turn")));
    let left = speculative_cells(&conn);
    conn.execute("INSERT INTO meta VALUES (?1, '0')", [MARKER])
        .expect("marker");

    // Act
    let turn = clear.turn(&conn).expect("turn");

    // Assert
    assert!(matches!(turn, Turn::Finished { .. }), "{turn:?}");
    assert_eq!(speculative_cells(&conn), left);
}

fn busy_timeout_ms(conn: &Connection) -> u64 {
    conn.query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
        .expect("busy_timeout") as u64
}

#[test]
fn a_turn_gives_way_quickly_and_changes_nothing_when_another_connection_is_in_the_way() {
    for (name, theirs) in [
        ("write lock", "BEGIN IMMEDIATE"),
        ("old snapshot", "BEGIN; SELECT COUNT(*) FROM requests"),
    ] {
        // Arrange: a commit after the snapshot keeps the log from being emptied.
        let ledger = ledgers::current();
        let conn = ledger.open();
        let mut clear = SpeculativeClear::with_turn_rows(FEW);
        assert!(advanced(clear.turn(&conn).expect("turn")));
        let other = Connection::open(&ledger.path).expect("other");
        if name == "write lock" {
            other.execute_batch(theirs).expect(name);
        } else {
            other
                .execute_batch("INSERT INTO meta VALUES ('a', 'a')")
                .expect(name);
            other.execute_batch(theirs).expect(name);
            conn.execute_batch("INSERT INTO meta VALUES ('b', 'b')")
                .expect(name);
        }
        let before = untouched(&conn);
        let log = ledger.log_len();

        // Act
        let started = Instant::now();
        let turns = [clear.turn(&conn), clear.turn(&conn)].map(|t| t.expect(name));

        // Assert
        assert_eq!(turns, [Turn::Blocked, Turn::Blocked], "{name}");
        assert!(started.elapsed() < Duration::from_secs(2), "{name}: waited");
        assert_eq!(untouched(&conn), before, "{name}");
        assert!(ledger.log_len() <= log, "{name}: the log grew");
        assert_eq!(busy_timeout_ms(&conn), BUSY_TIMEOUT_MS, "{name}");
        other.execute_batch("ROLLBACK").expect(name);
        while !matches!(clear.turn(&conn).expect(name), Turn::Finished { .. }) {}
        assert_eq!(speculative_cells(&conn), [], "{name}");
    }
}

#[test]
fn an_error_part_way_undoes_its_unit_only_and_the_next_start_completes() {
    for (name, trigger, turns_before) in [
        ("on a row", "UPDATE ON main.requests WHEN OLD.rowid = 9", 1),
        ("on the marker", "INSERT ON main.meta", 13),
    ] {
        // Arrange
        let ledger = ledgers::current();
        let conn = ledger.open();
        conn.execute_batch(&format!(
            "CREATE TEMP TRIGGER fail BEFORE {trigger} BEGIN SELECT RAISE(ABORT, 'injected'); END"
        ))
        .expect("trigger");
        let mut clear = SpeculativeClear::with_turn_rows(FEW);
        for _ in 0..turns_before {
            assert!(advanced(clear.turn(&conn).expect(name)), "{name}");
        }
        let before = untouched(&conn);

        // Act
        let error = clear.turn(&conn).expect_err(name);

        // Assert
        assert_eq!(error.to_string(), "injected", "{name}");
        assert!(conn.is_autocommit(), "{name}: a transaction stayed open");
        assert_eq!(untouched(&conn), before, "{name}");
        assert_eq!(busy_timeout_ms(&conn), BUSY_TIMEOUT_MS, "{name}");
        assert_eq!(ledger.log_len(), 0, "{name}: the log kept its space");
        conn.execute_batch("DROP TRIGGER temp.fail").expect("drop");
        completes(&conn);
    }
}

#[test]
fn every_turn_leaves_the_log_empty() {
    let ledger = ledgers::dense(4_000);
    let conn = ledger.open();
    let mut clear = SpeculativeClear::with_turn_rows(100);
    loop {
        let turn = clear.turn(&conn).expect("turn");
        assert_eq!(ledger.log_len(), 0, "{turn:?}");
        if matches!(turn, Turn::Finished { .. }) {
            break;
        }
    }
    assert_eq!(marker(&conn), Some("4000".to_string()));
}

#[test]
fn no_turn_reads_more_than_its_range_however_few_rows_hold_a_value() {
    // Arrange: SQLite's own instruction count stands for the work done.
    let ledger = ledgers::dense(4_000);
    let mut conn = ledger.open();
    conn.execute_batch(
        "UPDATE requests SET would_trim_tokens = NULL WHERE rowid NOT IN (2000, 4000);
         DELETE FROM requests WHERE rowid BETWEEN 1000 AND 1500;",
    )
    .expect("sparse");
    let work = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&work);
    conn.progress_handler(
        10,
        Some(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            false
        }),
    )
    .expect("progress handler");
    rows_with_values(&conn);
    let whole_table = work.swap(0, Ordering::Relaxed);
    let mut clear = SpeculativeClear::with_turn_rows(100);

    // Act
    let mut most = 0;
    let cleared = loop {
        let turn = clear.turn(&conn).expect("turn");
        most = most.max(work.swap(0, Ordering::Relaxed));
        if let Turn::Finished { cleared } = turn {
            break cleared;
        }
    };

    // Assert: 35 ranges, and a turn both reads and rewrites at most one.
    assert_eq!(cleared, 2);
    assert!(
        most > 0 && most < whole_table / 8,
        "{most} of {whole_table}"
    );
}

#[test]
fn a_range_without_values_is_not_written_and_needs_no_lock() {
    let ledger = ledgers::nothing_to_clear();
    let conn = ledger.open();
    let other = Connection::open(&ledger.path).expect("other");
    other.execute_batch("BEGIN IMMEDIATE").expect("lock");
    let log = ledger.log_len();

    let turn = SpeculativeClear::with_turn_rows(FEW).turn(&conn);

    assert_eq!(turn.expect("turn"), Turn::Scanned);
    assert_eq!(ledger.log_len(), log);
}

const CHILD: &str = "SPECULATIVE_CLEAR_CHILD";

/// Checks nothing by itself: this is the process the kill test starts, which
/// stops inside the clear and waits to be killed.
#[test]
fn child_that_stops_inside_the_clear() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let (stop_at, path) = spec.split_once('|').expect("spec");
    let stop_at = stop_at.to_string();
    let parked = format!("{path}.parked");
    let mut conn = crate::db::open(path).expect("open").into_conn();
    // Too small to hold the change, so part of it is in the log when killed.
    conn.execute_batch("PRAGMA cache_size = 2").expect("cache");
    conn.update_hook(Some(move |_, _: &str, table: &str, rowid: i64| {
        if table == stop_at || format!("{table}:{rowid}") == stop_at {
            std::fs::write(&parked, b"").expect("signal");
            loop {
                std::thread::park();
            }
        }
    }))
    .expect("hook");
    clear_with(&conn, FEW);
    panic!("the clear never reached its stop");
}

fn kill_inside_the_clear(ledger: &Ledger, stop_at: &str) {
    let mut child = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "speculative_clear::tests::child_that_stops_inside_the_clear",
        ])
        .env(CHILD, format!("{stop_at}|{}", ledger.path.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("child");
    let parked = format!("{}.parked", ledger.path.display());
    let limit = Instant::now() + Duration::from_secs(30);
    while !Path::new(&parked).exists() {
        assert!(child.try_wait().expect("child state").is_none(), "exited");
        assert!(Instant::now() < limit, "the child never stopped");
        std::thread::sleep(Duration::from_millis(5));
    }
    child.kill().expect("kill");
    child.wait().expect("reap");
}

#[test]
fn a_process_killed_part_way_keeps_whole_units_and_the_next_start_completes() {
    // Rows of the units before the one it is killed in stay cleared.
    for (stop_at, first_left) in [("requests:20", Some(16)), ("meta", None)] {
        // Arrange
        let ledger = ledgers::current();
        let (before, mut left) = {
            let conn = ledger.open();
            (kept(&conn), speculative_cells(&conn))
        };
        left.retain(|(_, rowid, _)| first_left.is_some_and(|first| *rowid >= first));

        // Act
        kill_inside_the_clear(&ledger, stop_at);

        // Assert
        let conn = ledger.open();
        assert_eq!(integrity(&conn), "ok", "{stop_at}");
        assert_eq!(marker(&conn), None, "{stop_at}");
        assert_eq!(kept(&conn), before, "{stop_at}");
        assert_eq!(speculative_cells(&conn), left, "{stop_at}");
        completes(&conn);
    }
}

#[test]
fn data_version_moves_for_other_connections_only() {
    // Arrange
    let ledger = ledgers::current();
    let conn = ledger.open();
    let other = Connection::open(&ledger.path).expect("other");
    let start = data_version(&conn).expect("version");

    // Act + Assert: this connection's own writes and checkpoints.
    conn.execute_batch("INSERT INTO meta VALUES ('own', '1')")
        .expect("own commit");
    release_log_space(&conn).expect("own checkpoint");
    conn.execute_batch("UPDATE meta SET value = '2' WHERE key = 'own'")
        .expect("own commit after it");
    assert_eq!(data_version(&conn).expect("version"), start);

    let mut last = start;
    for sql in ["INSERT INTO meta VALUES ('other', '1')", "VACUUM"] {
        other.execute_batch(sql).expect(sql);
        let now = data_version(&conn).expect("version");
        assert_ne!(now, last, "{sql}");
        last = now;
    }
}

#[test]
fn a_commit_by_another_connection_during_the_last_pass_starts_a_new_one() {
    const REUSE_THE_HIGHEST_ROWID: &str = "
        CREATE TEMP TABLE last AS SELECT * FROM requests WHERE rowid = 28;
        DELETE FROM requests WHERE rowid = 28;
        UPDATE last SET would_trim_tokens = 0;
        INSERT INTO requests SELECT * FROM last;";
    for (name, theirs, added) in [
        ("a value behind the position", REUSE_THE_HIGHEST_ROWID, 1),
        ("a rebuild that could move rows", "VACUUM", 0),
    ] {
        // Arrange: every row read, none with a value, the marker still to write.
        let ledger = ledgers::nothing_to_clear();
        let conn = ledger.open();
        let mut clear = SpeculativeClear::with_turn_rows(FEW);
        for _ in 0..6 {
            assert_eq!(clear.turn(&conn).expect(name), Turn::Scanned, "{name}");
        }
        let other = Connection::open(&ledger.path).expect("other");
        other.execute_batch(theirs).expect(name);
        let cells = speculative_cells(&conn);
        assert_eq!(cells.len(), added, "{name}");
        assert!(cells.iter().all(|(_, rowid, _)| *rowid == 28), "{name}");

        // Act
        let turn = clear.turn(&conn).expect(name);

        // Assert
        assert_eq!(turn, Turn::PassVoided, "{name}");
        assert_eq!(marker(&conn), None, "{name}");
        while !matches!(clear.turn(&conn).expect(name), Turn::Finished { .. }) {}
        assert_eq!(speculative_cells(&conn), [], "{name}");
    }
}

#[test]
fn a_transaction_left_open_is_ended_and_one_that_cannot_be_loses_the_connection() {
    for (rollback_works, want) in [(true, "Failed"), (false, "ConnectionLost")] {
        // Arrange: a turn cannot begin inside a transaction.
        let mut conn = ledgers::current().open();
        conn.execute_batch("BEGIN").expect("begin");
        conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Transaction {
                operation: TransactionOperation::Rollback,
            } if !rollback_works => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .expect("authorizer");

        // Act
        let stopped = SpeculativeClear::with_turn_rows(FEW)
            .turn(&conn)
            .expect_err(want);

        // Assert
        assert!(format!("{stopped:?}").starts_with(want), "{stopped:?}");
        assert_eq!(conn.is_autocommit(), rollback_works);
    }
}

#[test]
fn a_failed_turn_empties_the_log_or_gives_up_soon_when_another_connection_is_in_the_way() {
    for (name, theirs, log_emptied) in [
        ("nobody", "", true),
        ("write lock", "BEGIN IMMEDIATE", false),
        (
            "old snapshot",
            "BEGIN; SELECT COUNT(*) FROM requests",
            false,
        ),
    ] {
        // Arrange: a commit in the log, after the snapshot where there is one,
        // and a turn whose first read of the table is refused.
        let ledger = ledgers::current();
        let mut conn = ledger.open();
        let other = Connection::open(&ledger.path).expect("other");
        let commit = |key: &str| {
            conn.execute("INSERT INTO meta VALUES (?1, 'x')", [key])
                .expect(name);
        };
        commit("a");
        if name == "write lock" {
            commit("b");
            other.execute_batch(theirs).expect(name);
        } else {
            other.execute_batch(theirs).expect(name);
            commit("b");
        }
        let before = untouched(&conn);
        assert!(ledger.log_len() > 0, "{name}: premise");
        conn.authorizer(Some(refuse_requests)).expect("authorizer");

        // Act
        let started = Instant::now();
        let stopped = SpeculativeClear::with_turn_rows(FEW).turn(&conn);
        let took = started.elapsed();

        // Assert
        assert!(matches!(stopped, Err(Stopped::Failed(_))), "{stopped:?}");
        assert!(took < Duration::from_secs(2), "{name}: waited {took:?}");
        assert_eq!(ledger.log_len() == 0, log_emptied, "{name}");
        assert!(conn.is_autocommit(), "{name}");
        assert_eq!(busy_timeout_ms(&conn), BUSY_TIMEOUT_MS, "{name}");
        conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .expect("authorizer");
        assert_eq!(untouched(&conn), before, "{name}");
    }
}

/// Refuse the second log checkpoint of a turn: the one after its commit.
fn refuse_the_second_checkpoint(conn: &mut Connection) {
    let mut seen = 0;
    conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Pragma {
            pragma_name: "wal_checkpoint",
            ..
        } => {
            seen += 1;
            if seen == 2 {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }
        _ => Authorization::Allow,
    }))
    .expect("authorizer");
}

#[test]
#[traced_test]
fn an_error_from_the_checkpoint_after_a_commit_does_not_undo_or_fail_the_step() {
    // Arrange + Act: a step that clears values.
    let mut conn = ledgers::current().open();
    let mut clear = SpeculativeClear::with_turn_rows(FEW);
    refuse_the_second_checkpoint(&mut conn);
    let turn = clear.turn(&conn).expect("the values are cleared");

    // Assert
    assert_eq!(turn, Turn::Cleared);
    assert!(speculative_cells(&conn).iter().all(|(_, row, _)| *row > 5));
    assert_eq!(busy_timeout_ms(&conn), BUSY_TIMEOUT_MS);

    // Arrange + Act: the step that records the marker.
    let mut conn = ledgers::empty().open();
    refuse_the_second_checkpoint(&mut conn);
    let turn = SpeculativeClear::with_turn_rows(FEW)
        .turn(&conn)
        .expect("the marker is recorded");

    // Assert
    assert_eq!(turn, Turn::Finished { cleared: 0 });
    assert_eq!(marker(&conn), Some("0".to_string()));
    logs_assert(|lines: &[&str]| {
        let told: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("usage log checkpoint"))
            .collect();
        let quiet = |l: &&&str| l.contains(" DEBUG ") && l.contains("not authorized");
        if told.len() == 2 && told.iter().all(quiet) {
            Ok(())
        } else {
            Err(format!("want one DEBUG line per failure, got {told:?}"))
        }
    });
}

#[test]
fn a_reader_that_arrives_during_a_step_stops_the_next_one() {
    // Arrange: the reader takes its snapshot once the log has been emptied and
    // the step has changed its first row.
    let ledger = ledgers::current();
    let mut conn = ledger.open();
    let path = ledger.path.clone();
    let (sender, reader) = std::sync::mpsc::channel();
    let mut arrived = false;
    conn.update_hook(Some(move |_, _: &str, _: &str, _| {
        if !std::mem::replace(&mut arrived, true) {
            let reader = Connection::open(&path).expect("reader");
            reader
                .execute_batch("BEGIN; SELECT COUNT(*) FROM requests")
                .expect("snapshot");
            sender.send(reader).expect("hand over");
        }
    }))
    .expect("hook");
    let mut clear = SpeculativeClear::with_turn_rows(FEW);

    // Act
    let first = clear.turn(&conn).expect("turn");
    let left = speculative_cells(&conn);
    let log = ledger.log_len();
    let next = [clear.turn(&conn), clear.turn(&conn)].map(|t| t.expect("turn"));

    // Assert
    assert_eq!(first, Turn::Cleared);
    assert!(log > 0, "premise: the reader keeps the log");
    assert_eq!(next, [Turn::Blocked, Turn::Blocked]);
    assert_eq!(ledger.log_len(), log);
    assert_eq!(speculative_cells(&conn), left);
    drop(reader.recv().expect("reader"));
    while !matches!(clear.turn(&conn).expect("turn"), Turn::Finished { .. }) {}
    assert_eq!(speculative_cells(&conn), []);
}
