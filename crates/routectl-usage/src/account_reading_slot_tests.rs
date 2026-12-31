//! The stored-row rule: one row per account, window, series and 5-minute
//! slot, holding that slot's highest reading.

use std::path::Path;

use rusqlite::Connection;
use tempfile::TempDir;

use super::*;
use crate::test_support::{drain_writer, prepare_ledger, start_writer};
use crate::writer::CHANNEL_CAPACITY;

const MINUTE_MS: i64 = 60_000;
const SLOT: i64 = 5 * MINUTE_MS;
const DAY_MS: i64 = 86_400_000;
/// The start of a slot.
const START: i64 = 1_700_000_100_000;
const RESET: i64 = START + 3_600_000;
const NEXT_RESET: i64 = RESET + 18_000_000;

fn ledger() -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    prepare_ledger(&path);
    (dir, path)
}

fn reading(ts_ms: i64, used: f64, reset_ms: Option<i64>) -> AccountReadingRow {
    AccountReadingRow {
        ts_ms,
        account: "acct".into(),
        source: AccountReadingSource::Response,
        window: Some(AccountReadingWindow {
            window_secs: 18_000,
            scope: None,
            length_class: WindowLengthClass::Short,
            used,
            reset_ms,
            started: if reset_ms.is_some() {
                WindowStarted::Unknown
            } else {
                WindowStarted::No
            },
        }),
    }
}

fn no_windows(ts_ms: i64) -> AccountReadingRow {
    AccountReadingRow {
        window: None,
        ..reading(ts_ms, 0.0, None)
    }
}

/// Write each reading as its own observation through one connection.
fn write_each(path: &Path, readings: &[AccountReadingRow]) {
    let db = crate::db::open(path).expect("open");
    for row in readings {
        store_account_readings(db.conn(), std::slice::from_ref(row)).expect("write");
    }
}

/// `(ts_ms, used, reset_ms)` of every row, oldest first.
fn stored(path: &Path) -> Vec<(i64, Option<f64>, Option<i64>)> {
    let conn = Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare("SELECT ts_ms, used, reset_ms FROM account_readings ORDER BY ts_ms, reset_ms")
        .expect("prepare");
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn count(path: &Path) -> i64 {
    Connection::open(path)
        .expect("read open")
        .query_row("SELECT COUNT(*) FROM account_readings", [], |r| r.get(0))
        .expect("count")
}

#[test]
fn a_slot_keeps_its_highest_reading_whatever_the_arrival_order() {
    let low = reading(START + 1, 0.2, Some(RESET));
    let high = reading(START + 2, 0.7, Some(RESET + 1_000));
    let mid = reading(START + 3, 0.5, Some(RESET + 2_000));
    let orders = [
        ("rising", [&low, &mid, &high]),
        ("falling", [&high, &mid, &low]),
        ("highest in the middle", [&low, &high, &mid]),
    ];
    for (name, order) in orders {
        // Arrange
        let (_dir, path) = ledger();

        // Act
        write_each(&path, &order.map(Clone::clone));

        // Assert
        assert_eq!(
            stored(&path),
            [(START + 2, Some(0.7), Some(RESET + 1_000))],
            "{name}"
        );
    }
}

#[test]
fn an_equal_reading_leaves_the_first_one_standing() {
    let (_dir, path) = ledger();

    write_each(
        &path,
        &[
            reading(START + 1, 0.5, Some(RESET)),
            reading(START + 2, 0.5, Some(RESET)),
        ],
    );

    assert_eq!(stored(&path), [(START + 1, Some(0.5), Some(RESET))]);
}

#[test]
fn every_column_of_a_replaced_row_comes_from_the_higher_reading() {
    // Arrange
    let (_dir, path) = ledger();
    let polled = AccountReadingRow {
        source: AccountReadingSource::Poll,
        window: Some(AccountReadingWindow {
            started: WindowStarted::Yes,
            ..reading(0, 0.6, Some(RESET + 9_000)).window.expect("window")
        }),
        ..reading(START + 60_000, 0.0, None)
    };

    // Act
    write_each(&path, &[reading(START, 0.3, Some(RESET)), polled]);

    // Assert
    let row: (i64, String, String, f64, i64, String) = Connection::open(&path)
        .expect("read open")
        .query_row(
            "SELECT ts_ms, source, report, used, reset_ms, started FROM account_readings",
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
        .expect("one row");
    assert_eq!(count(&path), 1);
    assert_eq!(
        row,
        (
            START + 60_000,
            "poll".into(),
            "windows".into(),
            0.6,
            RESET + 9_000,
            "yes".into()
        )
    );
}

#[test]
fn a_reset_inside_a_slot_starts_a_second_row_and_keeps_the_ended_peak() {
    // Arrange
    let (_dir, path) = ledger();

    // Act
    write_each(
        &path,
        &[
            reading(START + 1, 0.95, Some(RESET)),
            reading(START + 2, 0.01, Some(NEXT_RESET)),
            reading(START + 3, 0.04, Some(NEXT_RESET)),
        ],
    );

    // Assert
    assert_eq!(
        stored(&path),
        [
            (START + 1, Some(0.95), Some(RESET)),
            (START + 3, Some(0.04), Some(NEXT_RESET)),
        ]
    );
}

#[test]
fn resets_up_to_five_minutes_apart_are_one_series() {
    let rows = [
        ("five minutes later", RESET + SLOT, 1),
        ("five minutes earlier", RESET - SLOT, 1),
        ("a millisecond more", RESET + SLOT + 1, 2),
        ("a millisecond less", RESET - SLOT - 1, 2),
    ];
    for (name, other_reset, expected) in rows {
        // Arrange
        let (_dir, path) = ledger();

        // Act
        write_each(
            &path,
            &[
                reading(START, 0.5, Some(RESET)),
                reading(START + 1, 0.4, Some(other_reset)),
            ],
        );

        // Assert
        assert_eq!(count(&path), expected, "{name}");
    }
}

#[test]
fn a_third_reset_in_a_slot_goes_to_the_row_with_the_nearest_reset() {
    let near_second = NEXT_RESET + 2 * SLOT;
    let rows = [
        (
            "higher than the nearest",
            0.3,
            (START + 3, Some(0.3), Some(near_second)),
        ),
        (
            "lower than the nearest",
            0.1,
            (START + 2, Some(0.2), Some(NEXT_RESET)),
        ),
    ];
    for (name, used, second_row) in rows {
        // Arrange
        let (_dir, path) = ledger();

        // Act
        write_each(
            &path,
            &[
                reading(START + 1, 0.9, Some(RESET)),
                reading(START + 2, 0.2, Some(NEXT_RESET)),
                reading(START + 3, used, Some(near_second)),
            ],
        );

        // Assert
        assert_eq!(
            stored(&path),
            [(START + 1, Some(0.9), Some(RESET)), second_row],
            "{name}"
        );
    }
}

#[test]
fn a_reading_with_an_unknown_reset_joins_the_slots_row() {
    let rows = [
        (
            "unknown after known",
            [
                reading(START, 0.4, Some(RESET)),
                reading(START + 1, 0.0, None),
            ],
            (START, Some(0.4), Some(RESET)),
        ),
        (
            "known after unknown",
            [
                reading(START, 0.0, None),
                reading(START + 1, 0.4, Some(RESET)),
            ],
            (START + 1, Some(0.4), Some(RESET)),
        ),
    ];
    for (name, readings, expected) in rows {
        // Arrange
        let (_dir, path) = ledger();

        // Act
        write_each(&path, &readings);

        // Assert
        assert_eq!(stored(&path), [expected], "{name}");
    }
}

#[test]
fn accounts_lengths_and_scopes_keep_their_own_rows() {
    // Arrange
    let (_dir, path) = ledger();
    let base = reading(START, 0.5, Some(RESET));
    let window = base.window.clone().expect("window");
    let with = |window| AccountReadingRow {
        window: Some(window),
        ..base.clone()
    };
    let distinct = [
        base.clone(),
        AccountReadingRow {
            account: "other".into(),
            ..base.clone()
        },
        with(AccountReadingWindow {
            window_secs: 3_600,
            ..window.clone()
        }),
        with(AccountReadingWindow {
            scope: Some("opus".into()),
            ..window.clone()
        }),
        with(AccountReadingWindow {
            scope: Some("sonnet".into()),
            ..window
        }),
        no_windows(START),
    ];

    // Act: each twice, the second time as one observation.
    write_each(&path, &distinct);
    let db = crate::db::open(&path).expect("open");
    store_account_readings(db.conn(), &distinct).expect("write");

    // Assert
    assert_eq!(count(&path), 6);
}

#[test]
fn a_no_windows_report_leaves_one_row_per_slot() {
    // Arrange
    let (_dir, path) = ledger();

    // Act
    write_each(
        &path,
        &[
            no_windows(START),
            no_windows(START + 9),
            no_windows(START + SLOT),
        ],
    );

    // Assert
    assert_eq!(
        stored(&path),
        [(START, None, None), (START + SLOT, None, None)]
    );
}

#[test]
fn a_slot_runs_from_a_five_minute_mark_to_the_millisecond_before_the_next() {
    let rows = [
        ("first and last millisecond", START, START + SLOT - 1, 1),
        ("across a mark", START + SLOT - 1, START + SLOT, 2),
        ("the later slot first", START + SLOT, START, 2),
        ("across the epoch", -1, 0, 2),
        ("before the epoch", -SLOT, -1, 1),
        ("the largest time", i64::MAX, i64::MAX, 1),
        ("the smallest time", i64::MIN, i64::MIN, 1),
    ];
    for (name, first, second, expected) in rows {
        // Arrange
        let (_dir, path) = ledger();

        // Act
        write_each(
            &path,
            &[
                reading(first, 0.5, Some(RESET)),
                reading(second, 0.4, Some(RESET)),
            ],
        );

        // Assert
        assert_eq!(count(&path), expected, "{name}");
    }
}

#[test]
fn a_writer_restarted_inside_a_slot_carries_on_with_the_stored_row() {
    let rows = [
        ("higher after the restart", 0.8, (START + 60_000, Some(0.8))),
        ("lower after the restart", 0.2, (START, Some(0.5))),
    ];
    for (name, used, (ts_ms, kept)) in rows {
        // Arrange
        let (_dir, path) = ledger();

        // Act
        for row in [
            reading(START, 0.5, Some(RESET)),
            reading(START + 60_000, used, Some(RESET)),
        ] {
            let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
            handle.try_send_account_readings(vec![row]).expect("queued");
            drop(handle);
            drain_writer(writer);
        }

        // Assert
        assert_eq!(stored(&path), [(ts_ms, kept, Some(RESET))], "{name}");
    }
}

#[test]
fn readings_sent_from_many_threads_at_once_leave_the_highest() {
    // Arrange
    const THREADS: i64 = 32;
    const EACH: i64 = 40;
    let (_dir, path) = ledger();
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    let start = std::sync::Arc::new(std::sync::Barrier::new(THREADS as usize));

    // Act: every used fraction is distinct and carries its own time.
    let senders: Vec<_> = (0..THREADS)
        .map(|thread| {
            let handle = handle.clone();
            let start = std::sync::Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                for i in 0..EACH {
                    let n = i * THREADS + thread;
                    let used = n as f64 / 10_000.0;
                    handle
                        .try_send_account_readings(vec![reading(START + n, used, Some(RESET))])
                        .expect("queued");
                }
            })
        })
        .collect();
    for sender in senders {
        sender.join().expect("sender");
    }
    let counters = std::sync::Arc::clone(handle.counters());
    drop(handle);
    drain_writer(writer);

    // Assert
    let top = THREADS * EACH - 1;
    assert_eq!(
        counters.account_readings_persisted(),
        (THREADS * EACH) as u64
    );
    assert_eq!(
        stored(&path),
        [(START + top, Some(top as f64 / 10_000.0), Some(RESET))]
    );
}

#[test]
fn a_day_of_dense_readings_stores_one_row_per_slot_and_one_more_per_mid_slot_reset() {
    // Arrange: a reading every 20 seconds for a day. The five-hour window
    // resets two minutes into a slot, the weekly one not at all.
    const FIVE_HOURS_MS: i64 = 18_000_000;
    let (_dir, path) = ledger();
    let day_start = START - START.rem_euclid(DAY_MS);
    let first_reset = day_start + 2 * MINUTE_MS;
    let weekly_reset = day_start + 5 * DAY_MS;
    let observations: Vec<Vec<AccountReadingRow>> = (0..DAY_MS / 20_000)
        .map(|n| {
            let ts_ms = day_start + n * 20_000;
            let windows_ended = (ts_ms - first_reset).div_euclid(FIVE_HOURS_MS) + 1;
            let reset = first_reset + windows_ended * FIVE_HOURS_MS;
            let elapsed = 1.0 - (reset - ts_ms) as f64 / FIVE_HOURS_MS as f64;
            let mut weekly = reading(ts_ms, n as f64 / 10_000.0, Some(weekly_reset));
            if let Some(window) = weekly.window.as_mut() {
                window.window_secs = 604_800;
                window.length_class = WindowLengthClass::Long;
            }
            vec![reading(ts_ms, elapsed, Some(reset)), weekly]
        })
        .collect();

    // Act
    let db = crate::db::open(&path).expect("open");
    for rows in &observations {
        store_account_readings(db.conn(), rows).expect("write");
    }

    // Assert: resets at 00:02, 05:02, 10:02, 15:02 and 20:02.
    let per_window = |secs: i64| -> i64 {
        db.conn()
            .query_row(
                "SELECT COUNT(*) FROM account_readings WHERE window_secs = ?1",
                [secs],
                |r| r.get(0),
            )
            .expect("count")
    };
    assert_eq!((per_window(18_000), per_window(604_800)), (288 + 5, 288));
    let slots: i64 = db
        .conn()
        .query_row(
            "SELECT COUNT(DISTINCT ts_ms / 300000) FROM account_readings",
            [],
            |r| r.get(0),
        )
        .expect("slots");
    assert_eq!(slots, 288, "every slot of the day has a row");
}

#[test]
fn a_reading_waits_for_another_connections_write_and_then_joins_its_row() {
    // Arrange: another connection has written the slot's row, uncommitted.
    let (_dir, path) = ledger();
    let writing = crate::db::open(&path).expect("open");
    let other = Connection::open(&path).expect("raw open");
    other
        .execute_batch(&format!(
            "BEGIN IMMEDIATE; INSERT INTO account_readings (ts_ms, account, source, report, \
             window_secs, length_class, used, reset_ms, started) \
             VALUES ({START}, 'acct', 'poll', 'windows', 18000, 'short', 0.9, {RESET}, 'yes')"
        ))
        .expect("the uncommitted row");
    let (starting, started) = std::sync::mpsc::channel();

    // Act
    let result = std::thread::scope(|scope| {
        let write = scope.spawn(move || {
            starting.send(()).expect("the test waits");
            store_account_readings(writing.conn(), &[reading(START + 1, 0.5, Some(RESET))])
        });
        started.recv().expect("the write starts");
        std::thread::sleep(std::time::Duration::from_millis(200));
        other.execute_batch("COMMIT").expect("commit");
        write.join().expect("the write returns")
    });

    // Assert
    assert_eq!(result.expect("the write waited"), 0);
    assert_eq!(stored(&path), [(START, Some(0.9), Some(RESET))]);
}

#[test]
fn the_slot_lookup_reads_the_time_index() {
    let (_dir, path) = ledger();
    let conn = Connection::open(&path).expect("read open");
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {SLOT_ROWS_SQL}"))
        .expect("prepare");
    let plan: Vec<String> = stmt
        .query_map(
            rusqlite::params![START, START + SLOT - 1, "acct", 18_000, None::<String>],
            |r| r.get(3),
        )
        .expect("plan")
        .collect::<Result<_, _>>()
        .expect("steps");
    assert_eq!(
        plan,
        [
            "SEARCH account_readings USING INDEX idx_account_readings_ts_ms (ts_ms>? AND ts_ms<?)",
            "USE TEMP B-TREE FOR ORDER BY",
        ]
    );
}
