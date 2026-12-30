//! Usage-capture RAII guard and its draft-construction / outcome-mapping
//! helpers.
//!
//! `UsageCapture` records EXACTLY ONE `UsageRecord` per request on every
//! visible exit path. A draft is seeded from the request shape + identity
//! at the handler boundary (`build_usage_draft`), the dispatch / token /
//! quota / outcome columns are stamped via `observe_*`, and `finalize`
//! emits the row once (idempotent). The Drop fallback stamps the
//! `cancelled` outcome for a request dropped before it finalized; an
//! observed client hangup finalizes `client_disconnect` explicitly.
//!
//! Extracted from `ingress_handle.rs` to keep both files under the
//! project's 800-line ceiling. The two handler functions
//! (`complete_response`, `stream_response`) and `render_checked_stream_task`
//! stay in `ingress_handle.rs` and call into this module.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use routectl_core::cache_decision::AUTO_EMITTED;
use routectl_core::capability::{EvidenceSource, FailurePhase, Verdict};
use routectl_core::failure_class::classify;
use routectl_core::{Error, ObservationSnapshot, RequestObservation, ServedIdentity};
use routectl_router::router::{
    CapabilityClearedEvent, CapabilityObserveEvent, FieldRecheckRefusedEvent,
};
use routectl_router::{CURRENT_VOCAB_VERSION, DispatchMeta, ObservationDirection};
use routectl_usage::{CapabilityEvent, Harness, Operation, Outcome, UsageHandle, UsageRecord};
use serde_json::Value;

use crate::handlers::opening_diagnostics::OpeningDiagnostics;
use crate::handlers::problem_report::{FinalFailure, ProblemReport, ReportSeed};
use crate::handlers::request_finished_log::emit_request_finished;
use crate::server::problems::ProblemStore;
use crate::server::unread_cache_writes::UnreadCacheWrites;

/// Seed a `UsageRecord` draft from the request shape + identity, before
/// dispatch. The dispatch / token / outcome / timing columns are stamped
/// later by `UsageCapture`. `ts_start` is the wall-clock epoch-ms when the
/// row is born; identity + shape columns come straight off `req`.
///
/// `session_id` reads `req.routectl_internal.inbound_session_key` --
/// the SAME canonical value live calibration groups by (see
/// `complete_response` / `stream_response`'s `session_key` extraction) --
/// rather than a separately-derived header-only value. A single source
/// means a metadata-derived (header-absent) session id persists on the
/// ledger row instead of silently recording `NULL`.
///
/// `harness` is the closed token ingress classified from the user-agent;
/// the user-agent itself never reaches the draft.
pub(crate) fn build_usage_draft(
    ingress_dialect: &str,
    req: &routectl_core::ChatRequest,
    request_id: String,
    harness: Harness,
) -> UsageRecord {
    let session_id = req.routectl_internal.inbound_session_key.clone();
    let (thinking_req, thinking_req_kind) = thinking_of(req);
    UsageRecord {
        ts_start: epoch_ms_now(),
        ts_end: 0,
        request_id,
        ingress_dialect: ingress_dialect.to_string(),
        requested_model: req.model.clone(),
        // `alias` is overwritten from `meta.resolved_alias` on dispatch;
        // seed it with the raw wire model so a pre-dispatch row still
        // names the route the caller asked for.
        alias: req.model.clone(),
        model: None,
        upstream: None,
        provider: None,
        provider_kind: None,
        seat: None,
        session_id,
        stream: req.stream == Some(true),
        max_tokens_req: req.max_tokens,
        tool_count: req
            .tools
            .as_ref()
            .map_or(0, |t| u32::try_from(t.len()).unwrap_or(u32::MAX)),
        thinking_req,
        thinking_req_kind,
        msg_count: u32::try_from(req.messages.len()).unwrap_or(u32::MAX),
        service_tier: None,
        outcome: Outcome::ClientDisconnect,
        http_status: None,
        error_class: None,
        resolved_class: None,
        finish_reason: None,
        attempt_count: 0,
        fallback_count: 0,
        calib_estimated_tokens: None,
        calib_prompt_tokens: None,
        reduction_decision: None,
        reduction_strings_compressed: None,
        reduction_strings_skipped: None,
        reduction_strings_rejected: None,
        reduction_bytes_saved: None,
        cache_front_decision: None,
        cache_terminal_decision: None,
        prefix_epoch_event: None,
        operation: Operation::Inference,
        probe: false,
        harness,
        wire_losses: 0,
        translation_drops: 0,
        local_refusals: 0,
        field_repairs: 0,
        missing_terminals: 0,
        skip_credential_unusable: 0,
        skip_account_parked: 0,
        skip_breaker_open: 0,
        skip_rate_limited: 0,
        skip_capability: 0,
        skip_context_window: 0,
        request_caused_failures: 0,
        excluded_endpoint: 0,
        excluded_model: 0,
        excluded_target: 0,
        excluded_probe_run: 0,
        latency_ms: 0,
        ttfb_ms: None,
        input_tokens: None,
        output_tokens: None,
        reasoning_tokens: None,
        cache_read: None,
        cache_write_5m: None,
        cache_write_1h: None,
        cache_write_tokens: None,
        cache_write_lifetimes: None,
        server_tool_use: None,
        quota_claim: None,
        quota_status: None,
        quota_overage_status: None,
        quota_utilization: None,
        quota_overage_utilization: None,
        quota_reset: None,
        quota_extras: None,
        extra: conversation_key_source(req),
    }
}

/// `extra` key marking a row whose session routectl derived from the
/// conversation's opening, valued with the derivation's version.
const CONVERSATION_KEY_SOURCE: &str = "conversation_key_source";
const DERIVED_SOURCE_V1: &str = "derived-v1";

fn conversation_key_source(req: &routectl_core::ChatRequest) -> Option<Value> {
    req.routectl_internal
        .inbound_session_key_derived
        .then(|| serde_json::json!({ CONVERSATION_KEY_SOURCE: DERIVED_SOURCE_V1 }))
}

/// Derive the `(thinking_req, thinking_req_kind)` columns from the
/// request's reasoning config. A budget request (`max_tokens` set) records
/// the budget value under `"budget_tokens"`; an effort request records
/// `"effort"` with no numeric budget. Both an absent reasoning block AND a
/// `Some(reasoning)` carrying neither `max_tokens` nor `effort` yield
/// `(None, None)`.
fn thinking_of(req: &routectl_core::ChatRequest) -> (Option<u32>, Option<String>) {
    match &req.reasoning {
        Some(r) if r.max_tokens.is_some() => (r.max_tokens, Some("budget_tokens".to_string())),
        Some(r) if r.effort.is_some() => (None, Some("effort".to_string())),
        _ => (None, None),
    }
}

/// Current wall-clock time as epoch milliseconds. Uses `i64::try_from`
/// (never a lossy `as`); a pre-epoch / overflowing clock yields 0 rather
/// than a wrapped value.
pub(crate) fn epoch_ms_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// The ledger time of `at`, rounded down once: rounding the present and the age
/// apart could land a millisecond late, past a row written after `at`.
fn epoch_ms_at(at: Instant) -> i64 {
    // The wall clock is read first, so a delay between the reads errs early.
    let wall = SystemTime::now();
    wall.checked_sub(at.elapsed())
        .and_then(|settled| settled.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Convert an epoch-millis timestamp (as stored on `UsageRecord::ts_start`)
/// back into a `SystemTime`, clamping a theoretical negative value to the
/// epoch. The inverse of `epoch_ms_now`; used to hand the request start
/// time to the calibration store so live samples age on the same clock the
/// ledger rebuild reads.
fn ms_to_system_time(ms: i64) -> SystemTime {
    UNIX_EPOCH + std::time::Duration::from_millis(ms.max(0) as u64)
}

/// Map a dispatch `Err` to its terminal `Outcome` using the documented
/// `DispatchMeta` contract: `attempt_count == 0` means nothing was sent to a
/// provider, because a gate or every target tried refused the request
/// (`gate_blocked`); a failure after any call that was sent or tried is
/// `upstream_error`. Timeouts surface as
/// a status-0 upstream error with `attempt_count > 0`, so they fold into
/// `upstream_error` here -- inc2 does NOT separately classify `timeout`
/// (the router error carries no distinguishable timeout marker).
pub(crate) const fn outcome_for_dispatch_err(meta: &DispatchMeta) -> Outcome {
    if meta.attempt_count == 0 {
        Outcome::GateBlocked
    } else {
        Outcome::UpstreamError
    }
}

/// True when an auto-emitted breakpoint created a cache entry that got no
/// read this request -- the thrash signature. The router auto-emitted
/// (`strategy` is [`AUTO_EMITTED`]), the upstream reported cache CREATION
/// (`cache_creation > 0`), and it stated a cache READ of zero. A read it did
/// not report is unknown, never thrash. A caller-supplied or skipped strategy
/// is never thrash here (routectl did not make the decision); a
/// created-and-read entry is the healthy case.
///
/// Pure + total so it can be unit-tested without a live capture.
pub(crate) fn is_cache_thrash(
    strategy: Option<&str>,
    cache_creation: u64,
    cache_read: Option<u64>,
) -> bool {
    strategy == Some(AUTO_EMITTED) && cache_creation > 0 && cache_read == Some(0)
}

/// Cache-EXCLUSIVE new input for the DB `input_tokens` column. This is
/// the exact inverse of `anthropic_api::response::sum_prompt_tokens`,
/// which folds new + cache-read + cache-creation into the cache-INCLUSIVE
/// canonical `prompt_tokens`. cost.rs prices `input_tokens`, `cache_read`,
/// and `cache_write_*` as DISJOINT dimensions, so the row must store only
/// the NEW input here -- subtracting the effective cache-write total (the
/// stated total, else the split's sum), the same value the row records.
/// Saturating so a malformed upstream tally can never wrap.
pub(crate) const fn cache_exclusive_input(
    prompt: u32,
    cache_read: u32,
    cache_creation: u32,
) -> u32 {
    prompt
        .saturating_sub(cache_read)
        .saturating_sub(cache_creation)
}

/// The cache-write total one usage object reports: its stated total, else
/// the sum of a non-empty lifetime split, else `None`. The input subtraction
/// and the recorded write total both take this one value, so the tokens
/// taken out of input are exactly the tokens recorded as written.
fn effective_cache_write_total(
    total: Option<u32>,
    split: Option<&routectl_core::schema::CacheCreation>,
) -> Option<u64> {
    total
        .map(u64::from)
        .or_else(|| split.filter(|c| !c.is_empty()).map(|c| c.total()))
}

fn saturate_to_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Integer cache-hit percentage: `read * 100 / prompt`, where `prompt` is
/// the cache-INCLUSIVE prompt total. Guards `prompt == 0` -> 0 (no
/// divide-by-zero) and saturates the multiply so a malformed tally cannot
/// wrap. Pure + total so it can be unit-tested without a live capture.
pub(crate) const fn cache_hit_pct(read: u64, prompt: u64) -> u64 {
    if prompt == 0 {
        return 0;
    }
    read.saturating_mul(100) / prompt
}

/// Most forward-compat quota entries captured per row. An upstream controls
/// how many quota headers it sends, and every captured entry is persisted for
/// every request, so the capture is bounded rather than trusting the peer.
const MAX_QUOTA_EXTRAS_ENTRIES: usize = 64;

/// Most bytes kept per captured quota-extra value, same rationale.
const MAX_QUOTA_EXTRA_VALUE_BYTES: usize = 1024;

/// Lift a vendor quota family's forward-compat `extras` pairs into the
/// shared `quota_extras` JSON column: a flat object of suffix -> raw
/// string value. `None` for an empty list so the column reads NULL rather
/// than an empty object. Bounded on both axes (entry count and per-value
/// length) so a header flood cannot blow up the ledger row.
fn stamp_quota_extras(extras: &[(String, String)]) -> Option<Value> {
    if extras.is_empty() {
        return None;
    }
    Some(Value::Object(
        extras
            .iter()
            .take(MAX_QUOTA_EXTRAS_ENTRIES)
            .map(|(k, v)| {
                let value = truncate_on_char_boundary(v, MAX_QUOTA_EXTRA_VALUE_BYTES);
                (k.clone(), Value::String(value.to_string()))
            })
            .collect(),
    ))
}

/// Whether a parsed utilization FRACTION is storable: finite and within a
/// generous 0-1000% band. A non-finite value must never reach the REAL
/// `quota_utilization` column -- SQLite cannot represent NaN, and readers
/// treat the column as a fraction.
fn sane_fraction(p: &f64) -> bool {
    p.is_finite() && (0.0..=10.0).contains(p)
}

/// Same guard for a value still on the 0-100 PERCENT scale.
fn sane_percent(p: &f64) -> bool {
    p.is_finite() && (0.0..=1000.0).contains(p)
}

/// Longest prefix of `s` that fits in `max_bytes` without splitting a UTF-8
/// codepoint.
fn truncate_on_char_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Short, stable error-class token for the `error_class` column. Never
/// the Display string (which can embed provider names / upstream bodies);
/// just the routectl error variant family.
pub(crate) const fn error_class_of(e: &Error) -> &'static str {
    match e {
        Error::Upstream { .. } => "upstream",
        Error::Streaming(_) => "streaming",
        Error::Validation(..) => "validation",
        Error::LocalRefusal { .. } => "local_refusal",
        Error::LocallyUnavailable { .. } => "locally_unavailable",
        Error::Auth(_) | Error::StoredLogin(_) | Error::Credential { .. } => "auth",
        Error::Config(_) => "config",
        Error::Internal(_) => "internal",
        Error::NotImplemented(_, _) => "not_implemented",
        Error::CapabilityUnsupportedEverywhere { .. } => "capability_unsupported",
        Error::UnknownAlias(_) | Error::ModelNotLoaded(_) => "unknown_alias",
        Error::UnknownProvider(_) => "unknown_provider",
        Error::NormalizeRequest(..) => "normalize_request",
        Error::NormalizeResponse(_, _) => "normalize_response",
        _ => "other",
    }
}

/// Which stage of a COMMITTED stream a terminal upstream failure happened
/// at, recorded under `extra.stream_stage` so the ledger can distinguish a
/// warm-hold pre-content dispatch failure (the early-flush grace expired,
/// the SSE head was committed, THEN the dispatch resolved `Err` before any
/// content flowed) from a genuine mid-stream cut (content was delivered,
/// then the upstream died) and from a reply routectl itself could not render.
/// All finalize as `Outcome::UpstreamError`, so
/// without this marker they would collapse into one ledger bucket. It does
/// NOT apply to a fast pre-stream dispatch `Err` -- that returns a real HTTP
/// status via `map_error` and never becomes an in-stream failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamStage {
    /// Grace expired, SSE head committed, dispatch then resolved `Err`
    /// before any content -- surfaced as a single terminal in-stream error.
    PreContentDispatch,
    /// Content was delivered, then the upstream stream errored mid-flight.
    MidStream,
    /// The upstream's stream was good and routectl could not put a chunk of
    /// it in the client's format.
    Render,
}

impl StreamStage {
    /// Stable lowercase token stored under `extra.stream_stage`.
    const fn as_str(self) -> &'static str {
        match self {
            Self::PreContentDispatch => "pre_content_dispatch",
            Self::MidStream => "mid_stream",
            Self::Render => "render",
        }
    }
}

/// Unified RAII capture guard: holds the in-progress `UsageRecord` draft
/// and emits EXACTLY ONE row per request on every visible exit path.
///
/// Lifecycle:
///   - constructed at the handler boundary with the pre-seeded draft,
///   - `observe_*` stamps dispatch / token / quota / outcome columns,
///   - `finalize(outcome)` stamps timing + outcome and `try_send`s the
///     row ONCE (idempotent: a second call is a no-op),
///   - `Drop`, if not yet finalized, finalizes with the `cancelled`
///     fallback so a request dropped mid-flight still emits a row.
///
/// The `finalized` field is the inverse-flag: every exit the handler
/// observes sets it via `finalize`, a client hangup included (the handler
/// finalizes `client_disconnect` where it sees the hangup). An exit no
/// handler code observes (the handler future or render task dropped
/// mid-dispatch) leaves it false, and Drop stamps `cancelled`: the capture
/// cannot tell what dropped it. Under axum a client hanging up before the
/// response is built drops the handler future, so some client cancels land
/// as `cancelled`.
///
/// `try_send` never blocks / awaits / panics, so calling `finalize` from
/// Drop is safe. The guard also subsumes the old `EgressStreamSummary`
/// egress trace-summary line (emitted from `finalize`) so operators keep
/// the matching `direction=egress` summary for every stream.
pub(crate) struct UsageCapture {
    record: UsageRecord,
    usage: UsageHandle,
    ingress_id: String,
    start: Instant,
    first_byte: Option<Instant>,
    /// When the first body event was enqueued for the client (server side,
    /// not client receipt); see `mark_stream_http_committed`.
    first_enqueue: Option<Instant>,
    finalized: bool,
    // Stream-summary observation state (mirrors the old
    // EgressStreamSummary): chunk count + last finish_reason for the
    // egress trace line.
    chunks: u64,
    last_finish: Option<String>,
    /// Latest cache-INCLUSIVE prompt total a stream chunk reported; `None`
    /// until one does, so a stream with no prompt leaves input unrecorded.
    last_prompt: Option<u32>,
    last_completion: u32,
    last_total: u32,
    /// Cache-INCLUSIVE prompt total most recently reported by the upstream
    /// (the canonical `prompt_tokens`, unlike the cache-EXCLUSIVE residual
    /// the `input_tokens` column stores). Held here rather than stamped
    /// straight onto the record because it is admitted as calibration
    /// evidence only on the success finalize -- see `finalize`.
    observed_prompt_total: u32,
    /// Whether the served dispatch authenticated with the client's forwarded
    /// credential (`DispatchMeta::served_forwarded_credential`). Such a row
    /// is never calibration evidence; see `admissible_prompt_total`.
    served_forwarded_credential: bool,
    /// The dispatch's decision token for the terminal cache marker, read
    /// PRE-persistence by the cache-outcome / cache-summary log emitters. Log-only: the ledger
    /// no longer persists it.
    cache_strategy: Option<&'static str>,
    unread_writes: Arc<UnreadCacheWrites>,
    /// The request's observation slot; the router bumps the clone riding
    /// the request, and `finalize` reads it once into the row.
    observation: RequestObservation,
    /// Whether `observe_meta` stamped the served identity. When it never
    /// ran, the slot's last target is the only identity there is.
    meta_observed: bool,
    /// What the problem list needs of an inference request, the client's
    /// body included, until the row is written.
    report_seed: Option<ReportSeed>,
    /// How the request failed, as far as the problem list cares.
    failure: Option<FinalFailure>,
    /// Set by `finalize` for a request that is listed. It outlines the body
    /// when it drops: with the capture, unless `take_report` moved it to a
    /// later point.
    report: Option<Box<ProblemReport>>,
}

impl UsageCapture {
    pub(crate) fn new(
        record: UsageRecord,
        usage: UsageHandle,
        ingress_id: String,
        observation: RequestObservation,
    ) -> Self {
        Self {
            record,
            usage,
            ingress_id,
            observation,
            meta_observed: false,
            start: Instant::now(),
            first_byte: None,
            first_enqueue: None,
            finalized: false,
            chunks: 0,
            last_finish: None,
            last_prompt: None,
            last_completion: 0,
            last_total: 0,
            observed_prompt_total: 0,
            served_forwarded_credential: false,
            cache_strategy: None,
            unread_writes: Arc::default(),
            report_seed: None,
            failure: None,
            report: None,
        }
    }

    /// A capture for `req`: installs a fresh observation slot on the request
    /// before it is dispatched and keeps the other clone, so whatever the
    /// router counts against this request reaches its row. Called on the
    /// request's own task, whose failure line the row's own line replaces.
    /// What an inference request ends with is listed in `problems`.
    pub(crate) fn for_request(
        record: UsageRecord,
        usage: UsageHandle,
        ingress_id: String,
        req: &mut routectl_core::ChatRequest,
        unread_writes: Arc<UnreadCacheWrites>,
        problems: Arc<ProblemStore>,
    ) -> Self {
        let observation = RequestObservation::new();
        req.routectl_internal.observation = Some(observation.clone());
        let report_seed = req
            .routectl_internal
            .ingress_wire
            .as_ref()
            .filter(|_| record.operation == Operation::Inference)
            .map(|wire| ReportSeed::new(problems, wire, record.harness));
        let mut capture = Self::new(record, usage, ingress_id, observation);
        capture.report_seed = report_seed;
        capture.unread_writes = unread_writes;
        crate::server::request_id::mark_recorded();
        capture
    }

    /// Record the first-byte marker (first stream chunk, or the
    /// non-streaming response becoming ready). Idempotent: only the first
    /// call sticks, so ttfb measures time-to-first-byte.
    pub(crate) fn mark_first_byte(&mut self) {
        if self.first_byte.is_none() {
            self.first_byte = Some(Instant::now());
        }
    }

    /// Stamp the dispatch-derived columns from `DispatchMeta`. Valid on
    /// both the success and the all-failed paths.
    ///
    /// `meta.served_upstream` already carries the client's requested model
    /// (not `target.upstream`) when `served_forwarded_credential` is set --
    /// `DispatchMeta::mark_target` resolves that; this method just copies
    /// the column. `served_model` (the served nickname) is untouched on both
    /// lanes. A forwarded row additionally gets the
    /// `credential_source=forwarded` disambiguation: reused into the
    /// existing `extra` JSON column (no schema migration) and echoed as a
    /// tracing field for live-log grep, so a pricing query keyed on
    /// `served_model` is never perturbed by forwarded rows while both a
    /// DB consumer and an operator tailing logs can still tell them apart
    /// from own-credential rows. An own-credential row leaves `extra`
    /// untouched (byte-for-byte unchanged).
    ///
    /// `catalog_version` / `overlay_revision` are read from the `Router`
    /// getters at the ingress boundary and stamped onto every drained
    /// capability event so a warm rebuild can filter by the boundary revision;
    /// the router's ride-along structs are NOT widened to carry them.
    pub(crate) fn observe_meta(
        &mut self,
        meta: &DispatchMeta,
        catalog_version: u32,
        overlay_revision: u64,
    ) {
        self.meta_observed = true;
        self.record.alias = meta.resolved_alias.clone();
        self.record.attempt_count = meta.attempt_count;
        self.record.fallback_count = meta.fallback_count;
        self.record.provider = meta.served_provider.clone();
        self.record.provider_kind = meta.served_provider_kind.clone();
        self.record.seat = meta.served_seat.clone();
        self.record.model = meta.served_model.clone();
        self.record.upstream = meta.served_upstream.clone();
        self.served_forwarded_credential = meta.served_forwarded_credential;
        if meta.served_forwarded_credential {
            self.stamp_extra("credential_source", "forwarded");
            tracing::debug!(
                request_id = %self.record.request_id,
                provider = self.record.provider.as_deref().unwrap_or(""),
                served_model = self.record.model.as_deref().unwrap_or(""),
                served_upstream = self.record.upstream.as_deref().unwrap_or(""),
                credential_source = "forwarded",
                "usage row disambiguated as forwarded-credential dispatch",
            );
        }
        if let Some(placement) = &meta.placement {
            self.stamp_extra_value("placement", placement.to_value());
        }
        self.cache_strategy = meta.cache_strategy;
        self.record.calib_estimated_tokens = meta.calib_estimated_tokens;
        // Counts and the decision token only -- the counters carry no
        // payload bytes, so nothing from a request body reaches the ledger.
        self.record.reduction_decision = meta.reduction_strategy.map(str::to_string);
        self.record.reduction_strings_compressed = meta.reduction_strings_compressed;
        self.record.reduction_strings_skipped = meta.reduction_strings_skipped;
        self.record.reduction_strings_rejected = meta.reduction_strings_rejected;
        self.record.reduction_bytes_saved = meta.reduction_bytes_saved;
        // Closed-set decision tokens and one INTEGER epoch fact -- same
        // no-payload-bytes property as the reduction columns above.
        self.record.cache_front_decision = meta.cache_front_decision.map(str::to_string);
        self.record.cache_terminal_decision = meta.cache_terminal_decision.map(str::to_string);
        self.record.prefix_epoch_event = meta.prefix_epoch_event;
        self.drain_capability_events(meta, catalog_version, overlay_revision);
    }

    /// Drain the dispatch's captured capability events into the usage writer
    /// as unified `capability_events` rows -- the append-only ledger the
    /// warm-rebuild replayer reads on boot. Empty on the common
    /// (non-capability) path. The mapping, one enqueue per event:
    ///
    /// - each learned negative (`meta.learned_capabilities`) -> a `broken` row,
    ///   phase (`f1`/`f2`), tier and evidence class (a refused re-probe has
    ///   one) from the event, no upstream token, stamped with the time the
    ///   event was settled when it carries one;
    /// - each probe-settled clear (`meta.cleared_capabilities`) -> a `cleared`
    ///   row, `live` source, no phase / tier / evidence;
    /// - each response-evidence observation (`meta.capability_observations`) ->
    ///   a `verified` (positive) or `suspect` (F3 suspected-absence) row, phase
    ///   `f3`, tier from the event, the pinned evidence-class token.
    ///
    /// Clears go before observations because replay follows row order: one
    /// success settles its re-probe first and is read for evidence after, so a
    /// clear written last would drop the positive it made room for.
    ///
    /// Every row carries its event's source, `live` for a clear, and the boundary
    /// `(catalog_version, overlay_revision)` read from the router getters at
    /// the ingress boundary. Best-effort like every usage write:
    /// `try_send_capability_event` never blocks / awaits / panics and drops on
    /// a full channel with its own counter. NEVER carries a request body /
    /// prompt / upstream text (log hygiene): only the normalized keys and the
    /// closed-set tokens reach the row.
    /// Crate-visible so the capability-boundary regression can drive the REAL
    /// drain rather than a replica of it -- the point of that test is that the
    /// production path stamps and persists correctly.
    pub(crate) fn drain_capability_events(
        &self,
        meta: &DispatchMeta,
        catalog_version: u32,
        overlay_revision: u64,
    ) {
        drain_capability_events(&self.usage, meta, catalog_version, overlay_revision);
    }

    /// [`drain_observation_events`] into this capture's usage handle.
    pub(crate) fn drain_observation_events(
        &self,
        events: &[CapabilityObserveEvent],
        catalog_version: u32,
        overlay_revision: u64,
    ) {
        drain_observation_events(&self.usage, events, catalog_version, overlay_revision);
    }

    /// Admit this walk's FIELD-VERDICT events through the acknowledged path and hand
    /// each admitted row to the daemon's confirmation tracker.
    ///
    /// Separate from [`Self::drain_capability_events`] because the two have different
    /// durability contracts, not because one awaits: NEITHER awaits. This one admits
    /// through the acknowledged path and transfers ownership of the outcome to a
    /// daemon-owned task, so a cancelled request cannot abandon a committed row and no
    /// response waits on SQLite. See `capability_ack_drain` for why that transfer is
    /// required rather than merely tidy.
    pub(crate) fn acknowledge_field_confirmations(
        &self,
        router: &std::sync::Arc<routectl_router::Router>,
        tracker: &crate::server::confirmation_advance::ConfirmationTracker,
        meta: &DispatchMeta,
        catalog_version: u32,
        overlay_revision: u64,
    ) {
        crate::handlers::capability_ack_drain::acknowledge_field_confirmations(
            router,
            &self.usage,
            tracker,
            meta,
            catalog_version,
            overlay_revision,
        );
    }
}

/// The drain itself, as a free function over a `UsageHandle`.
///
/// Free of [`UsageCapture`] so a caller holding only a `UsageHandle` and a
/// `DispatchMeta` drives the one mapping, with no second copy to drift from
/// it. A settlement row has to reach the ledger: a registry mutation whose
/// event row was dropped is exactly what a warm rebuild resurrects a verdict
/// from.
pub(crate) fn drain_capability_events(
    usage: &UsageHandle,
    meta: &DispatchMeta,
    catalog_version: u32,
    overlay_revision: u64,
) {
    let catalog_version = i64::from(catalog_version);
    let overlay_revision = i64::try_from(overlay_revision).unwrap_or(i64::MAX);
    let ts = epoch_ms_now();
    // Each event carries its OWN generation, taken from the registry
    // operation that produced it. Not one request-wide figure: a request can
    // span a boundary, and then its earlier and later events legitimately
    // belong to different generations.
    // Generation 0 is never a live generation (they are 1-based), so a
    // non-empty ride-along carrying it means a producer forgot to stamp the
    // meta. Such events would be older than every boundary and the writer
    // would drop them ONE BY ONE, silently -- the failure mode this whole
    // barrier exists to prevent, arriving through the back door.
    //
    // Loud in debug so a new producer cannot land unstamped; fail-CLOSED in
    // release, dropping the batch with a single ERROR rather than emitting
    // rows whose fate is a silent per-event discard.
    // Per EVENT, because each carries its own stamp now: one unstamped event
    // among stamped siblings is exactly the case a request-wide check would
    // miss.
    let unstamped = meta
        .learned_capabilities
        .iter()
        .map(|ev| ev.persistence_generation)
        .chain(
            meta.capability_observations
                .iter()
                .map(|ev| ev.persistence_generation),
        )
        .chain(
            meta.cleared_capabilities
                .iter()
                .map(|ev| ev.persistence_generation),
        )
        .any(|generation| generation == 0);
    if unstamped {
        debug_assert!(
            false,
            "capability ride-along events were not stamped with a registry \
                 generation; each event must carry the one its own registry \
                 operation returned"
        );
        tracing::error!(
            learned = meta.learned_capabilities.len(),
            observed = meta.capability_observations.len(),
            cleared = meta.cleared_capabilities.len(),
            "capability events carried no registry generation; dropping them \
                 rather than persisting rows the replay boundary would discard"
        );
        return;
    }
    for ev in &meta.learned_capabilities {
        // FIELD-VERDICT rows are excluded here and written by
        // `capability_ack_drain` instead, through the ACKNOWLEDGED path: their
        // pre-flight eligibility may advance only once the row is durable, so the
        // caller has to learn whether it landed. Excluded rather than written
        // twice, because two rows for one fact would double the observation count
        // a warm rebuild reads back.
        if crate::handlers::capability_ack_drain::is_field_verdict_event(ev) {
            continue;
        }
        usage.try_send_capability_event_at(
            CapabilityEvent {
                ts: ev.settled_at.map_or(ts, epoch_ms_at),
                lane_key: ev.state_key.clone(),
                capability: ev.capability_key.clone(),
                verdict: Verdict::LearnedBroken(ev.phase).as_str().to_string(),
                phase: ev.phase.as_str().to_string(),
                source: ev.source.as_str().to_string(),
                tier: ev.signal_tier.as_str().to_string(),
                evidence_class: ev.evidence_class.map(str::to_string),
                upstream_token: None,
                catalog_version,
                overlay_revision,
                provider_kind: persisted_provider_kind(&ev.provider_kind),
                vocab_version: Some(CURRENT_VOCAB_VERSION),
            },
            ev.persistence_generation,
            // The event's OWN incarnation, from the guarded mutation that
            // produced it: the writer compares it against the key's purge
            // floor, so a row delayed past a purge of the same key is dropped
            // while a genuine post-purge relearn still lands.
            ev.incarnation,
        );
    }
    for ev in &meta.cleared_capabilities {
        usage.try_send_capability_event_at(
            cleared_row_at(
                ev,
                ts,
                catalog_version,
                overlay_revision,
                EvidenceSource::Live,
            ),
            ev.persistence_generation,
            // The event's OWN incarnation, from the guarded mutation that
            // produced it: the writer compares it against the key's purge
            // floor, so a row delayed past a purge of the same key is dropped
            // while a genuine post-purge relearn still lands.
            ev.incarnation,
        );
    }
    push_observation_rows(
        usage,
        &meta.capability_observations,
        ts,
        catalog_version,
        overlay_revision,
    );
}

/// Drain response-evidence observations that rode out on their own rather than
/// on a [`DispatchMeta`] (a stream settles its evidence after the meta was
/// drained). The same rows, and the same unstamped-generation refusal, as
/// [`drain_capability_events`] applies to `meta.capability_observations`.
pub(crate) fn drain_observation_events(
    usage: &UsageHandle,
    events: &[CapabilityObserveEvent],
    catalog_version: u32,
    overlay_revision: u64,
) {
    if events.iter().any(|ev| ev.persistence_generation == 0) {
        debug_assert!(
            false,
            "observation events were not stamped with a registry generation"
        );
        tracing::error!(
            observed = events.len(),
            "capability events carried no registry generation; dropping them \
                 rather than persisting rows the replay boundary would discard"
        );
        return;
    }
    push_observation_rows(
        usage,
        events,
        epoch_ms_now(),
        i64::from(catalog_version),
        i64::try_from(overlay_revision).unwrap_or(i64::MAX),
    );
}

/// One `verified` / `suspect` row per observation, phase `f3`.
fn push_observation_rows(
    usage: &UsageHandle,
    events: &[CapabilityObserveEvent],
    ts: i64,
    catalog_version: i64,
    overlay_revision: i64,
) {
    for ev in events {
        let verdict = match ev.direction {
            ObservationDirection::Verified => Verdict::VerifiedWorking,
            ObservationDirection::SuspectAbsence => Verdict::SuspectIgnored,
        };
        usage.try_send_capability_event_at(
            CapabilityEvent {
                ts,
                lane_key: ev.state_key.clone(),
                capability: ev.capability_key.clone(),
                verdict: verdict.as_str().to_string(),
                phase: FailurePhase::F3.as_str().to_string(),
                source: ev.source.as_str().to_string(),
                tier: ev.signal_tier.as_str().to_string(),
                evidence_class: Some(ev.evidence_class.clone()),
                upstream_token: None,
                catalog_version,
                overlay_revision,
                provider_kind: persisted_provider_kind(&ev.provider_kind),
                vocab_version: Some(CURRENT_VOCAB_VERSION),
            },
            ev.persistence_generation,
            // The event's OWN incarnation, from the guarded mutation that
            // produced it: the writer compares it against the key's purge
            // floor, so a row delayed past a purge of the same key is dropped
            // while a genuine post-purge relearn still lands.
            ev.incarnation,
        );
    }
}

/// The `cleared` ledger row a routectl-issued probe settled for `ev`: `probe`
/// source, no phase / tier / evidence / value, stamped with the given revision
/// pair.
///
/// The same mapping the dispatch drain uses for a client-traffic clear, which
/// differs only in its `live` source, so the replayer reads both identically.
pub(crate) fn probe_cleared_capability_row(
    ev: &CapabilityClearedEvent,
    ts: i64,
    catalog_version: u32,
    overlay_revision: u64,
) -> CapabilityEvent {
    cleared_row_at(
        ev,
        ts,
        i64::from(catalog_version),
        i64::try_from(overlay_revision).unwrap_or(i64::MAX),
        EvidenceSource::Probe,
    )
}

/// The `broken` ledger row a re-check the upstream refused writes for `ev`:
/// an ordinary live refusal, carrying the value the verdict applies. `live`
/// because replay takes a field negative from no other source.
pub(crate) fn refused_recheck_row(
    ev: &FieldRecheckRefusedEvent,
    ts: i64,
    catalog_version: u32,
    overlay_revision: u64,
) -> CapabilityEvent {
    CapabilityEvent {
        ts,
        lane_key: ev.state_key.clone(),
        capability: ev.capability_key.clone(),
        verdict: Verdict::LearnedBroken(ev.phase).as_str().to_string(),
        phase: ev.phase.as_str().to_string(),
        source: EvidenceSource::Live.as_str().to_string(),
        tier: ev.signal_tier.as_str().to_string(),
        evidence_class: None,
        upstream_token: ev.value.as_ref().map(routectl_router::VerdictValue::encode),
        catalog_version: i64::from(catalog_version),
        overlay_revision: i64::try_from(overlay_revision).unwrap_or(i64::MAX),
        provider_kind: persisted_provider_kind(&ev.provider_kind),
        vocab_version: Some(CURRENT_VOCAB_VERSION),
    }
}

fn cleared_row_at(
    ev: &CapabilityClearedEvent,
    ts: i64,
    catalog_version: i64,
    overlay_revision: i64,
    source: EvidenceSource,
) -> CapabilityEvent {
    CapabilityEvent {
        ts,
        lane_key: ev.state_key.clone(),
        capability: ev.capability_key.clone(),
        verdict: Verdict::Cleared.as_str().to_string(),
        phase: String::new(),
        source: source.as_str().to_string(),
        tier: String::new(),
        evidence_class: None,
        upstream_token: None,
        catalog_version,
        overlay_revision,
        provider_kind: persisted_provider_kind(&ev.provider_kind),
        vocab_version: Some(CURRENT_VOCAB_VERSION),
    }
}

/// The `provider_kind` column for a capability row: the producer's kind
/// token, or `None` when the producer resolved none (an empty token names no
/// provider kind and must not read back as one).
pub(crate) fn persisted_provider_kind(kind: &str) -> Option<String> {
    (!kind.is_empty()).then(|| kind.to_string())
}

impl UsageCapture {
    /// Stamp the token / quota / finish columns from a non-streaming
    /// `ChatResponse`. HTTP status is fixed at 200 for a delivered body.
    pub(crate) fn observe_response(&mut self, resp: &routectl_core::ChatResponse) {
        self.mark_body_delivered();
        self.record.finish_reason = resp
            .choices
            .iter()
            .rev()
            .find_map(|c| c.finish_reason.clone());
        if let Some(u) = &resp.usage {
            // Calibration evidence: the canonical `prompt_tokens` verbatim,
            // cache-INCLUSIVE, kept BEFORE the cache-exclusive subtraction
            // below discards it. Uniform across every egress -- each
            // translator produces this field as new + cache-creation +
            // cache-read (or is natively inclusive) -- so no per-provider
            // branching is needed here.
            self.observed_prompt_total = u.prompt_tokens;
            // Store cache-EXCLUSIVE new input: the canonical `prompt_tokens`
            // is cache-inclusive, but cost.rs prices input / cache_read /
            // cache_write_* as disjoint dimensions. Subtract the cache-read
            // total and the effective cache-write total so cached tokens are
            // not billed twice. A fully-cached prompt yields a real Some(0).
            let write_total = effective_cache_write_total(
                u.cache_creation_input_tokens,
                u.cache_creation.as_ref(),
            );
            self.record.input_tokens = Some(cache_exclusive_input(
                u.prompt_tokens,
                u.cache_read_input_tokens.unwrap_or(0),
                saturate_to_u32(write_total.unwrap_or(0)),
            ) as u64);
            self.record.output_tokens = Some(u.completion_tokens as u64);
            self.record.reasoning_tokens = u.reasoning_tokens.map(|v| v as u64);
            self.record.cache_read = u.cache_read_input_tokens.map(|v| v as u64);
            self.record_cache_writes(write_total, u.cache_creation.as_ref());
            self.record.server_tool_use = u.server_tool_use.clone();
            // Anthropic returns `service_tier` in the usage extras
            // forward-compat sweep; lift it when present.
            self.record.service_tier = u
                .extras
                .get("service_tier")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        self.observe_quota(resp.upstream_meta.as_ref());
    }

    /// Stamp token / quota / finish columns from one stream chunk, and
    /// advance the egress trace-summary tallies. Quota rides only on the
    /// first chunk's `upstream_meta`; tokens accumulate (last-writer-wins
    /// on the cumulative counters Anthropic emits at end-of-stream).
    pub(crate) fn observe_chunk(&mut self, chunk: &routectl_core::ChatChunk) {
        self.chunks += 1;
        for choice in chunk.choices.iter().rev() {
            if let Some(fr) = &choice.finish_reason {
                self.last_finish = Some(fr.clone());
                self.record.finish_reason = Some(fr.clone());
                break;
            }
        }
        if let Some(u) = &chunk.usage {
            let write_total = effective_cache_write_total(
                u.cache_creation_input_tokens,
                u.cache_creation.as_ref(),
            );
            if let Some(p) = u.prompt_tokens {
                self.last_prompt = Some(p);
                // Same cache-INCLUSIVE calibration evidence as the
                // non-streaming path takes; the cumulative counters
                // Anthropic emits on the terminal delta make
                // last-writer-wins the whole-prompt total.
                self.observed_prompt_total = p;
            }
            if let Some(c) = u.completion_tokens {
                self.last_completion = c;
                self.record.output_tokens = Some(c as u64);
            }
            if let Some(t) = u.total_tokens {
                self.last_total = t;
            }
            if let Some(r) = u.reasoning_tokens {
                self.record.reasoning_tokens = Some(r as u64);
            }
            if let Some(cr) = u.cache_read_input_tokens {
                self.record.cache_read = Some(cr as u64);
            }
            if u.cache_creation_input_tokens.is_some() || u.cache_creation.is_some() {
                self.record_cache_writes(write_total, u.cache_creation.as_ref());
            }
            if u.server_tool_use.is_some() {
                self.record.server_tool_use = u.server_tool_use.clone();
            }
            self.recompute_stream_input();
        }
        self.observe_quota(chunk.upstream_meta.as_ref());
    }

    /// Cache-exclusive new input from the latest prompt, cache read and
    /// effective write total, each of which a stream may report in a
    /// different chunk. Recomputed after every usage chunk so the input
    /// always pairs with the cache totals the row will store.
    fn recompute_stream_input(&mut self) {
        let Some(prompt) = self.last_prompt else {
            return;
        };
        let cache_read = saturate_to_u32(self.record.cache_read.unwrap_or(0));
        let write_total = saturate_to_u32(self.cache_write_total());
        self.record.input_tokens = Some(u64::from(cache_exclusive_input(
            prompt,
            cache_read,
            write_total,
        )));
    }

    /// Stamp the cache-write total and per-lifetime split as one pair from
    /// one usage object, so a stream's later usage never pairs its total
    /// with an earlier split. `total` is the same effective total the input
    /// subtraction used. The legacy per-TTL columns stay `None`.
    fn record_cache_writes(
        &mut self,
        total: Option<u64>,
        split: Option<&routectl_core::schema::CacheCreation>,
    ) {
        self.record.cache_write_tokens = total;
        self.record.cache_write_lifetimes = split.filter(|c| !c.is_empty()).map(|c| {
            c.iter()
                .map(|(seconds, tokens)| (seconds, u64::from(tokens)))
                .collect()
        });
    }

    /// The write total the row will store: the stated total, else the
    /// split's sum, else zero.
    fn cache_write_total(&self) -> u64 {
        routectl_usage::cache_write_columns(
            self.record.cache_write_tokens,
            self.record.cache_write_lifetimes.as_ref(),
        )
        .tokens
        .unwrap_or(0)
    }

    /// Lift whichever vendor quota snapshot the upstream reported into the
    /// shared QUOTA columns. The arms are INDEPENDENT (only one family is
    /// ever present on a response) and no-ops when absent. Numeric fields
    /// parse from their raw header strings; an unparseable value stays
    /// `None` rather than failing the row.
    fn observe_quota(&mut self, meta: Option<&routectl_core::upstream_meta::UpstreamMeta>) {
        let Some(meta) = meta else {
            return;
        };
        if let Some(q) = meta.anthropic_unified.as_ref() {
            self.observe_anthropic_quota(q);
        }
        if let Some(q) = meta.codex.as_ref() {
            self.observe_codex_quota(q);
        }
    }

    /// Map the Anthropic unified quota family into the shared QUOTA
    /// columns. `reset` and the utilization fields arrive as raw strings.
    /// The utilization values are already 0-1 fractions; a non-finite or
    /// wildly out-of-range parse is dropped rather than stored, since the
    /// ledger column is a REAL shared with the Codex arm.
    fn observe_anthropic_quota(&mut self, q: &routectl_core::AnthropicUnifiedQuota) {
        self.record.quota_claim = q.representative_claim.clone();
        self.record.quota_status = q.status.clone();
        self.record.quota_overage_status = q.overage_status.clone();
        self.record.quota_utilization = q
            .utilization
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(sane_fraction);
        self.record.quota_overage_utilization = q
            .overage_utilization
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(sane_fraction);
        self.record.quota_reset = q.reset.as_deref().and_then(|s| s.parse().ok());
        self.record.quota_extras = stamp_quota_extras(&q.extras);
    }

    /// Map the Codex quota family into the shared QUOTA columns. Codex
    /// reports used-percent on a 0-100 integer scale, so it normalizes to
    /// the column's 0-1 fraction; `primary_reset_at` is already epoch
    /// SECONDS -- the scale `quota_reset` stores -- so it lands verbatim.
    /// The Anthropic-only columns (status / overage) have no Codex
    /// counterpart and stay NULL.
    ///
    /// The router's `quota::reduce` module converts the same percent for a
    /// SEAT-PLACEMENT signal, and the two deliberately keep different bounds
    /// rather than sharing one function. This is an observability WRITE path,
    /// so its bounds are loose on purpose: a percent far above 100 is still
    /// RECORDED verbatim, because a weird upstream value is exactly what an
    /// operator needs to see. The routing reducer is bounded instead -- a value
    /// it cannot interpret at all becomes cap-dormant, and a finite percent
    /// over 100 saturates to an exhausted window rather than being stored raw.
    /// Two sites converting one percent can drift, so
    /// `the_ledger_and_the_routing_reducer_read_one_codex_percent_as_one_fraction`
    /// runs both on the same captured input and requires the same fraction.
    fn observe_codex_quota(&mut self, q: &routectl_core::CodexQuota) {
        self.record.quota_claim = q.active_limit.clone();
        self.record.quota_utilization = q
            .primary_used_percent
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(sane_percent)
            .map(|p| p / 100.0);
        self.record.quota_reset = q
            .primary_reset_at
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok());
        self.record.quota_extras = stamp_quota_extras(&q.extras);
    }

    /// Stamp the outcome-detail columns from a dispatch / stream error:
    /// the upstream HTTP status (when the error carries one), the short
    /// error-class token, and -- gated on a target having been evaluated --
    /// the canonical `resolved_class` failure token.
    /// Never the Display string. A typed upstream reason lands in
    /// `extra.upstream_reason`; only the terminal error reaches here, so a
    /// rejection a fallback recovered from leaves no key. A capability
    /// every lane refuses records the capability and its lanes in `extra`.
    ///
    /// `http_status` is the transport status the CLIENT received. Once the
    /// SSE head has committed (`mark_stream_http_committed` stamped 200), a
    /// later mid-stream upstream failure must not overwrite it: the client
    /// already saw a 200 status line, and the provider failure is carried by
    /// outcome / error_class / stream_stage instead. So the upstream status
    /// is recorded only while `http_status` is still unset -- this is the
    /// pre-head status recorder.
    ///
    /// `resolved_class` is stamped ONLY when `provider_kind` is already set
    /// (i.e. `observe_meta` ran and the walk evaluated a target, whether or
    /// not anything was sent to it). A failure before that leaves it NULL so it
    /// reads back "unclassified" rather than getting a fake network-ish class.
    /// A class with no token (`Unknown`) also stores NULL.
    pub(crate) fn observe_error(&mut self, e: &Error) {
        // Record the upstream status only while http_status is still unset
        // (pre-head), and only for a real HTTP code -- a status-0 upstream
        // error is a local gate / timeout sentinel, not a transport status.
        if self.record.http_status.is_none()
            && let Error::Upstream { status, .. } = e
            && *status != 0
        {
            self.record.http_status = Some(*status);
        }
        let class = error_class_of(e);
        self.record.error_class = Some(class.to_string());
        self.failure = FinalFailure::of_class(class);
        if let Some(reason) = e.upstream_reason() {
            self.stamp_extra("upstream_reason", reason.as_str());
        }
        if let Error::CapabilityUnsupportedEverywhere { capability, lanes } = e {
            self.stamp_capability_refusal(capability, lanes);
        }
        if let Some(provider_kind) = self.record.provider_kind.as_deref() {
            self.record.resolved_class = classify(e, Some(provider_kind))
                .class
                .class_token()
                .map(str::to_string);
        }
    }

    /// [`Self::observe_error`] for the error a stream ends in after its first
    /// content. The dispatch walk has handed that stream over and does not see
    /// its end, so an unreadable reply is counted here; the walk counts every
    /// other one.
    pub(crate) fn observe_mid_stream_error(&mut self, e: &Error) {
        self.observe_error(e);
        if e.is_unreadable_reply() {
            self.observation.note_unreadable_reply();
        }
    }

    /// [`Self::observe_error`] for a good reply routectl could not write in
    /// the client's format, whatever the variant of `e`.
    pub(crate) fn observe_render_failure(&mut self, e: &Error) {
        self.observe_error(e);
        self.failure = Some(FinalFailure::NotRendered);
    }

    /// Whether a request that ends well now may be listed.
    pub(super) fn may_report(&self) -> bool {
        self.report_seed.is_some() && self.observation.has_findings()
    }

    /// The report of a finished request that is listed, for a caller that
    /// knows when the client has the whole answer.
    pub(super) const fn take_report(&mut self) -> Option<Box<ProblemReport>> {
        self.report.take()
    }

    /// Stamp `http_status = 200` for a non-streaming success whose body the
    /// handler is about to return. Records the 200 the client receives.
    pub(crate) const fn mark_body_delivered(&mut self) {
        self.record.http_status = Some(200);
    }

    /// Stamp `http_status = 200` at the point the SSE head becomes
    /// client-visible (the first successful event send). Idempotent: only
    /// writes when `http_status` is still unset, so a repeat call over the
    /// stream lifetime is a no-op and a status recorded earlier is preserved.
    ///
    /// This is the streaming counterpart of `observe_response`'s fixed 200:
    /// http_status reflects the transport status the client received, which
    /// is 200 the moment the head commits. Call it only from a first-
    /// successful-send site, never at spawn: a disconnect before any byte
    /// flushed leaves the head uncommitted and http_status stays NULL.
    /// The first call also records when the first body event was enqueued.
    pub(crate) fn mark_stream_http_committed(&mut self) {
        if self.record.http_status.is_none() {
            self.record.http_status = Some(200);
        }
        if self.first_enqueue.is_none() {
            self.first_enqueue = Some(Instant::now());
        }
    }

    /// Record which capability every lane refused and the refusing lanes
    /// under `extra.unsupported_capability` / `extra.unsupported_lanes`,
    /// each value log-sanitized.
    fn stamp_capability_refusal(&mut self, capability: &str, lanes: &[Box<str>]) {
        self.stamp_extra(
            "unsupported_capability",
            &routectl_core::sanitize_for_log(capability),
        );
        let lanes = lanes
            .iter()
            .map(|lane| Value::String(routectl_core::sanitize_for_log(lane)))
            .collect();
        self.stamp_extra_value("unsupported_lanes", Value::Array(lanes));
    }

    /// Merge one string key into the record's `extra` JSON object,
    /// preserving any existing keys. The shared write path for additive
    /// disambiguation markers that reuse the existing `extra` column
    /// instead of a new schema column (`mark_stream_stage`'s
    /// `stream_stage`, `observe_meta`'s forwarded-credential
    /// `credential_source`).
    fn stamp_extra(&mut self, key: &str, value: &str) {
        self.stamp_extra_value(key, Value::String(value.to_string()));
    }

    /// Merge one key of any JSON type into the record's `extra` object,
    /// preserving the other keys.
    fn stamp_extra_value(&mut self, key: &str, value: Value) {
        let obj = self
            .record
            .extra
            .get_or_insert_with(|| Value::Object(serde_json::Map::new()));
        if !obj.is_object() {
            *obj = Value::Object(serde_json::Map::new());
        }
        if let Value::Object(map) = obj {
            map.insert(key.to_string(), value);
        }
    }

    /// Merge a metered stream's opening diagnostics into `extra`, timed
    /// against this request's start and first enqueued body event. Re-stamping as the
    /// stream progresses overwrites only these keys, so the row keeps the
    /// latest view on every exit, the `Drop` fallback included.
    pub(crate) fn stamp_opening_diagnostics(&mut self, diagnostics: &OpeningDiagnostics) {
        for (key, value) in diagnostics.extra_entries(self.start, self.first_enqueue) {
            self.stamp_extra_value(key, value);
        }
    }

    /// Stamp a stream-lifecycle stage marker into the record's `extra` JSON
    /// (`extra.stream_stage`). Lets the ledger tell a warm-hold pre-content
    /// dispatch failure apart from a mid-stream cut -- both are
    /// `Outcome::UpstreamError`, so the outcome column alone collapses them.
    /// Additive: preserves any existing `extra` object keys.
    pub(crate) fn mark_stream_stage(&mut self, stage: StreamStage) {
        self.stamp_extra("stream_stage", stage.as_str());
    }

    /// Record one live token-estimate observation into the router's per-lane
    /// calibration store, from the same values the ledger's own calibration
    /// pair is built from: the estimate stamped at the attempt site
    /// (`observe_meta`) and the upstream's cache-inclusive prompt total
    /// (`observe_response` / `observe_chunk`).
    ///
    /// Best-effort and POST-response, around `finalize`: call it once the
    /// served target and the response usage are observed. It must never change
    /// the response or fail the request.
    ///
    /// The lane is `(provider_kind, upstream)`: `self.record.upstream` is
    /// `DispatchMeta::served_upstream`, the wire id the request was sent with,
    /// and the same column the warm rebuild reads back. A dispatch missing
    /// either half forms no lane and is skipped inside the router.
    ///
    /// Admission mirrors the persisted pair exactly: only a success, only an
    /// own-credential dispatch, and only a nonzero prompt total. The canonical upstream field is not optional,
    /// so an upstream reporting nothing arrives as a real zero, and admitting
    /// it would drag the lane's correction toward zero -- the direction that
    /// makes the context-window gate admit oversized requests.
    pub(crate) fn record_calibration_sample(
        &self,
        samples: &routectl_router::LiveSampleSink,
        session_key: Option<&str>,
    ) {
        let Some(estimated_tokens) = self.record.calib_estimated_tokens else {
            return;
        };
        let Some(prompt_tokens) = self.admissible_prompt_total(Outcome::Ok) else {
            return;
        };
        samples.record_calibration_sample(
            self.record.provider_kind.as_deref(),
            self.record.upstream.as_deref(),
            session_key,
            estimated_tokens,
            prompt_tokens,
            ms_to_system_time(self.record.ts_start),
        );
    }

    /// Stamp timing + outcome and emit the row exactly once. Idempotent:
    /// Never blocks / awaits / panics -- safe from Drop.
    pub(crate) fn finalize(&mut self, outcome: Outcome) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        #[cfg(test)]
        super::response_wire::order_probe::note(super::response_wire::order_probe::Step::Row(
            outcome,
        ));
        self.record.outcome = outcome;
        let snapshot = self.observation.snapshot();
        self.stamp_observation(&snapshot);
        self.admit_evidence_pair(outcome);
        self.record.ts_end = epoch_ms_now();
        self.record.latency_ms = i64::try_from(self.start.elapsed().as_millis()).unwrap_or(0);
        self.record.ttfb_ms = self
            .first_byte
            .map(|fb| i64::try_from(fb.duration_since(self.start).as_millis()).unwrap_or(0));
        self.emit_egress_summary();
        self.emit_cache_outcome();
        self.emit_cache_summary();
        emit_request_finished(&self.record);
        self.report = self
            .report_seed
            .take()
            .and_then(|seed| seed.into_report(&self.record, &snapshot, self.failure));
        // Move the owned record into the channel rather than cloning a
        // wide ~40-column struct (some columns carry JSON Value trees).
        // `finalized` is already set above, so the only later access --
        // Drop -- short-circuits and never touches the taken record.
        self.usage.try_send(std::mem::take(&mut self.record));
    }

    /// Copy the request's observation into the row: the five counts, the six
    /// skip counts, the five walk counts and the probe flag always; the kinds
    /// of lost content and odd events only when there are any; the served
    /// identity only when `observe_meta` never ran (a dispatch dropped
    /// mid-flight), so a row still names the last target tried.
    fn stamp_observation(&mut self, snapshot: &ObservationSnapshot) {
        self.record.wire_losses = snapshot.wire_losses;
        self.record.translation_drops = snapshot.translation_drops;
        self.stamp_translation_kinds(&snapshot.translation_drop_kinds, &snapshot.odd_event_kinds);
        self.record.local_refusals = snapshot.local_refusals;
        self.record.field_repairs = snapshot.field_repairs;
        self.record.missing_terminals = snapshot.missing_terminals;
        self.record.skip_credential_unusable = snapshot.skips.credential_unusable;
        self.record.skip_account_parked = snapshot.skips.account_parked;
        self.record.skip_breaker_open = snapshot.skips.breaker_open;
        self.record.skip_rate_limited = snapshot.skips.rate_limited;
        self.record.skip_capability = snapshot.skips.capability;
        self.record.skip_context_window = snapshot.skips.context_window;
        self.record.request_caused_failures = snapshot.walk.request_caused;
        self.record.excluded_endpoint = snapshot.walk.excluded_endpoint;
        self.record.excluded_model = snapshot.walk.excluded_model;
        self.record.excluded_target = snapshot.walk.excluded_target;
        self.record.excluded_probe_run = snapshot.walk.excluded_probe_run;
        self.record.probe = snapshot.probe;
        if !self.meta_observed
            && let Some(target) = &snapshot.last_target
        {
            self.stamp_served_identity(target.clone());
        }
    }

    /// Name the lost content under `extra.translation_kinds.dropped` as sorted
    /// `lane/class` strings. Only losses belong under `dropped`: its length is
    /// the row's `translation_drops`. Upstream events that contradicted their
    /// stream with no loss to show go under `odd_events`. An empty list gets no
    /// key, and a request with neither gets no `translation_kinds`.
    fn stamp_translation_kinds(
        &mut self,
        dropped: &BTreeSet<(&'static str, &'static str)>,
        odd_events: &BTreeSet<(&'static str, &'static str)>,
    ) {
        let kinds: serde_json::Map<String, serde_json::Value> =
            [("dropped", dropped), ("odd_events", odd_events)]
                .into_iter()
                .filter(|(_, pairs)| !pairs.is_empty())
                .map(|(key, pairs)| {
                    let names = pairs.iter().map(|(lane, kind)| format!("{lane}/{kind}"));
                    (key.to_owned(), names.collect())
                })
                .collect();
        if !kinds.is_empty() {
            self.stamp_extra_value("translation_kinds", kinds.into());
        }
    }

    fn stamp_served_identity(&mut self, target: ServedIdentity) {
        if let Some(alias) = target.alias {
            self.record.alias = alias;
        }
        self.record.model = target.model;
        self.record.upstream = target.upstream;
        self.record.provider = target.provider;
        self.record.provider_kind = target.provider_kind;
        self.record.seat = target.seat;
    }

    /// Admit or refuse the calibration evidence PAIR as a unit.
    ///
    /// The estimate column was copied from the dispatch meta long before the
    /// outcome was known (`observe_meta`), so a refusal decided here has to
    /// clear it as well: a row carrying an estimate with no paired actual
    /// would put the two columns in different populations, and an
    /// estimate-side aggregate would then count samples the actual-side
    /// aggregate skips.
    const fn admit_evidence_pair(&mut self, outcome: Outcome) {
        match self.admissible_prompt_total(outcome) {
            Some(total) => self.record.calib_prompt_tokens = Some(total),
            None => {
                self.record.calib_prompt_tokens = None;
                self.record.calib_estimated_tokens = None;
            }
        }
    }

    /// The observed cache-INCLUSIVE prompt total, if it is admissible as
    /// calibration evidence for a row finishing with `outcome`.
    ///
    /// Three refusals, all fail-closed:
    ///
    /// - a non-success row is refused outright -- a partial or failed request
    ///   has no trustworthy pairing between what was estimated and what the
    ///   upstream actually charged for;
    /// - a success reporting a ZERO total is refused. The canonical prompt
    ///   field is not optional, so an upstream that reports nothing arrives
    ///   here as a real 0 rather than an absence, and a stored 0 would drag a
    ///   later correction factor toward zero on what is purely a data bug;
    /// - a dispatch served on a forwarded client credential is refused: only
    ///   own-credential traffic is admissible calibration evidence.
    const fn admissible_prompt_total(&self, outcome: Outcome) -> Option<u64> {
        if !matches!(outcome, Outcome::Ok)
            || self.served_forwarded_credential
            || self.observed_prompt_total == 0
        {
            return None;
        }
        Some(self.observed_prompt_total as u64)
    }

    /// Whether routectl placed a cache marker of its own on this request,
    /// front or terminal. The upstream reports one write total for both.
    fn has_auto_emitted_marker(&self) -> bool {
        self.cache_strategy == Some(AUTO_EMITTED)
            || self.record.cache_front_decision.as_deref() == Some(AUTO_EMITTED)
    }

    /// Emit an auto-emitted breakpoint's outcome at DEBUG, where `cache_read`
    /// tells an unread write (0) from a healthy one, and one WARN when an
    /// unread write makes its pair's warning due. No-op when nothing was
    /// created or no read was reported. Counts only, never content.
    fn emit_cache_outcome(&self) {
        let cache_creation = self.cache_write_total();
        let Some(cache_read) = self.record.cache_read else {
            return;
        };
        if !self.has_auto_emitted_marker() || cache_creation == 0 {
            return;
        }
        let provider = self.record.provider.as_deref().unwrap_or("");
        let model = self.record.upstream.as_deref().unwrap_or("");
        tracing::debug!(
            provider = %routectl_core::sanitize_for_log(provider),
            model = %routectl_core::sanitize_for_log(model),
            strategy = AUTO_EMITTED,
            cache_creation = cache_creation,
            cache_read = cache_read,
            "cache_auto_outcome",
        );
        if is_cache_thrash(Some(AUTO_EMITTED), cache_creation, Some(cache_read))
            && let Some(run) = (self.unread_writes).record(provider, model, cache_creation)
        {
            tracing::warn!(
                provider = %routectl_core::sanitize_for_log(provider),
                model = %routectl_core::sanitize_for_log(model),
                strategy = AUTO_EMITTED,
                unread_writes = run.writes,
                unread_tokens = run.tokens,
                span_secs = run.span.as_secs(),
                "cache_auto_outcome",
            );
        }
    }

    /// Emit the per-request cache breadcrumb at DEBUG:
    /// `cache=READ/PROMPT (PCT%)`. READ is the cache-read token count;
    /// PROMPT is the cache-INCLUSIVE prompt total, reconstructed from the
    /// cache-EXCLUSIVE `input_tokens` the record stores plus the disjoint
    /// cache columns (`input_tokens + cache_read + cache_write_tokens`).
    /// The INFO `request finished` line already carries
    /// `cache_read`. Counts / ids / strategy only -- never message content /
    /// secrets / bodies.
    fn emit_cache_summary(&self) {
        let cache_read = self.record.cache_read.unwrap_or(0);
        let cache_creation = self.cache_write_total();
        let prompt = self
            .record
            .input_tokens
            .unwrap_or(0)
            .saturating_add(cache_read)
            .saturating_add(cache_creation);
        let pct = cache_hit_pct(cache_read, prompt);
        tracing::debug!(
            request_id = %routectl_core::sanitize_for_log(&self.record.request_id),
            provider = %routectl_core::sanitize_for_log(self.record.provider.as_deref().unwrap_or("")),
            model = %routectl_core::sanitize_for_log(self.record.model.as_deref().unwrap_or("")),
            strategy = %self.cache_strategy.unwrap_or(""),
            cache_read = cache_read,
            prompt = prompt,
            cache_hit_pct = pct,
            "cache={cache_read}/{prompt} ({pct}%)",
        );
    }

    /// Emit the single `direction=egress` stream trace-summary line that
    /// the old `EgressStreamSummary` produced. Counts/ids/finish only --
    /// never message content. A non-clean exit (no observed finish) reports
    /// `"truncated"` so operators can still enumerate cuts.
    fn emit_egress_summary(&self) {
        if self.chunks == 0 && self.last_finish.is_none() {
            // Non-streaming or pre-upstream exit: no stream to summarize.
            return;
        }
        let last_prompt = self.last_prompt.unwrap_or(0);
        let usage = (last_prompt != 0 || self.last_completion != 0 || self.last_total != 0)
            .then_some(routectl_core::Usage {
                prompt_tokens: last_prompt,
                completion_tokens: self.last_completion,
                total_tokens: self.last_total,
                ..Default::default()
            });
        let finish_reason = if matches!(self.record.outcome, Outcome::Ok) {
            self.last_finish.as_deref()
        } else {
            Some("truncated")
        };
        routectl_core::trace_stream_summary(
            "egress",
            "ingress",
            &self.ingress_id,
            self.chunks,
            finish_reason,
            usage.as_ref(),
        );
    }
}

impl Drop for UsageCapture {
    fn drop(&mut self) {
        // Observed hangups finalize before the capture drops, so reaching
        // here unfinalized means the owning future was dropped without its
        // exit being seen.
        if !self.finalized {
            self.finalize(Outcome::Cancelled);
        }
    }
}

#[cfg(test)]
#[path = "usage_capture_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "usage_capture_reason_tests.rs"]
mod reason_tests;

#[cfg(test)]
#[path = "usage_capture_forwarded_calibration_tests.rs"]
mod forwarded_calibration_tests;

#[cfg(test)]
#[path = "usage_capture_observation_tests.rs"]
mod observation_tests;

#[cfg(test)]
#[path = "usage_capture_finished_log_tests.rs"]
mod finished_log_tests;

#[cfg(test)]
#[path = "usage_capture_cache_parity_tests.rs"]
mod cache_parity_tests;
