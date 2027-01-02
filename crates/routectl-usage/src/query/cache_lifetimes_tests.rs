//! Tests for the both-era cache-write total and the per-lifetime write sums.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::*;
use crate::db::open;
use crate::query::{BucketSpec, GroupDim, QuerySpec, RowCost, aggregate, query};

/// One ledger row's cache-write columns plus the few keys a test varies.
#[derive(Clone, Copy)]
struct Writes {
    ts_start: i64,
    provider: &'static str,
    seat: Option<&'static str>,
    legacy_5m: Option<i64>,
    legacy_1h: Option<i64>,
    total: Option<i64>,
    split: Option<&'static str>,
    input: Option<i64>,
    cache_read: Option<i64>,
}

impl Default for Writes {
    fn default() -> Self {
        Self {
            ts_start: 100,
            provider: "pa",
            seat: None,
            legacy_5m: None,
            legacy_1h: None,
            total: None,
            split: None,
            input: None,
            cache_read: None,
        }
    }
}

fn open_db() -> (TempDir, UsageDb) {
    let dir = TempDir::new().expect("tempdir");
    let db = open(dir.path().join("usage.db")).expect("open");
    (dir, db)
}

fn seed(db: &UsageDb, rows: &[Writes]) {
    for (index, w) in rows.iter().enumerate() {
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, model, provider, upstream, stream, outcome, \
                 latency_ms, tool_count, msg_count, attempt_count, fallback_count, \
                 input_tokens, cache_read, cache_write_5m, cache_write_1h, \
                 cache_write_tokens, cache_write_lifetimes, seat) \
                 VALUES (?1, ?1, ?2, 'anthropic', 'req-model', 'al', 'm1', ?3, 'u1', 0, \
                 'ok', 10, 0, 0, 1, 0, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    w.ts_start,
                    format!("r{index}"),
                    w.provider,
                    w.input,
                    w.cache_read,
                    w.legacy_5m,
                    w.legacy_1h,
                    w.total,
                    w.split,
                    w.seat,
                ],
            )
            .expect("insert row");
    }
}

fn only_row(rows: &[AggRow]) -> &AggRow {
    assert_eq!(rows.len(), 1, "the fixture seeds one fine group");
    &rows[0]
}

fn lifetimes_of(row: &AggRow) -> &CacheWriteLifetimes {
    row.cache_write_lifetimes
        .as_ref()
        .expect("the priced read attaches lifetimes")
}

fn no_deadline() -> Instant {
    Instant::now() + Duration::from_mins(10)
}

fn spec(bucket: Option<BucketSpec>) -> QuerySpec {
    QuerySpec {
        from_ms: 0,
        to_ms: 10_000,
        group_by: GroupDim::Provider,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        bucket,
    }
}

fn legacy(legacy_5m: Option<i64>, legacy_1h: Option<i64>) -> Writes {
    Writes {
        legacy_5m,
        legacy_1h,
        ..Writes::default()
    }
}

fn new_era(total: i64, split: Option<&'static str>) -> Writes {
    Writes {
        total: Some(total),
        split,
        ..Writes::default()
    }
}

#[test]
fn mixed_era_total_sums_both_eras_and_counts_zero_but_not_absent() {
    // Arrange: every write shape the ledger holds, in one fine group.
    let (_dir, db) = open_db();
    seed(
        &db,
        &[
            legacy(Some(10), None),
            legacy(None, Some(20)),
            legacy(Some(3), Some(4)),
            legacy(Some(0), None),
            new_era(100, Some(r#"{"300":60,"3600":40}"#)),
            new_era(50, None),
            new_era(0, None),
            Writes::default(),
            Writes::default(),
        ],
    );

    // Act
    let row = only_row(&aggregate(&db, 0, 10_000).expect("aggregate")).clone();

    // Assert: legacy sums 10 + 20 + 7 + 0 plus new totals 100 + 50 + 0.
    assert_eq!(row.requests, 9);
    assert_eq!(row.cache_write_tokens, 187);
    // Seven reporting rows, two of them observed zeros; the two absent rows
    // are not counted.
    assert_eq!(row.cache_write_present, 7);
    // The legacy columns still describe the pre-total rows alone.
    assert_eq!(row.cache_write_5m, 13);
    assert_eq!(row.cache_write_1h, 24);
}

#[test]
fn total_expression_single_source_rows() {
    // (name, row, expected total, expected present)
    let cases = [
        ("new total", new_era(7, None), 7, 1),
        ("both legacy null and no total", Writes::default(), 0, 0),
        ("legacy 5m only", legacy(Some(3), None), 3, 1),
        ("legacy 1h only", legacy(None, Some(5)), 5, 1),
    ];
    for (name, writes, total, present) in cases {
        // Arrange
        let (_dir, db) = open_db();
        seed(&db, &[writes]);

        // Act
        let rows = aggregate(&db, 0, 10_000).expect("aggregate");

        // Assert
        let row = only_row(&rows);
        assert_eq!(row.cache_write_tokens, total, "{name}: total");
        assert_eq!(row.cache_write_present, present, "{name}: present");
    }
}

#[test]
fn hit_fraction_denominator_includes_new_era_write_total() {
    // Arrange: no uncached input, 1000 read from cache and 1000 written.
    let (_dir, mut db) = open_db();
    seed(
        &db,
        &[Writes {
            input: Some(0),
            cache_read: Some(1000),
            total: Some(1000),
            ..Writes::default()
        }],
    );

    // Act
    let result = query(
        &mut db,
        &spec(None),
        |_| RowCost::Unpriced(Vec::new()),
        no_deadline(),
    )
    .expect("query");

    // Assert
    let pct = result.totals.cache_hit_pct.expect("hit fraction present");
    assert!((pct - 50.0).abs() < 1e-9, "expected 50%, got {pct}");
}

/// One per-lifetime row: its name, the seeded rows, and the expected
/// lifetime sums, unknown remainder and invalid flag.
type LifetimeCase = (&'static str, Vec<Writes>, Vec<(u32, i64)>, i64, bool);

#[test]
fn per_lifetime_sums_single_source_rows() {
    // (name, rows, expected lifetimes, expected unknown, expected invalid)
    let cases: [LifetimeCase; 8] = [
        (
            "legacy columns merge as 300 and 3600",
            vec![legacy(Some(10), Some(20)), legacy(Some(5), None)],
            vec![(300, 15), (3600, 20)],
            0,
            false,
        ),
        (
            "json split summed per lifetime",
            vec![
                new_era(100, Some(r#"{"300":60,"1800":40}"#)),
                new_era(50, Some(r#"{"1800":50}"#)),
            ],
            vec![(300, 60), (1800, 90)],
            0,
            false,
        ),
        (
            "unknown remainder is total minus split sum over new rows",
            vec![
                new_era(100, Some(r#"{"300":70}"#)),
                new_era(40, None),
                new_era(0, None),
            ],
            vec![(300, 70)],
            70,
            false,
        ),
        (
            "a partial split leaves the uncovered writes unknown",
            vec![new_era(16017, Some(r#"{"3600":7445}"#))],
            vec![(3600, 7445)],
            8572,
            false,
        ),
        (
            "legacy and new eras merge into one lifetime",
            vec![legacy(Some(10), None), new_era(30, Some(r#"{"300":25}"#))],
            vec![(300, 35)],
            5,
            false,
        ),
        (
            "a reported zero lifetime is kept",
            vec![new_era(9, Some(r#"{"300":9,"3600":0}"#))],
            vec![(300, 9), (3600, 0)],
            0,
            false,
        ),
        (
            "unusable split entries fall into the unknown remainder",
            vec![new_era(
                100,
                Some(r#"{"300":10,"abc":20,"0":5,"0300":5,"60":"7","120":-3}"#),
            )],
            vec![(300, 10)],
            90,
            false,
        ),
        (
            "a split above its total flags the group invalid",
            vec![
                new_era(10, Some(r#"{"300":20}"#)),
                new_era(50, Some(r#"{"300":20}"#)),
            ],
            vec![(300, 40)],
            30,
            true,
        ),
    ];
    for (name, rows, expected, unknown, invalid) in cases {
        // Arrange
        let (_dir, db) = open_db();
        seed(&db, &rows);

        // Act
        let read = aggregate_with_cache_lifetimes(&db, 0, 10_000).expect("aggregate");

        // Assert
        let got = lifetimes_of(only_row(&read));
        let expected: BTreeMap<u32, i64> = expected.into_iter().collect();
        assert_eq!(got.tokens_by_lifetime, expected, "{name}: lifetimes");
        assert_eq!(got.unknown_tokens, unknown, "{name}: unknown");
        assert_eq!(got.invalid_split, invalid, "{name}: invalid");
    }
}

#[test]
fn invalid_split_flags_only_its_own_group() {
    // Arrange: one over-full split under provider pa, a valid one under pb.
    let (_dir, db) = open_db();
    seed(
        &db,
        &[
            Writes {
                provider: "pa",
                ..new_era(10, Some(r#"{"300":20}"#))
            },
            Writes {
                provider: "pb",
                ..new_era(20, Some(r#"{"300":20}"#))
            },
        ],
    );

    // Act
    let rows = aggregate_with_cache_lifetimes(&db, 0, 10_000).expect("aggregate");

    // Assert
    let by_provider = |p: &str| {
        lifetimes_of(
            rows.iter()
                .find(|r| r.key.provider.as_deref() == Some(p))
                .expect("group present"),
        )
        .clone()
    };
    assert!(by_provider("pa").invalid_split);
    assert!(!by_provider("pb").invalid_split);
}

#[test]
fn group_without_writes_gets_an_empty_lifetime_set() {
    // Arrange
    let (_dir, db) = open_db();
    seed(&db, &[Writes::default()]);

    // Act
    let rows = aggregate_with_cache_lifetimes(&db, 0, 10_000).expect("aggregate");

    // Assert
    assert_eq!(
        lifetimes_of(only_row(&rows)),
        &CacheWriteLifetimes::default()
    );
}

/// Every fine row the pricing closure saw, with its lifetimes.
fn priced_rows(db: &mut UsageDb, bucket: Option<BucketSpec>) -> Vec<AggRow> {
    let seen = RefCell::new(Vec::new());
    query(
        db,
        &spec(bucket),
        |row| {
            seen.borrow_mut().push(row.clone());
            RowCost::Unpriced(Vec::new())
        },
        no_deadline(),
    )
    .expect("query");
    seen.into_inner()
}

/// Sum lifetimes across `rows` per provider.
fn per_provider(rows: &[AggRow]) -> BTreeMap<String, CacheWriteLifetimes> {
    let mut out: BTreeMap<String, CacheWriteLifetimes> = BTreeMap::new();
    for row in rows {
        let acc = out
            .entry(row.key.provider.clone().unwrap_or_default())
            .or_default();
        let lifetimes = lifetimes_of(row);
        for (seconds, tokens) in &lifetimes.tokens_by_lifetime {
            acc.add_lifetime(*seconds, *tokens);
        }
        acc.unknown_tokens += lifetimes.unknown_tokens;
        acc.invalid_split |= lifetimes.invalid_split;
    }
    out
}

fn spread_fixture() -> Vec<Writes> {
    vec![
        Writes {
            ts_start: 100,
            ..legacy(Some(10), Some(1))
        },
        Writes {
            ts_start: 1_500,
            ..new_era(100, Some(r#"{"300":60,"1800":30}"#))
        },
        Writes {
            ts_start: 2_500,
            ..new_era(40, Some(r#"{"1800":40}"#))
        },
        Writes {
            ts_start: 2_600,
            ..new_era(25, None)
        },
        Writes {
            ts_start: 3_100,
            provider: "pb",
            ..new_era(8, Some(r#"{"3600":8}"#))
        },
        Writes {
            ts_start: 3_900,
            provider: "pb",
            ..legacy(Some(2), None)
        },
    ]
}

#[test]
fn query_attaches_lifetimes_to_every_priced_row() {
    // Arrange
    let (_dir, mut db) = open_db();
    seed(&db, &spread_fixture());

    // Act
    let rows = priced_rows(&mut db, None);

    // Assert: the hand-computed per-provider sums.
    let sums = per_provider(&rows);
    assert_eq!(
        sums["pa"].tokens_by_lifetime,
        BTreeMap::from([(300, 70), (1800, 70), (3600, 1)])
    );
    assert_eq!(sums["pa"].unknown_tokens, 35);
    assert_eq!(
        sums["pb"].tokens_by_lifetime,
        BTreeMap::from([(300, 2), (3600, 8)])
    );
    assert_eq!(sums["pb"].unknown_tokens, 0);
}

#[test]
fn series_bucket_lifetime_sums_reconcile_to_the_group_sums() {
    // Arrange: rows spread across four 1000 ms buckets and two groups.
    let (_dir, mut db) = open_db();
    seed(&db, &spread_fixture());

    // Act
    let unbucketed = priced_rows(&mut db, None);
    let bucketed = priced_rows(
        &mut db,
        Some(BucketSpec {
            width_ms: 1_000,
            count: 10,
        }),
    );

    // Assert: the bucketed path prices each row once per bucket and once over
    // the whole window, so what it priced is the window's lifetimes twice: the
    // per-bucket rows sum to them, and the window rows are them.
    assert!(
        bucketed.len() > 2 * unbucketed.len(),
        "the fixture must split a group across buckets"
    );
    let doubled: BTreeMap<String, CacheWriteLifetimes> = per_provider(&unbucketed)
        .into_iter()
        .map(|(provider, mut lifetimes)| {
            let once = lifetimes.clone();
            merge_lifetimes(&mut lifetimes, once);
            (provider, lifetimes)
        })
        .collect();
    assert_eq!(per_provider(&bucketed), doubled);
}

#[test]
fn each_seat_of_one_provider_gets_its_own_lifetimes_on_every_priced_read() {
    // Arrange: one provider writing under two seats, each with a positive
    // total and its own split.
    let (_dir, mut db) = open_db();
    seed(
        &db,
        &[
            Writes {
                seat: Some("pa"),
                ..new_era(30, Some(r#"{"300":30}"#))
            },
            Writes {
                seat: Some("pa#two"),
                ..new_era(70, Some(r#"{"3600":50}"#))
            },
        ],
    );
    let expected = BTreeMap::from([
        (
            Some("pa".to_string()),
            CacheWriteLifetimes {
                tokens_by_lifetime: BTreeMap::from([(300, 30)]),
                unknown_tokens: 0,
                invalid_split: false,
            },
        ),
        (
            Some("pa#two".to_string()),
            CacheWriteLifetimes {
                tokens_by_lifetime: BTreeMap::from([(3600, 50)]),
                unknown_tokens: 20,
                invalid_split: false,
            },
        ),
    ]);

    // Act
    let reads = priced_reads(&mut db);

    // Assert: two fine rows, each carrying only its own seat's writes.
    for (path, read) in reads {
        let by_seat: BTreeMap<Option<String>, CacheWriteLifetimes> = read
            .iter()
            .map(|row| (row.key.seat.clone(), lifetimes_of(row).clone()))
            .collect();
        assert_eq!(read.len(), 2, "{path}: one fine row per seat");
        assert_eq!(by_seat, expected, "{path}");
    }
}

/// One legacy-only group: its name, the seeded rows, and the expected
/// lifetime sums.
type LegacyOnlyCase = (&'static str, Vec<Writes>, Vec<(u32, i64)>);

/// One row per fine group of `rows`, in first-seen order. Every row of a group
/// must carry the same lifetimes: on a one-bucket grid the bucket and the
/// window hold the same ledger rows, so the two prices of a group see the same
/// writes.
fn one_per_group(rows: Vec<AggRow>) -> Vec<AggRow> {
    let mut out: Vec<AggRow> = Vec::new();
    for row in rows {
        match out.iter().find(|seen| seen.key == row.key) {
            Some(seen) => assert_eq!(
                lifetimes_of(seen),
                lifetimes_of(&row),
                "one group's bucket and window rows disagree"
            ),
            None => out.push(row),
        }
    }
    out
}

/// One ledger read through every priced path: the
/// unbucketed and bucketed query, and the priced aggregate.
fn priced_reads(db: &mut UsageDb) -> [(&'static str, Vec<AggRow>); 3] {
    let one_bucket = BucketSpec {
        width_ms: 10_000,
        count: 1,
    };
    [
        ("query", priced_rows(db, None)),
        ("series", one_per_group(priced_rows(db, Some(one_bucket)))),
        (
            "aggregate",
            aggregate_with_cache_lifetimes(db, 0, 10_000).expect("aggregate"),
        ),
    ]
}

#[test]
fn legacy_only_group_gets_its_lifetimes_on_every_priced_read() {
    // (name, rows with no write total, expected lifetimes)
    let cases: [LegacyOnlyCase; 4] = [
        (
            "both legacy columns",
            vec![legacy(Some(10), Some(20)), legacy(Some(5), None)],
            vec![(300, 15), (3600, 20)],
        ),
        (
            "5-minute column only",
            vec![legacy(Some(7), None)],
            vec![(300, 7)],
        ),
        (
            "1-hour column only",
            vec![legacy(None, Some(9))],
            vec![(3600, 9)],
        ),
        (
            "a reported legacy zero is kept",
            vec![legacy(Some(0), None), Writes::default()],
            vec![(300, 0)],
        ),
    ];
    for (name, rows, expected) in cases {
        // Arrange
        let (_dir, mut db) = open_db();
        seed(&db, &rows);
        let expected = CacheWriteLifetimes {
            tokens_by_lifetime: expected.into_iter().collect(),
            unknown_tokens: 0,
            invalid_split: false,
        };

        // Act
        let reads = priced_reads(&mut db);

        // Assert
        for (path, read) in reads {
            assert_eq!(lifetimes_of(only_row(&read)), &expected, "{name}: {path}");
        }
    }
}

#[test]
fn aggregate_reads_no_lifetime_split() {
    // Arrange: a row whose split the priced read would report.
    let (_dir, db) = open_db();
    seed(&db, &[new_era(10, Some(r#"{"300":10}"#))]);

    // Act
    let rows = aggregate(&db, 0, 10_000).expect("aggregate");

    // Assert: the unpriced read neither attaches a split nor names the split
    // column in its statement.
    assert_eq!(only_row(&rows).cache_write_lifetimes, None);
    assert!(!super::super::aggregate::AGG_SQL.contains("cache_write_lifetimes"));
}

/// One malformed-split row: its name, the split beside a total of 100, and
/// the lifetimes that still count.
type MalformedSplitCase = (&'static str, &'static str, Vec<(u32, i64)>);

#[test]
fn malformed_split_entries_leave_their_tokens_unknown() {
    // (name, split beside a total of 100, expected lifetimes)
    let cases: [MalformedSplitCase; 8] = [
        (
            "boolean value",
            r#"{"300":true,"3600":10}"#,
            vec![(3600, 10)],
        ),
        (
            "float value",
            r#"{"300":1.5e1,"3600":10}"#,
            vec![(3600, 10)],
        ),
        ("array split", "[4,7]", vec![]),
        ("scalar split", "7", vec![]),
        ("malformed text", r#"{"300":"#, vec![]),
        (
            "negative value",
            r#"{"300":-5,"3600":10}"#,
            vec![(3600, 10)],
        ),
        (
            "non-decimal key",
            r#"{"5m":20,"3600":10}"#,
            vec![(3600, 10)],
        ),
        (
            "integer above i64",
            r#"{"300":99999999999999999999}"#,
            vec![],
        ),
    ];
    for (name, split, expected) in cases {
        // Arrange
        let (_dir, db) = open_db();
        seed(&db, &[new_era(100, Some(split))]);

        // Act
        let read = aggregate_with_cache_lifetimes(&db, 0, 10_000).expect("aggregate");

        // Assert: only the well-formed entries count; the rest of the total
        // is unknown and the row stays priceable.
        let got = lifetimes_of(only_row(&read));
        let counted: i64 = expected.iter().map(|(_, tokens)| tokens).sum();
        let expected: BTreeMap<u32, i64> = expected.into_iter().collect();
        assert_eq!(got.tokens_by_lifetime, expected, "{name}: lifetimes");
        assert_eq!(got.unknown_tokens, 100 - counted, "{name}: unknown");
        assert!(!got.invalid_split, "{name}: invalid");
    }
}

fn query_plan(db: &UsageDb, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    db.conn()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("prepare explain")
        .query_map(params, |row| row.get::<_, String>(3))
        .expect("query explain")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect explain")
}

/// Both lifetime statements must be one search of the covering index, and
/// leave the split JSON to the per-row fold.
#[test]
fn lifetime_statements_are_one_search_of_the_covering_index() {
    // Arrange: a migrated database with rows of every era.
    let (_dir, db) = open_db();
    seed(&db, &spread_fixture());
    let none = None::<&str>;
    let cases: [(&str, &str, Vec<&dyn rusqlite::ToSql>); 2] = [
        (
            "unbucketed",
            CACHE_LIFETIMES_SQL,
            vec![&0_i64, &10_000_i64, &none, &none, &i64::MAX, &none],
        ),
        (
            "bucketed",
            CACHE_LIFETIMES_BUCKETED_SQL,
            vec![
                &0_i64,
                &10_000_i64,
                &none,
                &none,
                &i64::MAX,
                &none,
                &1_000_i64,
                &0_i64,
            ],
        ),
    ];
    for (name, sql, params) in cases {
        // Act
        let plan = query_plan(&db, sql, &params);

        // Assert: one indexed read, and no grouping or JSON expansion in SQL.
        assert_eq!(
            plan,
            vec![
                "SEARCH requests USING COVERING INDEX idx_requests_agg \
                 (ts_start>? AND ts_start<?)"
                    .to_string()
            ],
            "{name}: plan"
        );
    }
}

#[test]
fn rows_with_a_zero_write_total_are_not_read() {
    // (name, rows, expected lifetimes, expected unknown, expected invalid)
    let cases: [LifetimeCase; 3] = [
        (
            "a group of zero totals lists no lifetimes",
            vec![
                new_era(0, Some(r#"{"300":0,"3600":0}"#)),
                new_era(0, Some(r#"{"1800":0}"#)),
                new_era(0, None),
            ],
            vec![],
            0,
            false,
        ),
        (
            "a zero total beside a positive one adds no lifetime",
            vec![
                new_era(0, Some(r#"{"3600":0}"#)),
                new_era(10, Some(r#"{"300":10}"#)),
            ],
            vec![(300, 10)],
            0,
            false,
        ),
        (
            "a zero total with a split above it is skipped, not flagged",
            vec![new_era(0, Some(r#"{"300":5}"#))],
            vec![],
            0,
            false,
        ),
    ];
    for (name, rows, expected, unknown, invalid) in cases {
        // Arrange
        let (_dir, mut db) = open_db();
        seed(&db, &rows);

        // Act
        let reads = priced_reads(&mut db);

        // Assert: every priced path agrees.
        let expected = CacheWriteLifetimes {
            tokens_by_lifetime: expected.into_iter().collect(),
            unknown_tokens: unknown,
            invalid_split: invalid,
        };
        for (path, read) in reads {
            assert_eq!(lifetimes_of(only_row(&read)), &expected, "{name}: {path}");
        }
    }
}

#[test]
fn lifetime_statements_select_exactly_the_rows_with_a_positive_write_total() {
    use rusqlite::types::Value;

    // (name, value written, type it is stored as, selected). The column turns
    // a number it can hold exactly as an integer into one; text and blobs sort
    // above every number.
    let text = |s: &str| Value::Text(s.to_owned());
    let cases: [(&str, Value, &str, bool); 15] = [
        ("null", Value::Null, "null", false),
        ("zero", Value::Integer(0), "integer", false),
        ("positive", Value::Integer(7), "integer", true),
        ("negative", Value::Integer(-7), "integer", false),
        ("positive real", Value::Real(0.5), "real", true),
        ("negative real", Value::Real(-0.5), "real", false),
        ("whole real", Value::Real(2.0), "integer", true),
        ("positive numeric text", text("12"), "integer", true),
        ("fractional numeric text", text("0.5"), "real", true),
        ("zero text", text("0"), "integer", false),
        ("negative numeric text", text("-12"), "integer", false),
        ("other text", text("many"), "text", true),
        ("empty text", text(""), "text", true),
        ("blob", Value::Blob(b"0".to_vec()), "blob", true),
        ("empty blob", Value::Blob(Vec::new()), "blob", true),
    ];

    // Arrange: each row carries its name in the split column.
    let (_dir, db) = open_db();
    let rows: Vec<Writes> = cases.iter().map(|c| new_era(1, Some(c.0))).collect();
    seed(&db, &rows);
    for (name, value, stored_as, _) in &cases {
        let stored: String = db
            .conn()
            .query_row(
                "UPDATE requests SET cache_write_tokens = ?1 WHERE cache_write_lifetimes = ?2 \
                 RETURNING typeof(cache_write_tokens)",
                rusqlite::params![value, name],
                |row| row.get(0),
            )
            .expect("store value");
        assert_eq!(stored, *stored_as, "{name}: stored type");
    }
    let names = |sql: &str, params: &[&dyn rusqlite::ToSql], column: usize| {
        let mut names = db
            .conn()
            .prepare(sql)
            .expect("prepare")
            .query_map(params, |row| row.get::<_, String>(column))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("names");
        names.sort();
        names
    };
    let window = ReadWindow {
        from_ms: 0,
        to_ms: 10_000,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        grain: Grain::Base,
        watermark: i64::MAX,
        anchor_ms: 0,
    };

    // Act
    let split = GROUP_KEY_COLUMNS + 2;
    let unbucketed = names(CACHE_LIFETIMES_SQL, &window.params(), split);
    let bucketed = names(
        CACHE_LIFETIMES_BUCKETED_SQL,
        &window.bucketed_params(&1_000),
        split,
    );

    // Assert
    let mut selected: Vec<&str> = cases.iter().filter(|c| c.3).map(|c| c.0).collect();
    selected.sort_unstable();
    let plain = names(
        "SELECT cache_write_lifetimes FROM requests WHERE cache_write_tokens > 0",
        &[],
        0,
    );
    assert_eq!(plain, selected, "the plain predicate");
    assert_eq!(unbucketed, plain, "unbucketed");
    assert_eq!(bucketed, plain, "bucketed");
}

/// One stored split: its name, the text, and the entries that count.
type SplitParseCase = (&'static str, &'static str, Vec<(u32, i64)>);

#[test]
fn split_parse_single_source_rows() {
    // (name, stored split, expected counting entries)
    let cases: [SplitParseCase; 9] = [
        (
            "canonical object",
            r#"{"300":5,"3600":0}"#,
            vec![(300, 5), (3600, 0)],
        ),
        (
            "repeated key counts each time",
            r#"{"300":5,"300":2}"#,
            vec![(300, 5), (300, 2)],
        ),
        (
            "nested value ignored",
            r#"{"300":{"a":1},"60":[1,2],"90":null,"120":3}"#,
            vec![(120, 3)],
        ),
        ("leading zero key ignored", r#"{"0300":5,"0":1}"#, vec![]),
        (
            "key past u32 ignored",
            r#"{"4294967296":5,"4294967295":1}"#,
            vec![(4_294_967_295, 1)],
        ),
        (
            "i64 max counts",
            r#"{"300":9223372036854775807}"#,
            vec![(300, i64::MAX)],
        ),
        (
            "whitespace around tokens",
            " { \"300\" : 4 } ",
            vec![(300, 4)],
        ),
        ("trailing garbage drops the split", r#"{"300":4}x"#, vec![]),
        ("empty text", "", vec![]),
    ];
    for (name, split, expected) in cases {
        assert_eq!(parse_split(split.as_bytes()), expected, "{name}");
    }
}
