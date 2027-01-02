// A row priced only in part: its covered cost reaches `cost_usd` and the
// metric set reads `partial`, with the row's missing dimensions listed; and
// how completely a metric set's API-equivalent value covers its managed-login
// rows (`equivalent_status`); and the rows that reach neither cost field.
// `include!`d into `grouped_tests.rs`, so the fixtures there stay in scope.
// All imports come from the host -- do not add `use` lines here.

const PART_LABEL: &str = "cache write (unknown lifetime)";

fn seed_part_rows(db: &UsageDb) {
    for (id, model, upstream) in [("a", "m1", "u-part"), ("b", "m2", "u-full")] {
        insert(
            db,
            &Fixture {
                request_id: id,
                model: Some(model),
                upstream: Some(upstream),
                ..Fixture::default()
            },
        );
    }
}

fn part_pricer(row: &AggRow) -> RowCost {
    match row.key.upstream.as_deref() {
        Some("u-part") => RowCost::PricedPart(2.5, vec![PART_LABEL.to_string()]),
        _ => RowCost::Priced(1.25),
    }
}

#[test]
fn a_priced_part_row_reads_partial_with_its_covered_cost() {
    // Arrange
    let (_dir, mut db) = open_db();
    seed_part_rows(&db);

    // Act
    let result = query(&mut db, &spec(GroupDim::Model), part_pricer, no_deadline()).expect("query");

    // Assert: alone in its group, the row still reads partial.
    let m = &group(&result, "m1").metrics;
    assert_eq!(m.cost_status, CostStatus::Partial);
    assert_eq!(m.cost_usd, Some(2.5));
    assert_eq!(m.missing_price_dimensions, vec![PART_LABEL]);
    assert_eq!(m.equivalent_cost_usd, None);
}

#[test]
fn a_group_of_one_fully_priced_row_stays_priced() {
    // Arrange
    let (_dir, mut db) = open_db();
    seed_part_rows(&db);

    // Act
    let result = query(&mut db, &spec(GroupDim::Model), part_pricer, no_deadline()).expect("query");

    // Assert
    let m = &group(&result, "m2").metrics;
    assert_eq!(m.cost_status, CostStatus::Priced);
    assert_eq!(m.cost_usd, Some(1.25));
    assert!(m.missing_price_dimensions.is_empty());
}

#[test]
fn totals_over_a_priced_part_row_read_partial_with_the_priced_subtotal() {
    // Arrange
    let (_dir, mut db) = open_db();
    seed_part_rows(&db);

    // Act: both rows land in one alias group.
    let result = query(&mut db, &spec(GroupDim::Alias), part_pricer, no_deadline()).expect("query");

    // Assert: the covered cost plus the priced row's, never more.
    for (name, m) in [
        ("group", &group(&result, "al").metrics),
        ("totals", &result.totals),
    ] {
        assert_eq!(m.cost_status, CostStatus::Partial, "{name}");
        assert_eq!(m.cost_usd, Some(3.75), "{name}");
        assert_eq!(m.missing_price_dimensions, vec![PART_LABEL], "{name}");
    }
}

/// Seed one row per `(upstream, model, cost)` entry and price each row with
/// the cost its upstream names.
fn query_equivalent_rows(
    rows: &[(&'static str, &'static str, RowCost)],
    group_by: GroupDim,
) -> QueryResult {
    query_equivalent_spec(rows, &spec(group_by))
}

fn query_equivalent_spec(
    rows: &[(&'static str, &'static str, RowCost)],
    spec: &QuerySpec,
) -> QueryResult {
    let (_dir, mut db) = open_db();
    let ids = ["a", "b", "c", "d"];
    for ((upstream, model, _), id) in rows.iter().zip(ids) {
        insert(
            &db,
            &Fixture {
                request_id: id,
                model: Some(model),
                upstream: Some(upstream),
                ..Fixture::default()
            },
        );
    }
    let pricer = |row: &AggRow| {
        rows.iter()
            .find(|(upstream, _, _)| row.key.upstream.as_deref() == Some(*upstream))
            .map(|(_, _, cost)| cost.clone())
            .expect("every seeded upstream has a cost")
    };
    query(&mut db, spec, pricer, no_deadline()).expect("query")
}

fn sub(equivalent: Option<f64>, missing: &[&str]) -> RowCost {
    RowCost::Subscription(
        equivalent,
        missing.iter().map(ToString::to_string).collect(),
    )
}

#[test]
fn equivalent_status_reads_whether_every_subscription_row_was_valued_in_full() {
    let cases = [
        (
            "no subscription rows",
            vec![
                ("u-a", "m1", RowCost::Priced(1.0)),
                ("u-b", "m1", RowCost::Unpriced(vec!["input".to_string()])),
            ],
            EquivalentStatus::NoSubscription,
            None,
        ),
        (
            "all subscription rows fully priced",
            vec![
                ("u-a", "m1", sub(Some(2.0), &[])),
                ("u-b", "m1", sub(Some(3.0), &[])),
            ],
            EquivalentStatus::Complete,
            Some(5.0),
        ),
        (
            "None beside priced",
            vec![
                ("u-a", "m1", sub(None, &["input"])),
                ("u-b", "m1", sub(Some(2.0), &[])),
            ],
            EquivalentStatus::Partial,
            Some(2.0),
        ),
        (
            "one covered-part row",
            vec![("u-a", "m1", sub(Some(2.5), &[PART_LABEL]))],
            EquivalentStatus::Partial,
            Some(2.5),
        ),
    ];
    for (name, rows, expected, equivalent) in cases {
        // Act: every row lands in one model group.
        let result = query_equivalent_rows(&rows, GroupDim::Model);

        // Assert
        let m = &group(&result, "m1").metrics;
        assert_eq!(m.equivalent_status, expected, "{name}");
        assert_eq!(m.equivalent_cost_usd, equivalent, "{name}");
    }
}

#[test]
fn totals_equivalent_status_folds_from_the_group_accumulators() {
    let cases = [
        (
            "one partial group",
            vec![
                ("u-a", "m1", sub(None, &["input"])),
                ("u-b", "m2", sub(Some(2.0), &[])),
            ],
            [EquivalentStatus::Partial, EquivalentStatus::Complete],
            EquivalentStatus::Partial,
        ),
        (
            "complete beside no subscription",
            vec![
                ("u-a", "m1", RowCost::Priced(1.0)),
                ("u-b", "m2", sub(Some(2.0), &[])),
            ],
            [EquivalentStatus::NoSubscription, EquivalentStatus::Complete],
            EquivalentStatus::Complete,
        ),
        (
            "no subscription anywhere",
            vec![
                ("u-a", "m1", RowCost::Priced(1.0)),
                ("u-b", "m2", RowCost::Priced(2.0)),
            ],
            [
                EquivalentStatus::NoSubscription,
                EquivalentStatus::NoSubscription,
            ],
            EquivalentStatus::NoSubscription,
        ),
    ];
    for (name, rows, groups, expected) in cases {
        // Act: one row per model group.
        let result = query_equivalent_rows(&rows, GroupDim::Model);

        // Assert: each group as built, then the totals over them.
        for (label, status) in ["m1", "m2"].into_iter().zip(groups) {
            assert_eq!(
                group(&result, label).metrics.equivalent_status,
                status,
                "{name} {label}"
            );
        }
        assert_eq!(result.totals.equivalent_status, expected, "{name} totals");
    }
}

#[test]
fn the_equivalent_status_tokens_are_the_wire_tokens() {
    for (status, token) in [
        (EquivalentStatus::NoSubscription, "none"),
        (EquivalentStatus::Complete, "complete"),
        (EquivalentStatus::Partial, "partial"),
    ] {
        assert_eq!(serde_json::to_value(status).expect("serializes"), token);
        assert_eq!(status.as_str(), token);
    }
}

/// Two fully priced subscription steps under one alias, beside a step whose
/// gap is not a subscription's.
fn alias_steps_with(
    other: (&'static str, &'static str, RowCost),
) -> Vec<(&'static str, &'static str, RowCost)> {
    vec![
        ("u-a", "m1", sub(Some(2.0), &[])),
        ("u-b", "m1", sub(Some(3.0), &[])),
        other,
    ]
}

fn unpriced_passthrough() -> (&'static str, &'static str, RowCost) {
    (
        "u-c",
        "m2",
        RowCost::Unpriced(vec!["input".to_string(), "output".to_string()]),
    )
}

fn with_subscription_gap() -> Vec<(&'static str, &'static str, RowCost)> {
    let mut rows = alias_steps_with(unpriced_passthrough());
    rows.push(("u-d", "m1", sub(Some(1.0), &["input"])));
    rows
}

#[test]
fn only_a_subscription_gap_marks_an_alias_equivalent_partial() {
    let cases = [
        (
            "unpriced passthrough gap only",
            alias_steps_with(unpriced_passthrough()),
            EquivalentStatus::Complete,
            Some(5.0),
            "input",
        ),
        (
            "priced-part passthrough gap only",
            alias_steps_with((
                "u-c",
                "m2",
                RowCost::PricedPart(1.0, vec![PART_LABEL.to_string()]),
            )),
            EquivalentStatus::Complete,
            Some(5.0),
            PART_LABEL,
        ),
        (
            "passthrough gap and a subscription gap",
            with_subscription_gap(),
            EquivalentStatus::Partial,
            Some(6.0),
            "input",
        ),
    ];
    for (name, rows, expected, equivalent, passthrough_gap) in cases {
        // Act: every step lands in the one alias group.
        let result = query_equivalent_rows(&rows, GroupDim::Alias);

        // Assert: a non-subscription gap leaves the equivalent complete and
        // is still listed as a missing price; a subscription gap marks it
        // partial.
        let m = &group(&result, "al").metrics;
        assert_eq!(m.equivalent_status, expected, "{name}");
        assert_eq!(m.equivalent_cost_usd, equivalent, "{name}");
        assert!(
            m.missing_prices
                .iter()
                .any(|gap| gap.model == "m2" && gap.dimension == passthrough_gap),
            "{name}: {:?}",
            m.missing_prices
        );
    }
}

#[test]
fn a_series_bucket_reads_the_equivalent_status_of_its_own_rows() {
    let cases = [
        (
            "passthrough gap only",
            alias_steps_with(unpriced_passthrough()),
            EquivalentStatus::Complete,
        ),
        (
            "passthrough gap and a subscription gap",
            with_subscription_gap(),
            EquivalentStatus::Partial,
        ),
    ];
    let one_bucket = QuerySpec {
        bucket: Some(BucketSpec {
            width_ms: 10_000,
            count: 1,
        }),
        ..spec(GroupDim::Alias)
    };
    for (name, rows, expected) in cases {
        // Act: every row lands in the one bucket.
        let result = query_equivalent_spec(&rows, &one_bucket);

        // Assert
        let buckets = &result.series.as_ref().expect("series present").buckets;
        assert_eq!(buckets.len(), 1, "{name}");
        assert_eq!(
            buckets[0].metrics.requests,
            i64::try_from(rows.len()).expect("a handful of rows"),
            "{name}"
        );
        assert_eq!(buckets[0].metrics.equivalent_status, expected, "{name}");
    }
}

fn estimated(usd: Option<f64>, missing: &[&str]) -> RowCost {
    RowCost::Estimated(usd, missing.iter().map(ToString::to_string).collect())
}

/// `cost_usd`, `cost_status`, `equivalent_cost_usd`, `equivalent_status` and
/// `missing_price_dimensions` of one metric set.
type CostFields<'a> = (
    Option<f64>,
    CostStatus,
    Option<f64>,
    EquivalentStatus,
    &'a [&'a str],
);

/// An estimated row's dollars are in neither cost field, so a set that holds
/// one is never fully `priced`, and its gap is listed without marking the
/// managed logins' value. A row with no usage leaves every field alone.
#[test]
fn estimated_and_unused_rows_reach_neither_cost_field() {
    use EquivalentStatus::{Complete, NoSubscription};
    let cases: [(&str, Vec<RowCost>, CostFields<'_>); 9] = [
        (
            "an estimate alone",
            vec![estimated(Some(4.0), &[])],
            (None, CostStatus::Unpriced, None, NoSubscription, &[]),
        ),
        (
            "an estimate with a gap",
            vec![estimated(Some(4.0), &["input"])],
            (None, CostStatus::Unpriced, None, NoSubscription, &["input"]),
        ),
        (
            "an estimate beside a priced row",
            vec![estimated(Some(4.0), &[]), RowCost::Priced(1.0)],
            (Some(1.0), CostStatus::Partial, None, NoSubscription, &[]),
        ),
        (
            "an estimate with a gap beside a login",
            vec![estimated(Some(4.0), &["input"]), sub(Some(2.0), &[])],
            (None, CostStatus::Partial, Some(2.0), Complete, &["input"]),
        ),
        (
            "no usage alone",
            vec![RowCost::NoUsage],
            (None, CostStatus::Unpriced, None, NoSubscription, &[]),
        ),
        (
            "no usage beside a priced row",
            vec![RowCost::NoUsage, RowCost::Priced(1.0)],
            (Some(1.0), CostStatus::Priced, None, NoSubscription, &[]),
        ),
        (
            "no usage beside a login",
            vec![RowCost::NoUsage, sub(Some(2.0), &[])],
            (None, CostStatus::Subscription, Some(2.0), Complete, &[]),
        ),
        (
            "no usage beside an estimate",
            vec![RowCost::NoUsage, estimated(Some(4.0), &[])],
            (None, CostStatus::Unpriced, None, NoSubscription, &[]),
        ),
        (
            "every kind of row",
            vec![
                RowCost::NoUsage,
                estimated(Some(4.0), &[]),
                sub(Some(2.0), &[]),
                RowCost::Priced(1.0),
            ],
            (Some(1.0), CostStatus::Partial, Some(2.0), Complete, &[]),
        ),
    ];
    for (name, costs, expected) in cases {
        // Arrange: an upstream per row, so each is priced on its own.
        let rows: Vec<(&'static str, &'static str, RowCost)> = ["u-a", "u-b", "u-c", "u-d"]
            .into_iter()
            .zip(costs)
            .map(|(upstream, cost)| (upstream, "m1", cost))
            .collect();

        // Act
        let result = query_equivalent_rows(&rows, GroupDim::Model);

        // Assert
        for (set, m) in [
            ("group", &group(&result, "m1").metrics),
            ("totals", &result.totals),
        ] {
            let missing: Vec<&str> = m
                .missing_price_dimensions
                .iter()
                .map(String::as_str)
                .collect();
            assert_eq!(
                (
                    m.cost_usd,
                    m.cost_status,
                    m.equivalent_cost_usd,
                    m.equivalent_status,
                    missing.as_slice(),
                ),
                expected,
                "{name}: {set}"
            );
            assert_eq!(m.requests, rows.len() as i64, "{name}: {set}");
        }
    }
}
