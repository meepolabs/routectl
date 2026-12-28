//! OpenAI Responses API provider (`openai-responses` provider type).
//!
//! Three auth surfaces:
//!
//!   - `chatgpt-oauth` (default): ChatGPT subscription surface
//!     at `https://chatgpt.com/backend-api/codex`. Uses
//!     Authorization: Bearer `<jwt>` + ChatGPT-Account-Id. The codex
//!     client identity headers ride only a provider whose config sets
//!     `client_identity`. Fully wired: `complete()` + `stream()` both
//!     ship.
//!   - `api-key`: standard OpenAI surface at
//!     `https://api.openai.com/v1`. Uses Authorization: Bearer
//!     <api_key> only; `OpenAI-Organization` / `OpenAI-Project` can
//!     be set via `extra_headers` if needed.
//!   - `bedrock-mantle`: AWS Mantle proxy at
//!     `https://bedrock-mantle.<region>.api.aws/openai/v1`. Uses
//!     Authorization: Bearer `<bearer>` using the long-term Bedrock API
//!     key (resolved from the entry's `credential`, typically
//!     env://AWS_BEARER_TOKEN_BEDROCK).
//!
//! Wire shape: OpenAI Responses API.
//!   - Request reference: `codex-rs/codex-api/src/common.rs::
//!     ResponsesApiRequest`.
//!   - Reasoning replay: `codex-rs/app-server-protocol/schema/
//!     typescript/ResponseItem.ts` -- `{type:"reasoning",
//!     summary:[...], encrypted_content: string|null}`. Routectl
//!     emits empty `encrypted_content: ""` when no signature is
//!     present; codex's `arc_monitor.rs:325-336` treats empty as a
//!     no-op for replay so this is safe.
//!
//! Stream forcing: `complete()` always forces `stream:true` because
//! the chatgpt-oauth endpoint rejects `stream:false` with HTTP 400
//! `{"detail":"Stream must be set to true"}`. The public api-key
//! endpoint accepts both, but forcing uniformly keeps one code path.
//! Both auth surfaces share the same SSE drain extracting the
//! `response` field from `response.completed` or `response.incomplete`.

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::stream::{BoxStream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use routectl_core::{
    AuthRecovery, ChatChunk, ChatRequest, ChatResponse, Error, ParsedErrorBody, Provider,
    ReplayScheme, ReplyDefect, ReplyReadFailure, Result, debug_upstream_error_body,
    sanitize_for_log, trace_outgoing_body, trace_upstream_success_body,
};

use crate::hosted_search::ChatSources;
use crate::stream_completion::StreamCompletion;
use crate::upstream_error::{CarriedBody, UpstreamErrorRead};

// Construction/config/auth-wiring types live in `client`; the test
// modules reach these through `use super::*`, so they are re-imported
// under `cfg(test)` to keep that glob surface intact without carrying
// unused imports into the non-test build.
#[cfg(test)]
use routectl_core::{StaticToken, TokenSource};
#[cfg(test)]
use std::sync::Arc;

mod client;
pub use client::{OpenAiResponsesConfig, OpenAiResponsesProvider};

pub(crate) mod auth;
mod breakpoint_blocks;
pub use breakpoint_blocks::{BreakpointBlock, breakpoint_blocks};
pub(crate) mod cookies;
mod empty_optional;
pub(crate) mod extras;
pub use extras::breakpoint_text_digest;
mod item_members;
mod item_order;
mod mantle_guard;
#[cfg(feature = "bedrock")]
mod mantle_media;
pub(crate) mod messages;
mod quota_headers;
pub(crate) mod request;
pub(crate) mod response;
pub(crate) mod response_types;
pub use response_types::{
    OUTPUT_FUNCTION_CALL_ITEM_KEYS, OUTPUT_MESSAGE_ITEM_KEYS, OUTPUT_REASONING_ITEM_KEYS,
    OUTPUT_TEXT_PART_KEYS,
};
pub(crate) mod sse;
pub use sse::{EVENT_IDENTITY_MEMBERS, MANAGED_EVENT_MEMBERS};
pub(crate) mod system;
pub(crate) mod tools;
pub(crate) mod types;
pub use types::{
    FUNCTION_CALL_ITEM_KEYS, FUNCTION_CALL_OUTPUT_ITEM_KEYS, INPUT_IMAGE_FILE_KEYS,
    INPUT_IMAGE_KEYS, INPUT_TEXT_KEYS, MESSAGE_ITEM_KEYS, OUTPUT_TEXT_KEYS, REASONING_ITEM_KEYS,
    TOOL_OUTPUT_TEXT_KEYS,
};

/// The lane-agnostic Responses format tag this provider used to stamp on
/// every reasoning detail.
///
/// Recognized forever -- in-flight client histories carry it -- but NEVER
/// emitted: more than one lane stamped it, so an artifact bearing it names
/// no lane and can only be treated as unestablished. Emission goes through
/// [`lane_format_tag`] instead, which is why nothing outside the test
/// fixtures references this alias any more.
#[cfg(test)]
pub(crate) const OPENAI_RESPONSES_FORMAT: &str = routectl_core::OPENAI_RESPONSES_V1;

/// Provider-kind discriminator string used in tracing fields. See
/// the openai_compat module for the rationale.
pub(crate) const PROVIDER_KIND: &str = routectl_core::provider_kind::trace::OPENAI_RESPONSES;

/// The lane spelling every `record_translation_drop` /
/// `record_translation_policy_action` / `record_translation_lane_seen`
/// call on this egress uses. Bound to `PROVIDER_KIND` rather than
/// re-spelled so the telemetry lane and the provider kind can never
/// drift apart.
pub(crate) const LANE: &str = PROVIDER_KIND;

/// How the provider authenticates to the Responses API.
///
/// Kebab-case when serialized (`chatgpt-oauth`, `api-key`,
/// `bedrock-mantle`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AuthKind {
    /// ChatGPT subscription via OAuth bearer JWT. Default.
    #[default]
    ChatgptOauth,
    /// Standard OpenAI API key against `api.openai.com/v1/responses`.
    ApiKey,
    /// AWS Bedrock Mantle proxy (OpenAI-shape):
    /// `Authorization: Bearer <bearer>` using the long-term Bedrock API
    /// key (resolved from the entry's `credential`, typically
    /// env://AWS_BEARER_TOKEN_BEDROCK).
    BedrockMantle,
}

impl AuthKind {
    /// True for the ChatGPT-subscription codex surface, whose wire dialect
    /// omits `max_output_tokens`. It says nothing about the codex client
    /// identity, which the config's `client_identity` decides.
    #[must_use]
    pub(crate) const fn is_codex_lane(self) -> bool {
        matches!(self, Self::ChatgptOauth)
    }

    /// The egress this surface is, for the same-dialect decision.
    #[must_use]
    pub(crate) const fn egress_kind(self) -> routectl_core::wire_check::EgressKind {
        use routectl_core::wire_check::EgressKind;
        match self {
            Self::BedrockMantle => EgressKind::OpenaiResponsesMantle,
            Self::ChatgptOauth | Self::ApiKey => EgressKind::OpenaiResponses,
        }
    }
}

/// The format tag this lane stamps on the reasoning artifacts it
/// produces.
///
/// A tag is an OBSERVATION of which lane minted the artifact, so it is
/// never wrong and never needs a vocabulary migration. Keep it distinct
/// from [`lane_scheme`], which is a revisable judgment about validator
/// families -- collapsing the two would make a permanent wire value
/// hostage to a mapping that is allowed to change.
#[must_use]
pub const fn lane_format_tag(kind: AuthKind) -> &'static str {
    match kind {
        AuthKind::ChatgptOauth => routectl_core::CODEX_OAUTH,
        AuthKind::ApiKey => routectl_core::OPENAI_APIKEY,
        AuthKind::BedrockMantle => routectl_core::BEDROCK_MANTLE,
    }
}

/// The validator family whose artifacts this lane accepts on replay.
///
/// Probes put the two first-party OpenAI lanes in one id-validating
/// family and the mantle lane in its own content-validating family, so
/// this mapping is many-to-one and deliberately narrower than
/// [`lane_format_tag`].
#[must_use]
pub const fn lane_scheme(kind: AuthKind) -> ReplayScheme {
    match kind {
        AuthKind::ChatgptOauth | AuthKind::ApiKey => ReplayScheme::Codex,
        AuthKind::BedrockMantle => ReplayScheme::Mantle,
    }
}

#[async_trait]
impl Provider for OpenAiResponsesProvider {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn normalize_request(&self, req: &ChatRequest) -> Result<Value> {
        let r = request::translate_with_row(&self.cfg, self.identity_row, req)?;
        let body = serde_json::to_value(&r).map_err(|e| {
            Error::Internal(format!(
                "provider `{}`: serialize request body: {e}",
                self.cfg.id
            ))
        })?;
        #[cfg(feature = "bedrock")]
        if self.is_mantle() {
            mantle_media::check_forwarded_media_urls(&self.cfg.id, &body)?;
        }
        crate::withheld_capability::report_withheld(
            req,
            crate::withheld_capability::ShippedControls::responses(&body),
        );
        Ok(body)
    }

    fn normalize_response(&self, raw: Value) -> Result<ChatResponse> {
        response::translate(&self.cfg.id, self.cfg.auth_kind, self.typed_response(raw)?)
    }

    fn replay_lane(&self) -> ReplayScheme {
        lane_scheme(self.cfg.auth_kind)
    }

    #[tracing::instrument(skip_all, fields(provider = %self.cfg.id, model = %sanitize_for_log(&req.model), lane = tracing::field::Empty, auth_mode = tracing::field::Empty, region = tracing::field::Empty))]
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        #[cfg(feature = "bedrock")]
        self.record_mantle_span_fields();
        // The chatgpt-oauth Responses endpoint is stream-only: it returns
        // HTTP 400 {"detail":"Stream must be set to true"} when stream=false.
        // We implement complete() by forcing stream=true, consuming the SSE
        // until the `response.completed` event fires (which carries the full
        // ResponsesResponse body), then translating that body to ChatResponse.
        // Confirmed stream-only behavior: smoke 2026-05-12.
        // Baked seed verdict: this provider kind sits outside field repair, so
        // that 400 would fail every non-stream request instead of being learned.
        // SEED-VERDICT: acceptance-seed -- the endpoint is stream-only and sits
        // outside field repair, so streaming is forced before send.
        let mut body = self.normalize_request(&req)?;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("stream".into(), Value::Bool(true));
        }
        crate::wire_declare::declare_stream_flag(&req, true);
        trace_outgoing_body(PROVIDER_KIND, &self.cfg.id, &body);
        routectl_core::trace_structural_summary("outgoing", PROVIDER_KIND, &self.cfg.id, &body);

        // Per-request credential resolution: for static refs this hits the
        // in-memory `StaticToken` cache; for `oauth://<provider>` refs
        // this re-reads the credentials store so rotation or a re-login is
        // picked up without a daemon restart. Token and login identity are
        // read together here, then threaded into `build_headers`.
        let credential = self.cfg.auth.credential().await?;

        let rb = self.build_headers(self.client.post(self.responses_url()), &req, &credential)?;
        // Serialize to bytes once: the wire tap records them, the mantle
        // signer signs over them, and they are what is transmitted. The
        // content-type is stamped explicitly (rather than via `.json()`) so
        // both lanes emit one deterministic header.
        let body_bytes = crate::wire_declare::serialize_and_deposit(&req, &body)
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        #[cfg_attr(not(feature = "bedrock"), allow(unused_mut))]
        let mut request = rb
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body_bytes)
            .build()
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        // Mantle lane: SigV4/bearer-sign the built request before any header
        // trace or execute so the trace shows the real auth header and the
        // signed input matches the transmitted bytes. No-op on the
        // first-party lane.
        #[cfg(feature = "bedrock")]
        self.sign_mantle(&mut request).await?;
        // Dir 2: outgoing request headers (incl. auth) from the built
        // request. Opt-in via ROUTECTL_TRACE_HEADERS.
        crate::header_trace::outgoing(PROVIDER_KIND, &self.cfg.id, request.headers());
        let resp = self.client.execute(request).await.map_err(|e| {
            crate::http_client::send_error(&self.cfg.id, self.configured_base(), &e)
        })?;

        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(crate::http_client::redirect_not_followed_error(
                &self.cfg.id,
            ));
        }
        if status >= 400 {
            let read = UpstreamErrorRead::read(&self.cfg.id, resp)
                .await
                .aws_backed(self.is_mantle())
                .credential_lane(self.credential_lane())
                .caller_logs_rate_limit(req.routectl_internal.caller_logs_rate_limit);
            return Err(map_responses_upstream_error(
                &self.cfg.id,
                &self.cfg.auth_kind,
                read,
            ));
        }

        // Drain the SSE stream until a terminal event lands. Four
        // terminal events to distinguish:
        //   response.completed  -> success: extract `response`, return Ok.
        //   response.incomplete -> success-with-cutoff: extract `response`
        //                          (the cutoff surfaces downstream as
        //                          finish_reason "length", not an error).
        //   response.failed     -> Err::upstream from the response.error.
        //   response.cancelled  -> Err::upstream (cancellation surfaces
        //                          as an explicit error, not silent
        //                          success; clients can retry).
        // A stream with none of them that sent an `error` event with a code
        // ends as `response.failed` does (`HeldErrorEvent`).
        //
        // The chatgpt-oauth backend ships the actual model output via
        // `response.output_item.done` events and ships
        // `response.completed` with `response.output: []`. Accumulate
        // the items as they fly past so we can backfill the response
        // body when the terminal event omits them. Streaming clients
        // never hit this seam because the SseState machine consumes
        // the deltas directly.
        // Dir 3: upstream response headers, read BEFORE the SSE body
        // stream consumes `resp`. complete() is stream-only, so this
        // is the dir-3 capture point. Opt-in via ROUTECTL_TRACE_HEADERS.
        crate::header_trace::upstream(PROVIDER_KIND, &self.cfg.id, resp.headers());
        // Parse the x-codex-* quota family off the response head BEFORE
        // `resp` is consumed by the SSE byte stream. None on the api-key
        // and mantle lanes (family absent), so no auth-kind gate.
        let upstream_meta = quota_headers::parse_codex_quota(resp.headers()).map(codex_meta);
        let byte_stream = resp.bytes_stream();
        let event_stream = byte_stream.eventsource();
        futures::pin_mut!(event_stream);
        let response_tap = crate::wire_declare::response_tap(&req);
        let observation = req.routectl_internal.observation.as_ref();
        let mut completed_body: Option<Value> = None;
        let mut terminal_kind: Option<String> = None;
        let mut completion = StreamCompletion::new(PROVIDER_KIND, sse::is_terminal_event)
            .with_observation(req.routectl_internal.observation.clone());
        let mut accumulated_items: Vec<Value> = Vec::new();
        let mut open_searches = OpenSearches::for_request(&req, self.cfg.auth_kind);
        let mut held_error = sse::HeldErrorEvent::default();
        while let Some(result) = event_stream.next().await {
            let event = result.map_err(|e| {
                if !held_error.is_held() {
                    crate::reply_read::note_event_error(observation, &e);
                }
                held_error.take_or(
                    &self.cfg.id,
                    crate::reply_read::event_stream_error(e.to_string(), &e),
                )
            })?;
            crate::wire_declare::push_frame(response_tap.as_ref(), &event.event, &event.data);
            if event.data.is_empty() {
                continue;
            }
            let parsed: Value = serde_json::from_str(&event.data).map_err(|e| {
                if !held_error.is_held() {
                    crate::reply_read::note(observation, ReplyReadFailure::Unreadable);
                }
                held_error.take_or(
                    &self.cfg.id,
                    Error::upstream_rejected(
                        &self.cfg.id,
                        e.to_string(),
                        ReplyDefect::in_json::<Value>(event.data.as_bytes(), &e),
                    ),
                )
            })?;
            let kind = parsed.get("type").and_then(|v| v.as_str()).unwrap_or("");
            completion.observe(kind);
            held_error.observe(kind, &event.data);
            open_searches.observe(kind, &parsed);
            match kind {
                "response.output_item.done" => {
                    if let Some(item) = parsed.get("item") {
                        // Bounded-growth guard mirroring the stream path
                        // (sse.rs): a legitimate turn emits a small handful
                        // of output items; an adversarial-or-extreme upstream
                        // could ship thousands. Truncate past the cap with a
                        // debug log -- do NOT error, so large-but-legit
                        // responses below the cap still surface.
                        if accumulated_items.len() >= sse::MAX_OUTPUT_BLOCKS {
                            tracing::debug!(
                                provider = %self.cfg.id,
                                cap = sse::MAX_OUTPUT_BLOCKS,
                                "openai-responses: output_item.done beyond cap; skipping"
                            );
                        } else {
                            accumulated_items.push(item.clone());
                        }
                    }
                }
                terminal if sse::is_terminal_event(terminal) => {
                    if let Some(r) = parsed.get("response") {
                        completed_body = Some(r.clone());
                    }
                    terminal_kind = Some(terminal.to_string());
                    break;
                }
                _ => {}
            }
        }
        if let Some(e) = held_error.take(&self.cfg.id) {
            return Err(e);
        }
        completion.end_of_stream(&self.cfg.id)?;

        // The terminal event fired but carried no `response` field: a
        // malformed payload, reported as such rather than as a cut stream.
        let mut raw_body = completed_body.ok_or_else(|| {
            crate::reply_read::note(observation, ReplyReadFailure::Unreadable);
            Error::upstream_rejected(
                &self.cfg.id,
                format!(
                    "openai-responses: terminal {:?} event arrived without a `response` field",
                    terminal_kind.as_deref().unwrap_or("?")
                ),
                ReplyDefect::member("response", "object", None),
            )
        })?;

        // Backfill `response.output` from accumulated `output_item.done`
        // events when the terminal body left it empty. The
        // chatgpt-oauth backend ships an empty array on
        // `response.completed` even when output_tokens > 0; the actual
        // items only appear in the per-item done events. Applies to
        // `response.incomplete` too (truncation is success-with-cutoff,
        // same backfill need).
        let backfill_terminal = matches!(
            terminal_kind.as_deref(),
            Some("response.completed" | "response.incomplete")
        );
        accumulated_items.extend(open_searches.into_items());
        if backfill_terminal && !accumulated_items.is_empty() {
            let needs_backfill = raw_body
                .get("output")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            if needs_backfill && let Some(obj) = raw_body.as_object_mut() {
                obj.insert("output".into(), Value::Array(accumulated_items));
            }
        }
        // Trace upstream success body pre-normalize. The
        // chatgpt-oauth endpoint is stream-only; this body is the
        // `response` field extracted from the terminal SSE event, not
        // raw SSE frames. Trace fires for failed/cancelled too so
        // operators can see the body shape that drove the error.
        trace_upstream_success_body(PROVIDER_KIND, &self.cfg.id, &raw_body);

        if let Some("response.failed" | "response.cancelled") = terminal_kind.as_deref() {
            // Deserialize so we can use the typed error helper that
            // pulls error.message out of the body. Falls back to a
            // synthetic message when the body doesn't deserialize
            // (matches the stream() path's behavior).
            let typed: Result<crate::openai_responses::response_types::ResponsesResponse> =
                routectl_core::read_reply(&raw_body).map_err(|defect| {
                    let defect = defect.within("response");
                    Error::upstream_rejected(
                        &self.cfg.id,
                        format!(
                            "openai-responses: terminal {terminal_kind:?} parse failed: {defect}"
                        ),
                        defect,
                    )
                });
            let err = match typed {
                Ok(body) => crate::openai_responses::response::upstream_error_from_failed(
                    &self.cfg.id,
                    &body,
                ),
                Err(e) => e,
            };
            tracing::warn!(
                provider = %self.cfg.id,
                terminal = %sanitize_for_log(terminal_kind.as_deref().unwrap_or("?")),
                "openai-responses non-success terminal event",
            );
            return Err(err);
        }

        let mut search_reply =
            converts_search(req.routectl_internal.provenance, self.cfg.auth_kind)
                .then(|| read_citations(&req, &raw_body));
        let sources = names_chat_sources(&req, self.cfg.auth_kind).then(|| {
            let output = raw_body.get("output").and_then(Value::as_array);
            ChatSources::of_output(output.map_or(&[][..], Vec::as_slice))
        });
        let mut chat_resp = response::translate_for_request(
            &self.cfg.id,
            self.cfg.auth_kind,
            self.typed_response(raw_body)?,
            &req,
        )?;
        let mut searches = match (search_reply.as_mut(), &sources) {
            (Some(reply), _) => Searches::AsBlocks(reply),
            (None, Some(_)) => Searches::Unseen,
            (None, None) => Searches::Lost,
        };
        gate_unmodeled_output_items(&req, &mut chat_resp, &mut searches);
        move_refusal_text(&req, &mut chat_resp);
        if let Some((sources, is_lost)) = sources {
            if is_lost {
                count_lost_citations(req.routectl_internal.observation.as_ref(), NO_CHAT_FORM);
            }
            name_chat_sources(&mut chat_resp, sources);
        }
        chat_resp.routectl_provider = Some(self.cfg.id.clone());
        chat_resp.upstream_meta = match (upstream_meta, chat_resp.upstream_meta.take()) {
            (Some(head), Some(body)) => Some(head.merge(body)),
            (head, body) => head.or(body),
        };
        Ok(chat_resp)
    }

    #[tracing::instrument(skip_all, fields(provider = %self.cfg.id, model = %sanitize_for_log(&req.model), lane = tracing::field::Empty, auth_mode = tracing::field::Empty, region = tracing::field::Empty))]
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        #[cfg(feature = "bedrock")]
        self.record_mantle_span_fields();
        let mut body = self.normalize_request(&req)?;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("stream".into(), Value::Bool(true));
        }
        crate::wire_declare::declare_stream_flag(&req, true);
        trace_outgoing_body(PROVIDER_KIND, &self.cfg.id, &body);
        routectl_core::trace_structural_summary("outgoing", PROVIDER_KIND, &self.cfg.id, &body);

        // Per-request credential resolution; see the note in `complete()`.
        let credential = self.cfg.auth.credential().await?;

        let rb = self.build_headers(self.client.post(self.responses_url()), &req, &credential)?;
        // See complete(): serialize once, deposit, sign and send the same
        // bytes with an explicit content-type.
        let body_bytes = crate::wire_declare::serialize_and_deposit(&req, &body)
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        #[cfg_attr(not(feature = "bedrock"), allow(unused_mut))]
        let mut request = rb
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body_bytes)
            .build()
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        // Mantle lane: sign the built stream request before trace/execute
        // (see complete()). No-op on the first-party lane.
        #[cfg(feature = "bedrock")]
        self.sign_mantle(&mut request).await?;
        // Dir 2: outgoing request headers (incl. auth) for the stream
        // path. Opt-in via ROUTECTL_TRACE_HEADERS.
        crate::header_trace::outgoing(PROVIDER_KIND, &self.cfg.id, request.headers());
        let resp = self.client.execute(request).await.map_err(|e| {
            crate::http_client::send_error(&self.cfg.id, self.configured_base(), &e)
        })?;

        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(crate::http_client::redirect_not_followed_error(
                &self.cfg.id,
            ));
        }
        if status >= 400 {
            let read = UpstreamErrorRead::read(&self.cfg.id, resp)
                .await
                .aws_backed(self.is_mantle())
                .credential_lane(self.credential_lane())
                .caller_logs_rate_limit(req.routectl_internal.caller_logs_rate_limit);
            return Err(map_responses_upstream_error(
                &self.cfg.id,
                &self.cfg.auth_kind,
                read,
            ));
        }

        // Dir 3: upstream response headers, read BEFORE `resp` is moved
        // into the SSE byte stream below. Mirrors the complete() path so
        // both directions emit dir-3. Opt-in via ROUTECTL_TRACE_HEADERS.
        crate::header_trace::upstream(PROVIDER_KIND, &self.cfg.id, resp.headers());

        // Parse the x-codex-* quota family off the response head BEFORE
        // `resp` is moved into the byte stream. The parsed carrier is
        // attached to the FIRST canonical chunk yielded by the stream;
        // consumers must not assume it on later chunks. None on the
        // api-key and mantle lanes (family absent).
        let upstream_meta = quota_headers::parse_codex_quota(resp.headers()).map(codex_meta);

        let provider_id = self.cfg.id.clone();
        let auth_kind = self.cfg.auth_kind;
        let byte_stream = resp.bytes_stream();
        let event_stream = byte_stream.eventsource();
        let response_tap = crate::wire_declare::response_tap(&req);
        let observation = req.routectl_internal.observation.clone();
        let mut state = sse::ResponsesStreamState::new(
            auth_kind,
            req.routectl_internal.provenance,
            observation.clone(),
            req.tools.as_deref().unwrap_or_default(),
            crate::wire_declare::tap(&req).cloned(),
        );
        state.requested_model.clone_from(&req.model);
        state.sources = names_chat_sources(&req, auth_kind).then(ChatSources::default);

        let stream = async_stream::stream! {
            let mut pending_upstream_meta = upstream_meta;
            let mut completion = StreamCompletion::new(PROVIDER_KIND, sse::is_terminal_event)
                .with_observation(observation.clone());
            let mut held_error = sse::HeldErrorEvent::default();
            futures::pin_mut!(event_stream);
            while let Some(result) = event_stream.next().await {
                match result {
                    Err(e) => {
                        state.report_stream_end(&provider_id);
                        if !held_error.is_held() {
                            crate::reply_read::note_event_error(observation.as_ref(), &e);
                        }
                        let broken = crate::reply_read::event_stream_error(e.to_string(), &e);
                        yield Err(held_error.take_or(&provider_id, broken));
                        return;
                    }
                    Ok(event) => {
                        crate::wire_declare::push_frame(response_tap.as_ref(), &event.event, &event.data);
                        // Filter empty `data:` lines (keepalives).
                        if event.data.is_empty() {
                            continue;
                        }
                        // Gateway-style end sentinel. Not a terminal event:
                        // ends the transport, and the completion verdict
                        // below decides whether the turn finished first.
                        if event.data.trim() == "[DONE]" {
                            break;
                        }
                        let parsed = match sse::parse_data_line(&provider_id, &event.data) {
                            Ok(p) => p,
                            Err(e) => {
                                state.report_stream_end(&provider_id);
                                if !held_error.is_held() {
                                    crate::reply_read::note(
                                        observation.as_ref(),
                                        ReplyReadFailure::Unreadable,
                                    );
                                }
                                yield Err(held_error.take_or(&provider_id, e));
                                return;
                            }
                        };
                        completion.observe(parsed.kind.as_str());
                        if held_error.observe(&parsed.kind, &event.data) {
                            continue;
                        }
                        match state.parse_event(&provider_id, parsed) {
                            Err(e) => {
                                yield Err(e);
                                return;
                            }
                            Ok(chunks) => {
                                for mut c in chunks {
                                    // Attach the codex-quota carrier to the
                                    // FIRST canonical chunk only; `take()`
                                    // leaves None for every subsequent chunk.
                                    // Held across empty/keepalive events and
                                    // events that emit zero chunks.
                                    if let Some(head) = pending_upstream_meta.take() {
                                        c.upstream_meta = Some(match c.upstream_meta.take() {
                                            Some(own) => head.merge(own),
                                            None => head,
                                        });
                                    }
                                    yield Ok(c);
                                }
                            }
                        }
                    }
                }
            }
            state.report_stream_end(&provider_id);
            if let Some(e) = held_error.take(&provider_id) {
                yield Err(e);
                return;
            }
            if let Err(e) = completion.end_of_stream(&provider_id) {
                tracing::warn!(
                    provider = %provider_id,
                    "openai-responses stream: upstream closed before a terminal event"
                );
                yield Err(e);
            }
        };

        Ok(routectl_core::wrap_stream_with_summary(
            stream,
            "upstream",
            PROVIDER_KIND,
            self.cfg.id.clone(),
        ))
    }

    /// Forward upstream-401 to the underlying token source so an
    /// `oauth://` ref can force-refresh through the OAuth store's
    /// per-provider single-flight gate. Static-auth providers
    /// (`env://`, `file://`, `literal:`) inherit the no-op default
    /// from `TokenSource::on_auth_failure`. Mirrors the anthropic_api
    /// egress.
    async fn on_auth_failure(&self) -> Result<()> {
        self.cfg.auth.on_auth_failure().await
    }

    async fn on_credential_rejected(&self) -> Result<AuthRecovery> {
        self.cfg.auth.on_credential_rejected().await
    }

    /// Free reachability probe: a single GET against `/models`.
    ///
    /// BINDING read-only guard: only the `ApiKey` lane holds a static,
    /// non-refreshing credential. `ChatgptOauth` (and `BedrockMantle`)
    /// resolve their token through paths a reachability probe must not
    /// trigger, so they report `UnsupportedFreeProbe` and the CLI
    /// orchestration layer owns their reachability. On the `ApiKey` lane
    /// the resolved key is a `StaticToken`, so reading it does no refresh.
    async fn probe(&self) -> routectl_core::ProbeOutcome {
        // Mantle lane: authenticates with SigV4/bearer and exposes no free
        // models-list surface, so route to the credential-resolve probe
        // instead of dialing the inference host (mirrors the Bedrock and
        // anthropic-api mantle posture).
        #[cfg(feature = "bedrock")]
        if let Some(mantle) = self.cfg.mantle.as_ref() {
            return crate::mantle::probe(&mantle.creds).await;
        }
        if self.cfg.auth_kind != AuthKind::ApiKey {
            return routectl_core::ProbeOutcome::UnsupportedFreeProbe;
        }
        let token = match self.cfg.auth.token().await {
            Ok(t) => t,
            Err(_) => {
                return routectl_core::ProbeOutcome::AuthFailed(
                    "provider credential unavailable".into(),
                );
            }
        };
        let url = format!("{}/models", self.cfg.base_url.trim_end_matches('/'));
        let mut headers = reqwest::header::HeaderMap::new();
        match reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
            Ok(v) => {
                headers.insert(reqwest::header::AUTHORIZATION, v);
            }
            Err(_) => {
                return routectl_core::ProbeOutcome::Unreachable(
                    "credential could not form an auth header".into(),
                );
            }
        }
        crate::probe::http_get_probe(
            self.cfg.user_agent.as_deref(),
            &url,
            headers,
            crate::probe::PROBE_TIMEOUT,
        )
        .await
    }
}

/// The carrier of the codex quota read off a Responses response head.
const fn codex_meta(quota: routectl_core::CodexQuota) -> routectl_core::UpstreamMeta {
    routectl_core::UpstreamMeta::from_codex(quota)
        .with_wire_dialect(routectl_core::wire_check::IngressDialect::Responses)
}

impl OpenAiResponsesProvider {
    fn typed_response(&self, raw: Value) -> Result<response_types::ResponsesResponse> {
        routectl_core::read_reply(&raw)
            .map_err(|defect| Error::normalize_response(&self.cfg.id, defect))
    }
}

/// The type of the output item of a web search.
const SEARCH_ITEM: &str = "web_search_call";

/// Whether a web search is converted between the client's format and this
/// lane's: a Messages client on the API-key and ChatGPT surfaces. Bedrock
/// Mantle is sent no search tool.
fn converts_search(provenance: routectl_core::RequestProvenance, auth_kind: AuthKind) -> bool {
    provenance == routectl_core::RequestProvenance::AnthropicIngress
        && auth_kind != AuthKind::BedrockMantle
}

/// Whether the client of `req` gets the sources of a search as a Chat reply
/// names them: one that was offered a search by its own option, on a surface
/// that is sent it. The search itself has no place in such a reply.
fn names_chat_sources(req: &ChatRequest, auth_kind: AuthKind) -> bool {
    auth_kind != AuthKind::BedrockMantle
        && routectl_core::tool_def::offered_chat_search(req).is_some()
}

/// The member that names the sources of a text.
const ANNOTATIONS: &str = "annotations";

/// Name `sources` on the message of `resp`, for a Chat client.
fn name_chat_sources(resp: &mut ChatResponse, sources: Vec<Value>) {
    if let Some(choice) = resp.choices.first_mut()
        && !sources.is_empty()
    {
        let extras = &mut choice.message.extras;
        extras.insert(ANNOTATIONS.to_owned(), Value::Array(sources));
        let meta = resp.upstream_meta.take().unwrap_or_default();
        resp.upstream_meta = Some(meta.with_converted_search());
    }
}

/// The searches a drained stream opened and did not finish, by
/// `output_index`, for a client whose searches are converted: when the
/// terminal body lists no items, only these show that a search ran.
struct OpenSearches {
    is_kept: bool,
    items: std::collections::BTreeMap<u64, Value>,
}

impl OpenSearches {
    fn for_request(req: &ChatRequest, auth_kind: AuthKind) -> Self {
        Self {
            is_kept: converts_search(req.routectl_internal.provenance, auth_kind),
            items: std::collections::BTreeMap::new(),
        }
    }

    fn observe(&mut self, kind: &str, event: &Value) {
        if !self.is_kept {
            return;
        }
        let Some(index) = event.get("output_index").and_then(Value::as_u64) else {
            return;
        };
        match (kind, event.get("item")) {
            ("response.output_item.done", _) => {
                self.items.remove(&index);
            }
            ("response.output_item.added", Some(item))
                if item.get("type").and_then(Value::as_str) == Some(SEARCH_ITEM)
                    && self.items.len() < sse::MAX_OUTPUT_BLOCKS =>
            {
                let mut item = item.clone();
                if let Some(members) = item.as_object_mut() {
                    members.insert("status".into(), Value::String("incomplete".into()));
                }
                self.items.insert(index, item);
            }
            _ => {}
        }
    }

    fn into_items(self) -> impl Iterator<Item = Value> {
        self.items.into_values()
    }
}

/// The state to convert a whole reply's searches with, given the titles its
/// citations hold. The citations themselves are not sent: Claude's have an
/// encrypted index, and these have none.
fn read_citations(req: &ChatRequest, body: &Value) -> crate::hosted_search::ConvertedReply {
    let output = body.get("output").and_then(Value::as_array);
    let output = output.map_or(&[][..], Vec::as_slice);
    if output.iter().any(crate::hosted_search::has_url_citation) {
        count_lost_citations(
            req.routectl_internal.observation.as_ref(),
            NO_ENCRYPTED_INDEX,
        );
    }
    crate::hosted_search::ConvertedReply::of_output(output)
}

/// Why a Messages client is sent no citation: Claude's have an encrypted index.
const NO_ENCRYPTED_INDEX: &str = "with no encrypted index";

/// Why a Chat client is not sent a citation: it is of a kind its format has
/// none for, or of no text the client has.
const NO_CHAT_FORM: &str = "the client dialect cannot carry";

/// Count, once per reply, the citations the client is not sent, `why` being
/// what the log line says of them.
/// TRANSLATION-DROP: lane=openai-responses class=citation_unrepresentable test=citations_count_once_per_reply_for_a_messages_client_alone
/// TRANSLATION-DROP: lane=openai-responses class=citation_unrepresentable test=a_citation_a_chat_client_cannot_be_sent_counts_once
fn count_lost_citations(
    observation: Option<&routectl_core::RequestObservation>,
    why: &'static str,
) {
    tracing::debug!(lane = LANE, "openai-responses: dropping citations {why}");
    let _observation = crate::translation_drop_metrics::ObservationScope::enter_slot(observation);
    crate::translation_drop_metrics::record_translation_drop(LANE, "citation_unrepresentable");
}

/// What becomes of the web searches of a whole reply for a client that does not
/// speak Responses.
enum Searches<'a> {
    /// Each becomes the client's own blocks.
    AsBlocks(&'a mut crate::hosted_search::ConvertedReply),
    /// The client's format shows what a search found, and has no place for the
    /// search itself.
    Unseen,
    /// A loss, like any output item not modeled.
    Lost,
}

/// What a search is reported as when its query or sources did not all fit.
const CUT_SEARCH: &str = "web_search_call past the size limit";

/// Remove the parts `normalize_response` keeps for unmodeled upstream output
/// items unless the client speaks Responses, the only dialect with a shape to
/// carry one. A web search goes the way `searches` says instead. A refusal part is no such item: see
/// [`move_refusal_text`]. The loss is census-only (counted and logged): it reaches only a translation
/// lane, whose tap never compares the response leg, so a response-leg
/// declaration here would be unreachable. Synchronous: the observation scope
/// it opens must never span an `.await`.
fn gate_unmodeled_output_items(
    req: &ChatRequest,
    resp: &mut ChatResponse,
    searches: &mut Searches<'_>,
) {
    if client_carries_unmodeled_items(req.routectl_internal.provenance) {
        return;
    }
    let mut dropped: Vec<String> = Vec::new();
    for choice in &mut resp.choices {
        let content = &mut choice.message.content;
        drop_unmodeled_parts(content, &mut dropped, searches);
    }
    if let Searches::AsBlocks(reply) = searches
        && reply.take_cut()
    {
        dropped.push(CUT_SEARCH.to_owned());
    }
    if dropped.is_empty() {
        return;
    }
    tracing::warn!(
        lane = LANE,
        item_types = %routectl_core::upstream_text_for_log(&dropped.join(",")),
        count = dropped.len(),
        "openai-responses: dropping unmodeled output items the client dialect cannot carry"
    );
    let _observation = crate::translation_drop_metrics::ObservationScope::enter_slot(
        req.routectl_internal.observation.as_ref(),
    );
    // TRANSLATION-DROP: lane=openai-responses class=output_item_unrepresentable test=a_non_responses_client_loses_the_unmodeled_item_and_counts_it_once
    crate::translation_drop_metrics::record_translation_drop(LANE, "output_item_unrepresentable");
}

/// Whether the client's dialect has a shape for an upstream output item this
/// lane does not model. Only a Responses client does. This decides what a
/// reply withholds or drops as untranslatable; whether a stream captures
/// unmodeled members at all is the lane rule, `captures_stream_unknowns`.
pub(super) fn client_carries_unmodeled_items(provenance: routectl_core::RequestProvenance) -> bool {
    provenance == routectl_core::RequestProvenance::ResponsesIngress
}

/// Drop every non-refusal `ContentPart::Other` that is no search `searches`
/// converts, naming each in `dropped` unless it is a search the client is not
/// to see; what is left as text alone collapses to the text shape of a
/// text-only answer.
fn drop_unmodeled_parts(
    content: &mut routectl_core::MessageContent,
    dropped: &mut Vec<String>,
    searches: &mut Searches<'_>,
) {
    use routectl_core::{ContentPart, MessageContent};
    let MessageContent::Parts(parts) = content else {
        return;
    };
    let mut is_shorter = false;
    let mut kept = Vec::with_capacity(parts.len());
    for part in std::mem::take(parts) {
        let ContentPart::Other {
            type_tag, extras, ..
        } = &part
        else {
            kept.push(part);
            continue;
        };
        if type_tag == REFUSAL_TYPE_TAG {
            kept.push(part);
            continue;
        }
        if let Searches::AsBlocks(reply) = searches {
            let mut item = extras.clone();
            item.insert("type".into(), Value::String(type_tag.clone()));
            if let Some(blocks) = reply.convert(&Value::Object(item), true) {
                kept.extend(blocks.map(opaque_part));
                continue;
            }
        }
        is_shorter = true;
        if !(matches!(searches, Searches::Unseen) && type_tag == SEARCH_ITEM) {
            dropped.push(type_tag.clone());
        }
    }
    *parts = kept;
    if !is_shorter {
        return;
    }
    if let Some(text) = joined_text(parts) {
        *content = MessageContent::Text(text);
    }
}

/// `block` as a part canonical does not model.
fn opaque_part(block: Value) -> routectl_core::ContentPart {
    let mut extras = match block {
        Value::Object(members) => members,
        _ => serde_json::Map::new(),
    };
    let type_tag = extras.remove("type");
    routectl_core::ContentPart::Other {
        type_tag: type_tag
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        cache_control: None,
        extras,
    }
}

/// The text of `parts` as one string; `None` when any of them is not text.
fn joined_text(parts: &[routectl_core::ContentPart]) -> Option<String> {
    use routectl_core::{ContentPart, KnownContentPart};
    parts
        .iter()
        .map(|part| match part {
            ContentPart::Known(KnownContentPart::Text { text, .. }) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Move the text of each message's refusal parts, joined, into its `refusal`
/// unless the client speaks Responses, whose own message holds such parts.
/// The message then holds the refusal in that one place: what is left of its
/// content is plain text when it is text alone, and null when there is none.
/// The reply is marked refused, since a part with empty text leaves no other
/// trace of the refusal. Runs after the unmodeled items are gone, so they do
/// not count as left.
fn move_refusal_text(req: &ChatRequest, resp: &mut ChatResponse) {
    use routectl_core::{ContentPart, MessageContent};
    if client_carries_unmodeled_items(req.routectl_internal.provenance) {
        return;
    }
    for choice in &mut resp.choices {
        let message = &mut choice.message;
        let MessageContent::Parts(parts) = &mut message.content else {
            continue;
        };
        let before = parts.len();
        let mut refusal = String::new();
        parts.retain(|part| match part {
            ContentPart::Other {
                type_tag, extras, ..
            } if type_tag == REFUSAL_TYPE_TAG => {
                refusal.push_str(extras.get("refusal").and_then(Value::as_str).unwrap_or(""));
                false
            }
            _ => true,
        });
        if parts.len() == before {
            continue;
        }
        let meta = resp.upstream_meta.take().unwrap_or_default();
        resp.upstream_meta = Some(meta.merge(routectl_core::UpstreamMeta::refusal()));
        if parts.is_empty() {
            message.content = MessageContent::Null;
        } else if let Some(text) = joined_text(parts) {
            message.content = MessageContent::Text(text);
        }
        message.refusal = (!refusal.is_empty()).then_some(refusal);
    }
}

/// The type of a content part that holds refusal text.
const REFUSAL_TYPE_TAG: &str = "refusal";

/// Map a non-success Responses-API HTTP response into a canonical
/// `Error::Upstream`. Single source of truth shared by both `complete()`
/// and `stream()`: the response-derived pieces (gated header reset hint,
/// classifier tokens, correlation id) come from the shared
/// [`UpstreamErrorRead`]; this lane resolves the Codex usage-limit body
/// hint (which wins over the header because it carries the 5-hour-cap reset
/// that Retry-After does not), builds the client body, emits the
/// upstream-failure WARN, and logs the full body once at debug level.
fn map_responses_upstream_error(
    provider_id: &str,
    auth_kind: &AuthKind,
    read: UpstreamErrorRead,
) -> Error {
    // A truncated body carries no parse and falls back to the header hint.
    let codex_hint = read
        .parsed()
        .map(ParsedErrorBody::value)
        .and_then(crate::openai_responses::response::codex_reset_hint);
    let retry_after = codex_hint.or(read.retry_after());
    // Client body + WARN excerpt: on a cap trip both collapse to the fixed
    // cap message, so the partial body never reaches the client or the WARN
    // line. A native `{"error":{...}}` envelope is carried RAW with its parse
    // so the ingress can surface the upstream message. Any other body is a
    // potential mantle (AWS) body and routes through the shared Bedrock
    // scrub, gated on shape rather than on a lifted token. The carried parse
    // is always the parse of the carried text.
    let (warn_excerpt, carried) = if read.hit_cap() {
        let capped = crate::http_client::body_cap_exceeded_message();
        (capped.clone(), CarriedBody::Replacement(capped))
    } else if read.is_native_envelope() && !read.needs_access_denied_scrub() {
        (read.upstream_log_text(), CarriedBody::Original)
    } else {
        let scrubbed = read.non_envelope_client_message();
        (read.non_envelope_log_text(), read.aws_carried(scrubbed))
    };
    crate::upstream_log::warn_upstream_failure(
        provider_id,
        read.status(),
        Some(auth_kind),
        &warn_excerpt,
        "openai-responses",
        read.is_rate_limit_logged_by_caller(),
    );
    debug_upstream_error_body(
        PROVIDER_KIND,
        provider_id,
        read.status(),
        &read.debug_body(),
    );
    read.into_error(provider_id, carried, retry_after)
}

#[cfg(test)]
pub(crate) mod scratch_jar_test_support;

#[cfg(test)]
#[path = "e2e_tests.rs"]
mod e2e_tests;

#[cfg(test)]
#[path = "redirect_tests.rs"]
mod redirect_tests;

#[cfg(all(test, unix))]
#[path = "cookie_path_isolation_tests.rs"]
mod cookie_path_isolation_tests;

#[cfg(test)]
#[path = "excerpt_tests.rs"]
mod excerpt_tests;

#[cfg(test)]
#[path = "parse_once_tests.rs"]
mod parse_once_tests;

#[cfg(test)]
#[path = "auth_wiring_tests.rs"]
mod auth_wiring_tests;

#[cfg(test)]
#[path = "header_merge_tests.rs"]
mod header_merge_tests;

#[cfg(test)]
#[path = "client_identity_wire_tests.rs"]
mod client_identity_wire_tests;

#[cfg(test)]
#[path = "lane_mapping_tests.rs"]
mod lane_mapping_tests;

#[cfg(test)]
#[path = "lane_tag_emission_tests.rs"]
mod lane_tag_emission_tests;

#[cfg(test)]
#[path = "reasoning_continuity_tests.rs"]
mod reasoning_continuity_tests;

#[cfg(test)]
#[path = "stream_terminal_tests.rs"]
mod stream_terminal_tests;

#[cfg(test)]
#[path = "whole_reply_tests.rs"]
mod whole_reply_tests;

#[cfg(test)]
#[path = "wire_tap_tests.rs"]
mod wire_tap_tests;

#[cfg(test)]
#[path = "output_item_gate_tests.rs"]
mod output_item_gate_tests;

#[cfg(test)]
#[path = "empty_optional_complete_tests.rs"]
mod empty_optional_complete_tests;

#[cfg(test)]
#[path = "conversation_identity_tests.rs"]
mod conversation_identity_tests;

#[cfg(test)]
#[path = "failed_event_tests.rs"]
mod failed_event_tests;
