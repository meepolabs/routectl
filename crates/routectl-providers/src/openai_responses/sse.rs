//! OpenAI Responses SSE event state machine.
//!
//! The Responses API streams a typed sequence of `response.*` events
//! over SSE. Each event carries an `output_index` (when applicable)
//! that identifies WHICH output item the event applies to; output
//! items can interleave on the wire (a reasoning item can stream
//! summary deltas while a message item starts emitting text deltas in
//! parallel). The state machine here keeps a `HashMap<u32, BlockState>`
//! keyed on `output_index` so deltas route to the correct block.
//!
//! Block states (mirrors codex's per-item dispatch):
//! - `Text`     -- assistant message item; text deltas flow through
//! - `Reasoning` -- chain-of-thought item; summary + content deltas
//!   accumulate, encrypted_content flushes on item.done
//! - `ToolUse`  -- function_call item; argument deltas stream
//!   through, or, when no delta carried them, the final arguments from
//!   `function_call_arguments.done` / `output_item.done` are emitted once.
//!   On the codex lane a call to a tool whose empty optional arguments the
//!   `empty_optional` filter can remove is held back instead: its arguments
//!   are emitted once, filtered, when a done event (or completion) settles
//!   them. For a Chat client, a call's first chunk follows one for each
//!   open lower call not sent yet, naming it with empty arguments
//! - `Passthrough` -- any other item type (e.g. `custom_tool_call`); the
//!   whole item rides one `OpaqueSseEvent::OutputItem` chunk, emitted at
//!   `output_item.done` (or flushed at completion when no done event came),
//!   and only for a client whose dialect can carry it
//!
//! Indices (`call_index`, `detail_index`) are assigned dense (0, 1, 2,
//! ...) per stream via `next_call_index` / `next_detail_index`
//! counters on `ResponsesStreamState` so OpenAI SSE clients see stable
//! `tool_calls[].index` / `reasoning_details[].index`.
//!
//! Reference: `codex-rs/codex-api/src/sse/responses.rs:297-431` --
//! the event dispatch surface in codex.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

use serde_json::{Value, json};
use uuid::Uuid;

use routectl_core::{
    ChatChunk, Error, MessageItemKey, MessageItemKeys, OpaqueSseEvent, ReasoningDetail,
    ReasoningDetailKind, ReplyDefect, ReplyReadFailure, RequestObservation, RequestProvenance,
    ResponsesEnvelope, ResponsesItemMembers, Result, Role, ToolDef, UpstreamMeta, UsageInputSource,
    schema::{ChunkChoice, ChunkDelta, UsageDelta},
    wire_check::{IngressDialect, WireTap},
};

/// Discriminant returned by `BlockState::tag` for log-context strings.
const BLOCK_TAG_TEXT: &str = "text";
const BLOCK_TAG_REASONING: &str = "reasoning";
const BLOCK_TAG_TOOL_USE: &str = "tool_use";
const BLOCK_TAG_PASSTHROUGH: &str = "passthrough";

/// Per-stream cap on the number of distinct `output_index` entries
/// the openai-responses SSE state machine's block map will hold.
/// Legitimate Responses streams emit a small handful of output items
/// per turn; an adversarial upstream could stream thousands of distinct
/// indices to drive the map toward OOM. 4096 is well above any
/// legitimate breadth.
pub(super) const MAX_OUTPUT_BLOCKS: usize = 4096;

use super::empty_optional::EmptyOptionalFilter;
use super::response::{
    cache_details, map_finish_reason, search_count, upstream_error_from_failed,
    upstream_error_from_object,
};
use super::response_types::{
    OUTPUT_FUNCTION_CALL_ITEM_KEYS, OUTPUT_MESSAGE_ITEM_KEYS, ResponsesResponse,
    ResponsesStreamEvent, item_members, output_text_members, output_text_part_members,
    reasoning_item_members,
};
use super::{AuthKind, lane_format_tag};

/// The item event an output item's members were read from.
#[derive(Debug, Clone, Copy)]
enum ItemEvent {
    Added,
    Done,
}

/// One streamed part of a reasoning item: a summary part or a reasoning
/// text part, by the vendor's own index within the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasoningPart {
    Summary(u32),
    Text(u32),
}

/// Per-output-item streaming state.
#[derive(Debug, Clone)]
enum BlockState {
    /// Assistant message item streaming text deltas, and the key its
    /// content parts' members are carried under.
    Text {
        item_id: String,
        key: MessageItemKey,
    },
    /// Reasoning item. Accumulates summary + content text for forward-
    /// compat tracing; the actual chunks are emitted as the deltas
    /// arrive. `encrypted_content` is captured at item.added (if
    /// pre-known) or item.done (more common) and emitted then.
    /// `item_id` is the upstream-stable id (e.g. "rs_1") used to stamp
    /// every emitted `ReasoningDetail.id` so multi-turn replay groups
    /// details back into one Reasoning input item.
    Reasoning {
        item_id: String,
        /// The item-level index, carried by the item's signature detail.
        detail_index: u32,
        /// The detail index of each streamed part of this item, keyed by
        /// its kind and the vendor's `summary_index` or `content_index`,
        /// so every delta of one part shares one index and two parts
        /// never do.
        parts: Vec<(ReasoningPart, u32)>,
        encrypted_content: Option<String>,
    },
    /// Function-call item. `arguments` holds every argument byte
    /// already emitted downstream. Empty means no argument has been sent
    /// yet, so the final arguments carried by
    /// `function_call_arguments.done` (or, failing that, by the item on
    /// `output_item.done`) are emitted in one chunk. `finalized` is
    /// set once a done event has settled the arguments; any delta
    /// arriving after that would append to an already-complete JSON
    /// value, so it is dropped. `zero_arg_deferred` records an empty
    /// `function_call_arguments.done` left for `output_item.done` to
    /// settle; a stream that completes without that event settles it as
    /// `{}` at completion. `buffered` holds the deltas back: `arguments`
    /// then accumulates bytes not yet sent, emitted filtered and whole once
    /// a done event or the completion settles them.
    ToolUse {
        #[allow(dead_code)]
        item_id: String,
        call_id: String,
        name: String,
        call_index: u32,
        arguments: String,
        finalized: bool,
        zero_arg_deferred: bool,
        buffered: bool,
    },
    /// An output item of a type this parser does not model, held as the
    /// item.added payload until its done event (or completion) settles it.
    Passthrough { item: Value },
}

impl BlockState {
    /// Short tag for log context. Cheap (no allocation) and stable
    /// across the lifetime of the state machine.
    const fn tag(&self) -> &'static str {
        match self {
            Self::Text { .. } => BLOCK_TAG_TEXT,
            Self::Reasoning { .. } => BLOCK_TAG_REASONING,
            Self::ToolUse { .. } => BLOCK_TAG_TOOL_USE,
            Self::Passthrough { .. } => BLOCK_TAG_PASSTHROUGH,
        }
    }
}

/// How many items of one type (calls, or messages) a stream opened, and how
/// many its `output_item.done` events prove there are. An upstream may change
/// an item's id or index between events, so a done event proves one more item
/// only when both are new.
#[derive(Debug, Default)]
struct ItemTally {
    opened: usize,
    finished: usize,
    /// The indexes and ids of finished items, at most [`MAX_OUTPUT_BLOCKS`]
    /// of each.
    indexes: HashSet<u32>,
    /// Digests, so that a long id costs no more than a short one.
    ids: HashSet<u64>,
    /// Set once a done event lacked an id or an index: it may have been any
    /// item, so no later one proves another.
    ambiguous: bool,
}

impl ItemTally {
    fn note_finished(&mut self, index: Option<u32>, id: Option<&str>) {
        let is_first = self.finished == 0;
        let is_new = if let (Some(index), Some(id)) = (index, id)
            && self.indexes.len().max(self.ids.len()) < MAX_OUTPUT_BLOCKS
        {
            let digest = BuildHasherDefault::<DefaultHasher>::default().hash_one(id);
            // Both are noted, whichever is new.
            self.indexes.insert(index) & self.ids.insert(digest)
        } else {
            self.ambiguous = true;
            false
        };
        self.finished += usize::from(is_first || (is_new && !self.ambiguous));
    }
}

/// Persistent state across all SSE events for one streaming response.
#[derive(Debug, Default)]
pub struct ResponsesStreamState {
    /// Set from `response.created.response.id` (or the first event
    /// that carries an id). Threaded onto every emitted chunk so
    /// OpenAI SSE clients can correlate.
    pub(crate) response_id: String,
    /// Set from `response.created.response.model`.
    pub(crate) model: String,
    /// The model id sent upstream, for log lines. The reply's own `model` is
    /// the upstream's word: it may be missing, or name a dated variant.
    pub(crate) requested_model: String,
    /// Per-output-item state. Keyed on `output_index`.
    blocks: HashMap<u32, BlockState>,
    /// `output_index` and `content_index` of the `output_text` part the
    /// latest text chunk belonged to. A text chunk for a different item
    /// carries that item's id, and one for a different part that part's
    /// identity, so interleaved items and parts never borrow each other's.
    last_text_part: Option<(u32, u32)>,
    /// The item of the latest refusal chunk, until text follows it: only a
    /// refusal chunk that switches items carries its item's id.
    last_refusal_item: Option<MessageItemKey>,
    /// Dense counter for OpenAI-shape `tool_calls[].index`.
    next_call_index: u32,
    /// One past the highest call index sent. For a Chat client, every open
    /// call below it was sent too, if only by name.
    next_unsent_call: u32,
    /// Dense counter for `reasoning_details[].index`.
    next_detail_index: u32,
    /// The keys of the message items opened so far.
    message_keys: MessageItemKeys,
    /// True once `response.created` has been processed; used to emit
    /// the opening `delta.role="assistant"` chunk exactly once per
    /// stream, before any content delta.
    created_emitted: bool,
    /// Sticky flag: set to `true` the first time `handle_item_added`
    /// sees a `function_call` item, and never reset for the lifetime
    /// of the stream. Consulted by `handle_completed` so the terminal
    /// `finish_reason` maps to `tool_calls` even if the
    /// `response.completed` body's `output` array is empty (a wire
    /// pattern the chatgpt-oauth backend has been observed emitting).
    /// We can't read this off `self.blocks` because `handle_item_done`
    /// reaps blocks per item-done event, so by `response.completed`
    /// the map is empty. Bug F (cc-via-* 2026-05-18).
    saw_function_call: bool,
    /// Lane that minted this stream. Selects the reasoning format tag
    /// stamped on every emitted detail, so the streaming path and the
    /// non-streaming path agree tag-for-tag on the same lane.
    auth_kind: AuthKind,
    /// Ingress dialect of the client this stream answers. Decides whether
    /// a passthrough item is emitted or dropped.
    provenance: RequestProvenance,
    /// The client request's observation slot, installed only around the
    /// synchronous drop count so the loss reaches that request's usage row.
    observation: Option<RequestObservation>,
    /// Set once this stream counted an output item it could not deliver,
    /// so the class counts once per stream even with no observation slot.
    unrepresentable_counted: bool,
    /// Set once an item.added past the block cap was WARNed; later ones
    /// log at DEBUG so an over-producing upstream cannot flood the log.
    cap_warned: bool,
    /// The request's empty-optional lookup, present only on the codex lane.
    /// A call to a tool it can filter is buffered.
    empty_optional: Option<EmptyOptionalFilter>,
    /// The request's wire tap, for declaring a removal on a compared
    /// response leg.
    wire_tap: Option<WireTap>,
    /// The refusal text emitted so far, for a client that receives it.
    refusals: carriage::Refusals,
    /// Sticky: set once a refusal event arrives, whether or not the event
    /// itself is carried to the client. Marks the terminal chunk's carrier
    /// refused.
    saw_refusal: bool,
    calls: ItemTally,
    /// Message items; finished ones only when they hold text.
    messages: ItemTally,
    /// Set once an item opened without a type: it may be any item a closing
    /// event holds.
    opened_untyped: bool,
    /// The events of [`Self::warn_once`] already logged.
    warned: BTreeSet<&'static str>,
    /// The web searches the upstream finished, whatever the client.
    searches: usize,
    /// The searches converted for a Messages client so far.
    converted: crate::hosted_search::ConvertedReply,
    /// Set once this stream counted citations it did not send.
    citations_counted: bool,
    /// Where the text sent so far stands, for a Chat client that gets the
    /// sources of it.
    pub(super) sources: Option<crate::hosted_search::ChatSources>,
    tolerated: crate::reply_read::ToleratedDefects,
}

impl ResponsesStreamState {
    /// The stream state for one request: `tools` are the tools it declared
    /// and `wire_tap` its tap, read only on the codex lane.
    #[must_use]
    pub(crate) fn new(
        auth_kind: AuthKind,
        provenance: RequestProvenance,
        observation: Option<RequestObservation>,
        tools: &[ToolDef],
        wire_tap: Option<WireTap>,
    ) -> Self {
        let empty_optional = auth_kind
            .is_codex_lane()
            .then(|| EmptyOptionalFilter::from_tools(tools));
        Self {
            auth_kind,
            provenance,
            observation,
            empty_optional,
            wire_tap,
            ..Self::default()
        }
    }

    /// Process one SSE event. Returns:
    ///   - `Ok(chunks)`: zero-or-more chunks to forward (empty for
    ///     housekeeping events like in_progress/output_text.done)
    ///   - `Err(_)`: a fatal stream error -- `response.failed` or a
    ///     malformed event payload. The caller terminates the stream.
    pub(crate) fn parse_event(
        &mut self,
        provider_id: &str,
        event: ResponsesStreamEvent,
    ) -> Result<Vec<ChatChunk>> {
        let kind = event.kind.clone();
        self.saw_refusal |= kind.starts_with(REFUSAL_EVENT_PREFIX);
        let carried = self.event_carriage(&kind, &event);
        let result = self.dispatch_event(provider_id, &kind, event);
        if is_terminal_event(&kind) {
            self.report_stream_end(provider_id);
        }
        result.map(|chunks| self.attach_carriage(chunks, carried))
    }

    /// Record what is known only once the upstream's stream ends. Every way
    /// it can end passes here before the client gets the error or the finish,
    /// some twice; a reader that leaves early does not.
    pub(crate) fn report_stream_end(&mut self, provider_id: &str) {
        self.report_late_finished(provider_id);
        self.report_removed_empty_optionals(provider_id);
    }

    /// Count, log and declare the empty optional arguments this stream
    /// removed, at most once.
    fn report_removed_empty_optionals(&mut self, provider_id: &str) {
        let Some(filter) = self.empty_optional.as_mut() else {
            return;
        };
        let removed = filter.take_removed();
        super::response::report_empty_optionals_removed(
            provider_id,
            self.observation.as_ref(),
            self.wire_tap.as_ref(),
            &removed,
        );
    }

    fn dispatch_event(
        &mut self,
        provider_id: &str,
        kind: &str,
        event: ResponsesStreamEvent,
    ) -> Result<Vec<ChatChunk>> {
        match kind {
            "response.created" => Ok(self.handle_created(&event)),
            "response.in_progress" => Ok(Vec::new()),
            "response.output_item.added" => Ok(self.handle_item_added(provider_id, &event)),
            "response.output_text.delta" => Ok(self.handle_text_delta(provider_id, &event)),
            "response.output_text.done" => Ok(Vec::new()),
            "response.content_part.done" => Ok(self.handle_part_done(&event)),
            "response.refusal.delta" => Ok(self.handle_refusal_delta(&event)),
            "response.refusal.done" => Ok(self.handle_refusal_done(&event)),
            "response.reasoning_summary_text.delta" => {
                Ok(self.handle_reasoning_summary_delta(&event))
            }
            "response.reasoning_text.delta" => Ok(self.handle_reasoning_text_delta(&event)),
            "response.reasoning_summary_part.added" => Ok(Vec::new()),
            "response.function_call_arguments.delta" => {
                Ok(self.handle_function_call_delta(provider_id, &event))
            }
            "response.function_call_arguments.done" => {
                Ok(self.handle_function_call_args_done(provider_id, &event))
            }
            // The item's own done event carries the whole input; the
            // incremental preview is not forwarded.
            "response.custom_tool_call_input.delta" => Ok(Vec::new()),
            "response.output_item.done" => Ok(self.handle_item_done(provider_id, &event)),
            "response.completed" => self.handle_completed(provider_id, &event),
            "response.incomplete" => self.handle_incomplete(provider_id, &event),
            "response.failed" => Err(self.handle_failed(provider_id, &event)),
            "response.cancelled" => Err(self.handle_cancelled(provider_id, &event)),
            other => {
                // Forward compat: a new event kind ships without a
                // rebuild. DEBUG (not WARN) because OpenAI adds new
                // event kinds frequently and WARN would flood the log.
                // A Responses client gets an unknown event itself, through
                // the carriage `parse_event` attaches.
                if !(self.carries_unmodeled() && carriage::is_carried_whole(other)) {
                    tracing::debug!(
                        provider = provider_id,
                        event_type = %routectl_core::upstream_text_for_log(other),
                        "openai-responses: skipping unknown stream event"
                    );
                }
                Ok(Vec::new())
            }
        }
    }

    // ------------------------------------------------------------------
    // Event handlers
    // ------------------------------------------------------------------

    fn handle_created(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        if let Some(resp) = event.response.as_ref() {
            if let Some(id) = resp.get("id").and_then(|v| v.as_str()) {
                self.response_id = id.to_string();
            }
            if let Some(model) = resp.get("model").and_then(|v| v.as_str()) {
                self.model = model.to_string();
            }
        }
        if self.created_emitted {
            return Vec::new();
        }
        let created_at = event
            .response
            .as_ref()
            .and_then(|resp| resp.get("created_at"))
            .and_then(Value::as_i64);
        self.created_emitted = true;
        // Opening role chunk: an OpenAI-Chat stream opens with a single
        // `delta.role="assistant"` chunk before any content delta. Emitted
        // once per stream (guarded by `created_emitted`), matching every
        // peer egress lane.
        vec![ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    role: Some(Role::Assistant),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: created_at.map(|created_at| {
                UpstreamMeta::from_responses_envelope(ResponsesEnvelope::of_created_at(created_at))
                    .with_wire_dialect(IngressDialect::Responses)
            }),
        }]
    }

    fn handle_item_added(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
    ) -> Vec<ChatChunk> {
        match event.item.as_ref().map_or("", item_type_of) {
            "function_call" => self.calls.opened += 1,
            "message" => self.messages.opened += 1,
            "" => self.opened_untyped = true,
            _ => {}
        }
        let Some(idx) = event.output_index else {
            tracing::debug!(
                provider = provider_id,
                "openai-responses: output_item.added without output_index"
            );
            return Vec::new();
        };
        let Some(item) = event.item.as_ref() else {
            return Vec::new();
        };
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let item_id = item
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Set the sticky `saw_function_call` flag BEFORE the
        // bounded-growth cap check below. If the cap-skip fires on
        // a function_call item we still must remember the fact so
        // `handle_completed` maps the terminal status to
        // `tool_calls` (Bug F). Without this ordering, an
        // adversarial-or-extreme stream that pushes >512 reasoning
        // items before a function_call would silently report
        // `finish_reason="stop"`.
        if item_type == "function_call" {
            self.saw_function_call = true;
        }

        // Bounded-growth guard: AWS / OpenAI legitimate responses
        // emit a small handful of output items per turn (typically
        // 1-5: optional reasoning + message + N tool calls). An
        // adversarial upstream could stream thousands of distinct
        // `output_index` values to grow the blocks map unboundedly.
        // The stream remains usable for items below the cap.
        if !self.blocks.contains_key(&idx) && self.blocks.len() >= MAX_OUTPUT_BLOCKS {
            self.skip_item_beyond_cap(provider_id, idx, item_type);
            return Vec::new();
        }

        let message_key = (item_type == "message").then(|| self.message_keys.next(&item_id));
        let carrier = self.item_members_chunk(item, message_key.as_ref(), ItemEvent::Added);
        if let Some(key) = message_key {
            self.note_message(idx, &item_id, &key);
            self.blocks.insert(idx, BlockState::Text { item_id, key });
            return carrier.into_iter().collect();
        }
        match item_type {
            "reasoning" => {
                let detail_index = self.next_detail_index;
                self.next_detail_index += 1;
                let encrypted_content = item
                    .get("encrypted_content")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(std::string::ToString::to_string);
                self.blocks.insert(
                    idx,
                    BlockState::Reasoning {
                        item_id,
                        detail_index,
                        parts: Vec::new(),
                        encrypted_content,
                    },
                );
            }
            "function_call" => {
                let call_id = item
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let call_index = self.next_call_index;
                self.next_call_index += 1;
                let buffered = self
                    .empty_optional
                    .as_ref()
                    .is_some_and(|filter| filter.filters(&name));
                self.blocks.insert(
                    idx,
                    BlockState::ToolUse {
                        item_id,
                        call_id,
                        name,
                        call_index,
                        arguments: String::new(),
                        finalized: false,
                        zero_arg_deferred: false,
                        buffered,
                    },
                );
                // The sticky `saw_function_call` flag was already set
                // above (pre-cap) so this branch does not duplicate it.
            }
            _ => {
                self.blocks
                    .insert(idx, BlockState::Passthrough { item: item.clone() });
            }
        }
        carrier.into_iter().collect()
    }

    fn handle_text_delta(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
    ) -> Vec<ChatChunk> {
        let Some(delta) = event.delta.as_deref() else {
            return Vec::new();
        };
        // Gate on a live Text block at the event's `output_index`. A
        // text delta for an unknown index or a non-Text block is a
        // wire-protocol bug (or a never-before-seen interleaving) and
        // routing it through the Text accumulator would corrupt the
        // assistant's output. Each dropped delta logs at DEBUG below; the
        // first one with text in it also logs the reply's one WARN.
        self.report_unplaced_text(provider_id, event, delta);
        let Some(output_index) = event.output_index else {
            tracing::debug!(
                provider = provider_id,
                "openai-responses: output_text.delta without output_index; ignoring"
            );
            return Vec::new();
        };
        let content_index = event.content_index.unwrap_or(0);
        let last = self.last_text_part;
        let switches_item = last.map(|(item, _)| item) != Some(output_index);
        let switches_part = last != Some((output_index, content_index));
        let (opening_item_id, opening_part) = match self.blocks.get(&output_index) {
            Some(BlockState::Text { item_id, key }) => (
                (switches_item && !item_id.is_empty()).then(|| item_id.clone()),
                (switches_part && self.carries_unmodeled()).then(|| (key.clone(), content_index)),
            ),
            Some(state) => {
                tracing::debug!(
                    provider = provider_id,
                    output_index,
                    block = state.tag(),
                    "openai-responses: output_text.delta for non-Text block; ignoring"
                );
                return Vec::new();
            }
            None => {
                tracing::debug!(
                    provider = provider_id,
                    output_index,
                    "openai-responses: output_text.delta for unknown block; ignoring"
                );
                return Vec::new();
            }
        };
        if let Some(sources) = &mut self.sources {
            sources.push_text(output_index, content_index, delta);
        }
        self.last_text_part = Some((output_index, content_index));
        self.last_refusal_item = None;
        let mut chunk = self.text_chunk(delta.to_string());
        chunk.upstream_meta = text_part_meta(opening_item_id, opening_part);
        vec![chunk]
    }

    fn handle_reasoning_summary_delta(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let part = ReasoningPart::Summary(event.summary_index.unwrap_or(0));
        let Some((detail_index, detail_id, delta)) = self.reasoning_part(event, part) else {
            return Vec::new();
        };
        vec![self.reasoning_summary_chunk(&detail_id, detail_index, delta)]
    }

    fn handle_reasoning_text_delta(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let part = ReasoningPart::Text(event.content_index.unwrap_or(0));
        let Some((detail_index, detail_id, delta)) = self.reasoning_part(event, part) else {
            return Vec::new();
        };
        vec![self.reasoning_text_chunk(&detail_id, detail_index, delta)]
    }

    /// The detail index and item id for a reasoning delta's `part`, and its
    /// text. A part seen for the first time takes the next dense index.
    fn reasoning_part(
        &mut self,
        event: &ResponsesStreamEvent,
        part: ReasoningPart,
    ) -> Option<(u32, String, String)> {
        let delta = event.delta.as_deref()?;
        let idx = event.output_index?;
        let next = self.next_detail_index;
        let Some(BlockState::Reasoning { item_id, parts, .. }) = self.blocks.get_mut(&idx) else {
            return None;
        };
        let detail_index = match parts.iter().find(|(seen, _)| *seen == part) {
            Some((_, index)) => *index,
            None => {
                parts.push((part, next));
                self.next_detail_index += 1;
                next
            }
        };
        Some((detail_index, item_id.clone(), delta.to_string()))
    }

    fn handle_function_call_delta(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
    ) -> Vec<ChatChunk> {
        let Some(delta) = event.delta.as_deref() else {
            return Vec::new();
        };
        let Some(idx) = event.output_index else {
            return Vec::new();
        };
        let (call_id, name, call_index) = match self.blocks.get_mut(&idx) {
            Some(BlockState::ToolUse {
                finalized: true, ..
            }) => {
                tracing::debug!(
                    provider = provider_id,
                    output_index = idx,
                    "openai-responses: function_call argument delta after done event; dropping"
                );
                return Vec::new();
            }
            Some(BlockState::ToolUse {
                call_id,
                name,
                call_index,
                arguments,
                buffered,
                ..
            }) => {
                arguments.push_str(delta);
                if *buffered {
                    return Vec::new();
                }
                (call_id.clone(), name.clone(), *call_index)
            }
            _ => return Vec::new(),
        };
        self.call_chunks(call_id, name, call_index, delta.to_string())
    }

    fn handle_function_call_args_done(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
    ) -> Vec<ChatChunk> {
        self.report_other_call(provider_id, event, event.call_id.as_deref());
        let (Some(idx), Some(final_args)) = (event.output_index, event.arguments.as_deref()) else {
            return Vec::new();
        };
        // An empty payload with nothing streamed yet settles nothing:
        // output_item.done may still carry the real arguments, and it
        // commits `{}` itself when it does not.
        if final_args.is_empty()
            && let Some(BlockState::ToolUse {
                arguments,
                zero_arg_deferred,
                ..
            }) = self.blocks.get_mut(&idx)
            && arguments.is_empty()
        {
            *zero_arg_deferred = true;
            return Vec::new();
        }
        self.finalize_tool_arguments(provider_id, idx, final_args)
    }

    /// Emit a ToolUse block's arguments from a done-event payload.
    /// Some upstreams send no `function_call_arguments.delta` at all
    /// and carry the arguments only on the done events; without this
    /// the client sees `finish_reason=tool_calls` with no tool call.
    /// When deltas already streamed bytes those are kept as-is, so the
    /// arguments are never emitted twice.
    fn finalize_tool_arguments(
        &mut self,
        provider_id: &str,
        idx: u32,
        final_args: &str,
    ) -> Vec<ChatChunk> {
        let Some(BlockState::ToolUse {
            call_id,
            name,
            call_index,
            arguments,
            finalized,
            buffered,
            ..
        }) = self.blocks.get_mut(&idx)
        else {
            return Vec::new();
        };
        let was_finalized = std::mem::replace(finalized, true);
        let final_args = super::response::zero_arg_as_empty_object(final_args);
        if *buffered {
            if was_finalized {
                return Vec::new();
            }
            if arguments.is_empty() {
                arguments.push_str(final_args);
            }
            let held = (
                call_id.clone(),
                name.clone(),
                *call_index,
                arguments.clone(),
            );
            return self.emit_buffered_arguments(held);
        }
        if !arguments.is_empty() {
            if arguments.as_str() != final_args {
                tracing::debug!(
                    provider = provider_id,
                    output_index = idx,
                    streamed_len = arguments.len(),
                    final_len = final_args.len(),
                    "openai-responses: final function_call arguments differ from streamed deltas; keeping streamed"
                );
            }
            return Vec::new();
        }
        arguments.push_str(final_args);
        let (call_id, name, call_index) = (call_id.clone(), name.clone(), *call_index);
        self.call_chunks(call_id, name, call_index, final_args.to_string())
    }

    /// Send a buffered call's arguments in one chunk, without the empty
    /// optional arguments the filter removes. Held deltas win over a done
    /// payload, as they do for a call whose deltas streamed.
    fn emit_buffered_arguments(
        &mut self,
        (call_id, name, call_index, held): (String, String, u32, String),
    ) -> Vec<ChatChunk> {
        let arguments = match self.empty_optional.as_mut() {
            Some(filter) => filter.apply(&name, &held).into_owned(),
            None => held,
        };
        self.call_chunks(call_id, name, call_index, arguments)
    }

    /// The chunk sending `arguments` for a call. For a Chat client, a call's
    /// first chunk follows one for each open lower call not sent yet, naming
    /// it with empty arguments: a client that inserts calls by position would
    /// otherwise merge them.
    fn call_chunks(
        &mut self,
        call_id: String,
        name: String,
        call_index: u32,
        arguments: String,
    ) -> Vec<ChatChunk> {
        let unsent = self.next_unsent_call..call_index;
        self.next_unsent_call = unsent.start.max(call_index + 1);
        if unsent.is_empty() || self.provenance != RequestProvenance::OpenaiIngress {
            return vec![self.tool_delta_chunk(call_id, name, call_index, arguments)];
        }
        let mut calls = vec![(call_index, call_id, name, arguments)];
        calls.extend(self.blocks.values().filter_map(|block| match block {
            BlockState::ToolUse {
                call_id,
                name,
                call_index,
                ..
            } if unsent.contains(call_index) => {
                Some((*call_index, call_id.clone(), name.clone(), String::new()))
            }
            _ => None,
        }));
        calls.sort_unstable_by_key(|(index, ..)| *index);
        calls
            .into_iter()
            .map(|(index, id, name, arguments)| self.tool_delta_chunk(id, name, index, arguments))
            .collect()
    }

    fn handle_item_done(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
    ) -> Vec<ChatChunk> {
        if let Some(item) = event.item.as_ref() {
            self.report_other_call(
                provider_id,
                event,
                item.get("call_id").and_then(Value::as_str),
            );
            let tally = match item_type_of(item) {
                "function_call" => Some(&mut self.calls),
                _ if holds_text(item) => Some(&mut self.messages),
                _ => None,
            };
            if let Some(tally) = tally {
                tally.note_finished(event.output_index, item_name(item));
            }
            self.count_citations(item);
        }
        let mut chunks = self.settle_item_refusals(event);
        let Some(idx) = event.output_index else {
            return chunks;
        };
        if let Some(item) = event.item.as_ref() {
            chunks.extend(self.sources_chunk(idx, item, false));
        }
        if matches!(self.blocks.get(&idx), Some(BlockState::Passthrough { .. })) {
            chunks.extend(self.settle_passthrough(provider_id, idx, event.item.as_ref()));
            return chunks;
        }
        if matches!(self.blocks.get(&idx), Some(BlockState::ToolUse { .. })) {
            let final_args = match event.item.as_ref().and_then(|v| v.get("arguments")) {
                Some(Value::String(s)) => s.as_str(),
                Some(other) => {
                    tracing::debug!(
                        provider = provider_id,
                        output_index = idx,
                        arguments_type = json_type_name(other),
                        "openai-responses: function_call item.done arguments are not a string"
                    );
                    ""
                }
                None => {
                    tracing::debug!(
                        provider = provider_id,
                        output_index = idx,
                        "openai-responses: function_call item.done without arguments"
                    );
                    ""
                }
            };
            chunks.extend(self.finalize_tool_arguments(provider_id, idx, final_args));
        }
        // The final item shape may include the `encrypted_content`
        // signature even when item.added didn't carry it (typical
        // shape: signature is computed server-side after reasoning
        // completes). Pull it from event.item.encrypted_content.
        let server_encrypted = event
            .item
            .as_ref()
            .and_then(|v| v.get("encrypted_content"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(std::string::ToString::to_string);

        if let Some(BlockState::Reasoning {
            detail_index,
            encrypted_content,
            item_id,
            ..
        }) = self.blocks.get(&idx)
        {
            let detail_index = *detail_index;
            let detail_id = item_id.clone();
            let sig = server_encrypted.or_else(|| encrypted_content.clone());
            if let Some(sig) = sig {
                chunks.push(self.reasoning_signature_chunk(&detail_id, detail_index, sig));
            }
        }
        if matches!(
            self.blocks.get(&idx),
            Some(
                BlockState::Text { .. } | BlockState::ToolUse { .. } | BlockState::Reasoning { .. }
            )
        ) && let Some(item) = event.item.as_ref()
        {
            let message_key = match self.blocks.get(&idx) {
                Some(BlockState::Text { key, .. }) => Some(key),
                _ => None,
            };
            chunks.extend(self.item_members_chunk(item, message_key, ItemEvent::Done));
            if let Some(key) = message_key {
                let parts = item.get("content").map(output_text_part_members);
                chunks.extend(self.part_members_chunk(key, parts.unwrap_or_default()));
            }
        }
        self.blocks.remove(&idx);
        chunks
    }

    /// The chunk carrying the unmodeled members a `message`,
    /// `function_call` or `reasoning` item has on this item event, keyed by
    /// the identity the Responses render emits the item under, a message item
    /// by its `message_key`. `None` for
    /// any other item, an item with no such member, or a client of another
    /// dialect, which has nowhere to put them.
    fn item_members_chunk(
        &self,
        item: &Value,
        message_key: Option<&MessageItemKey>,
        event: ItemEvent,
    ) -> Option<ChatChunk> {
        if !self.carries_unmodeled() {
            return None;
        }
        let identity = |key: &str| {
            item.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let mut by_item = ResponsesItemMembers::default();
        let owned = match item_type_of(item) {
            "message" => item_members(item, OUTPUT_MESSAGE_ITEM_KEYS),
            "function_call" => item_members(item, OUTPUT_FUNCTION_CALL_ITEM_KEYS),
            "reasoning" => reasoning_item_members(item),
            _ => return None,
        };
        if owned.is_empty() {
            return None;
        }
        match item_type_of(item) {
            "message" => by_item.insert_message(message_key?, owned),
            "function_call" => {
                by_item.function_call.insert(identity("call_id"), owned);
            }
            _ => {
                by_item.reasoning.insert(identity("id"), owned);
            }
        }
        let mut envelope = ResponsesEnvelope::default();
        match event {
            ItemEvent::Added => envelope.added_item_members = by_item,
            ItemEvent::Done => envelope.item_members = by_item,
        }
        Some(
            self.carrier_chunk(
                UpstreamMeta::from_responses_envelope(envelope)
                    .with_wire_dialect(IngressDialect::Responses),
            ),
        )
    }

    /// Carry the members of a finished `output_text` part at once: the render
    /// closes the part when the next one opens, before the item's done event.
    fn handle_part_done(&self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let block = event.output_index.and_then(|index| self.blocks.get(&index));
        let (Some(BlockState::Text { key, .. }), Some(part)) = (block, &event.part) else {
            return Vec::new();
        };
        let members = output_text_members(part);
        if members.is_empty() {
            return Vec::new();
        }
        let parts = vec![(event.content_index.unwrap_or(0), members)];
        self.part_members_chunk(key, parts).into_iter().collect()
    }

    /// The chunk carrying the members of the `output_text` `parts` of the
    /// message item keyed `key`, by position. `None` without one, or for a
    /// client of another dialect.
    fn part_members_chunk(
        &self,
        key: &MessageItemKey,
        parts: Vec<(u32, serde_json::Map<String, Value>)>,
    ) -> Option<ChatChunk> {
        if parts.is_empty() || !self.carries_unmodeled() {
            return None;
        }
        let mut envelope = ResponsesEnvelope::default();
        envelope.item_members.message_parts = parts
            .into_iter()
            .map(|(index, members)| ((key.clone(), index), members))
            .collect();
        Some(
            self.carrier_chunk(
                UpstreamMeta::from_responses_envelope(envelope)
                    .with_wire_dialect(IngressDialect::Responses),
            ),
        )
    }

    fn handle_completed(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
    ) -> Result<Vec<ChatChunk>> {
        // Guard: a `response.completed` event with no `response` field
        // is a malformed payload. Treat it as an upstream error so
        // callers see an explicit failure rather than a silent empty-
        // output completion.
        let resp_value = match event.response.clone() {
            Some(v) => v,
            None => {
                crate::reply_read::note(self.observation.as_ref(), ReplyReadFailure::Unreadable);
                return Err(Error::upstream_rejected(
                    provider_id,
                    "openai-responses: response.completed without response payload",
                    ReplyDefect::member("response", "object", None),
                ));
            }
        };
        self.report_late_body(provider_id, &event.kind, &resp_value);
        let mut sources = Vec::new();
        for (idx, item) in (0..).zip(resp_value["output"].as_array().into_iter().flatten()) {
            self.count_citations(item);
            sources.extend(self.sources_chunk(idx, item, true));
        }
        let unsettled_items = self.flush_unsettled_passthrough(provider_id, &resp_value);
        let mut resp = self
            .read_terminal_body(provider_id, &event.kind, &resp_value)
            .unwrap_or_default();
        let response_members = std::mem::take(&mut resp.extras);

        // `has_function_call` decides whether a `completed` status
        // maps to `tool_calls` (when present) or `stop` (when absent).
        // Two sources, logically OR'd:
        //   (a) walk `resp.output` from the terminal `response.completed`
        //       event body -- matches the non-streaming translator's
        //       `walk_output` invariant.
        //   (b) the `saw_function_call` sticky flag, set in
        //       `handle_item_added` when a `function_call` item first
        //       opens.
        // (a) alone is not enough: the chatgpt-oauth backend has been
        // seen to emit `response.completed` with an empty / missing
        // `response.output` field on streaming responses, so a turn
        // with N function_calls would report `finish_reason="stop"`.
        // We can't consult `self.blocks` for the same fact -- the
        // map is reaped per item-done event so by `response.completed`
        // it is empty. Bug F (cc-via-* 2026-05-18).
        let has_function_call_in_body = resp.output.iter().any(|i| {
            matches!(
                i,
                super::response_types::ResponseOutputItem::FunctionCall { .. }
            )
        });
        let has_function_call = has_function_call_in_body || self.saw_function_call;
        let refused = self.saw_refusal || has_refusal_part(&resp.output);
        let incomplete_reason = resp
            .incomplete_details
            .as_ref()
            .and_then(|d| d.reason.as_deref());
        let finish_reason =
            map_finish_reason(resp.status.as_deref(), incomplete_reason, has_function_call);

        let usage_delta = resp.usage.as_ref().map(|u| {
            let cache = cache_details(u.input_tokens_details.as_ref());
            let reasoning_tokens = u
                .output_tokens_details
                .as_ref()
                .and_then(|v| v.get("reasoning_tokens"))
                .and_then(serde_json::Value::as_u64)
                .map(|n| n as u32);
            UsageDelta {
                prompt_tokens: Some(u.input_tokens),
                completion_tokens: Some(u.output_tokens),
                total_tokens: Some(u.total_tokens),
                reasoning_tokens,
                cache_creation_input_tokens: cache.write_total,
                cache_read_input_tokens: cache.read,
                cache_creation: cache.write_split,
                server_tool_use: search_count(self.searches),
                extras: u.carried_members(),
            }
        });

        if !resp.id.is_empty() {
            self.response_id = resp.id;
        }
        if !resp.model.is_empty() {
            self.model = resp.model;
        }

        let mut chunks = sources;
        chunks.extend(self.settle_body_refusals(&resp_value));
        chunks.extend(self.flush_unsettled_calls(provider_id, &resp_value));
        chunks.extend(unsettled_items);
        chunks.push(ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta::default(),
                finish_reason,
                matched_stop_sequence: None,
            }],
            upstream_meta: mark_refused(
                self.completed_meta(usage_delta.is_some(), response_members),
                refused,
            ),
            usage: usage_delta,
            opaque_events: Vec::new(),
        });
        Ok(chunks)
    }

    /// The `response` of a terminal event. None, with a WARN, when a member
    /// of it does not read: the reply then ends without what the body says.
    fn read_terminal_body(
        &mut self,
        provider_id: &str,
        event_type: &str,
        body: &Value,
    ) -> Option<ResponsesResponse> {
        routectl_core::read_reply(body)
            .map_err(|defect| {
                self.tolerated
                    .warn(provider_id, event_type, &defect.within("response"));
            })
            .ok()
    }

    /// The terminal chunk's carrier: the usage provenance when it carries
    /// usage, and the completed body's unmodeled top-level members for a
    /// client of this dialect.
    fn completed_meta(
        &self,
        has_usage: bool,
        response_members: serde_json::Map<String, Value>,
    ) -> Option<UpstreamMeta> {
        let usage_meta = has_usage
            .then(|| UpstreamMeta::from_usage_input_source(UsageInputSource::ExplicitFinal));
        let members_meta = (self.carries_unmodeled() && !response_members.is_empty()).then(|| {
            let mut envelope = ResponsesEnvelope::default();
            envelope.extras = response_members;
            UpstreamMeta::from_responses_envelope(envelope)
        });
        let meta = match (usage_meta, members_meta) {
            (Some(usage), Some(members)) => usage.merge(members),
            (usage, members) => usage.or(members)?,
        };
        Some(meta.with_wire_dialect(IngressDialect::Responses))
    }

    /// Settle, in output order, every call no done event settled. The
    /// terminal body's copy of the call at the same `output_index` supplies
    /// the arguments; held deltas still win over it, as they do over a done
    /// payload. Without a body copy, a call whose empty
    /// `function_call_arguments.done` deferred to an `output_item.done` that
    /// never arrived settles as `{}` and a buffered call settles its held
    /// arguments; any other call has nothing to send.
    fn flush_unsettled_calls(&mut self, provider_id: &str, body: &Value) -> Vec<ChatChunk> {
        let body_output = body.get("output").and_then(Value::as_array);
        let mut unsettled: Vec<(u32, Option<String>)> = self
            .blocks
            .iter()
            .filter_map(|(idx, block)| match block {
                BlockState::ToolUse {
                    finalized: false,
                    zero_arg_deferred,
                    buffered,
                    arguments,
                    call_id,
                    ..
                } => {
                    let body_args = body_output
                        .and_then(|items| items.get(*idx as usize))
                        .and_then(|item| body_call_arguments(item, call_id));
                    let owed = body_args.is_some()
                        || *zero_arg_deferred
                        || (*buffered && !arguments.is_empty());
                    owed.then_some((*idx, body_args))
                }
                _ => None,
            })
            .collect();
        unsettled.sort_unstable_by_key(|(idx, _)| *idx);
        unsettled
            .into_iter()
            .flat_map(|(idx, body_args)| {
                let final_args = body_args.as_deref().unwrap_or("");
                self.finalize_tool_arguments(provider_id, idx, final_args)
            })
            .collect()
    }

    /// Settle the passthrough block at `idx`: emit the finalized item when
    /// the client's dialect can carry it, or a web search in the client's own
    /// form when it is converted, otherwise count the loss. The block
    /// leaves the map here, so a later completion never settles it twice.
    fn settle_passthrough(
        &mut self,
        provider_id: &str,
        idx: u32,
        final_item: Option<&Value>,
    ) -> Vec<ChatChunk> {
        let Some(BlockState::Passthrough { item: added }) = self.blocks.remove(&idx) else {
            return Vec::new();
        };
        let final_item = final_item.filter(|v| same_item_type(v, &added));
        let is_final = final_item.is_some();
        let item = final_item.cloned().unwrap_or(added);
        self.searches += usize::from(crate::hosted_search::counts_as_search(&item, is_final));
        if let Some(chunk) = self.converted_search_chunk(provider_id, idx, &item, is_final) {
            return vec![chunk];
        }
        if self.sources.is_some() && item_type_of(&item) == super::SEARCH_ITEM {
            return Vec::new();
        }
        if !super::client_carries_unmodeled_items(self.provenance) {
            self.drop_unrepresentable_item(provider_id, idx, item_type_of(&item));
            return Vec::new();
        }
        vec![self.opaque_chunk(vec![OpaqueSseEvent::OutputItem { item }])]
    }

    /// The chunk that opens, fills and closes the two blocks of the search
    /// `item`, for a client whose searches are converted; `None` for any
    /// other client or item. The query rides a delta, as Claude streams it: a
    /// client rebuilds a block's input from its deltas.
    fn converted_search_chunk(
        &mut self,
        provider_id: &str,
        idx: u32,
        item: &Value,
        is_final: bool,
    ) -> Option<ChatChunk> {
        if !super::converts_search(self.provenance, self.auth_kind) {
            return None;
        }
        let [mut used, result] = self.converted.convert(item, is_final)?;
        let input = std::mem::replace(&mut used["input"], json!({}));
        let start = |block: &Value| OpaqueSseEvent::ContentBlockStart {
            upstream_index: idx,
            type_tag: item_type_of(block).to_owned(),
            raw_data: block.to_string().into_bytes(),
        };
        let stop = || OpaqueSseEvent::ContentBlockStop {
            upstream_index: idx,
        };
        let delta = json!({"type": "input_json_delta", "partial_json": input.to_string()});
        let events = vec![
            start(&used),
            OpaqueSseEvent::ContentBlockDelta {
                upstream_index: idx,
                raw_delta: delta.to_string().into_bytes(),
            },
            stop(),
            start(&result),
            stop(),
        ];
        if self.converted.take_cut() {
            self.drop_unrepresentable_item(provider_id, idx, super::CUT_SEARCH);
        }
        Some(self.opaque_chunk(events))
    }

    /// The chunk that names the sources of the finished `item`, for a Chat
    /// client that gets them; `None` when it names none, or, in the last event,
    /// none but what its own event named before.
    fn sources_chunk(&mut self, idx: u32, item: &Value, is_last_event: bool) -> Option<ChatChunk> {
        let reply = self.sources.as_mut()?;
        let sources = if is_last_event {
            reply.take_rest(idx, item)
        } else {
            reply.take(idx, item)
        };
        if reply.is_lost() && !std::mem::replace(&mut self.citations_counted, true) {
            super::count_lost_citations(self.observation.as_ref(), super::NO_CHAT_FORM);
        }
        if sources.is_empty() {
            return None;
        }
        let name = super::ANNOTATIONS.to_owned();
        let mut chunk = self.opaque_chunk(vec![OpaqueSseEvent::KnownEventExtras {
            event_type: "response.output_item.done".to_owned(),
            upstream_index: Some(idx),
            members: serde_json::Map::from_iter([(name, Value::Array(sources))]),
        }]);
        let meta = UpstreamMeta::default().with_wire_dialect(IngressDialect::Responses);
        chunk.upstream_meta = Some(meta.with_converted_search());
        Some(chunk)
    }

    /// Count, once per stream, that `item` cites a page for a client whose
    /// searches are converted: the citations are not sent.
    fn count_citations(&mut self, item: &Value) {
        if !self.citations_counted
            && super::converts_search(self.provenance, self.auth_kind)
            && crate::hosted_search::has_url_citation(item)
        {
            self.citations_counted = true;
            super::count_lost_citations(self.observation.as_ref(), super::NO_ENCRYPTED_INDEX);
        }
    }

    /// Settle, in output order, every passthrough block that got no
    /// `output_item.done`, preferring the completed body's copy of the item
    /// at the same `output_index` over the item.added payload.
    fn flush_unsettled_passthrough(&mut self, provider_id: &str, body: &Value) -> Vec<ChatChunk> {
        let mut unsettled: Vec<u32> = self
            .blocks
            .iter()
            .filter_map(|(idx, block)| {
                matches!(block, BlockState::Passthrough { .. }).then_some(*idx)
            })
            .collect();
        unsettled.sort_unstable();
        let body_output = body.get("output").and_then(Value::as_array);
        unsettled
            .into_iter()
            .flat_map(|idx| {
                let body_item = body_output.and_then(|items| items.get(idx as usize));
                self.settle_passthrough(provider_id, idx, body_item)
            })
            .collect()
    }

    /// An item.added past [`MAX_OUTPUT_BLOCKS`] is never tracked, so the
    /// client never receives it, whatever its dialect.
    fn skip_item_beyond_cap(&mut self, provider_id: &str, idx: u32, item_type: &str) {
        if std::mem::replace(&mut self.cap_warned, true) {
            tracing::debug!(
                provider = provider_id,
                output_index = idx,
                item_type = %routectl_core::upstream_text_for_log(item_type),
                "openai-responses: output_item.added beyond cap; skipping"
            );
        } else {
            tracing::warn!(
                provider = provider_id,
                output_index = idx,
                cap = MAX_OUTPUT_BLOCKS,
                item_type = %routectl_core::upstream_text_for_log(item_type),
                "openai-responses: output_item.added beyond cap; skipping"
            );
        }
        if std::mem::replace(&mut self.unrepresentable_counted, true) {
            return;
        }
        let _observation = crate::translation_drop_metrics::ObservationScope::enter_slot(
            self.observation.as_ref(),
        );
        // TRANSLATION-DROP: lane=openai-responses class=output_item_unrepresentable test=an_item_past_the_block_cap_is_counted_and_warned
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "output_item_unrepresentable",
        );
    }

    /// Log and count, once per stream, that a refusal part past the cap was
    /// left out.
    fn report_refusal_cap(&mut self) {
        if !self.refusals.take_cap_report() {
            return;
        }
        tracing::warn!(
            cap = MAX_OUTPUT_BLOCKS,
            "openai-responses: refusal part beyond cap; skipping"
        );
        if std::mem::replace(&mut self.unrepresentable_counted, true) {
            return;
        }
        let _observation = crate::translation_drop_metrics::ObservationScope::enter_slot(
            self.observation.as_ref(),
        );
        // TRANSLATION-DROP: lane=openai-responses class=output_item_unrepresentable test=refusal_parts_past_the_cap_are_left_out_counted_and_logged_once
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "output_item_unrepresentable",
        );
    }

    /// A finalized unmodeled item for a client whose dialect has no shape
    /// for it. The loss is census-only: this reaches only a translation lane,
    /// whose tap never compares the response leg.
    fn drop_unrepresentable_item(&mut self, provider_id: &str, idx: u32, item_type: &str) {
        tracing::warn!(
            provider = provider_id,
            output_index = idx,
            item_type = %routectl_core::upstream_text_for_log(item_type),
            "openai-responses: dropping unmodeled output item the client dialect cannot carry"
        );
        if std::mem::replace(&mut self.unrepresentable_counted, true) {
            return;
        }
        let _observation = crate::translation_drop_metrics::ObservationScope::enter_slot(
            self.observation.as_ref(),
        );
        // TRANSLATION-DROP: lane=openai-responses class=output_item_unrepresentable test=a_non_responses_client_loses_the_streamed_item_and_counts_it_once
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "output_item_unrepresentable",
        );
    }

    /// Log `event` at its first occurrence in this reply; `false` later.
    fn warn_once(&mut self, provider_id: &str, event: &'static str, event_type: &str) -> bool {
        let is_first = self.warned.insert(event);
        if is_first {
            tracing::warn!(
                event,
                provider = provider_id,
                model = %routectl_core::sanitize_for_log(&self.requested_model),
                event_type = %routectl_core::upstream_text_for_log(event_type),
                "openai-responses: stream event does not fit the items the stream opened"
            );
        }
        is_first
    }

    /// Record a text delta that names no open message item. Text of an item
    /// this parser does not model, or left out at the cap, is part of what
    /// was recorded for that item.
    fn report_unplaced_text(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
        delta: &str,
    ) {
        let block = event.output_index.and_then(|idx| self.blocks.get(&idx));
        let is_placed_or_recorded = matches!(
            block,
            Some(BlockState::Text { .. } | BlockState::Passthrough { .. })
        );
        if delta.is_empty()
            || is_placed_or_recorded
            || self.cap_warned
            || !self.warn_once(provider_id, UNPLACED_TEXT, &event.kind)
        {
            return;
        }
        let _observation = crate::translation_drop_metrics::ObservationScope::enter_slot(
            self.observation.as_ref(),
        );
        // TRANSLATION-DROP: lane=openai-responses class=text_delta_without_open_item test=each_odd_event_is_recorded_once_however_often_it_occurs
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "text_delta_without_open_item",
        );
    }

    /// Record the calls and texts only the terminal `body` holds, unless the
    /// done events already showed one.
    fn report_late_body(&mut self, provider_id: &str, terminal: &str, body: &Value) {
        self.report_late_finished(provider_id);
        let output = body.get("output").and_then(Value::as_array);
        let (calls, messages): (Vec<&Value>, _) = output
            .into_iter()
            .flatten()
            .filter(|item| item_type_of(item) == "function_call" || holds_text(item))
            .partition(|item| item_type_of(item) == "function_call");
        let (calls, messages) = (distinct_items(&calls), distinct_items(&messages));
        self.report_late_items(provider_id, terminal, calls, messages);
    }

    /// Record the calls and texts only a done event holds. Not at that event:
    /// the item may still open after it.
    fn report_late_finished(&mut self, provider_id: &str) {
        let (calls, messages) = (self.calls.finished, self.messages.finished);
        self.report_late_items(provider_id, "response.output_item.done", calls, messages);
    }

    /// Record late content when `event_type` shows more `calls`, or more
    /// `messages` with text, than the stream opened. The ids and indexes of a
    /// streamed item may differ in a closing event, so only their number
    /// proves one. Text beside an unplaced delta is not told apart from that
    /// delta's.
    fn report_late_items(
        &mut self,
        provider_id: &str,
        event_type: &str,
        calls: usize,
        messages: usize,
    ) {
        let reads_text = !self.warned.contains(UNPLACED_TEXT);
        let is_late = calls > self.calls.opened || (reads_text && messages > self.messages.opened);
        if self.opened_untyped || !is_late {
            return;
        }
        if !self.warn_once(provider_id, "late_content_never_opened", event_type) {
            return;
        }
        let _observation = crate::translation_drop_metrics::ObservationScope::enter_slot(
            self.observation.as_ref(),
        );
        // TRANSLATION-DROP: lane=openai-responses class=late_content_never_opened test=each_odd_event_is_recorded_once_however_often_it_occurs
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "late_content_never_opened",
        );
    }

    /// Record a done event whose `named` call is not the one open at its
    /// index. The open call still takes the event's arguments, so nothing is
    /// known to be lost.
    fn report_other_call(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
        named: Option<&str>,
    ) {
        let block = event.output_index.and_then(|idx| self.blocks.get(&idx));
        let (Some(BlockState::ToolUse { call_id, .. }), Some(named)) = (block, named) else {
            return;
        };
        if call_id.is_empty() || named.is_empty() || call_id == named {
            return;
        }
        let kind = "done_event_names_other_call";
        if self.warn_once(provider_id, kind, &event.kind)
            && let Some(slot) = self.observation.as_ref()
        {
            slot.note_odd_event(super::LANE, kind);
        }
    }

    fn handle_incomplete(
        &mut self,
        provider_id: &str,
        event: &ResponsesStreamEvent,
    ) -> Result<Vec<ChatChunk>> {
        // Same code path as `completed` -- the body carries
        // status="incomplete" and the translator does the right thing.
        self.handle_completed(provider_id, event)
    }

    fn handle_failed(&mut self, provider_id: &str, event: &ResponsesStreamEvent) -> Error {
        // Try the structured ResponseFailed envelope first. The structured
        // path lifts a codex usage-limit reset hint via
        // `upstream_error_from_failed`; this bare fallback has no
        // structured error object, so retry_after stays None.
        if let Some(body) = event.response.as_ref()
            && let Some(resp) = self.read_terminal_body(provider_id, &event.kind, body)
        {
            return upstream_error_from_failed(provider_id, &resp);
        }
        Error::upstream(
            provider_id,
            0,
            "openai-responses: response.failed".to_string(),
        )
    }

    fn handle_cancelled(&mut self, provider_id: &str, event: &ResponsesStreamEvent) -> Error {
        // Cancelled mirrors failed: surface as Err::upstream so callers
        // can distinguish cancellation from clean completion and retry.
        // Previously this delegated to handle_completed and emitted a
        // normal terminal chunk with finish_reason="error" -- that was
        // inconsistent with how complete() treats cancellation (Err),
        // and hid the event from callers who gate retries on Err.
        if let Some(body) = event.response.as_ref()
            && let Some(resp) = self.read_terminal_body(provider_id, &event.kind, body)
        {
            return upstream_error_from_failed(provider_id, &resp);
        }
        Error::upstream(
            provider_id,
            0,
            "openai-responses: response.cancelled".to_string(),
        )
    }

    // ------------------------------------------------------------------
    // Chunk constructors
    // ------------------------------------------------------------------

    fn text_chunk(&self, text: String) -> ChatChunk {
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some(text),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        }
    }

    fn reasoning_summary_chunk(
        &self,
        detail_id: &str,
        detail_index: u32,
        text: String,
    ) -> ChatChunk {
        let detail = ReasoningDetail {
            kind: ReasoningDetailKind::Summary,
            id: Some(stable_or_minted_id(detail_id)),
            format: Some(lane_format_tag(self.auth_kind).to_string()),
            index: Some(detail_index),
            payload: json!({"text": text}),
        };
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    reasoning: Some(text),
                    reasoning_details: vec![detail],
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        }
    }

    fn reasoning_text_chunk(&self, detail_id: &str, detail_index: u32, text: String) -> ChatChunk {
        let detail = ReasoningDetail {
            kind: ReasoningDetailKind::Text,
            id: Some(stable_or_minted_id(detail_id)),
            format: Some(lane_format_tag(self.auth_kind).to_string()),
            index: Some(detail_index),
            payload: json!({"text": text}),
        };
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    reasoning: Some(text),
                    reasoning_details: vec![detail],
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        }
    }

    fn reasoning_signature_chunk(
        &self,
        detail_id: &str,
        detail_index: u32,
        signature: String,
    ) -> ChatChunk {
        let detail = ReasoningDetail {
            kind: ReasoningDetailKind::Encrypted,
            id: Some(stable_or_minted_id(detail_id)),
            format: Some(lane_format_tag(self.auth_kind).to_string()),
            index: Some(detail_index),
            payload: json!({"encrypted_content": signature}),
        };
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    reasoning_details: vec![detail],
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        }
    }

    /// A chunk with an empty delta whose only payload is `meta`.
    fn carrier_chunk(&self, meta: UpstreamMeta) -> ChatChunk {
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta::default(),
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: Some(meta),
        }
    }

    fn opaque_chunk(&self, opaque_events: Vec<OpaqueSseEvent>) -> ChatChunk {
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta::default(),
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events,
            upstream_meta: None,
        }
    }

    fn tool_delta_chunk(
        &self,
        call_id: String,
        name: String,
        call_index: u32,
        partial_json: String,
    ) -> ChatChunk {
        let tool_call_delta: Value = json!({
            "index": call_index,
            "id": call_id,
            "type": "function",
            "function": {"name": name, "arguments": partial_json}
        });
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    tool_calls: Some(vec![tool_call_delta]),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// JSON type name of `v` for log context; never the value itself.
pub(super) const fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The arguments of the terminal body's `item` when it is the held call
/// `call_id`; arguments that are not a string settle as empty, as on
/// `output_item.done`.
fn body_call_arguments(item: &Value, call_id: &str) -> Option<String> {
    let is_held_call = item_type_of(item) == "function_call"
        && item.get("call_id").and_then(Value::as_str) == Some(call_id);
    is_held_call.then(|| {
        item.get("arguments")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    })
}

/// The carrier of a chunk that opens a message item or one of its text
/// parts: the item's id, and the part's identity for the
/// render to key the part's carried members by. `None` when it opens
/// neither.
fn text_part_meta(
    item_id: Option<String>,
    part: Option<(MessageItemKey, u32)>,
) -> Option<UpstreamMeta> {
    if item_id.is_none() && part.is_none() {
        return None;
    }
    let mut envelope = ResponsesEnvelope::default();
    envelope.message_item_id = item_id;
    envelope.message_part = part;
    Some(
        UpstreamMeta::from_responses_envelope(envelope)
            .with_wire_dialect(IngressDialect::Responses),
    )
}

/// The event name and drop class of a text delta that names no open message.
const UNPLACED_TEXT: &str = "text_delta_without_open_item";

/// The identity a call or message has across events: its `call_id` or `id`.
fn item_name(item: &Value) -> Option<&str> {
    let key = if item_type_of(item) == "function_call" {
        "call_id"
    } else {
        "id"
    };
    item.get(key)?.as_str().filter(|id| !id.is_empty())
}

/// How many items the identities of `items` prove them to be: those without
/// one may all be the same item, or one of the others.
fn distinct_items(items: &[&Value]) -> usize {
    let ids: HashSet<_> = items.iter().map(|item| item_name(item)).collect();
    ids.iter().flatten().count().max(ids.len().min(1))
}

/// Whether `item` is a message with non-empty `output_text`.
fn holds_text(item: &Value) -> bool {
    let parts = item.get("content").and_then(Value::as_array);
    item_type_of(item) == "message"
        && parts.into_iter().flatten().any(|part| {
            item_type_of(part) == "output_text"
                && part["text"].as_str().is_some_and(|t| !t.is_empty())
        })
}

fn item_type_of(item: &Value) -> &str {
    item.get("type").and_then(Value::as_str).unwrap_or("")
}

/// Whether `candidate` is an item of the same type as `held`, so a done event
/// or completed body copy can replace the held item.added payload.
fn same_item_type(candidate: &Value, held: &Value) -> bool {
    candidate.is_object() && item_type_of(candidate) == item_type_of(held)
}

/// Return the upstream-stable id when non-empty, otherwise mint a fresh
/// v4 UUID. Some upstreams omit the item id on early `item.added`
/// frames; minting avoids `id == ""` on the canonical ReasoningDetail
/// (which downstream consumers treat as "no id").
fn stable_or_minted_id(item_id: &str) -> String {
    if item_id.is_empty() {
        Uuid::new_v4().to_string()
    } else {
        item_id.to_string()
    }
}

/// Terminal predicate for the Responses wire: every turn closes with exactly
/// one of these. `incomplete` is success-with-cutoff; `failed` and
/// `cancelled` are explicit upstream failures -- all four end the stream.
pub fn is_terminal_event(kind: &str) -> bool {
    matches!(
        kind,
        "response.completed" | "response.incomplete" | "response.failed" | "response.cancelled"
    )
}

/// The first bare `error` event of a stream that carries a code, kept until
/// the stream ends. Only a stream with no terminal event ends in it: a
/// terminal event before or after it decides the ending alone.
#[derive(Debug, Default)]
pub struct HeldErrorEvent {
    error: Option<Value>,
    terminated: bool,
}

impl HeldErrorEvent {
    /// Record one event of type `kind` with payload `data`. Returns whether
    /// it is the error event now held.
    pub fn observe(&mut self, kind: &str, data: &str) -> bool {
        if is_terminal_event(kind) {
            self.terminated = true;
            self.error = None;
        }
        if kind != "error" || self.terminated || self.error.is_some() {
            return false;
        }
        self.error = serde_json::from_str(data)
            .ok()
            .and_then(|event| coded_error(&event));
        self.error.is_some()
    }

    /// Whether the provider's own error decides how a broken stream ends.
    pub const fn is_held(&self) -> bool {
        self.error.is_some()
    }

    /// The error a stream that closed ends in, if one is held: the one
    /// `response.failed` with the same error object gives.
    pub fn take(&mut self, provider_id: &str) -> Option<Error> {
        let error = self.error.take()?;
        Some(upstream_error_from_object(provider_id, Some(&error)))
    }

    /// The error a stream that broke with `broken` ends in: the held one,
    /// with `broken` logged, else `broken`.
    pub fn take_or(&mut self, provider_id: &str, broken: Error) -> Error {
        let Some(held) = self.take(provider_id) else {
            return broken;
        };
        tracing::warn!(
            provider = provider_id,
            error = ?broken,
            "openai-responses: stream broke off after an error event"
        );
        held
    }
}

/// The error object of an `error` event that carries a non-empty string
/// code, either nested under `error` or as the event's own `code` and
/// `message`.
fn coded_error(event: &Value) -> Option<Value> {
    let has_code = |v: &Value| {
        v.get("code")
            .and_then(Value::as_str)
            .is_some_and(|code| !code.is_empty())
    };
    if let Some(nested) = event.get("error").filter(|e| has_code(e)) {
        return Some(nested.clone());
    }
    // The event's own `type` names the event, not the error.
    has_code(event).then(|| json!({"code": event["code"], "message": event["message"]}))
}

/// Parse one raw `data:` SSE payload into a typed event. A parse error
/// returns `Err(Error::Streaming)` so the stream terminates -- a
/// malformed event on the Responses surface is not a recoverable
/// condition (codex itself returns a Stream error in this case at
/// `codex-rs/codex-api/src/sse/responses.rs:473-479`).
pub fn parse_data_line(provider_id: &str, data: &str) -> Result<ResponsesStreamEvent> {
    let mut event: ResponsesStreamEvent = serde_json::from_str(data).map_err(|e| {
        Error::stream_rejected(
            format!("openai-responses provider `{provider_id}`: bad SSE json: {e}"),
            ReplyDefect::in_json::<ResponsesStreamEvent>(data.as_bytes(), &e),
        )
    })?;
    event.raw = Some(data.into());
    Ok(event)
}

/// The type prefix of the stream events that carry a refusal part
/// (`response.refusal.delta`, `response.refusal.done`).
const REFUSAL_EVENT_PREFIX: &str = "response.refusal.";

/// `meta` with the refusal mark merged in when `refused`.
fn mark_refused(meta: Option<UpstreamMeta>, refused: bool) -> Option<UpstreamMeta> {
    if !refused {
        return meta;
    }
    Some(meta.map_or_else(UpstreamMeta::refusal, |meta| {
        meta.merge(UpstreamMeta::refusal())
    }))
}

/// Whether a terminal body's output holds a message with a refusal part.
fn has_refusal_part(output: &[super::response_types::ResponseOutputItem]) -> bool {
    output.iter().any(|item| {
        matches!(
            item,
            super::response_types::ResponseOutputItem::Message { content, .. }
                if content.iter().any(|part| matches!(
                    part,
                    super::response_types::ResponsesOutputContent::Refusal { .. }
                ))
        )
    })
}

#[path = "sse_carriage.rs"]
mod carriage;

pub use carriage::{EVENT_IDENTITY_MEMBERS, MANAGED_EVENT_MEMBERS};

#[cfg(test)]
#[path = "sse_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sse_carriage_tests.rs"]
mod carriage_tests;

#[cfg(test)]
#[path = "sse_tool_args_tests.rs"]
mod tool_args_tests;

#[cfg(test)]
#[path = "sse_call_order_tests.rs"]
mod call_order_tests;

#[cfg(test)]
#[path = "sse_passthrough_tests.rs"]
mod passthrough_tests;

#[cfg(test)]
#[path = "sse_reasoning_part_tests.rs"]
mod reasoning_part_tests;

#[cfg(test)]
#[path = "sse_refusal_tests.rs"]
mod refusal_tests;

#[cfg(test)]
#[path = "sse_odd_stream_tests.rs"]
mod odd_stream_tests;
