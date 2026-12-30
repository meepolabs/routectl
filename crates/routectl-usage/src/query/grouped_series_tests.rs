// The bucketed series fold: densification, per-bucket additive
// reconciliation, empty buckets, and per-bucket maxima. Split from
// `grouped_tests.rs` to keep each file under the size ceiling; `include!`d into
// the same `tests` module so the fixtures there stay in scope. All imports come
// from the host -- do not add `use` lines here.

/// The same window as [`spec`], bucketed on a `width_ms` grid anchored at its
/// lower bound.
fn bucketed(group_by: GroupDim, width_ms: i64, count: usize) -> QuerySpec {
    QuerySpec {
        bucket: Some(BucketSpec { width_ms, count }),
        ..spec(group_by)
    }
}

fn series(result: &QueryResult) -> &QuerySeries {
    result.series.as_ref().expect("series present")
}

/// Every additive scalar of [`QueryMetrics`], in one tuple, so a test can
/// compare a bucket sum to the totals across all of them at once. The per-class
/// error counts are additive too and are compared beside this tuple. Costs,
/// means, maxima, percentiles and ratios are derived over each bucket's own rows
/// and are deliberately left out: they need not sum.
fn additive(m: &QueryMetrics) -> [i64; 21] {
    [
        m.requests,
        m.ok,
        m.errors,
        m.input_tokens,
        m.output_tokens,
        m.reasoning_tokens,
        m.cache_read_billed,
        m.cache_write_5m,
        m.cache_write_1h,
        m.server_tool_calls,
        m.stream_count,
        m.client_disconnect_total,
        m.cancelled_total,
        m.not_sent_total,
        m.fallback_served,
        m.cache_write_tokens,
        m.cache_write_present,
        m.cache_read_present,
        m.server_tool_present,
        m.client_disconnect_pre_dispatch,
        m.cache_write_unknown_tokens,
    ]
}

#[test]
fn bucket_absent_yields_no_series_and_leaves_the_groups_untouched() {
    // Arrange
    let (_dir, mut db) = open_db();
    seed_hand_computed(&db);

    // Act
    let result = query(&mut db, &spec(GroupDim::Model), unpriced, no_deadline()).expect("query");

    // Assert: the unbucketed path answers exactly as it did before the series
    // existed, with the series explicitly absent rather than empty.
    assert!(result.series.is_none());
    assert_eq!(result.totals.requests, 4);
    assert_eq!(result.groups.len(), 1);
}

#[test]
fn bucketed_query_folds_the_same_rows_into_groups_and_a_dense_series() {
    // Arrange: three rows spread over a 10-bucket grid of 1000 ms each.
    let (_dir, mut db) = open_db();
    for (id, ts) in [("a", 100), ("b", 1500), ("c", 9500)] {
        insert(
            &db,
            &Fixture {
                request_id: id,
                ts_start: ts,
                ..Fixture::default()
            },
        );
    }

    // Act
    let result = query(
        &mut db,
        &bucketed(GroupDim::Model, 1000, 10),
        unpriced,
        no_deadline(),
    )
    .expect("query");

    // Assert: the coarse fold is unchanged, and the series covers the whole grid
    // with each row landing in the bucket its timestamp falls in.
    assert_eq!(result.totals.requests, 3);
    assert_eq!(group(&result, "m1").metrics.requests, 3);
    let s = series(&result);
    assert_eq!(s.bucket_ms, 1000);
    assert_eq!(s.buckets.len(), 10);
    let starts: Vec<i64> = s.buckets.iter().map(|b| b.start_ms).collect();
    assert_eq!(starts, (0..10).map(|i| i * 1000).collect::<Vec<_>>());
    let counts: Vec<i64> = s.buckets.iter().map(|b| b.metrics.requests).collect();
    assert_eq!(counts, vec![1, 1, 0, 0, 0, 0, 0, 0, 0, 1]);
}

/// Six legacy-era rows, one per bucket of a six-bucket grid, each reporting
/// every token counter and both legacy cache-write tiers.
fn legacy_era_rows() -> Vec<Fixture> {
    vec![
        Fixture {
            request_id: "r1",
            ts_start: 100,
            outcome: "ok",
            stream: 1,
            latency_ms: 1100,
            ttfb_ms: Some(100),
            fallback_count: 2,
            input_tokens: Some(1000),
            output_tokens: Some(200),
            reasoning_tokens: Some(50),
            cache_read: Some(400),
            cache_write_5m: Some(100),
            cache_write_1h: Some(700),
            server_tool_use: Some(r#"{"web_search":3,"code_exec":2}"#),
            ..Fixture::default()
        },
        Fixture {
            request_id: "r2",
            ts_start: 1500,
            outcome: "ok",
            stream: 1,
            latency_ms: 500,
            ttfb_ms: Some(60),
            fallback_count: 1,
            input_tokens: Some(11),
            output_tokens: Some(13),
            reasoning_tokens: Some(17),
            cache_read: Some(19),
            cache_write_5m: Some(23),
            cache_write_1h: Some(29),
            server_tool_use: Some(r#"{"web_search":4}"#),
            ..Fixture::default()
        },
        Fixture {
            request_id: "r3",
            ts_start: 2500,
            outcome: "ok",
            stream: 1,
            latency_ms: 300,
            input_tokens: Some(31),
            output_tokens: Some(37),
            reasoning_tokens: Some(41),
            cache_read: Some(43),
            cache_write_5m: Some(47),
            cache_write_1h: Some(53),
            server_tool_use: Some(r#"{"web_search":6}"#),
            ..Fixture::default()
        },
        Fixture {
            request_id: "r4",
            ts_start: 3500,
            outcome: "upstream_error",
            stream: 1,
            latency_ms: 200,
            fallback_count: 3,
            input_tokens: Some(61),
            output_tokens: Some(67),
            reasoning_tokens: Some(71),
            cache_read: Some(73),
            cache_write_5m: Some(79),
            cache_write_1h: Some(83),
            server_tool_use: Some(r#"{"web_search":7}"#),
            ..Fixture::default()
        },
        Fixture {
            request_id: "r5",
            ts_start: 4500,
            outcome: "upstream_error",
            stream: 1,
            latency_ms: 150,
            fallback_count: 4,
            input_tokens: Some(89),
            output_tokens: Some(97),
            reasoning_tokens: Some(101),
            cache_read: Some(103),
            cache_write_5m: Some(107),
            cache_write_1h: Some(109),
            server_tool_use: Some(r#"{"web_search":8}"#),
            ..Fixture::default()
        },
        Fixture {
            request_id: "r6",
            ts_start: 5500,
            outcome: "client_disconnect",
            latency_ms: 30,
            input_tokens: Some(113),
            output_tokens: Some(127),
            reasoning_tokens: Some(131),
            cache_read: Some(137),
            cache_write_5m: Some(139),
            cache_write_1h: Some(149),
            server_tool_use: Some(r#"{"web_search":9}"#),
            ..Fixture::default()
        },
    ]
}

/// Nine rows over both ledger eras on a four-bucket grid, giving every
/// additive field a non-zero total. Each of the three fine rows (m1, m2, and
/// the pre-dispatch hangups, which have no served model) spans several
/// buckets, and every field the first case leaves at zero has a contribution
/// in a later bucket, so the window fold merges each of them across buckets;
/// the three groups make the totals merge across groups.
fn mixed_era_rows() -> Vec<Fixture> {
    let pre_dispatch_hangup = || Fixture {
        model: None,
        provider: None,
        upstream: None,
        outcome: "client_disconnect",
        ..Fixture::default()
    };
    let m2 = |request_id, ts_start| Fixture {
        request_id,
        ts_start,
        model: Some("m2"),
        provider: Some("pb"),
        upstream: Some("u2"),
        ..Fixture::default()
    };
    vec![
        // v21 write of 500 whose split covers 200: 300 tokens of unknown
        // lifetime. A reported cache read of 0 still counts as present.
        Fixture {
            request_id: "a1",
            ts_start: 100,
            outcome: "ok",
            stream: 1,
            latency_ms: 500,
            ttfb_ms: Some(50),
            fallback_count: 1,
            input_tokens: Some(1000),
            output_tokens: Some(200),
            reasoning_tokens: Some(30),
            cache_read: Some(0),
            cache_write_tokens: Some(500),
            cache_write_lifetimes: Some(r#"{"300":200}"#),
            server_tool_use: Some(r#"{"web_search":2}"#),
            ..Fixture::default()
        },
        // Legacy-era write: both tiers sum into the cross-era total.
        Fixture {
            request_id: "a2",
            ts_start: 1100,
            outcome: "upstream_error",
            resolved_class: Some("http-5xx"),
            input_tokens: Some(50),
            output_tokens: Some(5),
            cache_read: Some(70),
            cache_write_5m: Some(40),
            cache_write_1h: Some(60),
            ..Fixture::default()
        },
        // The same class in a later bucket of the same fine row. A NULL cache
        // read is not present; a reported zero write is, and an empty tool map
        // is present with no calls.
        Fixture {
            request_id: "a3",
            ts_start: 2100,
            outcome: "upstream_error",
            resolved_class: Some("http-5xx"),
            stream: 1,
            input_tokens: Some(20),
            cache_write_tokens: Some(0),
            server_tool_use: Some("{}"),
            ..Fixture::default()
        },
        // A hangup after dispatch: a served model is recorded. Not an error
        // row, so its class is not counted.
        Fixture {
            request_id: "a4",
            ts_start: 2200,
            outcome: "client_disconnect",
            resolved_class: Some("timeout"),
            stream: 1,
            input_tokens: Some(3),
            cache_read: Some(9),
            ..Fixture::default()
        },
        // An error with no recorded class.
        Fixture {
            outcome: "upstream_error",
            input_tokens: Some(17),
            ..m2("b1", 1200)
        },
        Fixture {
            outcome: "cancelled",
            resolved_class: Some("timeout"),
            stream: 1,
            input_tokens: Some(7),
            output_tokens: Some(1),
            reasoning_tokens: Some(4),
            cache_read: Some(11),
            server_tool_use: Some(r#"{"code_exec":5}"#),
            ..m2("b2", 3100)
        },
        // v21 write with no split: wholly unknown lifetime.
        Fixture {
            outcome: "upstream_error",
            resolved_class: Some("timeout"),
            fallback_count: 2,
            input_tokens: Some(13),
            cache_write_tokens: Some(80),
            ..m2("b3", 3200)
        },
        // Never sent, so its class is not counted.
        Fixture {
            outcome: "gate_blocked",
            resolved_class: Some("timeout"),
            ..m2("b4", 2300)
        },
        // Hangups before dispatch: no served model.
        Fixture {
            request_id: "p1",
            ts_start: 1300,
            ..pre_dispatch_hangup()
        },
        Fixture {
            request_id: "p2",
            ts_start: 3300,
            ..pre_dispatch_hangup()
        },
    ]
}

/// One reconciliation case: its name, rows, bucket count, and the
/// hand-computed window figures every fold must report.
struct AdditiveCase {
    name: &'static str,
    rows: Vec<Fixture>,
    buckets: usize,
    expected: [i64; 21],
    classes: &'static [(&'static str, i64)],
}

fn additive_cases() -> [AdditiveCase; 2] {
    [
        AdditiveCase {
            name: "legacy era",
            rows: legacy_era_rows(),
            buckets: 6,
            expected: [
                6,    // requests
                3,    // ok
                2,    // errors, client_disconnect excluded
                1305, // input_tokens
                541,  // output_tokens
                411,  // reasoning_tokens
                775,  // cache_read_billed
                495,  // cache_write_5m
                1123, // cache_write_1h
                39,   // server_tool_calls, summed over the server_tool_use values
                5,    // stream_count
                1,    // client_disconnect_total
                0,    // cancelled_total
                0,    // not_sent_total
                2,    // fallback_served: r1 r2
                1618, // cache_write_tokens: 495 + 1123 over the legacy tiers
                6,    // cache_write_present
                6,    // cache_read_present
                6,    // server_tool_present
                0,    // client_disconnect_pre_dispatch: r6 has a served model
                0,    // cache_write_unknown_tokens: legacy tiers have a lifetime
            ],
            classes: &[("unclassified", 2)],
        },
        AdditiveCase {
            name: "mixed eras",
            rows: mixed_era_rows(),
            buckets: 4,
            expected: [
                10,   // requests
                1,    // ok: a1
                4,    // errors: a2 a3 b1 b3
                1110, // input_tokens
                206,  // output_tokens: a1 a2 b2
                34,   // reasoning_tokens: a1 b2
                90,   // cache_read_billed: 0 + 70 + 9 + 11
                40,   // cache_write_5m: a2
                60,   // cache_write_1h: a2
                7,    // server_tool_calls: a1 b2
                4,    // stream_count: a1 a3 a4 b2
                3,    // client_disconnect_total: a4 p1 p2
                1,    // cancelled_total: b2
                1,    // not_sent_total: b4
                1,    // fallback_served: a1
                680,  // cache_write_tokens: 500 + (40 + 60) + 0 + 80
                4,    // cache_write_present: a1 a2 a3 b3, a3's zero included
                4,    // cache_read_present: a1 a2 a4 b2, a1's zero included
                3,    // server_tool_present: a1 a3 b2
                2,    // client_disconnect_pre_dispatch: p1 p2
                380,  // cache_write_unknown_tokens: 300 (a1) + 80 (b3)
            ],
            classes: &[("http-5xx", 2), ("timeout", 1), ("unclassified", 1)],
        },
    ]
}

#[test]
fn every_additive_bucket_metric_sums_to_the_window_totals() {
    for case in additive_cases() {
        // Arrange
        let (_dir, mut db) = open_db();
        for row in &case.rows {
            insert(&db, row);
        }
        let classes: BTreeMap<String, i64> = case
            .classes
            .iter()
            .map(|&(class, count)| (class.to_string(), count))
            .collect();

        // Act
        let result = query(
            &mut db,
            &bucketed(GroupDim::Model, 1000, case.buckets),
            |_row| RowCost::Priced(0.5),
            no_deadline(),
        )
        .expect("query");

        // Assert: every fold against the hand-computed figures, not only
        // against each other. The bucket and window folds share one
        // accumulator, so a field it drops would still reconcile.
        let name = case.name;
        assert_eq!(additive(&result.totals), case.expected, "{name}: totals");
        assert_eq!(result.totals.errors_by_class, classes, "{name}: totals");
        let (group_sums, group_classes) = sum_metrics(result.groups.iter().map(|g| &g.metrics));
        assert_eq!(group_sums, case.expected, "{name}: groups");
        assert_eq!(group_classes, classes, "{name}: groups");
        let (bucket_sums, bucket_classes) =
            sum_metrics(series(&result).buckets.iter().map(|b| &b.metrics));
        assert_eq!(bucket_sums, case.expected, "{name}: buckets");
        assert_eq!(bucket_classes, classes, "{name}: buckets");
    }
}

/// The additive tuple and the per-class error counts summed over `metrics`.
fn sum_metrics<'a>(
    metrics: impl Iterator<Item = &'a QueryMetrics>,
) -> ([i64; 21], BTreeMap<String, i64>) {
    let mut sums = [0_i64; 21];
    let mut classes = BTreeMap::new();
    for m in metrics {
        for (slot, value) in sums.iter_mut().zip(additive(m)) {
            *slot += value;
        }
        for (class, count) in &m.errors_by_class {
            *classes.entry(class.clone()).or_default() += count;
        }
    }
    (sums, classes)
}

#[test]
fn both_cost_channels_stay_apart_in_every_bucket_and_in_the_totals() {
    // Arrange: four rows on a four-bucket grid, alternating a priced upstream
    // with a subscription one, so each channel has contributions in two
    // separate buckets and neither can be reconstructed from the other.
    let (_dir, mut db) = open_db();
    for (id, ts, upstream) in [
        ("r1", 100, "u-priced"),
        ("r2", 1100, "u-sub"),
        ("r3", 2100, "u-priced"),
        ("r4", 3100, "u-sub"),
    ] {
        insert(
            &db,
            &Fixture {
                request_id: id,
                ts_start: ts,
                upstream: Some(upstream),
                input_tokens: Some(1000),
                ..Fixture::default()
            },
        );
    }

    // Act: a price per token, so a figure depends on the rows priced and not
    // on how many fine rows they were cut into.
    let result = query(
        &mut db,
        &bucketed(GroupDim::Model, 1000, 4),
        |row| {
            let usd = row.input_tokens as f64 / 800.0;
            match row.key.upstream.as_deref() {
                Some("u-priced") => RowCost::Priced(usd),
                _ => RowCost::Subscription(Some(2.0 * usd), Vec::new()),
            }
        },
        no_deadline(),
    )
    .expect("query");

    // Assert: `cost_usd` counts only the two priced rows, the equivalent only
    // the two subscription ones. Each bucket is priced over its own rows, so
    // it carries its own row's channel and nothing of the other. The buckets
    // are not summed against the totals: a cost is priced over the span it
    // covers, and only the additive counts are guaranteed to sum.
    assert_close(result.totals.cost_usd, 2.5);
    assert_close(result.totals.equivalent_cost_usd, 5.0);
    let channels: Vec<(Option<f64>, Option<f64>)> = series(&result)
        .buckets
        .iter()
        .map(|b| (b.metrics.cost_usd, b.metrics.equivalent_cost_usd))
        .collect();
    assert_eq!(
        channels,
        [
            (Some(1.25), None),
            (None, Some(2.5)),
            (Some(1.25), None),
            (None, Some(2.5)),
        ]
    );
}

#[test]
fn a_bucket_with_no_rows_reports_zero_requests_and_no_derived_metrics() {
    // Arrange: one row in the first bucket only.
    let (_dir, mut db) = open_db();
    insert(
        &db,
        &Fixture {
            request_id: "a",
            ts_start: 100,
            stream: 1,
            latency_ms: 1000,
            ttfb_ms: Some(200),
            input_tokens: Some(500),
            output_tokens: Some(100),
            ..Fixture::default()
        },
    );

    // Act
    let result = query(
        &mut db,
        &bucketed(GroupDim::Model, 1000, 3),
        |_row| RowCost::Priced(1.0),
        no_deadline(),
    )
    .expect("query");

    // Assert: the empty buckets are honest zeros, never a fabricated
    // measurement -- and never a cost of 0 for a window that priced nothing.
    let s = series(&result);
    assert_eq!(s.buckets.len(), 3);
    for empty in &s.buckets[1..] {
        let m = &empty.metrics;
        assert_eq!(m.requests, 0);
        assert_eq!(m.ttft_avg_ms, None);
        assert_eq!(m.ttft_max_ms, None);
        assert_eq!(m.latency_avg_ms, None);
        assert_eq!(m.latency_max_ms, None);
        assert_eq!(m.throughput_tok_s, None);
        assert_eq!(m.ctx_avg, None);
        assert_eq!(m.ctx_peak, None);
        assert_eq!(m.cache_hit_pct, None);
        assert_eq!(m.cost_usd, None);
        assert_eq!(m.cost_status, CostStatus::Unpriced);
    }
}

#[test]
fn an_empty_window_yields_an_empty_series_rather_than_synthetic_zero_buckets() {
    // Arrange: a ledger with nothing in the window at all.
    let (_dir, mut db) = open_db();

    // Act
    let result = query(
        &mut db,
        &bucketed(GroupDim::Model, 1000, 10),
        unpriced,
        no_deadline(),
    )
    .expect("query");

    // Assert: no rows means nothing to plot -- ten zero buckets would present an
    // empty ledger as a measured flat line.
    assert!(result.groups.is_empty());
    assert!(series(&result).buckets.is_empty());
    assert_eq!(series(&result).bucket_ms, 1000);
}

#[test]
fn per_bucket_maxima_and_cost_status_describe_that_bucket_only() {
    // Arrange: a slow priced row in the first bucket and a fast unpriced one in
    // the second, so neither bucket's figures can be the window's.
    let (_dir, mut db) = open_db();
    insert(
        &db,
        &Fixture {
            request_id: "slow",
            ts_start: 100,
            upstream: Some("u-priced"),
            stream: 1,
            latency_ms: 4000,
            ttfb_ms: Some(900),
            input_tokens: Some(8000),
            output_tokens: Some(400),
            ..Fixture::default()
        },
    );
    insert(
        &db,
        &Fixture {
            request_id: "fast",
            ts_start: 1200,
            upstream: Some("u-unpriced"),
            stream: 1,
            latency_ms: 300,
            ttfb_ms: Some(50),
            input_tokens: Some(100),
            output_tokens: Some(20),
            ..Fixture::default()
        },
    );

    // Act
    let result = query(
        &mut db,
        &bucketed(GroupDim::Model, 1000, 2),
        |row| {
            if row.key.upstream.as_deref() == Some("u-priced") {
                RowCost::Priced(3.0)
            } else {
                RowCost::Unpriced(Vec::new())
            }
        },
        no_deadline(),
    )
    .expect("query");

    // Assert: each bucket carries its OWN maxima and its own cost tri-state,
    // while the window totals mix both.
    let s = series(&result);
    let first = &s.buckets[0].metrics;
    let second = &s.buckets[1].metrics;
    assert_eq!(first.latency_max_ms, Some(4000));
    assert_eq!(first.ttft_max_ms, Some(900));
    assert_eq!(first.ctx_peak, Some(8000));
    assert_eq!(first.cost_status, CostStatus::Priced);
    assert_close(first.cost_usd, 3.0);
    assert_eq!(second.latency_max_ms, Some(300));
    assert_eq!(second.ttft_max_ms, Some(50));
    assert_eq!(second.ctx_peak, Some(100));
    assert_eq!(second.cost_status, CostStatus::Unpriced);
    assert_eq!(second.cost_usd, None);
    assert_eq!(result.totals.cost_status, CostStatus::Partial);
    assert_eq!(result.totals.latency_max_ms, Some(4000));
}

#[test]
fn missing_price_dimensions_union_sorted_and_deduplicated_on_every_metric_set() {
    // Arrange: model m1 has an unpriced row and a subscription row with no
    // equivalent, overlapping on "output"; model m2 is fully priced. m1's rows
    // land in bucket 0, m2's in bucket 1.
    let (_dir, mut db) = open_db();
    for (id, ts, model, upstream) in [
        ("a", 100, "m1", "u-unpriced"),
        ("b", 200, "m1", "u-sub"),
        ("c", 1500, "m2", "u-priced"),
    ] {
        insert(
            &db,
            &Fixture {
                request_id: id,
                ts_start: ts,
                model: Some(model),
                upstream: Some(upstream),
                ..Fixture::default()
            },
        );
    }
    let owned = |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };

    // Act
    let result = query(
        &mut db,
        &bucketed(GroupDim::Model, 1000, 2),
        |row| match row.key.upstream.as_deref() {
            Some("u-unpriced") => RowCost::Unpriced(owned(&["output", "cache write 30m"])),
            Some("u-sub") => RowCost::Subscription(None, owned(&["output", "cache read"])),
            _ => RowCost::Priced(1.0),
        },
        no_deadline(),
    )
    .expect("query");

    // Assert
    let union = owned(&["cache read", "cache write 30m", "output"]);
    assert_eq!(group(&result, "m1").metrics.missing_price_dimensions, union);
    assert!(
        group(&result, "m2")
            .metrics
            .missing_price_dimensions
            .is_empty()
    );
    assert_eq!(result.totals.missing_price_dimensions, union);
    let s = series(&result);
    assert_eq!(s.buckets[0].metrics.missing_price_dimensions, union);
    assert!(s.buckets[1].metrics.missing_price_dimensions.is_empty());
}
