//! The list's own rules: which sighting a row shows, which row goes when the
//! list is full, and that nothing a caller hands over is text of its own.

use std::sync::Barrier;
use std::time::Duration;

use routectl_core::wire_check::outline;

use super::*;

impl ProblemStore {
    /// Forget every row and count, so that the next request is seen alone.
    pub fn clear(&self) {
        *self.state.lock() = State::default();
    }
}

fn sighting(base: Instant, secs: u64, kinds: &[ProblemKind]) -> Sighting {
    Sighting {
        ended: Ended {
            at: base + Duration::from_secs(secs),
            epoch_ms: i64::try_from(secs).expect("small") * 1000,
        },
        client_format: IngressDialect::Chat,
        streamed: false,
        found: kinds
            .iter()
            .map(|kind| Found {
                kind: *kind,
                provider_format: Some("lane"),
                count: 1,
                paths: Vec::new(),
            })
            .collect(),
        model: ModelNote::Custom,
        harness: Harness::Other,
        version: None,
        outline: Err(NoOutline::TooLarge),
    }
}

fn outlined(body: &str) -> Result<Arc<RequestOutline>, NoOutline> {
    Ok(Arc::new(
        outline(body.as_bytes(), IngressDialect::Chat).expect("an outline"),
    ))
}

const fn limit(class: &'static str) -> ProblemKind {
    ProblemKind::KnownLimit {
        lane: "lane",
        class,
    }
}

/// `n` distinct classes; a test may make names, routectl's source holds its own.
fn limits(n: usize) -> Vec<ProblemKind> {
    (0..n)
        .map(|i| limit(Box::leak(format!("class_{i}").into_boxed_str())))
        .collect()
}

/// Every problem the list can tell apart, under as many keys as asked.
fn problems(n: usize) -> Vec<(ProblemKind, &'static str)> {
    (0..n)
        .map(|i| {
            let format: &'static str = Box::leak(format!("format_{i}").into_boxed_str());
            (ProblemKind::InternalError, format)
        })
        .collect()
}

fn only_row(store: &ProblemStore) -> Row {
    let mut rows = store.snapshot().rows;
    assert_eq!(rows.len(), 1);
    rows.remove(0)
}

#[test]
fn a_row_shows_the_request_that_ended_last_whichever_was_noted_last() {
    let base = Instant::now();
    let version = |text| HarnessVersion::parse(text);
    let early = Sighting {
        model: ModelNote::Custom,
        harness: Harness::CodexCli,
        version: version("1.0"),
        outline: outlined(r#"{"early_setting":1}"#),
        ..sighting(base, 10, &[ProblemKind::ReplyUnreadable])
    };
    let late = Sighting {
        model: ModelNote::FellBack,
        harness: Harness::ClaudeCode,
        version: version("2.0"),
        outline: outlined(r#"{"late_setting":1}"#),
        ..sighting(base, 20, &[ProblemKind::ReplyUnreadable])
    };
    for (name, order) in [
        ("in order", [early.clone(), late.clone()]),
        ("late first", [late, early]),
    ] {
        let store = ProblemStore::default();

        for seen in order {
            store.note_ended(seen);
        }

        let row = only_row(&store);
        assert_eq!(row.count, 2, "{name}");
        assert_eq!(
            (row.first_seen_ms, row.last.epoch_ms),
            (10_000, 20_000),
            "{name}"
        );
        assert_eq!(row.model, ModelNote::FellBack, "{name}");
        assert_eq!(row.harness, Harness::ClaudeCode, "{name}");
        assert_eq!(row.version, version("2.0"), "{name}");
        let (text, ended) = row.outline.expect("an outline");
        assert!(text.as_str().contains("late_setting"), "{name}");
        assert_eq!(ended.epoch_ms, 20_000, "{name}");
    }
}

#[test]
fn a_request_without_an_outline_is_counted_and_leaves_the_earlier_one_with_its_time() {
    let base = Instant::now();
    for (reason, failures) in [(NoOutline::TooLarge, 0), (NoOutline::NotOutlined, 1)] {
        let store = ProblemStore::default();
        store.note_ended(Sighting {
            outline: outlined("{}"),
            ..sighting(base, 10, &[ProblemKind::InternalError])
        });

        store.note_ended(Sighting {
            outline: Err(reason),
            ..sighting(base, 20, &[ProblemKind::InternalError])
        });

        let row = only_row(&store);
        assert_eq!((row.count, row.last.epoch_ms), (2, 20_000), "{reason:?}");
        assert_eq!(row.no_outline, Some(reason));
        assert_eq!(row.outline.expect("kept").1.epoch_ms, 10_000, "{reason:?}");
        assert_eq!(store.snapshot().outline_failures, failures, "{reason:?}");
    }
}

#[test]
fn a_request_with_several_kinds_shares_one_outline_and_counts_one_failure() {
    let base = Instant::now();
    let kinds = [ProblemKind::InternalError, limit("a"), limit("b")];
    let store = ProblemStore::default();

    store.note_ended(Sighting {
        outline: outlined("{}"),
        ..sighting(base, 1, &kinds)
    });
    let shared: Vec<_> = store
        .snapshot()
        .rows
        .into_iter()
        .map(|row| row.outline.expect("an outline").0)
        .collect();
    store.note_ended(Sighting {
        outline: Err(NoOutline::NotOutlined),
        ..sighting(base, 2, &kinds)
    });

    assert_eq!(shared.len(), 3);
    assert!(shared.iter().all(|text| Arc::ptr_eq(text, &shared[0])));
    assert_eq!(store.snapshot().outline_failures, 1);
}

#[test]
fn rows_differ_by_kind_provider_format_client_format_and_streaming() {
    let base = Instant::now();
    let plain = || sighting(base, 1, &[ProblemKind::InternalError]);
    let mut other_format = plain();
    other_format.found[0].provider_format = None;
    let variants = [
        sighting(base, 1, &[ProblemKind::ReplyUnreadable]),
        other_format,
        Sighting {
            client_format: IngressDialect::Responses,
            ..plain()
        },
        Sighting {
            streamed: true,
            ..plain()
        },
    ];
    for variant in variants {
        let store = ProblemStore::default();
        store.note_ended(plain());
        store.note_ended(plain());
        assert_eq!(store.snapshot().rows.len(), 1);

        let name = format!("{variant:?}");
        store.note_ended(variant);

        assert_eq!(store.snapshot().rows.len(), 2, "{name}");
    }
}

#[test]
fn a_full_list_gives_up_the_known_limit_seen_longest_ago_before_any_problem() {
    let base = Instant::now();
    let store = ProblemStore::default();
    // The oldest row is a problem; the first limit is seen again last.
    store.note_ended(sighting(base, 0, &[ProblemKind::InternalError]));
    let limits = limits(MAX_ROWS - 1);
    for (secs, kind) in (1..).zip(&limits) {
        store.note_ended(sighting(base, secs, &[*kind]));
    }
    store.note_ended(sighting(base, 500, &[limits[0]]));
    assert_eq!(store.snapshot().kinds_dropped, 0, "exactly full");

    store.note_ended(sighting(base, 501, &[ProblemKind::ReplyUnreadable]));

    let snapshot = store.snapshot();
    let held = |kind| snapshot.rows.iter().any(|row| row.key.kind == kind);
    assert_eq!(snapshot.rows.len(), MAX_ROWS);
    assert_eq!(snapshot.kinds_dropped, 1);
    assert!(held(ProblemKind::InternalError) && held(ProblemKind::ReplyUnreadable));
    assert!(held(limits[0]), "seen again, so not the oldest");
    assert!(!held(limits[1]), "seen longest ago");
}

#[test]
fn a_list_full_of_problems_gives_up_the_oldest_to_a_problem_and_none_to_a_limit() {
    let base = Instant::now();
    let full = || {
        let store = ProblemStore::default();
        for (secs, (kind, format)) in (0..).zip(problems(MAX_ROWS)) {
            let mut seen = sighting(base, secs, &[kind]);
            seen.found[0].provider_format = Some(format);
            store.note_ended(seen);
        }
        store
    };
    for (kind, oldest_stays) in [(ProblemKind::ReplyUnreadable, false), (limit("a"), true)] {
        let store = full();

        store.note_ended(sighting(base, 900, &[kind]));

        let snapshot = store.snapshot();
        assert_eq!(snapshot.rows.len(), MAX_ROWS, "{kind:?}");
        assert_eq!(snapshot.kinds_dropped, 1, "{kind:?}");
        let holds_oldest = snapshot.rows.iter().any(|row| row.last.epoch_ms == 0);
        let holds_new = snapshot.rows.iter().any(|row| row.key.kind == kind);
        assert_eq!(
            (holds_oldest, holds_new),
            (oldest_stays, !oldest_stays),
            "{kind:?}"
        );
    }
}

#[test]
fn threads_that_note_at_once_lose_no_count() {
    const THREADS: u64 = 8;
    const EACH: u64 = 200;
    let base = Instant::now();
    let store = ProblemStore::default();
    let start = Barrier::new(usize::try_from(THREADS).expect("small"));

    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            let (store, start) = (&store, &start);
            scope.spawn(move || {
                start.wait();
                for n in 0..EACH {
                    let secs = n * THREADS + thread;
                    store.note_ended(sighting(base, secs, &[ProblemKind::InternalError]));
                }
            });
        }
    });

    let row = only_row(&store);
    assert_eq!(row.count, THREADS * EACH);
    assert_eq!(row.first_seen_ms, 0);
    assert_eq!(row.last.at, base + Duration::from_secs(THREADS * EACH - 1));
}

#[test]
fn a_version_is_two_to_four_short_groups_of_digits() {
    let accepted = [
        ("2.1.341", "2.1.341"),
        ("codex_cli_rs/0.52.0", "0.52.0"),
        ("1.2", "1.2"),
        ("1.2.3.4", "1.2.3.4"),
        ("12345678.12345678.12", "12345678.12345678.12"),
    ];
    for (token, version) in accepted {
        assert_eq!(
            HarnessVersion::parse(token)
                .as_ref()
                .map(HarnessVersion::as_str),
            Some(version),
            "{token}"
        );
    }
    let refused = [
        "",
        "codex_cli_rs/",
        "2.1.341-beta",
        "0.5.0-alpha.3",
        "2.1.246+build",
        "7",
        "918273645546",
        "1.2.3.4.5",
        "123456789.1",
        "2..1",
        "2.1.",
        "15551234567....",
        "codex_cli_rs/a/2.1",
        "2.1 341",
        ".1",
        "v2",
        "sk_live_1",
        "0.1/acme",
        "1\u{0662}",
        "12345678.12345678.123",
    ];
    for token in refused {
        assert_eq!(HarnessVersion::parse(token), None, "{token}");
    }
}
