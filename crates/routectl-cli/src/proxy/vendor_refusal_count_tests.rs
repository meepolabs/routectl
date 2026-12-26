//! How often a vendor refusal is logged and what its line counts, on a held
//! clock.

use routectl_testkit::{CapturedEvent, capture_events};

use super::*;

const HOUR: Duration = Duration::from_hours(1);
const DAY: Duration = Duration::from_hours(24);
const ALMOST_A_DAY: Duration = Duration::from_millis(24 * 60 * 60 * 1000 - 1);
const WEEK: Duration = Duration::from_hours(7 * 24);

/// The counter with a clock that stands where each refusal puts it.
struct Held {
    refusals: VendorRefusals,
    start: Instant,
}

impl Held {
    fn new() -> Self {
        Self {
            refusals: VendorRefusals::default(),
            start: Instant::now(),
        }
    }

    /// Refuse one request `after` the start; the lines it logged.
    fn refuse(
        &self,
        after: Duration,
        method: &Method,
        class: PathClass,
        status: u16,
    ) -> Vec<CapturedEvent> {
        self.refuse_url(after, method, "https://h.example/a", class, status)
    }

    fn refuse_url(
        &self,
        after: Duration,
        method: &Method,
        url: &str,
        class: PathClass,
        status: u16,
    ) -> Vec<CapturedEvent> {
        let status = StatusCode::from_u16(status).unwrap();
        capture_events(|| {
            self.refusals
                .record_at(method, url, class, status, || self.start + after);
        })
    }

    /// [`Self::refuse`] for one usual kind; the count its line gives, if any.
    fn poll(&self, after: Duration) -> Option<u64> {
        count(&self.refuse(after, &Method::GET, PathClass::ControlPlane, 404))
    }
}

/// The count on the one refusal line in `events`, or `None` without a line.
fn count(events: &[CapturedEvent]) -> Option<u64> {
    assert!(events.len() <= 1, "{events:#?}");
    events.first().map(|line| {
        line.field("refused_since_last_line")
            .unwrap_or_else(|| panic!("not a refusal line: {line:?}"))
            .parse()
            .expect("a number")
    })
}

#[test]
fn the_first_refusal_is_logged_and_counts_itself() {
    let events = Held::new().refuse(Duration::ZERO, &Method::GET, PathClass::ControlPlane, 404);

    assert_eq!(events.len(), 1, "{events:#?}");
    assert_eq!(events[0].level, tracing::Level::WARN);
    assert_eq!(events[0].target, "routectl_cli::proxy::metrics");
    assert_eq!(
        events[0].message,
        "the vendor refused a request the proxy passed on (the count includes this one and any \
         since the last line for this method, path class and status)"
    );
    let fields: Vec<(&str, &str)> = events[0]
        .fields
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        fields,
        [
            ("method", "GET"),
            ("url", "https://h.example/a"),
            ("path_class", "control_plane"),
            ("status", "404"),
            ("refused_since_last_line", "1"),
        ]
    );
}

#[test]
fn a_refusal_that_goes_on_is_logged_once_a_day_with_those_since_the_last_line() {
    // Arrange: one refusal an hour, for two days and an hour.
    let held = Held::new();

    // Act
    let lines: Vec<(u32, u64)> = (0..=49)
        .filter_map(|hour| held.poll(HOUR * hour).map(|count| (hour, count)))
        .collect();

    // Assert: each later line counts its own refusal and the 23 silent ones.
    assert_eq!(lines, [(0, 1), (24, 24), (48, 24)]);
}

#[test]
fn a_line_shows_the_refusal_that_triggers_it_and_paths_share_one_count() {
    let held = Held::new();
    let refuse = |after, path: &str| {
        let url = format!("https://h.example/{path}");
        held.refuse_url(after, &Method::GET, &url, PathClass::Unknown, 404)
    };

    let first = refuse(Duration::ZERO, "one");
    let silent = [refuse(HOUR, "two"), refuse(HOUR, "three")].concat();
    let later = refuse(DAY, "four");

    assert_eq!(first[0].field("url"), Some("https://h.example/one"));
    assert!(silent.is_empty(), "{silent:#?}");
    assert_eq!(count(&later), Some(3));
    assert_eq!(later[0].field("url"), Some("https://h.example/four"));
}

#[test]
fn a_day_is_a_full_24_hours_after_the_last_line() {
    let held = Held::new();

    assert_eq!(held.poll(Duration::ZERO), Some(1));
    assert_eq!(held.poll(ALMOST_A_DAY), None);
    assert_eq!(held.poll(DAY), Some(2));
}

#[test]
fn a_refusal_that_comes_back_after_a_week_is_logged_with_the_unreported_ones() {
    let held = Held::new();
    assert_eq!(held.poll(Duration::ZERO), Some(1));
    assert_eq!(held.poll(HOUR), None);
    assert_eq!(held.poll(HOUR * 2), None);

    assert_eq!(held.poll(WEEK), Some(3));

    assert_eq!(
        held.poll(WEEK + HOUR),
        None,
        "a new day starts at that line"
    );
    assert_eq!(held.poll(WEEK + DAY), Some(2));
}

#[test]
fn kinds_that_differ_in_one_part_do_not_share_a_count() {
    // Arrange: three silent refusals of one kind.
    let kind = (Method::GET, PathClass::ControlPlane, 404);
    let others = [
        ("method", (Method::POST, PathClass::ControlPlane, 404)),
        ("path class", (Method::GET, PathClass::Unknown, 404)),
        ("status", (Method::GET, PathClass::ControlPlane, 403)),
    ];
    for (part, other) in others {
        let held = Held::new();
        let refuse = |after, (method, class, status): &(Method, PathClass, u16)| {
            count(&held.refuse(after, method, *class, *status))
        };
        for hour in 0..4 {
            refuse(HOUR * hour, &kind);
        }

        // Act / Assert
        assert_eq!(refuse(HOUR * 4, &other), Some(1), "{part}");
        assert_eq!(refuse(DAY, &kind), Some(4), "{part}");
        assert_eq!(refuse(HOUR * 5 + DAY, &other), Some(1), "{part}");
    }
}

#[test]
fn concurrent_refusals_get_one_line_and_none_goes_uncounted() {
    // Many rounds on a fresh store: only the first refusals of a kind can race
    // to store it, so one round would seldom show it.
    const ROUNDS: usize = 300;
    const THREADS: usize = 8;
    const EACH: usize = 4;
    const ALL: u64 = (THREADS * EACH) as u64;
    let stores: Vec<Held> = (0..ROUNDS).map(|_| Held::new()).collect();
    let kind = ("GET", PathClass::ControlPlane, StatusCode::NOT_FOUND);
    let barrier = std::sync::Barrier::new(THREADS);
    let refuse = |held: &Held, after: Duration| -> Vec<u64> {
        barrier.wait();
        (0..EACH)
            .filter_map(|_| match held.refusals.count(kind, || held.start + after) {
                RefusalLine::Due(count) => Some(count),
                RefusalLine::Silent => None,
                RefusalLine::StoreFull => panic!("the store has room"),
            })
            .collect()
    };

    // Act: every thread refuses at once, on the first day and on the next.
    let lines: Vec<Vec<[Vec<u64>; 2]>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                scope.spawn(|| {
                    stores
                        .iter()
                        .map(|held| [refuse(held, Duration::ZERO), refuse(held, DAY)])
                        .collect()
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    });

    // Assert: one line per burst, and its other refusals are on the next line.
    for (round, held) in stores.iter().enumerate() {
        let of_day = |day: usize| -> Vec<u64> {
            lines
                .iter()
                .flat_map(|thread| thread[round][day].clone())
                .collect()
        };
        assert_eq!(of_day(0), [1], "round {round}");
        assert_eq!(of_day(1), [ALL], "round {round}");
        assert_eq!(held.poll(DAY * 2), Some(ALL), "round {round}");
    }
}

#[test]
fn a_full_store_says_so_once_and_goes_on_counting_the_kinds_it_holds() {
    // Arrange
    let held = Held::new();
    let kinds: Vec<(Method, PathClass, u16)> = [Method::GET, Method::POST, Method::PUT]
        .into_iter()
        .flat_map(|method| {
            [PathClass::ControlPlane, PathClass::Unknown]
                .into_iter()
                .flat_map(move |class| {
                    let method = method.clone();
                    (400..600).map(move |status| (method.clone(), class, status))
                })
        })
        .collect();
    let (stored, refused_entry) = kinds.split_at(MAX_REFUSAL_KINDS);
    let refuse = |after, (method, class, status): &(Method, PathClass, u16)| {
        held.refuse(after, method, *class, *status)
    };
    for kind in stored {
        assert_eq!(count(&refuse(Duration::ZERO, kind)), Some(1), "{kind:?}");
    }

    // Act
    let past: Vec<CapturedEvent> = refused_entry[..3]
        .iter()
        .flat_map(|kind| refuse(HOUR, kind))
        .collect();
    let silent = refuse(HOUR, &stored[0]);
    let later = refuse(DAY, &stored[0]);

    // Assert
    assert_eq!(past.len(), 1, "{past:#?}");
    assert_eq!(past[0].level, tracing::Level::WARN);
    assert_eq!(
        past[0].message,
        "the proxy's store of vendor refusals is full: a new combination of method, path class \
         and status is not logged, the stored ones still are"
    );
    assert_eq!(past[0].fields, [("cap".to_string(), "1024".to_string())]);
    assert!(silent.is_empty(), "{silent:#?}");
    assert_eq!(count(&later), Some(2));
}

#[test]
fn a_method_gives_only_a_fixed_name() {
    let long = "M".repeat(8_000);
    let rows = [
        ("GET", "GET"),
        ("HEAD", "HEAD"),
        ("POST", "POST"),
        ("PUT", "PUT"),
        ("PATCH", "PATCH"),
        ("DELETE", "DELETE"),
        ("OPTIONS", "OPTIONS"),
        ("get", "other"),
        ("CONNECT", "other"),
        ("TRACE", "other"),
        ("GETID-7f3a", "other"),
        ("ID-7f3a", "other"),
        (long.as_str(), "other"),
    ];
    for (sent, logged) in rows {
        let method = Method::from_bytes(sent.as_bytes()).unwrap();

        let events = Held::new().refuse(Duration::ZERO, &method, PathClass::Unknown, 500);

        let shown: String = sent.chars().take(20).collect();
        assert_eq!(events[0].field("method"), Some(logged), "{shown}");
    }
}
