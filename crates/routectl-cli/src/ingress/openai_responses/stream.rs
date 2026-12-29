//! OpenAI Responses SSE lifecycle renderer.
//!
//! This is the INVERSE of the openai-responses EGRESS SSE reader
//! (`routectl_providers::openai_responses::sse`): the egress consumes
//! `response.*` events into canonical `ChatChunk`s; this renderer
//! PRODUCES those same events from canonical `ChatChunk` deltas.
//!
//! The canonical chunk stream is delta-only -- it carries `delta.content`
//! (text), `delta.reasoning_details`, `delta.tool_calls`, a terminal
//! `finish_reason`, and `usage`, but NO explicit item start/end signals.
//! The Responses SSE protocol is a fully bracketed lifecycle:
//!
//! ```text
//! response.created
//!   -> response.output_item.added (message)
//!        -> response.content_part.added (output_text)
//!             -> response.output_text.delta*
//!        -> response.output_text.done
//!        -> response.content_part.done
//!        (a refusal part: the same bracket around response.refusal.delta*
//!         and response.refusal.done)
//!   -> response.output_item.done
//!   ... (reasoning / function_call items) ...
//! response.completed
//! ```
//!
//! So this state machine SYNTHESIZES the item/part brackets: it opens an
//! item the first time a kind appears, routes subsequent deltas to it,
//! and closes it (emitting the `*.done` + `output_item.done`) when a
//! different item supersedes it or at EOS. This mirrors how the
//! anthropic ingress (`ingress::anthropic::stream`) opens/closes
//! `content_block_start`/`stop` from the same delta stream.
//!
//! Index scheme:
//! - `sequence_number` increments by one for EVERY emitted event across
//!   the whole stream (Responses protocol requirement).
//! - `output_index` is a dense per-item counter (message / reasoning /
//!   each function_call gets the next value).
//! - `content_index` counts the content parts of a message item. Text
//!   joins one `output_text` part until a refusal part supersedes it.
//!
//! Completed-body parity: the renderer accumulates streamed text, Responses
//! reasoning details, and tool calls, then builds their item shapes through the
//! non-stream renderer (`render::render_responses_response_declared`). Claude
//! and carried items are inserted at the output indices where they streamed,
//! so the terminal body matches the item lifecycles the client observed.

use serde_json::{Map, Value, json};
use uuid::Uuid;

use routectl_core::{
    ChatChunk, ChatResponse, ChunkDelta, ContentPart, KnownContentPart, Message, MessageContent,
    MessageItemKey, OpaqueSseEvent, ReasoningDetail, ReasoningDetailKind, ResponsesEnvelope,
    ResponsesItemMembers, Result, Role, UpstreamMeta, Usage, UsageDelta, is_responses_family,
    renders_reasoning_format, renders_unknowns, schema::Choice,
};

use routectl_core::wire_check::{EditKind, EditSite, IngressDialect};

use crate::ingress::{IngressStreamState, ResponseEdits, SseEvent, StreamErrorClass};

use super::render::{
    ANNOTATIONS, PAUSED, ReasoningItemBuilder, ReasoningPartKey, accumulate_reasoning_detail,
    citation_at, declare_error_omission, declare_message_item_status, declare_status_rebuild,
    function_call_item, message_item, output_text_block, reasoning_item,
    render_responses_response_declared, shown_text, stamp_namespace, status_from_finish_reason,
    with_function_call_members, with_message_members, with_part_members, with_reasoning_members,
    with_response_members,
};
use super::stream_carriage::{
    merge_held_members, note_opened, replay_carried, replay_held, withhold_unplaced,
};
use super::{
    MessageSource, MessageText, OpenOutputItem, OpenReasoningPart, PartKind, ResponsesStreamState,
    StreamedPart, ToolCallBuffer, claude_reasoning,
};

/// Per-stream cap on the number of buffered function-call indices. A
/// legitimate turn emits a small handful of parallel tool calls; an
/// adversarial upstream could stream thousands of distinct indices to
/// drive the buffer toward OOM. 4096 mirrors the anthropic ingress cap.
const MAX_TOOL_CALL_INDEX: usize = 4096;

/// Downcast the boxed stream state to the concrete Responses state.
/// Panics on a mismatched concrete type -- a wiring bug (the handler
/// pairs `new_stream_state` with `render_chunk` for the same adapter),
/// never a runtime input condition.
pub(super) fn state_mut(s: &mut dyn IngressStreamState) -> &mut ResponsesStreamState {
    s.as_any_mut()
        .downcast_mut::<ResponsesStreamState>()
        .expect("ResponsesIngress::render_chunk got a non-Responses stream state")
}

// ---------------------------------------------------------------------------
// render_chunk
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(super) fn render_chunk_internal(
    chunk: ChatChunk,
    state: &mut ResponsesStreamState,
) -> Result<Vec<SseEvent>> {
    render_chunk_declared(chunk, state, &mut ResponseEdits::default())
}

/// Render one chunk, declaring into `edits` every response edit the render
/// makes on purpose. The terminal body's `status` is fixed by the first
/// finish reason stashed here, so its rebuild is declared here too.
pub(super) fn render_chunk_declared(
    chunk: ChatChunk,
    state: &mut ResponsesStreamState,
    edits: &mut ResponseEdits,
) -> Result<Vec<SseEvent>> {
    let mut events: Vec<SseEvent> = Vec::new();

    // Post-completion straggler guard: once the terminal event fired,
    // any further chunk would land after `response.completed` (a
    // protocol violation). Drop with a WARN so the misbehaving upstream
    // is visible without breaking the wire.
    if state.finished {
        tracing::warn!(
            "openai-responses ingress: dropping chunk after terminal event \
             (has_delta={}, has_finish={}, has_usage={})",
            !chunk.choices.is_empty(),
            chunk
                .choices
                .first()
                .and_then(|c| c.finish_reason.as_deref())
                .is_some(),
            chunk.usage.is_some(),
        );
        return Ok(events);
    }

    capture_identity(&chunk, state);
    capture_item_members(&chunk, state);
    let (members, others): (Vec<_>, Vec<_>) = carried_events(&chunk)
        .partition(|event| matches!(event, OpaqueSseEvent::KnownEventExtras { .. }));
    // Members of the event this chunk stands for are held before the
    // render's own events for it go out, so they merge into them.
    for event in members {
        replay_carried(event, state, &mut events, edits);
    }
    ensure_created(state, &mut events);

    let is_from_messages =
        renders_unknowns(IngressDialect::Anthropic, chunk.upstream_meta.as_ref());
    if is_from_messages {
        emit_converted_events(&chunk, state, &mut events, edits);
    } else {
        for opaque in others {
            emit_opaque_event(opaque, state, &mut events, edits);
        }
    }
    let usage = renderable_usage(&chunk);
    if let Some(choice) = chunk.choices.first() {
        emit_delta_events(&choice.delta, state, &mut events, edits);
        if let Some(fr) = choice.finish_reason.as_deref() {
            if state.pending_finish_reason.is_none() {
                declare_status_rebuild(Some(fr), edits);
            }
            stash_finish(fr, usage, state);
        }
    } else if let Some(usage) = usage {
        // Trailing usage-only chunk (OpenAI-compat upstreams emit
        // usage in a separate final chunk). Stash it for the
        // completed body; render_eos flushes the terminal event.
        state.pending_usage = Some(usage);
    }

    Ok(events)
}

/// The chunk's opaque events, less the carried events and members of a
/// chunk not parsed from a Responses body, which this render never emits.
fn carried_events(chunk: &ChatChunk) -> impl Iterator<Item = &OpaqueSseEvent> {
    let renders = renders_unknowns(IngressDialect::Responses, chunk.upstream_meta.as_ref());
    chunk.opaque_events.iter().filter(move |event| {
        renders
            || !matches!(
                event,
                OpaqueSseEvent::KnownEventExtras { .. } | OpaqueSseEvent::UnknownEvent { .. }
            )
    })
}

/// The chunk's usage as this render may emit it: the upstream usage
/// members ride along only on a chunk parsed from a Responses body.
fn renderable_usage(chunk: &ChatChunk) -> Option<UsageDelta> {
    let mut usage = chunk.usage.clone()?;
    if !renders_unknowns(IngressDialect::Responses, chunk.upstream_meta.as_ref()) {
        usage.extras.clear();
    }
    Some(usage)
}

/// Cache the response id / model / created_at from the first chunk that
/// carries them. All are tolerated as missing on the wire (canonical
/// chunks may omit id/model; canonical has no `created` on a chunk, so
/// `created_at` comes only from an upstream Responses envelope). A chunk
/// carrying an upstream message item id marks the item its text belongs to.
fn capture_identity(chunk: &ChatChunk, state: &mut ResponsesStreamState) {
    if !chunk.id.is_empty() && state.response_id.is_none() {
        state.response_id = Some(chunk.id.clone());
    }
    if !chunk.model.is_empty() && state.response_model.is_none() {
        state.response_model = Some(chunk.model.clone());
    }
    let Some(meta) = chunk.upstream_meta.as_ref() else {
        return;
    };
    if let Some(created_at) = meta.responses_created_at()
        && !state.started
    {
        state.created_at = created_at;
    }
    capture_message_source(meta, state);
}

/// Mark the upstream message item and `output_text` part the chunk's text
/// belongs to. The parser names the part on the first text of each part,
/// with its item's key: a new key is a new item, whatever its id. A chunk
/// naming only an id (no key) marks the item by that id.
fn capture_message_source(meta: &UpstreamMeta, state: &mut ResponsesStreamState) {
    let id = meta.responses_message_item_id().map(str::to_owned);
    match meta.responses_message_part() {
        Some((key, index)) => {
            if state.message_source.key.as_ref() != Some(key) {
                state.message_source = MessageSource {
                    id,
                    key: Some(key.clone()),
                    after_searches: 0,
                };
            }
            state.message_part = Some(*index);
        }
        None if id.is_some() => {
            state.message_source = MessageSource {
                id,
                ..MessageSource::default()
            };
            state.message_part = None;
        }
        None => {}
    }
}

/// Hold the output item members a Responses-parsed chunk carries until the
/// item they belong to is emitted: an item opens and closes on this
/// render's own lifecycle, never before its upstream counterpart did.
fn capture_item_members(chunk: &ChatChunk, state: &mut ResponsesStreamState) {
    if !renders_unknowns(IngressDialect::Responses, chunk.upstream_meta.as_ref()) {
        return;
    }
    let Some(envelope) = chunk
        .upstream_meta
        .as_ref()
        .and_then(|meta| meta.openai_responses.as_ref())
    else {
        return;
    };
    state.added_item_members = envelope
        .added_item_members
        .clone()
        .merge(std::mem::take(&mut state.added_item_members));
    state.done_item_members = envelope
        .item_members
        .clone()
        .merge(std::mem::take(&mut state.done_item_members));
    for (key, value) in &envelope.extras {
        state
            .response_members
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
}

/// The members of each finished item: those its `output_item.done`
/// carried, else, for an item whose done event never came, those its
/// `output_item.added` carried.
fn finished_item_members(state: &ResponsesStreamState) -> ResponsesItemMembers {
    state
        .done_item_members
        .clone()
        .merge(state.added_item_members.clone())
}

/// Emit `response.created` (+ `response.in_progress`) exactly once.
fn ensure_created(state: &mut ResponsesStreamState, events: &mut Vec<SseEvent>) {
    if state.started {
        return;
    }
    state.started = true;
    let created = response_skeleton(state, "in_progress", Vec::new(), None);
    push_response_event(state, events, "response.created", created.clone());
    push_response_event(state, events, "response.in_progress", created);
}

/// Route one canonical delta onto the open item(s). Text and reasoning
/// open/close incrementally; tool calls buffer for a terminal flush.
fn emit_delta_events(
    delta: &ChunkDelta,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    if let Some(text) = delta.content.as_deref()
        && !text.is_empty()
    {
        release_claude_items(state, events);
        emit_part_delta(PartKind::Text, text, state, events, edits);
    }

    if let Some(refusal) = delta.refusal.as_deref()
        && !refusal.is_empty()
    {
        release_claude_items(state, events);
        emit_part_delta(PartKind::Refusal, refusal, state, events, edits);
    }

    for d in &delta.reasoning_details {
        emit_reasoning_detail(d, state, events, edits);
    }

    if let Some(tcs) = delta.tool_calls.as_ref() {
        for tc in tcs {
            buffer_tool_call(tc, state);
        }
        declare_buffered_namespace_stamps(state, edits);
    }
}

/// The calls are rendered only at end of stream, which has no edit
/// collector and is the first point their output index is known, so a
/// namespaced call is declared here, at any output index.
fn declare_buffered_namespace_stamps(state: &ResponsesStreamState, edits: &mut ResponseEdits) {
    if state
        .tool_buffers
        .iter()
        .any(|buf| state.tool_namespaces.contains_key(&buf.name))
    {
        edits.declare(
            EditSite::ResponsesNamespaceStamp,
            "/output/*/namespace",
            EditKind::Add,
        );
    }
}

// ---------------------------------------------------------------------------
// Message item lifecycle
// ---------------------------------------------------------------------------

/// Stream `text` into the message item it belongs to, opening the item and
/// the part of `kind` it extends when they are not open.
fn emit_part_delta(
    kind: PartKind,
    text: &str,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    let (output_index, opened) = ensure_message_item(state, events, edits);
    accumulate_message_part(state, kind, text);
    let open_parts = state.current_parts.len();
    append_part(&mut state.current_parts, kind, state.message_part, text);
    let content_index = state.current_parts.len() - 1;
    let item_id = state.message_source.id.clone();
    if content_index == open_parts {
        if let Some(superseded) = content_index.checked_sub(1) {
            let source = state.message_source.clone();
            close_message_part(output_index, &source, superseded, state, events);
        }
        push_event(
            state,
            events,
            "response.content_part.added",
            with_item_id(
                item_id.as_deref(),
                json!({
                    "output_index": output_index,
                    "content_index": content_index,
                    "part": part_block(kind, ""),
                }),
            ),
        );
    }
    if let Some(item) = opened {
        replay_held(&item, state, events, edits);
    }
    let event_name = match kind {
        PartKind::Text => "response.output_text.delta",
        PartKind::Refusal => "response.refusal.delta",
    };
    push_event(
        state,
        events,
        event_name,
        with_item_id(
            item_id.as_deref(),
            json!({
                "output_index": output_index,
                "content_index": content_index,
                "delta": text,
            }),
        ),
    );
}

/// Emit what the blocks of a Claude reply that ended with `chunk` became, in
/// their order: the citations of a text block stand on the open part, which
/// the item of a search closes.
fn emit_converted_events(
    chunk: &ChatChunk,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    for event in &chunk.opaque_events {
        match event {
            OpaqueSseEvent::OutputItem { .. } => {
                // A Claude reply names no message items: the thinking before
                // a search goes out first, and the text after it starts
                // another item.
                release_claude_items(state, events);
                emit_opaque_event(event, state, events, edits);
                state.message_source.after_searches += 1;
            }
            OpaqueSseEvent::KnownEventExtras { members, .. } => {
                if let Some(citations) = members.get(ANNOTATIONS).and_then(Value::as_array) {
                    emit_annotations(citations, state, events);
                }
            }
            OpaqueSseEvent::UnknownEvent { .. } => {}
            _ => emit_opaque_event(event, state, events, edits),
        }
    }
}

/// Emit the converted `citations` of a Claude text block that ended, and keep
/// them for the closing events. The block's text is the end of the open part,
/// so each span moves from the block to the part.
fn emit_annotations(
    citations: &[Value],
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
) {
    let Some(OpenOutputItem::Text {
        output_index,
        source,
    }) = state.open.clone()
    else {
        return;
    };
    let Some(content_index) = state.current_parts.len().checked_sub(1) else {
        return;
    };
    let mut entries = state.message_texts.iter_mut().rev();
    let entry = entries.find(|e| e.source == source);
    if let Some(part) = entry.and_then(|entry| entry.parts.last_mut()) {
        part.annotate(citations);
    }
    let part = &mut state.current_parts[content_index];
    let first = part.annotations.len();
    part.annotate(citations);
    let added = part.annotations[first..].to_vec();
    for (at, annotation) in added.into_iter().enumerate() {
        push_event(
            state,
            events,
            "response.output_text.annotation.added",
            with_item_id(
                source.id.as_deref(),
                json!({
                    "output_index": output_index,
                    "content_index": content_index,
                    "annotation_index": first + at,
                    "annotation": annotation,
                }),
            ),
        );
    }
}

impl StreamedPart {
    /// Add `citations`, each spanning the whole block that ends this part's
    /// text and counted from that block's start.
    fn annotate(&mut self, citations: &[Value]) {
        let block = citations.first().and_then(|c| c["end_index"].as_u64());
        let block = usize::try_from(block.unwrap_or_default()).unwrap_or(usize::MAX);
        let offset = self.chars.saturating_sub(block);
        let placed = citations.iter().map(|c| citation_at(c, offset));
        self.annotations.extend(placed);
    }

    /// The content block this part is, whole.
    fn block(&self) -> Value {
        match self.kind {
            PartKind::Text => output_text_block(&self.text, self.annotations.clone()),
            PartKind::Refusal => part_block(self.kind, &self.text),
        }
    }
}

/// Append `text` to the completed-body accumulator of the upstream
/// message item it belongs to, opening an entry the first time an item
/// is seen.
fn accumulate_message_part(state: &mut ResponsesStreamState, kind: PartKind, text: &str) {
    let part = state.message_part;
    let source = &state.message_source;
    let entry = match state
        .message_texts
        .iter()
        .rposition(|entry| entry.source == *source)
    {
        Some(at) => &mut state.message_texts[at],
        None => {
            state.message_texts.push(MessageText {
                source: source.clone(),
                parts: Vec::new(),
            });
            state.message_texts.last_mut().expect("just pushed")
        }
    };
    append_part(&mut entry.parts, kind, part, text);
}

/// Append `text` from the upstream part at `upstream` to the last of
/// `parts` when it continues that part, else as a new one. Text continues
/// a text part whatever upstream part it came from, as the non-stream
/// render joins it; a refusal continues only its own upstream part.
fn append_part(parts: &mut Vec<StreamedPart>, kind: PartKind, upstream: Option<u32>, text: &str) {
    let continues = parts.last().is_some_and(|last| {
        last.kind == kind
            && (kind == PartKind::Text || last.upstream.as_slice() == upstream.as_slice())
    });
    if !continues {
        parts.push(StreamedPart {
            kind,
            text: String::new(),
            chars: 0,
            upstream: Vec::new(),
            annotations: Vec::new(),
        });
    }
    let last = parts.last_mut().expect("a part to append to");
    last.text.push_str(text);
    last.chars += text.chars().count();
    if let Some(upstream) = upstream
        && !last.upstream.contains(&upstream)
    {
        last.upstream.push(upstream);
    }
}

/// Whether `part` is all the upstream item `source` streamed of that part:
/// an item the render reopened after another one closes with only some of it.
fn is_whole_part(
    state: &ResponsesStreamState,
    source: &MessageSource,
    part: &StreamedPart,
) -> bool {
    state
        .message_texts
        .iter()
        .rev()
        .any(|entry| entry.source == *source && entry.parts.contains(part))
}

/// The content block of a `kind` part holding `text`.
fn part_block(kind: PartKind, text: &str) -> Value {
    match kind {
        PartKind::Text => output_text_block(text, Vec::new()),
        PartKind::Refusal => json!({"type": "refusal", "refusal": text}),
    }
}

fn part_blocks(parts: &[StreamedPart]) -> Vec<Value> {
    parts.iter().map(StreamedPart::block).collect()
}

/// Close the open message item's part at `content_index`: its whole text,
/// then the part itself.
fn close_message_part(
    output_index: u64,
    source: &MessageSource,
    content_index: usize,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
) {
    let part = state.current_parts[content_index].clone();
    let upstream = source
        .upstream_part(&part)
        .filter(|_| is_whole_part(state, source, &part));
    let done_part = with_part_members(
        part.block(),
        content_index,
        &finished_item_members(state),
        upstream.as_ref(),
    );
    let (event_name, member) = match part.kind {
        PartKind::Text => ("response.output_text.done", "text"),
        PartKind::Refusal => ("response.refusal.done", "refusal"),
    };
    push_event(
        state,
        events,
        event_name,
        with_item_id(
            source.id.as_deref(),
            json!({
                "output_index": output_index,
                "content_index": content_index,
                member: part.text,
            }),
        ),
    );
    push_event(
        state,
        events,
        "response.content_part.done",
        with_item_id(
            source.id.as_deref(),
            json!({
                "output_index": output_index,
                "content_index": content_index,
                "part": done_part,
            }),
        ),
    );
}

/// Open a `message` item unless one for the current upstream message item
/// is already open, closing any superseded item first. Returns its
/// `output_index`, and the item when this call opened it: the caller
/// replays the events held for it once its first part is open.
fn ensure_message_item(
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) -> (u64, Option<Value>) {
    if let Some(OpenOutputItem::Text {
        output_index,
        source,
    }) = &state.open
        && *source == state.message_source
    {
        return (*output_index, None);
    }
    close_open_item(state, events);
    let output_index = alloc_output_index(state);
    if let Ok(index) = usize::try_from(output_index) {
        declare_message_item_status(index, edits);
    }
    let source = state.message_source.clone();
    let added = with_message_members(
        message_item(source.id.as_deref(), "in_progress", Vec::new()),
        &state.added_item_members,
        None,
    );
    note_opened(&added, output_index, &mut state.carried);
    state.open = Some(OpenOutputItem::Text {
        output_index,
        source,
    });
    state.current_parts.clear();
    push_event(
        state,
        events,
        "response.output_item.added",
        json!({
            "output_index": output_index,
            "item": added.clone(),
        }),
    );
    (output_index, Some(added))
}

// ---------------------------------------------------------------------------
// Reasoning item lifecycle
// ---------------------------------------------------------------------------

fn emit_reasoning_detail(
    d: &ReasoningDetail,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    if claude_reasoning::is_claude(d) {
        emit_claude_detail(d, state, events);
        return;
    }

    // Every detail rides into the completed body via the accumulator
    // (the non-stream renderer filters to the Responses format when
    // building it).
    accumulate_reasoning(&mut state.reasoning_accumulator, d);

    // Only Responses-family reasoning participates in the streamed
    // lifecycle. A foreign-format detail (normal when the turn went to a
    // non-Responses upstream) must NOT open an item or emit a delta:
    // gating only the delta would still leak an `output_index` gap via
    // `ensure_reasoning_item` and absent it from the completed body.
    if !renders_reasoning_format(IngressDialect::Responses, d.format.as_deref()) {
        return;
    }

    release_claude_items(state, events);
    let output_index = ensure_reasoning_item(d.id.clone(), state, events, edits);
    let event_name = match d.kind {
        ReasoningDetailKind::Summary => "response.reasoning_summary_text.delta",
        ReasoningDetailKind::Text => "response.reasoning_text.delta",
        // Encrypted details have no incremental delta channel; the
        // signature rides out on the item.done body (mirrors the egress
        // `handle_item_done`). Nothing to stream here.
        ReasoningDetailKind::Encrypted => return,
        // Unrecognized kind: no delta channel is defined for it
        // either, same reasoning as Encrypted.
        ReasoningDetailKind::Other(_) => return,
    };
    let Some(text) = shown_text(d) else {
        return;
    };
    // Advance the per-item part counter only for a detail that actually
    // streams, so the streamed part indices match the completed body's
    // `summary[]` / `content[]` positions one-for-one.
    let is_summary = matches!(d.kind, ReasoningDetailKind::Summary);
    let part_index = enter_reasoning_part(ReasoningPartKey::of(d), is_summary, text, state, events);
    let index_key = if is_summary {
        "summary_index"
    } else {
        "content_index"
    };
    let data = reasoning_part_event(
        (output_index, d.id.as_deref()),
        (index_key, part_index),
        ("delta", json!(text)),
    );
    push_event(state, events, event_name, data);
}

/// Add `d` to the accumulated `details`. Responses-family text that
/// continues the last part of its item joins that part's detail, as the item
/// render joins them, so an item's id is kept once per part and not once per
/// delta. Any other detail renders no item here and may have an id of its
/// own per delta, so none is searched for.
fn accumulate_reasoning(details: &mut Vec<ReasoningDetail>, d: &ReasoningDetail) {
    let part = ReasoningPartKey::of(d);
    if is_responses_family(d.format.as_deref())
        && part.is_some()
        && let Some(text) = d.payload.get("text").and_then(Value::as_str)
        && let Some(last) = details.iter_mut().rev().find(|last| last.id == d.id)
        && ReasoningPartKey::of(last) == part
        && last.format == d.format
        && let Some(Value::String(held)) = last.payload.get_mut("text")
    {
        held.push_str(text);
        return;
    }
    details.push(d.clone());
}

/// Route a Claude reasoning detail: hold or stream the item a signed
/// thinking block renders as, or let a redacted block withhold the reply's
/// Claude items while none has streamed. The completed body is rendered
/// from the accumulator, so a redacted block arriving after an item
/// streamed stays out of it: the body then holds exactly the streamed items.
fn emit_claude_detail(
    d: &ReasoningDetail,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
) {
    if claude_reasoning::is_claude_redacted(d) {
        let hold = &mut state.claude;
        if hold.streamed {
            if !hold.late_redacted {
                hold.late_redacted = true;
                claude_reasoning::note_redacted_after_streamed();
            }
            return;
        }
        if !hold.withheld {
            hold.withheld = true;
            hold.held.clear();
            claude_reasoning::note_withheld();
        }
        state.reasoning_accumulator.push(d.clone());
        return;
    }
    state.reasoning_accumulator.push(d.clone());
    if state.claude.withheld {
        return;
    }
    let Some(item) = claude_reasoning::item(d) else {
        return;
    };
    if state.claude.released && state.open.is_none() {
        stream_claude_item(item, state, events);
    } else {
        state.claude.held.push(item);
    }
}

/// Release the initial hold and stream queued items when no base item is open.
fn release_claude_items(state: &mut ResponsesStreamState, events: &mut Vec<SseEvent>) {
    state.claude.released = true;
    stream_queued_claude_items(state, events);
}

/// Stream queued Claude items after the base item lifecycle closes.
fn stream_queued_claude_items(state: &mut ResponsesStreamState, events: &mut Vec<SseEvent>) {
    if !state.claude.released || state.open.is_some() {
        return;
    }
    for item in std::mem::take(&mut state.claude.held) {
        stream_claude_item(item, state, events);
    }
}

/// Stream one whole Claude reasoning item: added, its one summary part
/// (added, delta, text done, part done) when it has thinking text, done.
fn stream_claude_item(item: Value, state: &mut ResponsesStreamState, events: &mut Vec<SseEvent>) {
    let output_index = alloc_output_index(state);
    state.claude.streamed = true;
    state
        .claude
        .streamed_items
        .push((output_index, item.clone()));
    let item_id = item.get("id").and_then(Value::as_str).map(str::to_owned);
    let mut added = Map::new();
    added.insert("type".into(), Value::String("reasoning".into()));
    if let Some(id) = &item_id {
        added.insert("id".into(), Value::String(id.clone()));
    }
    added.insert("summary".into(), Value::Array(Vec::new()));
    push_event(
        state,
        events,
        "response.output_item.added",
        json!({"output_index": output_index, "item": Value::Object(added)}),
    );
    let text = claude_reasoning::item_text(&item).to_owned();
    if !text.is_empty() {
        let at = (output_index, item_id.as_deref());
        let part = OpenReasoningPart {
            key: None,
            is_summary: true,
            index: 0,
            text: text.clone(),
        };
        open_reasoning_part(at, true, 0, state, events);
        push_event(
            state,
            events,
            "response.reasoning_summary_text.delta",
            reasoning_part_event(at, ("summary_index", 0), ("delta", json!(text))),
        );
        close_reasoning_part(at, part, false, state, events);
    }
    push_event(
        state,
        events,
        "response.output_item.done",
        json!({"output_index": output_index, "item": item}),
    );
}

/// The open reasoning item's `summary_index` (for a summary detail) or
/// `content_index` for a detail of `part` carrying `text`: the open part's
/// own while the detail continues it, else the next one, advanced, after
/// the open part closes and the new one opens. A detail with no part key
/// always opens a new part. The open item is always `Reasoning` here (set
/// by `ensure_reasoning_item`); falls back to 0 defensively.
fn enter_reasoning_part(
    part: Option<ReasoningPartKey>,
    is_summary: bool,
    text: &str,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
) -> u64 {
    let Some(OpenOutputItem::Reasoning {
        output_index,
        detail_id,
        summary_index,
        content_index,
        open_part,
    }) = &mut state.open
    else {
        return 0;
    };
    if let Some(open) = open_part.as_mut()
        && part.is_some()
        && open.key == part
    {
        open.text.push_str(text);
        return open.index;
    }
    let next = if is_summary {
        summary_index
    } else {
        content_index
    };
    let index = *next;
    *next += 1;
    let opened = OpenReasoningPart {
        key: part,
        is_summary,
        index,
        text: text.to_owned(),
    };
    let closed = open_part.replace(opened);
    let (output_index, item_id) = (*output_index, detail_id.clone());
    if let Some(closed) = closed {
        close_reasoning_part(
            (output_index, item_id.as_deref()),
            closed,
            false,
            state,
            events,
        );
    }
    open_reasoning_part(
        (output_index, item_id.as_deref()),
        is_summary,
        index,
        state,
        events,
    );
    index
}

/// Open the part at `index` of the reasoning `item`, empty.
fn open_reasoning_part(
    item: (u64, Option<&str>),
    is_summary: bool,
    index: u64,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
) {
    let (event_name, index_key, part_type) = reasoning_part_shape(is_summary);
    push_event(
        state,
        events,
        event_name.added,
        reasoning_part_event(
            item,
            (index_key, index),
            ("part", json!({"type": part_type, "text": ""})),
        ),
    );
}

/// The event names a reasoning part streams under, with the key its index
/// rides in and its `type`, as the vendor sends them: a summary part has
/// its own part events; a reasoning text part uses the content part events.
const fn reasoning_part_shape(
    is_summary: bool,
) -> (ReasoningPartEvents, &'static str, &'static str) {
    if is_summary {
        (
            ReasoningPartEvents {
                added: "response.reasoning_summary_part.added",
                text_done: "response.reasoning_summary_text.done",
                done: "response.reasoning_summary_part.done",
            },
            "summary_index",
            "summary_text",
        )
    } else {
        (
            ReasoningPartEvents {
                added: "response.content_part.added",
                text_done: "response.reasoning_text.done",
                done: "response.content_part.done",
            },
            "content_index",
            "reasoning_text",
        )
    }
}

/// The opening and closing events of one reasoning part kind.
struct ReasoningPartEvents {
    added: &'static str,
    text_done: &'static str,
    done: &'static str,
}

/// One reasoning part event: the item it belongs to (its `output_index`
/// and id), the part's index under `index_key`, and the event's own member.
fn reasoning_part_event(
    (output_index, item_id): (u64, Option<&str>),
    (index_key, index): (&str, u64),
    (member, value): (&str, Value),
) -> Value {
    let mut data = Map::new();
    if let Some(id) = item_id {
        data.insert("item_id".into(), Value::String(id.to_owned()));
    }
    data.insert("output_index".into(), json!(output_index));
    data.insert(index_key.into(), json!(index));
    data.insert(member.into(), value);
    Value::Object(data)
}

/// Close `part` of the reasoning item at `output_index`: its whole text,
/// then the part itself. A summary part `interrupted` by a stream failure
/// closes with `status: "incomplete"`; the content part event has no such
/// member.
fn close_reasoning_part(
    (output_index, item_id): (u64, Option<&str>),
    part: OpenReasoningPart,
    interrupted: bool,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
) {
    let (event_name, index_key, part_type) = reasoning_part_shape(part.is_summary);
    let item = (output_index, item_id);
    let index = (index_key, part.index);
    push_event(
        state,
        events,
        event_name.text_done,
        reasoning_part_event(item, index, ("text", json!(part.text))),
    );
    let mut done = reasoning_part_event(
        item,
        index,
        ("part", json!({"type": part_type, "text": part.text})),
    );
    if interrupted
        && part.is_summary
        && let Some(obj) = done.as_object_mut()
    {
        obj.insert("status".into(), Value::String("incomplete".into()));
    }
    push_event(state, events, event_name.done, done);
}

/// Open a `reasoning` item if one is not already open, closing any
/// superseded item first. Re-uses the open item when the detail id
/// matches (the non-stream renderer groups reasoning details by id).
fn ensure_reasoning_item(
    detail_id: Option<String>,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) -> u64 {
    if let Some(OpenOutputItem::Reasoning {
        output_index,
        detail_id: open_id,
        ..
    }) = &state.open
        && open_id == &detail_id
    {
        return *output_index;
    }
    close_open_item(state, events);
    let output_index = alloc_output_index(state);
    state.open = Some(OpenOutputItem::Reasoning {
        output_index,
        detail_id: detail_id.clone(),
        summary_index: 0,
        content_index: 0,
        open_part: None,
    });
    let mut item = Map::new();
    item.insert("type".into(), Value::String("reasoning".into()));
    if let Some(id) = detail_id {
        item.insert("id".into(), Value::String(id));
    }
    item.insert("summary".into(), Value::Array(Vec::new()));
    let item = with_reasoning_members(Value::Object(item), &state.added_item_members);
    note_opened(&item, output_index, &mut state.carried);
    push_event(
        state,
        events,
        "response.output_item.added",
        json!({
            "output_index": output_index,
            "item": item.clone(),
        }),
    );
    replay_held(&item, state, events, edits);
    output_index
}

// ---------------------------------------------------------------------------
// Function-call buffering + flush
// ---------------------------------------------------------------------------

fn buffer_tool_call(tc: &Value, state: &mut ResponsesStreamState) {
    let call_index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    if call_index >= MAX_TOOL_CALL_INDEX {
        tracing::warn!(
            call_index,
            max = MAX_TOOL_CALL_INDEX,
            "openai-responses ingress: tool_call index exceeds cap; dropping",
        );
        return;
    }
    while state.tool_buffers.len() <= call_index {
        state.tool_buffers.push(ToolCallBuffer::default());
    }
    let buf = &mut state.tool_buffers[call_index];
    if let Some(id) = tc.get("id").and_then(Value::as_str)
        && !id.is_empty()
    {
        buf.id = id.to_string();
    }
    let func = tc.get("function");
    if let Some(name) = func.and_then(|f| f.get("name")).and_then(Value::as_str)
        && !name.is_empty()
    {
        buf.name = name.to_string();
    }
    if let Some(args) = func
        .and_then(|f| f.get("arguments"))
        .and_then(Value::as_str)
    {
        buf.arguments.push_str(args);
    }
}

/// Emit the full lifecycle for every buffered function-call item:
/// `output_item.added` -> `function_call_arguments.delta` ->
/// `function_call_arguments.done` -> `output_item.done`.
fn flush_tool_calls(
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    let buffers = std::mem::take(&mut state.tool_buffers);
    for buf in buffers
        .into_iter()
        .filter(|b| !b.id.is_empty() || !b.name.is_empty())
    {
        close_open_item(state, events);
        let output_index = alloc_output_index(state);
        let item = with_function_call_members(
            stamp_namespace(
                function_call_item(&tool_call_value(&buf)),
                &state.tool_namespaces,
            ),
            &state.added_item_members,
        );
        note_opened(&item, output_index, &mut state.carried);
        push_event(
            state,
            events,
            "response.output_item.added",
            json!({"output_index": output_index, "item": item.clone()}),
        );
        replay_held(&item, state, events, edits);
        let item_id = source_id(&item);
        if !buf.arguments.is_empty() {
            push_event(
                state,
                events,
                "response.function_call_arguments.delta",
                with_item_id(
                    item_id.as_deref(),
                    json!({"output_index": output_index, "delta": buf.arguments}),
                ),
            );
        }
        push_event(
            state,
            events,
            "response.function_call_arguments.done",
            with_item_id(
                item_id.as_deref(),
                json!({"output_index": output_index, "arguments": buf.arguments}),
            ),
        );
        let done_item = with_function_call_members(
            stamp_namespace(
                function_call_item(&tool_call_value(&buf)),
                &state.tool_namespaces,
            ),
            &finished_item_members(state),
        );
        push_event(
            state,
            events,
            "response.output_item.done",
            json!({"output_index": output_index, "item": done_item}),
        );
    }
}

/// Build the canonical OpenAI-shape tool_call value the
/// `render::function_call_item` helper consumes.
fn tool_call_value(buf: &ToolCallBuffer) -> Value {
    json!({
        "id": buf.id,
        "type": "function",
        "function": {"name": buf.name, "arguments": buf.arguments},
    })
}

// ---------------------------------------------------------------------------
// Carried output items (whole upstream items the canonical chunk does not model)
// ---------------------------------------------------------------------------

fn emit_opaque_event(
    event: &OpaqueSseEvent,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    match event {
        OpaqueSseEvent::OutputItem { item } => emit_carried_item(item, state, events, edits),
        OpaqueSseEvent::KnownEventExtras { .. } | OpaqueSseEvent::UnknownEvent { .. } => {
            replay_carried(event, state, events, edits);
        }
        _ => tracing::debug!(
            "openai-responses ingress: skipping an opaque event with no Responses rendering"
        ),
    }
}

/// Emit one finished upstream item as its own output item. The item is
/// already final, so `added` and `done` both carry it whole.
fn emit_carried_item(
    item: &Value,
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    close_open_item(state, events);
    let output_index = alloc_output_index(state);
    note_opened(item, output_index, &mut state.carried);
    push_event(
        state,
        events,
        "response.output_item.added",
        json!({"output_index": output_index, "item": item}),
    );
    replay_held(item, state, events, edits);
    push_event(
        state,
        events,
        "response.output_item.done",
        json!({"output_index": output_index, "item": item}),
    );
    state.carried_items.push((output_index, item.clone()));
}

// ---------------------------------------------------------------------------
// Item close (emit the *.done bracket for the open text/reasoning item)
// ---------------------------------------------------------------------------

fn close_open_item(state: &mut ResponsesStreamState, events: &mut Vec<SseEvent>) {
    close_open_item_as(state, events, false);
    stream_queued_claude_items(state, events);
}

/// Close the open item; `interrupted` when a stream failure cuts it short,
/// so a reasoning summary part still open closes as incomplete.
fn close_open_item_as(
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    interrupted: bool,
) {
    match state.open.take() {
        Some(OpenOutputItem::Text {
            output_index,
            source,
        }) => {
            if let Some(last) = state.current_parts.len().checked_sub(1) {
                close_message_part(output_index, &source, last, state, events);
            }
            let parts = std::mem::take(&mut state.current_parts);
            let sole_part = parts
                .iter()
                .all(|part| part.kind != PartKind::Text || is_whole_part(state, &source, part))
                .then(|| source.sole_part(&parts))
                .flatten();
            let done_item = with_message_members(
                message_item(source.id.as_deref(), "completed", part_blocks(&parts)),
                &finished_item_members(state),
                sole_part.as_ref(),
            );
            push_event(
                state,
                events,
                "response.output_item.done",
                json!({
                    "output_index": output_index,
                    "item": done_item,
                }),
            );
        }
        Some(OpenOutputItem::Reasoning {
            output_index,
            detail_id,
            open_part,
            ..
        }) => {
            if let Some(part) = open_part {
                close_reasoning_part(
                    (output_index, detail_id.as_deref()),
                    part,
                    interrupted,
                    state,
                    events,
                );
            }
            push_event(
                state,
                events,
                "response.output_item.done",
                json!({
                    "output_index": output_index,
                    "item": with_reasoning_members(
                        reasoning_done_item(detail_id, &state.reasoning_accumulator),
                        &finished_item_members(state),
                    ),
                }),
            );
        }
        None => {}
    }
}

/// Assemble the `reasoning` item body for `output_item.done` from the
/// accumulated details that share this item's id, the way the non-stream
/// render builds the item.
fn reasoning_done_item(detail_id: Option<String>, details: &[ReasoningDetail]) -> Value {
    let mut group = ReasoningItemBuilder::default();
    for d in details
        .iter()
        .filter(|d| d.id == detail_id && is_responses_family(d.format.as_deref()))
    {
        accumulate_reasoning_detail(&mut group, d);
    }
    reasoning_item(detail_id, group)
}

/// Buffer the terminal `finish_reason` (and any inline usage) for the
/// `response.completed` body emitted at EOS. First-wins on a duplicate
/// finish_reason, matching the anthropic ingress.
fn stash_finish(fr: &str, usage: Option<UsageDelta>, state: &mut ResponsesStreamState) {
    if state.pending_finish_reason.is_none() {
        state.pending_finish_reason = Some(fr.to_string());
    } else {
        tracing::warn!(
            existing = ?state.pending_finish_reason,
            new = fr,
            "openai-responses ingress: dropping second finish_reason; preserving the first",
        );
    }
    if let Some(u) = usage {
        state.pending_usage = Some(u);
    }
}

// ---------------------------------------------------------------------------
// render_eos -- terminal response.completed
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(super) fn render_eos_internal(state: &mut ResponsesStreamState) -> Vec<SseEvent> {
    render_eos_declared(state, &mut ResponseEdits::default())
}

/// Render the end of the stream, declaring into `edits` every carried
/// upstream event or member it withholds.
pub(super) fn render_eos_declared(
    state: &mut ResponsesStreamState,
    edits: &mut ResponseEdits,
) -> Vec<SseEvent> {
    if state.finished {
        return Vec::new();
    }
    let mut events: Vec<SseEvent> = Vec::new();

    // An empty stream still owes the client a protocol-valid envelope.
    ensure_created(state, &mut events);

    release_claude_items(state, &mut events);
    close_open_item(state, &mut events);
    let finished_output = completed_output(state);
    flush_tool_calls(state, &mut events, edits);

    let finish_reason = state.pending_finish_reason.clone();
    let (status, incomplete_details) = status_from_finish_reason(finish_reason.as_deref());
    declare_error_omission(&status, edits);
    let mut body = response_skeleton(state, &status, finished_output, state.pending_usage.clone());
    if let (Some(obj), Some(details)) = (body.as_object_mut(), incomplete_details) {
        obj.insert("incomplete_details".into(), details);
    }
    let body = with_response_members(body, &state.response_members);
    // A "failed" status is delivered via the distinct `response.failed`
    // event -- real Responses SDKs and the egress reader key off the event
    // NAME, so `response.completed(status=failed)` is non-conformant, and so
    // would a paused turn read as finished. The accumulated usage and partial
    // output already sit in `body`; only the event name diverges (branch
    // around the shared skeleton, not inside).
    let event_name = if status == "failed" {
        "response.failed"
    } else if finish_reason.as_deref() == Some(PAUSED) {
        "response.incomplete"
    } else {
        "response.completed"
    };
    push_response_event(state, &mut events, event_name, body);
    withhold_unplaced(&mut state.carried, edits);
    state.finished = true;
    events
}

/// Build the `output[]` for the completed body from the accumulated
/// canonical message, via the non-stream renderer so the body
/// matches the non-stream render byte-for-byte. Text that belonged to a
/// second or later upstream message item follows as one message item
/// each, in first-seen order, after the first item.
fn completed_output(state: &ResponsesStreamState) -> Vec<Value> {
    let resp = accumulated_response(state);
    let rendered = render_responses_response_declared(
        resp,
        &state.tool_namespaces,
        &mut ResponseEdits::default(),
    )
    .unwrap_or_else(|_| json!({"output": []}));
    let mut output = rendered
        .get("output")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let item_members = finished_item_members(state);
    let later_items = state.message_texts.iter().skip(1).map(|entry| {
        with_message_members(
            message_item(
                entry.source.id.as_deref(),
                "completed",
                part_blocks(&entry.parts),
            ),
            &item_members,
            entry.source.sole_part(&entry.parts).as_ref(),
        )
    });
    let first_message = output
        .iter()
        .position(|item| item.get("type").and_then(Value::as_str) == Some("message"));
    if let (Some(at), Some(entry)) = (first_message, state.message_texts.first())
        && let Some(blocks) = output[at]["content"].as_array_mut()
    {
        for (block, part) in blocks.iter_mut().zip(&entry.parts) {
            if !part.annotations.is_empty() {
                block[ANNOTATIONS] = Value::Array(part.annotations.clone());
            }
        }
    }
    let after_first_message = first_message.map_or(output.len(), |index| index + 1);
    output.splice(after_first_message..after_first_message, later_items);
    insert_streamed_items(
        &mut output,
        state
            .claude
            .streamed_items
            .iter()
            .chain(state.carried_items.iter()),
    );
    output
}

/// Place separately streamed items at their output indices, or at the end of
/// a list too short to reach one. Their indices ascend across both sources.
fn insert_streamed_items<'a>(
    output: &mut Vec<Value>,
    items: impl Iterator<Item = &'a (u64, Value)>,
) {
    let mut items: Vec<_> = items.collect();
    items.sort_by_key(|(output_index, _)| *output_index);
    let mut rest = std::mem::take(output).into_iter();
    for (output_index, item) in items {
        let at = usize::try_from(*output_index).unwrap_or(usize::MAX);
        let before = at.saturating_sub(output.len());
        output.extend(rest.by_ref().take(before));
        output.push(item.clone());
    }
    output.extend(rest);
}

/// `parts` as canonical content, shaped as the complete parser shapes it:
/// text alone is `Text`, and a refusal is a `refusal` part.
fn message_content(parts: &[StreamedPart]) -> MessageContent {
    if let [
        StreamedPart {
            kind: PartKind::Text,
            text,
            ..
        },
    ] = parts
    {
        return MessageContent::Text(text.clone());
    }
    MessageContent::Parts(
        parts
            .iter()
            .map(|part| match part.kind {
                PartKind::Text => ContentPart::Known(KnownContentPart::Text {
                    text: part.text.clone(),
                    citations: None,
                    cache_control: None,
                    extras: Map::new(),
                }),
                PartKind::Refusal => ContentPart::Other {
                    type_tag: "refusal".into(),
                    cache_control: None,
                    extras: Map::from_iter([(
                        "refusal".to_owned(),
                        Value::String(part.text.clone()),
                    )]),
                },
            })
            .collect(),
    )
}

/// Reconstruct a canonical `ChatResponse` from the accumulated stream so
/// the non-stream renderer produces the completed body. Tool calls become
/// `message.tool_calls`; text becomes the message content; reasoning
/// details ride on the message.
fn accumulated_response(state: &ResponsesStreamState) -> ChatResponse {
    let first_message = state.message_texts.first();
    let content = first_message.map_or(MessageContent::Null, |entry| message_content(&entry.parts));
    let tool_calls: Vec<Value> = state
        .tool_buffers
        .iter()
        .filter(|b| !b.id.is_empty() || !b.name.is_empty())
        .map(tool_call_value)
        .collect();
    let message = Message {
        refusal: None,
        role: Role::Assistant,
        content,
        reasoning: None,
        reasoning_details: state
            .reasoning_accumulator
            .iter()
            .filter(|detail| !claude_reasoning::is_claude(detail))
            .cloned()
            .collect(),
        name: None,
        tool_call_id: None,
        tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
        extras: Map::new(),
    };
    ChatResponse {
        id: response_id(state),
        model: state.response_model.clone().unwrap_or_default(),
        created: state.created_at,
        choices: vec![Choice {
            logprobs: None,
            index: 0,
            message,
            finish_reason: state.pending_finish_reason.clone(),
            matched_stop_sequence: None,
        }],
        usage: None,
        routectl_provider: None,
        extras: Default::default(),
        upstream_meta: accumulated_meta(
            first_message.and_then(|entry| entry.source.id.clone()),
            first_message.and_then(|entry| entry.source.sole_part(&entry.parts)),
            finished_item_members(state),
        ),
    }
}

/// The carrier of the accumulated response: the first message item's id
/// and the one upstream part its text is, if one, and the item members
/// this stream carried from a Responses upstream, stamped so the render
/// emits them.
fn accumulated_meta(
    message_item_id: Option<String>,
    message_part: Option<(MessageItemKey, u32)>,
    item_members: ResponsesItemMembers,
) -> Option<UpstreamMeta> {
    if item_members.is_empty() {
        return message_item_id.map(|id| {
            UpstreamMeta::from_responses_envelope(ResponsesEnvelope::of_message_item_id(id))
        });
    }
    let mut envelope = ResponsesEnvelope::default();
    envelope.message_item_id = message_item_id;
    envelope.message_part = message_part;
    envelope.item_members = item_members;
    Some(
        UpstreamMeta::from_responses_envelope(envelope)
            .with_wire_dialect(IngressDialect::Responses),
    )
}

// ---------------------------------------------------------------------------
// render_error_eos -- terminal response.failed
// ---------------------------------------------------------------------------

/// Emit a terminal `response.failed` event so a Responses client sees a
/// clean failure rather than a truncated stream. `response.failed` (not
/// `response.completed`) is the discriminator: the egress reader treats
/// it as a fatal `Err` (`sse::handle_failed`), so a client distinguishes
/// it from success. The message is sanitized via `sanitize_for_log_with_cap` to
/// strip control chars that would break SSE framing.
pub(super) fn render_error_eos_internal(
    state: &mut ResponsesStreamState,
    error: &dyn std::fmt::Display,
    class: &StreamErrorClass,
) -> Vec<SseEvent> {
    if state.finished {
        return Vec::new();
    }
    let mut events: Vec<SseEvent> = Vec::new();
    // A client that never saw `response.created` would reject a bare
    // `response.failed`; open the envelope first if needed.
    ensure_created(state, &mut events);
    close_open_item_as(state, &mut events, true);
    release_claude_items(state, &mut events);

    let msg = routectl_core::sanitize_for_log_with_cap(
        &error.to_string(),
        crate::ingress::STREAM_ERROR_MESSAGE_CAP,
    );
    let mut body = response_skeleton(state, "failed", Vec::new(), None);
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "error".into(),
            json!({"type": class.openai_type, "code": class.openai_code, "message": msg}),
        );
    }
    push_response_event(state, &mut events, "response.failed", body);
    state.finished = true;
    events
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

const fn alloc_output_index(state: &mut ResponsesStreamState) -> u64 {
    let idx = state.next_output_index;
    state.next_output_index += 1;
    idx
}

fn response_id(state: &ResponsesStreamState) -> String {
    state
        .response_id
        .clone()
        .unwrap_or_else(|| format!("resp_{}", Uuid::new_v4().simple()))
}

/// The `response` object embedded in `response.created` / `.completed` /
/// `.failed`. `created`/`completed`/`failed` share the envelope shape;
/// only `status`, `output`, and `usage` differ.
fn response_skeleton(
    state: &mut ResponsesStreamState,
    status: &str,
    output: Vec<Value>,
    usage: Option<UsageDelta>,
) -> Value {
    // Pin the response id once so every event echoes the same value
    // even when the upstream omitted one (we mint it on first use).
    let id = response_id(state);
    if state.response_id.is_none() {
        state.response_id = Some(id.clone());
    }
    let mut obj = Map::new();
    obj.insert("id".into(), Value::String(id));
    obj.insert("object".into(), Value::String("response".into()));
    obj.insert("created_at".into(), json!(state.created_at));
    obj.insert(
        "model".into(),
        Value::String(state.response_model.clone().unwrap_or_default()),
    );
    obj.insert("status".into(), Value::String(status.into()));
    obj.insert("output".into(), Value::Array(output));
    if let Some(u) = usage {
        obj.insert(
            "usage".into(),
            super::render::render_usage(&usage_from_delta(&u), &u.extras),
        );
    }
    Value::Object(obj)
}

/// Lift a streaming `UsageDelta` into the canonical `Usage` the
/// `render::render_usage` helper consumes, so the streamed usage object
/// matches the non-stream render.
fn usage_from_delta(u: &UsageDelta) -> Usage {
    Usage {
        prompt_tokens: u.prompt_tokens.unwrap_or(0),
        completion_tokens: u.completion_tokens.unwrap_or(0),
        total_tokens: u.total_tokens.unwrap_or(0),
        reasoning_tokens: u.reasoning_tokens,
        cache_creation_input_tokens: u.cache_creation_input_tokens,
        cache_read_input_tokens: u.cache_read_input_tokens,
        cache_creation: u.cache_creation.clone(),
        server_tool_use: u.server_tool_use.clone(),
        extras: Default::default(),
    }
}

/// The `id` of the output item `item`, which its events name as `item_id`.
fn source_id(item: &Value) -> Option<String> {
    item.get("id").and_then(Value::as_str).map(str::to_owned)
}

/// `data` naming the item it belongs to by `item_id`, when the item has one.
fn with_item_id(item_id: Option<&str>, mut data: Value) -> Value {
    if let (Some(id), Some(obj)) = (item_id, data.as_object_mut()) {
        obj.insert("item_id".into(), Value::String(id.to_owned()));
    }
    data
}

/// Push an event whose `data` is `{type, sequence_number, ...extras}`,
/// with any members a Responses upstream carried for this event and item
/// merged after the render's own. `type` and `sequence_number` are always
/// the render's: the sequence stays dense across carried events.
pub(super) fn push_event(
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    event_name: &str,
    mut extras: Value,
) {
    let seq = next_seq(state);
    let obj = extras
        .as_object_mut()
        .expect("push_event extras must be a JSON object");
    obj.insert("type".into(), Value::String(event_name.into()));
    obj.insert("sequence_number".into(), json!(seq));
    merge_held_members(&mut state.carried, event_name, obj);
    match serde_json::to_string(&extras) {
        Ok(json) => events.push(SseEvent::named(event_name, json)),
        Err(e) => tracing::error!(
            "openai-responses ingress: failed to serialize SSE event {event_name}: {e}"
        ),
    }
}

/// Push an event whose payload is `{type, sequence_number, response}`.
fn push_response_event(
    state: &mut ResponsesStreamState,
    events: &mut Vec<SseEvent>,
    event_name: &str,
    response: Value,
) {
    push_event(state, events, event_name, json!({"response": response}));
}

const fn next_seq(state: &mut ResponsesStreamState) -> u64 {
    let seq = state.sequence_number;
    state.sequence_number += 1;
    seq
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
