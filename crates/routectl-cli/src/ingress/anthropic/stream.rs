use serde_json::{Map, Value, json};

use routectl_core::wire_check::IngressDialect;
use routectl_core::{
    ChatChunk, ChunkChoice, Error, OpaqueSseEvent, OpeningUsage, ReasoningDetail, Result,
    UsageDelta, UsageInputSource, renders_unknowns,
};

use crate::ingress::{
    IngressStreamState, ResponseEdits, SseEvent, StreamErrorClass, StreamRequestContext,
};

use super::stream_carriage::{
    MessageDeltaCarriage, carries_block_stop, complete_block_start, flush_unbound, merge_carried,
    merge_thinking_delta_members, merge_top_level, merge_usage_members, take_start_members,
    withhold_start_usage,
};
use super::stream_edits::{
    declare_estimated_start_usage, declare_minted_start_id, declare_opening_carry,
    declare_shown_opening_usage, declare_stop_drop, declare_straggler_drop, declare_usage_fill,
};
use super::stream_opaque::replay_opaque_events;
use super::{
    AnthropicStreamState, OpenBlockKind, ToolBlockState, cache_fields_into,
    openai_finish_to_anthropic_stop, random_msg_id, refused_stop_reason,
};

/// SSE `event:` field name for Anthropic's terminal error event. Per
/// the Anthropic Messages SSE spec, `event: error` is itself terminal
/// (no further events follow). Module-level constant mirrors
/// `DONE_SENTINEL` in `openai.rs`. Kept private to this file because
/// the string is dialect-specific (the OpenAI ingress emits unnamed
/// frames, never a named `error` event).
const ANTHROPIC_ERROR_EVENT: &str = "error";

/// Maximum permitted `tool_call.index` value the Anthropic ingress
/// will allocate while translating an OpenAI-compat upstream stream
/// into Anthropic content blocks. Caps the per-stream `tool_blocks`
/// Vec growth so a malformed or adversarial upstream chunk carrying
/// `index: 1_000_000` cannot allocate gigabytes per stream. 4096 is
/// well above any legitimate parallel-tool-call breadth observed on
/// agentic harnesses.
const MAX_TOOL_CALL_INDEX: usize = 4096;

pub(super) fn anthropic_state_mut(s: &mut dyn IngressStreamState) -> &mut AnthropicStreamState {
    s.as_any_mut()
        .downcast_mut::<AnthropicStreamState>()
        .expect("AnthropicIngress::render_chunk got a non-Anthropic stream state")
}

#[cfg(test)]
pub(super) fn render_chunk_internal(
    chunk: ChatChunk,
    state: &mut AnthropicStreamState,
) -> Result<Vec<SseEvent>> {
    render_chunk_declared(chunk, state, &mut ResponseEdits::default())
}

/// Render one chunk, declaring into `edits` every response edit the render
/// makes on purpose.
pub(super) fn render_chunk_declared(
    chunk: ChatChunk,
    state: &mut AnthropicStreamState,
    edits: &mut ResponseEdits,
) -> Result<Vec<SseEvent>> {
    let events = render_chunk_events(chunk, state, edits)?;
    declare_minted_start_id(state.minted_start_id, edits);
    Ok(events)
}

/// Declare the edits the `message_start` already sent made: a minted id,
/// and a usage standing in for the serving upstream's first-event usage.
/// That is the request-seeded estimate, or a shown opening whose attempt
/// did not serve (declared at `/usage` and at each cache path it rendered).
/// A shown opening whose attempt served is the upstream's own and declares
/// nothing.
pub(super) fn declare_sent_start_edits(state: &AnthropicStreamState, edits: &mut ResponseEdits) {
    if !state.started {
        return;
    }
    declare_minted_start_id(state.minted_start_id, edits);
    declare_estimated_start_usage(state.estimated_start_usage, edits);
    if let Some(shown) = state.early_opening.as_ref().filter(|shown| !shown.served())
        && let Value::Object(usage) = opening_usage_json(shown.usage())
    {
        declare_shown_opening_usage(&usage, edits);
    }
}

fn render_chunk_events(
    mut chunk: ChatChunk,
    state: &mut AnthropicStreamState,
    edits: &mut ResponseEdits,
) -> Result<Vec<SseEvent>> {
    let mut events: Vec<SseEvent> = Vec::new();

    // Monotonic terminal-state guard: once `message_stop` has fired,
    // any further chunk is a misbehaving-upstream straggler. Dropping
    // them prevents content_block_* or message_delta events from
    // landing on the wire AFTER `message_stop` (Anthropic protocol
    // violation). Operators see one WARN per occurrence so the
    // upstream's wire bug is visible without burying log volume.
    if state.finished {
        tracing::warn!(
            "anthropic ingress: dropping chunk arriving after message_stop \
             (chunk_id={}, has_delta={}, has_finish={}, has_usage={}, has_opaque_events={})",
            chunk.id,
            !chunk.choices.is_empty(),
            chunk
                .choices
                .first()
                .and_then(|c| c.finish_reason.as_deref())
                .is_some(),
            chunk.usage.is_some(),
            !chunk.opaque_events.is_empty(),
        );
        declare_straggler_drop(&chunk, edits);
        return Ok(events);
    }
    declare_opening_carry(&chunk, edits);
    if !renders_unknowns(IngressDialect::Anthropic, chunk.upstream_meta.as_ref()) {
        if let Some(usage) = chunk.usage.as_mut() {
            usage.extras.clear();
        }
        drop_carried_events(&mut chunk.opaque_events);
    }

    // Cache id/model from the first chunk that carries them; both
    // are tolerated as missing on the wire.
    if !chunk.id.is_empty() && state.msg_id.is_none() {
        state.msg_id = Some(chunk.id.clone());
    }
    if !chunk.model.is_empty() && state.msg_model.is_none() {
        state.msg_model = Some(chunk.model.clone());
    }

    // Emit message_start once. When the chunk that opens the client stream
    // carries the upstream's own first-event usage, that count is the
    // opening; otherwise the request-seeded estimate is.
    let start_members = take_start_members(&mut chunk.opaque_events);
    if !state.started {
        let opening = chunk
            .upstream_meta
            .as_ref()
            .and_then(|meta| meta.opening_usage.as_ref());
        declare_estimated_start_usage(opening.is_none(), edits);
        emit_message_start(state, opening, start_members.as_ref(), &mut events);
        state.started = true;
    } else if let Some(members) = start_members.as_ref() {
        state.carried.hold_late_start_members(members);
    }

    // A tool call's input can ride the chunk of its own block's stop. The
    // replay below flushes the block at that stop, so the input goes in first.
    if carries_block_stop(&chunk.opaque_events)
        && let Some(choice) = chunk.choices.first_mut()
        && let Some(calls) = choice.delta.tool_calls.take()
    {
        for call in &calls {
            apply_tool_call_delta(call, state, &mut events)?;
        }
    }

    // Replay opaque SSE events FIRST. The egress attaches them at
    // block boundaries, so the canonical text/thinking block (if any)
    // is conceptually closed before an opaque `content_block_start`
    // lands. Re-emit the captured raw bytes verbatim -- do NOT
    // round-trip through serde_json (re-encoding would lose
    // byte-for-byte fidelity for unknown nested types).
    if !chunk.opaque_events.is_empty() {
        replay_opaque_events(&chunk.opaque_events, state, &mut events);
    }

    let reports_usage = chunk.usage.is_some();
    if shows_usage(&chunk)
        && let Some(usage) = chunk.usage.take()
    {
        hold_usage(&mut state.held_usage, usage);
    }

    // Walk the (single) choice's delta. Anthropic responses are
    // single-choice; n>1 would produce nonsense here.
    if let Some(choice) = chunk.choices.first() {
        emit_delta_events(&choice.delta, state, &mut events, edits)?;

        if let Some(fr) = choice.finish_reason.as_deref() {
            flush_tool_blocks(state, &mut events);
            close_open_block(state, &mut events);
            flush_unbound(state, &mut events);
            if reports_usage {
                // Inline usage: emit combined delta + stop now.
                close_lingering_opaque_blocks(state, &mut events);
                emit_closing_delta(
                    state,
                    fr,
                    choice.matched_stop_sequence.as_deref(),
                    &mut events,
                    edits,
                );
                emit_message_stop(state, &mut events);
            } else if state.pending_finish_reason.is_some() {
                // Second finish_reason on a stream that already buffered
                // one (without an intervening usage chunk to flush).
                // First-wins: preserve the original stop_reason and log
                // a WARN. Last-wins would silently rewrite the
                // upstream's protocol violation in our wire output.
                let finish_reason_safe = routectl_core::sanitize_for_log(fr);
                tracing::warn!(
                    "anthropic ingress: dropping second finish_reason \
                     (existing={:?}, new={finish_reason_safe}); upstream emitted two \
                     finish_reason chunks without an intervening usage \
                     chunk -- preserving the first",
                    state.pending_finish_reason,
                );
                declare_stop_drop(choice.matched_stop_sequence.is_some(), edits);
            } else {
                // Defer message_delta + message_stop until the usage
                // chunk arrives (or render_eos runs). OpenAI / OpenRouter
                // emit usage in a separate trailing chunk; emitting the
                // delta without usage now and a second delta after
                // message_stop is a protocol violation (the trailing
                // delta arrives post-stop).
                state.pending_finish_reason = Some(fr.to_string());
                state.pending_matched_stop_sequence = choice.matched_stop_sequence.clone();
            }
        }
    } else if reports_usage && let Some(fr) = state.pending_finish_reason.take() {
        // Finalize the buffered finish_reason now that we have usage.
        let matched = state.pending_matched_stop_sequence.take();
        close_lingering_opaque_blocks(state, &mut events);
        emit_closing_delta(state, &fr, matched.as_deref(), &mut events, edits);
        emit_message_stop(state, &mut events);
    }

    Ok(events)
}

/// Whether the client is shown the usage of `chunk`. Beside a delta that
/// does not finish the reply it is only when marked as the upstream's own
/// count from an unclassified endpoint, as the Chat parser marks it: a
/// Messages or Bedrock upstream states its whole usage again as it closes.
fn shows_usage(chunk: &ChatChunk) -> bool {
    let finishes = |choice: &ChunkChoice| choice.finish_reason.is_some();
    chunk.choices.first().is_none_or(finishes)
        || chunk.upstream_meta.as_ref().is_some_and(|meta| {
            meta.usage_input_source == Some(UsageInputSource::ExplicitFinal)
                && meta.usage_from_vendor_endpoint.is_none()
        })
}

/// Take `later` into the held usage as the usage row does: each count it
/// states replaces the held one, and the cache-write total and its split are
/// replaced together.
fn hold_usage(held: &mut Option<UsageDelta>, later: UsageDelta) {
    let earlier = held.take().unwrap_or_default();
    let states_cache_writes =
        later.cache_creation_input_tokens.is_some() || later.cache_creation.is_some();
    let (cache_creation_input_tokens, cache_creation) = if states_cache_writes {
        (later.cache_creation_input_tokens, later.cache_creation)
    } else {
        (earlier.cache_creation_input_tokens, earlier.cache_creation)
    };
    let mut extras = earlier.extras;
    extras.extend(later.extras);
    *held = Some(UsageDelta {
        prompt_tokens: later.prompt_tokens.or(earlier.prompt_tokens),
        completion_tokens: later.completion_tokens.or(earlier.completion_tokens),
        total_tokens: later.total_tokens.or(earlier.total_tokens),
        reasoning_tokens: later.reasoning_tokens.or(earlier.reasoning_tokens),
        cache_creation_input_tokens,
        cache_read_input_tokens: later
            .cache_read_input_tokens
            .or(earlier.cache_read_input_tokens),
        cache_creation,
        server_tool_use: later.server_tool_use.or(earlier.server_tool_use),
        extras,
    });
}

/// Send the held usage of a message that closes with no stop reason.
pub(super) fn emit_held_usage(
    state: &mut AnthropicStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    if let Some(usage) = state.held_usage.take() {
        emit_message_delta(None, None, Some(&usage), None, events, edits);
    }
}

/// Remove the carried events and members of a chunk not parsed from an
/// Anthropic body: this render emits them only for its own dialect. The
/// opaque content blocks the Anthropic egress captured stay.
fn drop_carried_events(opaque_events: &mut Vec<OpaqueSseEvent>) {
    opaque_events.retain(|event| {
        !matches!(
            event,
            OpaqueSseEvent::KnownEventExtras { .. }
                | OpaqueSseEvent::UnknownEvent { .. }
                | OpaqueSseEvent::UnknownBlockDelta { .. }
        )
    });
}

/// Emit the stream's `message_start`. With `opening`, its usage is the
/// upstream's first-event input and cache breakdown field for field (the
/// cache fields stay disjoint from `input_tokens`); without it, the
/// request-seeded `input_tokens_estimate`. `carried` adds the upstream
/// message's other members, under the ones written here, and its `usage`
/// members inside `usage` under the render's own usage names.
pub(super) fn emit_message_start(
    state: &mut AnthropicStreamState,
    opening: Option<&OpeningUsage>,
    carried: Option<&Map<String, Value>>,
    events: &mut Vec<SseEvent>,
) {
    state.minted_start_id = state.msg_id.is_none();
    state.estimated_start_usage = opening.is_none();
    let usage = opening.map_or_else(
        || json!({"input_tokens": state.input_tokens_estimate, "output_tokens": 0}),
        opening_usage_json,
    );
    let mut message = json!({
        "id": state.msg_id.clone().unwrap_or_else(|| format!("msg_{}", random_msg_id())),
        "type": "message",
        "role": "assistant",
        "content": [],
        "model": state.msg_model.clone()
            .or_else(|| state.req_model.clone())
            .unwrap_or_default(),
        "stop_reason": Value::Null,
        "stop_sequence": Value::Null,
        "usage": usage,
    });
    if let (Some(carried), Value::Object(fields)) = (carried, &mut message) {
        if let (Some(Value::Object(carried_usage)), Some(Value::Object(usage))) =
            (carried.get("usage"), fields.get_mut("usage"))
        {
            merge_usage_members(usage, carried_usage);
        }
        merge_carried(fields, carried);
    }
    let msg = json!({"type": "message_start", "message": message});
    events.push(SseEvent::named(
        "message_start",
        serde_json::to_string(&msg).unwrap_or_default(),
    ));
}

fn opening_usage_json(opening: &OpeningUsage) -> Value {
    let mut usage = Map::new();
    usage.insert("input_tokens".into(), json!(opening.input_tokens));
    usage.insert("output_tokens".into(), json!(0));
    cache_fields_into(
        &mut usage,
        opening.cache_creation_input_tokens,
        opening.cache_read_input_tokens,
        opening.cache_creation.as_ref(),
    );
    Value::Object(usage)
}

fn emit_delta_events(
    delta: &routectl_core::ChunkDelta,
    state: &mut AnthropicStreamState,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) -> Result<()> {
    // Text content -> text_delta on the current text block.
    if let Some(text) = delta.content.as_deref()
        && !text.is_empty()
    {
        let idx = ensure_block(state, OpenBlockKind::Text, events);
        push_block_delta(events, idx, json!({"type": "text_delta", "text": text}));
    }

    if let Some(refusal) = delta.refusal.as_deref()
        && !refusal.is_empty()
    {
        state.refused = true;
        let idx = ensure_block(state, OpenBlockKind::Refusal, events);
        push_block_delta(events, idx, json!({"type": "text_delta", "text": refusal}));
    }

    // Reasoning details -> thinking_delta / signature_delta /
    // redacted_thinking blocks. Emits for ALL dialect formats
    // (deepseek-v1, vllm-reasoning-v1, openai-responses-v1,
    // openrouter, raw-think-tag-v1, anthropic-claude-v1). Anthropic
    // wire spec carries no format tag, just kind + payload. For
    // non-Anthropic formats the signature is null/empty; the
    // openai-compat egress's wire_lift/thinking extraction picks
    // these blocks back up on multi-turn echo so providers requiring
    // reasoning_content echo-back (DeepSeek-v4+, recent vLLM) get
    // a clean round-trip.
    for d in &delta.reasoning_details {
        match d.kind {
            routectl_core::ReasoningDetailKind::Text => {
                // Pass the upstream detail index so two distinct
                // thinking blocks (e.g. provider emits index=0 then
                // index=1 in the same response) emit as two separate
                // Anthropic content blocks. `ensure_block` compares
                // the full `OpenBlockKind` via PartialEq, so an
                // index change forces a content_block_stop +
                // content_block_start pair.
                let detail_index = d.index.unwrap_or(0);
                let idx = ensure_block(state, OpenBlockKind::Thinking { detail_index }, events);
                let text = d.payload.get("text").and_then(|v| v.as_str());
                push_thinking_delta(state, idx, text.unwrap_or_default(), events, edits);
                if let Some(sig) = d.payload.get("signature").and_then(|v| v.as_str()) {
                    push_block_delta(
                        events,
                        idx,
                        json!({"type": "signature_delta", "signature": sig}),
                    );
                }
            }
            routectl_core::ReasoningDetailKind::Encrypted => {
                // Redacted thinking: no incremental delta path; emit a
                // stand-alone block_start + block_stop with the data.
                close_open_block(state, events);
                let idx = state.next_index;
                state.next_index += 1;
                // Foreign-scheme artifacts ride out self-describing so
                // the echo back is replayable; Anthropic-sourced bytes
                // pass through verbatim. See `encrypted_detail_data`.
                let data = super::encrypted_detail_data(d);
                let mut content_block = json!({"type": "redacted_thinking", "data": data});
                let carried = state.carried.bind("redacted_thinking", idx);
                complete_block_start(&mut content_block, carried.as_ref());
                events.push(SseEvent::named(
                    "content_block_start",
                    serde_json::to_string(&json!({
                        "type": "content_block_start",
                        "index": idx,
                        "content_block": content_block,
                    }))
                    .unwrap_or_default(),
                ));
                events.push(SseEvent::named(
                    "content_block_stop",
                    serde_json::to_string(&json!({
                        "type": "content_block_stop",
                        "index": idx,
                    }))
                    .unwrap_or_default(),
                ));
            }
            routectl_core::ReasoningDetailKind::Summary
            | routectl_core::ReasoningDetailKind::Other(_) => {
                // OpenAI Responses summary text -> thinking_delta.
                // Lets cc display the summary AND keeps the text in
                // the round-trip history for any preserve-mode echo.
                // An unrecognized kind (Other) gets the identical
                // best-effort forward: same lane-class rationale as the
                // non-stream renderer's Summary arm.
                let detail_index = d.index.unwrap_or(0);
                let idx = ensure_block(state, OpenBlockKind::Thinking { detail_index }, events);
                let text = d.payload.get("text").and_then(|v| v.as_str());
                push_thinking_delta(state, idx, text.unwrap_or_default(), events, edits);
            }
        }
        // Suppress unused warning when ReasoningDetail comes in handy
        // for downstream readers.
        let _: &ReasoningDetail = d;
    }

    // Tool calls -> tool_use blocks with input_json_delta.
    if let Some(tcs) = delta.tool_calls.as_ref() {
        for tc in tcs {
            apply_tool_call_delta(tc, state, events)?;
        }
    }

    Ok(())
}

/// Send the thinking block at `idx` its `thinking_delta`: the block's text,
/// with the members the upstream block's frames carried. A block with no
/// text gets one only when it has members to carry.
fn push_thinking_delta(
    state: &mut AnthropicStreamState,
    idx: usize,
    text: &str,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    let carried = state.carried.take_thinking_delta_members(idx);
    if text.is_empty() && carried.is_none() {
        return;
    }
    let mut delta = Map::new();
    delta.insert("type".into(), Value::String("thinking_delta".into()));
    delta.insert("thinking".into(), Value::String(text.to_owned()));
    if let Some(carried) = carried {
        merge_thinking_delta_members(&mut delta, &carried, idx, edits);
    }
    push_block_delta(events, idx, Value::Object(delta));
}

fn apply_tool_call_delta(
    tc: &Value,
    state: &mut AnthropicStreamState,
    _events: &mut Vec<SseEvent>,
) -> Result<()> {
    // OpenAI shape: {index, id?, type, function: {name?, arguments?}}.
    let call_index = tc
        .get("index")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize;
    if call_index > MAX_TOOL_CALL_INDEX {
        return Err(Error::Streaming(format!(
            "anthropic ingress: tool_call index {call_index} exceeds maximum of {MAX_TOOL_CALL_INDEX}"
        )));
    }

    // Allocate a new tool_use block on first sight of this call_index.
    // The call index keeps counting across flushes while `tool_blocks`
    // restarts empty, so lower slots can be placeholders that never carry
    // a call; only a slot that receives an id takes a carried start.
    while state.tool_blocks.len() <= call_index {
        state.tool_blocks.push(ToolBlockState::default());
    }
    let block = &mut state.tool_blocks[call_index];
    if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
        if block.id.is_empty() && !id.is_empty() && block.carried.is_none() {
            block.carried = state.carried.take_tool_start();
        }
        block.id = id.to_string();
    }
    if let Some(name) = tc
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(|v| v.as_str())
    {
        block.name = name.to_string();
    }

    if let Some(args) = tc
        .get("function")
        .and_then(|f| f.get("arguments"))
        .and_then(|v| v.as_str())
        && !args.is_empty()
    {
        block.partial_json.push_str(args);
    }
    Ok(())
}

pub(super) fn flush_tool_blocks(state: &mut AnthropicStreamState, events: &mut Vec<SseEvent>) {
    let buffered = std::mem::take(&mut state.tool_blocks);
    for block in buffered
        .into_iter()
        .filter(|b| !b.id.is_empty() || !b.name.is_empty())
    {
        close_open_block(state, events);
        state.sent_call = true;
        let idx = state.next_index;
        state.next_index += 1;
        state.open = Some((idx, OpenBlockKind::ToolUse));
        let mut content_block = json!({
            "type": "tool_use",
            "id": block.id,
            "name": block.name,
            "input": {},
        });
        let carried_deltas = complete_block_start(&mut content_block, block.carried.as_ref());
        events.push(SseEvent::named(
            "content_block_start",
            serde_json::to_string(&json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": content_block,
            }))
            .unwrap_or_default(),
        ));
        if !block.partial_json.is_empty() {
            push_block_delta(
                events,
                idx,
                json!({"type": "input_json_delta", "partial_json": block.partial_json}),
            );
        }
        for delta in carried_deltas {
            push_block_delta(events, idx, delta);
        }
    }
}

/// Open a content block of `kind` if one isn't already open. Returns
/// the block index in either case (whether it was already open or
/// just opened). Returning the index removes the
/// `state.open.unwrap().0` foot-gun at every call site.
fn ensure_block(
    state: &mut AnthropicStreamState,
    kind: OpenBlockKind,
    events: &mut Vec<SseEvent>,
) -> usize {
    if let Some((idx, k)) = state.open
        && k == kind
    {
        return idx;
    }
    close_open_block(state, events);
    let idx = state.next_index;
    state.next_index += 1;
    state.open = Some((idx, kind));
    let (mut block, block_type) = match kind {
        OpenBlockKind::Text | OpenBlockKind::Refusal => {
            (json!({"type": "text", "text": ""}), "text")
        }
        OpenBlockKind::Thinking { .. } => (json!({"type": "thinking", "thinking": ""}), "thinking"),
        OpenBlockKind::ToolUse => (
            json!({"type": "tool_use", "id": "", "name": "", "input": {}}),
            "tool_use",
        ),
    };
    let carried = state.carried.bind(block_type, idx);
    let carried_deltas = complete_block_start(&mut block, carried.as_ref());
    events.push(SseEvent::named(
        "content_block_start",
        serde_json::to_string(&json!({
            "type": "content_block_start",
            "index": idx,
            "content_block": block,
        }))
        .unwrap_or_default(),
    ));
    for delta in carried_deltas {
        push_block_delta(events, idx, delta);
    }
    idx
}

/// Open a text block now, for a carried upstream text block whose members
/// or deltas arrived before any text did.
pub(super) fn ensure_text_block(state: &mut AnthropicStreamState, events: &mut Vec<SseEvent>) {
    ensure_block(state, OpenBlockKind::Text, events);
}

pub(super) fn close_open_block(state: &mut AnthropicStreamState, events: &mut Vec<SseEvent>) {
    if let Some((idx, _)) = state.open.take() {
        events.push(SseEvent::named(
            "content_block_stop",
            serde_json::to_string(&json!({
                "type": "content_block_stop",
                "index": idx,
            }))
            .unwrap_or_default(),
        ));
    }
}

/// Close every opaque content block whose `content_block_start` was
/// replayed to the client but whose upstream `content_block_stop`
/// never arrived. Invariant: before any `message_stop`, every opaque
/// block start replayed on the wire must be matched by a stop -- a
/// strict Anthropic SDK / claude-code consumer rejects an unmatched
/// block. Opaque blocks live in `opaque_index_map` (keyed by upstream
/// index, ascending) rather than `state.open`, so `close_open_block`
/// does not reach them; this helper drains that map.
///
/// Consumes the map via `std::mem::take`, so calling it more than once
/// per stream is a harmless no-op: the terminal chunk paths and
/// `render_eos` can each invoke it without risking a duplicate
/// `content_block_stop`.
pub(super) fn close_lingering_opaque_blocks(
    state: &mut AnthropicStreamState,
    events: &mut Vec<SseEvent>,
) {
    for (_, ingress_index) in std::mem::take(&mut state.opaque_index_map) {
        events.push(SseEvent::named(
            "content_block_stop",
            format!("{{\"type\":\"content_block_stop\",\"index\":{ingress_index}}}"),
        ));
    }
}

pub(super) fn push_block_delta(events: &mut Vec<SseEvent>, idx: usize, delta: Value) {
    events.push(SseEvent::named(
        "content_block_delta",
        serde_json::to_string(&json!({
            "type": "content_block_delta",
            "index": idx,
            "delta": delta,
        }))
        .unwrap_or_default(),
    ));
}

/// Emit the `message_delta` that closes the message, with the held usage and
/// what the upstream carried for it. A message that showed refusal text
/// stops as [`refused_stop_reason`] says, with no stop sequence.
pub(super) fn emit_closing_delta(
    state: &mut AnthropicStreamState,
    finish_reason: &str,
    matched_stop_sequence: Option<&str>,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    let (finish_reason, matched_stop_sequence) = if state.refused {
        let stop_reason = refused_stop_reason(Some(finish_reason), state.sent_call);
        (stop_reason, None)
    } else {
        (finish_reason, matched_stop_sequence)
    };
    let carried = state.carried.take_message_delta();
    let usage = state.held_usage.take();
    emit_message_delta(
        Some(finish_reason),
        matched_stop_sequence,
        usage.as_ref(),
        carried.as_ref(),
        events,
        edits,
    );
}

pub(super) fn emit_message_delta(
    finish_reason: Option<&str>,
    matched_stop_sequence: Option<&str>,
    usage: Option<&UsageDelta>,
    carried: Option<&MessageDeltaCarriage>,
    events: &mut Vec<SseEvent>,
    edits: &mut ResponseEdits,
) {
    let mut delta = Map::new();
    // When the upstream surfaced a matched stop sequence, override the
    // OpenAI mapping with the native `stop_sequence` shape. Otherwise
    // fall back to the lossy `finish_reason -> stop_reason` mapping
    // and emit a null `stop_sequence`.
    let (stop_reason_value, stop_sequence_value) = if let Some(seq) = matched_stop_sequence {
        (
            Value::String("stop_sequence".into()),
            Value::String(seq.to_string()),
        )
    } else {
        (
            finish_reason.map_or(Value::Null, |fr| {
                Value::String(openai_finish_to_anthropic_stop(fr).into())
            }),
            Value::Null,
        )
    };
    delta.insert("stop_reason".into(), stop_reason_value);
    delta.insert("stop_sequence".into(), stop_sequence_value);
    if let Some(carried) = carried {
        merge_carried(&mut delta, &carried.delta);
    }

    let mut payload = Map::new();
    payload.insert("type".into(), Value::String("message_delta".into()));
    payload.insert("delta".into(), Value::Object(delta));

    if let Some(u) = usage {
        let mut wire_usage = Map::new();
        // Anthropic's wire semantics: `input_tokens` is the RAW input
        // portion (cache_creation and cache_read are separate fields).
        // Canonical `prompt_tokens` is the summed total, so subtract
        // cache fields to recover the raw value. Real Anthropic emits
        // `input_tokens` on message_delta mirroring the message_start
        // value, and downstream consumers need it because routectl's
        // `message_start` carries only the selected opening (an upstream
        // first-event count or an estimate), not the terminal count.
        //
        // Always emit both `input_tokens` and `output_tokens` on the
        // closing delta. Anthropic requires both fields; when the
        // upstream UsageDelta omits either, default to 0 rather than
        // omitting the key entirely.
        declare_usage_fill(u, edits);
        let raw_input = u
            .prompt_tokens
            .unwrap_or(0)
            .saturating_sub(u.cache_creation_input_tokens.unwrap_or(0))
            .saturating_sub(u.cache_read_input_tokens.unwrap_or(0));
        wire_usage.insert("input_tokens".into(), json!(raw_input));
        wire_usage.insert(
            "output_tokens".into(),
            json!(u.completion_tokens.unwrap_or(0)),
        );
        cache_fields_into(
            &mut wire_usage,
            u.cache_creation_input_tokens,
            u.cache_read_input_tokens,
            u.cache_creation.as_ref(),
        );
        if let Some(server_tool_use) = &u.server_tool_use {
            wire_usage.insert("server_tool_use".into(), server_tool_use.clone());
        }
        merge_usage_members(&mut wire_usage, &u.extras);
        if let Some(carried) = carried {
            merge_usage_members(&mut wire_usage, &carried.usage);
        }
        // Guard: only attach `usage` to the payload when the map carries
        // at least one key. Both `input_tokens` and `output_tokens` are
        // always present above, so this is defensive -- it prevents a
        // degenerate empty `usage: {}` object should the construction
        // logic change.
        if !wire_usage.is_empty() {
            payload.insert("usage".into(), Value::Object(wire_usage));
        }
    } else if let Some(carried) = carried {
        withhold_start_usage(&carried.usage);
    }

    if let Some(carried) = carried {
        merge_top_level(&mut payload, &carried.top_level);
    }

    events.push(SseEvent::named(
        "message_delta",
        serde_json::to_string(&Value::Object(payload)).unwrap_or_default(),
    ));
}

pub(super) fn emit_message_stop(state: &mut AnthropicStreamState, events: &mut Vec<SseEvent>) {
    if state.finished {
        return;
    }
    state.finished = true;
    events.push(SseEvent::named(
        "message_stop",
        serde_json::to_string(&json!({"type": "message_stop"})).unwrap_or_default(),
    ));
}

/// Build the dialect-specific terminal error event for an upstream
/// stream failure, after the usage still held. Per Anthropic SSE spec,
/// `event: error` is itself terminal -- no further events follow. The renderer marks
/// `state.finished` so any straggler chunks are dropped by the
/// `render_chunk_internal` post-stop guard (defensive: the spawned
/// task returns immediately after this and the state is dropped
/// anyway, but keeping the invariant prevents a future refactor
/// from silently regressing).
///
/// The error message is sanitized via `routectl_core::sanitize_for_log_with_cap`
/// to filter control chars (CRLF, ANSI escapes, NULs) that would
/// otherwise break SSE framing or forge log lines on downstream
/// text-format subscribers. The caller already strips provider names,
/// upstream bodies, and tokens; this is defense in depth.
pub(super) fn render_error_eos_internal(
    state: &mut AnthropicStreamState,
    error: &dyn std::fmt::Display,
    class: &StreamErrorClass,
) -> Vec<SseEvent> {
    // Fix #5: a late error arriving after a normal clean finish (e.g.
    // an upstream transport error that fires after message_stop has
    // already been emitted) must not push a second terminal event.
    // Anthropic clients treat the `event: error` frame as terminal and
    // a duplicate after message_stop would violate the SSE protocol
    // invariant that no events follow message_stop.
    if state.finished {
        return Vec::new();
    }
    state.finished = true;
    let msg = routectl_core::sanitize_for_log_with_cap(
        &error.to_string(),
        crate::ingress::STREAM_ERROR_MESSAGE_CAP,
    );
    let payload = json!({
        "type": "error",
        "error": {
            "type": class.anthropic_type,
            "message": msg,
        }
    });
    let mut events = Vec::new();
    emit_held_usage(state, &mut events, &mut ResponseEdits::default());
    events.push(SseEvent::named(
        ANTHROPIC_ERROR_EVENT,
        serde_json::to_string(&payload)
            .expect("Value serialization is infallible for BTreeMap-backed literals"),
    ));
    events
}

// ---------------------------------------------------------------------------
// IngressAdapter impl
// ---------------------------------------------------------------------------

/// Construct an `AnthropicStreamState` seeded from the request context:
/// the resolved model (so `message_start` can emit the correct model id
/// even when the upstream stream's first chunk carries an empty model
/// field) and the local input-token estimate (so the synthesized
/// `message_start` reports a non-zero `usage.input_tokens`). An empty
/// model string is stored as `None` so the `message_start` fallback
/// chain falls through to the synthesized-default branch. Everything
/// else defaults.
pub(super) fn new_state(ctx: &StreamRequestContext) -> AnthropicStreamState {
    AnthropicStreamState {
        req_model: (!ctx.model.is_empty()).then(|| ctx.model.clone()),
        input_tokens_estimate: ctx.input_tokens_estimate,
        early_opening: ctx.early_opening.clone(),
        ..Default::default()
    }
}

#[cfg(test)]
#[path = "stream_tests.rs"]
mod tests;
