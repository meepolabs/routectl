//! Usage read-query facade and shared row/error types.

/// The persisted `operation` token of a token-count request. A macro so the
/// SQL below can splice it with `concat!`; welded to
/// [`Operation::CountTokens`](crate::Operation::CountTokens) at compile time.
macro_rules! count_tokens_operation {
    () => {
        "count_tokens"
    };
}

/// Row-eligibility predicate for every reader whose population is inference
/// traffic: it drops token-count rows. `IS NOT` rather than `!=` because rows
/// written before the `operation` column existed hold NULL and are inference;
/// `NULL != 'count_tokens'` is NULL, which a WHERE treats as false.
macro_rules! inference_rows {
    () => {
        concat!("operation IS NOT '", count_tokens_operation!(), "'")
    };
}

/// The rowid watermark predicate every statement of the grouped read carries:
/// only rows that existed when the read took its watermark (`?5`) count, so
/// slices read in separate transactions still describe one set of rows.
///
/// The unary `+` keeps the term out of index selection: a rowid range would
/// let the planner walk the table instead of the `ts_start` index.
macro_rules! below_watermark {
    () => {
        "+rowid <= ?5"
    };
}

/// The row predicate every statement of the grouped read shares: the window
/// (`?1` inclusive, `?2` exclusive), inference rows only, the optional alias
/// (`?3`), provider (`?4`) and model (`?6`) filters as bind params, and the
/// watermark (`?5`). The model filter matches the fine model label, the served
/// model or, on a row never dispatched, the requested one. A bucketed
/// statement binds its bucket width and anchor after these (`?7`, `?8`). The
/// aggregate and its side reads (error classes, cache-write lifetimes,
/// timings) all take it from here, so a filter can never apply to one
/// statement and not another; a weld test pins every statement to it.
///
/// The leading SQL comment marks the expansion, so the weld test tells a
/// statement that takes this macro from one that spells the same text by hand.
macro_rules! read_filters {
    () => {
        concat!(
            "/* read_filters */ ts_start >= ?1 AND ts_start < ?2
  AND ",
            inference_rows!(),
            "
  AND (?3 IS NULL OR alias = ?3)
  AND (?4 IS NULL OR provider = ?4)
  AND (?6 IS NULL OR COALESCE(model, requested_model) = ?6)
  AND ",
            below_watermark!()
        )
    };
}

/// Row-eligibility predicate for every time-to-first-token figure: a streaming
/// success that recorded a first-byte time. Shared by the mean's numerator /
/// denominator, the MAX and the percentiles so they can never describe
/// different populations -- a mid-stream failure stamps a `ttfb_ms` too, and
/// counting it in one but not the other lets the mean exceed the max.
macro_rules! ttft_eligible {
    () => {
        "stream = 1 AND outcome = 'ok' AND ttfb_ms IS NOT NULL"
    };
}

/// One row's cache-write total across both ledger eras: `cache_write_tokens`
/// when the row has it; otherwise NULL when neither legacy per-tier column was
/// reported; otherwise the legacy 5-minute plus 1-hour columns. The eras never
/// overlap on one row, so this never counts a write twice. Every reader sums
/// writes through this one expression, so no reader can see only one era.
macro_rules! cache_write_total_expr {
    () => {
        "(CASE WHEN cache_write_tokens IS NOT NULL THEN cache_write_tokens
            WHEN cache_write_5m IS NULL AND cache_write_1h IS NULL THEN NULL
            ELSE COALESCE(cache_write_5m, 0) + COALESCE(cache_write_1h, 0) END)"
    };
}

/// The fine grain every keyed statement of this module reads at, in
/// [`GroupKey`] field order. One text is both the leading SELECT columns and
/// the GROUP BY terms: SQLite answers a column that is selected but not grouped
/// with the value of an arbitrary row, and raises no error.
///
/// `$source` is `credential_source_expr!()` for a read whose rows are priced or
/// matched to priced rows, or the name of a column that holds its value, and
/// `"NULL"` for a read that never reports a source.
macro_rules! fine_key {
    ($source:expr) => {
        concat!(
            "COALESCE(model, requested_model), provider, upstream, alias,
    provider_kind, seat, ",
            $source
        )
    };
}

/// The persisted `harness` token of a client no rule recognizes. A macro for
/// the same reason as [`count_tokens_operation`]; welded to
/// [`Harness::Other`](crate::record::Harness::Other) at compile time.
macro_rules! other_client {
    () => {
        "other"
    };
}

/// One row's client. A row written before the `harness` column existed reads
/// as the unrecognized client. No index holds `harness`, so a statement that
/// takes this expression reads the table row.
macro_rules! client_expr {
    () => {
        concat!("COALESCE(harness, '", other_client!(), "')")
    };
}

const _: () = assert!(
    const_str_eq(other_client!(), crate::record::Harness::Other.as_str()),
    "the client expression must name the persisted token of an unrecognized client"
);

const _: () = assert!(
    const_str_eq(
        count_tokens_operation!(),
        crate::Operation::CountTokens.as_str()
    ),
    "the inference-row predicate must name the persisted count_tokens token"
);

const fn const_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[macro_use]
mod credential_source;

#[macro_use]
mod aggregate;
mod cache_decision;
mod cache_ignore;
mod cache_lifetimes;
mod calibration;
mod capability;
mod deadline;
mod grouped;
mod observation;
mod reduction;
mod slices;
mod stream_extra;
mod timings;

pub use aggregate::{
    QuotaSnapshot, aggregate, earliest_ts_start, errors_by_class, latest_quota_by_seat,
};
pub use cache_decision::{CacheDecisionSummary, cache_decision_summary};
pub use cache_ignore::{
    CACHE_IGNORE_LANE_CAP, CacheIgnoreLane, CacheIgnoreLanes, CacheIgnoreRule, cache_ignore_lanes,
};
pub use cache_lifetimes::{CacheWriteLifetimes, aggregate_with_cache_lifetimes};
pub use calibration::{CalibrationSampleRow, read_calibration_samples_since};
pub use capability::{
    CapabilityEventRow, TombstoneRow, latest_tombstone, read_capability_events_after,
};
pub use credential_source::CredentialSource;
pub use deadline::{CancelFlag, DeadlineGuard, ReadLimit};
pub use grouped::{
    BucketSpec, CLIENT_PROVIDED, CostStatus, EquivalentStatus, GroupDim, MissingPrice, QueryGroup,
    QueryMetrics, QueryResult, QuerySeries, QuerySpec, QueryTotals, RowCost, SeriesBucket,
    SourceUsage, UNATTRIBUTED, query,
};
pub use observation::{ObservationTotals, observation_totals};
pub use reduction::{ReductionSummary, reduction_summary};
pub use stream_extra::{StreamExtraRow, for_each_stream_extra};

/// Errors raised while querying the usage DB.
#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// A SQLite operation failed while reading.
    #[error("usage query failed: {0}")]
    Sqlite(#[source] rusqlite::Error),

    /// The query exceeded its deadline, or its cancel flag was set, and was
    /// interrupted mid-read. A distinct variant so the caller can shed it under
    /// its own code rather than reporting the DB as unavailable.
    #[error("usage query exceeded its deadline")]
    Interrupted,

    /// The requested time-bucket grid violated its invariants: a non-positive
    /// width, or a bucket count outside `1..=1000`. The caller resolves the grid
    /// and owns those bounds; this is the read path re-checking them rather than
    /// dividing by zero in SQL or densifying an unbounded vector.
    #[error("usage query received an unusable bucket grid")]
    InvalidBucket,

    /// Cache writes were read for a group the aggregate did not return, so the
    /// two statements split the ledger differently. Answering anyway would
    /// price those writes at nothing.
    #[error("usage query read cache writes that belong to no aggregate row")]
    UnmatchedLifetimes,
}

/// Separate a fired-deadline interrupt from every other SQLite failure, so a
/// caller can shed it under its own code rather than reporting the ledger as
/// unusable.
///
/// Deliberately hand-written rather than `#[from]`: the conversion is what
/// every `?` in this module tree goes through, so classifying HERE is what
/// makes [`QueryError::Interrupted`] reachable from every query function
/// without any of them taking a deadline parameter. A deadline installed by
/// [`DeadlineGuard`] can interrupt any statement on the connection, including
/// ones run by functions that know nothing about it.
impl From<rusqlite::Error> for QueryError {
    fn from(err: rusqlite::Error) -> Self {
        if err.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
            return Self::Interrupted;
        }
        Self::Sqlite(err)
    }
}

/// The group-key columns shared by the aggregate and the raw-latency rows.
/// `alias` is `NOT NULL` in the schema so it is always present; the rest are
/// nullable. Plain data; the caller decides how to display or roll these up.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct GroupKey {
    /// Served model nickname. `None` in the raw column when no target was
    /// dispatched (aggregates coalesce it to `requested_model`).
    pub model: Option<String>,
    /// Served provider name. `None` when no target was dispatched.
    pub provider: Option<String>,
    /// Served upstream target id. `None` when no target was dispatched.
    pub upstream: Option<String>,
    /// Resolved routing alias. `NOT NULL` in the schema, so always present.
    pub alias: String,
    /// Provider kind PERSISTED with the row, i.e. what the provider was
    /// configured as when the request was served -- not what it is configured
    /// as now. Nullable in the schema: pre-dispatch rows and history written
    /// before the column was populated carry `None`.
    ///
    /// A COST-relevant dimension rather than a display one. Whether reasoning
    /// tokens were disjoint from the output count is a structural fact about
    /// the row, so a provider whose `kind` an operator later changed under the
    /// same name has two eras that must be priced differently. Grouping on
    /// this keeps them apart; a caller reporting at a kind-agnostic grain
    /// coalesces the partitions back together AFTER pricing.
    pub provider_kind: Option<String>,
    /// Credential identity the row was served under (`seat_key(provider,
    /// label)`), read from the persisted `seat` column. `None` for rows
    /// written before the column was populated and for forwarded client
    /// credentials. One provider can serve under several seats, so this is
    /// never derived from `provider`.
    pub seat: Option<String>,
    /// Where the credential the row was served with came from, decided from
    /// the row's own evidence. `None` for rows with neither an attempt nor
    /// usage to price, and always on [`aggregate`] and [`errors_by_class`],
    /// which do not decide it.
    pub source: Option<CredentialSource>,
    /// The `requests.harness` token of the client that sent the requests,
    /// `other` for an unrecognized one. `Some` only on the rows of a
    /// [`GroupDim::Client`] query, the one read that splits by it.
    pub client: Option<String>,
}

/// One aggregate row at the finest cost-relevant granularity:
/// `(model, provider, upstream, alias, provider_kind, seat, source)`, where
/// `model` coalesces to `requested_model` so pre-dispatch aborts (NULL `model`)
/// attribute to the route the caller asked for rather than a NULL bucket, and `provider_kind` is
/// the kind persisted with the row so each era of a re-kinded provider prices
/// under what it actually was. Token FLOW dims
/// (`input_tokens`, `output_tokens`, `cache_write_*`) are summed with
/// COALESCE so NULL counters contribute 0. `cache_read` is NOT summed: it is
/// a per-turn SNAPSHOT of cached-context size, so the group reports its peak
/// and mean instead (see `cache_read_peak` / `cache_read_avg`).
/// `server_tool_calls` is the sum of the integer values inside each row's
/// `server_tool_use` JSON map (via JSON1 `json_each`), i.e. the total number
/// of server-tool invocations -- not a count of rows that used a server tool.
///
/// The `*_present` fields are `COUNT(col)` (SQLite COUNT ignores NULLs), so
/// the caller can distinguish "metric reported as 0" from "metric not
/// reported". `gen_window_ms` / `gen_output_tokens` are summed only over
/// streaming, successful rows with a usable time-to-first-byte
/// (`stream=1 AND outcome='ok' AND ttfb_ms IS NOT NULL AND latency_ms >
/// ttfb_ms`); they feed a robust generation-throughput estimate.
///
/// `errors` counts the requests that were sent to a provider, or tried, and
/// failed. A client hangup, a request abandoned before it finalized and a
/// request never sent (`gate_blocked`) are not a provider's failure, so they
/// are excluded and reported separately via `client_disconnect_total` /
/// `client_disconnect_pre_dispatch`, `cancelled_total` and `not_sent_total`:
/// `requests == ok + errors + client_disconnect_total + cancelled_total +
/// not_sent_total` per group.
#[derive(Debug, Clone)]
pub struct AggRow {
    /// The group's `(model, provider, upstream, alias, provider_kind, seat,
    /// source)` key.
    pub key: GroupKey,
    /// Total requests in the group.
    pub requests: i64,
    /// Requests whose outcome was `ok`.
    pub ok: i64,
    /// Requests whose outcome was an error, excluding `client_disconnect`
    /// and `cancelled` (see the struct note).
    pub errors: i64,
    /// Summed input tokens over the group (NULL counters count as 0).
    pub input_tokens: i64,
    /// Summed output tokens over the group (NULL counters count as 0).
    pub output_tokens: i64,
    /// Summed reasoning tokens over the group (NULL counters count as 0).
    pub reasoning_tokens: i64,
    /// Peak cached-context SIZE seen in the group (`MAX(cache_read)`). NOT a
    /// flow: each row's `cache_read` is a per-turn SNAPSHOT of the cached
    /// prefix re-read that turn, so summing it across a long session would
    /// repeat-count the same growing prefix. The peak is the true high-water
    /// mark of context served from cache.
    pub cache_read_peak: i64,
    /// Mean cached-context size across the group's rows (`AVG(cache_read)`,
    /// truncated to an integer). Same snapshot semantics as `cache_read_peak`.
    pub cache_read_avg: i64,
    /// Summed cache-read volume across the group (`SUM(cache_read)`), kept
    /// SOLELY as the cost basis: cache reads are billed PER TURN, so the
    /// cumulative dollar cost is the sum, not the peak. This is deliberately
    /// distinct from `cache_read_peak` / `cache_read_avg`, which are
    /// display-only context-SIZE figures -- do NOT "clean up" this SUM
    /// thinking it is the repeat-counting bug that was removed; pricing the
    /// peak instead understates cost by roughly the turn count.
    pub cache_read_billed: i64,
    /// Summed 5-minute cache-write tokens over the group.
    pub cache_write_5m: i64,
    /// Summed 1-hour cache-write tokens over the group.
    pub cache_write_1h: i64,
    /// Total server-tool invocations across the group (sum of the integer
    /// values inside each row's `server_tool_use` JSON map).
    pub server_tool_calls: i64,
    /// Summed time-to-first-byte, milliseconds, over rows with a TTFB.
    pub sum_ttfb_ms: i64,
    /// Count of rows with a non-NULL `ttfb_ms` (the `sum_ttfb_ms` divisor).
    pub ttfb_count: i64,
    /// Summed generation window (`latency_ms - ttfb_ms`) over streaming,
    /// successful rows with a usable TTFB. Feeds the throughput estimate.
    pub gen_window_ms: i64,
    /// Summed output tokens over the same rows as `gen_window_ms`. Feeds
    /// the throughput estimate.
    pub gen_output_tokens: i64,
    /// Count of rows reporting a reasoning-token value (COUNT ignores NULL),
    /// distinguishing "reported 0" from "not reported".
    pub reasoning_present: i64,
    /// Count of rows reporting a cache-read value (COUNT ignores NULL).
    pub cache_read_present: i64,
    /// Count of rows reporting a 5-minute cache-write value.
    pub cache_write_5m_present: i64,
    /// Count of rows reporting a 1-hour cache-write value.
    pub cache_write_1h_present: i64,
    /// Count of rows reporting a `server_tool_use` value.
    pub server_tool_present: i64,
    /// Count of streaming rows in the group.
    pub stream_count: i64,
    /// Rows in the group whose terminal outcome is `client_disconnect`
    /// (client hung up before `finalize`, per the `Drop` fallback in
    /// `usage_capture.rs`). Excluded from `errors` -- see that field's note.
    pub client_disconnect_total: i64,
    /// Subset of `client_disconnect_total` with a NULL raw `model` column,
    /// i.e. the client disconnected before dispatch stamped a served
    /// provider/model (pre-first-content-chunk). Computed on the raw
    /// column, not the `COALESCE(model, requested_model)` group key, so it
    /// reflects whether a provider was ever resolved for that row.
    pub client_disconnect_pre_dispatch: i64,
    /// Rows in the group whose terminal outcome is `cancelled`: the request
    /// was dropped before it finalized without the capture attributing the
    /// drop to a client hangup. Excluded from `errors` -- see that field's
    /// note.
    pub cancelled_total: i64,
    /// Rows in the group whose terminal outcome is `gate_blocked`: nothing was
    /// sent to a provider. Excluded from `errors` -- see that field's note.
    pub not_sent_total: i64,
    /// Summed cache-write tokens over the group, across both ledger eras: a
    /// row's write total, or for a row written before that column existed its
    /// 5-minute plus 1-hour columns. Rows reporting no write add 0.
    pub cache_write_tokens: i64,
    /// Count of rows reporting a cache-write value in either era. A reported
    /// zero counts; a row reporting nothing does not.
    pub cache_write_present: i64,
    /// The group's cache writes per lifetime. `None` from
    /// [`aggregate`], which reads no split; always `Some` from
    /// [`aggregate_with_cache_lifetimes`] and on the rows [`query`] prices.
    pub cache_write_lifetimes: Option<CacheWriteLifetimes>,
}

#[cfg(test)]
use crate::db::UsageDb;
#[cfg(test)]
pub use aggregate::{
    AGG_SQL, ERROR_INDEX_PREDICATE, ERROR_ROWS_PREDICATE, ERRORS_BY_CLASS_BUCKETED_SQL,
    ERRORS_BY_CLASS_SQL, LATEST_QUOTA_BY_SEAT_SQL, PANEL_ERRORS_BY_CLASS_SQL, QUERY_AGG_SQL,
    QUOTA_ROWS_PREDICATE, SERIES_AGG_SQL,
};

#[cfg(test)]
pub use cache_lifetimes::{CACHE_LIFETIMES_BUCKETED_SQL, CACHE_LIFETIMES_SQL};

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "inference_rows_tests.rs"]
mod inference_rows_tests;

#[cfg(test)]
#[path = "quota_seat_tests.rs"]
mod quota_seat_tests;

#[cfg(test)]
#[path = "read_filters_tests.rs"]
mod read_filters_tests;
