//! The recorder on its own: what it hands to the writer's queue, what it
//! holds back, and what the ledger holds after both rules.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::task::{Context, Wake, Waker};
use std::time::Duration;

use routectl_usage::test_support::{drain_writer, start_writer};
use routectl_usage::{CHANNEL_CAPACITY, UsageCounters, WriterMessage};
use tokio::sync::mpsc;

use super::*;

const ACCOUNT: &str = "anthropic#a";
const FIVE_HOURS: u64 = 18_000;
const WEEK: u64 = 604_800;
const SLOT_MS: u64 = 300_000;
/// The start of a slot.
const START: u64 = 1_800_000_000_000;
const RESET: u64 = START + 14_400_000;

fn at(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

fn window(length_secs: u64, used: f64, reset_ms: Option<u64>) -> ReadingWindow {
    ReadingWindow {
        length_secs,
        class: if length_secs <= 86_400 {
            LengthClass::Short
        } else {
            LengthClass::Long
        },
        scope: None,
        used,
        reset: reset_ms.map(at),
        started: if reset_ms.is_some() {
            Started::Unknown
        } else {
            Started::No
        },
    }
}

fn reading(ts_ms: u64, windows: Vec<ReadingWindow>) -> AcceptedReading {
    AcceptedReading {
        observed_at: at(ts_ms),
        source: ReadingSource::Response,
        windows,
    }
}

fn five_hour(ts_ms: u64, used: f64, reset_ms: u64) -> AcceptedReading {
    reading(ts_ms, vec![window(FIVE_HOURS, used, Some(reset_ms))])
}

/// A recorder over a queue the test owns and nothing drains.
struct Rig {
    recorder: UsageReadingRecorder,
    counters: Arc<UsageCounters>,
    queue: mpsc::Receiver<WriterMessage>,
}

fn rig(capacity: usize) -> Rig {
    let (tx, queue) = mpsc::channel(capacity);
    let counters = Arc::new(UsageCounters::default());
    let usage = routectl_usage::handle_over_channel_with(tx, Arc::clone(&counters));
    Rig {
        recorder: UsageReadingRecorder::new(usage),
        counters,
        queue,
    }
}

impl Rig {
    fn sent(&self) -> u64 {
        self.counters.account_readings_enqueued()
    }
}

/// `(ts_ms, used)` of the five-hour rows, oldest first.
fn stored(path: &Path) -> Vec<(u64, f64)> {
    let conn = rusqlite::Connection::open(path).expect("raw open");
    let mut stmt = conn
        .prepare(
            "SELECT ts_ms, used FROM account_readings WHERE window_secs = 18000 ORDER BY ts_ms",
        )
        .expect("prepare");
    stmt.query_map([], |r| {
        let ts_ms: i64 = r.get(0)?;
        Ok((ts_ms.unsigned_abs(), r.get(1)?))
    })
    .expect("query")
    .collect::<Result<_, _>>()
    .expect("rows")
}

#[test]
fn rows_carry_the_source_every_window_column_and_a_no_windows_row() {
    // Arrange
    let observed_at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_800_000_000_123);
    let reset = SystemTime::UNIX_EPOCH + Duration::from_hours(500_001);
    let accepted = AcceptedReading {
        observed_at,
        source: ReadingSource::Response,
        windows: vec![
            ReadingWindow {
                length_secs: 18_000,
                class: LengthClass::Short,
                scope: None,
                used: 0.25,
                reset: Some(reset),
                started: Started::Yes,
            },
            ReadingWindow {
                length_secs: 604_800,
                class: LengthClass::Long,
                scope: Some("opus".into()),
                used: 0.0,
                reset: None,
                started: Started::No,
            },
        ],
    };
    let none = AcceptedReading {
        observed_at,
        source: ReadingSource::Poll,
        windows: Vec::new(),
    };

    // Act
    let windows = rows(ACCOUNT, &accepted);
    let empty = rows(ACCOUNT, &none);

    // Assert
    let summary: Vec<_> = windows
        .iter()
        .map(|row| {
            let window = row.window.as_ref().expect("a window row");
            (
                row.ts_ms,
                row.account.as_str(),
                row.source,
                window.window_secs,
                window.scope.as_deref(),
                window.length_class,
                window.used,
                window.reset_ms,
                window.started,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                1_800_000_000_123,
                ACCOUNT,
                AccountReadingSource::Response,
                18_000,
                None,
                WindowLengthClass::Short,
                0.25,
                Some(1_800_003_600_000),
                WindowStarted::Yes,
            ),
            (
                1_800_000_000_123,
                ACCOUNT,
                AccountReadingSource::Response,
                604_800,
                Some("opus"),
                WindowLengthClass::Long,
                0.0,
                None,
                WindowStarted::No,
            ),
        ]
    );
    let [row] = empty.as_slice() else {
        panic!("one no_windows row, got {empty:?}");
    };
    assert_eq!(row.window, None);
    assert_eq!(row.source, AccountReadingSource::Poll);
    assert_eq!(row.ts_ms, 1_800_000_000_123);
}

#[test]
fn a_reading_is_sent_only_when_it_can_change_what_was_sent_before() {
    let first = five_hour(START, 0.5, RESET);
    let rows = [
        ("the same again", five_hour(START + 1, 0.5, RESET), 0),
        ("lower", five_hour(START + 1, 0.4, RESET), 0),
        (
            "reset within tolerance",
            five_hour(START + 1, 0.5, RESET + SLOT_MS),
            0,
        ),
        ("higher", five_hour(START + 1, 0.51, RESET), 1),
        (
            "another reset",
            five_hour(START + 1, 0.0, RESET + SLOT_MS + 1),
            1,
        ),
        (
            "last of the slot",
            five_hour(START + SLOT_MS - 1, 0.5, RESET),
            0,
        ),
        ("the next slot", five_hour(START + SLOT_MS, 0.5, RESET), 1),
        (
            "another length",
            reading(START + 1, vec![window(WEEK, 0.1, Some(RESET))]),
            1,
        ),
        (
            "another scope",
            reading(
                START + 1,
                vec![ReadingWindow {
                    scope: Some("opus".into()),
                    ..window(FIVE_HOURS, 0.1, Some(RESET))
                }],
            ),
            1,
        ),
        ("no windows", reading(START + 1, Vec::new()), 1),
    ];
    for (name, second, expected) in rows {
        // Arrange
        let rig = rig(8);
        rig.recorder.record(ACCOUNT, &first);
        assert_eq!(rig.sent(), 1, "{name}: premise");

        // Act
        rig.recorder.record(ACCOUNT, &second);

        // Assert
        assert_eq!(rig.sent() - 1, expected, "{name}");
        rig.recorder.record("anthropic#b", &first);
        assert_eq!(rig.sent() - 1, expected + 1, "{name}: another account");
    }
}

#[test]
fn a_known_reset_after_an_unknown_one_is_sent() {
    let rig = rig(8);
    rig.recorder.record(
        ACCOUNT,
        &reading(START, vec![window(FIVE_HOURS, 0.0, None)]),
    );

    rig.recorder
        .record(ACCOUNT, &five_hour(START + 1, 0.0, RESET));

    assert_eq!(rig.sent(), 2);
}

#[test]
fn a_reading_a_full_queue_refused_is_sent_again_with_the_next_one() {
    // Arrange: a queue of one, already full.
    let mut rig = rig(1);
    rig.recorder.record("filler", &five_hour(START, 0.1, RESET));

    // Act: refused without waiting, then offered again unchanged.
    rig.recorder.record(ACCOUNT, &five_hour(START, 0.5, RESET));
    let refused = (rig.sent(), rig.counters.account_readings_dropped_full());
    rig.queue.try_recv().expect("the filler");
    rig.recorder
        .record(ACCOUNT, &five_hour(START + 1, 0.5, RESET));

    // Assert
    assert_eq!(refused, (1, 1));
    assert_eq!(rig.sent(), 2);
}

#[test]
fn a_forgotten_accounts_first_reading_is_sent_whatever_was_sent_before() {
    // Arrange
    let rig = rig(8);
    for account in [ACCOUNT, "anthropic#b"] {
        rig.recorder.record(account, &five_hour(START, 0.5, RESET));
    }

    // Act
    rig.recorder.forget(ACCOUNT);
    for account in [ACCOUNT, "anthropic#b"] {
        rig.recorder
            .record(account, &five_hour(START + 1, 0.2, RESET));
    }

    // Assert: only the forgotten account's lower reading went out.
    assert_eq!(rig.sent(), 3);
}

#[test]
fn a_busy_account_has_a_row_with_the_peak_of_every_slot_it_was_active_in() {
    // Arrange: three hours of response readings every ten seconds.
    const STEP_MS: u64 = 10_000;
    const SLOTS: u64 = 36;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.db");
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    let recorder = UsageReadingRecorder::new(handle);
    let used = |step: u64| (step / 7) as f64 / 1_000.0;

    // Act
    for step in 0..SLOTS * SLOT_MS / STEP_MS {
        recorder.record(
            ACCOUNT,
            &five_hour(START + step * STEP_MS, used(step), RESET),
        );
    }
    drop(recorder);
    drain_writer(writer);

    // Assert
    let per_slot = SLOT_MS / STEP_MS;
    let peaks: Vec<f64> = stored(&path).into_iter().map(|(_, used)| used).collect();
    let expected: Vec<f64> = (1..=SLOTS).map(|slot| used(slot * per_slot - 1)).collect();
    assert_eq!(peaks, expected);
}

#[test]
fn readings_recorded_from_many_threads_at_once_leave_the_highest() {
    // Arrange
    const THREADS: u64 = 32;
    const EACH: u64 = 50;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.db");
    let (handle, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    let recorder = UsageReadingRecorder::new(handle);
    let start = std::sync::Barrier::new(THREADS as usize);

    // Act
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            let (recorder, start) = (&recorder, &start);
            scope.spawn(move || {
                start.wait();
                for i in 0..EACH {
                    let n = i * THREADS + thread;
                    recorder.record(ACCOUNT, &five_hour(START + n, n as f64 / 10_000.0, RESET));
                }
            });
        }
    });
    drop(recorder);
    drain_writer(writer);

    // Assert
    let top = THREADS * EACH - 1;
    assert_eq!(stored(&path), [(START + top, top as f64 / 10_000.0)]);
}

/// Woken by the first send, on the sending thread and before that send
/// returns: lets the other threads go while the sender is still inside it.
struct MidSend {
    recorder: Arc<UsageReadingRecorder>,
    others: Barrier,
    finished: AtomicUsize,
}

impl MidSend {
    const OTHERS: usize = 31;
}

impl Wake for MidSend {
    fn wake(self: Arc<Self>) {
        // The others have not started, so only the sender can hold the lock.
        // If it does, they wait for it, and waiting for them would never end.
        let sender_holds_lock = self.recorder.sent.is_locked();
        self.others.wait();
        while !sender_holds_lock && self.finished.load(Ordering::Acquire) < Self::OTHERS {
            std::thread::yield_now();
        }
    }
}

#[test]
fn identical_readings_reported_at_once_are_queued_once() {
    // Arrange: a queue with room for every thread's message, never drained.
    let Rig {
        recorder,
        counters,
        mut queue,
    } = rig(MidSend::OTHERS + 2);
    let recorder = Arc::new(recorder);
    let mid_send = Arc::new(MidSend {
        recorder: Arc::clone(&recorder),
        others: Barrier::new(MidSend::OTHERS + 1),
        finished: AtomicUsize::new(0),
    });
    let waker = Waker::from(Arc::clone(&mid_send));
    assert!(
        queue
            .poll_recv(&mut Context::from_waker(&waker))
            .is_pending(),
        "premise: the queue starts empty"
    );

    // Act
    std::thread::scope(|scope| {
        for _ in 0..MidSend::OTHERS {
            scope.spawn(|| {
                mid_send.others.wait();
                recorder.record(ACCOUNT, &five_hour(START, 0.5, RESET));
                mid_send.finished.fetch_add(1, Ordering::Release);
            });
        }
        recorder.record(ACCOUNT, &five_hour(START, 0.5, RESET));
    });
    let identical = counters.account_readings_enqueued();
    recorder.record(ACCOUNT, &five_hour(START + 1, 0.6, RESET));

    // Assert
    assert_eq!(mid_send.finished.load(Ordering::Acquire), MidSend::OTHERS);
    assert_eq!(identical, 1);
    assert_eq!(counters.account_readings_enqueued(), 2, "a higher reading");
}

/// What the production log sink was handed, and whether the recorder's lock
/// was held at that moment.
#[derive(Clone, Default)]
struct LockProbe(Arc<Mutex<Vec<(bool, String)>>>);

struct ProbeLine {
    lines: LockProbe,
    is_locked: bool,
}

impl std::io::Write for ProbeLine {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let line = String::from_utf8_lossy(bytes).trim().to_owned();
        self.lines.0.lock().push((self.is_locked, line));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_refused_reading_is_logged_with_the_recorders_lock_free() {
    // Arrange: a full queue, and a log sink that looks at the lock.
    const REFUSED: u64 = 1_024;
    let Rig {
        recorder, queue, ..
    } = rig(1);
    let recorder = Arc::new(recorder);
    recorder.record("filler", &five_hour(START, 0.1, RESET));
    let lines = LockProbe::default();
    let sink = (lines.clone(), Arc::clone(&recorder));
    let subscriber = crate::log_sink::subscriber(
        tracing_subscriber::EnvFilter::new("info"),
        move || ProbeLine {
            lines: sink.0.clone(),
            is_locked: sink.1.sent.is_locked(),
        },
        false,
        crate::log_sink::Clock::Off,
    );
    // A second live dispatch keeps callsite registration off the
    // single-dispatch shortcut, which can cache a sibling thread's "never".
    let _keepalive = tracing::Dispatch::new(tracing_subscriber::registry());

    // Act: refused by the full queue, then by the closed one.
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..REFUSED {
            recorder.record(ACCOUNT, &five_hour(START, 0.5, RESET));
        }
        drop(queue);
        recorder.record(ACCOUNT, &five_hour(START, 0.5, RESET));
    });

    // Assert
    let line = |state: &str, total: u64| {
        let text = format!(
            "WARN routectl_usage::handle: usage channel refused account reading history \
             -- dropping observation channel_state=\"{state}\" dropped_total={total}"
        );
        (false, text)
    };
    assert_eq!(
        *lines.0.lock(),
        [line("full", 1), line("full", REFUSED), line("closed", 1)]
    );
}

/// Times the request path's share of the history: one accepted two-window
/// reading that is skipped, and one that is sent to a queue with room.
///
/// `#[ignore]`d: the numbers need a release build on a quiet machine. The
/// command is in docs/DEVELOPMENT.md "Explicit runs".
#[test]
#[ignore = "times the request path's history work; see docs/DEVELOPMENT.md \"Explicit runs\""]
fn the_request_paths_share_of_the_history() {
    const BATCH: u64 = 1_000;
    const BATCHES: u64 = 500;
    let both = |ts_ms: u64, used: f64| {
        reading(
            ts_ms,
            vec![
                window(FIVE_HOURS, used, Some(RESET)),
                window(WEEK, used, Some(START + 86_400_000)),
            ],
        )
    };
    for (name, step) in [("skipped", 0.0), ("sent", 1e-7)] {
        let mut rig = rig(BATCH as usize + 1);
        rig.recorder.record(ACCOUNT, &both(START, 0.1));
        let mut per_call: Vec<u128> = (0..BATCHES)
            .map(|batch| {
                while rig.queue.try_recv().is_ok() {}
                let readings: Vec<AcceptedReading> = (0..BATCH)
                    .map(|i| {
                        both(
                            START + 1,
                            ((batch * BATCH + i + 1) as f64).mul_add(step, 0.1),
                        )
                    })
                    .collect();
                let started = std::time::Instant::now();
                for reading in &readings {
                    rig.recorder.record(ACCOUNT, reading);
                }
                started.elapsed().as_nanos() / u128::from(BATCH)
            })
            .collect();
        per_call.sort_unstable();
        let expected = if step == 0.0 { 0 } else { BATCH * BATCHES };
        assert_eq!(rig.sent() - 1, expected, "{name}: premise");
        println!(
            "{name}: p50 {} ns, p95 {} ns per reading",
            per_call[per_call.len() / 2],
            per_call[per_call.len() * 95 / 100]
        );
    }
}
