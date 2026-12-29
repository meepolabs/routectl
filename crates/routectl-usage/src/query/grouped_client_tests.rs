// The client grouping: rows split by the stored client token, a row without
// one counted with the unrecognized clients, and the window's own figures the
// same as under every other grouping. `include!`d into the `tests` module of
// `grouped_tests.rs` so the fixtures there stay in scope. All imports come
// from the host file -- do not add `use` lines here.

/// Give the rows whose id matches `like` the client `token`, `None` for a row
/// from before the client was recorded. Returns how many rows matched.
fn set_client(db: &UsageDb, like: &str, token: Option<&str>) -> usize {
    db.conn()
        .execute(
            "UPDATE requests SET harness = ?2 WHERE request_id LIKE ?1",
            rusqlite::params![like, token],
        )
        .expect("set the client")
}

/// The dense ledger with every fine group split over the three stored tokens
/// and NULL. Each kind of row goes to one client, except that the last slice's
/// errors go to another than the rest, so fine groups mix clients in the
/// aggregate and in both side reads.
fn seed_dense_clients(db: &UsageDb) {
    seed_dense(db, "clients");
    for (kind, token) in [
        ("legacy", None),
        ("hangup", None),
        ("split", Some("claude_code")),
        ("error", Some("claude_code")),
        ("tail", Some("codex_cli")),
        ("cancel", Some("other")),
    ] {
        assert_eq!(set_client(db, &format!("%-{kind}"), token), 16, "{kind}");
    }
    assert_eq!(set_client(db, "%-s3-%-error", Some("codex_cli")), 4);
}

/// The dense ledger's window grids: none, on the slice edges, across them.
const CLIENT_GRIDS: [Option<BucketSpec>; 3] = [
    None,
    Some(BucketSpec {
        width_ms: 1_000,
        count: 40,
    }),
    Some(BucketSpec {
        width_ms: 3_000,
        count: 14,
    }),
];

#[test]
fn client_totals_and_series_are_those_of_every_other_grouping() {
    // Arrange: a ledger whose fine groups mix clients, priced by a pricer
    // that moves with every field of the row it is given.
    let (_dir, mut db) = open_db();
    seed_dense_clients(&db);

    for bucket in CLIENT_GRIDS {
        for slices in [1, 4] {
            let mut read_by = |group_by| {
                let spec = QuerySpec {
                    bucket,
                    ..sliced_spec(group_by)
                };
                read(&mut db, &spec, &forced(slices))
            };

            // Act
            let by_client = read_by(GroupDim::Client);

            // Assert: every field, costs, classes and percentiles included.
            assert_every_metric_present("totals", &by_client.totals);
            assert!(by_client.totals.latency_p99_ms.is_some());
            assert!(by_client.totals.ttft_p99_ms.is_some());
            for dim in GroupDim::ALL {
                let other = read_by(dim);
                let at = format!("{} / {bucket:?} / {slices} slices", dim.as_str());
                assert_eq!(by_client.totals, other.totals, "{at}: totals");
                assert_eq!(by_client.series, other.series, "{at}: series");
            }
        }
    }
}

#[test]
fn each_client_group_holds_its_own_rows_figures() {
    // Arrange
    let (_dir, mut db) = open_db();
    seed_dense_clients(&db);

    for bucket in CLIENT_GRIDS {
        let spec = QuerySpec {
            bucket,
            ..sliced_spec(GroupDim::Client)
        };

        // Act
        let result = read(&mut db, &spec, &forced(4));

        // Assert
        let labels: Vec<&str> = result.groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, ["claude_code", "codex_cli", "other"], "{bucket:?}");
        let claude = &group(&result, "claude_code").metrics;
        assert_eq!((claude.requests, claude.ok, claude.errors), (28, 16, 12));
        let classes = |m: &QueryMetrics| -> Vec<i64> {
            ["http-5xx", "rate-limited", "timeout"]
                .map(|class| m.errors_by_class[class])
                .to_vec()
        };
        assert_eq!(classes(claude), [4, 4, 4]);
        assert_eq!(claude.cache_write_tokens, 4 * (40 + 41 + 42 + 43));
        assert_eq!(claude.latency_p50_ms, Some(90));
        assert_eq!(claude.latency_p99_ms, Some(93));
        assert!(claude.cost_usd.is_some());

        let codex = &group(&result, "codex_cli").metrics;
        assert_eq!((codex.requests, codex.errors), (20, 4));
        assert_eq!(classes(codex), [2, 1, 1]);
        assert_eq!(codex.ttft_p50_ms, Some(20));
        assert_eq!(codex.latency_p50_ms, Some(201));
        assert_eq!(codex.latency_p99_ms, Some(203));

        let other = &group(&result, "other").metrics;
        assert_eq!(
            (
                other.requests,
                other.ok,
                other.client_disconnect_total,
                other.cancelled_total
            ),
            (48, 16, 16, 16)
        );
    }
}

#[test]
fn a_row_without_a_client_is_counted_with_the_unrecognized_ones() {
    // Arrange: one fine group, one row of each kind, each with its own input.
    let (_dir, mut db) = open_db();
    for (request_id, input) in [("before", 1), ("other", 20), ("codex", 300)] {
        insert(
            &db,
            &Fixture {
                request_id,
                input_tokens: Some(input),
                latency_ms: input,
                ..Fixture::default()
            },
        );
    }
    set_client(&db, "other", Some("other"));
    set_client(&db, "codex", Some("codex_cli"));

    // Act
    let result = query(&mut db, &spec(GroupDim::Client), unpriced, no_deadline()).expect("query");

    // Assert
    let groups: Vec<(&str, i64, i64, Option<i64>)> = result
        .groups
        .iter()
        .map(|g| {
            let m = &g.metrics;
            (
                g.label.as_str(),
                m.requests,
                m.input_tokens,
                m.latency_max_ms,
            )
        })
        .collect();
    assert_eq!(
        groups,
        [("codex_cli", 1, 300, Some(300)), ("other", 2, 21, Some(20))]
    );
    assert_eq!(
        group(&result, "other").metrics.latency_p99_ms,
        Some(20),
        "the timings of both rows are in the one group"
    );
}

#[test]
fn client_totals_price_a_fine_row_whole_when_its_clients_price_apart() {
    // Arrange: one fine group whose write of no known lifetime is one
    // client's and whose other row is another's, so the row has no price
    // whole while one client's part has.
    let (_dir, mut db) = seeded_pricing_grain_db();
    set_client(&db, "%", Some("claude_code"));
    assert_eq!(set_client(&db, "cache-day0", Some("codex_cli")), 1);
    let seen = |db: &mut UsageDb, dim, bucket| {
        query(
            db,
            &three_day_spec(dim, bucket),
            lifetime_pricer,
            no_deadline(),
        )
        .expect("query")
    };

    for bucket in [None, Some(GRAINS[0].1), Some(GRAINS[1].1)] {
        // Act
        let by_client = seen(&mut db, GroupDim::Client, bucket);
        let by_model = seen(&mut db, GroupDim::Model, bucket);

        // Assert
        let codex = &group(&by_client, "codex_cli").metrics;
        assert_eq!(
            codex.cost_usd,
            Some(1_000.0 / 1024.0 + 100.0 / 512.0),
            "{bucket:?}"
        );
        assert_ne!(by_client.totals.cost_usd, codex.cost_usd, "{bucket:?}");
        assert_eq!(by_client.totals, by_model.totals, "{bucket:?}");
        assert_eq!(by_client.series, by_model.series, "{bucket:?}");
    }
}
