//! When a pair's unread writes warn, and what the warning counts. Every time
//! is an offset from one instant, so no test waits.

use super::*;

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_mins(1);
const HOUR: Duration = Duration::from_hours(1);
const DAY: Duration = Duration::from_hours(24);
const TOKENS: u64 = 2_000;

/// One tracker and the instant its offsets count from.
struct Rig {
    writes: UnreadCacheWrites,
    start: Instant,
}

impl Rig {
    fn new() -> Self {
        Self {
            writes: UnreadCacheWrites::default(),
            start: Instant::now(),
        }
    }

    fn write_as(&self, provider: &str, model: &str, at: Duration) -> Option<UnreadRun> {
        self.writes
            .record_at(provider, model, TOKENS, || self.start + at)
    }

    /// `count` writes of one pair, `every` apart from `from` on: the 1-based
    /// position of each that warned, with what it reported.
    fn run(&self, count: u32, from: Duration, every: Duration) -> Vec<(u32, UnreadRun)> {
        (0..count)
            .filter_map(|n| {
                self.write_as("p", "m", from + every * n)
                    .map(|run| (n + 1, run))
            })
            .collect()
    }
}

const fn run_of(writes: u64, span: Duration) -> UnreadRun {
    UnreadRun {
        writes,
        tokens: writes * TOKENS,
        span,
    }
}

#[test]
fn only_twenty_writes_within_an_hour_warn() {
    // Arrange: (case, writes at the start, when one more follows, whether
    // that one warns).
    let rows = [
        ("a single write", 0, Duration::ZERO, false),
        ("nineteen at once", 18, Duration::ZERO, false),
        ("twenty at once", 19, Duration::ZERO, true),
        ("the twentieth an hour after the first", 19, HOUR, true),
        (
            "the twentieth a second later still",
            19,
            HOUR + SECOND,
            false,
        ),
    ];

    for (name, at_start, last, warns) in rows {
        let rig = Rig::new();
        assert_eq!(rig.run(at_start, Duration::ZERO, Duration::ZERO), []);

        // Act
        let run = rig.write_as("p", "m", last);

        // Assert
        assert_eq!(run, warns.then(|| run_of(20, last)), "{name}");
    }
}

#[test]
fn a_burst_after_sparse_writes_counts_from_the_first_of_them() {
    // Arrange: five writes two hours apart can never trip the hour rule.
    let rig = Rig::new();
    let sparse = rig.run(5, Duration::ZERO, HOUR * 2);

    // Act
    let burst = rig.run(20, HOUR * 10, SECOND);

    // Assert
    assert_eq!(sparse, []);
    assert_eq!(burst, [(20, run_of(25, HOUR * 10 + SECOND * 19))]);
}

#[test]
fn an_ongoing_pattern_warns_once_a_day_with_the_counts_since_the_last_warning() {
    // Arrange / Act: one write a minute for a little over two days.
    let warned = Rig::new().run(2_901, Duration::ZERO, MINUTE);

    // Assert: the 20th, then exactly a day after each warning. The later two
    // count the 1,440 writes since, whose first came a minute after it.
    let day = run_of(1_440, MINUTE * 1_439);
    assert_eq!(
        warned,
        [(20, run_of(20, MINUTE * 19)), (1_460, day), (2_900, day)]
    );
}

#[test]
fn a_day_after_a_warning_the_hour_rule_applies_again() {
    // Arrange: a warning, then one write every two hours past the full day.
    let rig = Rig::new();
    assert_eq!(rig.run(20, Duration::ZERO, SECOND).len(), 1, "premise");
    let sparse = rig.run(15, HOUR * 2, HOUR * 2);

    // Act
    let burst = rig.run(20, HOUR * 31, SECOND);

    // Assert
    assert_eq!(sparse, []);
    assert_eq!(burst, [(20, run_of(35, HOUR * 29 + SECOND * 19))]);
}

#[test]
fn a_pause_starts_the_count_over_only_when_it_lasts_a_day() {
    // Arrange: a warning at 19 s, ten more writes up to 29 s, a pause, then a
    // burst. (case, start of the burst, what it reports, if anything).
    let last = SECOND * 29;
    let rows = [
        ("an hour's pause", last + HOUR, None),
        (
            "a second under a day",
            last + HOUR * 23 + SECOND * 3_599,
            Some(run_of(30, DAY + SECOND * 27)),
        ),
        ("a day", last + DAY, Some(run_of(20, SECOND * 19))),
    ];

    for (name, resume, report) in rows {
        let rig = Rig::new();
        assert_eq!(rig.run(30, Duration::ZERO, SECOND).len(), 1, "premise");

        // Act
        let warned = rig.run(20, resume, SECOND);

        // Assert
        let want: Vec<_> = report.map(|run| (20, run)).into_iter().collect();
        assert_eq!(warned, want, "{name}");
    }
}

#[test]
fn providers_and_models_are_counted_apart() {
    // Arrange: four pairs, nineteen writes each.
    let rig = Rig::new();
    let pairs = [("p", "m"), ("p", "m2"), ("p2", "m"), ("p2", "m2")];
    for (provider, model) in pairs {
        for n in 0..19 {
            assert_eq!(rig.write_as(provider, model, SECOND * n), None);
        }
    }

    for (provider, model) in pairs {
        // Act
        let run = rig.write_as(provider, model, SECOND * 19);

        // Assert: each reports its own twenty.
        assert_eq!(run, Some(run_of(20, SECOND * 19)), "{provider} {model}");
    }
}

#[test]
fn a_new_pair_past_the_bound_drops_the_least_recently_seen_one() {
    // Arrange: every slot one write short of the threshold. The first pair
    // wrote again last, which leaves the second as the least recently seen.
    let rig = Rig::new();
    let model = |n: usize| format!("m{n}");
    for n in 0..MAX_PAIRS {
        for _ in 0..18 {
            rig.write_as("p", &model(n), SECOND * u32::try_from(n).unwrap());
        }
    }
    for n in (0..MAX_PAIRS).rev().filter(|n| *n != 1) {
        rig.write_as("p", &model(n), MINUTE * 10);
    }
    assert_eq!(rig.writes.pairs.lock().len(), MAX_PAIRS, "premise");

    // Act
    rig.write_as("p", "newcomer", MINUTE * 11);

    // Assert
    assert_eq!(rig.writes.pairs.lock().len(), MAX_PAIRS);
    let warns = |n: usize| rig.write_as("p", &model(n), MINUTE * 12).is_some();
    assert!(warns(0), "a pair seen since keeps its count");
    assert!(warns(2), "only one pair is dropped");
    let dropped = (0..19).filter(|_| warns(1)).count();
    assert_eq!(dropped, 0, "the dropped pair starts over");
    assert!(warns(1), "and warns at its new twentieth write");
}

#[test]
fn what_one_pair_keeps_does_not_grow_with_its_writes_or_its_names() {
    // Arrange
    let rig = Rig::new();
    let name = "n".repeat(100_000);

    // Act
    for n in 0..1_000 {
        rig.write_as(&name, &name, SECOND * n);
    }

    // Assert
    let pairs = rig.writes.pairs.lock();
    let ((provider, model), pair) = pairs.iter().next().expect("the pair");
    assert_eq!((provider.len(), model.len()), (256, 256));
    assert_eq!(pair.recent.len(), WARN_THRESHOLD);
}

#[test]
fn a_write_that_reads_its_time_first_is_counted_first() {
    // Arrange: one write at zero, and `(count, when)` groups after it. The
    // rivals run once that write has read its time, or as soon after as the
    // counter is free; the rest follow. (case, rivals, the rest, warnings when
    // the writes are counted in the order of their times).
    type Groups = &'static [(u32, Duration)];
    const HOUR_LATER: Duration = Duration::from_secs(3_601);
    let rows: [(&str, Groups, Groups, usize); 2] = [
        (
            "the twentieth write is over an hour after the first",
            &[(18, SECOND), (1, HOUR_LATER)],
            &[],
            0,
        ),
        (
            "a second burst comes under a day after the warning",
            &[(20, MINUTE)],
            &[(20, DAY)],
            1,
        ),
    ];

    for (name, rivals, rest, want) in rows {
        let rig = Rig::new();
        let warnings = |groups: Groups| -> usize {
            groups
                .iter()
                .map(|(count, at)| rig.run(*count, *at, Duration::ZERO).len())
                .sum()
        };
        let mut overtaken = None;

        // Act
        let first = rig.writes.record_at("p", "m", TOKENS, || {
            if !rig.writes.pairs.is_locked() {
                overtaken = Some(warnings(rivals));
            }
            rig.start
        });
        let rival_warnings = overtaken.unwrap_or_else(|| warnings(rivals));
        let got = usize::from(first.is_some()) + rival_warnings + warnings(rest);

        // Assert
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn parallel_writes_across_the_threshold_warn_exactly_once() {
    // Arrange: a clock that moves on at every reading, so that twenty writes
    // fill the hour and a write counted out of its turn changes the span.
    const THREADS: usize = 64;
    let step = HOUR / 19;
    for round in 0..50 {
        let rig = Rig::new();
        let readings = std::sync::atomic::AtomicU32::new(0);
        let gate = std::sync::Barrier::new(THREADS);

        // Act
        let runs: Vec<UnreadRun> = std::thread::scope(|scope| {
            let writers: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        rig.writes.record_at("p", "m", TOKENS, || {
                            let n = readings.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            std::thread::yield_now();
                            rig.start + step * n
                        })
                    })
                })
                .collect();
            writers
                .into_iter()
                .filter_map(|w| w.join().expect("a writer"))
                .collect()
        });

        // Assert
        assert_eq!(runs, [run_of(20, step * 19)], "round {round}");
    }
}
