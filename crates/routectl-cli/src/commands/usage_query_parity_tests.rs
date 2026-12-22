// The report and the shared query agree on the cache-hit share: both weigh
// summed cache reads against the summed prompt of the requests that reported
// a cache read. `include!`d into `usage_tests.rs`, so these compile into THAT
// module and its helpers stay in scope; all imports live in the host file --
// do not add `use` lines here.

/// One row with explicit prompt columns, each NULL when `None`.
fn insert_prompt_row(
    db: &UsageDb,
    request_id: &str,
    model: &str,
    upstream: &str,
    input: i64,
    cache_read: Option<i64>,
    cache_write: Option<i64>,
) {
    db.conn()
        .execute(
            "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
             requested_model, alias, model, provider, upstream, stream, outcome, \
             latency_ms, tool_count, msg_count, attempt_count, fallback_count, \
             input_tokens, cache_read, cache_write_tokens, operation) \
             VALUES (1000, 1000, ?1, 'openai', 'req-model', 'al', ?2, 'paid', ?3, 0, \
             'ok', 5, 0, 0, 1, 0, ?4, ?5, ?6, 'inference')",
            rusqlite::params![request_id, model, upstream, input, cache_read, cache_write],
        )
        .expect("insert prompt row");
}

#[test]
fn query_cache_hit_share_equals_the_report_footer_rule() {
    // Arrange: on three upstreams,
    //   u1: r1 input 1000 + read 3000, and r2 input 500 with no cache report,
    //       which stays out of both sides beside a request that has one;
    //   u2: r3 input 2000, no cache report -- out of both sides;
    //   u3: r4 input 100 + read 0 + write 400 -- a reported zero read.
    // Share = (3000 + 0) / ((1000 + 3000) + (100 + 0 + 400)) = 3000 / 4500.
    let (_dir, _path, mut db) = temp_db();
    insert_prompt_row(&db, "r1", "m", "u1", 1000, Some(3000), None);
    insert_prompt_row(&db, "r2", "m", "u1", 500, None, None);
    insert_prompt_row(&db, "r3", "m", "u2", 2000, None, None);
    insert_prompt_row(&db, "r4", "m", "u3", 100, Some(0), Some(400));
    let bounds = window_bounds(&zone(), WindowFlag::All, fixed_now());

    // Act
    let report = build_window_report(
        &mut db,
        &cost_config(),
        &no_prices(),
        report_window("t", bounds),
        None,
        false,
    )
    .unwrap();
    let spec = routectl_usage::QuerySpec {
        from_ms: bounds.from_ms,
        to_ms: bounds.to_ms,
        group_by: routectl_usage::GroupDim::Model,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        bucket: None,
        entry_accounts: Default::default(),
    };
    let deadline = Instant::now() + std::time::Duration::from_mins(10);
    let result =
        routectl_usage::query(&mut db, &spec, |_| RowCost::Unpriced(Vec::new()), deadline).unwrap();

    // Assert
    let footer_pct = report
        .total
        .metrics
        .cache_hit_pct
        .expect("footer share present");
    let query_pct = result.totals.cache_hit_pct.expect("query share present");
    assert!(
        (footer_pct - 3000.0 * 100.0 / 4500.0).abs() < 1e-9,
        "footer {footer_pct}"
    );
    assert!((query_pct - footer_pct).abs() < 1e-9, "query {query_pct}");
    let row_pct = find(&report, "m").metrics.cache_hit_pct.expect("row share");
    let group_pct = result.groups[0].metrics.cache_hit_pct.expect("group share");
    assert!((group_pct - row_pct).abs() < 1e-9, "group {group_pct}");
}

#[test]
fn the_report_shows_no_cache_report_and_a_reported_zero_differently() {
    // Arrange: (case, cache reads of a 500- and a 100-token prompt on one
    // upstream, the row's cache_read and hit% cells, footer).
    let cases = [
        ("all missing", [None, None], ["-", "-"], "cache hit n/a"),
        ("all zero", [Some(0), Some(0)], ["0", "0%"], "cache hit 0%"),
        (
            "missing and zero",
            [None, Some(0)],
            ["0", "0%"],
            "cache hit 0%",
        ),
        // 900 read over the 1000-token prompt of the reporting request.
        (
            "missing and hit",
            [None, Some(900)],
            ["900", "90%"],
            "cache hit 90%",
        ),
    ];
    // An all-time window over a row this old is read as several slices, so
    // moving the second row to the window's end puts the two in different ones.
    let to_window_end = unix_ms(fixed_now()) - 60_000;
    for (name, [first, second], cells, footer) in cases {
        for (place, shift_ms) in [("one slice", 0), ("two slices", to_window_end)] {
            let (_dir, _path, mut db) = temp_db();
            insert_prompt_row(&db, "r1", "m", "u1", 500, first, None);
            insert_prompt_row(&db, "r2", "m", "u1", 100, second, None);
            db.conn()
                .execute(
                    "UPDATE requests SET ts_start = ts_start + ?1 WHERE request_id = 'r2'",
                    [shift_ms],
                )
                .expect("move the second row");

            // Act
            let report = report_all(&mut db, &cost_config(), None, false);
            let out = render_report(&report, &zone());

            // Assert
            let row: Vec<&str> = out
                .lines()
                .find(|l| l.trim_start().starts_with("m "))
                .expect("model row")
                .split_whitespace()
                .collect();
            assert_eq!(row[1], "2", "{name}, {place}: {out}");
            assert_eq!(row[row.len() - 2..], cells, "{name}, {place}: {out}");
            assert!(out.lines().any(|l| l == footer), "{name}, {place}: {out}");
        }
    }
}
