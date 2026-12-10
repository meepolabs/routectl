//! The store's log lines name the seat key escaped, so a credential label
//! carrying control bytes cannot forge or recolor a log line.

use super::*;

use crate::quota::key::seat_key_for_served_identity;
use crate::quota::meter::Correction;
use crate::quota::reading::WindowKey;

/// One line-emitting call: its event name and how to make the store emit it.
type LogRow<'a> = (&'static str, Box<dyn Fn(&QuotaStore) + 'a>);

const RAW_KEY: &str = "anthropic#a\u{1b}[31m\nforged=1";

/// The `seat` field of the one `event` line `act` emits.
fn logged_seat(event: &str, act: impl FnOnce()) -> String {
    let events = routectl_testkit::capture_events(act);
    let lines: Vec<_> = events
        .iter()
        .filter(|e| e.field("event") == Some(event))
        .collect();
    let [line] = lines.as_slice() else {
        panic!("one {event} line: {events:?}");
    };
    line.field("seat").expect("a seat field").to_string()
}

#[test]
fn each_seat_naming_line_escapes_control_bytes_in_the_key() {
    let key = seat_key_for_served_identity(RAW_KEY);
    let correction = Correction {
        key: WindowKey::new(18_000, None).expect("a curated length"),
        old_used: 0.9,
        new_used: 0.3,
    };
    let rows: [LogRow<'_>; 2] = [
        (
            "quota_correction_confirmed",
            Box::new(|store| store.record_correction(&key, &correction)),
        ),
        (
            "quota_observation_rejected",
            Box::new(|store| store.record_rejection(&key, RejectionReason::Contradictory)),
        ),
    ];
    for (event, act) in rows {
        let store = QuotaStore::default();

        let seat = logged_seat(event, || act(&store));

        assert_eq!(
            seat,
            routectl_core::sanitize_for_log(RAW_KEY),
            "row: {event}"
        );
        assert!(!seat.contains(['\u{1b}', '\n']), "row: {event}: {seat:?}");
    }
}

const SKIPPED: &str = "usage_body_member_skipped";
const SKIPPED_FULL: &str = "usage_body_member_skipped_log_full";

/// One skipped Anthropic member per name, each an empty object.
fn skipped_named(names: &[String]) -> Vec<SkippedMember> {
    let object = serde_json::Map::new();
    names
        .iter()
        .map(|name| SkippedMember::of("anthropic", name, &object))
        .collect()
}

fn events_named<'a>(
    events: &'a [routectl_testkit::CapturedEvent],
    event: &str,
) -> Vec<&'a routectl_testkit::CapturedEvent> {
    events
        .iter()
        .filter(|e| e.field("event") == Some(event))
        .collect()
}

#[test]
fn the_skipped_member_log_stops_at_its_cap_and_says_so_once() {
    let store = QuotaStore::default();
    let names: Vec<String> = (0..MAX_LOGGED_SKIPPED_NAMES + 2)
        .map(|i| format!("seven_day_s{i:02}"))
        .collect();
    let (within_cap, past_cap) = names.split_at(MAX_LOGGED_SKIPPED_NAMES);

    let filling = routectl_testkit::capture_events(|| {
        store.record_skipped_members(&skipped_named(within_cap));
    });
    let first_past = routectl_testkit::capture_events(|| {
        store.record_skipped_members(&skipped_named(&past_cap[..1]));
    });
    let second_past = routectl_testkit::capture_events(|| {
        store.record_skipped_members(&skipped_named(&past_cap[1..]));
        store.record_skipped_members(&skipped_named(&past_cap[..1]));
    });

    let logged: Vec<&str> = events_named(&filling, SKIPPED)
        .iter()
        .filter_map(|e| e.field("member"))
        .collect();
    assert_eq!(
        logged,
        within_cap.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert!(
        events_named(&filling, SKIPPED_FULL).is_empty(),
        "{filling:?}"
    );
    let [full] = first_past.as_slice() else {
        panic!("one line for the first key past the cap: {first_past:?}");
    };
    assert_eq!(full.field("event"), Some(SKIPPED_FULL));
    assert_eq!(
        full.field("cap"),
        Some(MAX_LOGGED_SKIPPED_NAMES.to_string().as_str())
    );
    assert!(
        second_past.is_empty(),
        "later keys stay silent: {second_past:?}"
    );
}

#[test]
fn racing_skips_of_one_member_on_one_store_write_one_line() {
    const THREADS: usize = 16;
    const ROUNDS: usize = 200;
    let skipped = skipped_named(&["seven_day_racing".to_owned()]);
    for round in 0..ROUNDS {
        let store = QuotaStore::default();
        let barrier = std::sync::Barrier::new(THREADS);

        let lines: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        let events = routectl_testkit::capture_events(|| {
                            barrier.wait();
                            store.record_skipped_members(&skipped);
                        });
                        events_named(&events, SKIPPED).len()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("a skipping thread"))
                .sum()
        });

        assert_eq!(lines, 1, "round {round}");
    }
}
