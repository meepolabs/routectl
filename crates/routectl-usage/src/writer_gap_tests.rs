//! Tests for how the writer records request rows a failed insert lost: which
//! losses count, when the gap row is attempted, and what a restart still sees.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use tempfile::TempDir;

use super::*;
use crate::account_reading::{AccountReadingRow, AccountReadingSource};
use crate::query::observation_totals;

/// Above the real busy timeout, with room for a loaded machine.
const BOUND: Duration = Duration::from_secs(30);

fn record(id: &str) -> UsageRecord {
    UsageRecord {
        request_id: id.to_string(),
        ..UsageRecord::default()
    }
}

fn request(id: &str) -> WriterMessage {
    WriterMessage::request(Box::new(record(id)))
}

fn reading() -> WriterMessage {
    WriterMessage::account_readings(vec![AccountReadingRow {
        ts_ms: 1,
        account: "acct".to_string(),
        source: AccountReadingSource::Poll,
        window: None,
    }])
}

fn event() -> CapabilityEvent {
    CapabilityEvent {
        ts: 1_000,
        lane_key: "p1#m".to_string(),
        capability: "web_search".to_string(),
        verdict: "broken".to_string(),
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

fn capability_event() -> WriterMessage {
    WriterMessage::capability_event(
        event(),
        EventStamp {
            generation: 1,
            incarnation: 1,
        },
    )
}

fn batch() -> WriterMessage {
    let (ack, _) = tokio::sync::oneshot::channel();
    WriterMessage::capability_batch(crate::capability_batch::CapabilityBatch {
        events: vec![event()],
        ack,
        generation: 1,
        incarnation: 1,
    })
}

/// `(cause, dropped)`.
type GapRow = (String, i64);

/// Every gap row, in the order they were written.
fn gap_rows(path: &Path) -> Vec<GapRow> {
    Connection::open(path)
        .expect("open")
        .prepare("SELECT cause, dropped FROM ledger_gaps ORDER BY rowid")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn write_error_rows(dropped: &[i64]) -> Vec<GapRow> {
    dropped
        .iter()
        .map(|n| ("write_error".to_string(), *n))
        .collect()
}

fn request_ids(path: &Path) -> Vec<String> {
    Connection::open(path)
        .expect("open")
        .prepare("SELECT request_id FROM requests ORDER BY rowid")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// Hold the write lock of the database at `path` until the connection drops.
fn lock(path: &Path) -> Connection {
    let conn = Connection::open(path).expect("open");
    conn.execute_batch("BEGIN IMMEDIATE").expect("lock");
    conn
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + BOUND;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// How often the writer tried to insert into each of the two tables.
#[derive(Default)]
struct Attempts {
    requests: AtomicUsize,
    gaps: AtomicUsize,
}

/// A writer state driven on the test's own thread.
struct Rig {
    _dir: TempDir,
    path: PathBuf,
    state: WriterState,
    counters: Arc<UsageCounters>,
}

impl Rig {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("usage.db");
        let counters = Arc::new(UsageCounters::default());
        let state = WriterState::over(crate::db::open(&path), &counters);
        state
            .conn
            .as_ref()
            .expect("connection")
            .busy_timeout(Duration::from_millis(20))
            .expect("timeout");
        Self {
            _dir: dir,
            path,
            state,
            counters,
        }
    }

    /// Refuse the request inserts and the gap inserts whose zero-based
    /// attempt number is listed, and every address record when asked.
    fn refuse(
        &mut self,
        requests: &'static [usize],
        gaps: &'static [usize],
        is_address_refused: bool,
    ) -> Arc<Attempts> {
        let attempts = Arc::new(Attempts::default());
        let seen = Arc::clone(&attempts);
        let conn = self.state.conn.as_mut().expect("connection");
        conn.authorizer(Some(move |ctx: AuthContext<'_>| {
            let is_refused = match ctx.action {
                AuthAction::Insert {
                    table_name: "requests",
                } => requests.contains(&seen.requests.fetch_add(1, Ordering::Relaxed)),
                AuthAction::Insert {
                    table_name: "ledger_gaps",
                } => gaps.contains(&seen.gaps.fetch_add(1, Ordering::Relaxed)),
                AuthAction::Insert { table_name: "meta" } => is_address_refused,
                _ => false,
            };
            if is_refused {
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))
        .expect("authorizer");
        attempts
    }

    fn change_address(&self) {
        let (sender, _) = mpsc::channel(1);
        UsageHandle::new(sender, Arc::clone(&self.counters))
            .begin_addresses([("p1".to_string(), "b".to_string())].into(), 0);
    }

    /// Handle `messages`, then stop.
    fn run(&mut self, messages: Vec<WriterMessage>) {
        let (sender, mut receiver) = mpsc::channel(messages.len().max(1));
        for message in messages {
            assert!(sender.try_send(message).is_ok());
        }
        drop(sender);
        drain(&mut self.state, None, &mut receiver, &self.counters);
    }
}

/// The whole path at the real busy timeout: a second connection holds the
/// lock until an insert gives up, lets go, and the count is still there after
/// a restart. Without the lock the same steps record nothing.
#[test]
fn a_row_lost_to_a_held_lock_marks_its_window_incomplete_after_a_restart() {
    for (name, is_locked, want_gaps, want_ids) in [
        (
            "locked",
            true,
            write_error_rows(&[1]),
            vec!["before", "after", "restarted"],
        ),
        (
            "control",
            false,
            vec![],
            vec!["before", "during", "after", "restarted"],
        ),
    ] {
        // Arrange
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("usage.db");
        let from_ms = now_epoch_ms();
        let (handle, writer) = UsageWriter::start(path.clone(), 8, 0);
        handle.try_send(record("before"));
        wait_until("the first row", || handle.counters().persisted() == 1);

        // Act: lose a row, let go, write on.
        let held = is_locked.then(|| lock(&path));
        let sent = Instant::now();
        handle.try_send(record("during"));
        wait_until("the row to be handled", || {
            handle.counters().persisted() + handle.counters().write_errors() == 2
        });
        if is_locked {
            assert!(
                sent.elapsed() >= Duration::from_millis(crate::db::BUSY_TIMEOUT_MS),
                "premise: the insert waited out the busy timeout"
            );
        }
        let lost_by_ms = now_epoch_ms();
        std::thread::sleep(Duration::from_millis(20));
        drop(held);
        handle.try_send(record("after"));
        wait_until("the writer to write on", || {
            request_ids(&path).iter().any(|id| id == "after")
        });
        wait_until("the gap row while running", || gap_rows(&path) == want_gaps);
        drop(handle);
        writer.shutdown();
        let (handle, writer) = UsageWriter::start(path.clone(), 8, 0);
        handle.try_send(record("restarted"));
        drop(handle);
        assert_eq!(writer.shutdown(), ShutdownOutcome::Drained, "{name}");

        // Assert: the window ends when the row was lost, before the gap row
        // was written.
        assert_eq!(gap_rows(&path), want_gaps, "{name}");
        assert_eq!(request_ids(&path), want_ids, "{name}");
        let db = crate::db::open_readonly(&path).expect("read open");
        let totals = observation_totals(&db, from_ms, lost_by_ms + 1).expect("totals");
        assert_eq!(totals.has_gap(), is_locked, "{name}");
        assert_eq!(totals.gap_dropped, i64::from(is_locked), "{name}");
    }
}

/// `(name, messages, whether an address change is pending, gap rows)`.
type LossCase = (&'static str, Vec<WriterMessage>, bool, Vec<GapRow>);

#[test]
fn only_a_lost_request_row_adds_a_gap_row() {
    let cases: [LossCase; 5] = [
        (
            "a request, the control",
            vec![request("lost")],
            false,
            write_error_rows(&[1]),
        ),
        (
            "a capability event",
            vec![capability_event()],
            false,
            vec![],
        ),
        ("a capability batch", vec![batch()], false, vec![]),
        ("an account reading", vec![reading()], false, vec![]),
        ("an address change", vec![], true, vec![]),
    ];
    for (name, messages, is_address_changed, want) in cases {
        // Arrange
        let mut rig = Rig::new();
        if is_address_changed {
            rig.change_address();
        }

        // Act
        let held = lock(&rig.path);
        rig.run(messages);
        let errors_while_locked = rig.counters.write_errors();
        drop(held);
        rig.run(vec![request("landed")]);

        // Assert
        assert!(errors_while_locked > 0, "premise: a write failed: {name}");
        assert_eq!(gap_rows(&rig.path), want, "{name}");
        assert_eq!(request_ids(&rig.path), ["landed"], "{name}");
    }
}

#[test]
fn a_duplicate_request_id_is_not_a_loss() {
    // Arrange
    let mut rig = Rig::new();

    // Act
    rig.run(vec![request("same"), request("same"), request("other")]);

    // Assert
    assert_eq!(request_ids(&rig.path), ["same", "other"]);
    assert_eq!(gap_rows(&rig.path), []);
}

#[test]
fn queue_full_and_write_error_losses_keep_their_causes_apart() {
    // Arrange
    let mut rig = Rig::new();
    rig.counters.incr_dropped_full();
    rig.counters.incr_dropped_full();

    // Act
    let held = lock(&rig.path);
    rig.run(vec![request("a"), request("b"), request("c")]);
    drop(held);
    rig.run(vec![request("landed"), request("next")]);

    // Assert
    let mut rows = gap_rows(&rig.path);
    rows.sort();
    assert_eq!(
        rows,
        [
            ("queue_full".to_string(), 2),
            ("write_error".to_string(), 3)
        ]
    );
}

struct AttemptCase {
    name: &'static str,
    messages: Vec<WriterMessage>,
    refused_requests: &'static [usize],
    refused_gaps: &'static [usize],
    /// An address change is pending from the start; `true` refuses to store it.
    address_refused: Option<bool>,
    gap_attempts: usize,
    rows: &'static [i64],
}

/// The gap row is attempted after a message whose last write landed, and once
/// at the stop, so a database that refuses writes is not asked twice per
/// message.
#[test]
fn the_gap_row_is_attempted_only_once_writing_works_again() {
    let cases = [
        AttemptCase {
            name: "every write refused: only the stop tries",
            messages: vec![request("a"), request("b"), request("c")],
            refused_requests: &[0, 1, 2],
            refused_gaps: &[],
            address_refused: None,
            gap_attempts: 1,
            rows: &[3],
        },
        AttemptCase {
            name: "a landed row records the losses before it",
            messages: vec![request("a"), request("b"), request("c"), request("d")],
            refused_requests: &[0, 1, 3],
            refused_gaps: &[],
            address_refused: None,
            gap_attempts: 2,
            rows: &[2, 1],
        },
        AttemptCase {
            name: "another kind of row landing counts as writing",
            messages: vec![request("a"), reading(), request("b")],
            refused_requests: &[0, 1],
            refused_gaps: &[],
            address_refused: None,
            gap_attempts: 2,
            rows: &[1, 1],
        },
        AttemptCase {
            name: "a message that writes nothing does not",
            messages: vec![
                request("a"),
                WriterMessage::addresses_changed(),
                request("b"),
            ],
            refused_requests: &[0, 1],
            refused_gaps: &[],
            address_refused: None,
            gap_attempts: 1,
            rows: &[2],
        },
        AttemptCase {
            name: "a row lands while an address store keeps failing",
            messages: vec![request("a"), request("b"), request("c")],
            refused_requests: &[0, 2],
            refused_gaps: &[],
            address_refused: Some(true),
            gap_attempts: 2,
            rows: &[1, 1],
        },
        AttemptCase {
            name: "an address lands and the row after it does not",
            messages: vec![request("a"), request("b")],
            refused_requests: &[0, 1],
            refused_gaps: &[],
            address_refused: Some(false),
            gap_attempts: 1,
            rows: &[2],
        },
        AttemptCase {
            name: "a refused gap row is tried again and counted once",
            messages: vec![request("a"), request("b"), request("c"), request("d")],
            refused_requests: &[0],
            refused_gaps: &[0],
            address_refused: None,
            gap_attempts: 2,
            rows: &[1],
        },
    ];
    for case in cases {
        // Arrange
        let name = case.name;
        let mut rig = Rig::new();
        if case.address_refused.is_some() {
            rig.change_address();
        }
        let attempts = rig.refuse(
            case.refused_requests,
            case.refused_gaps,
            case.address_refused == Some(true),
        );

        // Act
        rig.run(case.messages);

        // Assert
        assert_eq!(gap_rows(&rig.path), write_error_rows(case.rows), "{name}");
        assert_eq!(
            attempts.gaps.load(Ordering::Relaxed),
            case.gap_attempts,
            "{name}"
        );
    }
}
