//! What one reading-history message costs the writer on a long history.

use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::test_support::prepare_ledger;

const SLOT: i64 = 300_000;
const DAYS: i64 = 90;
const SLOTS: i64 = DAYS * 288;
const ACCOUNTS: i64 = 8;
const START: i64 = 1_700_000_100_000;
const MESSAGES: i64 = 5_000;

/// One response's reading: a five-hour and a weekly window.
fn observation(ts_ms: i64, account: i64, used: f64) -> Vec<AccountReadingRow> {
    [
        (18_000, WindowLengthClass::Short),
        (604_800, WindowLengthClass::Long),
    ]
    .map(|(window_secs, length_class)| AccountReadingRow {
        ts_ms,
        account: format!("anthropic#account-{account}"),
        source: AccountReadingSource::Response,
        window: Some(AccountReadingWindow {
            window_secs,
            scope: None,
            length_class,
            used,
            reset_ms: Some(START + (SLOTS + MESSAGES) * SLOT),
            started: WindowStarted::Unknown,
        }),
    })
    .to_vec()
}

fn seed(conn: &Connection) {
    let tx = conn.unchecked_transaction().expect("begin");
    for slot in 0..SLOTS {
        for account in 0..ACCOUNTS {
            for row in observation(START + slot * SLOT, account, 0.5) {
                store_row(&tx, &row).expect("seed");
            }
        }
    }
    tx.commit().expect("commit");
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let at = |percent: usize| times[(times.len() - 1) * percent / 100];
    println!(
        "{name}: p50 {:?} p95 {:?} p99 {:?} max {:?}",
        at(50),
        at(95),
        at(99),
        at(100)
    );
}

/// Times one message of each kind on 90 days of history (414,720 rows): one
/// that starts a slot, one that raises it and one that changes nothing.
///
/// `#[ignore]`d: the numbers need a release build on a quiet machine and
/// `TMPDIR` on real storage. The command is in docs/DEVELOPMENT.md
/// "Explicit runs".
#[test]
#[ignore = "times the writer on a 90-day history; see docs/DEVELOPMENT.md \"Explicit runs\""]
fn a_history_message_on_ninety_days_of_readings() {
    // Arrange
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    prepare_ledger(&path);
    let db = crate::db::open(&path).expect("open");
    let conn = db.conn();
    seed(conn);
    let count = || -> i64 {
        conn.query_row("SELECT COUNT(*) FROM account_readings", [], |r| r.get(0))
            .expect("count")
    };
    let seeded = count();
    println!("rows: {seeded}");

    // Act: each kind sends its own messages to its own slots.
    let time = |rows: Vec<AccountReadingRow>| {
        let started = Instant::now();
        store_account_readings(conn, &rows).expect("store");
        started.elapsed()
    };
    let now = |n: i64| START + (SLOTS + n) * SLOT;
    let new_slot = (0..MESSAGES)
        .map(|n| time(observation(now(n), n % ACCOUNTS, 0.5)))
        .collect();
    let raised = (0..MESSAGES)
        .map(|n| time(observation(now(n) + 1, n % ACCOUNTS, 0.6)))
        .collect();
    let covered = (0..MESSAGES)
        .map(|n| time(observation(now(n) + 2, n % ACCOUNTS, 0.4)))
        .collect();

    // Assert
    report("first reading of a slot", new_slot);
    report("higher reading", raised);
    report("reading that changes nothing", covered);
    assert_eq!(seeded, SLOTS * ACCOUNTS * 2);
    assert_eq!(count(), seeded + MESSAGES * 2);
}
