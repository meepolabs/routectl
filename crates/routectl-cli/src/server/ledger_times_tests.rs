//! What a start restores from ledger rows older than the machine's own start,
//! where `Instant` has no value for them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use routectl_core::capability::{RECHECK_REFUSED, SEARCH_BLOCKS};
use routectl_router::{
    CURRENT_VOCAB_VERSION, Config, FROZEN_CATALOG_VERSION, LearnedInput, ProviderEntry, Router,
    TEST_RECHECK_PATH,
};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, CapabilityEvent, insert_capability_event, open};

use super::capability_rebuild::{WarmOutcome, warm_capability_registry_from_ledger};
use super::held_clock::{HeldClock, with_held_clock};
use super::ledger_reader::epoch_ms_now;
use super::test_support::drain_usage_writer_strict;

const MS: i64 = 1;
const HOUR: i64 = 3_600_000;
const DECAY: i64 = 48 * HOUR;
/// How long the machine has been up.
const UPTIME: i64 = 10 * HOUR;
/// Longer than any row below is old, and since before the epoch.
const UP_ALL_ALONG: i64 = 1_000_000 * HOUR;

#[derive(Clone, Copy)]
enum Kind {
    Refused,
    /// A recheck of a refusal, refused again.
    Rechecked,
    /// A refusal only the free token count can lift.
    CountRefused,
    /// One inferred signal, which waits for a second.
    Inferred,
    Verified,
}

/// A row's age in milliseconds, and what it records.
type Row = (i64, Kind);

fn event(ts: i64, kind: Kind) -> CapabilityEvent {
    let is_verified = matches!(kind, Kind::Verified);
    CapabilityEvent {
        ts,
        lane_key: "p#claude-sonnet-4-5".to_string(),
        capability: match kind {
            Kind::CountRefused => format!("{}{}{TEST_RECHECK_PATH}", "fie", "ld:"),
            _ => "web_search".to_string(),
        },
        verdict: if is_verified { "verified" } else { "broken" }.to_string(),
        phase: if is_verified { "" } else { "f1" }.to_string(),
        source: "live".to_string(),
        tier: match kind {
            Kind::Verified => "",
            Kind::Inferred => "inferred",
            _ => "self-identifying",
        }
        .to_string(),
        evidence_class: match kind {
            Kind::Verified => Some(SEARCH_BLOCKS.to_string()),
            Kind::Rechecked => Some(RECHECK_REFUSED.to_string()),
            _ => None,
        },
        upstream_token: None,
        catalog_version: i64::from(FROZEN_CATALOG_VERSION),
        overlay_revision: 0,
        provider_kind: Some("anthropic-api".to_string()),
        vocab_version: Some(CURRENT_VOCAB_VERSION),
    }
}

/// The one entry a start leaves resident.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Restored {
    observations: u32,
    is_recheck_owned: bool,
    /// What the next request reads.
    reading: Option<LearnedInput>,
    /// Milliseconds until the deadline, negative once past.
    left: i64,
    /// Milliseconds since it was last seen.
    age: i64,
}

fn millis(from: Instant, to: Instant) -> i64 {
    let whole = |d: Duration| i64::try_from(d.as_millis()).expect("a small distance");
    whole(to.saturating_duration_since(from)) - whole(from.saturating_duration_since(to))
}

/// What a start on `rows` restores on a machine up for `uptime`, and the ages
/// of the rows after the newest boundary once it has. With `is_restated` the
/// start moves that boundary.
fn start(uptime: i64, rows: &[Row], is_restated: bool) -> (Option<Restored>, Vec<i64>) {
    let _clock = HeldClock::hold_with_uptime(Duration::from_millis(uptime.unsigned_abs()));
    let mut read = None;
    crate::test_child::current_thread(async {
        read = Some(start_held(rows, is_restated).await);
    });
    read.expect("the start ran")
}

async fn start_held(rows: &[Row], is_restated: bool) -> (Option<Restored>, Vec<i64>) {
    let dir = tempfile::tempdir().expect("scratch dir");
    let path = dir.path().join("usage.db");
    let now_ms = epoch_ms_now();
    let db = open(&path).expect("open ledger");
    let overlay = i64::from(is_restated);
    let boundary = CapabilityEvent::tombstone(now_ms, i64::from(FROZEN_CATALOG_VERSION), overlay);
    insert_capability_event(db.conn(), &boundary).expect("boundary");
    for &(age, kind) in rows {
        insert_capability_event(db.conn(), &event(now_ms - age, kind)).expect("event");
    }
    drop(db);
    let mut config = Config::default();
    config.providers.insert(
        "p".to_string(),
        ProviderEntry::anthropic_api("env://KEY".to_string()),
    );
    let router = Router::new(Arc::new(config)).with_synthetic_field_rows_for_tests();
    let (usage, writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);

    let report = std::thread::scope(|scope| {
        scope
            .spawn(|| warm_capability_registry_from_ledger(&path, &router, &usage))
            .join()
            .expect("warm thread")
    });

    let expected = if is_restated {
        WarmOutcome::Restated
    } else {
        WarmOutcome::Replayed
    };
    assert_eq!(report.outcome, expected, "premise: the start's path");
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let now = Instant::now();
    let entries = router.learned_capability_snapshot();
    assert!(entries.len() <= 1, "every case is about one capability");
    let restored = entries.first().map(|entry| Restored {
        observations: entry.observations,
        is_recheck_owned: entry.recheck_owned,
        reading: LearnedInput::from_entry(entry, now),
        left: millis(now, entry.expires_at),
        age: millis(entry.last_seen, now),
    });
    let db = open(&path).expect("reopen ledger");
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT ts FROM capability_events WHERE id > \
             (SELECT MAX(id) FROM capability_events WHERE verdict = 'tombstone') ORDER BY id",
        )
        .expect("prepare");
    let ages = stmt
        .query_map([], |row| Ok(now_ms - row.get::<_, i64>(0)?))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    (restored, ages)
}

fn in_held_child(test: &str, body: impl FnOnce()) {
    with_held_clock(module_path!(), test, &[], body);
}

#[test]
fn a_deadline_the_clock_can_hold_is_kept_across_the_machines_start() {
    in_held_child(
        "a_deadline_the_clock_can_hold_is_kept_across_the_machines_start",
        || {
            use Kind::{CountRefused, Rechecked, Refused};
            let cases: [(&str, &[Row]); 6] = [
                ("one refusal", &[(20 * HOUR, Refused)]),
                (
                    "both before",
                    &[(60 * HOUR, Refused), (12 * HOUR, Rechecked)],
                ),
                ("recheck after", &[(20 * HOUR, Refused), (HOUR, Rechecked)]),
                (
                    "later refusal appended first",
                    &[(12 * HOUR, Refused), (20 * HOUR, Rechecked)],
                ),
                ("expired at the start", &[(UPTIME + DECAY, Refused)]),
                (
                    "due a free count at the start",
                    &[(UPTIME + DECAY, CountRefused)],
                ),
            ];
            for (name, rows) in cases {
                for is_restated in [false, true] {
                    let case = format!("{name}, restated: {is_restated}");
                    let (got, ages) = start(UPTIME, rows, is_restated);
                    let (want, want_ages) = start(UP_ALL_ALONG, rows, is_restated);
                    let want = want.expect("a refusal stays resident");
                    let age = want.age.min(UPTIME);
                    assert_eq!(got, Some(Restored { age, ..want }), "{case}");
                    assert_eq!(ages, want_ages, "{case}: rows");
                }
            }
        },
    );
}

#[test]
fn a_restriction_that_expired_before_the_machines_start_is_due_a_recheck() {
    in_held_child(
        "a_restriction_that_expired_before_the_machines_start_is_due_a_recheck",
        || {
            use Kind::{Inferred, Rechecked, Refused};
            let cases: [(&str, &[Row]); 4] = [
                ("by a millisecond", &[(UPTIME + DECAY + MS, Refused)]),
                (
                    "refused again",
                    &[(900 * HOUR, Refused), (800 * HOUR, Rechecked)],
                ),
                (
                    "confirmed by a second signal",
                    &[(100 * HOUR, Inferred), (100 * HOUR - 1000, Inferred)],
                ),
                ("from before the epoch", &[(990_000 * HOUR, Refused)]),
            ];
            for (name, rows) in cases {
                for is_restated in [false, true] {
                    let case = format!("{name}, restated: {is_restated}");
                    let (got, ages) = start(UPTIME, rows, is_restated);
                    let (want, want_ages) = start(UP_ALL_ALONG, rows, is_restated);
                    let want = want.expect("a refusal stays resident");
                    assert!(
                        matches!(want.reading, Some(LearnedInput::Lapsed { .. })),
                        "{case}: premise"
                    );
                    let clamped = Restored {
                        left: -UPTIME,
                        age: UPTIME,
                        ..want
                    };
                    assert_eq!(got, Some(clamped), "{case}");
                    if rows[0].0 < 900_000 * HOUR {
                        assert_eq!(ages, want_ages, "{case}: rows");
                    }
                }
            }
        },
    );
}

/// Either would act, or be confirmed, for a while after the start as if its
/// time were the start's.
#[test]
fn an_expired_refusal_whose_wait_would_start_over_is_not_restored() {
    in_held_child(
        "an_expired_refusal_whose_wait_would_start_over_is_not_restored",
        || {
            let cases: [(&str, Row); 2] = [
                (
                    "lifted by a free count",
                    (UPTIME + DECAY + MS, Kind::CountRefused),
                ),
                ("one inferred signal", (UPTIME + MS, Kind::Inferred)),
            ];
            for (name, row) in cases {
                let (control, _) = start(UP_ALL_ALONG, &[row], false);
                let control = control.expect("the row restores an entry");
                assert_eq!(
                    control.is_recheck_owned,
                    matches!(row.1, Kind::CountRefused),
                    "{name}: premise"
                );
                for is_restated in [false, true] {
                    let (got, _) = start(UPTIME, &[row], is_restated);
                    assert_eq!(got, None, "{name}, restated: {is_restated}");
                }
            }
        },
    );
}

#[test]
fn a_verified_capability_from_before_the_machines_start_stays() {
    in_held_child(
        "a_verified_capability_from_before_the_machines_start_stays",
        || {
            let (got, _) = start(UPTIME, &[(500 * HOUR, Kind::Verified)], false);
            let got = got.expect("the verified entry is resident");
            assert_eq!((got.observations, got.age), (1, UPTIME));
            assert!(matches!(got.reading, Some(LearnedInput::Verified { .. })));
        },
    );
}
