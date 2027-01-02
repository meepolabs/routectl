//! Per-lifetime cache-write sums at the aggregate's fine grain, for pricing.
//!
//! Pricing a cache write needs to know how long each written token was cached
//! for, and that lives in the `cache_write_lifetimes` JSON split. Reading it
//! means parsing every split, so it runs as its own statement that only the
//! priced readers issue: [`super::query`] and
//! [`aggregate_with_cache_lifetimes`]. The unpriced [`super::aggregate`] read
//! never parses JSON.
//!
//! The statement returns only rows that carry a positive write total, one
//! result row per ledger row, and each split is parsed and folded into its
//! fine group here rather than grouped in SQL. Legacy rows
//! (written before the total and split columns existed) carry their writes in
//! the 5-minute and 1-hour columns, which the aggregate already sums per fine
//! row; [`attach`] merges those sums as the 300 s and 3600 s lifetimes.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use rusqlite::types::ValueRef;
use rusqlite::{Row, Transaction};
use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::cache_writes::{LEGACY_1H_SECONDS, LEGACY_5M_SECONDS};
use crate::db::UsageDb;

use super::aggregate::{
    BucketedFineRow, GROUP_KEY_COLUMNS, Grain, ReadWindow, read_fine_rows, read_group_key,
};
use super::deadline::ReadLimit;
use super::{AggRow, GroupKey, QueryError};

/// The cache writes of one fine aggregate row, split by how long the written
/// tokens were cached for.
///
/// `unknown_tokens` is what the per-row totals report beyond their own splits:
/// a total reported with no split is wholly unknown. A row whose split sums
/// above its total sets `invalid_split` and contributes no unknown tokens; the
/// row's writes cannot be priced as recorded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheWriteLifetimes {
    /// Summed tokens per lifetime in seconds. Holds an entry for every
    /// lifetime a row with a positive write total reported, a reported zero
    /// included; a row whose total is zero adds nothing.
    pub tokens_by_lifetime: BTreeMap<u32, i64>,
    /// Summed write tokens with no reported lifetime.
    pub unknown_tokens: i64,
    /// Whether any row's split sums above its own total.
    pub invalid_split: bool,
}

impl CacheWriteLifetimes {
    fn add_lifetime(&mut self, seconds: u32, tokens: i64) {
        let sum = self.tokens_by_lifetime.entry(seconds).or_insert(0);
        *sum = sum.saturating_add(tokens);
    }
}

/// The rows the per-lifetime read returns: those carrying a positive write
/// total. A zero total contributes no tokens to any lifetime, so skipping it
/// changes no price.
///
/// The unary `+` keeps the term from implying the predicate of the partial
/// index over the same rows, which holds none of the columns the read needs:
/// the planner would pick it over the covering index and visit every row.
macro_rules! write_total_rows {
    () => {
        "+cache_write_tokens > 0"
    };
}

/// The statement, with the bucket expression and the trailing client column
/// (empty at the base grain) as its parameters: one result row per ledger row
/// carrying a positive write total, with its fine group key, bucket, total and
/// raw split. No grouping in SQL: each split is parsed and folded per row in
/// Rust (see [`fold_row`]).
macro_rules! cache_lifetimes_sql {
    ($bucket:literal, $client:expr) => {
        concat!(
            "SELECT ",
            fine_key!(credential_source_expr!()),
            ", ",
            $bucket,
            ", cache_write_tokens, cache_write_lifetimes",
            $client,
            "
    FROM requests
    WHERE ",
            read_filters!(),
            "
      AND ",
            write_total_rows!()
        )
    };
}

pub const CACHE_LIFETIMES_SQL: &str = cache_lifetimes_sql!("0", "");

/// [`CACHE_LIFETIMES_SQL`] split further by the same bucket index the series
/// aggregate groups on (`?7` is the bucket width, `?8` its anchor).
pub const CACHE_LIFETIMES_BUCKETED_SQL: &str = cache_lifetimes_sql!("(ts_start - ?8) / ?7", "");

/// The `(unbucketed, bucketed)` statements at `grain`.
pub(super) const fn lifetimes_statements(grain: Grain) -> (&'static str, &'static str) {
    match grain {
        Grain::Base => (CACHE_LIFETIMES_SQL, CACHE_LIFETIMES_BUCKETED_SQL),
        Grain::Client => (
            cache_lifetimes_sql!("0", concat!(", ", client_expr!())),
            cache_lifetimes_sql!("(ts_start - ?8) / ?7", concat!(", ", client_expr!())),
        ),
    }
}

/// Per-lifetime cache writes of the rows carrying a write total, keyed by fine
/// group and bucket index. The unbucketed read puts every row in bucket 0.
pub(super) type LifetimesByRow = HashMap<(GroupKey, i64), CacheWriteLifetimes>;

/// Read the per-lifetime writes of the rows carrying a positive write total,
/// for every fine group in the window. With `bucket_width_ms`, each group is
/// further split by bucket index. Legacy writes are not read here; see
/// [`attach`].
pub(super) fn read_lifetimes(
    tx: &Transaction<'_>,
    window: &ReadWindow<'_>,
    bucket_width_ms: Option<i64>,
    limit: &ReadLimit,
) -> Result<LifetimesByRow, QueryError> {
    let (unbucketed, bucketed) = lifetimes_statements(window.grain);
    let mut out = LifetimesByRow::new();
    match bucket_width_ms {
        None => {
            let mut stmt = tx.prepare(unbucketed)?;
            let mut rows = stmt.query(window.params())?;
            while let Some(row) = rows.next()? {
                limit.check()?;
                fold_row(row, window.grain, &mut out)?;
            }
        }
        Some(width_ms) => {
            let mut stmt = tx.prepare(bucketed)?;
            let mut rows = stmt.query(window.bucketed_params(&width_ms))?;
            while let Some(row) = rows.next()? {
                limit.check()?;
                fold_row(row, window.grain, &mut out)?;
            }
        }
    }
    Ok(out)
}

fn fold_row(row: &Row<'_>, grain: Grain, out: &mut LifetimesByRow) -> rusqlite::Result<()> {
    let key = read_group_key(row, grain)?;
    let bucket: i64 = row.get(GROUP_KEY_COLUMNS)?;
    let total: i64 = row.get(GROUP_KEY_COLUMNS + 1)?;
    let split = match row.get_ref(GROUP_KEY_COLUMNS + 2)? {
        ValueRef::Text(text) => parse_split(text),
        _ => Vec::new(),
    };
    add_row(out.entry((key, bucket)).or_default(), total, &split);
    Ok(())
}

/// Fold one ledger row into its fine group: every counting entry adds to its
/// lifetime; the row's total beyond its own split sum is unknown, and a split
/// summing above the total flags the group invalid instead.
fn add_row(acc: &mut CacheWriteLifetimes, total: i64, split: &[(u32, i64)]) {
    let mut split_sum: i64 = 0;
    for &(seconds, tokens) in split {
        acc.add_lifetime(seconds, tokens);
        split_sum = split_sum.saturating_add(tokens);
    }
    if split_sum > total {
        acc.invalid_split = true;
    } else {
        acc.unknown_tokens = acc.unknown_tokens.saturating_add(total - split_sum);
    }
}

/// The counting entries of a stored split, in document order (a repeated key
/// counts each time). Text that is not a JSON object yields none.
///
/// An entry counts when its value is a JSON integer (a boolean, a float or an
/// integer outside `i64` does not) that is not negative, under a key that is a
/// positive decimal lifetime fitting `u32` seconds with no leading zero. Any
/// other entry counts toward neither a lifetime nor the split sum, so its
/// tokens stay unknown.
fn parse_split(text: &[u8]) -> Vec<(u32, i64)> {
    serde_json::from_slice::<SplitEntries>(text)
        .map(|entries| entries.0)
        .unwrap_or_default()
}

fn lifetime_seconds(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    let leading_digit = matches!(bytes.first(), Some(b'1'..=b'9'));
    if !leading_digit || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse().ok()
}

/// A split document's counting entries; deserializes only from an object.
struct SplitEntries(Vec<(u32, i64)>);

impl<'de> Deserialize<'de> for SplitEntries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(SplitVisitor)
    }
}

struct SplitVisitor;

impl<'de> Visitor<'de> for SplitVisitor {
    type Value = SplitEntries;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object of lifetime seconds to tokens")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<SplitEntries, A::Error> {
        let mut entries = Vec::new();
        while let Some((LifetimeKey(key), value)) = map.next_entry::<LifetimeKey, SplitTokens>()? {
            if let (Some(seconds), SplitTokens::Counted(tokens)) = (key, value) {
                entries.push((seconds, tokens));
            }
        }
        Ok(SplitEntries(entries))
    }
}

/// One split entry's key as lifetime seconds, `None` when it is not one.
struct LifetimeKey(Option<u32>);

impl<'de> Deserialize<'de> for LifetimeKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(KeyVisitor)
    }
}

struct KeyVisitor;

impl Visitor<'_> for KeyVisitor {
    type Value = LifetimeKey;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object key")
    }

    fn visit_str<E>(self, key: &str) -> Result<LifetimeKey, E> {
        Ok(LifetimeKey(lifetime_seconds(key)))
    }
}

/// One split entry's value: a non-negative `i64` integer counts; any other
/// JSON value is consumed and ignored.
enum SplitTokens {
    Counted(i64),
    Ignored,
}

impl<'de> Deserialize<'de> for SplitTokens {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(TokensVisitor)
    }
}

struct TokensVisitor;

impl<'de> Visitor<'de> for TokensVisitor {
    type Value = SplitTokens;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_i64<E>(self, v: i64) -> Result<SplitTokens, E> {
        Ok(if v >= 0 {
            SplitTokens::Counted(v)
        } else {
            SplitTokens::Ignored
        })
    }

    fn visit_u64<E>(self, v: u64) -> Result<SplitTokens, E> {
        Ok(i64::try_from(v).map_or(SplitTokens::Ignored, SplitTokens::Counted))
    }

    fn visit_f64<E>(self, _: f64) -> Result<SplitTokens, E> {
        Ok(SplitTokens::Ignored)
    }

    fn visit_bool<E>(self, _: bool) -> Result<SplitTokens, E> {
        Ok(SplitTokens::Ignored)
    }

    fn visit_str<E>(self, _: &str) -> Result<SplitTokens, E> {
        Ok(SplitTokens::Ignored)
    }

    fn visit_unit<E>(self) -> Result<SplitTokens, E> {
        Ok(SplitTokens::Ignored)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SplitTokens, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(SplitTokens::Ignored)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<SplitTokens, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(SplitTokens::Ignored)
    }
}

/// Add `from` into `into`: the per-lifetime writes of the same fine group
/// and bucket, read from two parts of the window.
pub(super) fn merge_lifetimes(into: &mut CacheWriteLifetimes, from: CacheWriteLifetimes) {
    let CacheWriteLifetimes {
        tokens_by_lifetime,
        unknown_tokens,
        invalid_split,
    } = from;
    for (seconds, tokens) in tokens_by_lifetime {
        into.add_lifetime(seconds, tokens);
    }
    into.unknown_tokens = into.unknown_tokens.saturating_add(unknown_tokens);
    into.invalid_split |= invalid_split;
}

/// Attach every row's per-lifetime writes (see [`attach`]).
///
/// Every lifetime entry was read under the same predicate and key as the rows,
/// so one left over means the two statements disagree; it is an error because
/// a row whose writes went missing is otherwise priced as if it had none.
pub(super) fn attach_all(
    rows: &mut [BucketedFineRow],
    mut lifetimes: LifetimesByRow,
    limit: &ReadLimit,
) -> Result<(), QueryError> {
    for (row, bucket) in rows {
        limit.check()?;
        attach(&mut row.agg, *bucket, &mut lifetimes);
    }
    if !lifetimes.is_empty() {
        return Err(QueryError::UnmatchedLifetimes);
    }
    Ok(())
}

/// Attach one row's per-lifetime writes, taking them out of `lifetimes` and
/// merging the row's own legacy column sums in as the 300 s and 3600 s
/// lifetimes. A legacy column adds its lifetime only when some ledger row in
/// the group reported it, a reported zero included. A row with no reported
/// write gets an empty set.
fn attach(row: &mut AggRow, bucket: i64, lifetimes: &mut LifetimesByRow) {
    let mut found = lifetimes
        .remove(&(row.key.clone(), bucket))
        .unwrap_or_default();
    if row.cache_write_5m_present > 0 {
        found.add_lifetime(LEGACY_5M_SECONDS, row.cache_write_5m);
    }
    if row.cache_write_1h_present > 0 {
        found.add_lifetime(LEGACY_1H_SECONDS, row.cache_write_1h);
    }
    row.cache_write_lifetimes = Some(found);
}

/// [`super::aggregate`] with each row's per-lifetime cache writes attached, for
/// a caller that prices the rows, so its rows are also split by credential
/// source. Both statements read one snapshot.
pub fn aggregate_with_cache_lifetimes(
    db: &UsageDb,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<AggRow>, QueryError> {
    let tx = db.conn().unchecked_transaction()?;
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
    let limit = ReadLimit::unbounded();
    let mut rows = read_fine_rows(&tx, &window, None, &limit)?;
    let lifetimes = read_lifetimes(&tx, &window, None, &limit)?;
    // A read-only transaction has nothing to commit; finishing releases the
    // snapshot.
    tx.finish()?;
    attach_all(&mut rows, lifetimes, &limit)?;
    Ok(rows.into_iter().map(|(row, _)| row.agg).collect())
}

#[cfg(test)]
#[path = "cache_lifetimes_tests.rs"]
mod tests;
