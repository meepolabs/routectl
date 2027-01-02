// The cache-hit share over groups that mix requests with no cache-read
// report, a reported zero and a positive read: the base is the summed prompt
// of the requests that reported a read, however the requests split into fine
// rows, buckets and slices. `include!`d into the `tests` module of
// `grouped_tests.rs` so the fixtures there stay in scope. All imports come
// from the host file -- do not add `use` lines here.

/// One request's `(input_tokens, cache_read)`.
type Prompt = (Option<i64>, Option<i64>);

const MISSING: Prompt = (Some(500), None);
const ZERO: Prompt = (Some(100), Some(0));
const HIT: Prompt = (Some(300), Some(600));
/// A stream whose every prompt count was zero records no input at all.
const ZERO_WITHOUT_INPUT: Prompt = (None, Some(0));
const HIT_WITHOUT_INPUT: Prompt = (None, Some(600));

/// 600 read over the 900-token prompt of [`HIT`].
const HIT_ALONE: Option<f64> = Some(600.0 * 100.0 / 900.0);

/// One row per request, 1 s apart from 0, on `upstreams` cycled in order.
fn share_db(requests: &[Prompt], upstreams: &[&'static str]) -> (TempDir, UsageDb) {
    let (dir, db) = open_db();
    let ids = ["a", "b", "c"];
    for (i, (input_tokens, cache_read)) in requests.iter().enumerate() {
        insert(
            &db,
            &Fixture {
                request_id: ids[i],
                ts_start: i as i64 * 1_000,
                upstream: Some(upstreams[i % upstreams.len()]),
                input_tokens: *input_tokens,
                cache_read: *cache_read,
                ..Fixture::default()
            },
        );
    }
    (dir, db)
}

fn assert_share(at: &str, got: Option<f64>, want: Option<f64>) {
    let same = match (got, want) {
        (Some(got), Some(want)) => (got - want).abs() < 1e-9,
        (got, want) => got == want,
    };
    assert!(same, "{at}: got {got:?}, want {want:?}");
}

#[test]
fn the_hit_share_base_is_the_prompt_of_the_requests_that_reported_a_read() {
    // Arrange: (case, requests, share)
    let cases: [(&str, Vec<Prompt>, Option<f64>); 8] = [
        (
            "missing, zero and hit",
            vec![MISSING, ZERO, HIT],
            Some(60.0),
        ),
        ("missing and zero", vec![MISSING, ZERO], Some(0.0)),
        ("missing and hit", vec![MISSING, HIT], HIT_ALONE),
        ("all missing", vec![MISSING; 3], None),
        ("all zero", vec![ZERO; 3], Some(0.0)),
        ("zero without input", vec![ZERO_WITHOUT_INPUT], None),
        (
            "zero without input, and hit",
            vec![ZERO_WITHOUT_INPUT, HIT],
            HIT_ALONE,
        ),
        ("hit without input", vec![HIT_WITHOUT_INPUT], Some(100.0)),
    ];
    let grains: [(&str, &[&str]); 2] = [
        ("one fine row", &["u1"]),
        ("a fine row per request", &["u1", "u2", "u3"]),
    ];
    for (name, requests, want) in cases {
        let reported = requests.iter().filter(|(_, read)| read.is_some()).count();
        for (grain, upstreams) in grains {
            let (_dir, mut db) = share_db(&requests, upstreams);
            for dim in GroupDim::ALL {
                let at = format!("{name}, {grain}, by {}", dim.as_str());

                // Act
                let result = query(&mut db, &spec(dim), unpriced, no_deadline()).expect("query");

                // Assert: every row shares its model, alias, provider and seat.
                assert_eq!(result.groups.len(), 1, "{at}");
                let group = &result.groups[0].metrics;
                assert_share(&at, group.cache_hit_pct, want);
                assert_share(&at, result.totals.cache_hit_pct, want);
                assert_eq!(group.cache_read_present, reported as i64, "{at}");
            }
        }
    }
}

#[test]
fn the_hit_share_is_the_same_read_as_one_slice_or_several() {
    // Arrange: one fine row, whose requests three slices read one each.
    let (_dir, mut db) = share_db(&[MISSING, ZERO, HIT], &["u1"]);
    let window = QuerySpec {
        to_ms: 3_000,
        ..spec(GroupDim::Model)
    };
    for slices in 1..=3 {
        // Act
        let result = read(&mut db, &window, &forced(slices));

        // Assert
        let at = format!("{slices} slices");
        assert_share(&at, group(&result, "m1").metrics.cache_hit_pct, Some(60.0));
        assert_share(&at, result.totals.cache_hit_pct, Some(60.0));
    }
}

#[test]
fn each_bucket_shares_over_its_own_reporting_requests() {
    // Arrange: one fine row over the window, its requests 1 s apart.
    let (_dir, mut db) = share_db(&[MISSING, ZERO, HIT], &["u1"]);
    // (bucket width, share per bucket)
    let grids = [
        (3_000, vec![Some(60.0)]),
        (2_000, vec![Some(0.0), HIT_ALONE]),
        (1_000, vec![None, Some(0.0), HIT_ALONE]),
    ];
    for (width_ms, shares) in grids {
        let bucketed = QuerySpec {
            to_ms: 3_000,
            bucket: Some(BucketSpec {
                width_ms,
                count: shares.len(),
            }),
            ..spec(GroupDim::Model)
        };
        for slices in 1..=3 {
            let at = format!("width {width_ms}, {slices} slices");

            // Act
            let result = read(&mut db, &bucketed, &forced(slices));

            // Assert: the window's own share does not follow its grid.
            assert_share(&at, result.totals.cache_hit_pct, Some(60.0));
            let buckets = result.series.expect("series").buckets;
            assert_eq!(buckets.len(), shares.len(), "{at}");
            for (bucket, want) in buckets.iter().zip(&shares) {
                let at = format!("{at}, from {}", bucket.start_ms);
                assert_share(&at, bucket.metrics.cache_hit_pct, *want);
            }
        }
    }
}
