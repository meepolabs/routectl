//! OpenAI Chat Completions ingress (`POST /v1/chat/completions`).
//!
//! The OpenAI dialect IS the canonical wire shape: the existing routectl
//! v0.3 server expected callers to POST a `ChatRequest`-shaped JSON body.
//! v0.4.0 keeps that exactly the same -- this adapter is a thin wrapper
//! that satisfies the `IngressAdapter` trait without changing semantics.
//!
//! v0.6.0 collapsed the per-dialect alias map into the top-level
//! `[aliases]` table, so this adapter no longer carries any state. The
//! ingress reads the `x-routectl-alias` header (when set) or passes
//! the wire `model` field through verbatim; the router does the
//! alias resolution.
//!
//! Streaming convention: OpenAI emits a sequence of bare `data: <json>`
//! frames followed by `data: [DONE]`. No named events.

use std::any::Any;
use std::collections::BTreeMap;

use axum::http::HeaderMap;
use routectl_core::wire_check::{EditKind, EditSite, IngressDialect};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ContentPart, Error, KnownContentPart, Message,
    MessageContent, OpenAiChatEnvelope, RefusalReason, Result, is_canonical_request_key,
    renders_unknowns,
};
use serde_json::{Map, Value};

use super::join_text_kept_apart;
use super::normalize_client_betas;
use super::openai_search::{HeldSources, holds_nothing, offer_search, take_searches};
use super::openai_tool_identity::ToolCallIdentity;
use super::{
    ErrorEnvelopeShape, IngressAdapter, IngressStreamState, RenderContext, ResponseEdits, SseEvent,
    StreamErrorClass, StreamRequestContext, read_alias_header,
    session_key::{first_session_header, resolve_session_key},
};
use super::{declare_max_completion_tokens_fold, normalize_max_completion_tokens};
use routectl_providers::openai_compat::{
    CHAT_CHUNK_KEYS, CHAT_CHUNK_MANAGED_KEYS, CHUNK_CHOICE_KEYS, COMPLETE_CHOICE_KEYS,
};

const DONE_SENTINEL: &str = "[DONE]";

#[derive(Debug, Default)]
pub struct OpenAiIngress;

#[derive(Debug, Default)]
pub struct OpenAiStreamState {
    /// Stable chat-completion id stamped on every chunk of the stream.
    /// Seeded from the first upstream chunk carrying a non-empty id, or
    /// minted `chatcmpl-<uuid>` when the upstream omits one, then held so
    /// all chunks share a single id -- a client keying on id sees one
    /// completion instead of a per-chunk collision on the empty string.
    synth_id: Option<String>,
    /// Stable unix-seconds creation stamp stamped on every chunk. Held
    /// across the stream for the same reason as `synth_id`: the canonical
    /// `ChatChunk` carries no `created`, and a strict SDK requires one
    /// consistent value on `ChatCompletionChunk`.
    created: Option<i64>,
    /// The upstream `system_fingerprint`, held from the chunk that carried
    /// it so every later chunk echoes it (the egress carries it only on
    /// first sighting or change).
    system_fingerprint: Option<String>,
    /// The tool-call identity each `(choice, index)` slot already sent, so
    /// later deltas omit it.
    tool_identity: ToolCallIdentity,
    /// The sources of the text sent so far, until the finish.
    sources: HeldSources,
}

impl IngressStreamState for OpenAiStreamState {
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl IngressAdapter for OpenAiIngress {
    fn id(&self) -> &'static str {
        "openai"
    }

    fn dialect(&self) -> IngressDialect {
        IngressDialect::Chat
    }

    fn error_envelope_shape(&self) -> ErrorEnvelopeShape {
        ErrorEnvelopeShape::OpenAi
    }

    fn parse_request(&self, headers: &HeaderMap, body: &[u8]) -> Result<ChatRequest> {
        // Materialize the wire body once, here, from the raw request
        // bytes. The pre-deserialization Value mutations below
        // (`reasoning_content` coalescing, `max_completion_tokens`
        // rename, `developer` role rewrite, `reasoning_effort` promotion,
        // `systemPrompt` alias promotion, unknown-field sweep) are
        // load-bearing forward-compat surface,
        // so this dialect stays Value-based -- neutral vs the prior
        // extractor-owned parse. A top-level syntax error surfaces as
        // `Error::Json` (the handler renders it as a 400 malformed body).
        let mut body: Value = serde_json::from_slice(body).map_err(Error::Json)?;
        // Trace-level ingress body for triage. Inherits the
        // parent span's `request_id` so a `grep request_id=<id>`
        // shows ingress -> outgoing -> upstream -> egress in one
        // pass. Gated by `tracing::Level::TRACE`; default `info`
        // level pays nothing. Honors ROUTECTL_LOG_REDACT_PROMPTS=1.
        routectl_core::trace_ingress_body("openai", &body);
        // Companion structural summary -- a single TRACE line of
        // stable, prompt-content-free fields the operator's
        // smart-heartbeat validator can grep without fighting the
        // 16 KB body cap. See StructuralSummary on field stability.
        routectl_core::trace_structural_summary("ingress", "ingress", "openai", &body);
        // Coalesce DeepSeek/vLLM-shape `reasoning_content` into
        // canonical `reasoning` on each message BEFORE serde
        // deserialization. Without this, opencode-style clients
        // echoing assistant `reasoning_content` on the wire have
        // their reasoning silently dropped (canonical `Message`
        // doesn't serde-alias to `reasoning_content`; aliasing was
        // explicitly rejected on the schema because NIM emits BOTH
        // keys with one null and serde would dup-fail). The
        // coalescer mirrors `merge_reasoning_keys` in
        // `openai_compat::response.rs` -- same prefer-non-null
        // semantics applied at parse time.
        let reasoning_keys = record_reasoning_keys(&body);
        coalesce_message_reasoning_keys(&mut body);
        // o-series / gpt-5+ clients send `max_completion_tokens`
        // instead of `max_tokens`. `is_canonical_request_key`
        // returns true for it (reserved.rs), so the forward-compat
        // sweep below leaves it in the body -- but `ChatRequest` has
        // no such field and no serde alias, so serde silently drops
        // it. Rename it to `max_tokens` here, before deserialization,
        // so the per-request token cap is never lost.
        let token_cap_fold = normalize_max_completion_tokens(&mut body);
        // o-series / gpt-5+ clients also send `role: "developer"` as
        // the system-voice successor. The canonical `Role` enum does
        // not include that variant so serde would 400. Rewrite it to
        // `role: "system"` here, before deserialization, so it then
        // flows through `lift_system_messages` normally.
        let developer_turns = normalize_developer_role(&mut body);
        // Vanilla OpenAI clients set thinking via a top-level
        // `reasoning_effort` string, not the canonical nested
        // `reasoning.effort`. `ChatRequest` has no such field and no
        // serde alias, so without this the key is swept into
        // `provider_extras`, merged verbatim into the egress body
        // (leaking a stray `reasoning_effort` that strict Anthropic-shape
        // upstreams reject), while `req.reasoning` stays None and thinking
        // is never composed. Promote it into `reasoning.effort` here, then
        // drop the top-level key so it never survives serde or the sweep.
        normalize_reasoning_effort(&mut body);
        // Cursor-style clients set the system prompt via a top-level
        // `systemPrompt` string. `ChatRequest` has no such field, and
        // `is_canonical_request_key` returns false for it, so without this
        // the key is swept into `provider_extras` and merged VERBATIM onto
        // the openai-compat wire: the prompt is ignored AND strict hosts
        // reject the request with `Unsupported parameter(s): systemPrompt`.
        // Promote it into canonical `system` and drop the alias key. Runs
        // before the sweep, so a non-string alias is rejected here rather
        // than silently forwarded.
        normalize_system_prompt_alias(&mut body)?;

        // Forward-compat sweep: pull every top-level key NOT on
        // `ChatRequest` into `provider_extras` so OpenAI clients
        // sending long-tail knobs (`service_tier`, `parallel_tool_calls`,
        // `prediction`, `audio`, `metadata`, future fields) don't lose
        // them at the ingress boundary. Mirrors the Anthropic ingress
        // sweep so both dialects forward unknown body fields verbatim
        // to the egress (which merges via `merge_provider_extras`).
        let extras = sweep_unknown_top_level_fields(&mut body);
        // Members a message does not model ride its carrier for a
        // same-dialect egress. Runs after every rewrite above that folds a
        // spelling into a modeled member (`reasoning_content` into
        // `reasoning`, `developer` into `system`), so a folded member is
        // never taken as an extra.
        let message_extras = split_raw_message_extras(&mut body);

        let mut req: ChatRequest = serde_json::from_value(body).map_err(|e| {
            Error::Validation(
                format!("openai ingress: invalid /v1/chat/completions body: {e}"),
                RefusalReason::Unparseable,
            )
        })?;
        attach_message_extras(&mut req, message_extras);
        declare_max_completion_tokens_fold(&mut req, token_cap_fold);
        reasoning_keys.apply(&mut req);
        // An assistant turn echoed back by a client may carry its
        // reasoning_details in Anthropic block vocabulary -- notably a
        // response routectl itself served through the Anthropic ingress.
        // The kind aliases handle the discriminator; this lands the
        // Anthropic `thinking` payload key on canonical `text`.
        routectl_core::normalize_reasoning_detail_payloads(&mut req);
        // The body's `anthropic_beta` is canonical here too; normalize it
        // exactly as the Anthropic ingress does so every beta-flag decision
        // downstream sees one trimmed flag per entry.
        let body_betas = std::mem::take(&mut req.anthropic_beta);
        req.anthropic_beta =
            normalize_client_betas("openai", body_betas.iter().map(String::as_str))?;
        // Merge swept extras into req.provider_extras (the body may
        // have already carried an explicit `provider_extras` object;
        // sweep keeps both -- the swept ones win on conflict because
        // they were the unknown fields that needed preservation).
        if !extras.is_empty() {
            merge_into_provider_extras(&mut req, extras);
        }
        // v0.6.0: alias resolution lives entirely in the router. The
        // ingress only honors the `x-routectl-alias` header override
        // (otherwise the wire `model` value passes through verbatim).
        if let Some(alias) = read_alias_header(headers) {
            req.model = alias;
        }
        offer_search(&mut req);
        // The leading run of Role::System messages is the system prompt:
        // lift it into `req.system` here at ingress so every egress reads
        // the same shape, joined with newlines. A later system message
        // stays at its index for the egress to place.
        let had_system = req.system.is_some();
        let client_message_count = req.messages.len();
        let lifted = super::lift_system_messages(&mut req);
        req.routectl_internal.chat_message_indices =
            client_message_indices(client_message_count, &lifted.indices);
        let lift_edits = system_lift_edits(had_system, &lifted);
        req.routectl_internal.declared_edits.extend(lift_edits);
        let role_edits = developer_role_edits(&developer_turns, &lifted);
        req.routectl_internal.declared_edits.extend(role_edits);
        // The ToolDef deserializer has already made each
        // `{type:"function", function:{...}}` tool a `ToolDef::Custom`,
        // carrying the members it does not type so the openai-compat
        // egress can send the client's value back; `ToolDef::Other` holds
        // only tool kinds routectl does not model. tool_choice stays the
        // client's value: each egress maps it to its own shape.

        // Stamp ingress provenance so downstream observability can
        // attribute the request to the OpenAI Chat Completions dialect.
        req.routectl_internal.provenance = routectl_core::RequestProvenance::OpenaiIngress;

        // Capture the INBOUND per-conversation key (allowlisted header
        // wins, then body `prompt_cache_key`). Read the body candidate from
        // `provider_extras` AFTER the merge above, so one read covers both
        // the swept key and a client that sent an explicit
        // `provider_extras: {prompt_cache_key: ...}` object. The extras copy
        // is left intact for the egress: this only ADDS the lift. Never
        // logged raw. Materialized into a local first because the extras
        // borrow would otherwise collide with assigning `routectl_internal`.
        let body_session_key = req
            .provider_extras
            .as_ref()
            .and_then(|extras| extras.get("prompt_cache_key"))
            .and_then(Value::as_str)
            .map(str::to_string);
        req.routectl_internal.inbound_session_key =
            resolve_session_key(first_session_header(headers), body_session_key.as_deref());
        Ok(req)
    }

    fn render_response(&self, resp: ChatResponse) -> Result<bytes::Bytes> {
        self.render_response_declared(
            resp,
            &RenderContext::default(),
            &mut ResponseEdits::default(),
        )
    }

    fn render_response_declared(
        &self,
        resp: ChatResponse,
        _ctx: &RenderContext,
        edits: &mut ResponseEdits,
    ) -> Result<bytes::Bytes> {
        crate::ingress::render_value_to_bytes(self.id(), render_openai_response_value(resp, edits)?)
    }

    fn new_stream_state(&self, _ctx: &StreamRequestContext) -> Box<dyn IngressStreamState> {
        Box::new(OpenAiStreamState::default())
    }

    /// Render one canonical `ChatChunk` as an OpenAI streaming SSE event.
    ///
    /// CONTRACT: an OpenAI-Chat stream opens with a single
    /// `delta.role="assistant"` chunk before any content, and every
    /// egress lane emits it exactly once. This renderer does not reorder
    /// or add chunks; the once-in-first-position guarantee is enforced
    /// upstream in each lane's SSE state machine (and pinned by the
    /// cross-lane opening-role-chunk test). It does edit tool calls: see
    /// `render_chunk_declared`.
    fn render_chunk(
        &self,
        chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
    ) -> Result<Vec<SseEvent>> {
        self.render_chunk_declared(chunk, state, &mut ResponseEdits::default())
    }

    fn render_chunk_declared(
        &self,
        mut chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
        edits: &mut ResponseEdits,
    ) -> Result<Vec<SseEvent>> {
        let state = openai_state_mut(state);
        let mut events = Vec::new();
        state.sources.take_from(&mut chunk);
        if chunk.choices.iter().any(|c| c.finish_reason.is_some())
            && let Some((own, sources)) = state.sources.release()
        {
            events.push(render_one_chunk(own, Some(sources), state, edits)?);
        }
        if !holds_nothing(&chunk) {
            events.push(render_one_chunk(chunk, None, state, edits)?);
        }
        Ok(events)
    }

    fn render_eos(&self, state: &mut dyn IngressStreamState) -> Vec<SseEvent> {
        // A reply can end without naming a finish.
        render_held_sources(openai_state_mut(state))
            .into_iter()
            .chain([SseEvent::unnamed(DONE_SENTINEL)])
            .collect()
    }

    fn render_error_eos(
        &self,
        state: &mut dyn IngressStreamState,
        error: &dyn std::fmt::Display,
        class: &StreamErrorClass,
    ) -> Vec<SseEvent> {
        // The caller in `handlers::ingress_handle` already strips
        // provider names, upstream bodies, and tokens before passing
        // `error`, but a second `sanitize_for_log_with_cap` pass here filters
        // control chars (CRLF, ANSI escapes, NULs) that would
        // otherwise break SSE wire framing or forge log lines on
        // downstream text-format subscribers. Defense in depth.
        let msg = routectl_core::sanitize_for_log_with_cap(
            &error.to_string(),
            crate::ingress::STREAM_ERROR_MESSAGE_CAP,
        );
        let payload = serde_json::json!({
            "error": {
                "type": class.openai_type,
                "code": class.openai_code,
                "message": msg,
            }
        });
        // OpenAI streaming clients consume `data: [DONE]` as the
        // universal stream terminator (success OR failure). The
        // preceding `error` chunk lets the SDK distinguish a clean
        // failure from a clean completion, so it stops the
        // suspected-truncation retry loop.
        // The sources of the text sent so far go first.
        render_held_sources(openai_state_mut(state))
            .into_iter()
            .chain([
                SseEvent::unnamed(payload.to_string()),
                SseEvent::unnamed(DONE_SENTINEL),
            ])
            .collect()
    }
}

/// The event of the sources still held when a stream ends.
fn render_held_sources(state: &mut OpenAiStreamState) -> Option<SseEvent> {
    let (own, sources) = state.sources.release()?;
    render_one_chunk(own, Some(sources), state, &mut ResponseEdits::default())
        .inspect_err(|e| tracing::warn!(error = %e, "openai ingress: sources not sent"))
        .ok()
}

/// One streamed chunk as its event, with `sources` on the delta of its choice.
fn render_one_chunk(
    chunk: ChatChunk,
    sources: Option<Vec<Value>>,
    state: &mut OpenAiStreamState,
    edits: &mut ResponseEdits,
) -> Result<SseEvent> {
    // No tool_use part dedup on the streaming path: the canonical
    // `ChunkDelta` has no `MessageContent::Parts` slot (`content` is
    // `Option<String>`, tool calls ride `tool_calls`), so a streamed
    // chunk can never carry a `tool_use` content block. Repeated
    // tool-call identity is a separate matter, handled below: lanes may
    // name a call's id, type and name on every delta, and an OpenAI SDK
    // appends each copy, so each is sent once per slot.
    //
    // Strip `matched_stop_sequence` before serializing: it is an
    // Anthropic-internal field (see `Choice.matched_stop_sequence`
    // docs) and OpenAI Chat-Completions clients do not expect it on
    // streaming chunks.
    let chunk = strip_matched_stop_sequence_from_chunk(chunk);
    // Normalize any non-spec upstream stop value to a valid OpenAI
    // finish_reason (see `map_openai_finish_reason`). OpenAI-out
    // only -- the Anthropic ingress keeps the raw stop_reason.
    let mut chunk = normalize_finish_reason_in_chunk(chunk, edits);
    state.tool_identity.emit_once(&mut chunk)?;
    if let Some(fp) = chunk
        .upstream_meta
        .as_ref()
        .and_then(|meta| meta.system_fingerprint().map(str::to_string))
    {
        state.system_fingerprint = Some(fp);
    }
    let mut value = serde_json::to_value(&chunk)
        .map_err(|e| Error::Internal(format!("openai ingress: serialize chunk: {e}")))?;
    let carries_unknowns = renders_unknowns(IngressDialect::Chat, chunk.upstream_meta.as_ref());
    if carries_unknowns && let Some(usage) = chunk.usage.as_ref() {
        merge_carried_usage_members(&mut value, &usage.extras);
    }
    rebuild_usage_details(&mut value, edits);
    // Stamp the OpenAI streaming envelope a strict SDK requires on
    // `ChatCompletionChunk`: `object:"chat.completion.chunk"`, a
    // stream-stable `id`, a `created` stamp (the canonical chunk
    // carries none), and the upstream `system_fingerprint` (null when
    // none was sent). The id and created are held on the stream state so
    // every chunk shares one value. OpenAI-dialect only -- the Anthropic
    // ingress renders chunks through its own module.
    apply_openai_chunk_envelope(&mut value, state, edits);
    if carries_unknowns
        && let Some(envelope) = chunk
            .upstream_meta
            .as_ref()
            .and_then(|meta| meta.openai_chat.as_ref())
    {
        merge_chunk_carriers(&mut value, envelope);
    }
    if let Some(sources) = sources
        && let Some(Value::Object(delta)) = value.pointer_mut("/choices/0/delta")
    {
        delta.insert("annotations".into(), Value::Array(sources));
    }
    let data = serde_json::to_string(&value)
        .map_err(|e| Error::Internal(format!("openai ingress: serialize chunk: {e}")))?;
    Ok(SseEvent::unnamed(data))
}

/// Build the OpenAI Chat-Completions wire `Value` for a canonical
/// `ChatResponse`. Kept separate from the trait `render_response` so the
/// dialect-specific render logic stays directly testable while the trait
/// method finishes with the single shared serialize.
fn render_openai_response_value(
    mut resp: ChatResponse,
    edits: &mut ResponseEdits,
) -> Result<Value> {
    let sources = take_searches(&mut resp);
    // OpenAI-side mirror of the Anthropic ingress's tool_use dedup
    // (see `strip_tool_use_parts_when_tool_calls_present`). Strip
    // duplicate `tool_use` content blocks before the bare serde so
    // OpenAI Chat-Completions clients see the tool call only on the
    // `tool_calls` channel they understand.
    let resp = strip_tool_use_parts_when_tool_calls_present(resp);
    // Strip `matched_stop_sequence` from every choice: it is an
    // Anthropic-internal field set by the egress to round-trip the
    // matched stop sequence back through the canonical layer to the
    // Anthropic ingress. OpenAI Chat-Completions clients do not
    // expect it and some SDKs error or forward it unexpectedly.
    let resp = strip_matched_stop_sequence_from_response(resp);
    // Normalize any non-spec upstream stop value to a valid OpenAI
    // finish_reason (see `map_openai_finish_reason`). OpenAI-out only:
    // the Anthropic ingress renders through its own module and keeps the
    // raw stop_reason claude-code depends on.
    let resp = normalize_finish_reason_in_response(resp, edits);
    let upstream_fingerprint = resp
        .upstream_meta
        .as_ref()
        .and_then(|meta| meta.system_fingerprint().map(str::to_string));
    let carries_unknowns = renders_unknowns(IngressDialect::Chat, resp.upstream_meta.as_ref());
    let resp = if carries_unknowns {
        resp
    } else {
        withhold_unknown_members(resp)
    };
    let mut value = serde_json::to_value(&resp)
        .map_err(|e| Error::Internal(format!("openai ingress: serialize response: {e}")))?;
    if carries_unknowns {
        merge_choice_carriers(&mut value, &resp);
    }
    if let Some(sources) = sources
        && let Some(Value::Object(message)) = value.pointer_mut("/choices/0/message")
    {
        message.insert("annotations".into(), sources);
    }
    echo_upstream_system_fingerprint(&mut value, upstream_fingerprint);
    // Surface Anthropic/Bedrock cache-read counts under the standard
    // OpenAI `usage.prompt_tokens_details.cached_tokens` field so an
    // OpenAI-shape cost tracker sees them. Canonical emits them only
    // under the Anthropic-vocabulary `cache_read_input_tokens`, which
    // OpenAI clients ignore. Additive: `cache_read_input_tokens`
    // stays present, and a response with no cache tokens gains no
    // `prompt_tokens_details` key. Lives in the OpenAI dialect, not
    // the canonical type, so the Anthropic ingress keeps its own
    // vocabulary.
    rebuild_usage_details(&mut value, edits);
    // Stamp the OpenAI Chat-Completions envelope literals a strict SDK
    // (openai-python) and dialect peers require: `object`, a non-empty
    // `id`, a non-zero `created`, and a (nullable) `system_fingerprint`.
    // Kept here at the OpenAI-dialect render boundary, not on the
    // dialect-neutral canonical `ChatResponse`, so the Anthropic ingress
    // keeps its own wire shape (hub-and-spoke).
    apply_openai_response_envelope(&mut value, edits);
    Ok(value)
}

/// `resp` without its unknown top-level and usage members, which canonical
/// serde would otherwise flatten onto the Chat body whatever dialect they
/// were parsed from. Text parts kept apart for a render of their own dialect
/// become the plain `content` string a Chat client gets for a text answer.
fn withhold_unknown_members(mut resp: ChatResponse) -> ChatResponse {
    resp.extras.clear();
    if let Some(usage) = resp.usage.as_mut() {
        usage.extras.clear();
    }
    join_text_kept_apart(&mut resp);
    resp
}

/// Merge each choice message's carried members, and each typed content
/// part's, onto the slot it serialized to in `value`. A member the slot
/// already has is never replaced, and a name the node types stays reserved
/// even when its typed value is absent.
fn merge_choice_carriers(value: &mut Value, resp: &ChatResponse) {
    let Some(slots) = value.get_mut("choices").and_then(Value::as_array_mut) else {
        return;
    };
    for (slot, choice) in slots.iter_mut().zip(&resp.choices) {
        if let Some(Value::Object(message)) = slot.get_mut("message") {
            merge_message_carriers(message, &choice.message);
        }
    }
    if let Some(envelope) = resp
        .upstream_meta
        .as_ref()
        .and_then(|meta| meta.openai_chat.as_ref())
    {
        merge_choice_members(value, &envelope.choice_members, &[&COMPLETE_CHOICE_KEYS]);
    }
}

/// Merge the chunk and choice members a chunk carried onto its stamped
/// body. A member the body already has is never replaced, and a name the
/// render owns (the same lists the parser leaves out of the members it
/// carries) stays reserved even when the body lacks it.
fn merge_chunk_carriers(value: &mut Value, envelope: &OpenAiChatEnvelope) {
    if let Some(chunk) = value.as_object_mut() {
        merge_unreserved_members(
            chunk,
            &envelope.members,
            &[&CHAT_CHUNK_KEYS, &CHAT_CHUNK_MANAGED_KEYS],
        );
    }
    merge_choice_members(value, &envelope.choice_members, &[&CHUNK_CHOICE_KEYS]);
}

/// Merge each choice's carried members onto the serialized choice with the
/// same `index`, under the same rule as [`merge_chunk_carriers`].
fn merge_choice_members(
    value: &mut Value,
    members: &BTreeMap<u32, Map<String, Value>>,
    reserved: &[&[&str]],
) {
    let Some(slots) = value.get_mut("choices").and_then(Value::as_array_mut) else {
        return;
    };
    for slot in slots.iter_mut().filter_map(Value::as_object_mut) {
        let carried = slot
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|index| u32::try_from(index).ok())
            .and_then(|index| members.get(&index));
        if let Some(carried) = carried {
            merge_unreserved_members(slot, carried, reserved);
        }
    }
}

fn merge_unreserved_members<'a>(
    target: &mut Map<String, Value>,
    carried: impl IntoIterator<Item = (&'a String, &'a Value)>,
    reserved: &[&[&str]],
) {
    merge_absent_members(
        target,
        carried
            .into_iter()
            .filter(|(key, _)| !reserved.iter().any(|list| list.contains(&key.as_str()))),
    );
}

fn merge_message_carriers(slot: &mut Map<String, Value>, message: &Message) {
    merge_absent_members(slot, message.forwardable_extras());
    let (MessageContent::Parts(parts), Some(Value::Array(part_slots))) =
        (&message.content, slot.get_mut("content"))
    else {
        return;
    };
    for (part_slot, part) in part_slots.iter_mut().zip(parts) {
        if let (ContentPart::Known(known), Value::Object(members)) = (part, part_slot) {
            merge_absent_members(members, known.forwardable_extras());
        }
    }
}

/// Merge the usage members a chunk carried onto its serialized `usage`,
/// never replacing a member already there.
fn merge_carried_usage_members(value: &mut Value, carried: &Map<String, Value>) {
    if let Some(Value::Object(usage)) = value.get_mut("usage") {
        merge_absent_members(usage, carried.iter());
    }
}

fn merge_absent_members<'a>(
    target: &mut Map<String, Value>,
    members: impl Iterator<Item = (&'a String, &'a Value)>,
) {
    for (key, value) in members {
        target.entry(key.clone()).or_insert_with(|| value.clone());
    }
}

/// Downcast the generic stream state to this dialect's concrete state.
/// Mirrors the Anthropic ingress's `anthropic_state_mut`.
fn openai_state_mut(s: &mut dyn IngressStreamState) -> &mut OpenAiStreamState {
    s.as_any_mut()
        .downcast_mut::<OpenAiStreamState>()
        .expect("OpenAiIngress::render_chunk got a non-OpenAI stream state")
}

/// Mint a `chatcmpl-<uuid>`-shaped id, matching the litellm convention an
/// OpenAI client expects when it uses the id as a dedup / correlation key.
fn synth_chat_id() -> String {
    format!("chatcmpl-{}", uuid::Uuid::new_v4().simple())
}

/// Current wall-clock time in unix seconds, the unit OpenAI's `created`
/// field uses. Falls back to 0 only if the system clock is before the
/// unix epoch (unreachable in practice).
fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Replace an empty / absent `id` with a freshly minted `chatcmpl-<uuid>`
/// so a bare canonical response (upstream omitted `id`, serializing as "")
/// cannot collide as a client dedup key. A non-empty upstream id is kept.
fn ensure_nonempty_id(obj: &mut Map<String, Value>) {
    let empty = obj
        .get("id")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty);
    if empty {
        obj.insert("id".into(), Value::from(synth_chat_id()));
    }
}

/// Replace an absent / zero `created` with the current unix-seconds stamp,
/// mirroring litellm minting a timestamp when the upstream omits it.
fn ensure_created(obj: &mut Map<String, Value>) {
    let absent = obj
        .get("created")
        .and_then(Value::as_i64)
        .is_none_or(|c| c <= 0);
    if absent {
        obj.insert("created".into(), Value::from(unix_now_secs()));
    }
}

/// Put the upstream `system_fingerprint` the egress carried on the
/// transport-internal meta back on the serialized body. It is the
/// upstream's own value, so the envelope stamp that follows sees it as
/// already present and declares nothing for it.
fn echo_upstream_system_fingerprint(value: &mut Value, fingerprint: Option<String>) {
    if let (Some(obj), Some(fp)) = (value.as_object_mut(), fingerprint) {
        obj.entry("system_fingerprint").or_insert(Value::from(fp));
    }
}

/// Stamp the OpenAI Chat-Completions envelope onto a serialized
/// `ChatResponse` body: `object:"chat.completion"`, a non-empty `id`, a
/// non-zero `created`, and a `system_fingerprint` (kept when the upstream
/// value is already on the body, else explicit `null` so the key a strict
/// SDK reads is always present).
fn apply_openai_response_envelope(value: &mut Value, edits: &mut ResponseEdits) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let before = obj.clone();
    obj.insert("object".into(), Value::from("chat.completion"));
    ensure_nonempty_id(obj);
    ensure_created(obj);
    obj.entry("system_fingerprint").or_insert(Value::Null);
    for (path, key) in RESPONSE_ENVELOPE_MEMBERS {
        match (before.get(key), obj.get(key)) {
            (None, Some(_)) => edits.declare(EditSite::ResponseEnvelopeStamp, path, EditKind::Add),
            (Some(old), Some(new)) if old != new => {
                edits.declare(EditSite::ResponseEnvelopeStamp, path, EditKind::Rewrite);
            }
            _ => {}
        }
    }
}

/// The members the complete-body envelope stamp may write, as (pointer,
/// key).
const RESPONSE_ENVELOPE_MEMBERS: [(&str, &str); 4] = [
    ("/object", "object"),
    ("/id", "id"),
    ("/created", "created"),
    ("/system_fingerprint", "system_fingerprint"),
];

/// The members the streaming envelope stamp writes on every chunk. `object`,
/// `id` and `created` replace whatever the upstream sent there;
/// `system_fingerprint` echoes the upstream value when one was carried.
const STREAM_ENVELOPE_PATHS: [&str; 4] = ["/object", "/id", "/created", STREAM_FINGERPRINT_PATH];

/// The stream envelope member that echoes a held upstream value: it is a
/// stamped member only while no upstream value is held.
const STREAM_FINGERPRINT_PATH: &str = "/system_fingerprint";

/// Stamp the OpenAI streaming envelope onto a serialized `ChatChunk` body:
/// `object:"chat.completion.chunk"`, a stream-stable `id`, a stream-stable
/// `created`, and the held upstream `system_fingerprint` (else `null`). The
/// id and created are
/// coordinated through `state` so every chunk of one stream shares a single
/// value (an SDK keying on either sees one completion, never a per-chunk
/// mint). The first non-empty upstream chunk id SEEDS the held id; once
/// set (seeded or minted), later chunk ids never overwrite it, so the
/// stream exposes one stable id end to end.
fn apply_openai_chunk_envelope(
    value: &mut Value,
    state: &mut OpenAiStreamState,
    edits: &mut ResponseEdits,
) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    let holds_upstream_fingerprint = state.system_fingerprint.is_some();
    for path in STREAM_ENVELOPE_PATHS {
        if holds_upstream_fingerprint && path == STREAM_FINGERPRINT_PATH {
            continue;
        }
        edits.declare(EditSite::StreamEnvelopeStamp, path, EditKind::Add);
        edits.declare(EditSite::StreamEnvelopeStamp, path, EditKind::Rewrite);
    }
    obj.insert("object".into(), Value::from("chat.completion.chunk"));

    let wire_id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let id = match state.synth_id.clone() {
        // Id already established for this stream (minted, or seeded from an
        // earlier chunk's wire id): keep emitting it. A later chunk's wire
        // id must NEVER overwrite it -- otherwise one stream would expose
        // two different completion ids to a client correlating chunks by id.
        Some(established) => established,
        // First id seen for the stream: seed from the wire id when this
        // chunk carries a non-empty one, else mint a synthetic id. Either
        // way the value is held and reused for every later chunk.
        None => {
            let seed = wire_id.unwrap_or_else(synth_chat_id);
            state.synth_id = Some(seed.clone());
            seed
        }
    };
    obj.insert("id".into(), Value::from(id));

    let created = match state.created {
        Some(c) => c,
        None => {
            let c = unix_now_secs();
            state.created = Some(c);
            c
        }
    };
    obj.insert("created".into(), Value::from(created));

    let fingerprint = state
        .system_fingerprint
        .clone()
        .map_or(Value::Null, Value::from);
    obj.insert("system_fingerprint".into(), fingerprint);
}

/// Pull every top-level body key NOT recognized as a canonical
/// `ChatRequest` field into a separate `Map` so the caller can stash
/// it in `provider_extras`. Mirrors `sweep_anthropic_extras` so the
/// two ingresses share the forward-compat property: a new OpenAI
/// top-level field (e.g. `service_tier`, `parallel_tool_calls`,
/// `prediction`, `audio`, future additions) reaches the egress
/// without a code edit and is forwarded verbatim by
/// `merge_provider_extras`.
fn sweep_unknown_top_level_fields(body: &mut Value) -> Map<String, Value> {
    let Some(obj) = body.as_object_mut() else {
        return Map::new();
    };
    let unknown_keys: Vec<String> = obj
        .keys()
        .filter(|k| !is_canonical_request_key(k))
        .cloned()
        .collect();
    let mut extras = Map::new();
    for k in unknown_keys {
        if let Some(v) = obj.remove(&k) {
            extras.insert(k, v);
        }
    }
    extras
}

/// Split the members a canonical message does not model out of each raw
/// message in `body`, one map per message. Empty when `messages` is not an
/// array.
fn split_raw_message_extras(body: &mut Value) -> Vec<Map<String, Value>> {
    body.get_mut("messages")
        .and_then(Value::as_array_mut)
        .map_or_else(Vec::new, |messages| {
            routectl_core::split_message_extras(messages)
        })
}

/// Store each split map on the message it came from. Leaves the message
/// buffer untouched when no message carried a member.
fn attach_message_extras(req: &mut ChatRequest, extras: Vec<Map<String, Value>>) {
    if extras.iter().all(Map::is_empty) {
        return;
    }
    let messages = std::sync::Arc::make_mut(&mut req.messages);
    for (message, members) in messages.iter_mut().zip(extras) {
        message.extras = members;
    }
}

/// Merge swept extras into `req.provider_extras`. Preserves any
/// existing `provider_extras` object the caller sent explicitly;
/// swept-unknown fields take precedence on key conflict because
/// they're the ones a future serde update would otherwise drop.
fn merge_into_provider_extras(req: &mut ChatRequest, swept: Map<String, Value>) {
    if swept.is_empty() {
        return;
    }
    let mut combined = match req.provider_extras.take() {
        Some(Value::Object(existing)) => existing,
        _ => Map::new(),
    };
    for (k, v) in swept {
        combined.insert(k, v);
    }
    req.provider_extras = Some(Value::Object(combined));
}

/// Coalesce `reasoning_content` into `reasoning` on each message
/// before serde deserialization. Mirrors the response-side
/// `merge_reasoning_keys`: DeepSeek-style upstreams carry the text
/// under `reasoning_content`, but canonical `Message.reasoning` is
/// the only string slot.
///
/// The edits lifting the leading system-role messages makes to a Chat body,
/// once the egress sends the lifted prompt back as the leading system
/// message: the first moves to the front, later ones fold into it. `lifted`
/// names the messages the lift took, by their pre-lift index; a system
/// message it kept in place, leading or later, is not an edit. A body that also sent a top-level `system`
/// (`had_system`) is not a Chat Completions shape and declares nothing, so
/// any difference it makes stays visible.
pub(super) fn system_lift_edits(
    had_system: bool,
    lifted: &super::LiftedSystem,
) -> Vec<routectl_core::wire_check::DeclaredEdit> {
    use std::borrow::Cow;

    use routectl_core::wire_check::DeclaredEdit;

    if had_system {
        return Vec::new();
    }
    let Some((&first, rest)) = lifted.indices.split_first() else {
        return Vec::new();
    };
    let has_rest = !rest.is_empty();
    let reshaped = !has_rest && !lifted.first_was_text;
    let mut edits = Vec::new();
    let mut declare = |path: Cow<'static, str>, kind: EditKind| {
        if let Ok(edit) = DeclaredEdit::new(EditSite::SystemMessageLift, path, kind) {
            edits.push(edit);
        }
    };
    match (first, has_rest) {
        (0, false) if reshaped => declare("/messages/0/content".into(), EditKind::Rewrite),
        (0, false) => {}
        (0, true) => declare("/messages/0/content".into(), EditKind::Rewrite),
        _ => {
            declare("/messages/0".into(), EditKind::Add);
            declare(format!("/messages/{first}").into(), EditKind::Remove);
        }
    }
    for j in rest {
        declare(format!("/messages/{j}").into(), EditKind::Remove);
    }
    edits
}

/// The client's index of each message left after the system lift removed
/// the `lifted` ones (ascending) from `count` client messages.
fn client_message_indices(count: usize, lifted: &[usize]) -> Vec<usize> {
    let mut lifted = lifted.iter().peekable();
    (0..count)
        .filter(|index| lifted.next_if_eq(&index).is_none())
        .collect()
}

/// The client's reasoning spelling on each message, read off the raw
/// messages before [`coalesce_message_reasoning_keys`] folds it away.
#[derive(Debug, Default)]
struct ReasoningKeyRecord {
    /// One entry per client message; empty when no assistant turn carried
    /// non-null reasoning.
    keys: Vec<Option<routectl_core::ChatReasoningKey>>,
    /// Client indices of the assistant turns whose two keys disagree.
    conflicts: Vec<usize>,
}

impl ReasoningKeyRecord {
    /// Store the record on `req` and declare each turn whose
    /// `reasoning_content` value the coalesce discarded: canonical carries
    /// the `reasoning` value under both names from here on.
    fn apply(self, req: &mut ChatRequest) {
        use routectl_core::wire_check::DeclaredEdit;

        let internal = &mut req.routectl_internal;
        internal.chat_reasoning_keys = self.keys;
        internal.chat_reasoning_value_conflict = !self.conflicts.is_empty();
        for index in self.conflicts {
            if let Ok(edit) = DeclaredEdit::new(
                EditSite::HistoryReasoningRename,
                format!("/messages/{index}/reasoning_content"),
                EditKind::Rewrite,
            ) {
                internal.declared_edits.push(edit);
            }
        }
    }
}

/// The reasoning key of each assistant turn carrying non-null reasoning,
/// by client index, and every assistant turn carrying both keys with
/// different values.
fn record_reasoning_keys(body: &Value) -> ReasoningKeyRecord {
    use routectl_core::ChatReasoningKey;

    let mut record = ReasoningKeyRecord::default();
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return record;
    };
    let mut keys = Vec::with_capacity(messages.len());
    for (index, msg) in messages.iter().enumerate() {
        let present = |key: &str| msg.get(key).filter(|v| !v.is_null());
        let is_assistant = msg.get("role").and_then(Value::as_str) == Some("assistant");
        let key = match (present("reasoning"), present("reasoning_content")) {
            _ if !is_assistant => None,
            (Some(r), Some(rc)) => {
                if r != rc {
                    record.conflicts.push(index);
                }
                Some(ChatReasoningKey::Both)
            }
            (Some(_), None) => Some(ChatReasoningKey::Reasoning),
            (None, Some(_)) => Some(ChatReasoningKey::ReasoningContent),
            (None, None) => None,
        };
        keys.push(key);
    }
    if keys.iter().any(Option::is_some) {
        record.keys = keys;
    }
    record
}

/// Prefer-non-null: keep non-null `reasoning`; else promote non-null
/// `reasoning_content`; else drop both. Coalescing here (vs. a serde
/// alias) handles NIM's both-keys-one-null shape that would
/// deserialize-fail with "duplicate field reasoning".
fn coalesce_message_reasoning_keys(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(|v| v.as_array_mut()) else {
        return;
    };
    for msg in messages.iter_mut() {
        let Some(obj) = msg.as_object_mut() else {
            continue;
        };
        let rc = obj.remove("reasoning_content");
        let r_is_null = obj.get("reasoning").is_none_or(serde_json::Value::is_null);
        if r_is_null {
            match rc {
                Some(v) if !v.is_null() => {
                    obj.insert("reasoning".into(), v);
                }
                _ => {
                    obj.remove("reasoning");
                }
            }
        }
    }
}

/// Rewrite `role: "developer"` to `role: "system"` on each message
/// before serde deserialization. The o-series / gpt-5+ system-voice
/// successor role is not a canonical `Role` variant; renaming it here
/// means the message then flows through `lift_system_messages` like any
/// system message. No other role values are touched. Returns the indices it rewrote.
fn normalize_developer_role(body: &mut Value) -> Vec<usize> {
    let Some(messages) = body.get_mut("messages").and_then(|v| v.as_array_mut()) else {
        return Vec::new();
    };
    let mut rewritten = Vec::new();
    for (index, msg) in messages.iter_mut().enumerate() {
        let Some(obj) = msg.as_object_mut() else {
            continue;
        };
        if obj.get("role").and_then(|v| v.as_str()) == Some("developer") {
            obj.insert("role".into(), Value::String("system".into()));
            rewritten.push(index);
        }
    }
    rewritten
}

/// The role rewrite of each developer-role message the lift kept in place:
/// it reaches the egress as a `system` message.
fn developer_role_edits(
    developer_turns: &[usize],
    lifted: &super::LiftedSystem,
) -> Vec<routectl_core::wire_check::DeclaredEdit> {
    use routectl_core::wire_check::DeclaredEdit;

    developer_turns
        .iter()
        .filter(|index| lifted.indices.binary_search(index).is_err())
        .filter_map(|index| {
            DeclaredEdit::new(
                EditSite::SystemMessageLift,
                format!("/messages/{index}/role"),
                EditKind::Rewrite,
            )
            .ok()
        })
        .collect()
}

/// Promote the top-level OpenAI `reasoning_effort` string into the
/// canonical `reasoning.effort` field before serde deserialization,
/// then remove the top-level key.
///
/// Rules (mirror `normalize_max_completion_tokens`, where the explicit
/// canonical key wins):
/// - No `reasoning_effort`, or it is not a string: no-op.
/// - `reasoning` absent: create `{"effort": <reasoning_effort>}`.
/// - `reasoning` present without `effort`: fill its `effort`, leaving
///   sibling fields (`max_tokens`, `exclude`, `enabled`) untouched.
/// - `reasoning.effort` already set: the explicit nested value wins;
///   just drop `reasoning_effort`.
fn normalize_reasoning_effort(body: &mut Value) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if !obj.get("reasoning_effort").is_some_and(Value::is_string) {
        // Leave a non-string `reasoning_effort` in place so the sweep
        // forwards it verbatim and serde surfaces any shape error.
        return;
    }
    let effort = obj.remove("reasoning_effort");
    if let Some(Value::Object(reasoning)) = obj.get_mut("reasoning") {
        reasoning.entry("effort").or_insert_with(|| {
            effort.expect("reasoning_effort confirmed present as a string above")
        });
    } else {
        let mut reasoning = Map::new();
        reasoning.insert(
            "effort".into(),
            effort.expect("reasoning_effort confirmed present as a string above"),
        );
        obj.insert("reasoning".into(), Value::Object(reasoning));
    }
}

/// Promote the Cursor-style top-level `systemPrompt` string into the
/// canonical `system` field before serde deserialization, and drop the
/// alias key unconditionally so it can never reach a strict host verbatim.
///
/// ADMISSION RULE for any future alias arm: a top-level key is promoted
/// to canonical `system` iff it is a well-known system-prompt alias
/// carrying a flat string that maps 1:1 to `req.system` with zero
/// semantic translation. Anything needing translation, or any key that
/// also carries transcript meaning in its own dialect, stays out. In
/// particular `instructions` is NOT admitted: it is a real
/// Responses-dialect field, so honoring it here would make a Responses
/// body posted to `/v1/chat/completions` silently half-work (system
/// lifted, `input` ignored) instead of failing loudly.
///
/// Rules (the alias key is removed UNCONDITIONALLY, for every value
/// type, before any promotion decision -- the sweep strips unknown keys
/// from the body before serde runs, so anything left here lands in
/// `provider_extras` and is merged verbatim onto the openai-compat wire):
/// - No `systemPrompt`: no-op.
/// - String alias, `system` absent: the alias becomes canonical `system`.
/// - String alias, `system` present: the explicit canonical value wins.
/// - Non-string alias: rejected with `Error::Validation`. Silently
///   dropping a system prompt is the failure this normalizer exists to
///   prevent, so a shape this ingress cannot map is a local 400.
///
/// `role: "system"` / `role: "developer"` messages are untouched here:
/// they append to whatever this leaves behind via `lift_system_messages`.
fn normalize_system_prompt_alias(body: &mut Value) -> Result<()> {
    let Some(obj) = body.as_object_mut() else {
        return Ok(());
    };
    let Some(alias) = obj.remove("systemPrompt") else {
        return Ok(());
    };
    if !alias.is_string() {
        return Err(Error::Validation(
            "openai ingress: `systemPrompt` must be a string".into(),
            RefusalReason::FieldType,
        ));
    }
    // Never log the prompt content -- the alias name alone is enough to
    // explain the shape change during triage. A successful compatibility
    // normalization is not a warning.
    if obj.contains_key("system") {
        tracing::debug!(
            alias = "systemPrompt",
            "openai ingress: dropped system-prompt alias in favor of explicit canonical system"
        );
    } else {
        obj.insert("system".into(), alias);
        tracing::debug!(
            alias = "systemPrompt",
            "openai ingress: promoted system-prompt alias to canonical system"
        );
    }
    Ok(())
}

/// This is an Anthropic-internal field set by the egress to thread the
/// matched stop sequence back to the Anthropic ingress via the canonical
/// layer. OpenAI Chat-Completions clients do not expect it and some SDKs
/// error or forward it unexpectedly to callers.
fn strip_matched_stop_sequence_from_response(mut resp: ChatResponse) -> ChatResponse {
    for choice in &mut resp.choices {
        choice.matched_stop_sequence = None;
    }
    resp
}

/// Strip `matched_stop_sequence` from every `ChunkChoice` in a `ChatChunk`.
/// Same rationale as `strip_matched_stop_sequence_from_response`: OpenAI
/// streaming clients do not expect this Anthropic-internal field.
fn strip_matched_stop_sequence_from_chunk(mut chunk: ChatChunk) -> ChatChunk {
    for choice in &mut chunk.choices {
        choice.matched_stop_sequence = None;
    }
    chunk
}

/// The `finish_reason` values an OpenAI Chat-Completions client accepts.
/// Any canonical stop value outside this set is non-spec on the
/// OpenAI-out wire and no OpenAI SDK expects it.
const OPENAI_VALID_FINISH_REASONS: &[&str] = &[
    "stop",
    "length",
    "tool_calls",
    "content_filter",
    "function_call",
];

/// Map a canonical stop value to a valid OpenAI `finish_reason` for the
/// OpenAI-out render.
///
/// The canonical `finish_reason` carries upstream stop reasons verbatim
/// when they have no OpenAI overlap: Anthropic `refusal` / `pause_turn` /
/// `model_context_window_exceeded` and Bedrock Converse
/// `guardrail_intervened` / `content_filtered` all reach this render raw.
/// Emitting them as `finish_reason` surfaces a value no OpenAI SDK
/// recognizes. Normalize them here, at the OpenAI-dialect render seam,
/// so the Anthropic ingress keeps the raw stop_reason claude-code needs.
///
/// Returns `Some(mapped)` only when a rewrite is required; an
/// already-valid value returns `None` and is left untouched.
///
/// Mapping:
///   `refusal` / `guardrail_intervened` / `content_filtered` -> `content_filter`
///   `model_context_window_exceeded`                         -> `length`
///   any other non-spec value (`pause_turn`, unknown)        -> `stop`
fn map_openai_finish_reason(reason: &str) -> Option<&'static str> {
    if OPENAI_VALID_FINISH_REASONS.contains(&reason) {
        return None;
    }
    Some(match reason {
        "refusal" | "guardrail_intervened" | "content_filtered" => "content_filter",
        "model_context_window_exceeded" => "length",
        _ => "stop",
    })
}

/// Rewrite every non-spec `Choice.finish_reason` in a `ChatResponse` to a
/// valid OpenAI value via `map_openai_finish_reason`. Already-valid
/// values pass through untouched.
fn normalize_finish_reason_in_response(
    mut resp: ChatResponse,
    edits: &mut ResponseEdits,
) -> ChatResponse {
    for choice in &mut resp.choices {
        if let Some(reason) = choice.finish_reason.as_deref()
            && let Some(mapped) = map_openai_finish_reason(reason)
        {
            declare_finish_reason_rewrite(edits);
            choice.finish_reason = Some(mapped.to_string());
        }
    }
    resp
}

/// Rewrite every non-spec `ChunkChoice.finish_reason` in a `ChatChunk` to
/// a valid OpenAI value. Streaming analog of
/// `normalize_finish_reason_in_response`.
fn normalize_finish_reason_in_chunk(mut chunk: ChatChunk, edits: &mut ResponseEdits) -> ChatChunk {
    for choice in &mut chunk.choices {
        if let Some(reason) = choice.finish_reason.as_deref()
            && let Some(mapped) = map_openai_finish_reason(reason)
        {
            declare_finish_reason_rewrite(edits);
            choice.finish_reason = Some(mapped.to_string());
        }
    }
    chunk
}

fn declare_finish_reason_rewrite(edits: &mut ResponseEdits) {
    edits.declare(
        EditSite::FinishReasonRewrite,
        "/choices/*/finish_reason",
        EditKind::Rewrite,
    );
}

/// One leaf of a Chat usage details object the render rebuilds from a
/// canonical count: the count's canonical name, the leaf's name, and the
/// site that declares the change.
struct DetailLeaf {
    canonical: &'static str,
    leaf: &'static str,
    site: EditSite,
}

/// A Chat usage details object and the canonical counts it carries.
struct DetailsBag {
    name: &'static str,
    path: &'static str,
    leaves: &'static [(DetailLeaf, &'static str)],
}

const PROMPT_TOKENS_DETAILS: DetailsBag = DetailsBag {
    name: "prompt_tokens_details",
    path: "/usage/prompt_tokens_details",
    leaves: &[
        (
            DetailLeaf {
                canonical: "cache_read_input_tokens",
                leaf: "cached_tokens",
                site: EditSite::CachedTokensAdd,
            },
            "/usage/prompt_tokens_details/cached_tokens",
        ),
        (
            DetailLeaf {
                canonical: "cache_creation_input_tokens",
                leaf: "cache_write_tokens",
                site: EditSite::UsageDetailsRebuild,
            },
            "/usage/prompt_tokens_details/cache_write_tokens",
        ),
    ],
};

const COMPLETION_TOKENS_DETAILS: DetailsBag = DetailsBag {
    name: "completion_tokens_details",
    path: "/usage/completion_tokens_details",
    leaves: &[(
        DetailLeaf {
            canonical: "reasoning_tokens",
            leaf: "reasoning_tokens",
            site: EditSite::UsageDetailsRebuild,
        },
        "/usage/completion_tokens_details/reasoning_tokens",
    )],
};

/// Rebuild the Chat `usage` details objects on a serialized response body
/// or chunk from its canonical counts: `prompt_tokens_details` takes
/// `cached_tokens` and `cache_write_tokens`, `completion_tokens_details`
/// takes `reasoning_tokens`. A canonical count replaces a carried leaf of
/// the same name, and the carried object's other members stay. An object
/// with a nonzero member is kept whole, its zeros included; one whose
/// members are all zero is left out. The canonical counts stay at the top
/// level of `usage`, in the vocabulary the other dialects read.
fn rebuild_usage_details(value: &mut Value, edits: &mut ResponseEdits) {
    let Some(usage) = value.get_mut("usage").and_then(Value::as_object_mut) else {
        return;
    };
    for bag in [&PROMPT_TOKENS_DETAILS, &COMPLETION_TOKENS_DETAILS] {
        rebuild_details_bag(usage, bag, edits);
    }
}

fn rebuild_details_bag(
    usage: &mut Map<String, Value>,
    bag: &DetailsBag,
    edits: &mut ResponseEdits,
) {
    let carried = match usage.remove(bag.name) {
        Some(Value::Object(carried)) => Some(carried),
        Some(other) => {
            usage.insert(bag.name.to_owned(), other);
            return;
        }
        None => None,
    };
    let mut rebuilt = Map::new();
    for (leaf, _) in bag.leaves {
        if let Some(count) = usage.get(leaf.canonical).and_then(Value::as_u64) {
            rebuilt.insert(leaf.leaf.to_owned(), Value::from(count));
        }
    }
    if let Some(carried) = carried.as_ref() {
        merge_absent_members(&mut rebuilt, carried.iter());
    }
    let kept = has_nonzero_member(&rebuilt);
    declare_details_rebuild(bag, carried.as_ref(), kept.then_some(&rebuilt), edits);
    if kept {
        usage.insert(bag.name.to_owned(), Value::Object(rebuilt));
    }
}

/// True when some member of `bag` is anything but the number zero.
fn has_nonzero_member(bag: &Map<String, Value>) -> bool {
    bag.values().any(|v| v.as_f64() != Some(0.0))
}

/// Declare how the client's details object differs from the carried one.
fn declare_details_rebuild(
    bag: &DetailsBag,
    carried: Option<&Map<String, Value>>,
    rebuilt: Option<&Map<String, Value>>,
    edits: &mut ResponseEdits,
) {
    match (carried, rebuilt) {
        (None, None) => {}
        (Some(_), None) => edits.declare(EditSite::UsageDetailsRebuild, bag.path, EditKind::Remove),
        (None, Some(rebuilt)) => {
            for (leaf, _) in bag.leaves {
                if rebuilt.contains_key(leaf.leaf) {
                    edits.declare(leaf.site, bag.path, EditKind::Add);
                }
            }
        }
        (Some(carried), Some(rebuilt)) => {
            for (leaf, path) in bag.leaves {
                let kind = match (carried.get(leaf.leaf), rebuilt.get(leaf.leaf)) {
                    (None, Some(_)) => EditKind::Add,
                    (Some(was), Some(now)) if was != now => EditKind::Rewrite,
                    _ => continue,
                };
                edits.declare(leaf.site, path, kind);
            }
        }
    }
}

/// Strip duplicate `tool_use` content blocks from any assistant choice
/// that also carries a non-empty `tool_calls`.
///
/// The Anthropic-shape egresses (anthropic-api, bedrock-converse,
/// openai-responses) populate BOTH the canonical `tool_calls` field AND
/// a `ContentPart::ToolUse` part for the same upstream tool call, so a
/// bare serde of the canonical response would emit the call twice: once
/// in `tool_calls` (the channel OpenAI clients read) and once as a
/// `tool_use` content block. OpenAI Chat-Completions clients do not
/// understand `tool_use` blocks on assistant messages -- many SDKs choke
/// or silently drop the sibling text when they see one.
///
/// This is the OpenAI-side mirror of the Anthropic ingress's
/// `parts_tool_use_ids` dedup (render.rs ~183), run in reverse: there,
/// the `parts` ToolUse wins because it carries `cache_control`; here,
/// `tool_calls` wins because it is the OpenAI-native channel and the
/// `tool_use` part is the unrenderable duplicate. We strip the ToolUse
/// parts and leave `tool_calls` untouched.
///
/// After the strip, the surviving content collapses the same way
/// `select_message_content` (openai_responses/response.rs) builds it:
/// text with no carried member -> a `content` string; nothing left -> `content: null`
/// (OpenAI's shape for an assistant turn that is purely tool calls); any
/// non-text part remaining -> keep the parts array verbatim.
fn strip_tool_use_parts_when_tool_calls_present(mut resp: ChatResponse) -> ChatResponse {
    for choice in &mut resp.choices {
        let has_tool_calls = choice
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|tcs| !tcs.is_empty());
        if !has_tool_calls {
            continue;
        }
        let MessageContent::Parts(parts) = &choice.message.content else {
            continue;
        };
        if !parts.iter().any(is_tool_use_part) {
            continue;
        }
        let remaining: Vec<ContentPart> = parts
            .iter()
            .filter(|p| !is_tool_use_part(p))
            .cloned()
            .collect();
        choice.message.content = collapse_after_tool_use_strip(remaining);
    }
    resp
}

/// True for a `tool_use` content block in either shape: the typed
/// `KnownContentPart::ToolUse`, or the forward-compat `ContentPart::Other`
/// whose `type` discriminant is `"tool_use"` (the variant a future
/// tool_use sub-field would deserialize into). Mirrors the dual-shape
/// scan in the Anthropic ingress dedup.
fn is_tool_use_part(part: &ContentPart) -> bool {
    match part {
        ContentPart::Known(KnownContentPart::ToolUse { .. }) => true,
        ContentPart::Other { type_tag, .. } => type_tag == "tool_use",
        _ => false,
    }
}

/// Collapse the content parts left after stripping tool_use blocks into
/// the shape an OpenAI client expects: `null` when nothing meaningful
/// remains, a plain text string when only text parts without carried
/// members survive, otherwise the parts array verbatim. Matches
/// `select_message_content`'s convention: a flat string has nowhere to keep
/// a part's members.
fn collapse_after_tool_use_strip(parts: Vec<ContentPart>) -> MessageContent {
    if parts.is_empty() {
        return MessageContent::Null;
    }
    let only_plain_text = parts.iter().all(|p| {
        matches!(
            p,
            ContentPart::Known(KnownContentPart::Text { extras, .. }) if extras.is_empty()
        )
    });
    if !only_plain_text {
        return MessageContent::Parts(parts);
    }
    let text = parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Known(KnownContentPart::Text { text, .. }) => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    MessageContent::Text(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingress::STREAM_ERROR_TYPE;
    use routectl_core::{
        Choice, ChunkChoice, ChunkDelta, Message, MessageContent, ReasoningConfig,
        ReasoningDetailKind, Role, SystemContent, UpstreamMeta, Usage, UsageDelta,
    };
    use serde_json::json;

    #[test]
    fn body_anthropic_beta_is_split_trimmed_and_deduplicated() {
        let body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "anthropic_beta": [" flag-a ", "flag-b,flag-a", ""]
        });

        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        assert_eq!(req.anthropic_beta, vec!["flag-a", "flag-b"]);
    }

    #[test]
    fn body_anthropic_beta_over_the_cap_is_a_validation_error() {
        let flags: Vec<String> = (0..=super::super::MAX_CLIENT_BETA_FLAGS)
            .map(|i| format!("f-{i}"))
            .collect();
        let body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "anthropic_beta": flags
        });

        let err = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap_err();

        assert!(matches!(err, Error::Validation(..)), "{err:?}");
    }

    #[test]
    fn parse_request_accepts_canonical_body() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(req.model, "gpt-4o");
        assert_eq!(req.stream, Some(true));
    }

    #[test]
    fn parse_request_stamps_openai_provenance() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(
            req.routectl_internal.provenance,
            routectl_core::RequestProvenance::OpenaiIngress,
        );
    }

    #[test]
    fn parse_request_with_reasoning_config_round_trips() {
        let body = json!({
            "model": "openai/o3",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning": {"effort": "high"}
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(req.reasoning.unwrap().effort.as_deref(), Some("high"));
        // The unused-import lint catches accidental dead deps.
        let _ = ReasoningConfig::default();
        let _ = ReasoningDetailKind::Text;
    }

    #[test]
    fn parse_request_rejects_malformed_body() {
        let body = json!({"this": "is not a chat request"});
        let err = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap_err();
        assert!(matches!(err, Error::Validation(..)));
        assert_eq!(
            err.refusal_reason(),
            Some(routectl_core::RefusalReason::Unparseable)
        );
    }

    #[test]
    fn render_chunk_emits_single_unnamed_data_frame() {
        let chunk = ChatChunk {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("hello".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let events = OpenAiIngress.render_chunk(chunk, state.as_mut()).unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].event.is_none());
        assert!(events[0].data.contains("\"content\":\"hello\""));
    }

    /// Ingress-layer serialization pin: the OpenAI ingress renders
    /// `chunk.model` verbatim into each streaming frame. The relabel
    /// itself happens upstream in the router (which rewrites `chunk.model`
    /// to the client's requested alias). This test proves only that
    /// whatever label the chunk carries is passed through unchanged into
    /// the serialized body; router-integration coverage lives in
    /// tests/router.rs and src/router.rs.
    #[test]
    fn render_chunk_surfaces_rewritten_chunk_model_label() {
        // Arrange: a chunk stamped with a client-visible label.
        let chunk = ChatChunk {
            id: "chatcmpl-1".into(),
            model: "public-label".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("hello".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let events = OpenAiIngress.render_chunk(chunk, state.as_mut()).unwrap();

        // Assert: the serialized frame carries the canonical chunk.model.
        assert_eq!(events.len(), 1);
        let payload: Value = serde_json::from_str(&events[0].data).unwrap();
        assert_eq!(payload["model"], "public-label");
    }

    #[test]
    fn render_eos_emits_done_sentinel() {
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let events = OpenAiIngress.render_eos(state.as_mut());
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "[DONE]");
        assert!(events[0].event.is_none());
    }

    /// Mid-stream upstream failure on the OpenAI ingress: the adapter
    /// must emit a clean FAILURE terminator pair (one `data:
    /// {"error":...}` chunk followed by one `data: [DONE]` chunk) so
    /// SDK consumers (Claude Code SDK, OpenAI SDK) see a clean failure
    /// rather than network truncation. `[DONE]` is the OpenAI
    /// universal stream terminator; without it, SDKs treat the close
    /// as a truncation and retry.
    #[test]
    fn render_error_eos_returns_openai_error_chunk_then_done() {
        // Arrange
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let error_msg = "upstream stream error (HTTP 529)";
        let class =
            StreamErrorClass::from_error(&routectl_core::Error::Streaming("render failure".into()));

        // Act
        let events = OpenAiIngress.render_error_eos(state.as_mut(), &error_msg, &class);

        // Assert
        // Two events: error chunk + [DONE].
        assert_eq!(events.len(), 2, "expected error chunk + [DONE]");
        // First: bare `data: <json>` chunk with the error envelope.
        assert!(
            events[0].event.is_none(),
            "OpenAI emits unnamed (bare data:) frames"
        );
        let payload: Value = serde_json::from_str(&events[0].data).unwrap();
        assert_eq!(payload["error"]["type"], STREAM_ERROR_TYPE);
        assert!(
            payload["error"]["message"]
                .as_str()
                .unwrap()
                .contains("upstream stream error")
        );
        // Second: the universal `[DONE]` terminator.
        assert!(events[1].event.is_none());
        assert_eq!(events[1].data, "[DONE]");
    }

    /// Layer D: a 503/529 upstream stream error must carry
    /// `overloaded_error` on the OpenAI terminal error chunk so stream
    /// and non-stream classification agree; a present upstream type is
    /// preferred over the status-derived guess.
    #[test]
    fn render_error_eos_openai_emits_overloaded_for_529() {
        // Arrange
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let err = routectl_core::Error::upstream("p", 529, "overloaded");
        let class = StreamErrorClass::from_error(&err);

        // Act
        let events = OpenAiIngress.render_error_eos(state.as_mut(), &"boom", &class);

        // Assert
        let payload: Value = serde_json::from_str(&events[0].data).unwrap();
        assert_eq!(payload["error"]["type"], "overloaded_error");
    }

    /// Layer D: when the upstream supplied its own classifier, the
    /// OpenAI terminal error chunk surfaces it verbatim on type/code.
    #[test]
    fn render_error_eos_openai_prefers_upstream_type_and_code() {
        // Arrange
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let err = routectl_core::Error::upstream_full(
            "p",
            429,
            "rate limited",
            None,
            Some("rate_limit_exceeded".into()),
            Some("rate_limited".into()),
        );
        let class = StreamErrorClass::from_error(&err);

        // Act
        let events = OpenAiIngress.render_error_eos(state.as_mut(), &"boom", &class);

        // Assert
        let payload: Value = serde_json::from_str(&events[0].data).unwrap();
        assert_eq!(payload["error"]["type"], "rate_limit_exceeded");
        assert_eq!(payload["error"]["code"], "rate_limited");
    }

    /// Belt-and-suspenders sanitization. Even though the caller in
    /// `handlers::ingress_handle` strips provider names and tokens
    /// before passing the error here, control characters in a
    /// future caller's message must still be filtered out so the
    /// emitted SSE bytes never break framing or forge log lines on
    /// downstream text-format subscribers.
    #[test]
    fn render_error_eos_filters_control_chars_via_sanitize_for_log() {
        // Arrange: a message containing CR, LF, and an ANSI escape.
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let dirty = "upstream stream error\r\n\x1b[31mexploit\x1b[0m";
        let class =
            StreamErrorClass::from_error(&routectl_core::Error::Streaming("render failure".into()));

        // Act
        let events = OpenAiIngress.render_error_eos(state.as_mut(), &dirty, &class);

        // Assert: the emitted message has no raw \r, \n, or ESC bytes.
        let payload: Value = serde_json::from_str(&events[0].data).unwrap();
        let msg = payload["error"]["message"].as_str().unwrap();
        assert!(!msg.contains('\r'), "raw CR must be filtered: {msg:?}");
        assert!(!msg.contains('\n'), "raw LF must be filtered: {msg:?}");
        assert!(
            !msg.contains('\x1b'),
            "raw ESC byte must be filtered: {msg:?}"
        );
        // The placeholder `?` from sanitize_for_log appears in place
        // of each filtered byte.
        assert!(
            msg.contains('?'),
            "sanitization placeholder present: {msg:?}"
        );
    }

    #[test]
    fn openai_ingress_lifts_role_system_to_canonical_system() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "you are helpful"},
                {"role": "user", "content": "hi"}
            ]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "you are helpful"),
            other => panic!("expected SystemContent::Text, got {other:?}"),
        }
        // System message removed from the messages array.
        assert_eq!(req.messages.len(), 1);
        assert!(matches!(req.messages[0].role, Role::User));
    }

    #[test]
    fn openai_ingress_concatenates_multiple_role_system_messages() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "system", "content": "be polite"},
                {"role": "user", "content": "hi"}
            ]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "be brief\nbe polite"),
            other => panic!("expected concat, got {other:?}"),
        }
        assert_eq!(req.messages.len(), 1);
    }

    #[test]
    fn openai_ingress_appends_lifted_system_to_existing_text_system() {
        // Edge case: caller already set req.system explicitly AND has
        // Role::System messages. Lift appends to existing.
        let body = json!({
            "model": "gpt-4o",
            "system": "primary",
            "messages": [
                {"role": "system", "content": "secondary"},
                {"role": "user", "content": "hi"}
            ]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "primary\nsecondary"),
            other => panic!("expected concat, got {other:?}"),
        }
    }

    #[test]
    fn openai_ingress_lifts_system_prompt_alias_into_canonical_system() {
        // Arrange: Cursor-style top-level alias, no canonical `system`.
        let body = json!({
            "model": "gpt-4o",
            "systemPrompt": "you are terse",
            "messages": [{"role": "user", "content": "hi"}]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "you are terse"),
            other => panic!("expected SystemContent::Text, got {other:?}"),
        }
        let leaked = req
            .provider_extras
            .as_ref()
            .and_then(|v| v.get("systemPrompt"));
        assert!(leaked.is_none(), "systemPrompt must not leak: {leaked:?}");
    }

    /// Precedence: an explicit canonical `system` beats the alias. The
    /// alias key is still removed -- were it swept into provider_extras it
    /// would be merged verbatim onto the openai-compat wire and strict
    /// hosts reject the unknown parameter.
    #[test]
    fn openai_ingress_explicit_system_beats_alias_and_alias_never_reaches_provider_extras() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "system": "canonical wins",
            "systemPrompt": "alias loses",
            "messages": [{"role": "user", "content": "hi"}]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "canonical wins"),
            other => panic!("expected SystemContent::Text, got {other:?}"),
        }
        let leaked = req
            .provider_extras
            .as_ref()
            .and_then(|v| v.get("systemPrompt"));
        assert!(
            leaked.is_none(),
            "the losing alias must still be removed: {leaked:?}"
        );
    }

    /// The alias becomes the canonical system, then `role: system`
    /// messages append to it via the untouched lift -- nothing is
    /// silently dropped.
    #[test]
    fn openai_ingress_appends_role_system_messages_after_system_prompt_alias() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "systemPrompt": "primary",
            "messages": [
                {"role": "system", "content": "secondary"},
                {"role": "user", "content": "hi"}
            ]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "primary\nsecondary"),
            other => panic!("expected concat, got {other:?}"),
        }
        assert_eq!(req.messages.len(), 1);
        assert!(matches!(req.messages[0].role, Role::User));
    }

    /// Only a flat string maps 1:1 to canonical `system`. A non-string
    /// alias is rejected locally rather than dropped: the key is removed
    /// from the body before the sweep runs, so a silent drop would lose
    /// the caller's system prompt with no signal.
    #[test]
    fn openai_ingress_rejects_object_valued_system_prompt_alias() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "systemPrompt": {"text": "structured, not a flat string"},
            "messages": [{"role": "user", "content": "hi"}]
        });

        // Act
        let err = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .expect_err("an object-valued alias must be rejected");

        // Assert
        assert_eq!(
            err.refusal_reason(),
            Some(routectl_core::RefusalReason::FieldType)
        );
        match err {
            Error::Validation(msg, _) => assert!(
                msg.contains("systemPrompt"),
                "message names the rejected field: {msg}"
            ),
            other => panic!("expected Error::Validation, got {other:?}"),
        }
    }

    #[test]
    fn openai_ingress_rejects_number_valued_system_prompt_alias() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "systemPrompt": 7,
            "messages": [{"role": "user", "content": "hi"}]
        });

        // Act
        let err = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .expect_err("a number-valued alias must be rejected");

        // Assert
        assert!(matches!(err, Error::Validation(..)), "got {err:?}");
    }

    /// The rejection path must not be reachable via `provider_extras`
    /// either: the alias is removed before the sweep, so no branch can
    /// leave it behind for verbatim egress merging.
    #[test]
    fn openai_ingress_strips_non_string_alias_before_the_forward_compat_sweep() {
        // Arrange
        let mut body = json!({
            "model": "gpt-4o",
            "systemPrompt": {"text": "structured"},
            "messages": [{"role": "user", "content": "hi"}]
        });

        // Act
        let err = normalize_system_prompt_alias(&mut body)
            .expect_err("a non-string alias must be rejected");

        // Assert
        assert!(matches!(err, Error::Validation(..)), "got {err:?}");
        let extras = sweep_unknown_top_level_fields(&mut body);
        assert!(
            !extras.contains_key("systemPrompt"),
            "the alias must be gone before the sweep: {extras:?}"
        );
        assert!(body.get("systemPrompt").is_none(), "body: {body}");
    }

    /// The leading `role: system` messages append, in order, after the
    /// alias-derived canonical system; a later one stays at its index.
    #[test]
    fn openai_ingress_appends_the_leading_role_system_messages_after_the_alias() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "systemPrompt": "primary",
            "messages": [
                {"role": "system", "content": "second"},
                {"role": "user", "content": "hi"},
                {"role": "system", "content": "third"}
            ]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "primary\nsecond"),
            other => panic!("expected ordered concat, got {other:?}"),
        }
        assert_eq!(req.messages.len(), 2);
        assert!(matches!(req.messages[0].role, Role::User));
        assert!(matches!((&req.messages[1].role, &req.messages[1].content),
                     (Role::System, MessageContent::Text(t)) if t == "third"));
    }

    /// All three sources at once: the explicit canonical `system` wins the
    /// alias precedence check, `role: system` messages still append to it,
    /// and the alias never reaches `provider_extras`.
    #[test]
    fn openai_ingress_explicit_system_beats_alias_while_messages_still_append() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "system": "canonical",
            "systemPrompt": "alias loses",
            "messages": [
                {"role": "system", "content": "lifted"},
                {"role": "user", "content": "hi"}
            ]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "canonical\nlifted"),
            other => panic!("expected concat, got {other:?}"),
        }
        let leaked = req
            .provider_extras
            .as_ref()
            .and_then(|v| v.get("systemPrompt"));
        assert!(leaked.is_none(), "alias must not leak: {leaked:?}");
    }

    /// A Responses-dialect body misrouted to `/v1/chat/completions` must
    /// fail loudly. `ChatRequest.messages` is required, so the body has no
    /// way to half-work (system lifted from `instructions`, `input`
    /// silently ignored, no turns). Pinned so it cannot regress.
    #[test]
    fn openai_ingress_rejects_a_responses_shaped_body_with_no_messages() {
        // Arrange
        let body = json!({
            "model": "gpt-5",
            "instructions": "you are terse",
            "input": "hi"
        });

        // Act
        let err = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .expect_err("a Chat body without `messages` must be rejected");

        // Assert
        match err {
            Error::Validation(msg, _) => assert!(
                msg.contains("messages"),
                "message names the missing field: {msg}"
            ),
            other => panic!("expected Error::Validation, got {other:?}"),
        }
    }

    /// Drive the full ingress -> openai-compat egress path and return the
    /// upstream-bound wire body. `merge_extras` forwards `provider_extras`
    /// verbatim, so this is where an alias surviving the ingress would
    /// become the strict-host `Unsupported parameter(s)` rejection.
    fn openai_compat_egress_body(body: Value) -> Value {
        use routectl_core::Provider;
        use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};

        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .expect("openai ingress parse");
        OpenAiCompatProvider::new(OpenAiCompatConfig::new(
            "openai-compat:test",
            "https://example.invalid/v1",
            "test-key",
        ))
        .normalize_request(&req)
        .expect("openai-compat egress normalize")
    }

    #[test]
    fn system_prompt_alias_never_reaches_the_openai_compat_wire() {
        // Arrange: every accepted precedence branch of the alias.
        let branches = [
            json!({
                "model": "gpt-4o",
                "systemPrompt": "promoted",
                "messages": [{"role": "user", "content": "hi"}]
            }),
            json!({
                "model": "gpt-4o",
                "system": "canonical",
                "systemPrompt": "alias loses",
                "messages": [{"role": "user", "content": "hi"}]
            }),
            json!({
                "model": "gpt-4o",
                "systemPrompt": "primary",
                "messages": [
                    {"role": "system", "content": "second"},
                    {"role": "user", "content": "hi"}
                ]
            }),
        ];

        for body in branches {
            // Act
            let wire = openai_compat_egress_body(body.clone());

            // Assert
            assert!(
                wire.get("systemPrompt").is_none(),
                "alias reached the wire for {body}: {wire}"
            );
            let system_text = wire["messages"][0]["content"]
                .as_str()
                .expect("system-voice message opens the wire transcript");
            assert!(
                !system_text.is_empty(),
                "the system prompt must survive as a message: {wire}"
            );
        }
    }

    #[test]
    fn unknown_top_level_key_reaches_the_openai_compat_wire_verbatim() {
        // Arrange
        let unknown = json!({"mode": "fast", "weights": [1, 2, 3], "nested": {"on": true}});
        let body = json!({
            "model": "gpt-4o",
            "future_field": unknown,
            "messages": [{"role": "user", "content": "hi"}]
        });

        // Act
        let wire = openai_compat_egress_body(body);

        // Assert
        assert_eq!(wire.get("future_field"), Some(&unknown), "wire: {wire}");
    }

    /// `instructions` is a real Responses-dialect field, deliberately NOT
    /// admitted as a Chat system-prompt alias: honoring it would make a
    /// Responses body posted here silently half-work (system lifted,
    /// `input` ignored) instead of failing loudly. It stays an unknown
    /// top-level field and rides the forward-compat sweep.
    #[test]
    fn openai_ingress_does_not_treat_instructions_as_a_system_prompt() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "instructions": "you are terse",
            "messages": [{"role": "user", "content": "hi"}]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        assert!(
            req.system.is_none(),
            "instructions must not become canonical system: {:?}",
            req.system
        );
        let swept = req
            .provider_extras
            .as_ref()
            .and_then(|v| v.get("instructions"))
            .expect("instructions swept into provider_extras");
        assert_eq!(swept, "you are terse");
    }

    #[test]
    fn openai_ingress_parses_a_chat_function_tool_to_custom() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "x_outer": true,
                "function": {
                    "name": "get_weather",
                    "description": "Get current weather",
                    "parameters": {
                        "type": "object",
                        "properties": {"city": {"type": "string"}},
                        "required": ["city"]
                    },
                    "strict": true,
                    "x_inner": 1
                }
            }]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body.clone())
            .unwrap();

        // Assert
        let tools = req.tools.expect("tools present");
        assert_eq!(tools.len(), 1);
        let routectl_core::ToolDef::Custom(c) = &tools[0] else {
            panic!("expected ToolDef::Custom, got {:?}", tools[0]);
        };
        assert_eq!(c.name, "get_weather");
        assert_eq!(c.input_schema, body["tools"][0]["function"]["parameters"]);
        assert_eq!(c.strict, Some(true));
        assert_eq!(c.chat_function_value().as_ref(), Some(&body["tools"][0]));
    }

    #[test]
    fn openai_ingress_passes_unknown_tool_shapes_through_as_other() {
        // Builtin / unknown tool shapes (Anthropic builtins, server-side
        // tools, future formats) must NOT be coerced to Custom; they
        // pass through as ToolDef::Other so the appropriate egress can
        // forward them verbatim.
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "bash_20250124",
                "name": "bash"
            }]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        let tools = req.tools.expect("tools present");
        assert!(matches!(&tools[0], routectl_core::ToolDef::Other(_)));
    }

    #[test]
    fn openai_ingress_accepts_legacy_bare_function_tool_without_type() {
        // Arrange: `{function:{...}}` with no `type` -- the legacy shape
        // some clients still send. It used to 400 the whole request.
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "function": {"name": "typed", "parameters": {"type": "object"}}},
                {"function": {
                    "name": "get_weather",
                    "parameters": {
                        "type": "object",
                        "properties": {"city": {"type": "string"}},
                        "required": ["city"]
                    }
                }}
            ]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body.clone())
            .expect("bare-function tool must not reject the request");

        // Assert
        let tools = req.tools.expect("tools present");
        assert_eq!(tools.len(), 2);
        assert!(
            matches!(&tools[0], routectl_core::ToolDef::Custom(c) if c.name == "typed"),
            "typed function tool parses to Custom: {:?}",
            tools[0]
        );
        let routectl_core::ToolDef::Custom(c) = &tools[1] else {
            panic!(
                "expected Custom for the bare-function element, got {:?}",
                tools[1]
            );
        };
        assert_eq!(c.name, "get_weather");
        assert_eq!(
            c.input_schema, body["tools"][1]["function"]["parameters"],
            "schema must be the caller's parameters, not the empty default"
        );
    }

    #[test]
    fn tool_choice_passes_through_canonical_unchanged() {
        // tool_choice translation belongs in the egress (different
        // upstreams want different shapes -- openai-compat wants the
        // OpenAI shape unchanged, Anthropic wants {"type":"auto"}, etc).
        // The ingress is shape-agnostic and passes whatever the wire
        // carried. Translating here breaks openai-compat egresses
        // (DeepSeek 400's on an Anthropic-shape tool_choice). Pin the
        // contract.
        for tc in [
            json!("auto"),
            json!("required"),
            json!("none"),
            json!({"type":"function","function":{"name":"X"}}),
            json!({"type":"auto"}),
            json!({"type":"tool","name":"X"}),
        ] {
            let body = json!({
                "model": "gpt-4o",
                "messages": [{"role":"user","content":"hi"}],
                "tool_choice": tc.clone(),
            });
            let req = OpenAiIngress
                .parse_request_value(&HeaderMap::new(), body)
                .unwrap();
            assert_eq!(
                req.tool_choice,
                Some(tc.clone()),
                "ingress must pass tool_choice through verbatim: {tc:?}"
            );
        }
    }

    #[test]
    fn render_response_serializes_canonical_to_wire_without_provider_stamp() {
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            created: 1700000000,
            choices: vec![],
            usage: None,
            routectl_provider: Some("test".into()),
            extras: Default::default(),
            upstream_meta: None,
        };
        let v = OpenAiIngress.render_response_value(resp).unwrap();
        assert_eq!(v["id"], "chatcmpl-1");
        assert!(v.get("routectl_provider").is_none(), "{v}");
        // Suppress unused-import warnings.
        let _ = MessageContent::Text(String::new());
    }

    /// A rendered non-stream response must carry the OpenAI envelope
    /// fields the openai-python SDK and dialect peers expect:
    /// `object:"chat.completion"`, a `created` stamp, and a
    /// `system_fingerprint` key (null when the upstream omitted it).
    #[test]
    fn render_response_carries_openai_envelope() {
        // Arrange
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            created: 1_700_000_000,
            choices: vec![],
            usage: None,
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        };

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        assert_eq!(v["object"], "chat.completion");
        assert_eq!(v["created"], 1_700_000_000);
        assert!(
            v.as_object().unwrap().contains_key("system_fingerprint"),
            "system_fingerprint key must be present: {v}"
        );
        assert!(v["system_fingerprint"].is_null());
    }

    /// When the upstream omitted `id` (serializes as "") and `created`
    /// (serializes as 0), the render must mint a non-empty
    /// `chatcmpl-<uuid>` id and a non-zero unix-seconds `created`, so an
    /// empty id can never collide as a client dedup key.
    #[test]
    fn render_response_synthesizes_id_and_created_on_omission() {
        // Arrange: canonical defaults leave id="" and created=0.
        let resp = ChatResponse {
            id: String::new(),
            model: "gpt-4o".into(),
            created: 0,
            choices: vec![],
            usage: None,
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        };

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        let id = v["id"].as_str().unwrap();
        assert!(id.starts_with("chatcmpl-"), "minted id shape: {id}");
        assert!(id.len() > "chatcmpl-".len(), "minted id non-empty: {id}");
        assert!(
            v["created"].as_i64().unwrap() > 0,
            "created must be minted non-zero: {v}"
        );
    }

    /// An upstream `system_fingerprint` left in canonical `extras` (the
    /// flatten catchall) of a Chat-parsed response must be mirrored
    /// verbatim onto the wire, not clobbered with null.
    #[test]
    fn render_response_mirrors_upstream_system_fingerprint() {
        // Arrange
        let mut extras = serde_json::Map::new();
        extras.insert("system_fingerprint".into(), json!("fp_abc123"));
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            created: 1_700_000_000,
            choices: vec![],
            usage: None,
            routectl_provider: None,
            extras,
            upstream_meta: Some(
                routectl_core::UpstreamMeta::default().with_wire_dialect(IngressDialect::Chat),
            ),
        };

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        assert_eq!(v["system_fingerprint"], "fp_abc123");
    }

    fn declares(edits: &ResponseEdits, site: EditSite, path: &str, kind: EditKind) -> bool {
        edits
            .as_slice()
            .iter()
            .any(|e| e.site() == site && e.path() == path && e.kind() == kind)
    }

    /// The complete render echoes the upstream `system_fingerprint` the
    /// egress carried on the meta and declares no envelope Add for it;
    /// without one the stamped `null` is declared as an Add.
    #[test]
    fn complete_render_echoes_upstream_system_fingerprint_from_carrier() {
        let rows: [(&str, Option<UpstreamMeta>, Value, bool); 2] = [
            (
                "upstream value held",
                Some(UpstreamMeta::from_system_fingerprint("fp_x".into())),
                json!("fp_x"),
                false,
            ),
            ("no upstream value", None, Value::Null, true),
        ];
        for (name, meta, expected, declares_add) in rows {
            // Arrange
            let resp = ChatResponse {
                id: "chatcmpl-1".into(),
                model: "gpt-4o".into(),
                created: 1_700_000_000,
                choices: vec![],
                usage: None,
                routectl_provider: None,
                extras: Default::default(),
                upstream_meta: meta,
            };
            let mut edits = ResponseEdits::recording();

            // Act
            let v = render_openai_response_value(resp, &mut edits).unwrap();

            // Assert
            assert_eq!(v["system_fingerprint"], expected, "{name}");
            assert_eq!(
                declares(
                    &edits,
                    EditSite::ResponseEnvelopeStamp,
                    "/system_fingerprint",
                    EditKind::Add
                ),
                declares_add,
                "{name}: {:?}",
                edits.as_slice()
            );
            assert!(
                declares(
                    &edits,
                    EditSite::ResponseEnvelopeStamp,
                    "/object",
                    EditKind::Add
                ),
                "{name}: positive control, the object stamp is declared"
            );
        }
    }

    /// The stream declares the `/system_fingerprint` Add and Rewrite only
    /// while no upstream value is held; the other members stay declared
    /// either way.
    #[test]
    fn stream_declares_fingerprint_stamp_only_when_none_held() {
        let rows: [(&str, Option<UpstreamMeta>, bool); 2] = [
            (
                "upstream value held",
                Some(UpstreamMeta::from_system_fingerprint("fp_x".into())),
                false,
            ),
            ("no upstream value", None, true),
        ];
        for (name, meta, declares_add) in rows {
            // Arrange
            let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
            let mut first = ResponseEdits::recording();
            let mut later = ResponseEdits::recording();

            // Act
            OpenAiIngress
                .render_chunk_declared(stream_chunk(None, meta), state.as_mut(), &mut first)
                .unwrap();
            OpenAiIngress
                .render_chunk_declared(stream_chunk(None, None), state.as_mut(), &mut later)
                .unwrap();

            // Assert
            for (chunk, edits) in [("first", &first), ("later", &later)] {
                assert_eq!(
                    declares(
                        edits,
                        EditSite::StreamEnvelopeStamp,
                        "/system_fingerprint",
                        EditKind::Add
                    ),
                    declares_add,
                    "{name}, {chunk} chunk: {:?}",
                    edits.as_slice()
                );
                assert_eq!(
                    declares(
                        edits,
                        EditSite::StreamEnvelopeStamp,
                        "/system_fingerprint",
                        EditKind::Rewrite
                    ),
                    declares_add,
                    "{name}, {chunk} chunk: {:?}",
                    edits.as_slice()
                );
                assert!(
                    declares(
                        edits,
                        EditSite::StreamEnvelopeStamp,
                        "/object",
                        EditKind::Add
                    ),
                    "{name}, {chunk} chunk: positive control"
                );
            }
        }
    }

    /// A rendered streaming chunk must carry
    /// `object:"chat.completion.chunk"` and a `created` stamp -- both
    /// required by the openai-python SDK on `ChatCompletionChunk` and
    /// absent from the canonical `ChatChunk`.
    #[test]
    fn render_chunk_carries_openai_chunk_envelope() {
        // Arrange
        let chunk = ChatChunk {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("hi".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let events = OpenAiIngress.render_chunk(chunk, state.as_mut()).unwrap();

        // Assert
        let payload: Value = serde_json::from_str(&events[0].data).unwrap();
        assert_eq!(payload["object"], "chat.completion.chunk");
        assert!(
            payload["created"].as_i64().unwrap() > 0,
            "chunk created must be present and non-zero: {payload}"
        );
    }

    /// When upstream chunks omit `id`, the render must mint one and reuse
    /// it across every chunk of the stream (litellm mints a single id per
    /// completion). Two id-less chunks through one state must serialize
    /// the same minted id.
    #[test]
    fn render_chunk_synthesizes_stable_id_across_chunks() {
        // Arrange: two chunks with empty ids sharing one stream state.
        let make_chunk = || ChatChunk {
            id: String::new(),
            model: "gpt-4o".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("x".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let first = OpenAiIngress
            .render_chunk(make_chunk(), state.as_mut())
            .unwrap();
        let second = OpenAiIngress
            .render_chunk(make_chunk(), state.as_mut())
            .unwrap();

        // Assert
        let first_id = serde_json::from_str::<Value>(&first[0].data).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let second_id = serde_json::from_str::<Value>(&second[0].data).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            first_id.starts_with("chatcmpl-"),
            "minted shape: {first_id}"
        );
        assert!(first_id.len() > "chatcmpl-".len());
        assert_eq!(
            first_id, second_id,
            "minted id must be stable across the stream"
        );
    }

    #[test]
    fn render_chunk_ignores_later_wire_id_once_minted() {
        // Arrange: chunk 0 is id-less (mints X); a later chunk carries a
        // real upstream id. The established id must win on BOTH chunks so a
        // client correlating by completion id never sees two ids.
        let idless_chunk = || ChatChunk {
            id: String::new(),
            model: "gpt-4o".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("x".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let wire_chunk = || {
            let mut c = idless_chunk();
            c.id = "chatcmpl-upstream-999".into();
            c
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act: chunk 0 id-less (mints), chunk 1 id-less, chunk 2 wire id.
        let first = OpenAiIngress
            .render_chunk(idless_chunk(), state.as_mut())
            .unwrap();
        let _second = OpenAiIngress
            .render_chunk(idless_chunk(), state.as_mut())
            .unwrap();
        let third = OpenAiIngress
            .render_chunk(wire_chunk(), state.as_mut())
            .unwrap();

        // Assert: the minted id (X) appears on the later wire-id chunk too.
        let first_id = serde_json::from_str::<Value>(&first[0].data).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let third_id = serde_json::from_str::<Value>(&third[0].data).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            first_id.starts_with("chatcmpl-"),
            "minted shape: {first_id}"
        );
        assert_ne!(
            third_id, "chatcmpl-upstream-999",
            "later wire id must not overwrite the established id"
        );
        assert_eq!(
            first_id, third_id,
            "established id must stay stable even when a later chunk carries a wire id"
        );
    }

    fn stream_chunk(usage: Option<UsageDelta>, meta: Option<UpstreamMeta>) -> ChatChunk {
        ChatChunk {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            choices: vec![],
            usage,
            opaque_events: Vec::new(),
            upstream_meta: meta,
        }
    }

    fn render_payload(chunk: ChatChunk, state: &mut dyn IngressStreamState) -> Value {
        let events = OpenAiIngress.render_chunk(chunk, state).unwrap();
        serde_json::from_str(&events[0].data).unwrap()
    }

    /// The stream usage chunk mirrors the canonical cache-read count into
    /// `usage.prompt_tokens_details.cached_tokens`, as the complete render
    /// does, so stream and complete agree for an OpenAI cost tracker.
    #[test]
    fn render_chunk_surfaces_cached_tokens_in_stream_usage() {
        // Arrange
        let usage = UsageDelta {
            prompt_tokens: Some(8),
            completion_tokens: Some(1),
            total_tokens: Some(9),
            cache_read_input_tokens: Some(4),
            ..Default::default()
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let v = render_payload(stream_chunk(Some(usage), None), state.as_mut());

        // Assert
        assert_eq!(v["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
        assert_eq!(v["usage"]["cache_read_input_tokens"], 4);
    }

    /// The upstream `system_fingerprint` carried on the first chunk is
    /// echoed on that chunk and every later one, including chunks whose
    /// meta no longer carries it.
    #[test]
    fn render_chunk_echoes_upstream_system_fingerprint_on_every_chunk() {
        // Arrange
        let carrier = UpstreamMeta::from_system_fingerprint("fp_x".into());
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let first = render_payload(stream_chunk(None, Some(carrier)), state.as_mut());
        let second = render_payload(stream_chunk(None, None), state.as_mut());

        // Assert
        assert_eq!(first["system_fingerprint"], "fp_x");
        assert_eq!(second["system_fingerprint"], "fp_x");
    }

    /// With no upstream fingerprint the stream chunk keeps an explicit
    /// `null`, matching the complete render's absent case.
    #[test]
    fn render_chunk_stamps_null_system_fingerprint_when_upstream_sent_none() {
        // Arrange
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let v = render_payload(stream_chunk(None, None), state.as_mut());

        // Assert
        assert!(
            v.as_object().unwrap().contains_key("system_fingerprint"),
            "system_fingerprint key must be present: {v}"
        );
        assert!(v["system_fingerprint"].is_null());
    }

    /// The OpenAI envelope injection must NOT leak onto the Anthropic
    /// ingress render (hub-and-spoke: the literals live at the OpenAI
    /// seam, not on the canonical hub). An Anthropic-out response must
    /// carry none of `object`/`chat.completion`/`system_fingerprint`.
    #[test]
    fn anthropic_ingress_render_carries_no_openai_envelope() {
        use crate::ingress::anthropic::AnthropicIngress;

        // Arrange: a canonical response with id/created omitted, the
        // shape that triggers OpenAI synth on the sibling dialect.
        let resp = ChatResponse {
            id: String::new(),
            model: "claude-sonnet-4".into(),
            created: 0,
            choices: vec![Choice {
                logprobs: None,
                index: 0,
                message: Message {
                    refusal: None,
                    role: Role::Assistant,
                    content: MessageContent::Text("hello".into()),
                    reasoning: None,
                    reasoning_details: Vec::new(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extras: Map::new(),
                },
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
            }],
            usage: None,
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        };

        // Act
        let v = AnthropicIngress.render_response_value(resp).unwrap();

        // Assert: no OpenAI envelope literals leaked onto the Anthropic wire.
        let obj = v.as_object().unwrap();
        assert!(
            !obj.contains_key("system_fingerprint"),
            "no system_fingerprint on Anthropic wire: {v}"
        );
        assert_ne!(
            v["object"], "chat.completion",
            "no chat.completion object on Anthropic wire: {v}"
        );
    }

    /// Build a canonical assistant message shaped like an Anthropic-shape
    /// egress output: a `tool_calls` entry AND a `ContentPart::ToolUse`
    /// part carrying the same id, optionally preceded by a text part.
    fn anthropic_shape_choice(text: Option<&str>, tool_id: &str) -> Choice {
        let mut parts = Vec::new();
        if let Some(t) = text {
            parts.push(ContentPart::Known(KnownContentPart::Text {
                text: t.into(),
                citations: None,
                cache_control: None,
                extras: Map::new(),
            }));
        }
        parts.push(ContentPart::Known(KnownContentPart::ToolUse {
            id: tool_id.into(),
            name: "get_weather".into(),
            input: json!({ "city": "Paris" }),
            cache_control: None,
            extras: Map::new(),
        }));
        Choice {
            logprobs: None,
            index: 0,
            message: Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(parts),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": tool_id,
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "arguments": "{\"city\":\"Paris\"}"
                    }
                })]),
                extras: Map::new(),
            },
            finish_reason: Some("tool_calls".into()),
            matched_stop_sequence: None,
        }
    }

    fn response_with_choices(choices: Vec<Choice>) -> ChatResponse {
        ChatResponse {
            id: "chatcmpl-1".into(),
            model: "claude".into(),
            created: 1700000000,
            choices,
            usage: None,
            routectl_provider: Some("anthropic-api".into()),
            extras: Default::default(),
            upstream_meta: None,
        }
    }

    /// Anthropic-shape egresses emit a tool call in BOTH `tool_calls` and
    /// a `ContentPart::ToolUse` part. The OpenAI ingress must strip the
    /// duplicate `tool_use` content block: OpenAI Chat-Completions
    /// clients do not understand it and many SDKs choke or drop the
    /// sibling text. This test FAILS before the dedup (the bare serde
    /// emits the tool_use block) and PASSES after.
    #[test]
    fn render_response_strips_tool_use_block_when_tool_calls_present() {
        // Arrange
        let tool_id = "toolu_01";
        let resp = response_with_choices(vec![anthropic_shape_choice(
            Some("Checking weather."),
            tool_id,
        )]);

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();
        let msg = &v["choices"][0]["message"];

        // Assert: tool_calls survives untouched -- the OpenAI channel.
        assert_eq!(msg["tool_calls"][0]["id"], tool_id);
        assert_eq!(msg["tool_calls"][0]["function"]["name"], "get_weather");
        // Assert: no tool_use block survives anywhere in the message.
        assert!(
            !msg.to_string().contains("tool_use"),
            "message must carry no tool_use content block: {msg}"
        );
        // The lone text part collapses to a plain content string.
        assert_eq!(msg["content"], "Checking weather.");
    }

    /// The OpenAI ingress renders `resp.model` verbatim. Since the
    /// router rewrites `resp.model` to the client's requested alias, the
    /// rendered body surfaces that label rather than the
    /// upstream wire id. Pin that the ingress passes it through.
    #[test]
    fn render_response_surfaces_router_model_label_verbatim() {
        // Arrange: a response stamped with a client-visible label.
        let mut resp = response_with_choices(vec![Choice {
            logprobs: None,
            index: 0,
            message: Message {
                refusal: None,
                role: routectl_core::Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }]);
        resp.model = "public-label".into();

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        assert_eq!(v["model"], "public-label");
    }

    /// When the assistant turn is purely a tool call (a ToolUse part and
    /// nothing else alongside `tool_calls`), stripping leaves no content,
    /// so the ingress emits `content: null` -- OpenAI's shape for a
    /// tool-call-only assistant message.
    #[test]
    fn render_response_emits_null_content_when_only_tool_use_remains() {
        // Arrange
        let tool_id = "toolu_02";
        let resp = response_with_choices(vec![anthropic_shape_choice(None, tool_id)]);

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();
        let msg = &v["choices"][0]["message"];

        // Assert
        assert_eq!(msg["tool_calls"][0]["id"], tool_id);
        assert!(
            msg["content"].is_null(),
            "tool-call-only message must emit content: null, got {}",
            msg["content"]
        );
    }

    /// Forward-compat shape: a future tool_use sub-field deserializes the
    /// block into `ContentPart::Other { type_tag: "tool_use", .. }`
    /// instead of the typed `ToolUse`. The strip must cover that shape
    /// too (mirrors the Anthropic ingress's dual-shape scan), or the
    /// duplicate block leaks back onto the OpenAI wire.
    #[test]
    fn render_response_strips_forward_compat_other_tool_use_block() {
        // Arrange
        let tool_id = "toolu_03";
        let mut other_extras = serde_json::Map::new();
        other_extras.insert("id".into(), json!(tool_id));
        other_extras.insert("name".into(), json!("get_weather"));
        other_extras.insert("input".into(), json!({ "city": "Paris" }));
        other_extras.insert("future_field".into(), json!("v2"));
        let choice = Choice {
            logprobs: None,
            index: 0,
            message: Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Text {
                        text: "Checking.".into(),
                        citations: None,
                        cache_control: None,
                        extras: Map::new(),
                    }),
                    ContentPart::Other {
                        type_tag: "tool_use".into(),
                        cache_control: None,
                        extras: other_extras,
                    },
                ]),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({ "id": tool_id, "type": "function" })]),
                extras: Map::new(),
            },
            finish_reason: Some("tool_calls".into()),
            matched_stop_sequence: None,
        };
        let resp = response_with_choices(vec![choice]);

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();
        let msg = &v["choices"][0]["message"];

        // Assert
        assert!(
            !msg.to_string().contains("tool_use"),
            "forward-compat tool_use block must be stripped: {msg}"
        );
        assert_eq!(msg["content"], "Checking.");
    }

    /// Control: an assistant message with text content and NO tool_calls
    /// renders its text unchanged -- the strip must never touch a message
    /// that has no tool_calls.
    #[test]
    fn render_response_leaves_text_content_untouched_without_tool_calls() {
        // Arrange
        let resp = response_with_choices(vec![Choice {
            logprobs: None,
            index: 0,
            message: Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Text("hello world".into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }]);

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        assert_eq!(v["choices"][0]["message"]["content"], "hello world");
        assert!(v["choices"][0]["message"]["tool_calls"].is_null());
    }

    /// Streaming analog. The canonical `ChunkDelta` cannot represent a
    /// `tool_use` content block (its `content` is `Option<String>`, tool
    /// calls ride `tool_calls`), so a tool-call chunk renders the
    /// tool_calls channel only -- no tool_use block can ever appear on
    /// the OpenAI streaming wire. Pins that structural invariant.
    #[test]
    fn render_chunk_with_tool_calls_emits_no_tool_use_block() {
        // Arrange
        let chunk = ChatChunk {
            id: "chatcmpl-1".into(),
            model: "claude".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    tool_calls: Some(vec![json!({
                        "index": 0,
                        "id": "toolu_04",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": ""}
                    })]),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let events = OpenAiIngress.render_chunk(chunk, state.as_mut()).unwrap();

        // Assert
        assert_eq!(events.len(), 1);
        assert!(events[0].data.contains("\"tool_calls\""));
        assert!(
            !events[0].data.contains("tool_use"),
            "streaming wire must carry no tool_use block: {}",
            events[0].data
        );
    }

    /// DeepSeek-style upstreams (and clients echoing them, like
    /// opencode) carry assistant reasoning under `reasoning_content`
    /// on the wire. The OpenAI ingress must coalesce that into
    /// canonical `reasoning` BEFORE serde deserialization, otherwise
    /// the field drops on the floor and the egress has nothing to
    /// echo back. Pin the contract.
    #[test]
    fn ingress_coalesces_reasoning_content_into_reasoning() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"answer","reasoning_content":"my hidden chain"}
            ]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        let assistant = &req.messages[1];
        assert_eq!(assistant.reasoning.as_deref(), Some("my hidden chain"));
    }

    /// Counterpart: when both `reasoning` and `reasoning_content` are
    /// present (NIM does this with one set to null), the coalescer
    /// must prefer the non-null value rather than serde-dup-failing.
    #[test]
    fn ingress_coalesces_reasoning_keys_with_null_reasoning_field() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [
                {"role":"assistant","content":"x","reasoning":null,"reasoning_content":"the real one"}
            ]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(req.messages[0].reasoning.as_deref(), Some("the real one"));
    }

    #[test]
    fn ingress_prefers_existing_non_null_reasoning_over_reasoning_content() {
        // If both fields are non-null, `reasoning` wins (it's the
        // canonical field name). Drop `reasoning_content` afterward.
        let body = json!({
            "model": "gpt-4o",
            "messages": [
                {"role":"assistant","content":"x","reasoning":"primary","reasoning_content":"secondary"}
            ]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(req.messages[0].reasoning.as_deref(), Some("primary"));
    }

    #[test]
    fn ingress_coalesce_no_op_when_neither_field_present() {
        // No reasoning fields at all -- canonical message has
        // reasoning = None.
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role":"user","content":"hi"}]
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert!(req.messages[0].reasoning.is_none());
    }

    fn assistant(members: Value) -> Value {
        let mut turn = json!({"role": "assistant", "content": "answer"});
        turn.as_object_mut()
            .expect("object")
            .extend(members.as_object().expect("object").clone());
        turn
    }

    fn parse_messages(messages: Vec<Value>) -> ChatRequest {
        OpenAiIngress
            .parse_request_value(
                &HeaderMap::new(),
                json!({"model": "gpt-4o", "messages": messages}),
            )
            .expect("openai ingress parse")
    }

    fn reasoning_renames(req: &ChatRequest) -> Vec<(String, EditKind)> {
        req.routectl_internal
            .declared_edits
            .iter()
            .filter(|e| e.site() == EditSite::HistoryReasoningRename)
            .map(|e| (e.path().to_string(), e.kind()))
            .collect()
    }

    #[test]
    fn ingress_records_the_reasoning_key_of_each_message_by_client_index() {
        use routectl_core::ChatReasoningKey::{Both, Reasoning, ReasoningContent};

        let user = json!({"role": "user", "content": "hi"});
        let system = json!({"role": "system", "content": "be brief"});
        let tool = json!({"role": "tool", "tool_call_id": "call_1", "content": "found it"});
        let rows = [
            (
                "no reasoning anywhere",
                vec![user.clone(), assistant(json!({}))],
                vec![],
            ),
            (
                "both keys null",
                vec![assistant(
                    json!({"reasoning": null, "reasoning_content": null}),
                )],
                vec![],
            ),
            (
                "reasoning on a user turn only",
                vec![json!({"role": "user", "content": "hi", "reasoning": "r"})],
                vec![],
            ),
            (
                "reasoning only",
                vec![user.clone(), assistant(json!({"reasoning": "r"}))],
                vec![None, Some(Reasoning)],
            ),
            (
                "reasoning_content only",
                vec![user.clone(), assistant(json!({"reasoning_content": "r"}))],
                vec![None, Some(ReasoningContent)],
            ),
            (
                "both keys, equal values",
                vec![assistant(
                    json!({"reasoning": "r", "reasoning_content": "r"}),
                )],
                vec![Some(Both)],
            ),
            (
                "null reasoning beside reasoning_content",
                vec![assistant(
                    json!({"reasoning": null, "reasoning_content": "r"}),
                )],
                vec![Some(ReasoningContent)],
            ),
            (
                "reasoning beside a null reasoning_content",
                vec![assistant(
                    json!({"reasoning": "r", "reasoning_content": null}),
                )],
                vec![Some(Reasoning)],
            ),
            (
                "reasoning on a user turn beside an assistant turn's",
                vec![
                    json!({"role": "user", "content": "hi", "reasoning": "r"}),
                    assistant(json!({"reasoning_content": "a"})),
                ],
                vec![None, Some(ReasoningContent)],
            ),
            (
                "a later assistant turn without reasoning",
                vec![
                    assistant(json!({"reasoning_content": "a"})),
                    user.clone(),
                    assistant(json!({})),
                ],
                vec![Some(ReasoningContent), None, None],
            ),
            (
                "both-key turns, then a reasoning_content pad turn, behind a system turn",
                vec![
                    system,
                    user.clone(),
                    assistant(json!({"reasoning": "a", "reasoning_content": "a"})),
                    tool.clone(),
                    assistant(json!({"reasoning": "b", "reasoning_content": "b"})),
                    tool,
                    assistant(json!({"reasoning_content": " "})),
                ],
                vec![
                    None,
                    None,
                    Some(Both),
                    None,
                    Some(Both),
                    None,
                    Some(ReasoningContent),
                ],
            ),
        ];

        for (row, messages, expected) in rows {
            // Act
            let req = parse_messages(messages);

            // Assert
            assert_eq!(req.routectl_internal.chat_reasoning_keys, expected, "{row}");
        }
    }

    #[test]
    fn ingress_declares_the_discarded_reasoning_content_of_each_conflicting_turn() {
        // Arrange: the leading system turn is lifted, so the declaration
        // must name the client index, not the canonical one.
        let messages = vec![
            json!({"role": "system", "content": "be brief"}),
            json!({"role": "user", "content": "hi"}),
            assistant(json!({"reasoning": "kept", "reasoning_content": "lost"})),
            json!({"role": "user", "content": "more"}),
            assistant(json!({"reasoning": "kept 2", "reasoning_content": "lost 2"})),
        ];

        // Act
        let req = parse_messages(messages);

        // Assert
        let assistants: Vec<_> = req
            .messages
            .iter()
            .filter(|m| matches!(m.role, Role::Assistant))
            .map(|m| m.reasoning.as_deref())
            .collect();
        assert_eq!(assistants, vec![Some("kept"), Some("kept 2")]);
        assert_eq!(
            req.routectl_internal.chat_reasoning_keys,
            [
                None,
                None,
                Some(routectl_core::ChatReasoningKey::Both),
                None,
                Some(routectl_core::ChatReasoningKey::Both)
            ]
        );
        assert!(req.routectl_internal.chat_reasoning_value_conflict);
        assert_eq!(
            reasoning_renames(&req),
            vec![
                (
                    "/messages/2/reasoning_content".to_string(),
                    EditKind::Rewrite
                ),
                (
                    "/messages/4/reasoning_content".to_string(),
                    EditKind::Rewrite
                ),
            ]
        );
    }

    #[test]
    fn ingress_declares_nothing_for_equal_reasoning_keys() {
        // Act
        let req = parse_messages(vec![assistant(
            json!({"reasoning": "same", "reasoning_content": "same"}),
        )]);

        // Assert
        assert!(!req.routectl_internal.chat_reasoning_value_conflict);
        assert!(reasoning_renames(&req).is_empty());
    }

    /// One function so no sibling test moves the process-wide counter
    /// between the two reads of a row.
    #[test]
    fn a_reasoning_value_conflict_counts_once_per_request_on_openai_compat() {
        let count = || {
            routectl_providers::translation_drop_metrics::translation_drop_snapshot()
                .into_iter()
                .find(|e| {
                    e.lane == "openai-compat" && e.drop_class == "history_reasoning_value_conflict"
                })
                .map_or(0, |e| e.drop_count)
        };
        let rows = [
            (
                "two conflicting turns",
                vec![
                    assistant(json!({"reasoning": "a", "reasoning_content": "b"})),
                    json!({"role": "user", "content": "hi"}),
                    assistant(json!({"reasoning": "c", "reasoning_content": "d"})),
                ],
                1,
            ),
            (
                "equal values",
                vec![assistant(
                    json!({"reasoning": "a", "reasoning_content": "a"}),
                )],
                0,
            ),
        ];

        for (row, messages, expected) in rows {
            // Arrange
            let before = count();

            // Act
            openai_compat_egress_body(json!({"model": "gpt-4o", "messages": messages}));

            // Assert
            assert_eq!(count() - before, expected, "{row}");
        }
    }

    /// o-series / gpt-5+ clients send `max_completion_tokens` instead
    /// of `max_tokens`. The ingress must rename it before serde so the
    /// per-request token cap is not silently dropped.
    #[test]
    fn ingress_normalizes_max_completion_tokens_only() {
        let body = json!({
            "model": "o3",
            "messages": [{"role":"user","content":"hi"}],
            "max_completion_tokens": 8000
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(req.max_tokens, Some(8000));
    }

    /// When a client sends both keys, `max_tokens` wins and the request
    /// still parses cleanly (no unknown-key error, no overwrite).
    #[test]
    fn ingress_normalizes_max_completion_tokens_max_tokens_wins_on_conflict() {
        let body = json!({
            "model": "o3",
            "messages": [{"role":"user","content":"hi"}],
            "max_tokens": 100,
            "max_completion_tokens": 8000
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(req.max_tokens, Some(100));
    }

    /// Control: only `max_tokens` present -- no normalization, value
    /// passes through unchanged.
    #[test]
    fn ingress_normalizes_max_completion_tokens_noop_when_only_max_tokens() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role":"user","content":"hi"}],
            "max_tokens": 512
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(req.max_tokens, Some(512));
    }

    /// Vanilla OpenAI clients set thinking via a top-level
    /// `reasoning_effort` string. The ingress must promote it into
    /// canonical `reasoning.effort` and drop the top-level key, so the
    /// effort survives serde and never leaks into the egress body.
    #[test]
    fn ingress_promotes_top_level_reasoning_effort_to_reasoning() {
        // Arrange
        let body = json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning_effort": "high"
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert: canonical effort set.
        assert_eq!(req.reasoning.unwrap().effort.as_deref(), Some("high"));
        // No leftover top-level key swept into provider_extras.
        let leaked = req
            .provider_extras
            .as_ref()
            .and_then(|v| v.get("reasoning_effort"));
        assert!(
            leaked.is_none(),
            "reasoning_effort must not leak: {leaked:?}"
        );
    }

    /// Precedence: when both the top-level `reasoning_effort` and a
    /// nested `reasoning.effort` are present, the explicit nested value
    /// wins and the top-level key is dropped.
    #[test]
    fn ingress_reasoning_effort_explicit_object_wins() {
        // Arrange
        let body = json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning_effort": "low",
            "reasoning": {"effort": "high"}
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        assert_eq!(req.reasoning.unwrap().effort.as_deref(), Some("high"));
    }

    /// Promotion must not clobber sibling `reasoning` fields: a body with
    /// `reasoning_effort` AND `reasoning.max_tokens` keeps both.
    #[test]
    fn ingress_reasoning_effort_preserves_reasoning_siblings() {
        // Arrange
        let body = json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning_effort": "medium",
            "reasoning": {"max_tokens": 2048}
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        let reasoning = req.reasoning.unwrap();
        assert_eq!(reasoning.effort.as_deref(), Some("medium"));
        assert_eq!(reasoning.max_tokens, Some(2048));
    }

    /// o-series / gpt-5+ clients may send `role: "developer"` as the
    /// such variant, so a bare serde would 400. The ingress rewrites
    /// it to `role: "system"` before deserialization, then
    /// `lift_system_messages` promotes a leading one into `req.system`.
    #[test]
    fn ingress_treats_developer_role_as_system() {
        // Arrange: one developer-role message + one user message.
        let body = json!({
            "model": "o3",
            "messages": [
                {"role": "developer", "content": "respond in JSON only"},
                {"role": "user", "content": "list colors"}
            ]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert: developer message lifted into req.system.
        match req.system {
            Some(SystemContent::Text(s)) => assert_eq!(s, "respond in JSON only"),
            other => panic!("expected SystemContent::Text, got {other:?}"),
        }
        // Developer message removed from messages array.
        assert_eq!(req.messages.len(), 1);
        assert!(matches!(req.messages[0].role, Role::User));
    }

    /// A Parts-form system message whose text block carries a
    /// `cache_control` marker must survive the `lift_system_messages`
    /// pass as `SystemContent::Blocks` with the per-block `cache_control`
    /// intact. Prior to the fix, the cache_control was silently dropped
    /// (the old code concatenated only the text string).
    #[test]
    fn lift_system_message_parts_preserves_cache_control() {
        // Arrange: system message with a Parts body carrying cache_control.
        let body = json!({
            "model": "claude-sonnet-4",
            "messages": [
                {
                    "role": "system",
                    "content": [
                        {
                            "type": "text",
                            "text": "be precise",
                            "cache_control": {"type": "ephemeral", "ttl": "5m"}
                        }
                    ]
                },
                {"role": "user", "content": "hi"}
            ]
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert: system is Blocks and cache_control survived.
        match &req.system {
            Some(SystemContent::Blocks(blocks)) => {
                assert_eq!(blocks.len(), 1);
                assert_eq!(blocks[0].text, "be precise");
                let cc = blocks[0]
                    .cache_control
                    .as_ref()
                    .expect("cache_control must survive the lift");
                assert_eq!(cc.effective_ttl(), "5m");
            }
            other => panic!("expected SystemContent::Blocks, got {other:?}"),
        }
        // System message removed from messages array.
        assert_eq!(req.messages.len(), 1);
    }

    /// `matched_stop_sequence` is an Anthropic-internal field threaded
    /// through the canonical layer so the Anthropic ingress can emit
    /// the correct `stop_reason` / `stop_sequence` pair. OpenAI
    /// Chat-Completions clients do not expect it. The OpenAI ingress
    /// must strip it from every `choices[]` entry before serializing.
    /// This test covers both the non-streaming (`render_response`) and
    /// the streaming (`render_chunk`) paths.
    #[test]
    fn render_strips_matched_stop_sequence_from_choices() {
        // --- non-streaming path ---
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "claude-sonnet-4".into(),
            created: 1700000000,
            choices: vec![Choice {
                logprobs: None,
                index: 0,
                message: Message {
                    refusal: None,
                    role: Role::Assistant,
                    content: MessageContent::Text("done".into()),
                    reasoning: None,
                    reasoning_details: Vec::new(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extras: Map::new(),
                },
                finish_reason: Some("stop".into()),
                matched_stop_sequence: Some("</answer>".into()),
            }],
            usage: None,
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        };
        let v = OpenAiIngress.render_response_value(resp).unwrap();
        let choice = &v["choices"][0];
        assert!(
            choice.get("matched_stop_sequence").is_none()
                || choice["matched_stop_sequence"].is_null(),
            "render_response must not emit matched_stop_sequence: {choice}"
        );

        // --- streaming path ---
        let chunk = ChatChunk {
            id: "chatcmpl-2".into(),
            model: "claude-sonnet-4".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: None,
                    ..Default::default()
                },
                finish_reason: Some("stop_sequence".into()),
                matched_stop_sequence: Some("</answer>".into()),
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let events = OpenAiIngress.render_chunk(chunk, state.as_mut()).unwrap();
        assert_eq!(events.len(), 1);
        assert!(
            !events[0].data.contains("matched_stop_sequence"),
            "render_chunk must not emit matched_stop_sequence: {}",
            events[0].data
        );
    }

    /// A meta carrying `envelope`, stamped with `dialect` when given.
    fn chat_members_meta(
        envelope: OpenAiChatEnvelope,
        dialect: Option<IngressDialect>,
    ) -> UpstreamMeta {
        let mut meta = UpstreamMeta::default();
        meta.openai_chat = Some(envelope);
        meta.wire_dialect = dialect;
        meta
    }

    /// An envelope carrying `members` at the top level and `choice` under
    /// choice 0.
    fn chat_envelope(members: Value, choice: Value) -> OpenAiChatEnvelope {
        let as_map = |v: Value| match v {
            Value::Object(map) => map,
            other => panic!("fixture is an object: {other}"),
        };
        let mut envelope = OpenAiChatEnvelope::default();
        envelope.members = as_map(members).into_iter().collect();
        envelope.choice_members = BTreeMap::from([(0, as_map(choice))]);
        envelope
    }

    fn finishing_chunk(meta: Option<UpstreamMeta>) -> ChatChunk {
        ChatChunk {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta::default(),
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: meta,
        }
    }

    /// A carried member named like a member the stream render writes never
    /// replaces it, at the chunk top level or on a choice, even when the
    /// render leaves it out; an unreserved member beside them is emitted.
    #[test]
    fn a_carried_chunk_member_never_replaces_a_render_owned_one() {
        // Arrange
        let envelope = chat_envelope(
            json!({"id": "x-id", "object": "x-object", "created": 1, "model": "x-model",
                   "system_fingerprint": "x-fp", "choices": "x", "usage": {"x": 1},
                   "error": {"message": "x"}, "provider": "OpenAI"}),
            json!({"index": 7, "delta": {"content": "x"}, "finish_reason": "x",
                   "matched_stop_sequence": "x", "native_finish_reason": "completed"}),
        );
        let meta = chat_members_meta(envelope, Some(IngressDialect::Chat));
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let payload = render_payload(finishing_chunk(Some(meta)), state.as_mut());

        // Assert
        assert_eq!(payload["id"], "chatcmpl-1");
        assert_eq!(payload["object"], "chat.completion.chunk");
        assert_ne!(payload["created"], 1);
        assert_eq!(payload["model"], "gpt-4o");
        assert_eq!(payload["system_fingerprint"], Value::Null);
        assert!(payload.get("usage").is_none(), "{payload}");
        assert!(payload.get("error").is_none(), "{payload}");
        assert_eq!(payload["provider"], "OpenAI");
        let choice = &payload["choices"][0];
        assert_eq!(choice["index"], 0);
        assert_eq!(choice["delta"], json!({}));
        assert_eq!(choice["finish_reason"], "stop");
        assert!(choice.get("matched_stop_sequence").is_none(), "{choice}");
        assert_eq!(choice["native_finish_reason"], "completed");
    }

    /// Carried chunk and choice members reach the stream client only when
    /// the meta says the upstream body was Chat.
    #[test]
    fn chunk_members_render_only_under_the_chat_stamp() {
        let rows = [
            ("chat stamp", Some(IngressDialect::Chat), true),
            ("anthropic stamp", Some(IngressDialect::Anthropic), false),
            ("no stamp", None, false),
        ];
        for (row, dialect, expected) in rows {
            // Arrange
            let envelope = chat_envelope(
                json!({"provider": "OpenAI"}),
                json!({"native_finish_reason": "completed"}),
            );
            let meta = chat_members_meta(envelope, dialect);
            let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

            // Act
            let payload = render_payload(finishing_chunk(Some(meta)), state.as_mut());

            // Assert
            assert_eq!(
                payload.get("provider").is_some(),
                expected,
                "{row}: {payload}"
            );
            assert_eq!(
                payload["choices"][0].get("native_finish_reason").is_some(),
                expected,
                "{row}: {payload}"
            );
        }
    }

    /// A choice member carried for another choice index lands only on that
    /// choice.
    #[test]
    fn a_carried_choice_member_lands_on_the_choice_of_its_index() {
        // Arrange
        let mut envelope = OpenAiChatEnvelope::default();
        envelope.choice_members = BTreeMap::from([(
            1,
            Map::from_iter([("native_finish_reason".to_string(), json!("length"))]),
        )]);
        let mut chunk = finishing_chunk(Some(chat_members_meta(
            envelope,
            Some(IngressDialect::Chat),
        )));
        let mut second = chunk.choices[0].clone();
        second.index = 1;
        chunk.choices.push(second);
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let payload = render_payload(chunk, state.as_mut());

        // Assert
        assert!(
            payload["choices"][0].get("native_finish_reason").is_none(),
            "{payload}"
        );
        assert_eq!(payload["choices"][1]["native_finish_reason"], "length");
    }

    /// On a complete answer a carried choice member is emitted on its
    /// choice, and one named like a member the render writes never replaces
    /// it.
    #[test]
    fn a_complete_choice_gets_its_carried_members_render_owned_names_reserved() {
        // Arrange
        let envelope = chat_envelope(
            json!({}),
            json!({"index": 9, "message": "x", "finish_reason": "x", "logprobs": "x",
                   "matched_stop_sequence": "x", "native_finish_reason": "completed"}),
        );
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            created: 1_700_000_000,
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
                    extras: Default::default(),
                },
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
                logprobs: None,
            }],
            usage: None,
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: Some(chat_members_meta(envelope, Some(IngressDialect::Chat))),
        };

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        let choice = &v["choices"][0];
        assert_eq!(choice["index"], 0);
        assert_eq!(choice["message"]["content"], "ok");
        assert_eq!(choice["finish_reason"], "stop");
        assert!(choice.get("logprobs").is_none(), "{choice}");
        assert!(choice.get("matched_stop_sequence").is_none(), "{choice}");
        assert_eq!(choice["native_finish_reason"], "completed");
    }

    /// An openai-compat upstream may return a safety refusal on
    /// `message.refusal` (with `content: null`) and a per-choice
    /// `logprobs` object. The OpenAI ingress re-serialize must emit both
    /// so the client still sees `message.refusal` and `choices[].logprobs`.
    #[test]
    fn render_response_preserves_refusal_and_logprobs() {
        // Arrange: canonical response as the openai-compat egress would
        // deserialize it from the upstream wire.
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            created: 1700000000,
            choices: vec![Choice {
                index: 0,
                message: Message {
                    role: Role::Assistant,
                    content: MessageContent::Null,
                    reasoning: None,
                    reasoning_details: Vec::new(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    refusal: Some("I can't help with that.".into()),
                    extras: Map::new(),
                },
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
                logprobs: Some(json!({"content": [{"token": "x", "logprob": -0.2}]})),
            }],
            usage: None,
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        };

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        let choice = &v["choices"][0];
        assert_eq!(choice["message"]["refusal"], "I can't help with that.");
        assert!(choice["message"]["content"].is_null());
        assert_eq!(choice["logprobs"]["content"][0]["token"], "x");
    }

    /// Anthropic/Bedrock cache-read counts arrive on canonical under the
    /// Anthropic-vocabulary `usage.cache_read_input_tokens`. The OpenAI
    /// ingress must ALSO surface them under the standard OpenAI
    /// `usage.prompt_tokens_details.cached_tokens` so an OpenAI cost
    /// tracker sees the cache hit. `cache_read_input_tokens` stays present.
    #[test]
    fn render_response_surfaces_cached_tokens_in_usage() {
        // Arrange
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "claude".into(),
            created: 1700000000,
            choices: vec![],
            usage: Some(Usage {
                prompt_tokens: 10000,
                completion_tokens: 50,
                total_tokens: 10050,
                cache_read_input_tokens: Some(8192),
                ..Default::default()
            }),
            routectl_provider: Some("anthropic-api".into()),
            extras: Default::default(),
            upstream_meta: None,
        };

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert: standard OpenAI field present and equal.
        assert_eq!(
            v["usage"]["prompt_tokens_details"]["cached_tokens"], 8192,
            "cached_tokens must mirror cache_read_input_tokens: {}",
            v["usage"]
        );
        // Anthropic-vocabulary field stays present (additive).
        assert_eq!(v["usage"]["cache_read_input_tokens"], 8192);
    }

    /// No cache tokens -> no `prompt_tokens_details` key at all (no empty
    /// object emitted).
    #[test]
    fn render_response_omits_prompt_tokens_details_without_cache() {
        // Arrange
        let resp = ChatResponse {
            id: "chatcmpl-1".into(),
            model: "gpt-4o".into(),
            created: 1700000000,
            choices: vec![],
            usage: Some(Usage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                ..Default::default()
            }),
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        };

        // Act
        let v = OpenAiIngress.render_response_value(resp).unwrap();

        // Assert
        assert!(
            v["usage"].get("prompt_tokens_details").is_none(),
            "no cache tokens must not emit prompt_tokens_details: {}",
            v["usage"]
        );
    }

    fn finish_reason_response(reason: &str) -> ChatResponse {
        ChatResponse {
            id: "chatcmpl-1".into(),
            model: "claude-sonnet-4".into(),
            created: 1700000000,
            choices: vec![Choice {
                logprobs: None,
                index: 0,
                message: Message {
                    refusal: None,
                    role: Role::Assistant,
                    content: MessageContent::Text("done".into()),
                    reasoning: None,
                    reasoning_details: Vec::new(),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extras: Map::new(),
                },
                finish_reason: Some(reason.into()),
                matched_stop_sequence: None,
            }],
            usage: None,
            routectl_provider: None,
            extras: Default::default(),
            upstream_meta: None,
        }
    }

    /// Non-spec upstream stop values (Anthropic `refusal` /
    /// `pause_turn` / `model_context_window_exceeded`, Bedrock Converse
    /// `guardrail_intervened` / `content_filtered`) must be normalized to
    /// a valid OpenAI `finish_reason` on the OpenAI-out render so no SDK
    /// sees a value it does not expect.
    #[test]
    fn render_response_normalizes_non_spec_finish_reason() {
        // Arrange: each non-spec value paired with its expected OpenAI map.
        let cases = [
            ("refusal", "content_filter"),
            ("guardrail_intervened", "content_filter"),
            ("content_filtered", "content_filter"),
            ("model_context_window_exceeded", "length"),
            ("pause_turn", "stop"),
            ("some_future_reason", "stop"),
            ("stop_sequence", "stop"),
        ];

        for (raw, expected) in cases {
            // Act
            let v = OpenAiIngress
                .render_response_value(finish_reason_response(raw))
                .unwrap();

            // Assert
            assert_eq!(
                v["choices"][0]["finish_reason"], expected,
                "{raw} must map to {expected} on the OpenAI-out render"
            );
        }
    }

    /// Already-valid OpenAI `finish_reason` values pass through the
    /// normalization untouched.
    #[test]
    fn render_response_passes_valid_finish_reason_through() {
        // Arrange
        for valid in [
            "stop",
            "length",
            "tool_calls",
            "content_filter",
            "function_call",
        ] {
            // Act
            let v = OpenAiIngress
                .render_response_value(finish_reason_response(valid))
                .unwrap();

            // Assert
            assert_eq!(
                v["choices"][0]["finish_reason"], valid,
                "valid finish_reason {valid} must pass through untouched"
            );
        }
    }

    /// Streaming analog: a non-spec `finish_reason` on a chunk is
    /// normalized to a valid OpenAI value on the OpenAI-out render.
    #[test]
    fn render_chunk_normalizes_non_spec_finish_reason() {
        // Arrange
        let chunk = ChatChunk {
            id: "chatcmpl-1".into(),
            model: "claude-sonnet-4".into(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: None,
                    ..Default::default()
                },
                finish_reason: Some("model_context_window_exceeded".into()),
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        };
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());

        // Act
        let events = OpenAiIngress.render_chunk(chunk, state.as_mut()).unwrap();

        // Assert
        let payload: Value = serde_json::from_str(&events[0].data).unwrap();
        assert_eq!(payload["choices"][0]["finish_reason"], "length");
    }

    /// The finish_reason normalization is OpenAI-out only: the Anthropic
    /// ingress render must still emit the raw upstream `stop_reason`
    /// (`refusal`) that claude-code depends on.
    #[test]
    fn anthropic_ingress_render_keeps_raw_finish_reason() {
        use crate::ingress::anthropic::AnthropicIngress;

        // Arrange
        let resp = finish_reason_response("refusal");

        // Act
        let v = AnthropicIngress.render_response_value(resp).unwrap();

        // Assert: the Anthropic wire keeps the raw stop_reason, unmapped.
        assert_eq!(v["stop_reason"], "refusal");
    }

    fn keyless_chat_body() -> Value {
        json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}]
        })
    }

    fn headers_from(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    /// One case per allowlisted header SHAPE, including the mixed-case wire
    /// spelling that `HeaderName` normalizes on parse. These pin the shapes
    /// the ingress accepts, not a claim that a given client reaches routectl
    /// by this path.
    #[test]
    fn openai_ingress_lifts_session_key_from_each_allowlisted_header_shape() {
        for name in [
            "x-session-id",
            "X-Session-Id",
            "session_id",
            "agent-session-id",
            "x-task-id",
            "session-id",
        ] {
            let req = OpenAiIngress
                .parse_request_value(&headers_from(&[(name, "sid-1")]), keyless_chat_body())
                .unwrap();
            assert_eq!(
                req.routectl_internal.inbound_session_key.as_deref(),
                Some("sid-1"),
                "header {name} must land the key",
            );
        }
    }

    /// The chat side reaches `prompt_cache_key` through the generic
    /// unknown-field sweep, so this is both the body-path pin and the chat
    /// ingress's only dedicated pin that the field survives the sweep.
    #[test]
    fn openai_ingress_lifts_session_key_from_prompt_cache_key_and_leaves_it_on_the_wire() {
        // Arrange
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "prompt_cache_key": "sid-from-body"
        });

        // Act
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();

        // Assert
        assert_eq!(
            req.routectl_internal.inbound_session_key.as_deref(),
            Some("sid-from-body"),
        );
        // The lift is a COPY: the swept extras entry is still forwarded.
        assert_eq!(
            req.provider_extras
                .as_ref()
                .and_then(|v| v.get("prompt_cache_key"))
                .and_then(Value::as_str),
            Some("sid-from-body"),
        );
    }

    /// The body candidate is read AFTER the extras merge, so an explicitly
    /// sent `provider_extras` object works through the same single read as
    /// the swept top-level key.
    #[test]
    fn openai_ingress_lifts_session_key_from_explicit_provider_extras_prompt_cache_key() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "provider_extras": {"prompt_cache_key": "sid-explicit-extras"}
        });
        let req = OpenAiIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap();
        assert_eq!(
            req.routectl_internal.inbound_session_key.as_deref(),
            Some("sid-explicit-extras"),
        );
    }

    #[test]
    fn openai_ingress_prefers_the_header_over_prompt_cache_key() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "prompt_cache_key": "sid-from-body"
        });
        let req = OpenAiIngress
            .parse_request_value(&headers_from(&[("x-session-id", "sid-from-header")]), body)
            .unwrap();
        assert_eq!(
            req.routectl_internal.inbound_session_key.as_deref(),
            Some("sid-from-header"),
        );
    }

    /// Control: an unrecognized header and no `prompt_cache_key` must yield
    /// today's keyless behavior, never a guessed key.
    #[test]
    fn openai_ingress_yields_no_session_key_without_a_recognized_source() {
        let req = OpenAiIngress
            .parse_request_value(
                &headers_from(&[("x-session-affinity", "unlisted")]),
                keyless_chat_body(),
            )
            .unwrap();
        assert_eq!(req.routectl_internal.inbound_session_key, None);
    }

    #[test]
    fn openai_ingress_header_body_conflict_warns_without_exposing_raw_keys() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "prompt_cache_key": "sid-from-body"
        });

        let events = routectl_testkit::capture_events(|| {
            let req = OpenAiIngress
                .parse_request_value(&headers_from(&[("x-session-id", "sid-from-header")]), body)
                .unwrap();
            // The guardrail logs the conflict; it never changes the outcome.
            assert_eq!(
                req.routectl_internal.inbound_session_key.as_deref(),
                Some("sid-from-header"),
            );
        });

        let conflict_event = events
            .iter()
            .find(|e| e.field("session_key_source_conflict").is_some())
            .unwrap_or_else(|| panic!("expected mismatch WARN, got events: {events:?}"));
        assert_eq!(conflict_event.level, tracing::Level::WARN);
        assert_eq!(
            conflict_event.field("session_key_source_conflict"),
            Some("true"),
        );
        for event in &events {
            assert!(
                !event.message.contains("sid-from-header")
                    && !event.message.contains("sid-from-body"),
                "raw session key must never be logged: {event:?}",
            );
            for (_, v) in &event.fields {
                assert!(
                    v != "sid-from-header" && v != "sid-from-body",
                    "raw session key must never appear in a structured field: {event:?}",
                );
            }
        }
    }

    #[test]
    fn openai_ingress_agreeing_sources_emit_no_conflict_warning() {
        let body = json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "prompt_cache_key": "sid-same"
        });

        let events = routectl_testkit::capture_events(|| {
            let req = OpenAiIngress
                .parse_request_value(&headers_from(&[("x-session-id", "sid-same")]), body)
                .unwrap();
            assert_eq!(
                req.routectl_internal.inbound_session_key.as_deref(),
                Some("sid-same"),
            );
        });

        assert!(
            !events
                .iter()
                .any(|e| e.field("session_key_source_conflict").is_some()),
            "agreeing sources must not fire the conflict guardrail: {events:?}",
        );
    }
}
