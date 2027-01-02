use std::path::PathBuf;
use std::sync::Arc;

use tempfile::TempDir;
use tokio::sync::mpsc;

use super::*;
use crate::capability_batch::BatchCommit;
use crate::capability_event::CapabilityEvent;
use crate::handle::UsageCounters;
use crate::record::UsageRecord;
use crate::test_support::{
    Losses, WRITER_HANG_LIMIT, drain_writer, drain_writer_with_losses, start_writer,
};
use crate::writer::{CHANNEL_CAPACITY, CapabilityEventWrite, UsageWriter};

const MOVED: &str = "p1#m";
const RESTING: &str = "p2#m";

fn event(lane: &str, verdict: &str) -> CapabilityEvent {
    CapabilityEvent {
        ts: 1_000,
        lane_key: lane.to_string(),
        capability: "web_search".to_string(),
        verdict: verdict.to_string(),
        phase: "f1".to_string(),
        source: "live".to_string(),
        tier: "self-identifying".to_string(),
        evidence_class: None,
        upstream_token: None,
        catalog_version: 1,
        overlay_revision: 0,
        provider_kind: None,
        vocab_version: None,
    }
}

fn p1_at(digest: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("p1".to_string(), digest.to_string())])
}

fn started() -> (TempDir, PathBuf, UsageHandle, UsageWriter) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    (dir, path, handle, writer)
}

/// One acknowledged event, blocking until its outcome is known.
fn write(handle: &UsageHandle, event: CapabilityEvent, incarnation: u64) -> CapabilityEventWrite {
    let receipt = handle
        .admit_acknowledged_capability_event(event, 1, incarnation)
        .expect("the queue has room");
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(receipt.await_outcome())
}

/// The stored `(digest, cutoff)` of `p1`.
fn record(path: &PathBuf) -> Option<(String, i64)> {
    let conn = Connection::open(path).expect("open");
    let records = read_address_records(&conn).expect("records");
    records.get("p1").map(|r| (r.digest.clone(), r.cutoff))
}

/// Whether the running writer stores `want` for `p1` within
/// [`WRITER_HANG_LIMIT`].
fn becomes(path: &PathBuf, want: (&str, i64)) -> bool {
    let want = Some((want.0.to_string(), want.1));
    let deadline = std::time::Instant::now() + WRITER_HANG_LIMIT;
    while record(path) != want {
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    true
}

/// `(lane, verdict)` of every capability row, in append order.
fn rows(path: &PathBuf) -> Vec<(String, String)> {
    let conn = Connection::open(path).expect("open");
    conn.prepare("SELECT lane_key, verdict FROM capability_events ORDER BY id")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn row(lane: &str, verdict: &str) -> (String, String) {
    (lane.to_string(), verdict.to_string())
}

#[test]
fn a_late_row_is_dropped_for_the_moved_entry_only() {
    // Arrange
    let (_dir, path, handle, writer) = started();
    handle.begin_addresses(p1_at("b"), 7);

    // Act
    let outcomes = [
        write(&handle, event(MOVED, "broken"), 6),
        write(&handle, event(MOVED, "cleared"), 7),
        write(&handle, event(RESTING, "broken"), 7),
        write(&handle, event(MOVED, "broken"), 8),
    ];
    drop(handle);
    drain_writer(writer);

    // Assert
    assert_eq!(
        outcomes,
        [
            CapabilityEventWrite::SupersededByAddressChange,
            CapabilityEventWrite::SupersededByAddressChange,
            CapabilityEventWrite::Committed,
            CapabilityEventWrite::Committed,
        ],
    );
    assert_eq!(rows(&path), [row(RESTING, "broken"), row(MOVED, "broken")]);
}

#[test]
fn a_batch_is_superseded_only_when_every_row_of_it_is() {
    // Arrange
    let (_dir, path, handle, writer) = started();
    let counters = Arc::clone(handle.counters());
    handle.begin_addresses(p1_at("b"), 7);

    // Act
    let commit =
        |events, incarnation| handle.commit_capability_events_blocking_at(events, 1, incarnation);
    let all_late = commit(vec![event(MOVED, "cleared")], 7);
    let one_late = commit(vec![event(MOVED, "cleared"), event(RESTING, "cleared")], 7);
    let none_late = commit(vec![event(MOVED, "cleared")], 8);
    let empty = commit(Vec::new(), 7);
    drop(handle);
    drain_writer(writer);

    // Assert
    assert_eq!(all_late, BatchCommit::Superseded);
    assert_eq!(one_late, BatchCommit::Committed { rows: 1 });
    assert_eq!(none_late, BatchCommit::Committed { rows: 1 });
    assert_eq!(empty, BatchCommit::Committed { rows: 0 });
    assert_eq!(
        rows(&path),
        [row(RESTING, "cleared"), row(MOVED, "cleared")]
    );
    assert_eq!(
        counters.write_errors(),
        0,
        "a refused late row is no failure"
    );
    assert_eq!(counters.capability_events_superseded(), 2);
}

/// Each history of hand-overs around one row, with the record it leaves.
#[test]
fn the_stored_cutoff_moves_when_the_address_does() {
    #[derive(Debug)]
    enum Do {
        Confirm(&'static str),
        Begin(&'static str),
        Row,
    }
    use Do::{Begin, Confirm, Row};
    let cases: &[(&[Do], (&str, i64))] = &[
        (&[Row, Confirm("a")], ("a", 0)),
        (&[Confirm("a"), Row, Confirm("a")], ("a", 0)),
        (&[Confirm("a"), Row, Confirm("b")], ("b", 1)),
        (&[Confirm("a"), Row, Begin("b")], ("b", 1)),
        (&[Row, Begin("b")], ("b", 1)),
        (&[Confirm("a"), Row, Begin("b"), Row, Begin("a")], ("a", 2)),
    ];
    for (steps, (digest, cutoff)) in cases {
        // Arrange
        let (_dir, path, handle, writer) = started();

        // Act
        for (incarnation, step) in (1..).zip(*steps) {
            match step {
                Confirm(digest) => handle.confirm_addresses(p1_at(digest)),
                Begin(digest) => handle.begin_addresses(p1_at(digest), incarnation),
                Row => {
                    let written = write(&handle, event(MOVED, "broken"), incarnation);
                    assert_eq!(written, CapabilityEventWrite::Committed, "{steps:?}");
                }
            }
        }
        drop(handle);
        drain_writer(writer);

        // Assert
        assert_eq!(
            record(&path),
            Some(((*digest).to_string(), *cutoff)),
            "{steps:?}"
        );
    }
}

/// The queue holds nothing but usage rows, so no wake-up was accepted; and the
/// entry is back at its stored address before the writer looks.
#[test]
fn a_full_queue_loses_no_address_change() {
    // Arrange: a stored record and one row, then a queue nobody reads.
    let (_dir, path, handle, writer) = started();
    handle.confirm_addresses(p1_at("a"));
    assert!(write(&handle, event(MOVED, "broken"), 1).is_durable());
    drop(handle);
    drain_writer(writer);
    let (tx, rx) = mpsc::channel(1);
    let counters = Arc::new(UsageCounters::default());
    let handle = UsageHandle::new(tx, Arc::clone(&counters));
    handle.try_send(UsageRecord::default());
    handle.try_send(UsageRecord::default());
    assert_eq!(counters.dropped_full(), 1, "premise: the queue is full");

    // Act
    handle.begin_addresses(p1_at("b"), 1);
    handle.begin_addresses(p1_at("a"), 1);
    let writer = UsageWriter::start_over_channel(path.clone(), 0, rx, counters);

    // Assert: stored with the next message, not only at the stop.
    let stored = becomes(&path, ("a", 1));
    drop(handle);
    let losses = drain_writer_with_losses(writer);
    assert_eq!(
        losses,
        Losses {
            requests_queue_full: 1,
            ..Losses::default()
        },
    );
    assert!(stored, "{:?}", record(&path));
}

/// A process that ends without a clean stop has stored the change already.
#[test]
fn a_change_wakes_an_idle_writer() {
    let (_dir, path, handle, writer) = started();
    assert!(write(&handle, event(MOVED, "broken"), 1).is_durable());

    handle.begin_addresses(p1_at("b"), 1);

    let stored = becomes(&path, ("b", 1));
    drop(handle);
    drain_writer(writer);
    assert!(stored, "{:?}", record(&path));
}

#[test]
fn no_capability_row_lands_until_the_address_is_stored() {
    // Arrange: the address record cannot be written.
    let (_dir, path, handle, writer) = started();
    assert!(write(&handle, event(RESTING, "broken"), 1).is_durable());
    let other = Connection::open(&path).expect("second connection");
    other
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON meta \
             WHEN NEW.key LIKE 'capability_address:%' \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .expect("trigger");
    handle.begin_addresses(p1_at("b"), 1);

    // Act
    let refused = [
        write(&handle, event(MOVED, "broken"), 2),
        write(&handle, event(RESTING, "broken"), 3),
    ];
    let refused_batch =
        handle.commit_capability_events_blocking_at(vec![event(RESTING, "cleared")], 1, 4);
    let while_failing = (rows(&path).len(), record(&path));
    other.execute_batch("DROP TRIGGER refuse").expect("drop");
    let landed = write(&handle, event(MOVED, "broken"), 5);
    drop(handle);
    let losses = drain_writer_with_losses(writer);

    // Assert
    assert_eq!(refused, [CapabilityEventWrite::WriteFailed; 2]);
    assert_eq!(refused_batch, BatchCommit::WriteFailed);
    assert_eq!(while_failing, (1, None));
    assert_eq!(landed, CapabilityEventWrite::Committed);
    assert_eq!(
        losses,
        Losses {
            write_errors: 4,
            ..Losses::default()
        },
        "one refused address store for the change itself and for each message after it",
    );
    assert_eq!(record(&path), Some(("b".to_string(), 1)));
}

/// Every entry name reads back as stored: when one entry moves, its old row
/// stops counting and the row of every other entry keeps counting.
#[test]
fn a_move_covers_the_named_entry_only_whatever_its_name_holds() {
    const NAMES: [&str; 11] = [
        "p",
        "p\0",
        "p\0x",
        "pq",
        "p%",
        "p_",
        "%",
        "p\nq",
        "\u{e9}\u{4e2d}",
        "capability_address:p",
        "",
    ];
    for moved in NAMES {
        // Arrange: one row per entry, all at address "a".
        let (_dir, path, handle, writer) = started();
        handle.confirm_addresses(NAMES.map(|n| (n.to_string(), "a".to_string())).into());
        for name in NAMES {
            assert!(write(&handle, event(&format!("{name}#m"), "broken"), 1).is_durable());
        }

        // Act
        handle.begin_addresses([(moved.to_string(), "b".to_string())].into(), 1);
        drop(handle);
        drain_writer(writer);

        // Assert
        let conn = Connection::open(&path).expect("open");
        let records = read_address_records(&conn).expect("records");
        let mut names = NAMES.to_vec();
        names.sort_unstable();
        assert_eq!(records.keys().collect::<Vec<_>>(), names, "{moved:?}");
        let stored = rows(&path);
        assert_eq!(stored.len(), NAMES.len(), "{moved:?}");
        for (id, (lane, _)) in (1..).zip(stored) {
            let name = lane.strip_suffix("#m").expect("a lane of the fixture");
            let now_at = if name == moved { "b" } else { "a" };
            let counts = records[name].admits(now_at, id);
            assert_eq!(counts, name != moved, "{moved:?} moved, row of {name:?}");
        }
        let next_row = i64::try_from(NAMES.len()).expect("small") + 1;
        assert!(records[moved].admits("b", next_row), "{moved:?}");
    }
}

/// Ids of the newest rows are reused once those rows are deleted. A prune keeps
/// the newest boundary, so a row written after it still counts.
#[test]
fn a_prune_never_puts_a_cutoff_above_a_later_row() {
    // Arrange: a boundary, an old row, and a move that covers both.
    let (_dir, path, handle, writer) = started();
    let boundary = CapabilityEvent::tombstone(1, 1, 0);
    let _ = handle.commit_capability_events_blocking(vec![event(MOVED, "broken"), boundary], 1);
    handle.begin_addresses(p1_at("b"), 1);
    drop(handle);
    drain_writer(writer);

    // Act: a start prunes everything older than a day, then a row is learned.
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 1);
    assert!(write(&handle, event(MOVED, "broken"), 1).is_durable());
    drop(handle);
    drain_writer(writer);

    // Assert
    let conn = Connection::open(&path).expect("open");
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM capability_events ORDER BY id")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("ids");
    assert_eq!(ids, [2, 3], "the old row is pruned, the boundary is kept");
    let records = read_address_records(&conn).expect("records");
    assert!(records["p1"].admits("b", 3), "the later row counts");
    assert!(!records["p1"].admits("b", 2), "the covered one does not");
    assert!(!records["p1"].admits("a", 3), "nor does another address");
}

/// The outcome of reading the records of a ledger that holds one record for
/// `p1`, after `edit`: the entries read, or `None` when the read fails.
fn entries_read_after(edit: &str) -> Option<Vec<String>> {
    let (_dir, path, handle, writer) = started();
    handle.confirm_addresses(p1_at("a"));
    drop(handle);
    drain_writer(writer);
    let conn = Connection::open(&path).expect("open");
    conn.execute_batch(edit).expect("edit");
    read_address_records(&conn)
        .ok()
        .map(|records| records.into_keys().collect())
}

#[test]
fn a_key_that_is_no_address_record_leaves_the_records_readable() {
    for (name, key) in [
        ("a blob", "x'00ff'"),
        ("an empty blob", "x''"),
        ("text that is not UTF-8", "CAST(x'ff' AS TEXT)"),
    ] {
        let edit = format!("INSERT INTO meta (key, value) VALUES ({key}, 'v')");

        assert_eq!(
            entries_read_after(&edit),
            Some(vec!["p1".to_string()]),
            "{name}"
        );
    }
}

/// A record that cannot be decoded, and a database that cannot be read, fail
/// the read rather than pass for an entry without a record.
#[test]
fn a_damaged_record_or_a_failing_database_fails_the_read() {
    for (name, edit) in [
        (
            "a blob value",
            "UPDATE meta SET value = CAST(value AS BLOB) WHERE key = 'capability_address:p1'",
        ),
        (
            "a blob key",
            "UPDATE meta SET key = CAST(key AS BLOB) WHERE key = 'capability_address:p1'",
        ),
        (
            "an entry name that is not UTF-8",
            "UPDATE meta SET key = CAST(CAST(key AS BLOB) || x'ff' AS TEXT) \
             WHERE key = 'capability_address:p1'",
        ),
        (
            "an error while reading rows",
            "DROP TABLE meta; CREATE VIEW meta AS \
             SELECT 'k' AS key, abs(-9223372036854775808) AS value",
        ),
    ] {
        assert_eq!(entries_read_after(edit), None, "{name}");
    }
}

#[test]
fn an_unreadable_record_admits_nothing() {
    for value in ["", "a", "a x", " 0"] {
        let record = AddressRecord::parse(value);
        assert!(!record.admits("a", i64::MAX - 1), "{value:?}");
    }
}
