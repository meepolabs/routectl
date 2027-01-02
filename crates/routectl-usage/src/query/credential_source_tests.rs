//! Tests for the credential source decided from row evidence, and for every
//! keyed read splitting by it.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::CredentialSource::{ClientProvided, ConfiguredCredential, ManagedLogin, Unknown};
use super::*;
use crate::db::{UsageDb, open};
use crate::query::aggregate::{BucketedFineRow, Grain, ReadWindow, read_fine_rows};
use crate::query::cache_lifetimes::{LifetimesByRow, attach_all};
use crate::query::deadline::ReadLimit;
use crate::query::grouped::query_with;
use crate::query::slices::{ReadPlan, read_merged};
use crate::query::{
    AggRow, BucketSpec, CacheWriteLifetimes, GroupDim, QueryError, QueryMetrics, QuerySpec,
    RowCost, aggregate, aggregate_with_cache_lifetimes, errors_by_class,
};

const FORWARDED: &str = r#"{"credential_source":"forwarded"}"#;
const INFERENCE: Option<&str> = Some("inference");
const WINDOW_MS: i64 = 40_000;
const SLICES: i64 = 4;
const SLICE_MS: i64 = WINDOW_MS / SLICES;

/// One ledger row: the evidence columns, and the usage a test reads back.
#[derive(Clone)]
struct Evidence {
    ts_start: i64,
    alias: &'static str,
    model: &'static str,
    provider: Option<&'static str>,
    seat: Option<&'static str>,
    operation: Option<&'static str>,
    extra: Option<&'static str>,
    attempt_count: i64,
    outcome: &'static str,
    resolved_class: Option<&'static str>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    reasoning_tokens: Option<i64>,
    cache_read: Option<i64>,
    cache_write_5m: Option<i64>,
    cache_write_1h: Option<i64>,
    cache_write_tokens: Option<i64>,
    cache_write_lifetimes: Option<String>,
}

/// A dispatched row with no other evidence and no usage: what an older version
/// wrote for a seatless request.
impl Default for Evidence {
    fn default() -> Self {
        Self {
            ts_start: 100,
            alias: "al",
            model: "m1",
            provider: Some("pa"),
            seat: None,
            operation: None,
            extra: None,
            attempt_count: 1,
            outcome: "ok",
            resolved_class: None,
            input_tokens: None,
            output_tokens: None,
            reasoning_tokens: None,
            cache_read: None,
            cache_write_5m: None,
            cache_write_1h: None,
            cache_write_tokens: None,
            cache_write_lifetimes: None,
        }
    }
}

fn ledger(rows: &[Evidence]) -> (TempDir, UsageDb) {
    let dir = TempDir::new().expect("tempdir");
    let db = open(dir.path().join("usage.db")).expect("open");
    for (index, row) in rows.iter().enumerate() {
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, model, provider, upstream, seat, operation, extra, \
                 attempt_count, fallback_count, outcome, resolved_class, stream, latency_ms, \
                 tool_count, msg_count, input_tokens, output_tokens, reasoning_tokens, \
                 cache_read, cache_write_5m, cache_write_1h, cache_write_tokens, \
                 cache_write_lifetimes) \
                 VALUES (?1, ?1, ?2, 'anthropic', ?3, ?4, ?3, ?5, 'u1', ?6, ?7, ?8, ?9, 0, ?10, \
                 ?11, 0, 10, 0, 1, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                rusqlite::params![
                    row.ts_start,
                    format!("r{index}"),
                    row.model,
                    row.alias,
                    row.provider,
                    row.seat,
                    row.operation,
                    row.extra,
                    row.attempt_count,
                    row.outcome,
                    row.resolved_class,
                    row.input_tokens,
                    row.output_tokens,
                    row.reasoning_tokens,
                    row.cache_read,
                    row.cache_write_5m,
                    row.cache_write_1h,
                    row.cache_write_tokens,
                    row.cache_write_lifetimes,
                ],
            )
            .expect("insert row");
    }
    (dir, db)
}

fn fine_rows(db: &UsageDb) -> Result<Vec<BucketedFineRow>, QueryError> {
    let window = ReadWindow {
        from_ms: 0,
        to_ms: WINDOW_MS,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        grain: Grain::Base,
        watermark: i64::MAX,
        anchor_ms: 0,
    };
    let tx = db.conn().unchecked_transaction().expect("begin read");
    read_fine_rows(&tx, &window, None, &ReadLimit::unbounded())
}

/// Leave the statements to read the evidence from the rows themselves.
fn drop_covering_index(db: &UsageDb) {
    db.conn()
        .execute_batch("DROP INDEX idx_requests_agg")
        .expect("drop the index");
}

fn spec(bucket: Option<BucketSpec>) -> QuerySpec {
    QuerySpec {
        from_ms: 0,
        to_ms: WINDOW_MS,
        group_by: GroupDim::Provider,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        bucket,
    }
}

fn limit() -> ReadLimit {
    ReadLimit::from(Instant::now() + Duration::from_mins(10))
}

const fn forced(slices: usize) -> ReadPlan<'static> {
    ReadPlan {
        slices: Some(slices),
        watermark: None,
        open_slice: None,
    }
}

/// Every way the grouped read is run: slice count and bucket grid. The second
/// grid's buckets are cut by the slice edges.
fn read_shapes() -> Vec<(String, usize, Option<BucketSpec>)> {
    let grids = [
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
    let mut out = Vec::new();
    for slices in [1, 4] {
        for bucket in grids {
            let width = bucket.map(|b| b.width_ms);
            out.push((
                format!("{slices} slices, buckets {width:?}"),
                slices,
                bucket,
            ));
        }
    }
    out
}

#[test]
fn each_row_gets_the_source_its_own_evidence_states() {
    let served = |alias, seat, operation, extra| Evidence {
        alias,
        seat,
        operation,
        extra,
        ..Evidence::default()
    };
    let never_attempted = |alias| Evidence {
        attempt_count: 0,
        ..served(alias, Some("pa"), INFERENCE, None)
    };
    let never_dispatched = |alias| Evidence {
        provider: None,
        ..served(alias, None, INFERENCE, None)
    };
    // Each row's alias names its case.
    let cases = [
        (
            served("login", Some("pa"), INFERENCE, None),
            Some(ManagedLogin),
        ),
        (
            served("login without operation", Some("pa"), None, None),
            Some(ManagedLogin),
        ),
        (
            served(
                "login beside the marker",
                Some("pa"),
                INFERENCE,
                Some(FORWARDED),
            ),
            Some(ManagedLogin),
        ),
        (
            served("key", None, INFERENCE, None),
            Some(ConfiguredCredential),
        ),
        (
            served("client", None, INFERENCE, Some(FORWARDED)),
            Some(ClientProvided),
        ),
        (
            served("client without operation", None, None, Some(FORWARDED)),
            Some(ClientProvided),
        ),
        (served("legacy", None, None, None), Some(Unknown)),
        (
            served("malformed extra", None, INFERENCE, Some(r#"{"cred"#)),
            Some(ConfiguredCredential),
        ),
        (
            served(
                "malformed extra without operation",
                None,
                None,
                Some(r#"{"cred"#),
            ),
            Some(Unknown),
        ),
        (
            served(
                "unrecognized marker",
                None,
                INFERENCE,
                Some(r#"{"credential_source":"borrowed"}"#),
            ),
            Some(ConfiguredCredential),
        ),
        (
            served(
                "non-text marker",
                None,
                INFERENCE,
                Some(r#"{"credential_source":["forwarded"]}"#),
            ),
            Some(ConfiguredCredential),
        ),
        (
            served(
                "marker value under another key",
                None,
                INFERENCE,
                Some(r#"{"note":"forwarded"}"#),
            ),
            Some(ConfiguredCredential),
        ),
        (
            served("empty extra", None, INFERENCE, Some("")),
            Some(ConfiguredCredential),
        ),
        (
            served("null extra", None, INFERENCE, Some("null")),
            Some(ConfiguredCredential),
        ),
        (
            served("number extra", None, INFERENCE, Some("7")),
            Some(ConfiguredCredential),
        ),
        (
            served("text extra", None, INFERENCE, Some(r#""forwarded""#)),
            Some(ConfiguredCredential),
        ),
        (
            served("array extra", None, INFERENCE, Some(r#"["forwarded"]"#)),
            Some(ConfiguredCredential),
        ),
        (
            served(
                "null marker",
                None,
                INFERENCE,
                Some(r#"{"credential_source":null}"#),
            ),
            Some(ConfiguredCredential),
        ),
        (
            served(
                "number marker",
                None,
                INFERENCE,
                Some(r#"{"credential_source":7}"#),
            ),
            Some(ConfiguredCredential),
        ),
        (
            served(
                "object marker",
                None,
                INFERENCE,
                Some(r#"{"credential_source":{"a":"forwarded"}}"#),
            ),
            Some(ConfiguredCredential),
        ),
        (
            served(
                "marker in another case",
                None,
                INFERENCE,
                Some(r#"{"credential_source":"Forwarded"}"#),
            ),
            Some(ConfiguredCredential),
        ),
        (never_attempted("no attempt"), None),
        (
            Evidence {
                input_tokens: Some(0),
                cache_write_tokens: Some(0),
                ..never_attempted("no attempt, zero usage reported")
            },
            None,
        ),
        (
            Evidence {
                input_tokens: Some(1),
                ..never_attempted("no attempt, input")
            },
            Some(Unknown),
        ),
        (
            Evidence {
                output_tokens: Some(1),
                ..never_attempted("no attempt, output")
            },
            Some(Unknown),
        ),
        (
            Evidence {
                reasoning_tokens: Some(1),
                ..never_attempted("no attempt, reasoning")
            },
            Some(Unknown),
        ),
        (
            Evidence {
                cache_read: Some(1),
                ..never_attempted("no attempt, cache read")
            },
            Some(Unknown),
        ),
        (
            Evidence {
                cache_write_tokens: Some(1),
                ..never_attempted("no attempt, cache write")
            },
            Some(Unknown),
        ),
        (
            Evidence {
                cache_write_5m: Some(1),
                ..never_attempted("no attempt, 5-minute write")
            },
            Some(Unknown),
        ),
        (
            Evidence {
                cache_write_1h: Some(1),
                ..never_attempted("no attempt, 1-hour write")
            },
            Some(Unknown),
        ),
        (never_dispatched("no provider"), None),
        (
            Evidence {
                input_tokens: Some(1),
                ..never_dispatched("no provider, input")
            },
            Some(Unknown),
        ),
    ];
    // Arrange: every case in one ledger, so a value that fails the statement
    // fails it for all of them.
    let rows: Vec<Evidence> = cases.iter().map(|(row, _)| row.clone()).collect();
    let (_dir, db) = ledger(&rows);
    let expected: BTreeMap<String, Option<CredentialSource>> = cases
        .iter()
        .map(|(row, source)| (row.alias.to_string(), *source))
        .collect();

    for indexed in [true, false] {
        if !indexed {
            drop_covering_index(&db);
        }

        // Act
        let read = fine_rows(&db);

        // Assert
        assert!(read.is_ok(), "the read failed: {:?}", read.err());
        let sources: BTreeMap<String, Option<CredentialSource>> = read
            .into_iter()
            .flatten()
            .map(|(row, _)| (row.agg.key.alias, row.agg.key.source))
            .collect();
        assert_eq!(sources, expected, "covering index: {indexed}");
    }
}

/// The traffic of one source in [`mixed_ledger`], per slice of the window: one
/// success, and `errors` failures each writing `write` cached tokens.
struct Traffic {
    source: CredentialSource,
    seat: Option<&'static str>,
    operation: Option<&'static str>,
    extra: Option<&'static str>,
    input: i64,
    cache_read: i64,
    errors: i64,
    write: i64,
}

/// Four sources under one provider name. Three have no seat, so nothing but
/// the source tells them apart. Every figure differs between sources.
const MIXED: [Traffic; 4] = [
    Traffic {
        source: ManagedLogin,
        seat: Some("pa"),
        operation: INFERENCE,
        extra: None,
        input: 75,
        cache_read: 150,
        errors: 1,
        write: 1_000,
    },
    Traffic {
        source: ConfiguredCredential,
        seat: None,
        operation: INFERENCE,
        extra: None,
        input: 50,
        cache_read: 50,
        errors: 2,
        write: 100,
    },
    Traffic {
        source: ClientProvided,
        seat: None,
        operation: INFERENCE,
        extra: Some(FORWARDED),
        input: 25,
        cache_read: 0,
        errors: 3,
        write: 10,
    },
    Traffic {
        source: Unknown,
        seat: None,
        operation: None,
        extra: None,
        input: 100,
        cache_read: 300,
        errors: 4,
        write: 1,
    },
];

fn mixed_ledger() -> (TempDir, UsageDb) {
    let mut rows = Vec::new();
    for slice in 0..SLICES {
        for traffic in &MIXED {
            let base = Evidence {
                ts_start: slice * SLICE_MS + 100,
                seat: traffic.seat,
                operation: traffic.operation,
                extra: traffic.extra,
                ..Evidence::default()
            };
            rows.push(Evidence {
                input_tokens: Some(traffic.input),
                cache_read: Some(traffic.cache_read),
                ..base.clone()
            });
            for error in 0..traffic.errors {
                rows.push(Evidence {
                    ts_start: base.ts_start + 1_500 * (error + 1),
                    outcome: "upstream_error",
                    resolved_class: Some("timeout"),
                    cache_write_tokens: Some(traffic.write),
                    cache_write_lifetimes: Some(format!(r#"{{"300":{}}}"#, traffic.write)),
                    ..base.clone()
                });
            }
        }
    }
    ledger(&rows)
}

/// What a read reports for one source over the whole window.
#[derive(Debug, Default, PartialEq, Eq)]
struct Figures {
    requests: i64,
    errors: i64,
    input: i64,
    cache_read: i64,
    /// The prompt the cache-hit share divides by.
    hit_base: i64,
    writes_300s: i64,
    timeouts: i64,
}

type BySource = BTreeMap<Option<CredentialSource>, Figures>;

/// Each source's own figures. The hit shares they give are 600 of 900 for the
/// login, 200 of 400 for the key, 0 of 100 for the client and 1200 of 1600 for
/// the unknown rows.
fn mixed_figures() -> BySource {
    MIXED
        .iter()
        .map(|t| {
            let figures = Figures {
                requests: SLICES * (1 + t.errors),
                errors: SLICES * t.errors,
                input: SLICES * t.input,
                cache_read: SLICES * t.cache_read,
                hit_base: SLICES * (t.input + t.cache_read),
                writes_300s: SLICES * t.errors * t.write,
                timeouts: SLICES * t.errors,
            };
            (Some(t.source), figures)
        })
        .collect()
}

fn writes_300s(lifetimes: &CacheWriteLifetimes) -> i64 {
    lifetimes
        .tokens_by_lifetime
        .get(&300)
        .copied()
        .unwrap_or_default()
}

#[test]
fn every_statement_splits_one_provider_name_by_source() {
    // Arrange
    let (_dir, db) = mixed_ledger();

    for (shape, slices, bucket) in read_shapes() {
        // Act
        let read =
            read_merged(&db, &spec(bucket), &limit(), &forced(slices)).expect("grouped read");

        // Assert: the aggregate, lifetime and class statements each give each
        // source its own figures.
        let row_keys: HashSet<_> = read
            .rows
            .iter()
            .map(|(row, bucket)| (row.agg.key.clone(), *bucket))
            .collect();
        assert_eq!(row_keys.len(), read.rows.len(), "{shape}: one row per key");
        let mut by_source = BySource::new();
        for (row, _) in &read.rows {
            let figures = by_source.entry(row.agg.key.source).or_default();
            figures.requests += row.agg.requests;
            figures.errors += row.agg.errors;
            figures.input += row.agg.input_tokens;
            figures.cache_read += row.agg.cache_read_billed;
            figures.hit_base += row.cache_hit_base;
        }
        for (key, lifetimes) in &read.lifetimes {
            by_source.entry(key.0.source).or_default().writes_300s += writes_300s(lifetimes);
        }
        for (key, classes) in &read.classes {
            by_source.entry(key.0.source).or_default().timeouts += classes["timeout"];
        }
        assert_eq!(by_source, mixed_figures(), "{shape}");
        assert!(
            read.lifetimes.keys().all(|key| row_keys.contains(key)),
            "{shape}: every lifetime entry belongs to a fine row"
        );
        assert!(
            read.classes.keys().all(|key| row_keys.contains(key)),
            "{shape}: every class entry belongs to a fine row"
        );
        if bucket.is_none() {
            assert_eq!(read.rows.len(), MIXED.len(), "{shape}: one row per source");
        }
    }
}

/// The input and 300-second writes of `rows` per source.
fn priced_by_source(rows: &[AggRow]) -> BTreeMap<Option<CredentialSource>, (i64, i64)> {
    let mut out = BTreeMap::new();
    for row in rows {
        let lifetimes = row.cache_write_lifetimes.as_ref().expect("attached");
        let seen: &mut (i64, i64) = out.entry(row.key.source).or_default();
        seen.0 += row.input_tokens;
        seen.1 += writes_300s(lifetimes);
    }
    out
}

#[test]
fn every_priced_row_holds_one_source_with_its_own_writes() {
    // Arrange
    let (_dir, mut db) = mixed_ledger();
    let expected: BTreeMap<Option<CredentialSource>, (i64, i64)> = mixed_figures()
        .into_iter()
        .map(|(source, figures)| (source, (figures.input, figures.writes_300s)))
        .collect();

    // Act
    let aggregated = aggregate_with_cache_lifetimes(&db, 0, WINDOW_MS).expect("aggregate");

    // Assert
    assert_eq!(aggregated.len(), MIXED.len());
    assert_eq!(priced_by_source(&aggregated), expected);

    for (shape, slices, bucket) in read_shapes() {
        // Act
        let priced = RefCell::new(Vec::new());
        let price = |row: &AggRow| {
            priced.borrow_mut().push(row.clone());
            RowCost::Priced(0.0)
        };
        let result =
            query_with(&mut db, &spec(bucket), price, limit(), &forced(slices)).expect("query");

        // Assert: the window's rows are priced after any bucket's, and the
        // class counts still add up under the one provider.
        let priced = priced.into_inner();
        let window = &priced[priced.len() - MIXED.len()..];
        assert_eq!(priced_by_source(window), expected, "{shape}");
        assert_eq!(result.groups.len(), 1, "{shape}");
        assert_eq!(
            result.totals.errors_by_class,
            BTreeMap::from([("timeout".to_string(), 40)]),
            "{shape}"
        );
    }
}

#[test]
fn the_unsplit_reads_report_no_source_and_the_sum_of_every_source() {
    // Arrange
    let (_dir, db) = mixed_ledger();
    let mut expected: BTreeMap<Option<String>, (i64, i64, i64)> = BTreeMap::new();
    for traffic in &MIXED {
        let figures = &mixed_figures()[&Some(traffic.source)];
        let seat = expected
            .entry(traffic.seat.map(str::to_string))
            .or_default();
        seat.0 += figures.requests;
        seat.1 += figures.input;
        seat.2 += figures.timeouts;
    }

    // Act
    let rows = aggregate(&db, 0, WINDOW_MS).expect("aggregate");
    let classes = errors_by_class(&db, 0, WINDOW_MS).expect("errors by class");

    // Assert: one row per seat, and each class row under the key of its row.
    assert!(rows.iter().all(|row| row.key.source.is_none()));
    assert_eq!(classes.len(), rows.len());
    let read: BTreeMap<Option<String>, (i64, i64, i64)> = rows
        .iter()
        .map(|row| {
            let timeouts = classes
                .iter()
                .filter(|(key, _, _)| *key == row.key)
                .map(|(_, _, count)| count)
                .sum();
            (
                row.key.seat.clone(),
                (row.requests, row.input_tokens, timeouts),
            )
        })
        .collect();
    assert_eq!(rows.len(), read.len());
    assert_eq!(read, expected);
}

#[test]
fn merged_rows_are_ordered_by_source_within_a_key() {
    // Arrange: six keys, each with the four sources a seatless row can have,
    // in every slice.
    let models = ["m1", "m2", "m3", "m4", "m5", "m6"];
    let sources = [
        (None, 0, None, None),
        (Some(ConfiguredCredential), 1, INFERENCE, None),
        (Some(ClientProvided), 1, INFERENCE, Some(FORWARDED)),
        (Some(Unknown), 1, None, None),
    ];
    let mut rows = Vec::new();
    for slice in 0..SLICES {
        for model in models {
            for (_, attempt_count, operation, extra) in sources {
                rows.push(Evidence {
                    ts_start: slice * SLICE_MS + 100,
                    model,
                    attempt_count,
                    operation,
                    extra,
                    ..Evidence::default()
                });
            }
        }
    }
    let (_dir, db) = ledger(&rows);
    let expected: Vec<(String, Option<CredentialSource>)> = models
        .iter()
        .flat_map(|model| sources.map(|(source, ..)| ((*model).to_string(), source)))
        .collect();

    for slices in [1, 4] {
        // Act
        let read = read_merged(&db, &spec(None), &limit(), &forced(slices)).expect("grouped read");

        // Assert
        let order: Vec<(String, Option<CredentialSource>)> = read
            .rows
            .into_iter()
            .map(|(row, _)| (row.agg.key.model.unwrap_or_default(), row.agg.key.source))
            .collect();
        assert_eq!(order, expected, "{slices} slices");
    }
}

#[test]
fn a_lifetime_entry_with_no_fine_row_fails_instead_of_pricing_at_nothing() {
    // Arrange: one row, and its writes keyed under each of two sources.
    let row = Evidence {
        operation: INFERENCE,
        input_tokens: Some(5),
        ..Evidence::default()
    };
    let (_dir, db) = ledger(&[row]);
    let writes = CacheWriteLifetimes {
        tokens_by_lifetime: BTreeMap::from([(300, 10)]),
        ..CacheWriteLifetimes::default()
    };

    for (source, bucket, matches) in [
        (ConfiguredCredential, 0, true),
        (ClientProvided, 0, false),
        (ConfiguredCredential, 1, false),
    ] {
        let mut rows = fine_rows(&db).expect("fine rows");
        let mut key = rows[0].0.agg.key.clone();
        key.source = Some(source);
        let lifetimes = LifetimesByRow::from([((key, bucket), writes.clone())]);

        // Act
        let attached = attach_all(&mut rows, lifetimes, &ReadLimit::unbounded());

        // Assert
        let at = format!("{source:?} in bucket {bucket}");
        if matches {
            assert!(attached.is_ok(), "{at}: {attached:?}");
            assert_eq!(
                rows[0].0.agg.cache_write_lifetimes.as_ref(),
                Some(&writes),
                "{at}"
            );
        } else {
            assert!(
                matches!(attached, Err(QueryError::UnmatchedLifetimes)),
                "{at}: {attached:?}"
            );
        }
    }
}

include!("grouped_credential_sources_tests.rs");
