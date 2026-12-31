//! Aggregate + breakdown queries.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Row, ToSql, Transaction};
use serde_json::Value;

use crate::db::UsageDb;

use super::deadline::ReadLimit;
use super::{AggRow, GroupKey, QueryError};

/// The most recent quota-bearing snapshot for one seat. Mirrors the `quota_*`
/// columns the daemon stamps on a row when an upstream reports quota data.
///
/// The `quota_*` columns are SHARED across vendors, so `provider_kind` is the
/// discriminator a consumer MUST read to interpret them: `utilization` is a
/// fraction of a PER-PROVIDER window (Anthropic's rolling 5h vs codex's
/// primary window, whose length varies), and a codex row leaves `status` and
/// both overage fields `None`.
#[derive(Debug, Clone)]
pub struct QuotaSnapshot {
    /// Credential identity this snapshot belongs to (`seat_key(provider,
    /// label)`, e.g. `codex`, `anthropic#a`). `None` for rows written before
    /// the seat column was populated, and for forwarded client credentials.
    pub seat: Option<String>,
    /// Provider kind of the row this snapshot came from -- the cross-vendor
    /// discriminator for the shared `quota_*` columns. `None` when absent.
    pub provider_kind: Option<String>,
    /// Start time of the row this snapshot came from, epoch-millis UTC.
    pub ts_start: i64,
    /// Quota claim token. `None` when absent.
    pub claim: Option<String>,
    /// Quota status. `None` when absent.
    pub status: Option<String>,
    /// Overage-quota status. `None` when absent.
    pub overage_status: Option<String>,
    /// Primary-quota utilization ratio. `None` when absent.
    pub utilization: Option<f64>,
    /// Overage-quota utilization ratio. `None` when absent.
    pub overage_utilization: Option<f64>,
    /// Quota reset time, epoch-SECONDS UTC (stored verbatim as the upstream
    /// reports it). `None` when absent. A codex row's is the reset of the
    /// window `utilization` measures; an Anthropic row's is the general reset,
    /// and the 5h window's own is `5h-reset` in `extras`.
    pub reset: Option<i64>,
    /// The vendor's remaining quota fields: header suffix to raw string value.
    /// `None` when absent or not readable as JSON.
    pub extras: Option<Value>,
}

/// The outcome of a request routectl never sent to a provider: a gate held it
/// back, or every model tried refused it before sending. The error rows and
/// the latency figures leave it out and `not_sent_total` counts it, all through
/// this one token.
macro_rules! never_sent_outcome {
    () => {
        "'gate_blocked'"
    };
}

/// One row's end-to-end latency, NULL for a request never sent: its time is
/// routectl's own and says nothing about a provider. Every latency figure reads
/// the column through this one expression, so the average, the maximum and the
/// percentiles describe the same requests.
macro_rules! sent_latency {
    () => {
        concat!(
            "CASE WHEN outcome <> ",
            never_sent_outcome!(),
            " THEN latency_ms END"
        )
    };
}

/// The rows the partial index `idx_requests_errors` holds, word for word its
/// stored predicate: SQLite uses the index only for a statement whose WHERE
/// implies that text.
macro_rules! error_index_rows {
    () => {
        "outcome NOT IN ('ok', 'client_disconnect', 'cancelled')"
    };
}

/// The rows that count as an error: every outcome but a success, a client
/// hangup, a cancellation and a request never sent. Shared by the aggregate's
/// `errors` column and the error-class reads, so the class counts of a fine
/// row always sum to its `errors`.
macro_rules! error_rows {
    () => {
        concat!(
            error_index_rows!(),
            " AND outcome <> ",
            never_sent_outcome!()
        )
    };
}

#[cfg(test)]
pub const ERROR_INDEX_PREDICATE: &str = error_index_rows!();

#[cfg(test)]
pub const ERROR_ROWS_PREDICATE: &str = error_rows!();

/// The group-key + base aggregate columns, shared VERBATIM by [`AGG_SQL`] and
/// [`QUERY_AGG_SQL`].
///
/// This is a macro expanding to a string literal (rather than a `const`) so
/// both statements can be assembled with `concat!` at compile time: the two
/// queries MUST agree on the fine grain and on every base column, because the
/// same `map_agg_row` mapper reads both by ordinal position. Duplicating the
/// column list as two literals would let one drift silently past the other.
///
/// `provider_kind` is a group-key column, not a display dimension: reasoning
/// tokens are DISJOINT from output for some kinds and subsumed for others, so a
/// row's cost depends on the kind PERSISTED with it. Grouping on it keeps each
/// era of a renamed-kind provider in its own partition, so each is priced by
/// what it actually was. `seat` is in the grain so a seat grouping reads the
/// persisted column. Callers that report at a coarser external grain coalesce
/// these partitions back together after pricing.
macro_rules! agg_base_columns {
    ($source:expr) => {
        concat!(
            "    ",
            fine_key!($source),
            ",
    COUNT(*)                                            AS requests,
    SUM(CASE WHEN outcome = 'ok' THEN 1 ELSE 0 END)     AS ok,
    SUM(CASE WHEN ",
            error_rows!(),
            "
        THEN 1 ELSE 0 END)                              AS errors,
    COALESCE(SUM(input_tokens), 0)                      AS input_tokens,
    COALESCE(SUM(output_tokens), 0)                     AS output_tokens,
    COALESCE(SUM(reasoning_tokens), 0)                  AS reasoning_tokens,
    COALESCE(MAX(cache_read), 0)                        AS cache_read_peak,
    CAST(COALESCE(AVG(cache_read), 0) AS INTEGER)       AS cache_read_avg,
    COALESCE(SUM(cache_read), 0)                        AS cache_read_billed,
    COALESCE(SUM(cache_write_5m), 0)                    AS cache_write_5m,
    COALESCE(SUM(cache_write_1h), 0)                    AS cache_write_1h,
    COALESCE(SUM(
        CASE WHEN r.server_tool_use IS NOT NULL AND json_valid(r.server_tool_use)
        THEN (
            SELECT COALESCE(SUM(je.value), 0)
            FROM json_each(r.server_tool_use) AS je
            WHERE typeof(je.value) = 'integer'
        )
        ELSE 0 END
    ), 0)                                               AS server_tool_calls,
    COALESCE(SUM(ttfb_ms), 0)                           AS sum_ttfb_ms,
    COUNT(ttfb_ms)                                      AS ttfb_count,
    COALESCE(SUM(CASE WHEN stream = 1 AND outcome = 'ok' AND ttfb_ms IS NOT NULL
        AND latency_ms > ttfb_ms THEN latency_ms - ttfb_ms ELSE 0 END), 0) AS gen_window_ms,
    COALESCE(SUM(CASE WHEN stream = 1 AND outcome = 'ok' AND ttfb_ms IS NOT NULL
        AND latency_ms > ttfb_ms THEN output_tokens ELSE 0 END), 0)        AS gen_output_tokens,
    COUNT(reasoning_tokens)                             AS reasoning_present,
    COUNT(cache_read)                                   AS cache_read_present,
    COUNT(cache_write_5m)                               AS cache_write_5m_present,
    COUNT(cache_write_1h)                               AS cache_write_1h_present,
    COUNT(server_tool_use)                              AS server_tool_present,
    COALESCE(SUM(stream), 0)                            AS stream_count,
    SUM(CASE WHEN outcome = 'client_disconnect' THEN 1 ELSE 0 END)
                                                         AS client_disconnect_total,
    SUM(CASE WHEN outcome = 'client_disconnect' AND r.model IS NULL
        THEN 1 ELSE 0 END)                              AS client_disconnect_pre_dispatch,
    SUM(CASE WHEN outcome = 'cancelled' THEN 1 ELSE 0 END) AS cancelled_total,
    SUM(CASE WHEN outcome = ",
            never_sent_outcome!(),
            " THEN 1 ELSE 0 END)                                AS not_sent_total,
    COALESCE(SUM(",
            cache_write_total_expr!(),
            "), 0)                                  AS cache_write_tokens,
    COUNT(",
            cache_write_total_expr!(),
            ")                                      AS cache_write_present"
        )
    };
}

/// The GROUP BY of every aggregate statement: exactly the key its base columns
/// select under the same `$source`.
macro_rules! agg_group_by {
    ($source:expr) => {
        concat!("GROUP BY ", fine_key!($source))
    };
}

/// The aggregate of the readers that never report a credential source: its
/// source is constant.
pub const AGG_SQL: &str = concat!(
    "SELECT\n",
    agg_base_columns!("NULL"),
    "\nFROM requests AS r
WHERE ts_start >= ?1 AND ts_start < ?2
  AND ",
    inference_rows!(),
    "\n",
    agg_group_by!("NULL")
);

/// One row's context size: fresh input plus cache read plus the cache-write
/// total (both ledger eras), NULL counters contributing 0. The three are
/// disjoint prompt dimensions, so their sum is the whole prompt the model saw.
macro_rules! ctx_total {
    () => {
        concat!(
            "(COALESCE(input_tokens, 0) + COALESCE(cache_read, 0) + COALESCE(",
            cache_write_total_expr!(),
            ", 0))"
        )
    };
}

/// Row-eligibility predicate for the context figures: the row reported at
/// least one of the dimensions [`ctx_total`] sums, so a row that reported
/// none is absent rather than a measured zero.
macro_rules! ctx_reported {
    () => {
        concat!(
            "(input_tokens IS NOT NULL OR cache_read IS NOT NULL OR ",
            cache_write_total_expr!(),
            " IS NOT NULL)"
        )
    };
}

/// The `/status/query` SELECT clause: [`AGG_SQL`]'s base columns, split by
/// credential source, plus the ten expressions the derived display metrics need.
/// Throughput needs no extra column: it is a ratio of base-column sums the fold
/// already holds. The cache-hit share needs its base summed here, because only
/// a single row can say whether its prompt belongs to it.
///
/// A macro rather than a `const` for the same reason [`agg_base_columns`] is:
/// both [`QUERY_AGG_SQL`] and [`SERIES_AGG_SQL`] assemble it with `concat!` at
/// compile time, so the two can never present different columns to the shared
/// [`map_fine_row`] ordinals.
///
/// Every zero-row-able SUM is COALESCEd (an empty group set returns NO rows,
/// but a group whose rows are all NULL in a column returns SQL NULL, which
/// would fail an `i64` column read); every MAX is read as `Option`, since a MAX
/// over no non-NULL values is legitimately absent.
macro_rules! query_agg_select {
    () => {
        concat!(
            "SELECT\n",
            agg_base_columns!("source"),
            ",
    MAX(CASE WHEN ",
            ttft_eligible!(),
            " THEN ttfb_ms END)                                 AS ttfb_max,
    COALESCE(SUM(CASE WHEN ",
            ttft_eligible!(),
            " THEN ttfb_ms ELSE 0 END), 0)                      AS ttft_sum,
    COALESCE(SUM(CASE WHEN ",
            ttft_eligible!(),
            " THEN 1 ELSE 0 END), 0)                            AS ttft_count,
    COALESCE(SUM(",
            sent_latency!(),
            "), 0)                                              AS latency_sum,
    MAX(",
            sent_latency!(),
            ")                                                  AS latency_max,
    MAX(CASE WHEN ",
            ctx_reported!(),
            " THEN ",
            ctx_total!(),
            " END)                                              AS ctx_max,
    COALESCE(SUM(CASE WHEN ",
            ctx_reported!(),
            " THEN ",
            ctx_total!(),
            " ELSE 0 END), 0)                                   AS ctx_sum,
    COALESCE(SUM(CASE WHEN ",
            ctx_reported!(),
            " THEN 1 ELSE 0 END), 0)                            AS ctx_count,
    COALESCE(SUM(CASE WHEN outcome = 'ok' AND fallback_count > 0
        THEN 1 ELSE 0 END), 0)                          AS fallback_served,
    COALESCE(SUM(CASE WHEN cache_read IS NOT NULL THEN ",
            ctx_total!(),
            " END), 0)                                          AS cache_hit_base"
        )
    };
}

/// The subquery column a client-grain statement adds, selected and grouped as
/// `client` outside it.
macro_rules! client_column {
    () => {
        concat!(", ", client_expr!(), " AS client")
    };
}

/// The FROM and WHERE of the query statements: the grouped read's shared
/// predicate (`read_filters!` in the parent module).
///
/// The subquery decides each row's source before the grouping. A grouped
/// statement copies every column its own expressions name into its sorter, so
/// naming the evidence there would read `extra` from the table row. The
/// `LIMIT -1` keeps every row and stops SQLite from flattening the subquery
/// back into the grouped statement.
///
/// `$client` is [`client_column`] at the client grain and empty otherwise.
macro_rules! query_agg_from_where {
    ($client:expr) => {
        concat!(
            "
FROM (
    SELECT ts_start, model, requested_model, provider, upstream, alias,
        provider_kind, seat, outcome, stream, fallback_count, latency_ms,
        ttfb_ms, input_tokens, output_tokens, reasoning_tokens, cache_read,
        cache_write_5m, cache_write_1h, cache_write_tokens, server_tool_use,
        ",
            credential_source_expr!(),
            " AS source",
            $client,
            "
    FROM requests AS r
    WHERE ",
            read_filters!(),
            "
    LIMIT -1
) AS r
"
        )
    };
}

/// The `/status/query` aggregate.
///
/// A SEPARATE statement rather than more columns on `AGG_SQL`: the existing
/// panel binds exactly two params and maps exactly the base columns, so adding
/// the filter placeholders and the extra columns there would change every
/// existing caller's call shape for no benefit. The base column list and the
/// GROUP BY are shared through macros, so the `map_agg_row` ordinals stay
/// identical by construction; the two differ in the key's credential source,
/// which only this statement decides.
pub const QUERY_AGG_SQL: &str = concat!(
    query_agg_select!(),
    query_agg_from_where!(""),
    agg_group_by!("source")
);

/// [`QUERY_AGG_SQL`]'s statement at the SAME fine grain, plus a bucket index as
/// one further GROUP BY dimension, so one scan feeds both the coarse groups and
/// the time series.
///
/// `?7` is the bucket WIDTH in milliseconds and `?8` the bucket ANCHOR, bound
/// apart from the `?1` lower bound so a read over part of the window still
/// numbers its buckets on the whole window's grid. The numerator
/// `ts_start - ?8` is never negative, because the anchor is at or below every
/// lower bound a read binds. A zero `?7` would make every bucket index a silent
/// SQL NULL rather than an error, which is why the caller's `width_ms > 0`
/// invariant is re-checked before this statement runs.
pub const SERIES_AGG_SQL: &str = concat!(
    query_agg_select!(),
    ",\n    (ts_start - ?8) / ?7                                AS bucket",
    query_agg_from_where!(""),
    agg_group_by!("source"),
    ", bucket"
);

/// What a grouped read splits its rows by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Grain {
    /// The columns of `fine_key!`. Every statement at this grain is answered
    /// from an index alone.
    Base,
    /// The base columns and the client. Every statement at this grain selects
    /// the client as its LAST column and reads the table row for it.
    Client,
}

/// The `(unbucketed, bucketed)` aggregate statements at `grain`.
pub(super) const fn aggregate_statements(grain: Grain) -> (&'static str, &'static str) {
    match grain {
        Grain::Base => (QUERY_AGG_SQL, SERIES_AGG_SQL),
        Grain::Client => (
            concat!(
                query_agg_select!(),
                ",\n    client",
                query_agg_from_where!(client_column!()),
                agg_group_by!("source"),
                ", client"
            ),
            concat!(
                query_agg_select!(),
                ",\n    (ts_start - ?8) / ?7 AS bucket,\n    client",
                query_agg_from_where!(client_column!()),
                agg_group_by!("source"),
                ", bucket, client"
            ),
        ),
    }
}

/// One [`QUERY_AGG_SQL`] row: the shared base aggregate plus the raw
/// numerators / denominators / maxima the fold turns into display metrics.
/// Deliberately NOT folded into `AggRow`: that struct is the existing panel's
/// contract and gains nothing from these columns.
#[derive(Clone)]
pub(super) struct FineRow {
    /// The base aggregate, identical in shape to what [`aggregate`] returns.
    pub agg: AggRow,
    /// `MAX(ttfb_ms)` over streaming successes with a TTFB; `None` when the
    /// group has no such row.
    pub ttfb_max: Option<i64>,
    /// Summed `ttfb_ms` over TTFT-eligible rows -- the mean's numerator. Filtered
    /// to the SAME population as `ttfb_max`, unlike `AggRow::sum_ttfb_ms`.
    pub ttft_sum: i64,
    /// Count of TTFT-eligible rows (the `ttft_sum` divisor).
    pub ttft_count: i64,
    /// Summed end-to-end latency of the requests that were sent, milliseconds.
    /// Its divisor is `AggRow::requests` minus `AggRow::not_sent_total`.
    pub latency_sum: i64,
    /// `MAX(latency_ms)` over the requests that were sent; `None` when the
    /// group has none.
    pub latency_max: Option<i64>,
    /// Largest per-row context (fresh input + cache read + cache write) over
    /// rows that reported any of the three; `None` when none did.
    pub ctx_max: Option<i64>,
    /// Summed per-row context over the same rows as `ctx_max`.
    pub ctx_sum: i64,
    /// Count of rows that reported any context dimension (the `ctx_sum`
    /// divisor).
    pub ctx_count: i64,
    /// Rows that succeeded at a later chain position (`outcome = 'ok'` and
    /// `fallback_count > 0`). A count of rows, not a ratio or a sum of
    /// positions. The position does not say that an earlier target was dialed
    /// or failed: a target passed over without a dial moves it too.
    pub fallback_served: i64,
    /// Summed whole prompt (fresh input + cache read + cache write) of the rows
    /// that reported a cache read, a reported zero included: the cache-hit
    /// share's denominator.
    pub cache_hit_base: i64,
}

/// Windowed aggregate grouped by
/// `(model, provider, upstream, alias, provider_kind, seat)`; every key's
/// `source` is `None`. Rows outside `[from_ms, to_ms)` are excluded. The caller
/// prices each row from its PERSISTED `provider_kind` and then rolls the
/// partitions up for display.
///
/// Reads no per-lifetime cache-write split: every row's
/// `cache_write_lifetimes` is `None`. A caller that prices cache writes reads
/// [`aggregate_with_cache_lifetimes`](super::aggregate_with_cache_lifetimes).
pub fn aggregate(db: &UsageDb, from_ms: i64, to_ms: i64) -> Result<Vec<AggRow>, QueryError> {
    let mut stmt = db.conn().prepare(AGG_SQL)?;
    let rows = stmt
        .query_map([from_ms, to_ms], |row| map_agg_row(row, Grain::Base))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Build a [`FineRow`] from a [`QUERY_AGG_SQL`] result row: the base columns
/// through the shared mapper, then the ten extra columns by ordinal.
pub(super) fn map_fine_row(row: &Row, grain: Grain) -> rusqlite::Result<FineRow> {
    Ok(FineRow {
        agg: map_agg_row(row, grain)?,
        ttfb_max: row.get(35)?,
        ttft_sum: row.get(36)?,
        ttft_count: row.get(37)?,
        latency_sum: row.get(38)?,
        latency_max: row.get(39)?,
        ctx_max: row.get(40)?,
        ctx_sum: row.get(41)?,
        ctx_count: row.get(42)?,
        fallback_served: row.get(43)?,
        cache_hit_base: row.get(44)?,
    })
}

/// Build a [`FineRow`] plus its bucket index from a [`SERIES_AGG_SQL`] result
/// row. That statement is [`QUERY_AGG_SQL`] with the bucket index after its
/// columns, so the shared mapper reads every column it already knows and only
/// the bucket index is read here.
pub(super) fn map_fine_row_bucketed(row: &Row, grain: Grain) -> rusqlite::Result<(FineRow, i64)> {
    let fine = map_fine_row(row, grain)?;
    let bucket = row.get(45)?;
    Ok((fine, bucket))
}

/// `?2` is a rowid watermark, kept out of index selection by the same unary
/// `+` as `below_watermark!` in the parent module.
const EARLIEST_TS_START_SQL: &str = concat!(
    "SELECT MIN(ts_start) FROM requests WHERE ts_start >= ?1 AND +rowid <= ?2 AND ",
    inference_rows!()
);

/// The `ts_start` of the oldest row at or after `from_ms`, or `None` when no row
/// qualifies. A `MIN` over a range of an indexed column, so this is an index seek
/// rather than a scan.
///
/// The caller uses it to anchor an unbounded window: bucketing an all-history
/// window from the epoch would emit tens of thousands of empty leading buckets.
/// The lower bound matters even for that window: `from_ms` is the same inclusive
/// bound the aggregate applies, so an anchor derived from this can never pull in
/// a row the unbucketed query excludes.
pub fn earliest_ts_start(db: &UsageDb, from_ms: i64) -> Result<Option<i64>, QueryError> {
    earliest_ts_start_below(db, from_ms, i64::MAX)
}

/// [`earliest_ts_start`] over only the rows at or below rowid `watermark`, so
/// a read that counts those rows alone also plans on them alone.
pub(super) fn earliest_ts_start_below(
    db: &UsageDb,
    from_ms: i64,
    watermark: i64,
) -> Result<Option<i64>, QueryError> {
    let mut stmt = db.conn().prepare(EARLIEST_TS_START_SQL)?;
    // `MIN` over zero rows is a single SQL NULL row, not an absent row, so the
    // empty ledger arrives as `Ok(None)` rather than `QueryReturnedNoRows`.
    let earliest = stmt.query_row([from_ms, watermark], |row| row.get::<_, Option<i64>>(0))?;
    Ok(earliest)
}

/// How many leading columns every grain-keyed statement spends on its
/// [`GroupKey`]: the columns of `fine_key!`.
pub(super) const GROUP_KEY_COLUMNS: usize = 7;

/// Read the [`GroupKey`] from the first [`GROUP_KEY_COLUMNS`] columns of a
/// grain-keyed result row. Every statement whose rows are matched by key reads
/// it here, so no reader can key on a different column set. A client-grain row
/// carries the client in its last column.
pub(super) fn read_group_key(row: &Row, grain: Grain) -> rusqlite::Result<GroupKey> {
    let client = match grain {
        Grain::Base => None,
        Grain::Client => row.get(row.as_ref().column_count() - 1)?,
    };
    Ok(GroupKey {
        model: row.get(0)?,
        provider: row.get(1)?,
        upstream: row.get(2)?,
        alias: row.get(3)?,
        provider_kind: row.get(4)?,
        seat: row.get(5)?,
        source: row.get(6)?,
        client,
    })
}

/// Build an `AggRow` from a result row. The column order matches `AGG_SQL`.
fn map_agg_row(row: &Row, grain: Grain) -> rusqlite::Result<AggRow> {
    Ok(AggRow {
        key: read_group_key(row, grain)?,
        requests: row.get(7)?,
        ok: row.get(8)?,
        errors: row.get(9)?,
        input_tokens: row.get(10)?,
        output_tokens: row.get(11)?,
        reasoning_tokens: row.get(12)?,
        cache_read_peak: row.get(13)?,
        cache_read_avg: row.get(14)?,
        cache_read_billed: row.get(15)?,
        cache_write_5m: row.get(16)?,
        cache_write_1h: row.get(17)?,
        server_tool_calls: row.get(18)?,
        sum_ttfb_ms: row.get(19)?,
        ttfb_count: row.get(20)?,
        gen_window_ms: row.get(21)?,
        gen_output_tokens: row.get(22)?,
        reasoning_present: row.get(23)?,
        cache_read_present: row.get(24)?,
        cache_write_5m_present: row.get(25)?,
        cache_write_1h_present: row.get(26)?,
        server_tool_present: row.get(27)?,
        stream_count: row.get(28)?,
        client_disconnect_total: row.get(29)?,
        client_disconnect_pre_dispatch: row.get(30)?,
        cancelled_total: row.get(31)?,
        not_sent_total: row.get(32)?,
        cache_write_tokens: row.get(33)?,
        cache_write_present: row.get(34)?,
        cache_write_lifetimes: None,
    })
}

/// The error-class statement: one result row per `(fine group, bucket, class)`
/// over the error rows, with the same window, inference predicate, filters and
/// bucket index as the aggregate it is merged into, so the class counts of a
/// fine row sum EXACTLY to that row's `errors`. A side read beside the
/// aggregate rather than a column of it: grouping the main scan by class too
/// would fan every group out per class.
///
/// The class is the `resolved_class` column (the canonical failure class), not
/// `outcome` or `error_class`. NULL (pre-dispatch or never-classified rows)
/// counts as `unclassified`; a token written by a newer binary passes through
/// verbatim as its own class.
///
/// `$bucket` is the bucket expression and `$group_bucket` the GROUP BY suffix
/// that splits by it; the unbucketed form selects a constant and adds nothing,
/// since a constant GROUP BY term would read as a column ordinal. The source is
/// decided in a subquery for the reason [`query_agg_from_where`] gives.
///
/// `$client_column` is [`client_column`] and `$client` its outer name at the
/// client grain; both are empty otherwise.
macro_rules! errors_by_class_sql {
    ($bucket:literal, $group_bucket:literal, $client_column:expr, $client:literal) => {
        concat!(
            "SELECT
    ",
            fine_key!("source"),
            ", ",
            $bucket,
            " AS bucket,
    COALESCE(resolved_class, 'unclassified')            AS class,
    COUNT(*)                                            AS count",
            $client,
            "
FROM (
    SELECT ts_start, model, requested_model, provider, upstream, alias,
        provider_kind, seat, resolved_class, ",
            credential_source_expr!(),
            " AS source",
            $client_column,
            "
    FROM requests
    WHERE ",
            read_filters!(),
            "
      AND ",
            error_rows!(),
            "
    LIMIT -1
)
GROUP BY ",
            fine_key!("source"),
            $group_bucket,
            ", COALESCE(resolved_class, 'unclassified')",
            $client
        )
    };
}

/// [`errors_by_class_sql`] over the whole window: every row in bucket 0.
pub const ERRORS_BY_CLASS_SQL: &str = errors_by_class_sql!("0", "", "", "");

/// [`ERRORS_BY_CLASS_SQL`] split further by the bucket index the series
/// aggregate groups on (`?7` is the bucket width, `?8` its anchor).
pub const ERRORS_BY_CLASS_BUCKETED_SQL: &str =
    errors_by_class_sql!("(ts_start - ?8) / ?7", ", bucket", "", "");

/// The `(unbucketed, bucketed)` error-class statements at `grain`.
pub(super) const fn error_class_statements(grain: Grain) -> (&'static str, &'static str) {
    match grain {
        Grain::Base => (ERRORS_BY_CLASS_SQL, ERRORS_BY_CLASS_BUCKETED_SQL),
        Grain::Client => (
            errors_by_class_sql!("0", "", client_column!(), ", client"),
            errors_by_class_sql!(
                "(ts_start - ?8) / ?7",
                ", bucket",
                client_column!(),
                ", client"
            ),
        ),
    }
}

/// [`ERRORS_BY_CLASS_SQL`] at the grain of [`AGG_SQL`], whose rows it is
/// matched to: its source is constant, which keeps it on the covering error
/// index alone.
pub const PANEL_ERRORS_BY_CLASS_SQL: &str = concat!(
    "SELECT
    ",
    fine_key!("NULL"),
    ", 0 AS bucket,
    COALESCE(resolved_class, 'unclassified')            AS class,
    COUNT(*)                                            AS count
FROM requests
WHERE ",
    read_filters!(),
    "
  AND ",
    error_rows!(),
    "
GROUP BY ",
    fine_key!("NULL"),
    ", COALESCE(resolved_class, 'unclassified')"
);

/// The window, filters and watermark a statement of the grouped read binds, and
/// the grain it reads them at: the aggregate and both side reads (error
/// classes, cache-write lifetimes) take the same values, so they always
/// describe the same rows, split the same way.
pub(super) struct ReadWindow<'a> {
    pub from_ms: i64,
    pub to_ms: i64,
    pub alias_filter: Option<&'a str>,
    pub provider_filter: Option<&'a str>,
    /// Restrict to one fine model label (served model, else requested).
    pub model_filter: Option<&'a str>,
    pub grain: Grain,
    /// The highest rowid the read counts.
    pub watermark: i64,
    /// The bucket grid's anchor; read only by the bucketed statements.
    pub anchor_ms: i64,
}

impl ReadWindow<'_> {
    /// The binds of an unbucketed statement, in the shared predicate's
    /// placeholder order (`?1` to `?6`).
    pub(super) fn params(&self) -> [&dyn ToSql; 6] {
        [
            &self.from_ms,
            &self.to_ms,
            &self.alias_filter,
            &self.provider_filter,
            &self.watermark,
            &self.model_filter,
        ]
    }

    /// [`Self::params`] plus a bucketed statement's width (`?7`) and anchor
    /// (`?8`).
    pub(super) fn bucketed_params<'p>(&'p self, width_ms: &'p i64) -> [&'p dyn ToSql; 8] {
        let [from, to, alias, provider, watermark, model] = self.params();
        [
            from,
            to,
            alias,
            provider,
            watermark,
            model,
            width_ms,
            &self.anchor_ms,
        ]
    }
}

/// One fine row of the grouped aggregate and its bucket index (always 0 on
/// the unbucketed read).
pub(super) type BucketedFineRow = (FineRow, i64);

/// Read the fine aggregate rows of `window`. With `bucket_width_ms`, each fine
/// group is further split by bucket index; without it every row is in
/// bucket 0.
pub(super) fn read_fine_rows(
    tx: &Transaction<'_>,
    window: &ReadWindow<'_>,
    bucket_width_ms: Option<i64>,
    limit: &ReadLimit,
) -> Result<Vec<BucketedFineRow>, QueryError> {
    let grain = window.grain;
    let (unbucketed, bucketed) = aggregate_statements(grain);
    let mut out = Vec::new();
    match bucket_width_ms {
        None => {
            let mut stmt = tx.prepare(unbucketed)?;
            for row in stmt.query_map(window.params(), |row| map_fine_row(row, grain))? {
                limit.check()?;
                out.push((row?, 0));
            }
        }
        Some(width_ms) => {
            let mut stmt = tx.prepare(bucketed)?;
            let params = window.bucketed_params(&width_ms);
            for row in stmt.query_map(params, |row| map_fine_row_bucketed(row, grain))? {
                limit.check()?;
                out.push(row?);
            }
        }
    }
    Ok(out)
}

/// Error counts per class, keyed by fine group and bucket index. The
/// unbucketed read puts every row in bucket 0.
pub(super) type ClassesByRow = HashMap<(GroupKey, i64), BTreeMap<String, i64>>;

/// Read the error-class counts of every fine group in the window. With
/// `bucket_width_ms`, each group is further split by bucket index.
pub(super) fn read_error_classes(
    tx: &Transaction<'_>,
    window: &ReadWindow<'_>,
    bucket_width_ms: Option<i64>,
    limit: &ReadLimit,
) -> Result<ClassesByRow, QueryError> {
    let (unbucketed, bucketed) = error_class_statements(window.grain);
    let mut out = ClassesByRow::new();
    let mut fold = |row: &Row<'_>| -> Result<(), QueryError> {
        limit.check()?;
        let key = read_group_key(row, window.grain)?;
        let bucket: i64 = row.get(GROUP_KEY_COLUMNS)?;
        let class: String = row.get(GROUP_KEY_COLUMNS + 1)?;
        let count: i64 = row.get(GROUP_KEY_COLUMNS + 2)?;
        out.entry((key, bucket)).or_default().insert(class, count);
        Ok(())
    };
    match bucket_width_ms {
        None => {
            let mut stmt = tx.prepare(unbucketed)?;
            let mut rows = stmt.query(window.params())?;
            while let Some(row) = rows.next()? {
                fold(row)?;
            }
        }
        Some(width_ms) => {
            let mut stmt = tx.prepare(bucketed)?;
            let mut rows = stmt.query(window.bucketed_params(&width_ms))?;
            while let Some(row) = rows.next()? {
                fold(row)?;
            }
        }
    }
    Ok(out)
}

/// Windowed per-group error breakdown, grouped by the `resolved_class` column
/// (the canonical failure class), not by `outcome` or `error_class`, so a row
/// can count here under a different name than those columns give it: a
/// stream the upstream cut before its terminal event is written with
/// `outcome = upstream_error` and `error_class = upstream`, but its status-0
/// upstream error classifies as `network-error`, and that is the class it
/// counts under here.
///
/// Keys match [`aggregate`]'s: every key's `source` is `None`.
///
/// Returns one `(group key, class, count)` triple per `(group, class)` pair;
/// the caller merges these into a per-group `class -> count` map (`GroupKey`
/// derives `Hash` for that merge). By construction the counts sum to
/// `AggRow::errors` per group and at totals (identical predicate). Rows
/// outside `[from_ms, to_ms)` are excluded.
pub fn errors_by_class(
    db: &UsageDb,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<(GroupKey, String, i64)>, QueryError> {
    let window = ReadWindow {
        from_ms,
        to_ms,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        grain: Grain::Base,
        watermark: i64::MAX,
        anchor_ms: from_ms,
    };
    let mut stmt = db.conn().prepare(PANEL_ERRORS_BY_CLASS_SQL)?;
    let rows = stmt
        .query_map(window.params(), |row| {
            Ok((
                read_group_key(row, Grain::Base)?,
                row.get::<_, String>(GROUP_KEY_COLUMNS + 1)?,
                row.get::<_, i64>(GROUP_KEY_COLUMNS + 2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Row eligibility of the latest-quota read: the row carries quota data. Also
/// the predicate of the v22 partial `(seat, ts_start)` index, which SQLite
/// uses only where a query's WHERE implies it; a weld test pins the two equal.
macro_rules! quota_rows {
    () => {
        "quota_status IS NOT NULL OR quota_utilization IS NOT NULL"
    };
}

#[cfg(test)]
pub const QUOTA_ROWS_PREDICATE: &str = quota_rows!();

/// One seek per seat over the partial quota index: the recursive `seats`
/// steps from each seat to the next larger one, and the NULL seat, which no
/// `>` step reaches, is probed on its own. Each bucket then takes its newest
/// row by rowid.
pub const LATEST_QUOTA_BY_SEAT_SQL: &str = concat!(
    "\
WITH RECURSIVE seats(seat) AS (
    SELECT (SELECT lowest.seat FROM requests AS lowest
            WHERE (",
    quota_rows!(),
    ") AND lowest.seat IS NOT NULL
            ORDER BY lowest.seat LIMIT 1)
    UNION ALL
    SELECT (SELECT higher.seat FROM requests AS higher
            WHERE (",
    quota_rows!(),
    ") AND higher.seat > seats.seat
            ORDER BY higher.seat LIMIT 1)
    FROM seats
    WHERE seats.seat IS NOT NULL
),
buckets(seat) AS (
    SELECT seat FROM seats WHERE seat IS NOT NULL
    UNION ALL
    SELECT NULL WHERE EXISTS (
        SELECT 1 FROM requests AS unseated
        WHERE (",
    quota_rows!(),
    ") AND unseated.seat IS NULL)
)
SELECT latest.seat, latest.provider_kind, latest.ts_start, latest.quota_claim,
       latest.quota_status, latest.quota_overage_status, latest.quota_utilization,
       latest.quota_overage_utilization, latest.quota_reset, latest.quota_extras
FROM buckets
JOIN requests AS latest ON latest.rowid = (
    SELECT newest.rowid FROM requests AS newest
    WHERE (",
    quota_rows!(),
    ") AND newest.seat IS buckets.seat
    ORDER BY newest.ts_start DESC, newest.rowid DESC
    LIMIT 1)
ORDER BY latest.seat"
);

/// The most recent quota-bearing row PER SEAT -- one snapshot per credential
/// identity, newest first within each seat (`ts_start DESC, rowid DESC`).
/// Empty when no row carries quota data.
///
/// Eligibility is `quota_status IS NOT NULL OR quota_utilization IS NOT NULL`:
/// not every vendor reports a status token (codex reports utilization only), so
/// a status-only predicate would make those rows invisible. Rows whose `seat`
/// is NULL are NOT filtered out -- they form their own bucket, so pre-seat
/// history stays visible rather than being dropped or given a synthetic seat.
///
/// Not windowed: a quota snapshot is the latest known state of a seat,
/// independent of any report window.
///
/// Not restricted to inference rows either: seat quota is state, and a
/// token-count response reports it like any other request.
pub fn latest_quota_by_seat(db: &UsageDb) -> Result<Vec<QuotaSnapshot>, QueryError> {
    let mut stmt = db.conn().prepare(LATEST_QUOTA_BY_SEAT_SQL)?;
    let snapshots = stmt
        .query_map([], |row| {
            Ok(QuotaSnapshot {
                seat: row.get(0)?,
                provider_kind: row.get(1)?,
                ts_start: row.get(2)?,
                claim: row.get(3)?,
                status: row.get(4)?,
                overage_status: row.get(5)?,
                utilization: row.get(6)?,
                overage_utilization: row.get(7)?,
                reset: row.get(8)?,
                extras: row
                    .get_ref(9)?
                    .as_str()
                    .ok()
                    .and_then(|text| serde_json::from_str(text).ok()),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(snapshots)
}
