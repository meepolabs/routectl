//! Unit tests for `usage_capture` token-column stamping. Split out so
//! `usage_capture.rs` stays under the project's 800-line file ceiling.
//! Loaded via `#[cfg(test)] #[path = "usage_capture_tests.rs"] mod tests;`
//! from `usage_capture.rs`. `super::*` resolves to the `usage_capture`
//! module, so these tests reach the guard's private `record` field
//! directly to pin the persisted token columns.
//!
//! Coverage: the DB `input_tokens` column must hold cache-EXCLUSIVE new
//! input -- the inverse of `sum_prompt_tokens` -- so the disjoint cost
//! dimensions (input / cache_read / cache_write_*) do not double-count
//! cached tokens. Both capture sites (`observe_response`,
//! `observe_chunk`) must agree, and the None-vs-Some(0) contract must
//! survive the subtraction. The cache-decision columns additionally carry
//! one END-TO-END test that dispatches through a real Router, so the
//! persisted tokens are pinned to what the router decided rather than to a
//! hand-built meta.

use super::*;
use routectl_core::schema::CacheCreation;
use routectl_core::{
    ChatChunk, ChatResponse, Choice, ChunkChoice, ChunkDelta, EvidenceSource, FailurePhase,
    Message, MessageContent, Role, Usage, UsageDelta,
};
use routectl_usage::{CHANNEL_CAPACITY, UsageHandle, UsageWriter};

use crate::server::test_support::drain_usage_writer_strict;

/// A throwaway usage handle for guard construction. The tests assert on
/// the in-memory `record` before `finalize`, so the writer is never
/// drained -- it only has to exist so `UsageCapture::new` has a handle.
/// The dir is a reaped per-process one rather than a scoped guard: a test
/// that drops the writer without draining it would otherwise race the writer
/// thread's open, which recreates a removed parent dir.
fn dummy_handle() -> (UsageHandle, UsageWriter, std::path::PathBuf) {
    let dir = crate::test_usage_dir::usage_dir();
    let db_path = dir.join("usage.db");
    let (handle, writer) = UsageWriter::start(db_path, CHANNEL_CAPACITY, 0);
    (handle, writer, dir)
}

/// A `UsageCapture` over a minimal draft, ready for `observe_*` calls.
fn capture() -> (UsageCapture, UsageWriter, std::path::PathBuf) {
    let req = routectl_core::ChatRequest {
        model: "m".to_string(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };
    let draft = build_usage_draft(
        "anthropic",
        &req,
        "req-1".to_string(),
        routectl_usage::Harness::Other,
    );
    let (handle, writer, dir) = dummy_handle();
    (
        UsageCapture::new(
            draft,
            handle,
            "ingress-1".to_string(),
            routectl_core::RequestObservation::new(),
        ),
        writer,
        dir,
    )
}

/// A non-streaming response whose usage carries the Anthropic-style
/// cache-inclusive `prompt_tokens` plus the disjoint cache columns.
fn response_with_cache(
    prompt: Option<u32>,
    cache_read: Option<u32>,
    cache_creation_aggregate: Option<u32>,
    cache_write_5m: Option<u32>,
) -> ChatResponse {
    let usage = prompt.map(|p| Usage {
        prompt_tokens: p,
        completion_tokens: 50,
        total_tokens: p + 50,
        cache_read_input_tokens: cache_read,
        cache_creation_input_tokens: cache_creation_aggregate,
        cache_creation: cache_write_5m.map(|v| CacheCreation::from_lifetimes([(300, v)])),
        ..Default::default()
    });
    ChatResponse {
        id: "resp-1".into(),
        model: "m".into(),
        choices: vec![Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        usage,
        ..Default::default()
    }
}

/// A terminal stream chunk carrying the same cumulative usage delta
/// Anthropic emits on `message_delta`.
fn chunk_with_cache(
    prompt: Option<u32>,
    cache_read: Option<u32>,
    cache_creation_aggregate: Option<u32>,
    cache_write_5m: Option<u32>,
) -> ChatChunk {
    let usage = prompt.map(|p| UsageDelta {
        prompt_tokens: Some(p),
        completion_tokens: Some(50),
        total_tokens: Some(p + 50),
        cache_read_input_tokens: cache_read,
        cache_creation_input_tokens: cache_creation_aggregate,
        cache_creation: cache_write_5m.map(|v| CacheCreation::from_lifetimes([(300, v)])),
        ..Default::default()
    });
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta::default(),
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        usage,
        ..Default::default()
    }
}

#[test]
fn observe_response_stores_cache_exclusive_input() {
    // Arrange: prompt is cache-INCLUSIVE (100 new + 600 read + 300 create).
    let (mut cap, _w, _dir) = capture();
    let resp = response_with_cache(Some(1000), Some(600), Some(300), Some(300));

    // Act
    cap.observe_response(&resp);

    // Assert: input is the cache-EXCLUSIVE new input only.
    assert_eq!(cap.record.input_tokens, Some(100_u64));
    // The disjoint cache columns carry the read, the write total and its
    // split; the legacy per-TTL columns stay empty.
    assert_eq!(cap.record.cache_read, Some(600_u64));
    assert_eq!(cap.record.cache_write_tokens, Some(300_u64));
    assert_eq!(
        cap.record.cache_write_lifetimes,
        Some(std::collections::BTreeMap::from([(300, 300_u64)]))
    );
    assert_eq!(cap.record.cache_write_5m, None);
    assert_eq!(cap.record.cache_write_1h, None);
    assert_eq!(cap.record.output_tokens, Some(50_u64));
}

#[test]
fn observe_chunk_matches_response_for_same_usage() {
    // Arrange: a terminal chunk carrying the identical cumulative usage.
    let (mut cap, _w, _dir) = capture();
    let chunk = chunk_with_cache(Some(1000), Some(600), Some(300), Some(300));

    // Act
    cap.observe_chunk(&chunk);

    // Assert: parity with observe_response -- cache-exclusive new input.
    assert_eq!(cap.record.input_tokens, Some(100_u64));
    assert_eq!(cap.record.cache_read, Some(600_u64));
    assert_eq!(cap.record.cache_write_tokens, Some(300_u64));
    assert_eq!(
        cap.record.cache_write_lifetimes,
        Some(std::collections::BTreeMap::from([(300, 300_u64)]))
    );
    assert_eq!(cap.record.cache_write_5m, None);
}

#[test]
fn a_split_without_a_total_is_both_subtracted_from_input_and_recorded() {
    // Arrange: a cache-inclusive prompt of 100 new + 600 read + 300 written,
    // whose usage states the 300 only as a lifetime split with no total.
    type Observe = fn(&mut UsageCapture);
    let rows: [(&str, Observe); 2] = [
        ("complete", |cap| {
            cap.observe_response(&response_with_cache(Some(1000), Some(600), None, Some(300)));
        }),
        ("stream", |cap| {
            cap.observe_chunk(&chunk_with_cache(Some(1000), Some(600), None, Some(300)));
        }),
    ];
    for (path, observe) in rows {
        let (mut cap, _w, _dir) = capture();

        // Act
        observe(&mut cap);

        // Assert: the split sum leaves input and is the recorded write total.
        assert_eq!(cap.record.input_tokens, Some(100_u64), "{path}: input");
        assert_eq!(
            cap.record.cache_write_tokens,
            Some(300_u64),
            "{path}: total"
        );
        assert_eq!(
            cap.record.cache_write_lifetimes,
            Some(std::collections::BTreeMap::from([(300, 300_u64)])),
            "{path}: split"
        );
    }
}

#[test]
fn observe_response_absent_usage_leaves_input_none() {
    // Arrange: no usage on the response at all.
    let (mut cap, _w, _dir) = capture();
    let resp = response_with_cache(None, None, None, None);

    // Act
    cap.observe_response(&resp);

    // Assert: None preserved (never coerced to Some(0)).
    assert_eq!(cap.record.input_tokens, None);
}

#[test]
fn observe_response_no_cache_fields_keeps_full_prompt() {
    // Arrange: prompt present, both cache_read and cache_creation absent.
    let (mut cap, _w, _dir) = capture();
    let resp = response_with_cache(Some(1000), None, None, None);

    // Act
    cap.observe_response(&resp);

    // Assert: nothing to subtract => input equals the full prompt.
    assert_eq!(cap.record.input_tokens, Some(1000_u64));
}

#[test]
fn observe_response_fully_cached_prompt_stores_zero() {
    // Arrange: prompt == cache_read + cache_creation exactly (700+300).
    let (mut cap, _w, _dir) = capture();
    let resp = response_with_cache(Some(1000), Some(700), Some(300), None);

    // Act
    cap.observe_response(&resp);

    // Assert: a fully-cached prompt is a real Some(0), not None.
    assert_eq!(cap.record.input_tokens, Some(0_u64));
}

// -------- calibration evidence: the cache-inclusive prompt total ----------
//
// The evidence denominator is the canonical `prompt_tokens`, which is
// cache-INCLUSIVE on every egress. The whole reason it gets its own column
// rather than being reconstructed from `input_tokens` plus the cache columns
// is that `input_tokens` is the cache-EXCLUSIVE residual, and its subtraction
// uses the AGGREGATE cache-creation total, which is never persisted -- only
// the frequently-absent per-TTL split is. The fully-cached case below is the
// sharpest form of that: the residual is 0 while the real prompt total is the
// entire window.
//
// These assert on the PERSISTED row, not the in-memory draft: `finalize`
// stamps the admission decision and moves the record into the writer in one
// step, so the ledger is the only place the decision is observable -- which
// makes these the end-to-end round-trip proof as well.

/// A capture plus everything needed to drain it to disk and read the row
/// back: the handle (to poll the persisted counter), the writer (to flush on
/// shutdown), the tempdir guard, and the DB path.
fn capture_over_a_readable_db() -> (
    UsageCapture,
    UsageHandle,
    UsageWriter,
    tempfile::TempDir,
    std::path::PathBuf,
) {
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    let (handle, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);
    let req = routectl_core::ChatRequest {
        model: "m".to_string(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };
    let draft = build_usage_draft(
        "anthropic",
        &req,
        "calib-row".to_string(),
        routectl_usage::Harness::Other,
    );
    let cap = UsageCapture::new(
        draft,
        handle.clone(),
        "ingress-1".to_string(),
        routectl_core::RequestObservation::new(),
    );
    (cap, handle, writer, dir, db_path)
}

/// The persisted `(calib_estimated_tokens, calib_prompt_tokens)` pair.
fn persisted_evidence_pair(path: &std::path::Path) -> (Option<i64>, Option<i64>) {
    let conn = rusqlite::Connection::open(path).expect("read open");
    conn.query_row(
        "SELECT calib_estimated_tokens, calib_prompt_tokens \
         FROM requests WHERE request_id='calib-row'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .expect("row")
}

/// Spin until the writer has persisted `want` rows or a deadline passes.
fn wait_persisted(handle: &UsageHandle, want: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while handle.counters().persisted() < want {
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    true
}

#[tokio::test]
async fn fully_cached_prompt_records_the_whole_cache_inclusive_total() {
    // Arrange: every one of the 1000 prompt tokens came from cache (700
    // read + 300 created), so the cache-EXCLUSIVE residual is exactly 0.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let resp = response_with_cache(Some(1000), Some(700), Some(300), None);

    // Act
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: the persisted evidence total is the FULL prompt. Sourcing it
    // from the cache-exclusive `input_tokens` column would store 0 here --
    // this exact number is why the column exists.
    let (_, prompt) = persisted_evidence_pair(&path);
    assert_eq!(
        prompt,
        Some(1000),
        "the evidence total must be the cache-inclusive prompt"
    );
    let residual: Option<i64> = rusqlite::Connection::open(&path)
        .expect("read open")
        .query_row(
            "SELECT input_tokens FROM requests WHERE request_id='calib-row'",
            [],
            |r| r.get(0),
        )
        .expect("row");
    assert_eq!(
        residual,
        Some(0),
        "sanity: the cache-exclusive residual really is zero for this request"
    );
}

#[tokio::test]
async fn streaming_fully_cached_prompt_records_the_whole_cache_inclusive_total() {
    // Arrange: the terminal delta carries the same cumulative usage.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let chunk = chunk_with_cache(Some(1000), Some(700), Some(300), None);

    // Act
    cap.observe_chunk(&chunk);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: parity with the non-streaming path.
    let (_, prompt) = persisted_evidence_pair(&path);
    assert_eq!(prompt, Some(1000));
}

#[tokio::test]
async fn success_with_an_unreported_prompt_total_records_no_evidence() {
    // Arrange: usage present but the prompt total is a reported 0 -- the
    // canonical field is not optional, so an upstream that reports nothing
    // is indistinguishable from one reporting zero at this layer.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let resp = response_with_cache(Some(0), None, None, None);

    // Act
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: refused rather than stored -- a 0 denominator is a data bug,
    // not evidence.
    let (_, prompt) = persisted_evidence_pair(&path);
    assert_eq!(prompt, None);
}

#[tokio::test]
async fn non_success_outcome_records_no_evidence_even_with_a_reported_total() {
    // Arrange: a real prompt total observed, but the request then failed.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let resp = response_with_cache(Some(1000), Some(600), Some(300), None);

    // Act
    cap.observe_response(&resp);
    cap.finalize(Outcome::UpstreamError);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: a failed request pairs no trustworthy estimate with an actual.
    let (_, prompt) = persisted_evidence_pair(&path);
    assert_eq!(prompt, None);
}

#[tokio::test]
async fn both_evidence_values_round_trip_to_the_ledger_together() {
    // Arrange: the estimate arrives via the dispatch meta (as the router
    // stamps it) and the actual via the response usage.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let mut meta = any_dispatch_meta().await;
    meta.calib_estimated_tokens = Some(9_500);
    let resp = response_with_cache(Some(10_000), Some(4_000), Some(1_000), None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: raw numerator and denominator, both intact, neither averaged.
    assert_eq!(persisted_evidence_pair(&path), (Some(9_500), Some(10_000)));
}

#[tokio::test]
async fn a_non_success_outcome_persists_neither_half_of_a_populated_pair() {
    // Arrange: the estimate is already stamped (as `observe_meta` leaves it
    // the moment a target is dispatched) and a real prompt total was
    // observed -- then the request fails. This is the state that exposes a
    // half-admitted pair: the refusal has to reach BOTH columns.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let mut meta = any_dispatch_meta().await;
    meta.calib_estimated_tokens = Some(9_500);
    let resp = response_with_cache(Some(10_000), Some(4_000), Some(1_000), None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_response(&resp);
    cap.finalize(Outcome::UpstreamError);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: refused as a UNIT. A stored estimate with a NULL actual would
    // put the two columns in different populations, so an estimate-side
    // aggregate would count a sample the actual-side aggregate skips.
    assert_eq!(persisted_evidence_pair(&path), (None, None));
}

#[tokio::test]
async fn a_zero_prompt_total_persists_neither_half_of_a_populated_pair() {
    // Arrange: same populated estimate, a SUCCESS, but the upstream reports a
    // zero prompt total -- the other refusal, which must clear the pair too.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let mut meta = any_dispatch_meta().await;
    meta.calib_estimated_tokens = Some(9_500);
    let resp = response_with_cache(Some(0), None, None, None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert
    assert_eq!(persisted_evidence_pair(&path), (None, None));
}

/// A `UsageCapture` plus the handle (so tests can poll the persisted
/// counter) and the writer (so tests can drain it to disk on shutdown).
fn capture_with_handle() -> (UsageCapture, UsageHandle, UsageWriter, std::path::PathBuf) {
    let req = routectl_core::ChatRequest {
        model: "m".to_string(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };
    let draft = build_usage_draft(
        "anthropic",
        &req,
        "req-take".to_string(),
        routectl_usage::Harness::Other,
    );
    let (handle, writer, dir) = dummy_handle();
    let cap = UsageCapture::new(
        draft,
        handle.clone(),
        "ingress-1".to_string(),
        routectl_core::RequestObservation::new(),
    );
    (cap, handle, writer, dir)
}

#[tokio::test]
async fn finalize_then_drop_still_one_row() {
    // Arrange
    let (mut cap, handle, writer, _dir) = capture_with_handle();

    // Act: explicit finalize sets `finalized`; the trailing Drop sees the
    // flag and short-circuits (never touches the moved-out record).
    cap.finalize(Outcome::Ok);
    drop(cap);

    // Assert: the Drop guard does NOT emit a second row.
    assert!(wait_persisted(&handle, 1), "row not persisted");
    let counters = std::sync::Arc::clone(handle.counters());
    drop(handle);
    drain_usage_writer_strict(writer).await;
    assert_eq!(
        counters.persisted(),
        1,
        "finalize-then-drop must persist exactly one row"
    );
}

#[test]
fn thrash_fires_only_for_auto_emitted_create_without_read() {
    // Thrash: routectl auto-emitted, a cache entry was created, no read.
    assert!(is_cache_thrash(Some("auto_emitted"), 300, 0));

    // Healthy: created AND read -> the cache is working, not thrash.
    assert!(!is_cache_thrash(Some("auto_emitted"), 300, 600));

    // Auto-emitted but nothing created -> not thrash.
    assert!(!is_cache_thrash(Some("auto_emitted"), 0, 0));

    // Read-only hit on a pre-existing entry (no new creation this request)
    // -> not thrash; the cache is being used.
    assert!(!is_cache_thrash(Some("auto_emitted"), 0, 600));

    // Caller-supplied breakpoint -> routectl did not decide; never thrash.
    assert!(!is_cache_thrash(Some("caller_supplied"), 300, 0));

    // Skipped strategies -> never thrash.
    assert!(!is_cache_thrash(Some("auto_skipped:no_capability"), 300, 0));
    assert!(!is_cache_thrash(Some("volatile_vetoed"), 300, 0));

    // No strategy recorded (request never dispatched) -> never thrash.
    assert!(!is_cache_thrash(None, 300, 0));
}

#[test]
fn thrash_never_fires_for_any_decision_but_auto_emitted() {
    // Arrange: every decision token the router can record other than an
    // emitted breakpoint, each in the thrash-shaped create-without-read case.
    let others: Vec<&str> = routectl_core::cache_decision::CACHE_DECISION_TOKENS
        .iter()
        .copied()
        .filter(|token| *token != "auto_emitted")
        .collect();

    // Act
    let flagged: Vec<&str> = others
        .iter()
        .copied()
        .filter(|token| is_cache_thrash(Some(token), 300, 0))
        .collect();

    // Assert
    assert_eq!(others.len(), 9, "nine non-emitting decisions");
    assert!(flagged.is_empty(), "thrash flagged {flagged:?}");
}

#[test]
fn cache_hit_pct_zero_read_is_zero() {
    // Arrange / Act / Assert: no read against a real prompt is 0%.
    assert_eq!(cache_hit_pct(0, 1000), 0);
}

#[test]
fn cache_hit_pct_full_read_is_hundred() {
    // Arrange / Act / Assert: read == prompt is exactly 100%.
    assert_eq!(cache_hit_pct(1000, 1000), 100);
}

#[test]
fn cache_hit_pct_partial_read_is_integer_percent() {
    // Arrange / Act / Assert: 600 of 1000 -> 60% (integer truncation).
    assert_eq!(cache_hit_pct(600, 1000), 60);
    // 1 of 3 -> 33% (floor, not round).
    assert_eq!(cache_hit_pct(1, 3), 33);
}

#[test]
fn cache_hit_pct_zero_prompt_guards_divide() {
    // Arrange / Act / Assert: prompt == 0 yields 0%, never a panic.
    assert_eq!(cache_hit_pct(0, 0), 0);
    assert_eq!(cache_hit_pct(500, 0), 0);
}

// -------- observe_meta: forwarded-credential disambiguation ---------------
//
// `DispatchMeta` is `#[non_exhaustive]`, so it cannot be struct-literal
// constructed from outside `routectl-router` -- only the router builds one
// (see `ingress_handle_tests.rs`'s `recording_router_and_meta`, the same
// pattern reused here). `any_dispatch_meta` gets a REAL router-built meta
// from a one-entry chain over an unreachable upstream: `mark_target` runs
// BEFORE the upstream is ever touched, so the dispatch fails but the meta
// is still fully populated, with no network required. These tests then
// mutate the already-owned instance's public fields directly (legal
// regardless of `#[non_exhaustive]`, which blocks literal construction,
// not field mutation on an owned value) to exercise both branches of
// `observe_meta`'s marker-stamping without needing a full forwarded
// AnthropicApi chain wired through the factory.

pub(super) async fn any_dispatch_meta() -> routectl_router::DispatchMeta {
    use routectl_auth::{MemoryStore, SecretStore};
    use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let mut providers = BTreeMap::new();
    providers.insert(
        "p".to_string(),
        ProviderEntry::openai_compat("http://127.0.0.1:1", crate::test_secret::file_ref("k")),
    );
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), ModelEntry::new("p", "gpt-4o"));
    let mut aliases = BTreeMap::new();
    aliases.insert("a".to_string(), AliasValue::Single("m".to_string()));
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Arc::new(Config {
        providers,
        aliases,
        models,
        retry,
        ..Default::default()
    });
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let router = crate::server::build_router_from_config(config, secrets)
        .await
        .expect("build router");
    let req = routectl_core::ChatRequest {
        model: "a".to_string(),
        messages: vec![].into(),
        ..Default::default()
    };
    router
        .complete_with_options(req, Default::default())
        .await
        .meta
}

#[tokio::test]
async fn observe_meta_forwarded_credential_stamps_credential_source_marker() {
    // Arrange: simulate the forwarded branch `mark_target` takes --
    // served_upstream carries the client's model, and the marker is set.
    let mut meta = any_dispatch_meta().await;
    meta.served_forwarded_credential = true;
    meta.served_upstream = Some("opus".to_string());
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: the client's model lands in the `upstream` column, and the
    // disambiguation marker is stamped into the existing `extra` JSON
    // column rather than a new schema column.
    assert_eq!(cap.record.upstream, Some("opus".to_string()));
    assert_eq!(
        cap.record.extra,
        Some(serde_json::json!({"credential_source": "forwarded"})),
    );
}

#[tokio::test]
async fn observe_meta_own_credential_leaves_extra_untouched() {
    // Arrange: an own-lane meta -- `served_forwarded_credential` is false
    // by construction (mark_target's default for a non-forwarded target).
    let meta = any_dispatch_meta().await;
    assert!(!meta.served_forwarded_credential, "sanity: own lane");
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: byte-for-byte unchanged -- no disambiguation marker on an
    // own-credential row.
    assert_eq!(cap.record.extra, None);
}

#[tokio::test]
async fn observe_meta_forwarded_credential_preserves_existing_extra_keys() {
    // Arrange: `extra` already carries an unrelated marker (as
    // `mark_stream_stage` would leave it) before observe_meta runs.
    let mut meta = any_dispatch_meta().await;
    meta.served_forwarded_credential = true;
    let (mut cap, _w, _dir) = capture();
    cap.mark_stream_stage(StreamStage::MidStream);

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: additive -- both keys survive.
    assert_eq!(
        cap.record.extra,
        Some(serde_json::json!({
            "stream_stage": "mid_stream",
            "credential_source": "forwarded",
        })),
    );
}

// -------- observe_meta: seat (credential identity) ------------------------

#[tokio::test]
async fn observe_meta_copies_served_seat_into_the_seat_column() {
    // Arrange: a served OAuth seat identity on the router-built meta.
    let mut meta = any_dispatch_meta().await;
    meta.served_seat = Some("anthropic#a".to_string());
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert
    assert_eq!(cap.record.seat, Some("anthropic#a".to_string()));
}

#[tokio::test]
async fn observe_meta_leaves_seat_null_when_no_seat_was_served() {
    // Arrange: the file:// -backed chain in `any_dispatch_meta` yields no
    // credential identity, so the meta carries none.
    let meta = any_dispatch_meta().await;
    assert!(meta.served_seat.is_none(), "sanity: non-oauth credential");
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: the ledger column stays NULL rather than inheriting a draft
    // value.
    assert_eq!(cap.record.seat, None);
}

// -------- observe_meta: unified capability-event drain --------------------
//
// `observe_meta` drains `DispatchMeta`'s captured capability signals into the
// unified `capability_events` ledger via `try_send_capability_event` -- one
// row per event, stamped with the `(catalog_version, overlay_revision)` the
// ingress boundary reads off the router getters. Learned negatives map to
// `broken` rows, response-evidence observations to `verified` / `suspect`
// rows, probe-settled clears to `cleared` rows. These tests build a REAL
// router meta (`any_dispatch_meta`, the `#[non_exhaustive]` construction
// pattern above) and push events onto its public vecs, then assert the writer
// persists the mapped rows. The handle is
// dropped before the writer shutdown so the channel closes (repo learning:
// shutdown otherwise blocks on a deadline waiting for a channel that never
// closes).

fn wait_capability_persisted(handle: &UsageHandle, want: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while handle.counters().capability_events_persisted() < want {
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    true
}

fn learn_event(
    capability_key: &str,
    tier: routectl_core::SignalTier,
) -> routectl_router::router::CapabilityLearnEvent {
    routectl_router::router::CapabilityLearnEvent {
        persistence_generation: 1,
        incarnation: 1,
        state_key: "prov".to_string(),
        capability_key: capability_key.to_string(),
        provider_kind: "anthropic-api".to_string(),
        signal_tier: tier,
        observations: 2,
        upstream_status: 400,
        remapped: false,
        request_features: vec!["web_search".to_string(), "prefill".to_string()],
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        value: None,
    }
}

fn observe_event(
    capability_key: &str,
    direction: routectl_router::ObservationDirection,
    evidence_class: &str,
) -> routectl_router::router::CapabilityObserveEvent {
    routectl_router::router::CapabilityObserveEvent {
        persistence_generation: 1,
        incarnation: 1,
        state_key: "prov".to_string(),
        capability_key: capability_key.to_string(),
        provider_kind: "anthropic-api".to_string(),
        evidence_class: evidence_class.to_string(),
        direction,
        signal_tier: routectl_core::SignalTier::Inferred,
        source: EvidenceSource::Live,
        request_features: vec!["web_search".to_string()],
    }
}

fn cleared_event(capability_key: &str) -> routectl_router::router::CapabilityClearedEvent {
    routectl_router::router::CapabilityClearedEvent {
        persistence_generation: 1,
        incarnation: 1,
        state_key: "prov".to_string(),
        capability_key: capability_key.to_string(),
        provider_kind: "anthropic-api".to_string(),
    }
}

/// Drain `meta` through `observe_meta` against a fresh on-disk usage DB, wait
/// for `want` capability rows to persist, and return an open connection to the
/// DB (plus the owning tempdir the caller must keep alive) for row assertions.
/// Shuts the writer down (dropping the handle first) so every enqueued row has
/// flushed before the read.
async fn drain_and_open(
    meta: &routectl_router::DispatchMeta,
    catalog: u32,
    overlay: u64,
    want: u64,
) -> (rusqlite::Connection, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    let (handle, writer) =
        routectl_usage::UsageWriter::start(db_path.clone(), routectl_usage::CHANNEL_CAPACITY, 0);
    let draft = build_usage_draft(
        "anthropic",
        &minimal_request(),
        "req-cap".to_string(),
        routectl_usage::Harness::Other,
    );
    let mut cap = UsageCapture::new(
        draft,
        handle.clone(),
        "ingress-1".to_string(),
        routectl_core::RequestObservation::new(),
    );
    cap.observe_meta(meta, catalog, overlay);
    assert!(
        wait_capability_persisted(&handle, want),
        "capability events not persisted"
    );
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let conn = rusqlite::Connection::open(&db_path).expect("read db");
    (conn, dir)
}

#[tokio::test]
async fn observe_meta_drains_each_capability_event_to_one_row() {
    // Arrange: two captured learn events ride the dispatch meta.
    let mut meta = any_dispatch_meta().await;
    meta.learned_capabilities = vec![
        learn_event("web_search", routectl_core::SignalTier::Inferred),
        learn_event("computer_use", routectl_core::SignalTier::SelfIdentifying),
    ];
    let (mut cap, handle, writer, _dir) = capture_with_handle();

    // Act: observe_meta drains both events into the writer.
    cap.observe_meta(&meta, 7, 3);

    // Assert: N events -> N enqueued and N persisted rows.
    assert_eq!(handle.counters().capability_events_enqueued(), 2);
    assert!(
        wait_capability_persisted(&handle, 2),
        "capability events not persisted"
    );
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;
}

#[tokio::test]
async fn observe_meta_empty_capability_events_enqueues_nothing() {
    // Arrange: the common path -- no captured capability signals.
    let meta = any_dispatch_meta().await;
    assert!(
        meta.learned_capabilities.is_empty()
            && meta.capability_observations.is_empty()
            && meta.cleared_capabilities.is_empty(),
        "sanity: none captured"
    );
    let (mut cap, handle, writer, _dir) = capture_with_handle();

    // Act
    cap.observe_meta(&meta, 7, 3);

    // Assert: empty vecs enqueue nothing.
    assert_eq!(handle.counters().capability_events_enqueued(), 0);
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;
}

/// A reasoning-replay learn event shaped exactly as the router's replay
/// lifecycle emits it on commit: the target's lane as state key, scheme-tagged
/// capability key, self-identifying tier on a single corroborated
/// observation. The lifecycle that PRODUCES this shape is covered by the
/// router's own unit tests; here it is a fixture so the CLI drain is tested
/// without reaching into router internals.
fn replay_learn_event() -> routectl_router::router::CapabilityLearnEvent {
    routectl_router::router::CapabilityLearnEvent {
        persistence_generation: 1,
        incarnation: 1,
        state_key: "lane-target#wire-model".to_string(),
        capability_key: "reasoning_replay:codex".to_string(),
        provider_kind: "openai-responses".to_string(),
        signal_tier: routectl_core::SignalTier::SelfIdentifying,
        observations: 1,
        upstream_status: 400,
        remapped: false,
        request_features: vec!["reasoning_replay".to_string()],
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        value: None,
    }
}

#[tokio::test]
async fn observe_meta_drains_a_replay_negative_without_a_schema_change() {
    // Arrange: a reasoning-replay learn event rides the dispatch meta.
    let mut meta = any_dispatch_meta().await;
    meta.learned_capabilities = vec![replay_learn_event()];

    // Act: the drain runs over the shipped `learned_capabilities` seam.
    let (conn, _dir) = drain_and_open(&meta, 7, 3, 1).await;

    // Assert: one `broken` row on the existing columns -- open-set tokens
    // and normalized keys only. The row carries NO body and NO blob: the
    // only nullable payload columns are both empty, and every populated
    // column is a key or a closed-set token.
    let (lane, cap_key, verdict, phase, source, tier): (
        String,
        String,
        String,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT lane_key, capability, verdict, phase, source, tier \
             FROM capability_events",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .expect("one replay row");
    assert_eq!(lane, "lane-target#wire-model");
    assert_eq!(cap_key, "reasoning_replay:codex");
    assert_eq!(verdict, "broken");
    assert_eq!(phase, "f1");
    assert_eq!(source, "live");
    assert_eq!(tier, "self-identifying");
    let (ec, ut): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT evidence_class, upstream_token FROM capability_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("one replay row");
    assert!(ec.is_none(), "a replay row carries no evidence class");
    assert!(ut.is_none(), "a replay row carries no upstream token");
    // The lane key is derived from configuration, never from the model the
    // caller asked for.
    assert!(
        !lane.contains("gpt-4o"),
        "no caller model string in the row"
    );
}

#[tokio::test]
async fn observe_meta_learned_negative_maps_to_broken_row() {
    // Arrange: one inferred F1 learned negative.
    let mut meta = any_dispatch_meta().await;
    meta.learned_capabilities = vec![learn_event(
        "web_search",
        routectl_core::SignalTier::Inferred,
    )];

    // Act
    let (conn, _dir) = drain_and_open(&meta, 7, 3, 1).await;

    // Assert: a `broken` row -- phase / tier from the event, live source, no
    // evidence class / upstream token, revisions stamped from the boundary.
    let (lane, cap_key, verdict, phase, source, tier): (
        String,
        String,
        String,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT lane_key, capability, verdict, phase, source, tier \
             FROM capability_events",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .expect("one broken row");
    assert_eq!(lane, "prov");
    assert_eq!(cap_key, "web_search");
    assert_eq!(verdict, "broken");
    assert_eq!(phase, "f1");
    assert_eq!(source, "live");
    assert_eq!(tier, "inferred");
    let (ec, ut, cat, ovr): (Option<String>, Option<String>, i64, i64) = conn
        .query_row(
            "SELECT evidence_class, upstream_token, catalog_version, overlay_revision \
             FROM capability_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("one broken row");
    assert!(ec.is_none(), "broken row carries no evidence class");
    assert!(ut.is_none(), "broken row carries no upstream token");
    assert_eq!(cat, 7);
    assert_eq!(ovr, 3);
}

#[tokio::test]
async fn observe_meta_verified_observation_maps_to_verified_row() {
    // Arrange: one Verified response-evidence observation.
    let mut meta = any_dispatch_meta().await;
    meta.capability_observations = vec![observe_event(
        "structured_output",
        routectl_router::ObservationDirection::Verified,
        routectl_core::capability::SCHEMA_MISMATCH,
    )];

    // Act
    let (conn, _dir) = drain_and_open(&meta, 1, 1, 1).await;

    // Assert: a `verified` row -- phase f3, the pinned evidence-class token.
    let (verdict, phase, source, ec): (String, String, String, Option<String>) = conn
        .query_row(
            "SELECT verdict, phase, source, evidence_class FROM capability_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("one verified row");
    assert_eq!(verdict, "verified");
    assert_eq!(phase, "f3");
    assert_eq!(source, "live");
    assert_eq!(ec.as_deref(), Some("schema_mismatch"));
}

#[tokio::test]
async fn observe_meta_suspect_observation_maps_to_suspect_row() {
    // Arrange: one SuspectAbsence response-evidence observation.
    let mut meta = any_dispatch_meta().await;
    meta.capability_observations = vec![observe_event(
        "web_search",
        routectl_router::ObservationDirection::SuspectAbsence,
        routectl_core::capability::SEARCH_BLOCKS,
    )];

    // Act
    let (conn, _dir) = drain_and_open(&meta, 1, 1, 1).await;

    // Assert: a `suspect` row -- phase f3, the pinned evidence-class token.
    let (verdict, phase, ec): (String, String, Option<String>) = conn
        .query_row(
            "SELECT verdict, phase, evidence_class FROM capability_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("one suspect row");
    assert_eq!(verdict, "suspect");
    assert_eq!(phase, "f3");
    assert_eq!(ec.as_deref(), Some("search_blocks"));
}

#[tokio::test]
async fn observe_meta_probe_clear_maps_to_cleared_row() {
    // Arrange: one probe-settled clear rides the meta.
    let mut meta = any_dispatch_meta().await;
    meta.cleared_capabilities = vec![cleared_event("web_search")];

    // Act
    let (conn, _dir) = drain_and_open(&meta, 2, 5, 1).await;

    // Assert: a `cleared` row keyed on (lane, capability), live source, no
    // evidence class -- the replayer removes the resident negative by key.
    let (lane, cap_key, verdict, source, ec): (String, String, String, String, Option<String>) =
        conn.query_row(
            "SELECT lane_key, capability, verdict, source, evidence_class \
             FROM capability_events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .expect("one cleared row");
    assert_eq!(lane, "prov");
    assert_eq!(cap_key, "web_search");
    assert_eq!(verdict, "cleared");
    assert_eq!(source, "live");
    assert!(ec.is_none(), "cleared row carries no evidence class");
}

#[tokio::test]
async fn the_free_drain_persists_rows_for_a_surface_that_records_no_usage_row() {
    // The token-count endpoint settles envelope-field verdicts but writes no
    // `UsageRecord`, so it calls the free `drain_capability_events` directly
    // rather than through a `UsageCapture`. Both routes must produce the SAME
    // ledger rows: a settlement whose event row never persisted is what a warm
    // rebuild resurrects a verdict from, and that is exactly the bug a
    // no-usage-row surface would reintroduce silently.
    let mut meta = any_dispatch_meta().await;
    // A plain capability key: the drain maps whatever key it is handed, and it
    // has no field-namespace behavior to exercise. Spelling a field key here
    // would be a second compiled copy of that permanent prefix, which the
    // namespace owner's uniqueness scan refuses -- correctly, since a drifting
    // copy could re-partition persisted keys.
    meta.cleared_capabilities = vec![cleared_event("web_search")];

    // Act -- the free function, with NO capture and no draft in sight.
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    let (handle, writer) =
        routectl_usage::UsageWriter::start(db_path.clone(), routectl_usage::CHANNEL_CAPACITY, 0);
    drain_capability_events(&handle, &meta, 3, 7);
    assert!(
        wait_capability_persisted(&handle, 1),
        "the free drain must enqueue the capability row",
    );
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert -- the same row shape the capture route writes, boundary stamps
    // included (a rebuild filters on them).
    let conn = rusqlite::Connection::open(&db_path).expect("read db");
    let (lane, cap_key, verdict, source, catalog, overlay): (
        String,
        String,
        String,
        String,
        i64,
        i64,
    ) = conn
        .query_row(
            "SELECT lane_key, capability, verdict, source, catalog_version, overlay_revision \
             FROM capability_events",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .expect("one cleared row");
    assert_eq!(lane, "prov");
    assert_eq!(cap_key, "web_search");
    assert_eq!(verdict, "cleared");
    assert_eq!(source, "live");
    assert_eq!(catalog, 3, "the boundary stamps ride the free drain too");
    assert_eq!(overlay, 7);
}

fn minimal_request() -> routectl_core::ChatRequest {
    routectl_core::ChatRequest {
        model: "m".to_string(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

// -------- build_usage_draft: session_id sourced from inbound_session_key ----
//
// `build_usage_draft` no longer takes a separately-derived `session_id`
// parameter; it reads `req.routectl_internal.inbound_session_key` --
// the SAME canonical value the Anthropic ingress resolves (header THEN
// `metadata.session_id` fallback) and live calibration groups by. These
// tests drive the real ingress parse so the request carries a genuine
// `inbound_session_key`, then assert the draft's `session_id` column
// matches it exactly.

fn anthropic_request(
    headers: &axum::http::HeaderMap,
    body: serde_json::Value,
) -> routectl_core::ChatRequest {
    use crate::ingress::IngressAdapter;
    use crate::ingress::anthropic::AnthropicIngress;
    AnthropicIngress.parse_request_value(headers, body).unwrap()
}

#[test]
fn build_usage_draft_metadata_only_session_key_lands_in_session_id() {
    // Arrange: header absent, session identity only in body metadata.
    let body = serde_json::json!({
        "model": "m",
        "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 1024,
        "metadata": {"session_id": "sid-from-metadata"}
    });
    let req = anthropic_request(&axum::http::HeaderMap::new(), body);

    // Act
    let draft = build_usage_draft(
        "anthropic",
        &req,
        "req-meta".to_string(),
        routectl_usage::Harness::Other,
    );

    // Assert: the ledger row still gets a session identity even though
    // the header was never sent.
    assert_eq!(draft.session_id.as_deref(), Some("sid-from-metadata"));
}

#[test]
fn build_usage_draft_trims_header_derived_session_id() {
    // Arrange: the header carries leading/trailing whitespace.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "x-claude-code-session-id",
        axum::http::HeaderValue::from_str("  sid-from-header  ").unwrap(),
    );
    let body = serde_json::json!({
        "model": "m",
        "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 1024
    });
    let req = anthropic_request(&headers, body);

    // Act
    let draft = build_usage_draft(
        "anthropic",
        &req,
        "req-trim".to_string(),
        routectl_usage::Harness::Other,
    );

    // Assert: the untrimmed raw header value never reaches the ledger row.
    assert_eq!(draft.session_id.as_deref(), Some("sid-from-header"));
}

#[test]
fn build_usage_draft_header_wins_over_metadata_in_session_id() {
    // Arrange: both the header and body metadata carry a session id.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "x-claude-code-session-id",
        axum::http::HeaderValue::from_str("sid-from-header").unwrap(),
    );
    let body = serde_json::json!({
        "model": "m",
        "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 1024,
        "metadata": {"session_id": "sid-from-metadata"}
    });
    let req = anthropic_request(&headers, body);

    // Act
    let draft = build_usage_draft(
        "anthropic",
        &req,
        "req-both".to_string(),
        routectl_usage::Harness::Other,
    );

    // Assert
    assert_eq!(draft.session_id.as_deref(), Some("sid-from-header"));
}

#[test]
fn mark_stream_http_committed_stamps_200_when_unset() {
    // Arrange: a fresh capture with no http_status yet.
    let (mut cap, _w, _dir) = capture();
    assert_eq!(cap.record.http_status, None);

    // Act
    cap.mark_stream_http_committed();

    // Assert: the committed SSE head records the client 200.
    assert_eq!(cap.record.http_status, Some(200));
}

#[test]
fn mark_stream_http_committed_is_idempotent() {
    // Arrange
    let (mut cap, _w, _dir) = capture();

    // Act: repeated over the stream lifetime (once per successful send).
    cap.mark_stream_http_committed();
    cap.mark_stream_http_committed();
    cap.mark_stream_http_committed();

    // Assert: still exactly 200, never disturbed by the repeats.
    assert_eq!(cap.record.http_status, Some(200));
}

#[test]
fn observe_error_preserves_committed_200() {
    // Arrange: the SSE head already committed to 200.
    let (mut cap, _w, _dir) = capture();
    cap.mark_stream_http_committed();

    // Act: a mid-stream upstream failure arrives after the head committed.
    cap.observe_error(&Error::upstream("p", 503, "mid-stream boom"));

    // Assert: the transport status stays 200 (the failure rides
    // outcome / error_class, not http_status), and the class is recorded.
    assert_eq!(
        cap.record.http_status,
        Some(200),
        "observe_error must not overwrite a committed 200"
    );
    assert!(
        cap.record.error_class.is_some(),
        "error_class still recorded"
    );
}

#[test]
fn observe_error_stamps_upstream_status_when_uncommitted() {
    // Arrange: no head committed yet (pre-head failure).
    let (mut cap, _w, _dir) = capture();
    assert_eq!(cap.record.http_status, None);

    // Act
    cap.observe_error(&Error::upstream("p", 529, "overloaded"));

    // Assert: with no committed head, the pre-head recorder stamps the
    // real upstream transport status.
    assert_eq!(cap.record.http_status, Some(529));
}

#[test]
fn observe_error_status_zero_sentinel_stays_none() {
    // Arrange: a status-0 upstream error is a local gate / timeout sentinel.
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_error(&Error::upstream("p", 0, "local timeout"));

    // Assert: no real HTTP code -> http_status stays None.
    assert_eq!(cap.record.http_status, None);
}

// -------- observe_error: gated resolved_class stamp -----------------------

#[test]
fn observe_error_stamps_kebab_class_when_dispatch_reached() {
    // Arrange: the request reached a dispatch attempt, so provider_kind is
    // set (as observe_meta would have set it).
    let (mut cap, _w, _dir) = capture();
    cap.record.provider_kind = Some("openai-compat".to_string());

    // Act: a classifiable upstream failure (429 -> RateLimited).
    cap.observe_error(&Error::upstream("p", 429, "rate limited"));

    // Assert: the canonical kebab token lands in resolved_class.
    assert_eq!(cap.record.resolved_class, Some("rate-limited".to_string()));
}

#[test]
fn observe_error_stamps_bad_request_for_an_egress_refusal() {
    // Arrange: dispatch reached; the provider refused the request for a
    // shape its target cannot represent.
    let (mut cap, _w, _dir) = capture();
    cap.record.provider_kind = Some("openai-compat".to_string());

    // Act
    cap.observe_error(&Error::normalize_request(
        "p",
        "the target has no slot for this content",
        routectl_core::RefusalReason::Unrepresentable,
    ));

    // Assert
    assert_eq!(cap.record.resolved_class, Some("bad-request".to_string()));
}

#[test]
fn observe_error_leaves_resolved_class_null_pre_dispatch() {
    // Arrange: a pre-dispatch failure -- provider_kind was never set because
    // no dispatch attempt was reached (validation / local gate).
    let (mut cap, _w, _dir) = capture();
    assert!(
        cap.record.provider_kind.is_none(),
        "sanity: no dispatch reached"
    );

    // Act
    cap.observe_error(&Error::Validation(
        "bad body".into(),
        routectl_core::RefusalReason::FieldType,
    ));

    // Assert: no fake class is stamped; the row reads back "unclassified".
    assert!(
        cap.record.resolved_class.is_none(),
        "pre-dispatch failure must persist NULL resolved_class"
    );
}

#[test]
fn observe_error_stores_none_when_class_has_no_token() {
    // Arrange: dispatch reached, but the error classifies as Unknown (a
    // non-upstream, non-streaming variant), whose class_token is None.
    let (mut cap, _w, _dir) = capture();
    cap.record.provider_kind = Some("openai-compat".to_string());

    // Act
    cap.observe_error(&Error::Internal("boom".into()));

    // Assert: an unclassifiable failure stores NULL, not a fabricated token.
    assert!(
        cap.record.resolved_class.is_none(),
        "Unknown class (no token) must store NULL"
    );
}

#[tokio::test]
async fn unfinalized_drop_emits_single_cancelled_row_with_null_resolved_class() {
    // Arrange: a live capture that never finalizes explicitly.
    let (cap, handle, writer, dir) = capture_with_handle();
    let path = dir.join("usage.db");

    // Act: drop without finalize; the Drop guard finalizes the unobserved
    // exit as Cancelled. observe_error never ran, so resolved_class was
    // never stamped.
    drop(cap);

    // Assert: exactly one row, outcome cancelled, resolved_class NULL.
    assert!(wait_persisted(&handle, 1), "row not persisted");
    let counters = std::sync::Arc::clone(handle.counters());
    drop(handle);
    drain_usage_writer_strict(writer).await;
    assert_eq!(
        counters.persisted(),
        1,
        "an unfinalized Drop must emit exactly one row"
    );
    let conn = rusqlite::Connection::open(&path).expect("read open");
    let (outcome, resolved_class): (String, Option<String>) = conn
        .query_row("SELECT outcome, resolved_class FROM requests", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("row");
    assert_eq!(outcome, "cancelled");
    assert!(
        resolved_class.is_none(),
        "a cancelled row must carry NULL resolved_class"
    );
}

/// Build a terminal chunk carrying a Codex quota snapshot in its
/// `upstream_meta`, so `observe_chunk` -> `observe_quota` routes it
/// through the codex arm.
fn chunk_with_codex_quota(quota: routectl_core::CodexQuota) -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta::default(),
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        upstream_meta: Some(routectl_core::upstream_meta::UpstreamMeta::from_codex(
            quota,
        )),
        ..Default::default()
    }
}

/// A Codex snapshot matching the captured live wire values.
fn codex_quota_sample() -> routectl_core::CodexQuota {
    let mut quota = routectl_core::CodexQuota::default();
    quota.active_limit = Some("premium".into());
    quota.primary_used_percent = Some("16".into());
    quota.primary_reset_at = Some("1786210114".into());
    quota.extras = vec![
        ("secondary-used-percent".into(), "0".into()),
        ("bengalfox-limit-name".into(), "GPT-5.3-Codex-Spark".into()),
    ];
    quota
}

#[test]
fn observe_quota_normalizes_codex_percent_and_keeps_reset_in_seconds() {
    // Arrange: Codex reports used-percent on a 0-100 scale and
    // `primary-reset-at` as epoch SECONDS.
    let (mut cap, _w, _dir) = capture();
    let chunk = chunk_with_codex_quota(codex_quota_sample());

    // Act
    cap.observe_chunk(&chunk);

    // Assert: percent normalized to a 0-1 fraction, reset stored verbatim
    // (NOT multiplied to millis), claim from the active limit.
    assert_eq!(cap.record.quota_utilization, Some(0.16_f64));
    assert_eq!(cap.record.quota_reset, Some(1_786_210_114_i64));
    assert_eq!(cap.record.quota_claim.as_deref(), Some("premium"));
    assert_eq!(
        cap.record.quota_extras,
        Some(serde_json::json!({
            "secondary-used-percent": "0",
            "bengalfox-limit-name": "GPT-5.3-Codex-Spark"
        }))
    );
}

/// The captured account-wide Codex family, with the window length and reset
/// offset the routing reducer needs, and the instant it was observed at.
fn captured_codex_headers() -> (routectl_core::CodexQuota, std::time::SystemTime) {
    const RESET_AT_SECS: u64 = 1_786_210_114;
    const RESET_AFTER_SECS: u64 = 468_887;
    let mut quota = routectl_core::CodexQuota::default();
    quota.active_limit = Some("premium".into());
    quota.primary_used_percent = Some("16".into());
    quota.primary_reset_at = Some(RESET_AT_SECS.to_string());
    quota.extras = vec![
        ("primary-window-minutes".into(), "10080".into()),
        (
            "primary-reset-after-seconds".into(),
            RESET_AFTER_SECS.to_string(),
        ),
        ("secondary-used-percent".into(), "0".into()),
        ("secondary-window-minutes".into(), "0".into()),
    ];
    let observed =
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(RESET_AT_SECS - RESET_AFTER_SECS);
    (quota, observed)
}

/// The routing reducer and this ledger mapping convert the same Codex percent
/// at different bounds; for an in-range percent they must land on the same
/// fraction, bit for bit.
#[test]
fn the_ledger_and_the_routing_reducer_read_one_codex_percent_as_one_fraction() {
    // Arrange
    let (quota, observed) = captured_codex_headers();
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_chunk(&chunk_with_codex_quota(quota.clone()));
    let routed = routectl_router::codex_header_fractions_for_tests(&quota, observed);

    // Assert
    let ledger = cap
        .record
        .quota_utilization
        .expect("the ledger records the percent");
    assert_eq!(
        routed,
        vec![(7 * 86_400, None, ledger)],
        "one account-wide weekly window at the ledger's fraction"
    );
}

#[test]
fn observe_quota_leaves_unparseable_codex_numerics_none_without_failing_the_row() {
    // Arrange: garbage percent + an empty reset (the wire sends "" for an
    // unused window) must degrade to None while the row still stamps.
    let (mut cap, _w, _dir) = capture();
    let mut quota = codex_quota_sample();
    quota.primary_used_percent = Some("abc".into());
    quota.primary_reset_at = Some(String::new());
    let chunk = chunk_with_codex_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert
    assert_eq!(cap.record.quota_utilization, None);
    assert_eq!(cap.record.quota_reset, None);
    assert_eq!(cap.record.quota_claim.as_deref(), Some("premium"));
    assert!(cap.record.quota_extras.is_some());
}

#[test]
fn observe_quota_leaves_anthropic_only_columns_null_for_a_codex_response() {
    // Arrange: Codex has no status / overage counterpart.
    let (mut cap, _w, _dir) = capture();
    let chunk = chunk_with_codex_quota(codex_quota_sample());

    // Act
    cap.observe_chunk(&chunk);

    // Assert
    assert_eq!(cap.record.quota_status, None);
    assert_eq!(cap.record.quota_overage_status, None);
    assert_eq!(cap.record.quota_overage_utilization, None);
}

#[test]
fn observe_quota_populates_anthropic_only_columns_for_an_anthropic_response() {
    // Arrange: the reverse direction -- the codex arm must not have
    // displaced the Anthropic-only mapping.
    let (mut cap, _w, _dir) = capture();
    let mut quota = routectl_core::upstream_meta::AnthropicUnifiedQuota::default();
    quota.status = Some("allowed".into());
    quota.overage_status = Some("disabled".into());
    quota.overage_utilization = Some("0.05".into());
    let chunk = chunk_with_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert
    assert_eq!(cap.record.quota_status.as_deref(), Some("allowed"));
    assert_eq!(cap.record.quota_overage_status.as_deref(), Some("disabled"));
    assert_eq!(cap.record.quota_overage_utilization, Some(0.05_f64));
}

/// in its `upstream_meta`, so `observe_chunk` -> `observe_quota` lifts it
/// into the QUOTA columns.
fn chunk_with_quota(quota: routectl_core::upstream_meta::AnthropicUnifiedQuota) -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta::default(),
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        upstream_meta: Some(
            routectl_core::upstream_meta::UpstreamMeta::from_anthropic_unified(quota),
        ),
        ..Default::default()
    }
}

#[test]
fn observe_quota_lifts_parseable_utilization_and_reset_into_numeric_columns() {
    // Arrange: a snapshot whose numeric fields are valid decimal/integer
    // strings. `AnthropicUnifiedQuota` is `#[non_exhaustive]`, so it is
    // built from a default and mutated rather than via a struct literal.
    let (mut cap, _w, _dir) = capture();
    let mut quota = routectl_core::upstream_meta::AnthropicUnifiedQuota::default();
    quota.status = Some("allowed".into());
    quota.overage_status = Some("disabled".into());
    quota.utilization = Some("0.21".into());
    quota.overage_utilization = Some("0.05".into());
    quota.representative_claim = Some("five_hour".into());
    quota.reset = Some("1900000000".into());
    let chunk = chunk_with_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert: string columns copied verbatim, numeric columns parsed.
    assert_eq!(cap.record.quota_claim.as_deref(), Some("five_hour"));
    assert_eq!(cap.record.quota_status.as_deref(), Some("allowed"));
    assert_eq!(cap.record.quota_overage_status.as_deref(), Some("disabled"));
    assert_eq!(cap.record.quota_utilization, Some(0.21_f64));
    assert_eq!(cap.record.quota_overage_utilization, Some(0.05_f64));
    assert_eq!(cap.record.quota_reset, Some(1_900_000_000_i64));
    assert!(cap.record.quota_extras.is_none());
}

#[test]
fn observe_quota_leaves_unparseable_utilization_none_without_failing_the_row() {
    // Arrange: garbage numeric strings must NOT poison the row -- the
    // string columns still land, the numeric ones stay None.
    let (mut cap, _w, _dir) = capture();
    let mut quota = routectl_core::upstream_meta::AnthropicUnifiedQuota::default();
    quota.status = Some("allowed".into());
    quota.utilization = Some("not-a-number".into());
    quota.reset = Some("soon".into());
    quota.representative_claim = Some("five_hour".into());
    let chunk = chunk_with_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert: the row survives; unparseable numerics degrade to None.
    assert_eq!(cap.record.quota_status.as_deref(), Some("allowed"));
    assert_eq!(cap.record.quota_claim.as_deref(), Some("five_hour"));
    assert_eq!(cap.record.quota_utilization, None);
    assert_eq!(cap.record.quota_reset, None);
}

#[test]
fn observe_quota_rejects_non_finite_codex_utilization_while_stamping_the_row() {
    // Arrange: a hostile / broken upstream can send a percent that parses as
    // a float but is not storable in a REAL column.
    for raw in ["NaN", "inf", "-inf", "1e400", "-1"] {
        let (mut cap, _w, _dir) = capture();
        let mut quota = codex_quota_sample();
        quota.primary_used_percent = Some(raw.into());
        let chunk = chunk_with_codex_quota(quota);

        // Act
        cap.observe_chunk(&chunk);

        // Assert: utilization dropped, the rest of the row still stamps.
        assert_eq!(
            cap.record.quota_utilization, None,
            "{raw} must not reach the utilization column"
        );
        assert_eq!(cap.record.quota_claim.as_deref(), Some("premium"));
        assert_eq!(cap.record.quota_reset, Some(1_786_210_114_i64));
    }
}

#[test]
fn observe_quota_keeps_codex_utilization_above_one_hundred_percent() {
    // Arrange: an over-100% report is plausible (overage) and stays in band.
    let (mut cap, _w, _dir) = capture();
    let mut quota = codex_quota_sample();
    quota.primary_used_percent = Some("101".into());
    let chunk = chunk_with_codex_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert
    assert_eq!(cap.record.quota_utilization, Some(1.01_f64));
}

#[test]
fn observe_quota_rejects_non_finite_anthropic_utilization_while_stamping_the_row() {
    // Arrange: the Anthropic arm shares the same REAL columns, so it needs
    // the same guard.
    let (mut cap, _w, _dir) = capture();
    let mut quota = routectl_core::upstream_meta::AnthropicUnifiedQuota::default();
    quota.status = Some("allowed".into());
    quota.representative_claim = Some("five_hour".into());
    quota.utilization = Some("NaN".into());
    quota.overage_utilization = Some("inf".into());
    let chunk = chunk_with_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert
    assert_eq!(cap.record.quota_utilization, None);
    assert_eq!(cap.record.quota_overage_utilization, None);
    assert_eq!(cap.record.quota_status.as_deref(), Some("allowed"));
    assert_eq!(cap.record.quota_claim.as_deref(), Some("five_hour"));
}

#[test]
fn observe_quota_caps_extras_entry_count_and_value_length() {
    // Arrange: a header flood -- 200 entries, every value far over the
    // per-value byte cap.
    let (mut cap, _w, _dir) = capture();
    let mut quota = routectl_core::upstream_meta::AnthropicUnifiedQuota::default();
    quota.extras = (0..200)
        .map(|i| (format!("suffix-{i}"), "x".repeat(4096)))
        .collect();
    let chunk = chunk_with_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert
    let extras = cap.record.quota_extras.as_ref().expect("extras stamped");
    let object = extras.as_object().expect("extras is a JSON object");
    assert!(
        object.len() <= 64,
        "extras kept {} entries, cap is 64",
        object.len()
    );
    for (key, value) in object {
        let text = value.as_str().expect("extras values are strings");
        assert!(
            text.len() <= 1024,
            "{key} kept {} bytes, cap is 1024",
            text.len()
        );
    }
}

#[test]
fn observe_quota_truncates_multibyte_extras_value_on_a_char_boundary() {
    // Arrange: a value whose 1024-byte cut lands mid-codepoint.
    let (mut cap, _w, _dir) = capture();
    let mut quota = routectl_core::upstream_meta::AnthropicUnifiedQuota::default();
    quota.extras = vec![("wide".into(), "e\u{0301}".repeat(2000))];
    let chunk = chunk_with_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert: valid UTF-8 (guaranteed by the &str type) and within the cap.
    let extras = cap.record.quota_extras.as_ref().expect("extras stamped");
    let value = extras["wide"].as_str().expect("string value");
    assert!(value.len() <= 1024, "kept {} bytes", value.len());
    assert!(
        value.len() >= 1021,
        "truncation must keep the longest valid prefix, kept {}",
        value.len()
    );
}

// -------- observe_meta: context-reduction decision + counters -------------
//
// The decision token and the four counters ride the dispatch meta and land
// in their own typed ledger columns. They carry counts and a closed-set
// token only -- never payload bytes -- so the assertions below pin both the
// values AND the absence of any content column.

/// The persisted reduction columns of the `calib-row` request, in schema
/// order: decision, compressed, skipped, rejected, bytes_saved.
type PersistedReduction = (
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

fn persisted_reduction(path: &std::path::Path) -> PersistedReduction {
    let conn = rusqlite::Connection::open(path).expect("read open");
    conn.query_row(
        "SELECT reduction_decision, reduction_strings_compressed, \
         reduction_strings_skipped, reduction_strings_rejected, \
         reduction_bytes_saved FROM requests WHERE request_id='calib-row'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .expect("row")
}

/// A router-built meta carrying a populated reduction decision + counters.
async fn meta_with_reduction() -> routectl_router::DispatchMeta {
    let mut meta = any_dispatch_meta().await;
    meta.reduction_strategy = Some("applied");
    meta.reduction_strings_compressed = Some(7);
    meta.reduction_strings_skipped = Some(3);
    meta.reduction_strings_rejected = Some(2);
    meta.reduction_bytes_saved = Some(4_096);
    meta
}

#[test]
fn draft_leaves_every_reduction_column_null() {
    // Arrange / Act: a pre-dispatch draft, before any observe_meta.
    let (cap, _w, _dir) = capture();

    // Assert: NULL rather than a fabricated zero -- a row that never
    // dispatched has no measured reduction outcome.
    assert_eq!(cap.record.reduction_decision, None);
    assert_eq!(cap.record.reduction_strings_compressed, None);
    assert_eq!(cap.record.reduction_strings_skipped, None);
    assert_eq!(cap.record.reduction_strings_rejected, None);
    assert_eq!(cap.record.reduction_bytes_saved, None);
}

#[tokio::test]
async fn observe_meta_copies_the_decision_and_all_four_counters() {
    // Arrange
    let mut meta = meta_with_reduction().await;
    meta.reduction_strategy = Some("skipped:nothing-to-strip");
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: the token vocabulary is copied verbatim, counters intact.
    assert_eq!(
        cap.record.reduction_decision.as_deref(),
        Some("skipped:nothing-to-strip")
    );
    assert_eq!(cap.record.reduction_strings_compressed, Some(7));
    assert_eq!(cap.record.reduction_strings_skipped, Some(3));
    assert_eq!(cap.record.reduction_strings_rejected, Some(2));
    assert_eq!(cap.record.reduction_bytes_saved, Some(4_096));
}

#[tokio::test]
async fn observe_meta_leaves_reduction_columns_null_when_no_target_ran_reduction() {
    // Arrange: a meta whose reduction never ran -- no decision token, no
    // counters (the shape a count_tokens / unknown-alias / all-gate-blocked
    // dispatch leaves).
    let mut meta = any_dispatch_meta().await;
    meta.reduction_strategy = None;
    meta.reduction_strings_compressed = None;
    meta.reduction_strings_skipped = None;
    meta.reduction_strings_rejected = None;
    meta.reduction_bytes_saved = None;
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: absence stays absence -- never coerced to Some(0)/"".
    assert_eq!(cap.record.reduction_decision, None);
    assert_eq!(cap.record.reduction_strings_compressed, None);
    assert_eq!(cap.record.reduction_strings_skipped, None);
    assert_eq!(cap.record.reduction_strings_rejected, None);
    assert_eq!(cap.record.reduction_bytes_saved, None);
}

#[tokio::test]
async fn reduction_decision_and_counters_round_trip_on_the_success_path() {
    // Arrange
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let meta = meta_with_reduction().await;
    let resp = response_with_cache(Some(1000), Some(600), Some(300), None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert
    assert_eq!(
        persisted_reduction(&path),
        (
            Some("applied".to_string()),
            Some(7),
            Some(3),
            Some(2),
            Some(4_096)
        )
    );
}

#[tokio::test]
async fn reduction_decision_and_counters_round_trip_on_the_all_failed_path() {
    // Arrange: the reduction happened during the chain walk, then every
    // fallback entry failed -- the evidence pair is refused for such a row,
    // but the reduction observation is still what the dispatch measured.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let mut meta = meta_with_reduction().await;
    meta.calib_estimated_tokens = Some(9_500);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_error(&Error::upstream("p", 503, ""));
    cap.finalize(Outcome::UpstreamError);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: unaffected by the calibration refusal on the same row.
    assert_eq!(
        persisted_reduction(&path),
        (
            Some("applied".to_string()),
            Some(7),
            Some(3),
            Some(2),
            Some(4_096)
        )
    );
    assert_eq!(persisted_evidence_pair(&path), (None, None));
}

#[tokio::test]
async fn streaming_reduction_observation_matches_the_completion_path() {
    // Arrange: the same meta, observed over a stream instead of a response.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let meta = meta_with_reduction().await;
    let chunk = chunk_with_cache(Some(1000), Some(600), Some(300), None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_chunk(&chunk);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: parity with the completion path -- the observation comes from
    // the dispatch meta, so the egress shape cannot perturb it.
    assert_eq!(
        persisted_reduction(&path),
        (
            Some("applied".to_string()),
            Some(7),
            Some(3),
            Some(2),
            Some(4_096)
        )
    );
}

// -------- observe_meta: cache-placement decisions + prefix epoch ----------
//
// The two per-marker decision tokens and the prefix-epoch code ride the
// dispatch meta and land in their own typed ledger columns. Like the
// reduction columns above they carry a closed-set token and an INTEGER
// fact only -- never payload bytes.

/// The persisted cache-decision columns of the `calib-row` request, in
/// schema order: front decision, terminal decision, prefix epoch event.
type PersistedCacheDecision = (Option<String>, Option<String>, Option<i64>);

fn persisted_cache_decision(path: &std::path::Path) -> PersistedCacheDecision {
    let conn = rusqlite::Connection::open(path).expect("read open");
    conn.query_row(
        "SELECT cache_front_decision, cache_terminal_decision, \
         prefix_epoch_event FROM requests WHERE request_id='calib-row'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .expect("row")
}

/// A router-built meta carrying both marker decisions and an epoch code.
async fn meta_with_cache_decisions() -> routectl_router::DispatchMeta {
    let mut meta = any_dispatch_meta().await;
    meta.cache_front_decision = Some("auto_emitted");
    meta.cache_terminal_decision = Some("auto_emitted");
    meta.prefix_epoch_event = Some(routectl_usage::PREFIX_EPOCH_REWRITTEN);
    meta
}

#[test]
fn draft_leaves_every_cache_decision_column_null() {
    // Arrange / Act: a pre-dispatch draft, before any observe_meta.
    let (cap, _w, _dir) = capture();

    // Assert: NULL rather than a fabricated token -- a row that never
    // dispatched made no placement decision.
    assert_eq!(cap.record.cache_front_decision, None);
    assert_eq!(cap.record.cache_terminal_decision, None);
    assert_eq!(cap.record.prefix_epoch_event, None);
}

/// The usage schema documents the cache-decision column vocabulary in a DDL
/// comment, which SQLite keeps in the stored table SQL. Every token the core
/// vocabulary defines must be named there, so a token added in core without
/// a schema note fails here.
#[test]
fn usage_schema_comment_names_every_cache_decision_token() {
    // Arrange: the `requests` DDL exactly as a fresh usage DB stores it.
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db = routectl_usage::open(dir.path().join("usage.db")).expect("open usage db");
    let ddl: String = db
        .conn()
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'requests'",
            [],
            |r| r.get(0),
        )
        .expect("requests ddl");
    let (_, after_heading) = ddl
        .split_once("CACHE-BREAKPOINT DECISIONS")
        .expect("the cache-decision comment block is present");
    let (vocabulary_note, _) = after_heading
        .split_once("one contract-frozen vocabulary")
        .expect("the vocabulary note ends where it always has");

    // Act
    let missing: Vec<&str> = routectl_core::cache_decision::CACHE_DECISION_TOKENS
        .iter()
        .copied()
        .filter(|token| !vocabulary_note.contains(&format!("`{token}`")))
        .collect();

    // Assert
    assert!(
        !routectl_core::cache_decision::CACHE_DECISION_TOKENS.is_empty(),
        "the core vocabulary is non-empty"
    );
    assert!(
        vocabulary_note.contains("`auto_emitted`"),
        "positive control: the note lists tokens in backticks"
    );
    assert!(missing.is_empty(), "schema comment misses {missing:?}");
}

#[test]
fn draft_records_an_inference_from_an_unclassified_harness_with_zero_counts() {
    // Arrange / Act
    let (cap, _w, _dir) = capture();

    // Assert: what the row reads as until the request lifecycle fills it.
    assert_eq!(cap.record.operation, routectl_usage::Operation::Inference);
    assert!(!cap.record.probe);
    assert_eq!(cap.record.harness, routectl_usage::Harness::Other);
    assert_eq!(
        [
            cap.record.wire_losses,
            cap.record.translation_drops,
            cap.record.local_refusals,
            cap.record.field_repairs,
            cap.record.missing_terminals,
        ],
        [0; 5]
    );
}

#[tokio::test]
async fn observe_meta_copies_both_decision_tokens_and_the_epoch_code() {
    // Arrange: a front marker that found no region, a terminal marker that
    // emitted -- the independent-skip shape.
    let mut meta = meta_with_cache_decisions().await;
    meta.cache_front_decision = Some("auto_skipped:no_placement_region");
    meta.prefix_epoch_event = Some(routectl_usage::PREFIX_EPOCH_STABLE);
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: tokens copied verbatim, epoch code preserved.
    assert_eq!(
        cap.record.cache_front_decision.as_deref(),
        Some("auto_skipped:no_placement_region")
    );
    assert_eq!(
        cap.record.cache_terminal_decision.as_deref(),
        Some("auto_emitted")
    );
    assert_eq!(
        cap.record.prefix_epoch_event,
        Some(routectl_usage::PREFIX_EPOCH_STABLE)
    );
}

#[tokio::test]
async fn observe_meta_leaves_cache_decision_columns_null_when_placement_never_ran() {
    // Arrange: the shape a count_tokens / unknown-alias / all-gate-blocked
    // dispatch leaves -- no placement step, no session key for the detector.
    let mut meta = any_dispatch_meta().await;
    meta.cache_front_decision = None;
    meta.cache_terminal_decision = None;
    meta.prefix_epoch_event = None;
    let (mut cap, _w, _dir) = capture();

    // Act
    cap.observe_meta(&meta, 0, 0);

    // Assert: absence stays absence -- never coerced to a token or 0.
    assert_eq!(cap.record.cache_front_decision, None);
    assert_eq!(cap.record.cache_terminal_decision, None);
    assert_eq!(cap.record.prefix_epoch_event, None);
}

#[tokio::test]
async fn cache_decisions_round_trip_on_the_success_path() {
    // Arrange
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let meta = meta_with_cache_decisions().await;
    let resp = response_with_cache(Some(1000), Some(600), Some(300), None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert
    assert_eq!(
        persisted_cache_decision(&path),
        (
            Some("auto_emitted".to_string()),
            Some("auto_emitted".to_string()),
            Some(routectl_usage::PREFIX_EPOCH_REWRITTEN)
        )
    );
}

#[tokio::test]
async fn a_skipped_front_marker_persists_its_token_rather_than_null() {
    // Arrange: flat-string system, no typed tool -- the accepted coverage
    // gap whose SIZE this column exists to measure, so it must be a token.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let mut meta = meta_with_cache_decisions().await;
    meta.cache_front_decision = Some("auto_skipped:no_placement_region");
    meta.prefix_epoch_event = Some(routectl_usage::PREFIX_EPOCH_RESEEDED);
    let resp = response_with_cache(Some(1000), Some(600), Some(300), None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert
    assert_eq!(
        persisted_cache_decision(&path),
        (
            Some("auto_skipped:no_placement_region".to_string()),
            Some("auto_emitted".to_string()),
            Some(routectl_usage::PREFIX_EPOCH_RESEEDED)
        )
    );
}

#[tokio::test]
async fn cache_decisions_round_trip_on_the_all_failed_path() {
    // Arrange: placement ran during the chain walk, then every fallback
    // entry failed -- the decision is still what the dispatch measured.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let mut meta = meta_with_cache_decisions().await;
    meta.cache_terminal_decision = Some("auto_skipped:validation_rolled_back");

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_error(&Error::upstream("p", 503, ""));
    cap.finalize(Outcome::UpstreamError);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert
    assert_eq!(
        persisted_cache_decision(&path),
        (
            Some("auto_emitted".to_string()),
            Some("auto_skipped:validation_rolled_back".to_string()),
            Some(routectl_usage::PREFIX_EPOCH_REWRITTEN)
        )
    );
}

#[tokio::test]
async fn streaming_cache_decision_observation_matches_the_completion_path() {
    // Arrange: the same meta, observed over a stream instead of a response.
    let (mut cap, handle, writer, _dir, path) = capture_over_a_readable_db();
    let meta = meta_with_cache_decisions().await;
    let chunk = chunk_with_cache(Some(1000), Some(600), Some(300), None);

    // Act
    cap.observe_meta(&meta, 0, 0);
    cap.observe_chunk(&chunk);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: parity with the completion path -- the observation comes from
    // the dispatch meta, so the egress shape cannot perturb it.
    assert_eq!(
        persisted_cache_decision(&path),
        (
            Some("auto_emitted".to_string()),
            Some("auto_emitted".to_string()),
            Some(routectl_usage::PREFIX_EPOCH_REWRITTEN)
        )
    );
}

/// A `Provider` that serves every request with a fixed usage-bearing
/// response. Only the ROUTER's decisions are under test here, so the double
/// does not need to inspect what it was handed.
struct ServingProvider;

#[async_trait::async_trait]
impl routectl_core::Provider for ServingProvider {
    fn id(&self) -> &'static str {
        "serving"
    }
    fn normalize_request(
        &self,
        _: &routectl_core::ChatRequest,
    ) -> Result<serde_json::Value, Error> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse, Error> {
        Err(Error::normalize_response("serving", "unused"))
    }
    async fn complete(&self, req: routectl_core::ChatRequest) -> Result<ChatResponse, Error> {
        Ok(ChatResponse {
            id: "ok".into(),
            model: req.model,
            created: 0,
            choices: vec![Choice {
                logprobs: None,
                index: 0,
                message: Message {
                    refusal: None,
                    role: Role::Assistant,
                    content: MessageContent::Text("ok".into()),
                    reasoning: None,
                    reasoning_details: Vec::new(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extras: serde_json::Map::new(),
                },
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
            }],
            usage: Some(Usage {
                prompt_tokens: 1000,
                completion_tokens: 50,
                total_tokens: 1050,
                cache_read_input_tokens: Some(600),
                cache_creation_input_tokens: Some(300),
                ..Default::default()
            }),
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        })
    }
    async fn stream(
        &self,
        _: routectl_core::ChatRequest,
    ) -> Result<futures::stream::BoxStream<'static, Result<ChatChunk, Error>>, Error> {
        Err(Error::upstream("serving", 501, "unused"))
    }
}

/// A router over ONE anthropic-api target, which is the kind whose egress
/// carries both the per-block front marker and the top-level terminal marker --
/// so a clean request actually emits at both regions rather than recording a
/// capability skip.
fn capable_anthropic_router() -> routectl_router::Router {
    use routectl_router::{AliasValue, Config, ProviderEntry, ResolvedModel, Router};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let mut providers = BTreeMap::new();
    providers.insert("p".to_string(), ProviderEntry::anthropic_api("literal:k"));
    let mut aliases = BTreeMap::new();
    aliases.insert("a".to_string(), AliasValue::Single("m".to_string()));
    let config = Arc::new(Config {
        providers,
        aliases,
        ..Default::default()
    });

    let mut router = Router::new(config);
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    models.insert(
        "m".to_string(),
        Arc::new(ResolvedModel::new(
            "m",
            "p",
            Arc::new(ServingProvider),
            "upstream-model",
        )),
    );
    router.install_resolved_models(models);
    router
}

/// A request on the shared session key, carrying `history` as its messages. The
/// system prompt is a BLOCK list so the front marker has a placement anchor,
/// and is byte-identical across turns so any prefix change is attributable to
/// the message history alone.
fn session_req(history: &[&str]) -> routectl_core::ChatRequest {
    use routectl_core::{SystemBlock, SystemContent};

    let mut req = routectl_core::ChatRequest {
        model: "a".to_string(),
        messages: history
            .iter()
            .map(|text| Message {
                role: Role::User,
                content: MessageContent::Text((*text).into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            })
            .collect::<Vec<_>>()
            .into(),
        system: Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "stable system prompt".into(),
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        }])),
        ..Default::default()
    };
    req.routectl_internal.inbound_session_key = Some("sess-usage-join".to_string());
    req
}

#[tokio::test]
async fn a_real_dispatch_persists_the_strategy_tokens_and_epoch_code_it_produced() {
    // The synthetic tests above hand `observe_meta` a hand-built meta, so they
    // pin the copy but not the JOIN: nothing proves the router's own
    // `strategy_str()` tokens and prefix-epoch code are what reaches the ledger.
    // This one dispatches for real through a capturing provider, on a capable
    // anthropic-api target so front + terminal actually emit, and takes TWO
    // turns on one session key so the second turn carries a classified epoch.
    // Arrange
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    let (handle, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);

    let router = capable_anthropic_router();
    let first = session_req(&["a", "b", "c"]);
    router
        .complete_with_options(first, Default::default())
        .await
        .result
        .expect("first turn serves");

    // Act: the second turn rewrites message 0, so the detector classifies it.
    let second = session_req(&["REWRITTEN", "b", "c"]);
    let dispatched = router
        .complete_with_options(second.clone(), Default::default())
        .await;
    let resp = dispatched.result.expect("second turn serves");
    // The router's own decision, before capture touches it: the assertion below
    // is a JOIN check, so it must be anchored to what dispatch actually
    // produced rather than to a constant this test chose.
    let decided = (
        dispatched.meta.cache_front_decision,
        dispatched.meta.cache_terminal_decision,
        dispatched.meta.prefix_epoch_event,
    );
    assert_eq!(
        decided,
        (
            Some("auto_emitted"),
            Some("auto_emitted"),
            Some(routectl_usage::PREFIX_EPOCH_REWRITTEN)
        ),
        "the rig must produce a real emit at both regions and a classified epoch",
    );
    let mut cap = UsageCapture::new(
        build_usage_draft(
            "anthropic",
            &second,
            "calib-row".to_string(),
            routectl_usage::Harness::Other,
        ),
        handle.clone(),
        "ingress-1".to_string(),
        routectl_core::RequestObservation::new(),
    );
    cap.observe_meta(&dispatched.meta, 0, 0);
    cap.observe_response(&resp);
    cap.finalize(Outcome::Ok);
    assert!(wait_persisted(&handle, 1), "row not persisted");
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;

    // Assert: the persisted row carries the tokens the ROUTER decided -- the
    // same triple, read back out of SQLite rather than out of the meta.
    let (front, terminal, epoch) = persisted_cache_decision(&db_path);
    assert_eq!(
        (front.as_deref(), terminal.as_deref(), epoch),
        decided,
        "the ledger row must carry the dispatch's own strategy tokens and epoch code",
    );
}

#[test]
fn observe_quota_maps_non_empty_extras_into_json_object() {
    // Arrange: forward-compat `extras` pairs must land as a JSON object
    // keyed by suffix.
    let (mut cap, _w, _dir) = capture();
    let mut quota = routectl_core::upstream_meta::AnthropicUnifiedQuota::default();
    quota.representative_claim = Some("five_hour".into());
    quota.extras = vec![
        ("fallback-percentage".into(), "12".into()),
        ("7d-status".into(), "allowed".into()),
    ];
    let chunk = chunk_with_quota(quota);

    // Act
    cap.observe_chunk(&chunk);

    // Assert: extras become a JSON object with string values.
    assert_eq!(
        cap.record.quota_extras,
        Some(serde_json::json!({
            "fallback-percentage": "12",
            "7d-status": "allowed"
        }))
    );
}

// ---- capability-generation drain guard --------------------------------------

/// Drain `meta` and return how many capability rows landed.
///
/// Deliberately does NOT wait for a count: the unstamped case must persist
/// nothing, so any wait would just burn its deadline. The writer shutdown
/// flushes whatever was enqueued before the read.
async fn drain_and_count(meta: &routectl_router::DispatchMeta) -> i64 {
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    let (handle, writer) =
        routectl_usage::UsageWriter::start(db_path.clone(), routectl_usage::CHANNEL_CAPACITY, 0);
    let draft = build_usage_draft(
        "anthropic",
        &minimal_request(),
        "req-gen".to_string(),
        routectl_usage::Harness::Other,
    );
    let mut cap = UsageCapture::new(
        draft,
        handle.clone(),
        "ingress-1".to_string(),
        routectl_core::RequestObservation::new(),
    );
    cap.observe_meta(meta, 7, 1);
    drop(cap);
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let conn = rusqlite::Connection::open(&db_path).expect("read db");
    conn.query_row("SELECT COUNT(*) FROM capability_events", [], |r| r.get(0))
        .expect("count")
}

/// An unstamped ride-along must never be persisted.
///
/// Generation 0 is never live (generations are 1-based), so a non-empty
/// ride-along carrying it means a producer emitted an event without the
/// generation its own registry operation returned.
/// Persisting those rows would have the writer drop them one by one, silently --
/// the exact loss the barrier exists to prevent, arriving through the back door.
///
/// The FAIL-CLOSED half of the contract is what this asserts, because it is the
/// half that holds in every build: the batch is dropped and no row lands. The
/// loud half is a `debug_assert`, which release builds compile out -- so
/// asserting the panic would pass in debug and fail the release suite.
#[tokio::test]
async fn an_unstamped_capability_ride_along_is_never_persisted() {
    let mut meta = any_dispatch_meta().await;
    let mut unstamped = learn_event("web_search", routectl_core::SignalTier::Inferred);
    // Deliberately NOT stamped: this is the per-EVENT case, so one unstamped
    // event among stamped siblings must still be caught.
    unstamped.persistence_generation = 0;
    meta.learned_capabilities = vec![
        learn_event("computer_use", routectl_core::SignalTier::Inferred),
        unstamped,
    ];

    // The `debug_assert` fires in a debug build; catching it lets one test cover
    // both profiles, then the fail-closed assertion below holds in both.
    let persisted =
        futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(drain_and_count(&meta)))
            .await;
    if let Ok(rows) = persisted {
        assert_eq!(
            rows, 0,
            "an unstamped ride-along must persist nothing (release: fail closed)",
        );
    }
}

/// The positive control: an EMPTY ride-along at generation 0 is the ordinary
/// case -- nothing was recorded, so nothing stamped it -- and must not fire the
/// guard.
///
/// Without this the guard could be written as "generation 0 always fails" and
/// would reject every request that learned nothing, which is nearly all of them.
#[tokio::test]
async fn an_empty_capability_ride_along_at_generation_zero_is_fine() {
    let meta = any_dispatch_meta().await;
    assert!(meta.learned_capabilities.is_empty());

    assert_eq!(
        drain_and_count(&meta).await,
        0,
        "an empty ride-along persists nothing and raises nothing",
    );
}

/// A properly stamped ride-along drains normally -- the control proving the
/// guard rejects only the unstamped case, not every event.
#[tokio::test]
async fn a_stamped_capability_ride_along_drains() {
    let mut meta = any_dispatch_meta().await;
    meta.learned_capabilities = vec![learn_event(
        "web_search",
        routectl_core::SignalTier::Inferred,
    )];

    assert_eq!(
        drain_and_count(&meta).await,
        1,
        "a stamped ride-along persists its row",
    );
}

/// The opening role chunk of an Anthropic-shape stream carries the
/// first-event input usage on `upstream_meta`. It is not canonical usage and
/// not a quota family, so a stream truncated right after the opener must
/// leave every token and quota column empty rather than stamp input-only
/// numbers.
#[test]
fn observe_chunk_ignores_an_opening_usage_only_carrier() {
    // Arrange
    let (mut cap, _w, _dir) = capture();
    let mut opening = routectl_core::OpeningUsage::new(
        routectl_core::OpeningUsageOrigin::AnthropicMessages,
        std::time::Instant::now(),
        1_234,
    );
    opening.cache_read_input_tokens = Some(5_678);
    let opener = ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                role: Some(Role::Assistant),
                ..Default::default()
            },
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        upstream_meta: Some(routectl_core::UpstreamMeta::from_opening_usage(opening)),
        ..Default::default()
    };

    // Act
    cap.observe_chunk(&opener);

    // Assert
    assert_eq!(cap.chunks, 1, "positive control: the chunk was observed");
    assert!(cap.record.input_tokens.is_none());
    assert!(cap.record.output_tokens.is_none());
    assert!(cap.record.cache_read.is_none());
    assert!(cap.record.quota_status.is_none());
    assert!(cap.record.quota_utilization.is_none());
    assert_eq!(cap.observed_prompt_total, 0);
}
