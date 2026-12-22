// `QueryMetrics::credential_sources`: each metric set's requests and dollars
// per credential source.
// `include!`d into `credential_source_tests.rs`, so the ledger and read-shape
// fixtures there stay in scope. All imports come from the host -- do not add
// `use` lines here.

const GAP: &str = "output";

/// One metric set's entries as `(requests, estimated dollars)`.
type Entries = BTreeMap<CredentialSource, (i64, Option<f64>)>;

fn entries(metrics: &QueryMetrics) -> Entries {
    metrics
        .credential_sources
        .iter()
        .map(|(source, entry)| (*source, (entry.requests, entry.estimated_cost_usd)))
        .collect()
}

/// The entries of every set in `sets` added up. An absent amount stays absent
/// only when it is absent in all of them.
fn summed<'a>(sets: impl Iterator<Item = &'a QueryMetrics>) -> Entries {
    let mut out = Entries::new();
    for set in sets {
        for (source, (requests, usd)) in entries(set) {
            let sum = out.entry(source).or_insert((0, None));
            sum.0 += requests;
            if let Some(usd) = usd {
                sum.1 = Some(sum.1.unwrap_or_default() + usd);
            }
        }
    }
    out
}

const PER_SOURCE: [(CredentialSource, i64); 4] = [
    (ManagedLogin, 1),
    (ConfiguredCredential, 2),
    (ClientProvided, 4),
    (Unknown, 8),
];

fn evidence_of(source: CredentialSource) -> Evidence {
    let (seat, operation, extra) = match source {
        ManagedLogin => (Some("pa"), INFERENCE, None),
        ConfiguredCredential => (None, INFERENCE, None),
        ClientProvided => (None, INFERENCE, Some(FORWARDED)),
        Unknown => (None, None, None),
    };
    Evidence {
        seat,
        operation,
        extra,
        ..Evidence::default()
    }
}

/// Two models served by one provider name under every source, in every slice,
/// beside one request per slice that was never attempted. The second model
/// uses 16 times the first's input, so no two sums of amounts are equal.
fn sources_ledger() -> (TempDir, UsageDb) {
    let mut rows = Vec::new();
    for slice in 0..SLICES {
        let ts_start = slice * SLICE_MS + 100;
        for (model, scale) in [("m1", 1), ("m2", 16)] {
            for (source, input) in PER_SOURCE {
                rows.push(Evidence {
                    ts_start: ts_start + 1_000 * input,
                    model,
                    input_tokens: Some(input * scale),
                    ..evidence_of(source)
                });
            }
        }
        rows.push(Evidence {
            ts_start,
            attempt_count: 0,
            ..evidence_of(ConfiguredCredential)
        });
    }
    ledger(&rows)
}

/// Each source's entry over the rows of `scale` times the first model's input.
fn expected_entries(models: i64, scale: i64) -> Entries {
    PER_SOURCE
        .iter()
        .map(|(source, input)| {
            let usd = (SLICES * input * scale) as f64;
            (*source, (SLICES * models, Some(usd)))
        })
        .collect()
}

/// The ways a row's dollars can arrive.
const CHANNELS: usize = 6;

/// A dollar per input token, reported through one of [`CHANNELS`].
fn dollars_through(channel: usize, row: &AggRow) -> RowCost {
    let usd = row.input_tokens as f64;
    match channel % CHANNELS {
        0 => RowCost::Priced(usd),
        1 => RowCost::PricedPart(usd, vec![GAP.to_string()]),
        2 => RowCost::Subscription(Some(usd), Vec::new()),
        3 => RowCost::Subscription(Some(usd), vec![GAP.to_string()]),
        4 => RowCost::Estimated(Some(usd), Vec::new()),
        _ => RowCost::Estimated(Some(usd), vec![GAP.to_string()]),
    }
}

/// The dollars of `entries` that arrived through one of `channels`, when each
/// source's arrived through its own index plus `rotation`.
fn dollars_in(entries: &Entries, rotation: usize, channels: &[usize]) -> f64 {
    entries
        .iter()
        .filter(|(source, _)| channels.contains(&((**source as usize + rotation) % CHANNELS)))
        .filter_map(|(_, (_, usd))| *usd)
        .sum()
}

#[test]
fn every_priced_dollar_is_in_its_own_sources_entry_once() {
    // Arrange
    let (_dir, mut db) = sources_ledger();
    let all = expected_entries(2, 17);

    for (shape, slices, bucket) in read_shapes() {
        for group_by in GroupDim::ALL {
            for rotation in 0..CHANNELS {
                let at = format!("{shape}, by {}, rotation {rotation}", group_by.as_str());
                let price = |row: &AggRow| {
                    let source = row.key.source.map_or(0, |source| source as usize);
                    dollars_through(source + rotation, row)
                };
                let spec = QuerySpec {
                    group_by,
                    ..spec(bucket)
                };

                // Act
                let result =
                    query_with(&mut db, &spec, price, limit(), &forced(slices)).expect("query");

                // Assert
                assert_eq!(entries(&result.totals), all, "{at}: totals");
                let groups = || result.groups.iter().map(|group| &group.metrics);
                assert_eq!(summed(groups()), all, "{at}: groups");
                let buckets = || {
                    let series = result.series.iter();
                    series.flat_map(|series| series.buckets.iter().map(|b| &b.metrics))
                };
                if bucket.is_some() {
                    assert_eq!(summed(buckets()), all, "{at}: buckets");
                }
                for set in groups().chain(buckets()).chain([&result.totals]) {
                    let priced = set.cost_usd.unwrap_or_default();
                    let valued = set.equivalent_cost_usd.unwrap_or_default();
                    let entries = entries(set);
                    assert_eq!(priced, dollars_in(&entries, rotation, &[0, 1]), "{at}");
                    assert_eq!(valued, dollars_in(&entries, rotation, &[2, 3]), "{at}");
                }
                if group_by == GroupDim::Model {
                    let models: Vec<(&str, Entries)> = result
                        .groups
                        .iter()
                        .map(|group| (group.label.as_str(), entries(&group.metrics)))
                        .collect();
                    let expected = vec![
                        ("m1", expected_entries(1, 1)),
                        ("m2", expected_entries(1, 16)),
                    ];
                    assert_eq!(models, expected, "{at}: each model");
                }
                let counted: i64 = all.values().map(|(requests, _)| requests).sum();
                assert_eq!(
                    result.totals.requests - counted,
                    SLICES,
                    "{at}: a request with no source is counted in no entry"
                );
            }
        }
    }
}

#[test]
fn an_amount_is_absent_only_when_nothing_was_priced_or_the_sum_overflowed() {
    let gap = || vec![GAP.to_string()];
    let client = |requests, usd| Entries::from([(ClientProvided, (requests, usd))]);
    let no_source = Evidence {
        attempt_count: 0,
        ..evidence_of(ConfiguredCredential)
    };
    let of = |costs: Vec<RowCost>| -> Vec<(Evidence, RowCost)> {
        costs
            .into_iter()
            .map(|cost| (evidence_of(ClientProvided), cost))
            .collect()
    };
    let cases = [
        (
            "no price",
            of(vec![RowCost::Unpriced(gap())]),
            client(1, None),
        ),
        (
            "a login with no value",
            of(vec![RowCost::Subscription(None, gap())]),
            client(1, None),
        ),
        (
            "a zero price",
            of(vec![RowCost::Priced(0.0)]),
            client(1, Some(0.0)),
        ),
        (
            "a zero value",
            of(vec![RowCost::Subscription(Some(0.0), Vec::new())]),
            client(1, Some(0.0)),
        ),
        (
            "a priced row beside one with no price",
            of(vec![RowCost::Priced(2.5), RowCost::Unpriced(gap())]),
            client(2, Some(2.5)),
        ),
        (
            "a priced row beside a valued one",
            of(vec![
                RowCost::Priced(2.5),
                RowCost::Subscription(Some(4.0), Vec::new()),
            ]),
            client(2, Some(6.5)),
        ),
        (
            "an overflowed price",
            of(vec![RowCost::Priced(f64::MAX), RowCost::Priced(f64::MAX)]),
            client(2, None),
        ),
        (
            "an overflowed value",
            of(vec![
                RowCost::Subscription(Some(f64::MAX), Vec::new()),
                RowCost::Subscription(Some(f64::MAX), Vec::new()),
            ]),
            client(2, None),
        ),
        (
            "an estimate with no price",
            of(vec![RowCost::Estimated(None, gap())]),
            client(1, None),
        ),
        (
            "a zero estimate",
            of(vec![RowCost::Estimated(Some(0.0), Vec::new())]),
            client(1, Some(0.0)),
        ),
        (
            "an overflowed estimate",
            of(vec![
                RowCost::Estimated(Some(f64::MAX), Vec::new()),
                RowCost::Estimated(Some(f64::MAX), Vec::new()),
            ]),
            client(2, None),
        ),
        (
            "an overflow beside another source",
            [
                of(vec![RowCost::Priced(f64::MAX), RowCost::Priced(f64::MAX)]),
                vec![(evidence_of(ConfiguredCredential), RowCost::Priced(1.5))],
            ]
            .concat(),
            Entries::from([
                (ClientProvided, (2, None)),
                (ConfiguredCredential, (1, Some(1.5))),
            ]),
        ),
        (
            "no source",
            vec![(no_source, RowCost::NoUsage)],
            Entries::new(),
        ),
    ];
    let models = ["m1", "m2", "m3"];
    let grid = BucketSpec {
        width_ms: WINDOW_MS / 2,
        count: 2,
    };

    for (name, rows, expected) in cases {
        // Arrange: a model per row, so each row is priced on its own.
        let seeded: Vec<Evidence> = rows
            .iter()
            .zip(models)
            .map(|((row, _), model)| Evidence {
                model,
                ..row.clone()
            })
            .collect();
        let (_dir, mut db) = ledger(&seeded);
        let price = |row: &AggRow| {
            let index = models
                .iter()
                .position(|model| row.key.model.as_deref() == Some(*model))
                .expect("a seeded model");
            rows[index].1.clone()
        };

        // Act
        let result =
            query_with(&mut db, &spec(Some(grid)), price, limit(), &forced(1)).expect("query");

        // Assert
        let buckets = &result.series.as_ref().expect("series").buckets;
        for (set, metrics) in [
            ("group", &result.groups[0].metrics),
            ("totals", &result.totals),
            ("bucket", &buckets[0].metrics),
        ] {
            assert_eq!(metrics.requests, rows.len() as i64, "{name}: {set}");
            assert_eq!(entries(metrics), expected, "{name}: {set}");
        }
        assert_eq!(
            entries(&buckets[1].metrics),
            Entries::new(),
            "{name}: a bucket with no request has no entry"
        );
    }
}
