//! Generic ingress driver: parses one HTTP body via an `IngressAdapter`,
//! routes to `Router::complete_with_options` / `stream_with_options`,
//! and renders the response/chunks via the same adapter.
//!
//! Both `/v1/chat/completions` (OpenAI) and `/v1/messages` (Anthropic)
//! handlers delegate here. The only difference between the two is the
//! adapter passed in.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use routectl_core::Error;
use routectl_core::ForwardedBearer;
use routectl_core::ParsedErrorBody;
use routectl_core::wire_check::{IngressDialect, StreamExit};
use routectl_providers::is_client_safe_token;
use routectl_router::{DispatchedStream, ResponseCheck, Router, RouterOptions};
use routectl_usage::{Outcome, UsageHandle, UsageRecord};
use serde_json::{Value, json};
use tokio_stream::wrappers::ReceiverStream;
use tracing::Instrument;

use crate::handlers::ingress_wire::{capture_ingress_wire, classify_harness};
use crate::handlers::opening_meter::{OpeningMeter, StreamTurn};
use crate::handlers::problem_report::{ProblemReport, report_after};
use crate::handlers::pure_proxy_admission::enforce_pure_proxy_admission;
use crate::handlers::response_wire::{
    CheckedBody, ClientSink, PendingRow, abandon_unrendered, response_edits_for,
};
use crate::handlers::stream_evidence_settle::{StreamEvidenceSettler, StreamEvidenceSlot};
use crate::handlers::usage_capture::{
    StreamStage, UsageCapture, build_usage_draft, outcome_for_dispatch_err,
};
use crate::ingress::shown_choice::only_shown_choice;
use crate::ingress::{
    ErrorEnvelopeShape, IngressAdapter, IngressStreamState, RenderContext, SseEvent,
    StreamRequestContext,
};
use crate::server::AppState;
use crate::server::confirmation_advance::ConfirmationTracker;
use crate::server::problems::ProblemStore;
use crate::server::request_id::RequestId;
use crate::server::unread_cache_writes::UnreadCacheWrites;

const DISABLE_FALLBACKS_HEADER: &str = "x-routectl-disable-fallbacks";

/// Client-facing response header carrying the upstream provider's own
/// correlation id (lifted from `x-request-id` / `x-oai-request-id` /
/// `cf-ray` on the upstream error response). Emitted only when the mapped
/// `Error::Upstream` carried one, so a caller can quote it to vendor
/// support when correlating a failed request.
const UPSTREAM_REQUEST_ID_HEADER: &str = "x-upstream-request-id";

/// Inbound header that claude-code stamps with its logical session id.
/// Read ONLY for the pure-proxy admission gate's header-presence check
/// (`session_id_of` below, consumed by `enforce_pure_proxy_admission`).
/// The usage ledger's `session_id` column no longer reads this header
/// directly -- it reads the canonical `inbound_session_key` (header THEN
/// `metadata.session_id` fallback) via `build_usage_draft`.
const SESSION_ID_HEADER: &str = "x-claude-code-session-id";

/// Grace window the streaming handler holds a dispatch un-flushed before it
/// commits the SSE `Response` and goes warm-hold. This is a flush-timing
/// backstop, NOT a failover threshold: on expiry the handler flushes the
/// synthetic early frame as the first body byte and KEEPS waiting on the
/// SAME dispatch (flush-and-continue), it never aborts or fails the request
/// over. Sized well above typical fast-error latency (sub-second, so a fast
/// chain-exhaustion still resolves inside grace and keeps its real HTTP
/// status + the SDK's pre-stream 529 retry) and far below the client-side
/// ~300s headers wall. Note p50 first-token is several seconds, so most
/// HEALTHY streams hit grace and go warm-hold -- the intended common path.
const STREAM_EARLY_FLUSH_GRACE: Duration = Duration::from_millis(2500);

/// The dispatch future held un-awaited across the early-flush grace window.
/// Boxed as a `'static` trait object (rather than borrowing the router) so
/// the grace-expiry branch can MOVE the still-pending future into the
/// spawned warm render task.
type DispatchFut = Pin<Box<dyn Future<Output = DispatchedStream> + Send>>;

pub async fn ingress_handle<A: IngressAdapter + 'static>(
    state: Arc<AppState>,
    headers: HeaderMap,
    request_id: Option<RequestId>,
    body: Result<Bytes, axum::extract::rejection::BytesRejection>,
    adapter: A,
) -> Response {
    let envelope = adapter.error_envelope_shape();

    // Snapshot the live Router once per request so a hot-swap mid-
    // request does not mix old + new routing state. Every read after
    // this point goes through `router`, not `state.router.load*`.
    let router = state.router.load_full();

    // Forwarded-mode (pure-proxy) admission gate: reject an invalid
    // MITM-inference-path request at the ingress boundary BEFORE body
    // parse and dispatch. `enforce_pure_proxy_admission` is the single
    // admission point for every inference endpoint: the three dialects
    // funnel through here, and `messages_count_tokens` calls it at the
    // same position. A no-op for every request that did not arrive through
    // that path: own-provider and non-Anthropic-dialect traffic is admitted
    // untouched.
    if let Some(resp) = enforce_pure_proxy_admission(&headers, envelope, &state.mitm_seam_nonce) {
        return resp;
    }

    // Buffer the raw body ourselves (via the `Bytes` extractor) instead
    // of letting an axum `Json<Value>` extractor parse it: the adapter
    // now owns the single wire->canonical parse, so a second `Value`
    // materialization here would be the double-parse this path removes.
    // The `Bytes` extractor still honors the `DefaultBodyLimit` layer, so
    // an oversized body surfaces here as a 413 rejection (untouched); a
    // missing/non-JSON content-type is enforced explicitly below since
    // `Bytes` does not gate on it.
    let raw_body = match body {
        Ok(b) => b,
        Err(rej) => return render_body_rejection(envelope, rej),
    };
    if !is_json_content_type(&headers) {
        return render_unsupported_media_type(envelope);
    }

    let mut req = match adapter.parse_request(&headers, raw_body.as_ref()) {
        Ok(r) => r,
        Err(e) => return render_parse_failure(&router, adapter.dialect(), envelope, e),
    };
    capture_ingress_wire(&headers, &raw_body, &mut req);

    capture_forwarded_identity(&headers, &router, &state.mitm_seam_nonce, &mut req);
    crate::ingress::session_key::derive_missing_session_key(
        &mut req,
        state.conversation_key_salt.as_deref(),
        |req| router.is_probe(req),
    );

    // Compiled-pin drift observation, once per inbound request, AFTER the
    // body parsed and BEFORE dispatch: a request that never parsed is not
    // a client report worth recording, and observing here (rather than on
    // the provider leg) keeps it exactly-once under retry and fallback.
    // This funnel covers the messages / chat-completions / responses
    // dialects on both the complete and stream paths; count_tokens has its
    // own call site because it does not funnel through here.
    state.cc_pin_drift.observe_headers(&headers);

    let mut opts = RouterOptions::new();
    opts.disable_fallbacks = header_truthy(&headers, DISABLE_FALLBACKS_HEADER);

    // Trace-level ingress request headers (direction 1: client ->
    // routectl). Opt-in via ROUTECTL_TRACE_HEADERS. Single call site
    // here covers both dialects and both the stream + non-stream
    // paths below; inherits the request_id span like trace_ingress_body.
    // The guarded wrapper builds zero header JSON unless the toggle and
    // TRACE are both on (mirrors routectl_providers::header_trace).
    trace_ingress_headers_of(adapter.id(), &headers);

    // Seed the usage-capture draft from the request shape + identity
    // BEFORE dispatch, so a row is emitted on every exit path including
    // a pre-dispatch gate block (where no DispatchMeta-derived served_*
    // fields exist yet). The dispatch + token + outcome fields are
    // stamped later by the capture guard.
    let request_id = request_id.map(|r| r.0).unwrap_or_default();
    let draft = build_usage_draft(adapter.id(), &req, request_id, classify_harness(&headers));

    let streaming = req.stream == Some(true);
    // Admission of a metered stream: the turn's anchor order is reserved
    // here, before the request is measured, and read off the same Router
    // snapshot the dispatch will use.
    let meter = (streaming && adapter.reports_opening_usage())
        .then(|| OpeningMeter::admit(&state.context_anchors, &router, &req));
    // The confirmation tracker rides alongside the usage handle, by the same route
    // and for the same reason: both are daemon-owned sinks a request writes to, and
    // neither belongs to the request. Cloned Arcs, so the handler holds no borrow of
    // `state` across the dispatch await.
    let confirmations = Arc::clone(&state.confirmation_advances);
    if streaming {
        let evidence =
            StreamEvidenceSlot::new(StreamEvidenceSettler::new(Arc::clone(&state.router)));
        stream_response(
            router,
            req,
            opts,
            adapter,
            state.usage.clone(),
            Arc::clone(&state.unread_cache_writes),
            Arc::clone(&state.problems),
            confirmations,
            draft,
            meter,
            evidence,
        )
        .await
    } else {
        complete_response(
            router,
            req,
            opts,
            adapter,
            envelope,
            state.usage.clone(),
            Arc::clone(&state.unread_cache_writes),
            Arc::clone(&state.problems),
            confirmations,
            draft,
        )
        .await
    }
}

/// Best-effort logical session id from the inbound
/// `x-claude-code-session-id` header. `None` when absent or non-UTF-8.
pub(crate) fn session_id_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SESSION_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Forwarded-mode capture (first-party passthrough), the one capture step
/// every inference endpoint runs after its parse: stash the inbound bearer
/// for opt-in relay to the upstream and the client's `x-stainless-*` SDK
/// fingerprint so the Anthropic-API egress presents the client's real
/// identity on the forwarded leg. Both run under the two-key gate
/// ([`forwarded_capture_armed`]); with no configured forwarded provider or
/// no nonce-matching seam header both carriers stay byte-identical to the
/// pre-passthrough path.
pub(crate) fn capture_forwarded_identity(
    headers: &HeaderMap,
    router: &routectl_router::Router,
    seam_nonce: &crate::ingress::MitmSeamNonce,
    req: &mut routectl_core::ChatRequest,
) {
    capture_forwarded_bearer(headers, router, seam_nonce, req);
    capture_stainless_headers(headers, router, seam_nonce, req);
}

/// Populate `req.routectl_internal.forwarded_bearer` with the inbound
/// `Authorization` bearer ONLY when BOTH keys of the two-key gate turn:
///
/// - (a) header-is-a-hint: the `x-routectl-mitm-proxied` seam header carries
///   the process's [`crate::ingress::MitmSeamNonce`] value. The MITM
///   front-proxy (`proxy::split`) stamps that exact value exclusively on
///   the re-injected api.anthropic.com inference leg, so a matching value
///   marks a request that arrived through that channel; and
/// - (b) config-is-the-capability: a `credential = "forwarded"`
///   provider is configured (`Router::has_forwarded_provider`). No
///   configured forwarded provider means this never turns.
///
/// When either key is missing -- no forwarded provider configured, no
/// nonce-matching seam header, or no inbound bearer -- `forwarded_bearer`
/// stays `None` and the carrier is byte-identical to the non-passthrough
/// path. The raw token is wrapped in `ForwardedBearer` (redact-on-Debug) the
/// instant it is captured, and this path emits no tracing, so the token is
/// never logged.
fn capture_forwarded_bearer(
    headers: &HeaderMap,
    router: &routectl_router::Router,
    seam_nonce: &crate::ingress::MitmSeamNonce,
    req: &mut routectl_core::ChatRequest,
) {
    if !forwarded_capture_armed(headers, router, seam_nonce) {
        return;
    }
    if let Some(token) = extract_authorization_bearer(headers) {
        req.routectl_internal.forwarded_bearer = Some(ForwardedBearer::new(token));
    }
}

/// Header-name prefix (case-insensitive) of the Stainless SDK fingerprint
/// headers captured on the forwarded leg. Owns its own namespace,
/// disjoint from the `x-claude-code-*` set on `claude_code_headers`.
const STAINLESS_HEADER_PREFIX: &str = "x-stainless-";

/// Populate `req.routectl_internal.stainless_headers` with the inbound
/// `x-stainless-*` SDK fingerprint headers, under the SAME two-key gate
/// as [`capture_forwarded_bearer`] (nonce-matching seam header present AND
/// a forwarded provider configured). On the forwarded (pure-proxy) leg the
/// Anthropic-API egress presents the client's real identity, so these
/// client-supplied Stainless headers override routectl's minted cloak
/// fingerprint downstream.
///
/// A SEPARATE carrier from `claude_code_headers` on purpose: that field is
/// contractually `x-claude-code-*`-only. These are NON-secret fingerprint
/// values (no redaction). When either gate key is missing -- no forwarded
/// provider configured, or no nonce-matching seam header -- `stainless_headers`
/// stays empty and the carrier is byte-identical to the non-passthrough
/// path. Non-UTF-8 values are skipped; capture order mirrors inbound order.
fn capture_stainless_headers(
    headers: &HeaderMap,
    router: &routectl_router::Router,
    seam_nonce: &crate::ingress::MitmSeamNonce,
    req: &mut routectl_core::ChatRequest,
) {
    if !forwarded_capture_armed(headers, router, seam_nonce) {
        return;
    }
    for (name, val) in headers {
        if !name
            .as_str()
            .to_ascii_lowercase()
            .starts_with(STAINLESS_HEADER_PREFIX)
        {
            continue;
        }
        let Ok(v) = val.to_str() else { continue };
        req.routectl_internal
            .stainless_headers
            .push((name.as_str().to_string(), v.to_string()));
    }
}

/// The two-key forwarded-capture gate shared by `capture_forwarded_bearer`
/// and `capture_stainless_headers`:
///
/// - (a) header-is-a-hint: the `x-routectl-mitm-proxied` seam header carries
///   `seam_nonce`'s value (the MITM front-proxy stamps that exact value
///   only on the re-injected api.anthropic.com inference leg -- a wrong
///   value or an absent header are both treated as seam-absent, per
///   `MitmSeamNonce::is_present_in`); AND
/// - (b) config-is-the-capability: a `credential = "forwarded"`
///   provider is configured (`Router::has_forwarded_provider`, cached at
///   router build time -- no per-request config scan).
///
/// `false` in own mode and on every non-forwarded path, so both capture
/// sites leave their carriers byte-identical to the pre-passthrough state.
///
/// `pub(crate)`: also the gate `handlers::models::list_models` reuses to
/// decide whether the `/v1/models` proxy-through may even attempt to read
/// a captured bearer -- one gate, shared, so the two call sites cannot
/// drift on the two-key check.
pub(crate) fn forwarded_capture_armed(
    headers: &HeaderMap,
    router: &routectl_router::Router,
    seam_nonce: &crate::ingress::MitmSeamNonce,
) -> bool {
    if !seam_nonce.is_present_in(headers) {
        return false;
    }
    router.has_forwarded_provider()
}

/// Extract the token from an inbound `Authorization: Bearer <token>`
/// header. Returns the trimmed token (scheme stripped) when the header is
/// present, valid UTF-8, and carries a non-empty `Bearer` credential;
/// `None` for an absent / non-UTF-8 header, a non-`Bearer` scheme, or an
/// empty token. The scheme match is ASCII-case-insensitive per RFC 7235.
/// Pure -- no config access, no logging; the caller gates on config before
/// wrapping the result in a redacting newtype.
pub(crate) fn extract_authorization_bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())?
        .trim();
    let (scheme, token) = raw.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    Some(token.to_string())
}

/// Treat a header value as truthy when set to "1", "true", or "yes"
/// (case-insensitive). Absent or empty headers are false.
fn header_truthy(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Render an `axum::extract::rejection::JsonRejection` into a properly
/// shaped error envelope while preserving the rejection's status code.
///
/// Axum's body extractor surfaces 413 Payload Too Large (body-size cap),
/// 415 Unsupported Media Type (missing/wrong content-type), and 400 Bad
/// Request (parse failure) on the rejection's `status()`. Both
/// `/v1/messages` and `/v1/messages/count_tokens` route their JSON
/// rejections through here so the status code never gets collapsed to
/// 400 and the dialect-correct envelope (Anthropic vs OpenAI) is used.
/// True when the request `content-type` names JSON: `application/json`,
/// a `+json` structured-syntax suffix (e.g. `application/vnd.foo+json`),
/// or either with parameters (`; charset=utf-8`). Mirrors the essence
/// check the axum `Json` extractor applied before ingress switched to
/// the `Bytes` extractor, which does not gate on content-type. A missing
/// or non-JSON content-type yields `false` -> 415.
pub(crate) fn is_json_content_type(headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    // Drop any parameters (`; charset=...`); content-type is
    // case-insensitive, so compare on a lowercased essence.
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let Some(subtype) = essence.strip_prefix("application/") else {
        return false;
    };
    subtype == "json" || subtype.ends_with("+json")
}

/// Render the 415 for a missing or non-JSON `content-type`. The envelope
/// shape + classifier are the routectl-owned contract; the human message
/// is ours (the pins assert only that it is non-empty).
pub(crate) fn render_unsupported_media_type(shape: ErrorEnvelopeShape) -> Response {
    error_response(
        shape,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_media_type",
        "unsupported content-type; expected application/json",
        "invalid_request_error",
        None,
        None,
        None,
        None,
        None,
    )
}

/// Render the 400 for a body whose top-level JSON failed to parse inside
/// the adapter (surfaced as `Error::Json`). Matches the envelope the
/// axum `Json` extractor's syntax-error 400 produced before ingress
/// owned the parse.
pub(crate) fn render_malformed_body(shape: ErrorEnvelopeShape) -> Response {
    error_response(
        shape,
        StatusCode::BAD_REQUEST,
        "bad_request",
        "malformed JSON in request body",
        "invalid_request_error",
        None,
        None,
        None,
        None,
        None,
    )
}

/// Count a request the `dialect` ingress failed to parse as a refusal on
/// `<dialect>->local` and render its 400. A top-level JSON syntax failure
/// (`Error::Json`) renders as the malformed-body envelope the axum `Json`
/// extractor produced before the adapter owned the parse.
pub(crate) fn render_parse_failure(
    router: &Router,
    dialect: IngressDialect,
    shape: ErrorEnvelopeShape,
    e: Error,
) -> Response {
    if let Some(reason) = e.refusal_reason() {
        router.record_ingress_refusal(dialect, reason);
    }
    match e {
        Error::Json(_) => render_malformed_body(shape),
        e => map_error(shape, e),
    }
}

/// Render a `Bytes`-extractor rejection into the dialect error envelope.
/// The only rejection the `DefaultBodyLimit` layer surfaces on this path
/// is 413 Payload Too Large (oversized body); mirror its status into the
/// envelope rather than collapsing it to 400.
pub(crate) fn render_body_rejection(
    shape: ErrorEnvelopeShape,
    e: axum::extract::rejection::BytesRejection,
) -> Response {
    let status = e.status();
    let kind = if status == StatusCode::PAYLOAD_TOO_LARGE {
        "payload_too_large"
    } else {
        "bad_request"
    };
    error_response(
        shape,
        status,
        kind,
        &e.to_string(),
        "invalid_request_error",
        None,
        None,
        None,
        None,
        None,
    )
}

/// Build the 200 response for a rendered non-streaming body: the finished
/// wire `Bytes` carried straight through with an explicit
/// `application/json` content-type. The adapter already serialized the
/// canonical response to these exact bytes (single serialize), so the
/// handler adds no second pass. Named as a seam so the egress bytes +
/// header are unit-testable without driving a full dispatch.
fn ok_json_response(body: impl Into<Body>) -> Response {
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body.into(),
    )
        .into_response()
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a distinct owned input or sink this walk needs for its \
              whole life -- the adapter, the envelope shape, and the four daemon-owned \
              sinks (usage, unread writes, problems, confirmations) are read at unrelated points, so \
              bundling them would make one struct nobody reads as a unit"
)]
async fn complete_response<A: IngressAdapter>(
    router: Arc<routectl_router::Router>,
    mut req: routectl_core::ChatRequest,
    opts: RouterOptions,
    adapter: A,
    envelope: ErrorEnvelopeShape,
    usage: UsageHandle,
    unread_writes: Arc<UnreadCacheWrites>,
    problems: Arc<ProblemStore>,
    confirmations: Arc<ConfirmationTracker>,
    draft: UsageRecord,
) -> Response {
    let mut capture = UsageCapture::for_request(
        draft,
        usage,
        adapter.id().to_string(),
        &mut req,
        unread_writes,
        problems,
    );
    crate::ingress::openai_responses::note_parse_drops_on_observation(&req);
    // Extract the canonical live session key BEFORE dispatch moves `req`
    // into the router. POST-response calibration recording (below)
    // groups by this same value the usage ledger's `session_id` column was
    // seeded from (`build_usage_draft`) -- one derivation, read twice.
    let session_key = req.routectl_internal.inbound_session_key.clone();
    let render_ctx = RenderContext::of(&req);
    let mut dispatched = router.complete_with_options(req, opts).await;
    let response_check = dispatched.meta.response_check.take();
    capture.observe_meta(
        &dispatched.meta,
        router.catalog_version(),
        router.overlay_revision(),
    );
    // FIELD-VERDICT rows ride the ACKNOWLEDGED path, and the acknowledgment is what
    // advances pre-flight eligibility -- so a verdict this walk just minted becomes
    // eligible for the NEXT request in this same process, with no restart. A no-op
    // unless this walk minted one, which is the rare tail rather than the common path.
    //
    // SYNCHRONOUS on purpose: it admits the row and hands the receipt to a daemon-owned
    // task, so a cancelled client cannot abandon a committed row and this response does
    // not wait on SQLite. THE canonical explanation for all three walks -- see
    // `handlers::capability_ack_drain` and `server::confirmation_advance` for the
    // reasoning; the other two call sites cross-reference this one rather than repeat
    // it.
    capture.acknowledge_field_confirmations(
        &router,
        &confirmations,
        &dispatched.meta,
        router.catalog_version(),
        router.overlay_revision(),
    );
    match dispatched.result {
        Ok(resp) => {
            // Non-streaming first byte == the response being ready.
            capture.mark_first_byte();
            capture.observe_response(&resp);
            let mut response_edits = response_edits_for(response_check.as_ref());
            match adapter.render_response_declared(resp, &render_ctx, &mut response_edits) {
                Ok(body) => {
                    // Upstream delivered AND we serialized it: this is the
                    // only path where the client receives 200 + body. The
                    // row (and the live calibration sample sharing its
                    // `ok` boundary) is written by the body once it is sent,
                    // after the response-leg compare, so the row counts what
                    // that compare found; a body dropped unsent writes it as
                    // `client_disconnect`.
                    //
                    // The trace-level egress body (dir 4) fires inside the
                    // adapter render now, before the single `to_vec`: the
                    // handler holds only the finished wire bytes and no
                    // longer has the `Value` the trace redactor needs.
                    let resp = ok_json_response(Body::new(CheckedBody::new(
                        body,
                        response_check,
                        response_edits,
                        PendingRow::new(capture, router.live_samples(), session_key),
                    )));
                    // Dir 4: egress response headers, captured from the
                    // built response so the trace reflects what the client
                    // receives. Read before returning (no borrow conflict;
                    // the helper only reads `resp.headers()`).
                    trace_egress_headers_of(adapter.id(), &resp);
                    resp
                }
                Err(e) => {
                    // Upstream gave a good response but we could not
                    // serialize it to wire bytes -> the client receives an
                    // error, so the row must not say `ok`.
                    abandon_unrendered(response_check);
                    capture.observe_render_failure(&e);
                    capture.finalize(Outcome::UpstreamError);
                    report_after(map_error(envelope, e), capture.take_report())
                }
            }
        }
        Err(e) => {
            capture.observe_error(&e);
            capture.finalize(outcome_for_dispatch_err(&dispatched.meta));
            report_after(map_error(envelope, e), capture.take_report())
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a distinct owned input or sink the stream walk hands \
              to its render task; the meter is the one request-scoped seed built at \
              admission, before the request is moved here"
)]
async fn stream_response<A: IngressAdapter + 'static>(
    router: Arc<routectl_router::Router>,
    mut req: routectl_core::ChatRequest,
    mut opts: RouterOptions,
    adapter: A,
    usage: UsageHandle,
    unread_writes: Arc<UnreadCacheWrites>,
    problems: Arc<ProblemStore>,
    confirmations: Arc<ConfirmationTracker>,
    draft: UsageRecord,
    meter: Option<OpeningMeter>,
    evidence: StreamEvidenceSlot,
) -> Response {
    let capture = UsageCapture::for_request(
        draft,
        usage,
        adapter.id().to_string(),
        &mut req,
        unread_writes,
        problems,
    );
    crate::ingress::openai_responses::note_parse_drops_on_observation(&req);
    // Extract the canonical live session key BEFORE dispatch moves `req`
    // into the router; it rides into the render task for POST-response
    // calibration recording at natural end-of-stream.
    let session_key = req.routectl_internal.inbound_session_key.clone();
    // Build the stream-state seed from `req` BEFORE dispatch moves it:
    // the display input-token estimate (for a non-zero
    // `message_start.usage.input_tokens`; a metered turn replaces it with
    // its selected opening) and the resolved model (for the early-frame
    // model id). Adapters that need neither ignore it.
    let stream_ctx = StreamRequestContext {
        input_tokens_estimate: meter.as_ref().map_or_else(
            || routectl_router::estimate_meter_tokens(&req),
            OpeningMeter::raw_tokens,
        ),
        model: req.model.clone(),
        render: RenderContext::of(&req),
        early_opening: None,
    };
    // A metered turn lets the router copy each attempt's first-event usage
    // into the meter's slot, read once if the grace expires.
    opts.attempt_opening = meter.as_ref().map(|meter| meter.attempt_opening().clone());
    let turn = StreamTurn {
        session_key,
        ctx: stream_ctx,
        meter,
        evidence,
    };
    // Hold the dispatch UN-AWAITED. `stream_with_options` borrows `&self`
    // for the returned future's life, so an `Arc` clone is MOVED into the
    // async block to make the future `'static` -- required because the
    // grace-expiry branch moves it into the spawned warm render task. The
    // original `router` Arc stays available for the render task's
    // calibration recording.
    let router_for_dispatch = Arc::clone(&router);
    let fut: DispatchFut =
        Box::pin(async move { router_for_dispatch.stream_with_options(req, opts).await });
    stream_dispatch_gated(fut, adapter, capture, router, confirmations, turn).await
}

/// Grace-gated commit (option (b')): hold the dispatch future for a bounded
/// grace window (`STREAM_EARLY_FLUSH_GRACE`) via `tokio::select!`, then
/// branch WITHOUT ever awaiting the dispatch to completion up front.
///
/// FAST (dispatch resolves within grace):
/// - `Ok(stream)` spawns the render task on the resolved stream; no early
///   frame. `message_start` emits on the first chunk, carrying the winning
///   attempt's own first-event usage when that chunk has it, else the
///   opening a metered turn selected against the served lane (the
///   request-seeded estimate on an unmetered one).
/// - `Err(e)` returns a REAL HTTP error status via `map_error` -- NOT an
///   in-stream frame -- so the SDK's pre-stream 529/5xx retry still fires.
///
/// GRACE-EXPIRY (dispatch still pending) -- commit the SSE `Response` now
/// and hand the still-pending future to a WARM render task, which flushes
/// the dialect early frame as the first body byte BEFORE awaiting the
/// dispatch (`warm_render_task`). Grace never aborts or fails over; it only
/// decides WHEN to flush.
async fn stream_dispatch_gated<A: IngressAdapter + 'static>(
    mut fut: DispatchFut,
    adapter: A,
    mut capture: UsageCapture,
    router: Arc<routectl_router::Router>,
    confirmations: Arc<ConfirmationTracker>,
    mut turn: StreamTurn,
) -> Response {
    let envelope = adapter.error_envelope_shape();
    let egress_id = adapter.id().to_string();
    // A metered row reads "no opening" until an opening event is actually
    // enqueued, whichever way the stream then ends.
    stamp_opening(&mut capture, turn.meter.as_ref());

    // Inner channel carries our `SseEvent` type so the rendering loop is
    // straightforward to unit-test (drain a `mpsc::Receiver<SseEvent>` and
    // assert on event names + payload bytes). Conversion to
    // `axum::response::sse::Event` happens only on the production path in
    // `build_sse_response`.
    let (tx, rx) = tokio::sync::mpsc::channel::<SseEvent>(64);
    // Capture the current tracing span (carrying request_id from the
    // request_id middleware + ingress / router / provider span hierarchy)
    // and attach it to whichever render task is spawned, so any
    // tracing::error! from the task keeps its request_id correlation.
    let parent_span = tracing::Span::current();

    // `biased` polls the dispatch future FIRST: a dispatch that is already
    // ready takes the fast path deterministically; grace only matters when
    // the dispatch is genuinely still pending.
    let fast = tokio::select! {
        biased;
        dispatched = &mut fut => Some(dispatched),
        () = tokio::time::sleep(STREAM_EARLY_FLUSH_GRACE) => None,
    };

    match fast {
        Some(mut dispatched) => {
            let response_check = dispatched.meta.response_check.take();
            capture.observe_meta(
                &dispatched.meta,
                router.catalog_version(),
                router.overlay_revision(),
            );
            // The acknowledged field-verdict drain, as on the non-streaming walk (see
            // there for the rationale). Called BEFORE `capture` moves into the render
            // task, which is the only point on this path where it is still owned here.
            capture.acknowledge_field_confirmations(
                &router,
                &confirmations,
                &dispatched.meta,
                router.catalog_version(),
                router.overlay_revision(),
            );
            match dispatched.result {
                Ok(upstream) => {
                    turn.seed_served(&dispatched.meta, &router);
                    turn.evidence.hold(dispatched.meta.stream_evidence.take());
                    // `adapter` + `capture` move INTO the render task, which
                    // finalizes on every stream exit (see `drive_stream`).
                    tokio::spawn(
                        render_checked_stream_task(
                            upstream,
                            adapter,
                            capture,
                            tx,
                            router,
                            turn,
                            response_check,
                        )
                        .instrument(parent_span),
                    );
                    build_sse_response(rx, &egress_id)
                }
                Err(e) => {
                    // Stream never started AND grace has not elapsed: classify
                    // off the meta + error and return a REAL HTTP error status
                    // (preserves the SDK 529 retry). No SSE response is
                    // committed -- this is NOT an in-stream frame.
                    capture.observe_error(&e);
                    capture.finalize(outcome_for_dispatch_err(&dispatched.meta));
                    report_after(map_error(envelope, e), capture.take_report())
                }
            }
        }
        None => {
            // Grace expired with the dispatch still pending. The future is
            // not being polled here, so this one synchronous read sees
            // exactly the attempt in flight at the grace mark; reading it
            // inside the spawned task could see a later attempt.
            turn.ctx.early_opening = turn.meter.as_ref().and_then(OpeningMeter::grace_snapshot);
            // Commit the SSE response now; the warm task owns the
            // still-pending future and flushes the early frame before
            // awaiting it.
            tokio::spawn(
                warm_render_task(fut, adapter, capture, tx, router, confirmations, turn)
                    .instrument(parent_span),
            );
            build_sse_response(rx, &egress_id)
        }
    }
}

/// Wrap the render task's `SseEvent` channel into the axum SSE `Response`.
/// The conversion to `axum::response::sse::Event` is a one-liner `.map()`
/// on the `ReceiverStream`; `KeepAlive` emits the comment heartbeat that
/// keeps a warm-hold connection alive while the upstream prefill runs.
fn build_sse_response(rx: tokio::sync::mpsc::Receiver<SseEvent>, egress_id: &str) -> Response {
    let receiver_stream = ReceiverStream::new(rx)
        .take_while(|ev| std::future::ready(!ev.is_end_of_stream()))
        .map(|ev| Ok::<Event, std::convert::Infallible>(sse_to_axum(ev)));
    let resp = Sse::new(receiver_stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
        .into_response();
    // Dir 4 (streaming egress): capture the SSE response headers
    // (content-type: text/event-stream, keep-alive, ...) before returning.
    trace_egress_headers_of(egress_id, &resp);
    resp
}

/// Warm-hold render task (grace expired with the dispatch still pending).
///
/// A metered turn's early frame carries the first-event usage of the attempt
/// that was in flight at the grace mark, field for field, when that attempt
/// had sent one (`turn.ctx.early_opening`, read before this task spawned);
/// otherwise it selects its provisional opening against the route head (the
/// winner is not known yet). Either way the opening is provisional: an
/// opener arriving after the frame is not rendered, the shown attempt may
/// still fail over, and the terminal `message_delta` carries the serving
/// upstream's count.
///
/// For a dialect that OVERRIDES `early_frame` (Anthropic: emits
/// `message_start`), emit-then-dispatch is a hard invariant -- that frame
/// MUST flush as the FIRST body byte BEFORE awaiting the dispatch: the spike
/// proved a first body-stream poll that blocks on the dispatch never flushes
/// the response head, so the client headers wall is not defeated. A dialect
/// that keeps the default no-op `early_frame` (OpenAI) flushes nothing here;
/// it instead relies on axum's `KeepAlive` comment frame as its flush
/// trigger once the SSE response is polled.
///
/// After the (possibly empty) flush it awaits the SAME still-pending dispatch
/// future:
/// - `Ok(stream)`: drive it through the shared `drive_stream` loop. The
///   early Anthropic `message_start` already set `state.started`, so the
///   first content chunk dedups it (no duplicate `message_start`).
/// - `Err(e)`: the SSE head is already committed, so the HTTP status is
///   gone -- surface exactly ONE terminal in-stream error via
///   `render_error_eos`, tagged with the pre-content stage marker so the
///   ledger does not collapse it with a mid-stream cut.
///
/// `observe_meta` + the dispatch-error finalize live HERE (not in the
/// handler) because the future resolves inside this task. Two exits are
/// observed client hangups and finalize `client_disconnect` where they are
/// seen: a `tx.send` failure before the dispatch resolved (the client
/// vanished before we could flush the head), and a client disconnect
/// detected while awaiting the still-pending dispatch (the pre-content
/// window the content-commit boundary keeps open).
async fn warm_render_task<A: IngressAdapter>(
    mut fut: DispatchFut,
    adapter: A,
    mut capture: UsageCapture,
    tx: tokio::sync::mpsc::Sender<SseEvent>,
    router: Arc<routectl_router::Router>,
    confirmations: Arc<ConfirmationTracker>,
    mut turn: StreamTurn,
) {
    turn.seed_provisional(&router);
    let mut state: Box<dyn IngressStreamState> = adapter.new_stream_state(&turn.ctx);
    // Emit-then-dispatch invariant: flush the early frame FIRST, before the
    // dispatch await, so the response head actually flushes.
    let mut early_sent = Vec::new();
    for ev in adapter.early_frame(state.as_mut()) {
        let sent = ev.clone();
        if tx.send(ev).await.is_err() {
            // The client vanished before the head flushed.
            capture.finalize(Outcome::ClientDisconnect);
            return;
        }
        // The early frame flushed as the first body byte: the SSE head is
        // now client-visible, so the transport status the client received
        // is 200 regardless of how the pending dispatch resolves.
        capture.mark_stream_http_committed();
        early_sent.push(sent);
    }
    // Stamped now, so a client leaving while the dispatch is still pending
    // keeps the opening it was already sent.
    stamp_opening(&mut capture, turn.meter.as_ref());
    // Now await the SAME dispatch that outran the grace window, but race it
    // against a client disconnect. The dispatch stays pending through any
    // content-free leading chunks (role, metadata) until the first real
    // content chunk, so a provider that emits leading frames then hangs keeps
    // this future pending for the whole pre-content window. A client that
    // hangs up during that window must be detected HERE -- the `tx.closed()`
    // watch inside `drive_stream` is only reached AFTER the dispatch resolves.
    // On disconnect: drop the pending dispatch (releasing the upstream request
    // and any half-open probe slot the future holds) and finalize
    // `client_disconnect`. It is never an `upstream_error` from waiting out
    // the full first-content timeout, and never a breaker/probe debit (the
    // dispatch never resolves to an error).
    // Biased + `tx.closed()` first matches the `drive_stream` select so both
    // paths react to the same disconnect signal identically.
    let mut dispatched = tokio::select! {
        biased;
        () = tx.closed() => {
            tracing::debug!(
                target: "routectl_cli::handlers::ingress_handle",
                reason = "client_disconnected",
                "client disconnected before first content; cancelling pending dispatch"
            );
            capture.finalize(Outcome::ClientDisconnect);
            return;
        }
        dispatched = &mut fut => dispatched,
    };
    let response_check = dispatched.meta.response_check.take();
    capture.observe_meta(
        &dispatched.meta,
        router.catalog_version(),
        router.overlay_revision(),
    );
    // The acknowledged field-verdict drain, as on the non-streaming walk above (see
    // there for why it is synchronous and daemon-owned).
    capture.acknowledge_field_confirmations(
        &router,
        &confirmations,
        &dispatched.meta,
        router.catalog_version(),
        router.overlay_revision(),
    );
    match dispatched.result {
        Ok(upstream) => {
            if let Some(meter) = turn.meter.as_mut() {
                meter.bind_served(&dispatched.meta);
            }
            turn.evidence.hold(dispatched.meta.stream_evidence.take());
            stamp_opening(&mut capture, turn.meter.as_ref());
            let mut client = ClientSink::new(tx, response_check, adapter.id());
            // The early frame went out before the check existed; the
            // client's document starts with it.
            for ev in &early_sent {
                client.check.observe(ev);
            }
            adapter.declare_early_frame_edits(state.as_mut(), client.check.edits());
            drive_stream(upstream, adapter, capture, client, router, turn, state).await;
        }
        Err(e) => {
            // Pre-content dispatch failure AFTER the SSE head committed: the
            // HTTP status is gone, so surface exactly ONE terminal in-stream
            // error. Finalize the row from the dispatch's attempt count (a
            // refusal that dialed nothing is `gate_blocked`) with the
            // pre-content stage marker so the ledger keeps it distinct from a
            // mid-stream cut.
            capture.observe_error(&e);
            capture.mark_stream_stage(StreamStage::PreContentDispatch);
            capture.finalize(outcome_for_dispatch_err(&dispatched.meta));
            let safe_msg = sanitize_stream_error_for_client(&e);
            let class = crate::ingress::StreamErrorClass::from_error(&e);
            // The router names the reason when the failure's class allows a
            // fallback, and says nothing when the walk ends on it. Which one
            // happened is not known here, so a refused reply can get both.
            if e.reply_defect().is_some() {
                log_stream_failure(&e, &safe_msg, &class);
            }
            let last = adapter.render_error_eos(state.as_mut(), &safe_msg, &class);
            end_stream_then_report(tx, last, capture.take_report()).await;
        }
    }
}

/// Fast-path render task: build the initial stream state and drive the
/// resolved upstream through the shared `drive_stream` loop. Used when the
/// dispatch resolved WITHIN the early-flush grace window (no early frame --
/// the synthetic `message_start` emits on the first content chunk as
/// before). The warm-hold path (`warm_render_task`) shares `drive_stream`
/// but pre-flushes the early frame and owns the still-pending future.
/// `response_check` is the answering attempt's response check, when it has
/// one.
async fn render_checked_stream_task<A: IngressAdapter>(
    upstream: futures::stream::BoxStream<'static, routectl_core::Result<routectl_core::ChatChunk>>,
    adapter: A,
    capture: UsageCapture,
    tx: tokio::sync::mpsc::Sender<SseEvent>,
    router: Arc<routectl_router::Router>,
    turn: StreamTurn,
    response_check: Option<ResponseCheck>,
) {
    let state: Box<dyn IngressStreamState> = adapter.new_stream_state(&turn.ctx);
    let client = ClientSink::new(tx, response_check, adapter.id());
    drive_stream(upstream, adapter, capture, client, router, turn, state).await;
}

/// Drive the upstream chunk stream through the ingress adapter, emitting
/// one `SseEvent` per produced wire event. `state` is pre-built by the
/// caller so the warm-hold path can seed it with an already-emitted early
/// frame (dedup) before handing it here. Exit paths:
///
/// 1. Upstream finishes naturally -> emit `render_eos` events,
///    mark the egress summary `clean_close=true` so the Drop summary
///    reports the observed `finish_reason`.
/// 2. Upstream errors mid-stream -> emit `render_error_eos` events
///    (the dialect-specific terminal ERROR event), tag the row with the
///    `MidStream` stage marker, then return. The summary Drop synthesizes
///    `finish_reason="truncated"` via the inverse-flag pattern -- the
///    upstream stream WAS truncated even though we now signal it cleanly
///    to the client.
/// 3. Render failure (canonical chunk that the adapter cannot turn
///    into wire events) -> log + emit the terminal error event + return.
/// 4. Client disconnects (the channel closes or a send returns Err) ->
///    finalize the row as `client_disconnect` and return. The summary
///    reports truncated.
///
/// Extracted so the streaming-error path is unit-testable without spinning
/// up the axum layer: a test can build a synthesized
/// `BoxStream<Result<ChatChunk>>` (e.g. one Ok chunk followed by one Err)
/// and drain the resulting `mpsc::Receiver<SseEvent>` to assert on the wire
/// shape of the terminal error event.
async fn drive_stream<A: IngressAdapter>(
    mut upstream: futures::stream::BoxStream<
        'static,
        routectl_core::Result<routectl_core::ChatChunk>,
    >,
    adapter: A,
    mut capture: UsageCapture,
    client: ClientSink,
    router: Arc<routectl_router::Router>,
    turn: StreamTurn,
    mut state: Box<dyn IngressStreamState>,
) {
    if adapter.holds_one_answer() {
        upstream = only_shown_choice(upstream);
    }
    let ClientSink {
        tx,
        check: mut client_check,
    } = client;
    let StreamTurn {
        session_key,
        mut meter,
        evidence,
        ..
    } = turn;
    // Response evidence settles only at the natural, fully delivered end
    // below; every earlier exit drops it unread and counts the exit.
    let mut evidence = evidence.into_pending();
    // The capture guard is the RAII summary + usage row for this
    // stream. It fires on EVERY exit path (clean close, render error,
    // upstream mid-stream error, client disconnect, runtime task
    // cancellation). Truncation / outcome detection uses an inverse-flag
    // pattern: the natural EOS path calls `finalize(Outcome::Ok)`; a
    // mid-stream upstream error or render failure calls
    // `finalize(Outcome::UpstreamError)`; a client disconnect (the
    // `tx.closed()` arm or a failed send) calls
    // `finalize(Outcome::ClientDisconnect)` after the client compare. Only
    // a task cancellation leaves the guard un-finalized, and Drop stamps
    // `cancelled`. So exactly one row lands per stream.
    let mut opening_stamped = false;
    loop {
        let item = tokio::select! {
            biased;
            () = tx.closed() => {
                tracing::debug!(
                    target: "routectl_cli::handlers::ingress_handle",
                    reason = "client_disconnected",
                    "client disconnected mid-stream; cancelling upstream"
                );
                client_check.finish(StreamExit::Disconnect);
                evidence.end(StreamExit::Disconnect);
                capture.finalize(Outcome::ClientDisconnect);
                return;
            }
            item = upstream.next() => item,
        };
        let Some(item) = item else { break };
        match item {
            Ok(chunk) => {
                // First chunk == the first byte the client can receive:
                // mark TTFB and lift the quota/usage carried on the
                // stream head BEFORE rendering.
                capture.mark_first_byte();
                capture.observe_chunk(&chunk);
                let candidate = meter.as_mut().map(|meter| {
                    meter.observe_opening_chunk(&chunk);
                    OpeningMeter::terminal_candidate(&chunk)
                });
                match adapter.render_chunk_declared(chunk, state.as_mut(), client_check.edits()) {
                    Ok(events) => {
                        if let (Some(meter), Some(candidate)) = (meter.as_mut(), candidate)
                            && meter.accept_rendered(candidate, &events)
                        {
                            // Before any send can fail, so an error or a
                            // disconnect after this chunk keeps its terminal.
                            stamp_opening(&mut capture, Some(meter));
                        }
                        for ev in events {
                            client_check.observe(&ev);
                            if tx.send(ev).await.is_err() {
                                client_check.finish(StreamExit::Disconnect);
                                evidence.end(StreamExit::Disconnect);
                                capture.finalize(Outcome::ClientDisconnect);
                                return;
                            }
                            // First successful body send: the SSE head is
                            // client-visible, so the client's transport
                            // status is 200. Idempotent -- a later mid-
                            // stream upstream fault will not overwrite it.
                            capture.mark_stream_http_committed();
                            // The first enqueued event is the opening: from
                            // here on the row has one.
                            if !opening_stamped {
                                stamp_opening(&mut capture, meter.as_ref());
                                opening_stamped = true;
                            }
                        }
                    }
                    Err(e) => {
                        // Render failure on a canonical chunk (rare;
                        // the adapter could not turn it into wire
                        // events). Emit the dialect-specific terminal
                        // error event so the client sees a clean
                        // FAILURE rather than a truncated stream and
                        // does not retry. Finalize the usage row as
                        // `upstream_error` (with the render failure
                        // observed for the row detail) so the row is
                        // visible to `routectl usage` as a non-ok
                        // outcome instead of being mislabeled as a
                        // bare client disconnect. If the client already
                        // disconnected, the row is already finalized.
                        tracing::error!(error = ?e, "ingress chunk render failed");
                        let render_err = routectl_core::Error::streaming(e.to_string());
                        let safe_msg = sanitize_stream_error_for_client(&render_err);
                        let class = crate::ingress::StreamErrorClass::from_error(&render_err);
                        client_check.finish(StreamExit::RenderFailure);
                        capture.observe_render_failure(&render_err);
                        capture.mark_stream_stage(StreamStage::Render);
                        capture.finalize(Outcome::UpstreamError);
                        evidence.end(StreamExit::RenderFailure);
                        let last = adapter.render_error_eos(state.as_mut(), &safe_msg, &class);
                        end_stream_then_report(tx, last, capture.take_report()).await;
                        return;
                    }
                }
            }
            Err(e) => {
                // Path 2: upstream stream errored mid-stream. Emit the
                // dialect-specific terminal ERROR event (see the
                // function-level rustdoc above for the SUCCESS-vs-ERROR
                // EOS distinction and the rationale). A mid-stream error
                // is a definite upstream fault, so finalize the row as
                // `upstream_error` regardless of whether the terminal
                // event reaches the client.
                let safe_msg = sanitize_stream_error_for_client(&e);
                let class = crate::ingress::StreamErrorClass::from_error(&e);
                log_stream_failure(&e, &safe_msg, &class);
                client_check.finish(StreamExit::UpstreamError);
                capture.observe_mid_stream_error(&e);
                capture.mark_stream_stage(StreamStage::MidStream);
                capture.finalize(Outcome::UpstreamError);
                evidence.end(StreamExit::UpstreamError);
                // A client that leaves before the terminal error event
                // changes nothing: the row is already finalized.
                let last = adapter.render_error_eos(state.as_mut(), &safe_msg, &class);
                end_stream_then_report(tx, last, capture.take_report()).await;
                return;
            }
        }
    }
    for ev in adapter.render_eos_declared(state.as_mut(), client_check.edits()) {
        client_check.observe(&ev);
        if tx.send(ev).await.is_err() {
            client_check.finish(StreamExit::Disconnect);
            evidence.end(StreamExit::Disconnect);
            capture.finalize(Outcome::ClientDisconnect);
            return;
        }
        // Covers an EOS-only stream (no content chunk ever sent): the
        // terminal frame is the first client-visible byte, so the head
        // commits here. Idempotent for the common has-content case.
        capture.mark_stream_http_committed();
    }
    // Natural EOS reached. Compare the delivered stream first, so the row
    // counts what that compare found. Then record the live calibration
    // sample BEFORE finalizing -- best-effort, never affects the bytes
    // already sent. Then finalize the row as a clean completion; the egress
    // trace-summary fires from inside `finalize`.
    client_check.finish(StreamExit::Ended);
    let samples = router.live_samples();
    capture.record_calibration_sample(&samples, session_key.as_deref());
    // Only this natural, fully delivered end may anchor the next turn;
    // every earlier return drops the pending turn unpublished.
    stamp_opening(&mut capture, meter.as_ref());
    if let Some(meter) = meter {
        meter.settle_completed();
    }
    capture.finalize(Outcome::Ok);
    evidence.settle(&capture);
    end_stream_then_report(tx, Vec::new(), capture.take_report()).await;
}

/// WARN that a stream whose head is sent ends in `e`: how it failed, what was
/// wrong with a chunk routectl refused, and the client's message and class.
/// With `ROUTECTL_LOG_REDACT_PROMPTS` on, the provider's words in that message
/// show as their length.
/// Never `e` itself, whose rendering can hold the raw upstream body; that is
/// at DEBUG on the egress side.
pub(super) fn log_stream_failure(
    e: &Error,
    safe_msg: &str,
    class: &crate::ingress::StreamErrorClass,
) {
    let hidden = (routectl_core::redact_prompts_enabled() && matches!(e, Error::Upstream { .. }))
        .then(|| {
            let words = upstream_error_detail(e.parsed_body(), e.client_detail());
            stream_error_message(e, words.map(|w| routectl_core::sanitize_detail_for_log(&w)))
        });
    let safe_msg = hidden.as_deref().unwrap_or(safe_msg);
    tracing::warn!(
        kind = e.stream_failure_kind().as_str(),
        reason = e.reply_defect().map(tracing::field::display),
        detail = %safe_msg,
        class = ?class,
        "upstream stream error -- emitting terminal error event"
    );
}

/// Longest the report of a listed stream waits for the client to take the end
/// of it. Until then the report holds the client's body.
const REPORT_WAIT_LIMIT: Duration = Duration::from_secs(30);

/// Send the `last` events of a stream whose row is written, and end it. For a
/// request that is listed, wait until the connection has let go of the stream:
/// it does so in the same step that writes the end, so the report, which
/// outlines the body on this task, cannot hold that end back.
///
/// Past [`REPORT_WAIT_LIMIT`] the report goes first. The stream is not cut by
/// that: `last` is still sent, and dropping `tx` without the end marker ends
/// the stream behind the events the client has yet to read.
async fn end_stream_then_report(
    tx: tokio::sync::mpsc::Sender<SseEvent>,
    last: Vec<SseEvent>,
    report: Option<Box<ProblemReport>>,
) {
    let mut report = report;
    let limit = tokio::time::sleep(REPORT_WAIT_LIMIT);
    tokio::pin!(limit);
    // An error means the client left, so there is nothing to wait for.
    let sending = async {
        for ev in last {
            tx.send(ev).await?;
        }
        Ok::<(), tokio::sync::mpsc::error::SendError<SseEvent>>(())
    };
    tokio::pin!(sending);
    let sent = tokio::select! {
        biased;
        sent = &mut sending => sent,
        () = &mut limit, if report.is_some() => {
            drop(report.take());
            sending.await
        }
    };
    if sent.is_err() || report.is_none() {
        return;
    }
    let taken = async {
        if tx.send(SseEvent::end_of_stream()).await.is_ok() {
            tx.closed().await;
        }
    };
    tokio::select! {
        biased;
        () = taken => {}
        () = &mut limit => {}
    }
    drop(report);
}

/// Merge a metered stream's opening diagnostics into its usage row; a no-op
/// for a dialect with no opening meter.
fn stamp_opening(capture: &mut UsageCapture, meter: Option<&OpeningMeter>) {
    if let Some(meter) = meter {
        capture.stamp_opening_diagnostics(&meter.diagnostics());
    }
}

/// Map a routectl `Error` to a short, client-safe summary suitable
/// for inclusion in the streaming-error wire payload. STRIPPED of
/// provider names, the raw upstream response body, and any other
/// internal tells so the wire bytes never leak secrets-store
/// identifiers, deploy hostnames, tokens, or attacker-controlled
/// upstream content.
///
/// The raw `body` from `Error::Upstream` is never forwarded verbatim:
/// it can carry attacker-controlled bytes that leak per-tenant
/// existence info or upstream-side rate limit hints. What IS surfaced
/// is the upstream's own top-level `error.message` (or `error.type`),
/// PARSED and length-bounded through the same `upstream_error_detail`
/// extractor the non-streaming path uses -- the exact client-safe
/// string `map_error` already returns, never a sibling key or the raw
/// dump, or the message of a flat rejection the lane recognized. Falls back
/// to a status-only summary when the error carries neither. Operators
/// reading routectl logs still see the sanitized detail and error class on the same path's ERROR line; the
/// full raw upstream body is available at DEBUG via
/// `debug_upstream_error_body` on the egress side.
///
/// Used only on the streaming-error path (`render_error_eos`). The
/// non-streaming path goes through `map_error`, which carries
/// caller-actionable validation detail and is appropriate to surface.
fn sanitize_stream_error_for_client(e: &Error) -> String {
    let words = upstream_error_detail(e.parsed_body(), e.client_detail());
    stream_error_message(e, words)
}

/// The message of the error `e` a stream ends in, with `words` for what the
/// provider said.
fn stream_error_message(e: &Error, words: Option<String>) -> String {
    let message = match e {
        Error::Upstream { status, .. } => match words {
            Some(detail) => format!("upstream stream error (HTTP {status}): {detail}"),
            None => format!("upstream stream error (HTTP {status})"),
        },
        Error::LocalRefusal { detail, .. } => {
            local_refusal_message(detail, "upstream stream error")
        }
        Error::CapabilityUnsupportedEverywhere { capability, .. } => {
            capability_unsupported_message(capability)
        }
        Error::Credential {
            reason,
            parked_until_ms,
            ..
        } => super::credential_message::credential_error_message_now(*reason, *parked_until_ms),
        Error::LocallyUnavailable {
            reason,
            retry_after,
            ..
        } => super::local_unavailable::locally_unavailable_message(
            *reason,
            retry_after.map(super::local_unavailable::retry_after_secs),
        ),
        _ => "upstream stream error".to_string(),
    };
    let message = super::reason_detail::with_reason_suffix(message, e.upstream_reason());
    super::credential_message::with_doctor_hint(message, e)
}

/// The `error.type` a local refusal carries on both envelopes: the one the
/// upstream would answer a body it cannot accept with.
pub(crate) const LOCAL_REFUSAL_TYPE: &str = "invalid_request_error";

/// The client message for a local refusal. Shaped exactly as the message an
/// upstream 400 carrying the same refusal renders, so a client parsing either
/// reads one sentence; `prefix` is that path's upstream-error lead-in.
fn local_refusal_message(detail: &str, prefix: &str) -> String {
    let detail = bound_upstream_detail(&format!(
        "routectl refused the request before egress: {detail}"
    ));
    format!("{prefix} (HTTP 400): {detail}")
}

/// The client message for a capability every lane refuses. Names the
/// capability key only: the lanes are routing topology and stay in logs and
/// the usage row.
fn capability_unsupported_message(capability: &str) -> String {
    format!(
        "no provider configured for this route supports the requested capability `{}`",
        routectl_core::sanitize_for_log(capability)
    )
}

fn sse_to_axum(ev: SseEvent) -> Event {
    let mut e = Event::default().data(ev.data);
    if let Some(name) = ev.event {
        e = e.event(name);
    }
    e
}

/// True only when an axum-side header trace should be BUILT here: the
/// operator opted in via ROUTECTL_TRACE_HEADERS. Cheap env-toggle check
/// that skips the `headers_to_json` allocation on the default path.
///
/// The TRACE-LEVEL gate is intentionally NOT checked here:
/// `event_enabled!` resolves against THIS module's target
/// (`routectl_cli::*`, which runs at `info` under the usual filter), so
/// a level check here would always be false and suppress every header
/// trace. The core `trace_*_headers` emitters re-check TRACE against the
/// `routectl_core::log_safe` target where it is actually enabled. Kept
/// CLI-side so routectl-core stays decoupled from the axum / http
/// `HeaderMap` type.
fn header_trace_enabled_here() -> bool {
    routectl_core::header_trace_enabled()
}

/// Trace dir-1 ingress request headers (client -> routectl) from the
/// inbound axum `HeaderMap`. No-op, and no allocation, unless header
/// tracing is on. Single call site covers both dialects and the
/// stream + non-stream paths.
fn trace_ingress_headers_of(ingress_id: &str, headers: &HeaderMap) {
    if !header_trace_enabled_here() {
        return;
    }
    routectl_core::trace_ingress_headers(
        ingress_id,
        &routectl_core::headers_to_json(headers.iter().map(|(k, v)| (k.as_str(), v.as_bytes()))),
    );
}

/// Trace dir-4 egress response headers (routectl -> client) from a
/// built `Response`. No-op, and no allocation, unless header tracing
/// is on. Shared by the non-streaming and streaming egress paths so
/// both emit an `egress response headers` line alongside the `egress
/// response body` trace.
fn trace_egress_headers_of(ingress_id: &str, resp: &Response) {
    if !header_trace_enabled_here() {
        return;
    }
    routectl_core::trace_egress_headers(
        ingress_id,
        &routectl_core::headers_to_json(
            resp.headers()
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_bytes())),
        ),
    );
}

pub(crate) fn map_error(shape: ErrorEnvelopeShape, e: Error) -> Response {
    let (status, type_str) = error_status_and_type(&e);
    // For server-internal classes (config / auth resolution), the
    // detailed Display message can leak diagnostic info to remote
    // clients -- AWS SDK error strings, env var names, file paths,
    // profile names. Log the full error server-side at ERROR level
    // (operators have logs) and return an opaque message in the
    // HTTP body. Other classes (Upstream, Validation, ...) carry
    // user-actionable detail and stay verbose.
    let public_message: String = match &e {
        Error::Auth(_) | Error::StoredLogin(_) => {
            tracing::error!(error = %e, "auth error suppressed in HTTP response");
            "auth error: server-side credential resolution failed".to_string()
        }
        // A local decision, not the client's own key: the fixed message carries
        // only the reason token and the remaining park. Logged at WARN, not
        // ERROR: while every account is parked, each request lands here, and
        // the park itself already logged its one WARN per credential account.
        Error::Credential {
            reason,
            parked_until_ms,
            ..
        } => {
            tracing::warn!(
                error = %e,
                reason = reason.as_str(),
                parked_until_ms = ?parked_until_ms,
                "credential error suppressed in HTTP response"
            );
            super::credential_message::credential_error_message_now(*reason, *parked_until_ms)
        }
        Error::Config(_) => {
            tracing::error!(error = %e, "config error suppressed in HTTP response");
            "internal configuration error".to_string()
        }
        Error::Internal(_) => {
            tracing::error!(error = %e, "internal error suppressed in HTTP response");
            "internal error".to_string()
        }
        // The `Error::Upstream` Display string embeds the internal
        // provider config section name (routing topology) and the raw
        // upstream body (now the full `{error:...}` envelope for
        // structured errors, which can also carry per-tenant rate-limit
        // detail and upstream-side metadata). Log only safe structured
        // fields server-side -- never the raw body via Display/Debug; the
        // full body remains available at DEBUG via
        // `debug_upstream_error_body` on the egress side. Return only the
        // HTTP status plus the upstream's own top-level `error.message` /
        // `error.type` when the body parsed as JSON -- mirroring the
        // streaming path's discipline.
        Error::Upstream {
            status,
            provider,
            upstream_type,
            ..
        } => {
            tracing::warn!(
                provider = %routectl_core::sanitize_for_log(provider),
                status = *status,
                upstream_type = ?upstream_type.as_deref().map(routectl_core::upstream_label_for_log),
                // Only text routectl wrote: a token count and a request with
                // fallback off log no other line naming the address.
                error = e
                    .unreachable_detail()
                    .map(|text| tracing::field::display(routectl_core::scrub_upstream_text(text))),
                reason = e.reply_defect().map(tracing::field::display),
                "upstream error sanitized in HTTP response"
            );
            sanitize_upstream_for_client(*status, e.parsed_body(), e.client_detail())
        }
        // Normalization failures embed the internal provider config id
        // and raw serialization/translation detail in their Display
        // string. Log the full detail server-side (operators have logs)
        // and return an opaque, status-appropriate message to the client.
        Error::NormalizeRequest(provider, detail, _) => {
            let safe_detail = routectl_core::sanitize_detail_for_log(detail);
            tracing::error!(
                provider = %routectl_core::sanitize_for_log(provider),
                detail = %safe_detail,
                "request normalization failed; suppressed in HTTP response"
            );
            "request could not be prepared for the upstream".to_string()
        }
        Error::NormalizeResponse(provider, fault) => {
            // A defect holds no value of the reply, so prompt redaction
            // leaves it readable.
            let safe_detail = fault.defect().map_or_else(
                || routectl_core::sanitize_detail_for_log(fault),
                ToString::to_string,
            );
            tracing::error!(
                provider = %routectl_core::sanitize_for_log(provider),
                detail = %safe_detail,
                "response normalization failed; suppressed in HTTP response"
            );
            "upstream response could not be processed".to_string()
        }
        // A missing optional provider capability, not a failure. Both
        // members can carry caller bytes: the router raises this variant
        // with the requested alias in the first position and a
        // feature-list-derived detail in the second, so both sanitize.
        // Log at WARN and return an opaque message.
        Error::NotImplemented(provider, detail) => {
            let provider_safe = routectl_core::sanitize_detail_for_log(provider);
            let safe_detail = routectl_core::sanitize_detail_for_log(detail);
            tracing::warn!(
                provider = %provider_safe,
                detail = %safe_detail,
                "capability not implemented; suppressed in HTTP response"
            );
            "requested capability is not implemented".to_string()
        }
        // The Display string names an internal provider config id
        // (routing topology) -- unlike UnknownAlias, whose id echoes
        // caller input. Log the id server-side and return an opaque
        // class message so the client learns nothing about the
        // configured provider set.
        Error::UnknownProvider(provider) => {
            let provider_safe = routectl_core::sanitize_detail_for_log(provider);
            tracing::error!(
                provider = %provider_safe,
                "unknown provider suppressed in HTTP response"
            );
            "requested target is not configured".to_string()
        }
        // A bare std::io::Error Display can embed filesystem paths.
        Error::Io(io_err) => {
            let safe_detail = routectl_core::sanitize_detail_for_log(&io_err.to_string());
            tracing::error!(
                detail = %safe_detail,
                "I/O error suppressed in HTTP response"
            );
            "internal I/O error".to_string()
        }
        // A serde_json::Error Display can embed request payload fragments
        // and structural detail.
        Error::Json(json_err) => {
            let safe_detail = routectl_core::sanitize_detail_for_log(&json_err.to_string());
            tracing::error!(
                detail = %safe_detail,
                "JSON error suppressed in HTTP response"
            );
            "invalid JSON in request body".to_string()
        }
        // The Display string names the internal provider id, so the client
        // reads the refusal without it. `detail` names a shape only.
        Error::LocalRefusal {
            provider, detail, ..
        } => {
            tracing::warn!(
                provider = %routectl_core::sanitize_for_log(provider),
                detail = %routectl_core::sanitize_detail_for_log(detail),
                "local refusal before egress sanitized in HTTP response"
            );
            local_refusal_message(detail, "upstream error")
        }
        // The lanes name configured providers (routing topology), so only
        // the capability key reaches the client. The router already logged
        // this refusal at WARN with its lanes, so nothing is logged here.
        Error::CapabilityUnsupportedEverywhere { capability, .. } => {
            capability_unsupported_message(capability)
        }
        // A local routing decision: the fixed message carries only the reason
        // token and the advertised wait. DEBUG: while every target stays
        // ineligible each request lands here, and the seat's own state change
        // already logged once at WARN or INFO.
        Error::LocallyUnavailable {
            reason,
            retry_after,
            ..
        } => {
            let wait_secs = retry_after.map(super::local_unavailable::retry_after_secs);
            tracing::debug!(
                reason = reason.as_str(),
                retry_after_secs = ?wait_secs,
                "no eligible target; refused before dispatch"
            );
            super::local_unavailable::locally_unavailable_message(*reason, wait_secs)
        }
        // Caller-actionable classes: their Display string carries only
        // caller-derived input, so the verbose message stays. Kept as
        // explicit arms (no wildcard) so a new core Error variant fails
        // to compile here and forces a client-exposure decision.
        Error::UnknownAlias(_) | Error::ModelNotLoaded(_) | Error::Validation(..) => e.to_string(),
        // A stream framing failure quotes upstream bytes (a serde error
        // over an SSE frame, an in-stream error message).
        Error::Streaming(_) => {
            // A walk that may not fall back ends without a line of the
            // router's, so the reason is named here.
            if let Some(defect) = e.reply_defect() {
                tracing::warn!(
                    kind = e.stream_failure_kind().as_str(),
                    reason = %defect,
                    "upstream error sanitized in HTTP response"
                );
            }
            client_upstream_detail(&e.to_string())
        }
    };
    // Lift the upstream classifier so an SDK that branches on
    // `error.type` / `error.code` keeps the upstream signal instead of
    // a generic collapse. Only `Error::Upstream` carries these; every
    // other variant uses the static `type_str` mapping unchanged. The
    // parsed `retry_after` reset hint (populated only on a rate-limit /
    // overload upstream response) rides through to a client-facing
    // `Retry-After` header so an SDK's own backoff keeps the hint. The
    // upstream authors the type, code and correlation id, so each one failing
    // `is_client_safe_token` is dropped and the status-mapped class stands.
    let (upstream_type, upstream_code, retry_after, upstream_request_id) = match &e {
        Error::Upstream {
            upstream_type,
            upstream_code,
            retry_after,
            extras,
            ..
        } => (
            upstream_type.as_deref().filter(|t| is_client_safe_token(t)),
            upstream_code.as_deref().filter(|c| is_client_safe_token(c)),
            *retry_after,
            extras.request_id().filter(|id| is_client_safe_token(id)),
        ),
        Error::LocalRefusal { .. } | Error::CapabilityUnsupportedEverywhere { .. } => {
            (Some(LOCAL_REFUSAL_TYPE), None, None, None)
        }
        Error::LocallyUnavailable { retry_after, .. } => (
            None,
            None,
            retry_after
                .map(super::local_unavailable::retry_after_secs)
                .map(Duration::from_secs),
            None,
        ),
        _ => (None, None, None, None),
    };
    // Surface the upstream's own `error.param` (the offending request
    // parameter name an OpenAI-dialect 400 carries) so a strict client
    // reads the same field the upstream authored. Only `Error::Upstream`
    // can carry one; every other class leaves it absent so the envelope
    // emits `param: null`.
    let upstream_param = upstream_error_param(e.parsed_body());
    let public_message =
        super::reason_detail::with_reason_suffix(public_message, e.upstream_reason());
    let public_message = super::credential_message::with_doctor_hint(public_message, &e);
    error_response(
        shape,
        status,
        type_str,
        &public_message,
        type_str,
        upstream_type,
        upstream_code,
        retry_after,
        upstream_request_id,
        upstream_param.as_deref(),
    )
}

/// Build a client-safe message for an `Error::Upstream`. STRIPS the
/// internal provider config section name and the raw upstream response
/// body. When the body parsed as JSON with a top-level `error.message`
/// (or, failing that, `error.type`), or the lane recognized a flat rejection
/// (`client_detail`), surface that short upstream-authored text alongside the
/// HTTP status; otherwise surface the status alone.
///
/// Counterpart to `sanitize_stream_error_for_client` on the streaming
/// path: both refuse to forward the provider name or the raw body. The
/// non-streaming path can afford the upstream's own top-level
/// `error.message` because the egress already parsed it from the wire,
/// but never a sibling key or the raw dump.
fn sanitize_upstream_for_client(
    status: u16,
    parsed: Option<&ParsedErrorBody>,
    client_detail: Option<&str>,
) -> String {
    if let Some(detail) = upstream_error_detail(parsed, client_detail) {
        format!("upstream error (HTTP {status}): {detail}")
    } else {
        format!("upstream error (HTTP {status})")
    }
}

/// Read the upstream's own top-level `error.message` (preferred) or
/// `error.type` from the error's carried body parse, else the raw
/// `client_detail` the lane recognized ([`Error::client_detail`]). With no
/// `client_detail`, returns `None` when there is no parse (non-JSON,
/// unparseable, or over
/// [`routectl_core::MAX_ERROR_BODY_BYTES`] -- an over-cap body is never
/// parsed, so nothing in it reaches the client) or the parse has no
/// top-level `error` object carrying one of those string fields, so the
/// caller falls back to a status-only message rather than leaking sibling
/// keys or the raw body.
///
/// The extracted detail passes [`client_upstream_detail`] before it reaches
/// the client: scrubbed, control-char filtered and length-bounded
/// ([`MAX_UPSTREAM_DETAIL_CHARS`]), since a non-AWS nested
/// `{"error":{"message":...}}` envelope (a reverse proxy or custom endpoint)
/// could otherwise reflect credential-shaped or oversized text verbatim.
fn upstream_error_detail(
    parsed: Option<&ParsedErrorBody>,
    client_detail: Option<&str>,
) -> Option<String> {
    let nested = parsed.and_then(|p| p.error_message().or_else(|| p.error_type()));
    Some(client_upstream_detail(nested.or(client_detail)?))
}

/// Read the upstream's own top-level `error.param` from the error's
/// carried body parse -- the offending request parameter name an
/// OpenAI-dialect 400 carries (e.g. `"temperature"`). Returns `None` with
/// no parse (as [`upstream_error_detail`]), a missing/`null` `param`, or a
/// non-string value, so the OpenAI
/// envelope emits `param: null` unless the upstream genuinely named one.
///
/// Passes the same [`client_upstream_detail`] the message extractor uses:
/// a real `param` is a short field name, but a proxied or abusive envelope
/// could otherwise reflect credential-shaped or oversized text verbatim.
fn upstream_error_param(parsed: Option<&ParsedErrorBody>) -> Option<String> {
    Some(client_upstream_detail(parsed?.error_param()?))
}

/// The one rendering of upstream-authored text for a client envelope: the
/// credential and principal scrub, then the control-char filter, then the
/// length bound.
fn client_upstream_detail(detail: &str) -> String {
    let scrubbed = routectl_core::scrub_upstream_text(detail);
    // Uncapped here: a cap at this step would cut without the marker the
    // bound below appends.
    let filtered = routectl_core::sanitize_for_log_with_cap(&scrubbed, usize::MAX);
    bound_upstream_detail(&filtered)
}

/// Upper bound on the upstream-authored detail surfaced verbatim in a
/// client-facing message. A legitimate upstream `error.message` /
/// `error.type` is far shorter; this only bounds an abusive or proxied
/// envelope so a nested non-AWS shape can never reflect a large body to the
/// caller.
const MAX_UPSTREAM_DETAIL_CHARS: usize = routectl_core::MAX_LOG_BODY_EXCERPT;

/// Truncate an upstream-authored detail to [`MAX_UPSTREAM_DETAIL_CHARS`]
/// chars, appending a `... [truncated]` marker when it ran longer. Char-based
/// truncation keeps the output valid UTF-8; the marker is a fixed short
/// suffix so the client message stays bounded regardless of input size.
fn bound_upstream_detail(detail: &str) -> String {
    if detail.chars().count() <= MAX_UPSTREAM_DETAIL_CHARS {
        return detail.to_string();
    }
    let mut bounded = detail
        .chars()
        .take(MAX_UPSTREAM_DETAIL_CHARS)
        .collect::<String>();
    bounded.push_str("... [truncated]");
    bounded
}

pub(crate) fn error_status_and_type(e: &Error) -> (StatusCode, &'static str) {
    match e {
        Error::UnknownAlias(_) | Error::ModelNotLoaded(_) | Error::UnknownProvider(_) => {
            (StatusCode::NOT_FOUND, "unknown_alias")
        }
        Error::Upstream { status, .. } => {
            let s = *status;
            let code = if (400..500).contains(&s) {
                StatusCode::from_u16(s).unwrap_or(StatusCode::BAD_REQUEST)
            } else {
                StatusCode::from_u16(s).unwrap_or(StatusCode::BAD_GATEWAY)
            };
            (code, "upstream_error")
        }
        Error::NormalizeRequest(..) => (StatusCode::BAD_REQUEST, "bad_request"),
        Error::NormalizeResponse(_, _) => (StatusCode::BAD_GATEWAY, "bad_gateway"),
        Error::Validation(..) => (StatusCode::BAD_REQUEST, "validation_error"),
        Error::LocalRefusal { .. } | Error::CapabilityUnsupportedEverywhere { .. } => {
            (StatusCode::BAD_REQUEST, "bad_request")
        }
        Error::Auth(_) | Error::StoredLogin(_) | Error::Credential { .. } => {
            (StatusCode::SERVICE_UNAVAILABLE, "auth_error")
        }
        Error::LocallyUnavailable { reason, .. } => {
            (StatusCode::SERVICE_UNAVAILABLE, reason.as_str())
        }
        Error::Streaming(_) => (StatusCode::BAD_GATEWAY, "streaming_error"),
        Error::Config(_) => (StatusCode::INTERNAL_SERVER_ERROR, "config_error"),
        Error::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
        Error::NotImplemented(_, _) => (StatusCode::NOT_IMPLEMENTED, "not_implemented"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
    }
}

/// Build a dialect-correct error envelope.
///
/// `err_type` / `code` are the routectl-internal static classifiers
/// from `error_status_and_type`. `upstream_type` / `upstream_code`, when
/// present, carry the upstream's own `error.type` / `error.code`
/// (populated only for `Error::Upstream`) so an SDK that branches on the
/// classifier keeps the upstream signal:
///
/// - OpenAI envelope: `error.type` becomes the upstream type (falling
///   back to `err_type`); `error.code` becomes the upstream code,
///   falling back to the upstream type, then to `code`.
/// - Anthropic envelope: a captured upstream type that is already a
///   valid Anthropic-vocabulary member passes through verbatim;
///   otherwise the status-derived guess in `anthropic_error_type` wins.
///
/// `retry_after`, when present, is echoed onto the client response as an
/// RFC 7231 `Retry-After` header (integer seconds) so a client SDK
/// running its own 429 backoff keeps the upstream reset hint. A
/// sub-second hint (e.g. from a `retry-after-ms` upstream header) rounds
/// UP to at least 1s, since the header is second-granular, and a hint past
/// one hour is capped at 3600. Only
/// `Error::Upstream` on a rate-limit / overload path and
/// `Error::LocallyUnavailable` with a known recovery carry this value;
/// every other caller passes `None`.
///
/// `upstream_request_id`, when present, is echoed onto the client response
/// as an `x-upstream-request-id` header so a caller can quote the upstream
/// provider's own correlation id to vendor support. Only `Error::Upstream`
/// built from an upstream HTTP response carries it; every other caller
/// passes `None`.
///
/// `upstream_param`, when present, is the upstream's own OpenAI-dialect
/// `error.param` (the offending request parameter name). It populates the
/// OpenAI envelope's `param` field so a strict client reads the value the
/// upstream authored; `None` emits `param: null`. The Anthropic envelope
/// has no `param` field and ignores it. Only `Error::Upstream` can carry
/// one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn error_response(
    shape: ErrorEnvelopeShape,
    status: StatusCode,
    err_type: &str,
    message: &str,
    code: &str,
    upstream_type: Option<&str>,
    upstream_code: Option<&str>,
    retry_after: Option<Duration>,
    upstream_request_id: Option<&str>,
    upstream_param: Option<&str>,
) -> Response {
    let body: Value = match shape {
        ErrorEnvelopeShape::OpenAi => {
            // Prefer the upstream classifier; fall back to the generic
            // routectl tags when the upstream sent none.
            let out_type = upstream_type.unwrap_or(err_type);
            let out_code = upstream_code.or(upstream_type).unwrap_or(code);
            // Real OpenAI and litellm always emit the nullable `param`
            // key. routectl forwards the upstream's own `param` when a
            // proxied upstream error named the offending request
            // parameter, and `null` otherwise; the key always exists so a
            // strict client deserializing against the OpenAI error schema
            // does not trip on a missing field.
            let out_param = upstream_param.map_or(Value::Null, |p| Value::String(p.to_string()));
            json!({
                "error": {
                    "message": message,
                    "type": out_type,
                    "param": out_param,
                    "code": out_code,
                }
            })
        }
        ErrorEnvelopeShape::Anthropic => json!({
            "type": "error",
            "error": {
                "type": anthropic_error_type(err_type, status, upstream_type),
                "message": message,
            }
        }),
    };
    let mut response = (status, Json(body)).into_response();
    // Skip a zero hint: `Retry-After: 0` tells a client to retry
    // immediately, which contradicts a 429/503 backoff. A zero is
    // reachable from `retry-after-ms: 0`, `Retry-After: 0`, or a past
    // HTTP-date clamped to zero, so gate the header on a non-zero duration.
    // The bound is `local_unavailable::retry_after_secs`, the one a local
    // refusal uses: at most one hour.
    if let Some(hint) = retry_after.filter(|d| !d.is_zero()) {
        response.headers_mut().insert(
            RETRY_AFTER,
            HeaderValue::from(super::local_unavailable::retry_after_secs(hint)),
        );
    }
    // Echo the upstream provider's correlation id when the mapped error
    // carried one. A non-empty id that fails `HeaderValue` construction
    // (control bytes) is dropped rather than aborting the response.
    if let Some(id) = upstream_request_id.filter(|s| !s.is_empty())
        && let Ok(value) = HeaderValue::from_str(id)
    {
        response
            .headers_mut()
            .insert(UPSTREAM_REQUEST_ID_HEADER, value);
    }
    response
}

/// Map routectl's internal `err_type` tag (the second field in
/// `error_status_and_type`) to the wire string Anthropic clients
/// expect on `error.type`. The Anthropic API uses a small fixed
/// vocabulary -- `invalid_request_error`, `authentication_error`,
/// `permission_error`, `not_found_error`, `request_too_large`,
/// `rate_limit_error`, `api_error`, `overloaded_error`. routectl's tags
/// are richer (e.g. `validation_error`, `payload_too_large`,
/// `unsupported_media_type`); collapse them to the closest Anthropic
/// equivalent so claude-code's per-`error.type` handling fires
/// correctly. The exception is a local eligibility refusal: its
/// [`routectl_core::EligibilityReason`] token passes through verbatim, so
/// a client reads the same type on both dialects.
///
/// When the upstream supplied its own `error.type` and it is already a
/// valid Anthropic-vocabulary member, prefer it verbatim over the
/// status-derived guess so stream + non-stream agree and the upstream
/// signal survives. Otherwise the status table decides: `upstream_error`
/// at 401/402/403/404/413 maps to `authentication_error` /
/// `billing_error` / `permission_error` / `not_found_error` /
/// `request_too_large`, 429 to `rate_limit_error`, 503/529 to
/// `overloaded_error`, 504 to `timeout_error`, and everything else falls
/// back to `api_error`.
pub(crate) fn anthropic_error_type(
    err_type: &str,
    status: StatusCode,
    upstream_type: Option<&str>,
) -> &'static str {
    if let Some(member) = upstream_type.and_then(anthropic_vocab_member) {
        return member;
    }
    if let Some(reason) = routectl_core::EligibilityReason::from_token(err_type) {
        return reason.as_str();
    }
    match (err_type, status.as_u16()) {
        ("unknown_alias" | "unknown_provider", _) => "not_found_error",
        (
            "bad_request" | "validation_error" | "payload_too_large" | "unsupported_media_type",
            _,
        ) => "invalid_request_error",
        ("auth_error" | "authentication_error", _) => "authentication_error",
        ("upstream_error", 401) => "authentication_error",
        ("upstream_error", 402) => "billing_error",
        ("upstream_error", 403) => "permission_error",
        ("upstream_error", 404) => "not_found_error",
        ("upstream_error", 413) => "request_too_large",
        ("upstream_error", 429) => "rate_limit_error",
        ("upstream_error", 503 | 529) => "overloaded_error",
        ("upstream_error", 504) => "timeout_error",
        ("upstream_error" | "streaming_error" | "bad_gateway", _) => "api_error",
        (_, _) => "api_error",
    }
}

/// Return the static Anthropic-vocabulary spelling of `t` when `t` is
/// already a valid Anthropic `error.type` member, else `None`. Used to
/// pass an upstream-supplied type through verbatim while still yielding
/// a `&'static str` for the envelope.
fn anthropic_vocab_member(t: &str) -> Option<&'static str> {
    match t {
        "invalid_request_error" => Some("invalid_request_error"),
        "authentication_error" => Some("authentication_error"),
        "permission_error" => Some("permission_error"),
        "not_found_error" => Some("not_found_error"),
        "request_too_large" => Some("request_too_large"),
        "rate_limit_error" => Some("rate_limit_error"),
        "api_error" => Some("api_error"),
        "overloaded_error" => Some("overloaded_error"),
        _ => None,
    }
}

#[cfg(test)]
#[path = "ingress_handle_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "opening_rig_tests.rs"]
pub(crate) mod opening_rig;

#[cfg(test)]
#[path = "opening_e2e_tests.rs"]
mod opening_e2e_tests;

#[cfg(test)]
#[path = "later_attempt_e2e_tests.rs"]
mod later_attempt_e2e_tests;

#[cfg(test)]
#[path = "opening_anchor_e2e_tests.rs"]
mod opening_anchor_e2e_tests;

#[cfg(test)]
#[path = "opening_ratio_e2e_tests.rs"]
mod opening_ratio_e2e_tests;

#[cfg(test)]
#[path = "unreachable_provider_e2e_tests.rs"]
mod unreachable_provider_e2e_tests;

#[cfg(test)]
#[path = "placement_ledger_e2e_tests.rs"]
mod placement_ledger_e2e_tests;

#[cfg(test)]
#[path = "usage_figures_e2e_tests.rs"]
mod usage_figures_e2e_tests;

#[cfg(test)]
#[path = "usage_row_evidence_tests.rs"]
pub(crate) mod usage_row_evidence_tests;

#[cfg(test)]
#[path = "usage_row_seat_kinds_tests.rs"]
mod usage_row_seat_kinds_tests;

#[cfg(test)]
#[path = "cache_read_presence_e2e_tests.rs"]
mod cache_read_presence_e2e_tests;

#[cfg(test)]
#[path = "conversation_key_arrival_e2e_tests.rs"]
mod conversation_key_arrival_e2e_tests;

#[cfg(test)]
#[path = "opening_ledger_rig_tests.rs"]
mod opening_ledger_rig;

#[cfg(test)]
#[path = "opening_ledger_accuracy_tests.rs"]
mod opening_ledger_accuracy_tests;

#[cfg(test)]
#[path = "opening_ledger_exit_tests.rs"]
mod opening_ledger_exit_tests;

#[cfg(test)]
#[path = "opening_accuracy_boundary_tests.rs"]
mod opening_accuracy_boundary_tests;

#[cfg(test)]
#[path = "local_refusal_envelope_tests.rs"]
mod local_refusal_envelope_tests;

#[cfg(test)]
#[path = "credential_error_envelope_tests.rs"]
mod credential_error_envelope_tests;

#[cfg(test)]
#[path = "reason_detail_tests.rs"]
mod reason_detail_tests;

#[cfg(test)]
#[path = "upstream_token_envelope_tests.rs"]
mod upstream_token_envelope_tests;

#[cfg(test)]
#[path = "ingress_refusal_count_tests.rs"]
mod ingress_refusal_count_tests;

#[cfg(test)]
#[path = "refusal_reason_matrix_tests.rs"]
mod refusal_reason_matrix_tests;

#[cfg(test)]
#[path = "upstream_parse_cap_tests.rs"]
mod upstream_parse_cap_tests;

#[cfg(test)]
#[path = "upstream_detail_scrub_tests.rs"]
mod upstream_detail_scrub_tests;

#[cfg(test)]
#[path = "carried_excerpt_reader_tests.rs"]
mod carried_excerpt_reader_tests;

#[cfg(test)]
#[path = "stream_evidence_settle_tests.rs"]
mod stream_evidence_settle_tests;

#[cfg(test)]
#[path = "stream_refusal_settle_tests.rs"]
mod stream_refusal_settle_tests;

#[cfg(test)]
#[path = "stream_refusal_delivery_tests.rs"]
mod stream_refusal_delivery_tests;

#[cfg(test)]
#[path = "stream_error_event_e2e_tests.rs"]
mod stream_error_event_e2e_tests;

#[cfg(test)]
#[path = "refusal_clients_tests.rs"]
mod refusal_clients_tests;

#[cfg(test)]
#[path = "stream_report_wait_tests.rs"]
mod stream_report_wait_tests;

#[cfg(test)]
#[path = "refusal_next_turn_tests.rs"]
mod refusal_next_turn_tests;

#[cfg(test)]
#[path = "cut_tool_call_e2e_tests.rs"]
mod cut_tool_call_e2e_tests;

#[cfg(test)]
#[path = "ingress_observation_tests.rs"]
mod ingress_observation_tests;

#[cfg(test)]
#[path = "stored_login_error_tests.rs"]
mod stored_login_error_tests;

#[cfg(test)]
#[path = "locally_unavailable_envelope_tests.rs"]
mod locally_unavailable_envelope_tests;

#[cfg(test)]
#[path = "gate_refusal_ingress_tests.rs"]
mod gate_refusal_ingress_tests;
