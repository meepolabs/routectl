//! Event-by-event carriage of what the canonical chunk cannot hold, for a
//! client that speaks the Responses dialect: a stream event of a type the
//! parser does not model, and the unmodeled members of an event it does.
//!
//! Each rides on the first chunk the event produced, or on a carrier chunk
//! of its own when it produced none, never on a later event's chunk, so the
//! ingress re-emits it in upstream order. The ingress re-stamps the members
//! it manages (`sequence_number`, `output_index`, `item_id`).
//!
//! Every `output_item.added` is carried, members or not, with the identity
//! of its item under `item`: the ingress opens its own items lazily under
//! its own indexes, and this is how it ties an upstream `output_index` to
//! the item it synthesized for it.
//!
//! Refusal text is carried here too, as `OpaqueSseEvent::RefusalDelta`: an
//! upstream may send it as deltas, on `refusal.done`, on the finished item
//! or only in the terminal body, and each part's text is emitted once. Text
//! that names no open message item goes to one item of its own, with no id. A
//! later copy is left out only when it equals that text: text that may be new
//! is emitted, even if the client then reads some of it twice.

use serde_json::{Map, Value};

use routectl_core::wire_check::{IngressDialect, captures_stream_unknowns};
use routectl_core::{ChatChunk, MessageItemKey, OpaqueSseEvent, UpstreamMeta};

use super::{BlockState, MAX_OUTPUT_BLOCKS, ResponsesStreamState, item_type_of, text_part_meta};
use crate::openai_responses::response_types::ResponsesStreamEvent;

/// The stream event types whose content the canonical chunk carries, or
/// the Responses render rebuilds from it (the parser's own events, and the
/// part and done events the render synthesizes for every item), each with
/// the members of that event type the render writes itself or whose
/// content reaches it through the canonical chunk. Only an event's other
/// members are carried; an event of a type not listed is carried whole.
/// The members of one event type are never stripped from another: a name
/// the render owns on one event is an upstream member on any other.
pub const MANAGED_EVENT_MEMBERS: &[(&str, &[&str])] = &[
    ("response.created", &["response"]),
    ("response.in_progress", &["response"]),
    ("response.output_item.added", &["item"]),
    ("response.output_item.done", &["item"]),
    ("response.content_part.added", &["content_index", "part"]),
    ("response.content_part.done", &["content_index", "part"]),
    ("response.output_text.delta", &["content_index", "delta"]),
    ("response.output_text.done", &["content_index", "text"]),
    ("response.refusal.delta", &["content_index", "delta"]),
    ("response.refusal.done", &["content_index", "refusal"]),
    (
        "response.reasoning_summary_part.added",
        &["summary_index", "part"],
    ),
    (
        "response.reasoning_summary_part.done",
        &["summary_index", "part"],
    ),
    (
        "response.reasoning_summary_text.delta",
        &["summary_index", "delta"],
    ),
    (
        "response.reasoning_summary_text.done",
        &["summary_index", "text"],
    ),
    ("response.reasoning_text.delta", &["content_index", "delta"]),
    ("response.reasoning_text.done", &["content_index", "text"]),
    ("response.function_call_arguments.delta", &["delta"]),
    ("response.function_call_arguments.done", &["arguments"]),
    ("response.custom_tool_call_input.delta", &["delta"]),
    ("response.custom_tool_call_input.done", &[]),
    ("response.completed", &["response"]),
    ("response.incomplete", &["response"]),
    ("response.failed", &["response"]),
    ("response.cancelled", &["response"]),
];

/// Members the Responses ingress manages on every event it emits: the
/// event's `type` and `sequence_number`, and the identity of the item it
/// belongs to, which the ingress re-stamps to its own item.
pub const EVENT_IDENTITY_MEMBERS: &[&str] = &["type", "sequence_number", "output_index", "item_id"];

/// Event types never carried: the stream's error and terminal handling
/// stays the parser's.
const NEVER_CARRIED: &[&str] = &["error"];

/// The members of a known `event_type` event the ingress manages beside its
/// identity; `None` for an event type no entry names.
fn managed_event_members(event_type: &str) -> Option<&'static [&'static str]> {
    MANAGED_EVENT_MEMBERS
        .iter()
        .find(|(known, _)| *known == event_type)
        .map(|(_, members)| *members)
}

const OUTPUT_ITEM_ADDED: &str = "response.output_item.added";

/// The key under which a carried `output_item.added` names its item.
pub(super) const ITEM_IDENTITY_KEY: &str = "item";

/// Whether the parser or the Responses render models events of
/// `event_type`.
pub(super) fn is_known_event_type(event_type: &str) -> bool {
    managed_event_members(event_type).is_some()
}

/// Whether an event of `event_type` rides whole to a Responses client.
pub(super) fn is_carried_whole(event_type: &str) -> bool {
    !is_known_event_type(event_type) && !NEVER_CARRIED.contains(&event_type)
}

/// The key of the one item for refusal text that names no open message item.
/// Past every ordinal handed to an item the upstream opened.
const UNOPENED: MessageItemKey = MessageItemKey::Ordinal(u32::MAX);

const fn unopened_item() -> (String, MessageItemKey) {
    (String::new(), UNOPENED)
}

/// One refusal part of a message item: the text emitted for it so far, and
/// whether an event carrying its whole text settled it.
#[derive(Debug, Default)]
pub(super) struct RefusalPart {
    sent: String,
    settled: bool,
}

/// The `output_index` and `content_index` of refusal text that names no open
/// message item, as its event sent them.
type Source = (Option<u32>, Option<u32>);

/// The part of [`UNOPENED`] one [`Source`] streams into.
#[derive(Debug)]
struct UnopenedPart {
    index: u32,
    /// Set once a message item's whole copy repeated it.
    matched: bool,
}

/// The message items of a stream and the refusal parts emitted for them.
/// Outlives the item blocks: the terminal body may be the only place a
/// finished item's refusal appears.
#[derive(Debug, Default)]
pub(super) struct Refusals {
    /// The `output_index`, and the id and key, of each message item, in the
    /// order they opened.
    messages: Vec<(u32, (String, MessageItemKey))>,
    unopened: std::collections::BTreeMap<Source, UnopenedPart>,
    parts: std::collections::BTreeMap<(MessageItemKey, u32), RefusalPart>,
    /// Parts created to emit text, at most [`MAX_OUTPUT_BLOCKS`].
    emitting: usize,
    /// Set once a part past the cap was left out.
    past_cap: bool,
    /// Set once that was logged and counted.
    cap_reported: bool,
}

impl Refusals {
    /// Whether a part past the cap was left out and not reported yet.
    pub(super) const fn take_cap_report(&mut self) -> bool {
        self.past_cap && !std::mem::replace(&mut self.cap_reported, true)
    }

    /// The part at `index` of the item keyed `key`; `None` for a new part
    /// past the cap.
    fn part(&mut self, key: &MessageItemKey, index: u32) -> Option<&mut RefusalPart> {
        let at = (key.clone(), index);
        if !self.parts.contains_key(&at) {
            if self.emitting >= MAX_OUTPUT_BLOCKS {
                self.past_cap = true;
                return None;
            }
            self.emitting += 1;
        }
        Some(self.parts.entry(at).or_default())
    }

    /// The part of [`UNOPENED`] that `source` streams into.
    fn unopened_part(&mut self, source: Source) -> Option<u32> {
        if let Some(part) = self.unopened.get(&source) {
            return Some(part.index);
        }
        let index = u32::try_from(self.unopened.len()).ok()?;
        self.part(&UNOPENED, index)?;
        let matched = false;
        self.unopened
            .insert(source, UnopenedPart { index, matched });
        Some(index)
    }

    /// The unmatched part of [`UNOPENED`] whose text is `whole`, among those
    /// whose source `may_repeat`. Not looked for once the cap tripped: no
    /// later part is emitted, so an oversized body costs no comparisons.
    fn repeated(
        &mut self,
        whole: &str,
        may_repeat: impl Fn(&Source) -> bool,
    ) -> Option<&mut UnopenedPart> {
        if self.past_cap {
            return None;
        }
        let parts = &self.parts;
        self.unopened
            .iter_mut()
            .filter(|(source, part)| !part.matched && may_repeat(source))
            .map(|(_, part)| part)
            .find(|part| {
                parts
                    .get(&(UNOPENED, part.index))
                    .is_some_and(|sent| sent.sent == whole)
            })
    }

    /// What of the part's `whole` text was not emitted yet, now counted as
    /// emitted. Text that disagrees with what its own part already emitted is
    /// left out: the client has read the deltas, so sending it would repeat
    /// the refusal.
    fn settle(&mut self, key: &MessageItemKey, index: u32, whole: &str) -> Option<String> {
        let at = (key.clone(), index);
        let own = self.parts.get(&at);
        if own.is_some_and(|part| part.settled) {
            return None;
        }
        if own.is_none()
            && *key != UNOPENED
            && let Some(repeated) = self.repeated(whole, |_| true)
        {
            repeated.matched = true;
            self.parts.entry(at).or_default().settled = true;
            return None;
        }
        let part = self.part(key, index)?;
        part.settled = true;
        let rest = whole.strip_prefix(part.sent.as_str())?.to_owned();
        part.sent.push_str(&rest);
        (!rest.is_empty()).then_some(rest)
    }
}

/// The refusal parts of a message item's `content`: position and text.
fn refusal_parts(content: Option<&Value>) -> Vec<(u32, String)> {
    content
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, part)| part.get("type").and_then(Value::as_str) == Some("refusal"))
        .filter_map(|(index, part)| {
            let text = part.get("refusal").and_then(Value::as_str)?;
            Some((u32::try_from(index).ok()?, text.to_owned()))
        })
        .collect()
}

/// The members of `item` that identify it to the ingress: its `type`, and
/// its `id` and `call_id` when it has them.
fn item_identity(item: &Value) -> Value {
    let identity: Map<String, Value> = ["type", "id", "call_id"]
        .into_iter()
        .filter_map(|key| {
            item.get(key)
                .filter(|value| value.is_string())
                .map(|value| (key.to_owned(), value.clone()))
        })
        .collect();
    Value::Object(identity)
}

impl ResponsesStreamState {
    /// What `event` carries beyond the canonical chunk, for a client of
    /// this dialect; nothing for any other client.
    pub(super) fn event_carriage(
        &self,
        kind: &str,
        event: &ResponsesStreamEvent,
    ) -> Option<OpaqueSseEvent> {
        if !self.carries_unmodeled() || NEVER_CARRIED.contains(&kind) {
            return None;
        }
        let Ok(Value::Object(mut members)) = serde_json::from_str::<Value>(event.raw.as_deref()?)
        else {
            return None;
        };
        let Some(managed) = managed_event_members(kind) else {
            return Some(OpaqueSseEvent::UnknownEvent {
                event_type: kind.to_owned(),
                event: Value::Object(members),
            });
        };
        members.retain(|key, _| {
            !EVENT_IDENTITY_MEMBERS.contains(&key.as_str()) && !managed.contains(&key.as_str())
        });
        if kind == OUTPUT_ITEM_ADDED
            && let Some(item) = event.item.as_ref()
        {
            members.insert(ITEM_IDENTITY_KEY.to_owned(), item_identity(item));
        }
        (!members.is_empty()).then(|| OpaqueSseEvent::KnownEventExtras {
            event_type: kind.to_owned(),
            upstream_index: event.output_index,
            members,
        })
    }

    /// `chunks` with `carried` on the first of them, or on a carrier chunk
    /// of its own when the event produced none. The chunk is stamped as
    /// parsed from a Responses body, so only a Responses render emits it.
    pub(super) fn attach_carriage(
        &self,
        mut chunks: Vec<ChatChunk>,
        carried: Option<OpaqueSseEvent>,
    ) -> Vec<ChatChunk> {
        let Some(carried) = carried else {
            return chunks;
        };
        let stamp = UpstreamMeta::default().with_wire_dialect(IngressDialect::Responses);
        if chunks.is_empty() {
            chunks.push(self.carrier_chunk(stamp));
        } else if let Some(first) = chunks.first_mut() {
            first.upstream_meta = Some(match first.upstream_meta.take() {
                Some(meta) => meta.merge(stamp),
                None => stamp,
            });
        }
        if let Some(first) = chunks.first_mut() {
            first.opaque_events.insert(0, carried);
        }
        chunks
    }

    /// Remember a message item this stream opened.
    pub(super) fn note_message(&mut self, output_index: u32, item_id: &str, key: &MessageItemKey) {
        if self.carries_unmodeled() {
            self.refusals
                .messages
                .push((output_index, (item_id.to_owned(), key.clone())));
        }
    }

    /// The id and key of the message item `event` names: the open one at its
    /// index, else the last closed one there unless another item is open.
    fn message_of(&self, event: &ResponsesStreamEvent) -> Option<(String, MessageItemKey)> {
        let index = event.output_index?;
        match self.blocks.get(&index) {
            Some(BlockState::Text { item_id, key }) => Some((item_id.clone(), key.clone())),
            Some(_) => None,
            None => {
                let mut latest = self.refusals.messages.iter().rev();
                let (_, item) = latest.find(|(opened_at, _)| *opened_at == index)?;
                Some(item.clone())
            }
        }
    }

    pub(super) fn handle_refusal_delta(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let Some(delta) = event.delta.as_deref().filter(|delta| !delta.is_empty()) else {
            return Vec::new();
        };
        let source = (event.output_index, event.content_index);
        let (item, index) = match self.message_of(event) {
            Some(item) => (item, Some(event.content_index.unwrap_or(0))),
            None => (unopened_item(), self.refusals.unopened_part(source)),
        };
        let part = index.and_then(|index| Some((index, self.refusals.part(&item.1, index)?)));
        let Some((index, part)) = part.filter(|(_, part)| !part.settled) else {
            self.report_refusal_cap();
            return Vec::new();
        };
        part.sent.push_str(delta);
        vec![self.refusal_chunk(&item, index, delta.to_owned())]
    }

    pub(super) fn handle_refusal_done(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let mut chunks = Vec::new();
        if let Some(whole) = event.refusal.as_ref().and_then(Value::as_str) {
            self.settle_event_refusal(event, event.content_index, whole, &mut chunks);
        }
        chunks
    }

    /// Settle the refusal parts of the finished message item `event` holds.
    pub(super) fn settle_item_refusals(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let mut chunks = Vec::new();
        let Some(finished) = event.item.as_ref().filter(|_| self.carries_unmodeled()) else {
            return chunks;
        };
        if self.message_of(event).is_none() && item_type_of(finished) != "message" {
            return chunks;
        }
        for (index, whole) in refusal_parts(finished.get("content")) {
            self.settle_event_refusal(event, Some(index), &whole, &mut chunks);
        }
        chunks
    }

    /// Settle the `whole` text of the part at `content_index` of the item
    /// `event` names. When none is open there, a copy of text from another
    /// source is a repeat only if one of the two has no `output_index`; the
    /// terminal body may still repeat that text once more.
    fn settle_event_refusal(
        &mut self,
        event: &ResponsesStreamEvent,
        content_index: Option<u32>,
        whole: &str,
        chunks: &mut Vec<ChatChunk>,
    ) {
        if let Some(item) = self.message_of(event) {
            self.settle_refusal(&item, content_index.unwrap_or(0), whole, chunks);
            return;
        }
        if whole.is_empty() {
            return;
        }
        let source = (event.output_index, content_index);
        let may_repeat = |other: &Source| source.0.is_none() || other.0.is_none();
        if !self.refusals.unopened.contains_key(&source)
            && self.refusals.repeated(whole, may_repeat).is_some()
        {
            return;
        }
        match self.refusals.unopened_part(source) {
            Some(index) => self.settle_refusal(&unopened_item(), index, whole, chunks),
            None => self.report_refusal_cap(),
        }
    }

    /// Settle the refusal parts of the terminal `body`. A body message is
    /// the opened item with its id, repeated ids pairing in order, else the
    /// one opened at its place among the messages unless another body message
    /// is that one: an upstream may omit an id or send another one here.
    pub(super) fn settle_body_refusals(&mut self, body: &Value) -> Vec<ChatChunk> {
        if !self.carries_unmodeled() {
            return Vec::new();
        }
        let opened = &self.refusals.messages;
        let mut paired = std::collections::BTreeSet::new();
        let output = body.get("output").and_then(Value::as_array);
        let messages: Vec<_> = output
            .into_iter()
            .flatten()
            .filter(|item| item_type_of(item) == "message")
            .map(|item| {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                let same_id = (0..opened.len())
                    .filter(|_| !id.is_empty())
                    .find(|at| opened[*at].1.0 == id && !paired.contains(at));
                paired.extend(same_id);
                (item, id, same_id)
            })
            .collect();
        let mut chunks = Vec::new();
        for (place, (item, id, same_id)) in messages.into_iter().enumerate() {
            let parts = refusal_parts(item.get("content"));
            if parts.is_empty() {
                continue;
            }
            let message = same_id
                .or_else(|| (!paired.contains(&place)).then_some(place))
                .and_then(|at| self.refusals.messages.get(at))
                .map_or_else(
                    || (id.to_owned(), self.message_keys.next(id)),
                    |(_, item)| item.clone(),
                );
            for (index, whole) in parts {
                self.settle_refusal(&message, index, &whole, &mut chunks);
            }
        }
        chunks
    }

    /// Add to `chunks`, those of one upstream event, what of the part's
    /// `whole` text was not emitted yet. Only the first names the response.
    fn settle_refusal(
        &mut self,
        item: &(String, MessageItemKey),
        index: u32,
        whole: &str,
        chunks: &mut Vec<ChatChunk>,
    ) {
        if whole.is_empty() {
            return;
        }
        let Some(rest) = self.refusals.settle(&item.1, index, whole) else {
            self.report_refusal_cap();
            return;
        };
        let mut chunk = self.refusal_chunk(item, index, rest);
        if !chunks.is_empty() {
            chunk.id = String::new();
            chunk.model = String::new();
        }
        chunks.push(chunk);
    }

    /// A chunk adding `delta` to the refusal part at `index` of its item.
    /// The next text chunk names its own part again.
    fn refusal_chunk(
        &mut self,
        (item_id, key): &(String, MessageItemKey),
        index: u32,
        delta: String,
    ) -> ChatChunk {
        self.last_text_part = None;
        let switches_item = self.last_refusal_item.as_ref() != Some(key);
        let item_id = (switches_item && !item_id.is_empty()).then(|| item_id.clone());
        self.last_refusal_item = Some(key.clone());
        let part = Some((key.clone(), index));
        let mut chunk = self.carrier_chunk(text_part_meta(item_id, part).unwrap_or_default());
        chunk
            .opaque_events
            .push(OpaqueSseEvent::RefusalDelta { delta });
        chunk
    }

    /// Whether this stream keeps the events and members the canonical chunk
    /// has no slot for: only on a lane whose client speaks the dialect this
    /// egress sends, the one client that can receive them.
    pub(super) fn carries_unmodeled(&self) -> bool {
        captures_stream_unknowns(self.provenance, self.auth_kind.egress_kind())
    }
}
