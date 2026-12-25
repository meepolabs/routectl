//! Tests for when the writer stores a pending address change: once per message,
//! before the message is handled, and with one counted error when it fails.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use tempfile::TempDir;
use tracing_test::traced_test;

use super::*;
use crate::account_reading::{AccountReadingRow, AccountReadingSource};
use crate::capability_address::read_address_records;
use crate::capability_batch::BatchCommit;

const LANE: &str = "p1#m";

fn event(verdict: &str) -> CapabilityEvent {
    CapabilityEvent {
        ts: 1_000,
        lane_key: LANE.to_string(),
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

fn p1_at(digest: &str) -> std::collections::BTreeMap<String, String> {
    [("p1".to_string(), digest.to_string())].into()
}

fn request(id: &str) -> WriterMessage {
    WriterMessage::request(Box::new(UsageRecord {
        request_id: id.to_string(),
        ..UsageRecord::default()
    }))
}

fn reading() -> WriterMessage {
    WriterMessage::account_readings(vec![AccountReadingRow {
        ts_ms: 1,
        account: "acct".to_string(),
        source: AccountReadingSource::Poll,
        window: None,
    }])
}

const STAMP: EventStamp = EventStamp {
    generation: 1,
    incarnation: 1,
};

fn best_effort_event() -> WriterMessage {
    WriterMessage::capability_event(event("broken"), STAMP)
}

fn acknowledged_event() -> WriterMessage {
    let (ack, _) = tokio::sync::oneshot::channel();
    WriterMessage::acknowledged_capability_event(
        crate::capability_ack::AcknowledgedCapabilityEvent {
            event: event("broken"),
            stamp: STAMP,
            ack,
        },
    )
}

fn batch() -> WriterMessage {
    let (ack, _) = tokio::sync::oneshot::channel();
    WriterMessage::capability_batch(crate::capability_batch::CapabilityBatch {
        events: vec![event("cleared")],
        ack,
        generation: 1,
        incarnation: 1,
    })
}

/// A writer not yet running, over a fresh database, with its queue.
struct Parts {
    dir: TempDir,
    state: WriterState,
    handle: UsageHandle,
    receiver: mpsc::Receiver<WriterMessage>,
    counters: Arc<UsageCounters>,
}

impl Parts {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let counters = Arc::new(UsageCounters::default());
        let state = WriterState::over(crate::db::open(dir.path().join("usage.db")), &counters);
        let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
        let handle = UsageHandle::new(sender, Arc::clone(&counters));
        Self {
            dir,
            state,
            handle,
            receiver,
            counters,
        }
    }

    /// Refuse the first `refused` attempts to store an address record, and
    /// count every attempt.
    fn refuse_records(&mut self, refused: usize) -> Arc<AtomicUsize> {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&attempts);
        let conn = self.state.conn.as_mut().expect("connection");
        conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Insert { table_name: "meta" }
                if seen.fetch_add(1, Ordering::Relaxed) < refused =>
            {
                Authorization::Deny
            }
            _ => Authorization::Allow,
        }))
        .expect("authorizer");
        attempts
    }

    /// Queue `messages`, then hand over an address change with its wake-up,
    /// and run the writer to its stop.
    fn run(mut self, messages: Vec<WriterMessage>) -> Arc<UsageCounters> {
        for message in messages {
            assert!(self.handle.sender().try_send(message).is_ok());
        }
        self.handle.begin_addresses(p1_at("b"), 0);
        drop(self.handle);
        drain(&mut self.state, None, &mut self.receiver, &self.counters);
        self.counters
    }
}

#[test]
fn a_message_makes_one_attempt_and_one_error_while_the_record_fails() {
    let cases: [(&str, Vec<WriterMessage>); 6] = [
        ("the wake-up alone", vec![]),
        ("a request", vec![request("r")]),
        ("a best-effort event", vec![best_effort_event()]),
        ("an acknowledged event", vec![acknowledged_event()]),
        ("a batch", vec![batch()]),
        ("an account reading", vec![reading()]),
    ];
    for (name, messages) in cases {
        // Arrange
        let mut parts = Parts::new();
        let attempts = parts.refuse_records(usize::MAX);
        // The wake-up is a message too, and the stop makes the last attempt.
        let want = messages.len() + 2;

        // Act
        let counters = parts.run(messages);

        // Assert
        assert_eq!(attempts.load(Ordering::Relaxed), want, "{name}");
        assert_eq!(counters.write_errors(), want as u64, "{name}");
    }
}

#[test]
#[traced_test]
fn the_writer_reports_one_recovery_and_only_once_the_record_is_stored() {
    // Arrange: rows that land while the record fails, and an event after it.
    let mut parts = Parts::new();
    let attempts = parts.refuse_records(4);
    let messages = vec![
        request("r1"),
        reading(),
        best_effort_event(),
        request("r2"),
        best_effort_event(),
        request("r3"),
    ];

    // Act
    let counters = parts.run(messages);

    // Assert
    assert_eq!(attempts.load(Ordering::Relaxed), 5);
    assert_eq!(counters.write_errors(), 4);
    assert_eq!(counters.persisted(), 3);
    assert_eq!(counters.account_readings_persisted(), 1);
    assert_eq!(counters.capability_events_persisted(), 1);
    logs_assert(|lines: &[&str]| {
        let edges: Vec<_> = lines
            .iter()
            .filter(|l| l.contains("usage writer"))
            .collect();
        match edges.as_slice() {
            [down, up] if down.contains("degraded") && up.contains("recovered") => Ok(()),
            other => Err(format!("want one edge each way, got {other:?}")),
        }
    });
}

fn capability_rows(path: &Path) -> i64 {
    Connection::open(path)
        .expect("open")
        .query_row("SELECT COUNT(*) FROM capability_events", [], |r| r.get(0))
        .expect("count")
}

/// The change arrives while the writer, with a row in hand, stores an earlier
/// one: the row is late all the same.
#[test]
fn a_change_arriving_while_the_writer_stores_another_still_drops_the_late_row() {
    for batched in [false, true] {
        // Arrange: the row is queued before the first change, so its message
        // stores that change. The writer stops inside that store.
        let Parts {
            dir,
            mut state,
            handle,
            mut receiver,
            counters,
        } = Parts::new();
        let late = event("cleared");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let is_superseded: Box<dyn FnOnce() -> bool> = if batched {
            let receipt = handle
                .admit_capability_batch_at(vec![late], 1, 5)
                .expect("the queue has room");
            Box::new(move || runtime.block_on(receipt.await_outcome()) == BatchCommit::Superseded)
        } else {
            let receipt = handle
                .admit_acknowledged_capability_event(late, 1, 5)
                .expect("the queue has room");
            Box::new(move || {
                runtime.block_on(receipt.await_outcome())
                    == CapabilityEventWrite::SupersededByAddressChange
            })
        };
        handle.confirm_addresses(p1_at("a"));
        let (storing, is_storing) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let mut is_first = true;
        let conn = state.conn.as_mut().expect("connection");
        conn.update_hook(Some(move |_, _: &str, table: &str, _| {
            if table == "meta" && std::mem::take(&mut is_first) {
                storing.send(()).expect("signal");
                released.recv().expect("release");
            }
        }))
        .expect("hook");
        let writer = std::thread::spawn(move || drain(&mut state, None, &mut receiver, &counters));

        // Act
        is_storing
            .recv_timeout(Duration::from_secs(20))
            .expect("the writer stores the first change");
        handle.begin_addresses(p1_at("b"), 5);
        release.send(()).expect("the writer waits");
        let superseded = is_superseded();
        drop(handle);
        writer.join().expect("writer");

        // Assert
        let path = dir.path().join("usage.db");
        assert!(superseded, "batched: {batched}");
        assert_eq!(capability_rows(&path), 0, "batched: {batched}");
        let conn = Connection::open(&path).expect("open");
        let records = read_address_records(&conn).expect("records");
        assert!(records["p1"].admits("b", 1), "batched: {batched}");
    }
}
