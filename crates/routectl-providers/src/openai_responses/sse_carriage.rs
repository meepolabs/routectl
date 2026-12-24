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
//! or only in the terminal body, and each part's text is emitted once.

use serde_json::{Map, Value};

use routectl_core::wire_check::{IngressDialect, captures_stream_unknowns};
use routectl_core::{ChatChunk, MessageItemKey, MessageItemKeys, OpaqueSseEvent, UpstreamMeta};

use super::{BlockState, ResponsesStreamState, item_type_of, text_part_meta};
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

/// One refusal part of a message item: the text emitted for it so far, and
/// whether an event carrying its whole text settled it.
#[derive(Debug, Default)]
pub(super) struct RefusalPart {
    sent: String,
    settled: bool,
}

/// The message items of a stream and the refusal parts emitted for them.
/// Outlives the item blocks: the terminal body may be the only place a
/// finished item's refusal appears.
#[derive(Debug, Default)]
pub(super) struct Refusals {
    /// The id and key of each message item, in the order they opened.
    messages: Vec<(String, MessageItemKey)>,
    parts: std::collections::BTreeMap<(MessageItemKey, u32), RefusalPart>,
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
    pub(super) fn note_message(&mut self, item_id: &str, key: &MessageItemKey) {
        if self.carries_unmodeled() {
            self.refusals
                .messages
                .push((item_id.to_owned(), key.clone()));
        }
    }

    /// The id and key of the open message item `event` names.
    fn message_of(&self, event: &ResponsesStreamEvent) -> Option<(String, MessageItemKey)> {
        let block = event.output_index.and_then(|idx| self.blocks.get(&idx));
        match block {
            Some(BlockState::Text { item_id, key }) => Some((item_id.clone(), key.clone())),
            _ => {
                tracing::debug!(
                    output_index = event.output_index,
                    "openai-responses: refusal event for no open message item; ignoring"
                );
                None
            }
        }
    }

    pub(super) fn handle_refusal_delta(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let (Some(delta), Some(message)) = (event.delta.as_deref(), self.message_of(event)) else {
            return Vec::new();
        };
        if delta.is_empty() {
            return Vec::new();
        }
        let index = event.content_index.unwrap_or(0);
        let part = self
            .refusals
            .parts
            .entry((message.1.clone(), index))
            .or_default();
        if part.settled {
            return Vec::new();
        }
        part.sent.push_str(delta);
        vec![self.refusal_chunk(message, index, delta.to_owned())]
    }

    pub(super) fn handle_refusal_done(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let whole = event.refusal.as_ref().and_then(Value::as_str);
        let (Some(whole), Some(message)) = (whole, self.message_of(event)) else {
            return Vec::new();
        };
        let index = event.content_index.unwrap_or(0);
        self.settle_refusal(message, index, whole)
            .into_iter()
            .collect()
    }

    /// Settle the refusal parts of the finished message item `event` holds.
    pub(super) fn settle_item_refusals(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        if !self.carries_unmodeled() {
            return Vec::new();
        }
        let parts = refusal_parts(event.item.as_ref().and_then(|item| item.get("content")));
        if parts.is_empty() {
            return Vec::new();
        }
        let Some(message) = self.message_of(event) else {
            return Vec::new();
        };
        parts
            .into_iter()
            .filter_map(|(index, whole)| self.settle_refusal(message.clone(), index, &whole))
            .collect()
    }

    /// Settle the refusal parts of the terminal `body`. A body message is
    /// the opened item with its key, else the one opened at its place among
    /// the messages: an upstream may omit an id or send another one here.
    pub(super) fn settle_body_refusals(&mut self, body: &Value) -> Vec<ChatChunk> {
        if !self.carries_unmodeled() {
            return Vec::new();
        }
        let mut body_keys = MessageItemKeys::default();
        let messages = body.get("output").and_then(Value::as_array);
        let mut chunks = Vec::new();
        for (place, item) in messages
            .into_iter()
            .flatten()
            .filter(|item| item_type_of(item) == "message")
            .enumerate()
        {
            let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
            let key = body_keys.next(id);
            let parts = refusal_parts(item.get("content"));
            if parts.is_empty() {
                continue;
            }
            let opened = &self.refusals.messages;
            let message = opened
                .iter()
                .find(|(_, opened)| *opened == key)
                .or_else(|| opened.get(place))
                .cloned()
                .unwrap_or_else(|| (id.to_owned(), self.message_keys.next(id)));
            for (index, whole) in parts {
                chunks.extend(self.settle_refusal(message.clone(), index, &whole));
            }
        }
        chunks
    }

    /// Emit what of the part's `whole` text was not emitted yet. Text that
    /// disagrees with what was already emitted is left out: the client has
    /// read the deltas, so sending it would repeat the refusal.
    fn settle_refusal(
        &mut self,
        message: (String, MessageItemKey),
        index: u32,
        whole: &str,
    ) -> Option<ChatChunk> {
        if whole.is_empty() {
            return None;
        }
        let part = self
            .refusals
            .parts
            .entry((message.1.clone(), index))
            .or_default();
        if std::mem::replace(&mut part.settled, true) {
            return None;
        }
        let rest = whole
            .strip_prefix(part.sent.as_str())
            .filter(|rest| !rest.is_empty())?
            .to_owned();
        part.sent.push_str(&rest);
        Some(self.refusal_chunk(message, index, rest))
    }

    /// A chunk adding `delta` to the refusal part at `index` of its item.
    /// The next text chunk names its own part again.
    fn refusal_chunk(
        &mut self,
        (item_id, key): (String, MessageItemKey),
        index: u32,
        delta: String,
    ) -> ChatChunk {
        self.last_text_part = None;
        let item_id = (!item_id.is_empty()).then_some(item_id);
        let mut chunk =
            self.carrier_chunk(text_part_meta(item_id, Some((key, index))).unwrap_or_default());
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
