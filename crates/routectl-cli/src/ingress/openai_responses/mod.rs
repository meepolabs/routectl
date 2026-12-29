//! OpenAI Responses API ingress (`POST /v1/responses`).
//!
//! Translates an OpenAI Responses request body into the canonical
//! `ChatRequest`. This is roughly the INVERSE of the openai-responses
//! EGRESS (`routectl_providers::openai_responses`): the egress turns a
//! canonical request into a Responses wire body, while this ingress
//! reads a Responses wire body (what a Codex client sends) and produces
//! the canonical hub shape.
//!
//! The Responses API has no role-tagged message envelope: each `input[]`
//! entry is a top-level tagged union (`message` / `reasoning` /
//! `function_call` / `function_call_output`). `parse::translate_request`
//! flattens that union back into canonical `messages[]` plus a
//! `system` lifted from the top-level `instructions` field.
//!
//! Statefulness contract (see `parse.rs`): routectl is stateless. A
//! request carrying `previous_response_id`, `conversation` or
//! `background: true` is rejected with a 4xx because it relies on
//! server-side conversation state routectl never holds; answering anyway
//! would be a silent wrong answer. A request carrying `store: true` is
//! accepted -- the current turn is self-contained -- but the persistence
//! is ignored with a WARN.
//!
//! Layout: this file holds the adapter surface, request parsing, and the
//! statefulness contract. `render.rs` holds the non-streaming renderer
//! and `stream.rs` the SSE stream state machine.

use std::any::Any;
use std::collections::BTreeMap;

use axum::http::HeaderMap;
use routectl_core::wire_check::IngressDialect;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, ResponsesItemMembers, Result};
use serde_json::{Map, Value};

use super::{
    ErrorEnvelopeShape, IngressAdapter, IngressStreamState, RenderContext, ResponseEdits, SseEvent,
    StreamErrorClass, StreamRequestContext,
};

mod breakpoints;
mod claude_reasoning;
mod item_members;
mod item_order;
mod parse;
#[cfg(test)]
#[path = "parse_carrier_tests.rs"]
mod parse_carrier_tests;
#[cfg(test)]
#[path = "parse_summary_display_tests.rs"]
mod parse_summary_display_tests;
#[cfg(test)]
#[path = "parse_tests.rs"]
mod parse_tests;
mod render;
mod stream;
mod stream_carriage;
pub(crate) mod tools;

use parse::translate_request;

/// Note what the parse left out of `req` on its observation slot, so the
/// usage row counts it. Call this right after the slot is installed.
pub(crate) fn note_parse_drops_on_observation(req: &ChatRequest) {
    tools::note_collisions_on_observation(req);
    claude_reasoning::note_thinking_after_search(req);
}

/// OpenAI Responses ingress adapter.
#[derive(Debug, Default)]
pub struct ResponsesIngress;

// ---------------------------------------------------------------------------
// Streaming state
// ---------------------------------------------------------------------------

/// Per-stream state for the Responses SSE renderer.
///
/// The Responses streaming protocol is event-named (like Anthropic, not
/// like OpenAI Chat Completions): the server emits
/// `response.created`, `response.output_item.added`,
/// `response.output_text.delta`, `response.reasoning_summary_text.delta`,
/// `response.function_call_arguments.delta`,
/// `response.output_item.done`, `response.completed`, etc. -- every
/// event carries a monotonic `sequence_number` and most carry an
/// `output_index`. The renderer runs a state machine that maps
/// canonical `ChatChunk`s onto that event sequence, mirroring the egress
/// `sse.rs` reader in reverse and the anthropic ingress
/// `AnthropicStreamState` in spirit.
///
/// The canonical delta stream is single-choice and delta-only: at most
/// one message/reasoning item is "open" at a time, and tool calls
/// buffer by index then flush together (mirroring how the anthropic
/// ingress buffers `tool_blocks` and flushes them at the terminal
/// chunk). Item boundaries are synthesized: a new kind supersedes and
/// closes the prior open item; everything left open flushes at EOS.
#[derive(Debug, Default)]
pub struct ResponsesStreamState {
    /// Have we emitted the opening `response.created` event yet? Set on
    /// the first chunk.
    started: bool,
    /// True once the terminal `response.completed` /
    /// `response.incomplete` / `response.failed` event was emitted.
    /// Idempotency guard for `render_eos` / `render_error_eos`.
    finished: bool,
    /// Monotonic `sequence_number` counter stamped on every emitted
    /// event (the Responses protocol requires it to increase by one per
    /// event across the whole stream).
    sequence_number: u64,
    /// Next `output_index` to allocate for a new output item.
    next_output_index: u64,
    /// The single currently-open text/reasoning output item, if any.
    /// Tool calls are buffered separately in `tool_buffers` and flushed
    /// together, so they do not occupy this slot.
    open: Option<OpenOutputItem>,
    /// Buffered function-call items keyed by the canonical tool_call
    /// `index`. Accumulates id/name/arguments across deltas; flushed as
    /// `output_item.added` -> `function_call_arguments.delta` -> `.done`
    /// -> `output_item.done` at the terminal chunk / EOS.
    tool_buffers: Vec<ToolCallBuffer>,
    /// Response id echoed on every event (`resp_...`); cached from the
    /// first chunk or synthesized when the upstream omitted one.
    response_id: Option<String>,
    /// Model label echoed on `response.created` / `response.completed`.
    response_model: Option<String>,
    /// `created_at` echoed on the response object: the upstream Responses
    /// `created_at` carried on a chunk's `upstream_meta`, else 0 (canonical
    /// chunks do not model `created`), matching the non-stream renderer's
    /// handling of a zero `ChatResponse.created`.
    created_at: i64,
    /// Buffered `finish_reason` from a terminal chunk, flushed into the
    /// `response.completed` status at EOS (mirrors the anthropic
    /// ingress `pending_finish_reason`).
    pending_finish_reason: Option<String>,
    /// Accumulated usage from the terminal/usage chunk, rendered into
    /// the `response.completed` body.
    pending_usage: Option<routectl_core::UsageDelta>,
    /// Accumulated assistant content per upstream message item, in
    /// first-seen order, replayed into the `response.completed` body as one
    /// message item each. A stream whose chunks identify no item
    /// accumulates into one entry, which renders exactly like the
    /// non-stream render's single message item.
    message_texts: Vec<MessageText>,
    /// The upstream message item the latest text chunk belonged to. A
    /// text chunk that identifies no item continues this one.
    message_source: MessageSource,
    /// The `content` position of the upstream part the latest text or
    /// refusal chunk belonged to, when the parser named it.
    message_part: Option<u32>,
    /// The content parts streamed into the CURRENT open message item, the
    /// last one still open; reset each time a new message item opens, so a
    /// superseded item closes with only its own content.
    current_parts: Vec<StreamedPart>,
    /// Accumulated reasoning details (summary / text / encrypted),
    /// replayed into the completed body's `reasoning` items.
    reasoning_accumulator: Vec<routectl_core::ReasoningDetail>,
    /// Upstream output items the canonical chunk does not model, each with
    /// the `output_index` it streamed at, in arrival order. The completed
    /// body holds each at that same index.
    carried_items: Vec<(u64, Value)>,
    /// Upstream output item members carried from each item's
    /// `output_item.added`, emitted on the item's own `output_item.added`.
    added_item_members: ResponsesItemMembers,
    /// Upstream output item members carried from each item's
    /// `output_item.done`, emitted on the item's own `output_item.done` and
    /// in the completed body.
    done_item_members: ResponsesItemMembers,
    /// Bare tool name -> the namespace the client declared it in, stamped
    /// onto each returned `function_call` item.
    tool_namespaces: BTreeMap<String, String>,
    /// Unmodeled top-level members of the upstream's terminal response,
    /// emitted on the `response.completed` body.
    response_members: Map<String, Value>,
    /// Upstream events and event members carried from a Responses upstream,
    /// held until the item or event they belong to is emitted.
    carried: stream_carriage::CarriedState,
    /// The reply's Claude reasoning items and whether they stream yet.
    claude: claude_reasoning::ClaudeStreamHold,
}

/// One open Responses output item, tagged with the canonical channel
/// feeding it, carrying the dense `output_index` it was allocated.
#[derive(Debug, Clone)]
enum OpenOutputItem {
    /// An assistant `message` item streaming `output_text` and `refusal`
    /// parts, which `ResponsesStreamState::current_parts` holds. `source`
    /// is the upstream message item it renders.
    Text {
        output_index: u64,
        source: MessageSource,
    },
    /// A `reasoning` item streaming summary / text deltas. `detail_id`
    /// groups emitted details (matching the non-stream renderer's
    /// id-grouping); the
    /// summary/text detail payloads accumulate so the closing
    /// `output_item.done` carries the full reasoning item. `summary_index`
    /// / `content_index` are per-item part counters: they advance once per
    /// streamed-native Summary / Text detail so each delta carries the
    /// part index a strict Responses client keys on, matching the
    /// completed body's `summary[]` / `content[]` ordering. `open_part` is
    /// the part the last streamed delta went to, so the next delta of that
    /// vendor part keeps it and any other closes it.
    Reasoning {
        output_index: u64,
        detail_id: Option<String>,
        summary_index: u64,
        content_index: u64,
        open_part: Option<OpenReasoningPart>,
    },
}

/// A streamed reasoning part whose `done` events are still owed: the vendor
/// part it renders (`None`: a detail with no index, which no later detail
/// joins), whether it is a summary part, the index it took, and its text so
/// far.
#[derive(Debug, Clone)]
struct OpenReasoningPart {
    key: Option<render::ReasoningPartKey>,
    is_summary: bool,
    index: u64,
    text: String,
}

/// The upstream `message` item streamed text belongs to, as the parser
/// identified it: by its key when it sent one, else by its id alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MessageSource {
    /// The item's id, echoed on the item the render opens for it.
    id: Option<String>,
    /// The parser's key for the item, under which its parts' carried
    /// members are found.
    key: Option<routectl_core::MessageItemKey>,
    /// How many converted searches came before the text, for a reply whose
    /// upstream names no message items.
    after_searches: usize,
}

impl MessageSource {
    /// The one upstream `output_text` part `part` of this item is, when it
    /// is exactly one. Only then do that part's carried members describe
    /// the text; a text joined from several parts takes none.
    fn upstream_part(&self, part: &StreamedPart) -> Option<(routectl_core::MessageItemKey, u32)> {
        match (&self.key, part.kind, part.upstream.as_slice()) {
            (Some(key), PartKind::Text, [index]) => Some((key.clone(), *index)),
            _ => None,
        }
    }

    /// [`Self::upstream_part`] of the only text part among `parts`.
    fn sole_part(&self, parts: &[StreamedPart]) -> Option<(routectl_core::MessageItemKey, u32)> {
        let mut texts = parts.iter().filter(|part| part.kind == PartKind::Text);
        let sole = texts.next().filter(|_| texts.next().is_none())?;
        self.upstream_part(sole)
    }
}

/// What a message item's content part holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartKind {
    Text,
    Refusal,
}

/// One content part streamed for a message item, with the upstream parts
/// its text came from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamedPart {
    kind: PartKind,
    text: String,
    /// The length of `text` in characters, kept as it grows.
    chars: usize,
    upstream: Vec<u32>,
    /// The citations of its text, for a reply whose citations were converted.
    annotations: Vec<Value>,
}

/// The content streamed for one upstream message item.
#[derive(Debug, Clone)]
struct MessageText {
    source: MessageSource,
    parts: Vec<StreamedPart>,
}

/// Buffered function-call item under construction across argument
/// deltas. Mirrors the anthropic ingress `ToolBlockState`.
#[derive(Debug, Default, Clone)]
struct ToolCallBuffer {
    id: String,
    name: String,
    arguments: String,
}

impl IngressStreamState for ResponsesStreamState {
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

impl IngressAdapter for ResponsesIngress {
    fn id(&self) -> &'static str {
        "openai-responses"
    }

    fn dialect(&self) -> IngressDialect {
        IngressDialect::Responses
    }

    fn error_envelope_shape(&self) -> ErrorEnvelopeShape {
        // Responses clients (Codex, the OpenAI SDK) parse the flat
        // OpenAI error envelope `{"error":{"message","type","code"}}`.
        ErrorEnvelopeShape::OpenAi
    }

    fn parse_request(&self, headers: &HeaderMap, body: &[u8]) -> Result<ChatRequest> {
        // Materialize the wire body once from the raw request bytes.
        // The Responses dialect keeps its Value-based walk (its
        // pre-deserialization mutations are load-bearing forward-compat
        // surface) -- neutral vs the prior extractor-owned parse. A
        // top-level syntax error surfaces as `Error::Json`.
        let body: Value = serde_json::from_slice(body).map_err(routectl_core::Error::Json)?;
        // Trace-level ingress body for triage; inherits the parent
        // span's request_id and honors ROUTECTL_LOG_REDACT_PROMPTS=1.
        // Mirrors the openai / anthropic ingress.
        routectl_core::trace_ingress_body("openai-responses", &body);
        // Companion structural summary -- one TRACE line of stable,
        // prompt-content-free fields for the smart-heartbeat validator.
        routectl_core::trace_structural_summary("ingress", "ingress", "openai-responses", &body);
        translate_request(headers, body)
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
        ctx: &RenderContext,
        edits: &mut ResponseEdits,
    ) -> Result<bytes::Bytes> {
        let details = resp
            .choices
            .first()
            .map_or(&[][..], |c| &c.message.reasoning_details[..]);
        if !claude_reasoning::renders(details) {
            claude_reasoning::note_withheld();
        }
        crate::ingress::render_value_to_bytes(
            self.id(),
            render::render_responses_response_declared(resp, &ctx.tool_namespaces, edits)?,
        )
    }

    fn new_stream_state(&self, ctx: &StreamRequestContext) -> Box<dyn IngressStreamState> {
        Box::new(ResponsesStreamState {
            tool_namespaces: ctx.render.tool_namespaces.clone(),
            ..ResponsesStreamState::default()
        })
    }

    fn render_chunk(
        &self,
        chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
    ) -> Result<Vec<SseEvent>> {
        self.render_chunk_declared(chunk, state, &mut ResponseEdits::default())
    }

    fn render_chunk_declared(
        &self,
        chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
        edits: &mut ResponseEdits,
    ) -> Result<Vec<SseEvent>> {
        stream::render_chunk_declared(chunk, stream::state_mut(state), edits)
    }

    fn render_eos(&self, state: &mut dyn IngressStreamState) -> Vec<SseEvent> {
        self.render_eos_declared(state, &mut ResponseEdits::default())
    }

    fn render_eos_declared(
        &self,
        state: &mut dyn IngressStreamState,
        edits: &mut ResponseEdits,
    ) -> Vec<SseEvent> {
        stream::render_eos_declared(stream::state_mut(state), edits)
    }

    fn render_error_eos(
        &self,
        state: &mut dyn IngressStreamState,
        error: &dyn std::fmt::Display,
        class: &StreamErrorClass,
    ) -> Vec<SseEvent> {
        stream::render_error_eos_internal(stream::state_mut(state), error, class)
    }
}
