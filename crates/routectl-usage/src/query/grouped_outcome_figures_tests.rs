// How a row's terminal outcome and chain position reach the grouped figures,
// read as one slice and as four. `include!`d into the `tests` module of
// `grouped_tests.rs` so the fixtures there stay in scope. All imports come
// from the host file -- do not add `use` lines here.

/// Every persisted outcome at the first chain position and at a later one,
/// each under its own model label.
const OUTCOMES_BY_POSITION: [(&str, &str, i64); 12] = [
    ("ok first", "ok", 0),
    ("ok later", "ok", 2),
    ("upstream_error first", "upstream_error", 0),
    ("upstream_error later", "upstream_error", 2),
    ("timeout first", "timeout", 0),
    ("timeout later", "timeout", 2),
    ("gate_blocked first", "gate_blocked", 0),
    ("gate_blocked later", "gate_blocked", 2),
    ("client_disconnect first", "client_disconnect", 0),
    ("client_disconnect later", "client_disconnect", 2),
    ("cancelled first", "cancelled", 0),
    ("cancelled later", "cancelled", 2),
];

/// `fallback_served` counts a request that succeeded at a later chain position,
/// once however deep it went. Any other outcome there, and every outcome at
/// the first position, counts nothing.
#[test]
fn fallback_served_counts_only_successes_past_the_first_position() {
    // Arrange: three rows in each of the four slices.
    let (_dir, mut db) = open_db();
    for (i, (label, outcome, fallback_count)) in OUTCOMES_BY_POSITION.into_iter().enumerate() {
        insert(
            &db,
            &Fixture {
                request_id: label,
                ts_start: i as i64 * SLICE_WIDTH_MS / 3,
                model: Some(label),
                outcome,
                fallback_count,
                ..Fixture::default()
            },
        );
    }

    for slices in [1, 4] {
        // Act
        let result = read(&mut db, &sliced_spec(GroupDim::Model), &forced(slices));

        // Assert
        for (label, _, _) in OUTCOMES_BY_POSITION {
            assert_eq!(
                group(&result, label).metrics.fallback_served,
                i64::from(label == "ok later"),
                "{label}, {slices} slices"
            );
        }
        assert_eq!(result.totals.fallback_served, 1, "{slices} slices");
        assert_eq!(result.totals.ok, 2, "{slices} slices");
        assert_eq!(result.totals.requests, 12, "{slices} slices");
    }
}

/// `(label, outcome, model recorded, (ok, errors, client_disconnect_total,
/// cancelled_total, not_sent_total), client_disconnect_pre_dispatch)`.
type OutcomeRow = (
    &'static str,
    &'static str,
    bool,
    (i64, i64, i64, i64, i64),
    i64,
);

/// Every persisted outcome lands in exactly one of the five counts, and the
/// pre-dispatch count is a part of the disconnect count, never a sixth bucket.
#[test]
fn every_outcome_lands_in_exactly_one_of_the_five_counts() {
    // Arrange
    let rows: [OutcomeRow; 8] = [
        ("ok", "ok", true, (1, 0, 0, 0, 0), 0),
        ("upstream error", "upstream_error", true, (0, 1, 0, 0, 0), 0),
        ("timeout", "timeout", true, (0, 1, 0, 0, 0), 0),
        ("gate blocked", "gate_blocked", true, (0, 0, 0, 0, 1), 0),
        ("hangup", "client_disconnect", true, (0, 0, 1, 0, 0), 0),
        (
            "early hangup",
            "client_disconnect",
            false,
            (0, 0, 1, 0, 0),
            1,
        ),
        ("cancelled", "cancelled", true, (0, 0, 0, 1, 0), 0),
        ("early cancel", "cancelled", false, (0, 0, 0, 1, 0), 0),
    ];
    let (_dir, mut db) = open_db();
    for (i, (label, outcome, has_model, _, _)) in rows.into_iter().enumerate() {
        insert(
            &db,
            &Fixture {
                request_id: label,
                ts_start: i as i64 * SLICE_WIDTH_MS / 2,
                provider: Some(label),
                model: has_model.then_some("m1"),
                outcome,
                ..Fixture::default()
            },
        );
    }

    for slices in [1, 4] {
        // Act
        let result = read(&mut db, &sliced_spec(GroupDim::Provider), &forced(slices));

        // Assert
        for (label, _, _, (ok, errors, disconnects, cancelled, not_sent), pre_dispatch) in rows {
            let m = &group(&result, label).metrics;
            assert_eq!(
                outcome_counts(m),
                (1, ok, errors, disconnects, cancelled, not_sent),
                "{label}, {slices} slices"
            );
            assert_eq!(
                m.client_disconnect_pre_dispatch, pre_dispatch,
                "{label}, {slices} slices"
            );
        }
        assert_eq!(outcome_counts(&result.totals), (8, 1, 2, 2, 2, 1));
        assert_eq!(result.totals.client_disconnect_pre_dispatch, 1);
    }
}

/// `(average, p50, p90, p99, maximum)` latency of a metric set, ms.
type LatencyFigures = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

const NO_LATENCY: LatencyFigures = (None, None, None, None, None);

const fn latency_figures(m: &QueryMetrics) -> LatencyFigures {
    (
        m.latency_avg_ms,
        m.latency_p50_ms,
        m.latency_p90_ms,
        m.latency_p99_ms,
        m.latency_max_ms,
    )
}

/// Present figures, in the order of [`LatencyFigures`].
const fn latency_of(avg: i64, p50: i64, p90: i64, p99: i64, max: i64) -> LatencyFigures {
    (Some(avg), Some(p50), Some(p90), Some(p99), Some(max))
}

/// A latency longer than any sent request's in these tests: one such request
/// counted anywhere moves the average, the high percentiles and the maximum.
const HELD_LONG_MS: i64 = 900_000;

/// `(group label, served model, its rows as (outcome, latency_ms), figures)`.
type LatencyCase = (
    &'static str,
    Option<&'static str>,
    &'static [(&'static str, i64)],
    LatencyFigures,
);

/// The latency figures are read over the requests that were sent, whatever
/// became of them. A set with none has no figure, not a zero.
#[test]
fn latency_is_read_over_every_sent_request_and_no_other() {
    // Arrange: every group's rows alternate between two upstreams and move
    // through the four slices, so its fine rows merge both ways.
    let cases: [LatencyCase; 5] = [
        (
            "one success, nine held back",
            Some("one success, nine held back"),
            &[
                ("gate_blocked", 0),
                ("gate_blocked", 0),
                ("gate_blocked", 1),
                ("gate_blocked", 0),
                ("ok", 403),
                ("gate_blocked", 2),
                ("gate_blocked", 0),
                ("gate_blocked", 0),
                ("gate_blocked", 1),
                ("gate_blocked", 0),
            ],
            latency_of(403, 403, 403, 403, 403),
        ),
        (
            "only held back",
            Some("only held back"),
            &[
                ("gate_blocked", 0),
                ("gate_blocked", 7),
                ("gate_blocked", HELD_LONG_MS),
            ],
            NO_LATENCY,
        ),
        (
            "sent and failed",
            Some("sent and failed"),
            &[
                ("upstream_error", 100),
                ("gate_blocked", HELD_LONG_MS),
                ("timeout", 300),
            ],
            latency_of(200, 100, 300, 300, 300),
        ),
        (
            "ended by the client",
            Some("ended by the client"),
            &[
                ("client_disconnect", 200),
                ("gate_blocked", 0),
                ("cancelled", 600),
                ("ok", 100),
            ],
            latency_of(300, 200, 600, 600, 600),
        ),
        (
            "req-model",
            None,
            &[
                ("client_disconnect", 50),
                ("cancelled", 70),
                ("gate_blocked", HELD_LONG_MS),
            ],
            latency_of(60, 50, 70, 70, 70),
        ),
    ];
    let (_dir, mut db) = open_db();
    for (label, model, rows, _) in cases {
        for (i, (outcome, latency_ms)) in rows.iter().copied().enumerate() {
            insert(
                &db,
                &Fixture {
                    request_id: format!("{label} {i}").leak(),
                    ts_start: (i as i64 % 4) * SLICE_WIDTH_MS + i as i64,
                    model,
                    upstream: Some(["u1", "u2"][i % 2]),
                    outcome,
                    latency_ms,
                    ..Fixture::default()
                },
            );
        }
    }
    // The eight sent requests: 50 70 100 100 200 300 403 600.
    let all = latency_of(227, 100, 600, 600, 600);

    for slices in [1, 4] {
        // Act
        let result = read(&mut db, &sliced_spec(GroupDim::Model), &forced(slices));

        // Assert
        for (label, _, rows, expected) in cases {
            let m = &group(&result, label).metrics;
            assert_eq!(latency_figures(m), expected, "{label}, {slices} slices");
            assert_eq!(m.requests, rows.len() as i64, "{label}, {slices} slices");
        }
        for group_by in GroupDim::ALL {
            let result = read(&mut db, &sliced_spec(group_by), &forced(slices));
            assert_eq!(
                latency_figures(&result.totals),
                all,
                "totals by {group_by:?}, {slices} slices"
            );
        }
    }
}

/// Each time bucket reads its latency over its own sent requests, whichever
/// slices its rows came from.
#[test]
fn each_buckets_latency_is_read_over_its_own_sent_requests() {
    // Arrange: `(bucket, outcome, latency_ms)`; the last bucket stays empty.
    let (_dir, mut db) = open_db();
    let rows = [
        (0, "gate_blocked", 0),
        (0, "ok", 403),
        (0, "gate_blocked", HELD_LONG_MS),
        (1, "gate_blocked", 0),
        (1, "gate_blocked", 3),
        (1, "gate_blocked", HELD_LONG_MS),
        (2, "upstream_error", 100),
        (2, "gate_blocked", HELD_LONG_MS),
        (2, "cancelled", 300),
    ];
    for (i, (bucket, outcome, latency_ms)) in rows.into_iter().enumerate() {
        insert(
            &db,
            &Fixture {
                request_id: format!("r{i}").leak(),
                ts_start: bucket * SLICE_WIDTH_MS + (i as i64 % 3) * 4_000,
                outcome,
                latency_ms,
                ..Fixture::default()
            },
        );
    }
    let bucketed = QuerySpec {
        bucket: Some(BucketSpec {
            width_ms: SLICE_WIDTH_MS,
            count: 4,
        }),
        ..sliced_spec(GroupDim::Model)
    };

    for slices in [1, 3, 4] {
        // Act
        let result = read(&mut db, &bucketed, &forced(slices));

        // Assert
        let buckets: Vec<(i64, LatencyFigures)> = result
            .series
            .as_ref()
            .expect("series")
            .buckets
            .iter()
            .map(|b| (b.metrics.requests, latency_figures(&b.metrics)))
            .collect();
        assert_eq!(
            buckets,
            [
                (3, latency_of(403, 403, 403, 403, 403)),
                (3, NO_LATENCY),
                (3, latency_of(200, 100, 300, 300, 300)),
                (0, NO_LATENCY),
            ],
            "{slices} slices"
        );
        assert_eq!(
            latency_figures(&result.totals),
            latency_of(267, 300, 403, 403, 403),
            "{slices} slices"
        );
    }
}

/// Time to first token and throughput are read over streamed successes, so a
/// request that was never sent moves neither, even one that recorded a first
/// byte and output.
#[test]
fn first_token_and_throughput_figures_ignore_a_request_never_sent() {
    // Arrange
    let (_dir, mut db) = open_db();
    for (request_id, outcome, latency_ms, ttfb_ms, output) in [
        ("fast", "ok", 1_100, 100, 50),
        ("slow", "ok", 3_300, 300, 30),
        ("held", "gate_blocked", 500_000, 200_000, 9_000),
    ] {
        insert(
            &db,
            &Fixture {
                request_id,
                stream: 1,
                outcome,
                latency_ms,
                ttfb_ms: Some(ttfb_ms),
                output_tokens: Some(output),
                ..Fixture::default()
            },
        );
    }

    // Act
    let result = read(&mut db, &sliced_spec(GroupDim::Model), &forced(1));

    // Assert: 80 tokens over 1.0 s + 3.0 s.
    let m = &group(&result, "m1").metrics;
    assert_eq!((m.requests, m.not_sent_total), (3, 1));
    assert_eq!((m.ttft_avg_ms, m.ttft_max_ms), (Some(200), Some(300)));
    assert_eq!(
        (m.ttft_p50_ms, m.ttft_p90_ms, m.ttft_p99_ms),
        (Some(100), Some(300), Some(300))
    );
    assert_close(m.throughput_tok_s, 20.0);
}
