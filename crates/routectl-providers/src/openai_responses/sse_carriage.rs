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
//! Refusal text is settled here too, into the chunk's `delta.refusal`: an
//! upstream may send it as deltas, on `refusal.done`, on the finished item
//! or only in the terminal body, and each part's text is emitted once. Text
//! that disagrees with what its part already said is emitted after it. Text
//! that names no message item, or not clearly one, goes to one item of its
//! own, with no id. A later copy is left out only when it equals text its part
//! already emitted: text that may be new is emitted, even if the client then
//! reads some of it twice. An id no message opened with does not make a copy
//! new: an upstream may change an item's id between events.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;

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

/// How many whole texts one part remembers.
pub(super) const MAX_REMEMBERED_WHOLES: usize = 8;

/// An FNV-1a digest that grows with its text. Texts are compared by it first,
/// so looking for a repeat does not reread every long text. An item id is
/// remembered as one, so its length is not paid again for each of its parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Digest(u64);

impl Default for Digest {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Digest {
    fn of(text: &str) -> Self {
        Self::default().then(text)
    }

    fn then(self, text: &str) -> Self {
        let step = |digest: u64, byte: u8| (digest ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        Self(text.bytes().fold(self.0, step))
    }
}

/// A whole text and its digest.
#[derive(Debug, Clone, Copy)]
struct Whole<'a> {
    text: &'a str,
    digest: Digest,
}

impl<'a> Whole<'a> {
    fn new(text: &'a str) -> Self {
        let digest = Digest::of(text);
        Self { text, digest }
    }
}

/// One refusal part of a message item.
#[derive(Debug, Default)]
pub(super) struct RefusalPart {
    /// The text the client has read for this part, in order, and its digest.
    sent: String,
    digest: Digest,
    /// Where in `sent` the latest text that contradicted the earlier begins,
    /// and the digest of `sent` from there.
    latest: (usize, Digest),
    /// The same for the deltas after the latest whole text.
    tail: (usize, Digest),
    /// Where in `sent` each whole text an event gave for this part is, the
    /// first [`MAX_REMEMBERED_WHOLES`] of them.
    wholes: Vec<(Range<usize>, Digest)>,
    /// The part of [`UNOPENED`] this one goes on from: text for the same place
    /// that came before the item opened.
    lead: Option<u32>,
    /// Whether the part counts towards the cap: one whose text was all read
    /// in another item does not.
    emits: bool,
}

impl RefusalPart {
    fn push(&mut self, text: &str) {
        self.sent.push_str(text);
        self.digest = self.digest.then(text);
        self.latest.1 = self.latest.1.then(text);
        self.tail.1 = self.tail.1.then(text);
    }

    /// The digest of each text [`Self::has_shown`] knows.
    fn shown(&self) -> impl Iterator<Item = Digest> {
        [self.digest, self.latest.1, self.tail.1]
            .into_iter()
            .chain(self.wholes.iter().map(|(_, digest)| *digest))
    }

    /// Whether the client has read `whole` as a whole text of this part.
    fn has_shown(&self, whole: Whole<'_>) -> bool {
        let is = |digest: Digest, shown: Range<usize>| {
            digest == whole.digest && self.sent[shown] == *whole.text
        };
        let end = self.sent.len();
        is(self.digest, 0..end)
            || is(self.latest.1, self.latest.0..end)
            || is(self.tail.1, self.tail.0..end)
            || self
                .wholes
                .iter()
                .any(|(shown, digest)| is(*digest, shown.clone()))
    }

    /// Add `whole` to the text and return what of it the client has not read:
    /// the rest when it `continues` this part's own text, the latest text or
    /// the deltas after it, else all of it.
    fn take_unread(&mut self, whole: Whole<'_>, continues: bool) -> String {
        let begun = [(0, self.digest), self.latest, self.tail];
        let extended = begun.into_iter().filter(|_| continues).find_map(|at| {
            let rest = whole.text.strip_prefix(&self.sent[at.0..])?;
            Some((at, rest))
        });
        let (latest, rest) = extended.unwrap_or(((self.sent.len(), Digest::default()), whole.text));
        self.latest = latest;
        self.push(rest);
        self.tail = (self.sent.len(), Digest::default());
        if self.wholes.len() < MAX_REMEMBERED_WHOLES {
            self.wholes.push((latest.0..self.sent.len(), whole.digest));
        }
        rest.to_owned()
    }
}

/// Where an event places its refusal text, as far as it does. Its id is no
/// part of this: an upstream may give one item a new id on each event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Source {
    output_index: Option<u32>,
    content_index: Option<u32>,
}

impl Source {
    const fn of(event: &ResponsesStreamEvent) -> Self {
        Self {
            output_index: event.output_index,
            content_index: event.content_index,
        }
    }

    /// Whether no index the two both have tells them apart.
    fn may_be(self, other: Self) -> bool {
        let agree =
            |one: Option<u32>, other: Option<u32>| one.is_none() || other.is_none() || one == other;
        agree(self.output_index, other.output_index)
            && agree(self.content_index, other.content_index)
    }
}

/// The non-empty id of the item `event` is about.
fn event_item_id(event: &ResponsesStreamEvent) -> Option<&str> {
    let held = || event.item.as_ref()?.get("id")?.as_str();
    event
        .item_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .or_else(held)
        .filter(|id| !id.is_empty())
}

/// The part of [`UNOPENED`] one [`Source`] streams into.
#[derive(Debug)]
struct UnopenedPart {
    index: u32,
    /// Set once a message item's whole copy repeated it.
    matched: bool,
}

/// The opened messages no message of a terminal body is paired with yet, by
/// the position and digest of each text they have shown. A digest is enough to
/// pair by: text that differs is shown whichever message it goes to.
#[derive(Debug, Default)]
struct Unpaired {
    by_text: BTreeMap<(u32, Digest), BTreeSet<usize>>,
    taken: BTreeSet<usize>,
}

impl Unpaired {
    /// Take the message that has shown the most of `parts`, each at its own
    /// position, if one has shown any.
    fn take_same_text(&mut self, parts: &[(u32, String)]) -> Option<usize> {
        let mut shown: BTreeMap<usize, usize> = BTreeMap::new();
        for (index, text) in parts.iter().filter(|(_, text)| !text.is_empty()) {
            let Some(holders) = self.by_text.get_mut(&(*index, Digest::of(text))) else {
                continue;
            };
            holders.retain(|at| !self.taken.contains(at));
            for at in holders.iter() {
                *shown.entry(*at).or_default() += 1;
            }
        }
        let most = shown
            .into_iter()
            .max_by_key(|(at, count)| (*count, Reverse(*at)));
        let (same, _) = most?;
        self.taken.insert(same);
        Some(same)
    }
}

/// The messages that opened under one name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    One(usize),
    Several,
}

/// The message items of a stream and the refusal parts emitted for them.
/// Outlives the item blocks: the terminal body may be the only place a
/// finished item's refusal appears.
#[derive(Debug, Default)]
pub(super) struct Refusals {
    /// The id and key of each message item, in the order they opened.
    messages: Vec<(String, MessageItemKey)>,
    /// The place in `messages` of the item an event may name by id, by
    /// `output_index` or by both.
    named: BTreeMap<(Option<Digest>, Option<u32>), Named>,
    unopened: BTreeMap<Source, UnopenedPart>,
    parts: BTreeMap<(MessageItemKey, u32), RefusalPart>,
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

    fn note_message(&mut self, output_index: u32, item_id: &str, key: &MessageItemKey) {
        let at = self.messages.len();
        self.messages.push((item_id.to_owned(), key.clone()));
        let mut names = vec![(None, Some(output_index))];
        if !item_id.is_empty() {
            let id = Some(Digest::of(item_id));
            names.extend([(id, None), (id, Some(output_index))]);
        }
        for name in names {
            self.named
                .entry(name)
                .and_modify(|named| *named = Named::Several)
                .or_insert(Named::One(at));
        }
    }

    /// The one message that opened under this name.
    fn only(&self, item_id: Option<Digest>, output_index: Option<u32>) -> Option<usize> {
        match self.named.get(&(item_id, output_index))? {
            Named::One(at) => Some(*at),
            Named::Several => None,
        }
    }

    fn has_opened(&self, item_id: Digest) -> bool {
        self.named.contains_key(&(Some(item_id), None))
    }

    /// The part at `index` of the item keyed `key`, to emit text for; `None`
    /// for one past the cap.
    fn part(&mut self, key: &MessageItemKey, index: u32) -> Option<&mut RefusalPart> {
        let at = (key.clone(), index);
        if !self.parts.get(&at).is_some_and(|part| part.emits) {
            if self.emitting >= MAX_OUTPUT_BLOCKS {
                self.past_cap = true;
                return None;
            }
            self.emitting += 1;
        }
        let part = self.parts.entry(at).or_default();
        part.emits = true;
        Some(part)
    }

    /// The index of the part of [`UNOPENED`] that `source` streams into, when
    /// it has one.
    fn begun(&self, source: Source) -> Option<u32> {
        Some(self.unopened.get(&source)?.index)
    }

    /// The part of [`UNOPENED`] that `source` streams into, a new one if it
    /// has none.
    fn unopened_part(&mut self, source: Source) -> Option<u32> {
        if let Some(index) = self.begun(source) {
            return Some(index);
        }
        let index = u32::try_from(self.unopened.len()).ok()?;
        self.part(&UNOPENED, index)?;
        let matched = false;
        self.unopened
            .insert(source, UnopenedPart { index, matched });
        Some(index)
    }

    /// The unmatched part of [`UNOPENED`] that has shown `whole`, among those
    /// whose source `may_repeat`. Not looked for once the cap tripped: no
    /// later part is emitted, so an oversized body costs no comparisons.
    fn repeated(
        &mut self,
        whole: Whole<'_>,
        may_repeat: impl Fn(Source) -> bool,
    ) -> Option<&mut UnopenedPart> {
        if self.past_cap {
            return None;
        }
        let parts = &self.parts;
        self.unopened
            .iter_mut()
            .filter(|(source, part)| !part.matched && may_repeat(**source))
            .map(|(_, part)| part)
            .find(|part| {
                parts
                    .get(&(UNOPENED, part.index))
                    .is_some_and(|sent| sent.has_shown(whole))
            })
    }

    /// Whether the client has read `whole` as the text of the part `at`, on
    /// its own or after the text it goes on from.
    fn has_shown(&self, at: &(MessageItemKey, u32), whole: Whole<'_>) -> bool {
        let Some(own) = self.parts.get(at) else {
            return false;
        };
        let lead = own.lead.and_then(|lead| self.parts.get(&(UNOPENED, lead)));
        own.has_shown(whole)
            || lead.is_some_and(|lead| {
                whole.text.strip_prefix(lead.sent.as_str()) == Some(own.sent.as_str())
            })
    }

    /// What each message with refusal text has shown, for those that no
    /// message of a terminal body is `paired` with.
    fn unpaired(&self, paired: &[Option<usize>]) -> Unpaired {
        let paired: BTreeSet<_> = paired.iter().flatten().collect();
        let places: BTreeMap<_, _> = (0..self.messages.len())
            .filter(|at| !paired.contains(at))
            .map(|at| (&self.messages[at].1, at))
            .collect();
        let mut unpaired = Unpaired::default();
        for ((key, index), part) in &self.parts {
            let Some(at) = places.get(key) else {
                continue;
            };
            let after_lead = part
                .lead
                .and_then(|lead| self.parts.get(&(UNOPENED, lead)))
                .map(|lead| lead.digest.then(&part.sent));
            for text in part.shown().chain(after_lead) {
                let holders = unpaired.by_text.entry((*index, text)).or_default();
                holders.insert(*at);
            }
        }
        unpaired
    }

    /// What of the part's non-empty `whole` text the client has not read, now
    /// counted as read. `None` when it repeats text the part has shown, or is
    /// past the cap.
    fn settle(&mut self, key: &MessageItemKey, index: u32, whole: &str) -> Option<String> {
        let at = (key.clone(), index);
        let whole = Whole::new(whole);
        if self.has_shown(&at, whole) {
            return None;
        }
        if *key != UNOPENED
            && !self.parts.contains_key(&at)
            && let Some(repeated) = self.repeated(whole, |_| true)
        {
            repeated.matched = true;
            self.parts.entry(at).or_default().take_unread(whole, false);
            return None;
        }
        let continues = self.parts.get(&at).is_some_and(|part| part.emits);
        Some(self.part(key, index)?.take_unread(whole, continues))
    }
}

/// The place in `opened` of the message each of a terminal body's `ids` is;
/// `None` for one that is not clearly any.
///
/// Messages sharing an id pair in order, unless the body has fewer of them. A
/// message with no id is the one opened at its place when the body has as many
/// messages as opened and each with a known id is in its own place; so is one
/// with an unknown id, when the body has no known id at all or the one opened
/// there had none.
fn pair_messages(opened: &[(String, MessageItemKey)], ids: &[&str]) -> Vec<Option<usize>> {
    let mut by_id: BTreeMap<&str, VecDeque<usize>> = BTreeMap::new();
    for (at, (id, _)) in opened.iter().enumerate() {
        if !id.is_empty() {
            by_id.entry(id.as_str()).or_default().push_back(at);
        }
    }
    let mut in_body: BTreeMap<&str, usize> = BTreeMap::new();
    for id in ids {
        *in_body.entry(*id).or_default() += 1;
    }
    let uses_known_ids = ids.iter().any(|id| by_id.contains_key(id));
    by_id.retain(|id, places| in_body.get(id).is_some_and(|count| *count >= places.len()));
    let paired: Vec<_> = ids
        .iter()
        .map(|id| by_id.get_mut(id)?.pop_front())
        .collect();
    let in_place = opened.len() == ids.len()
        && paired
            .iter()
            .enumerate()
            .all(|(place, at)| at.is_none_or(|at| at == place));
    paired
        .into_iter()
        .zip(ids)
        .enumerate()
        .map(|(place, (at, id))| {
            let by_place =
                in_place && (id.is_empty() || !uses_known_ids || opened[place].0.is_empty());
            at.or_else(|| by_place.then_some(place))
        })
        .collect()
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
            self.refusals.note_message(output_index, item_id, key);
        }
    }

    /// The id and key of the message item `event` names; `None` when it names
    /// none, or not clearly one. Its id and its index must agree, but an id no
    /// message opened with does not count against the one at its index.
    fn message_of(&self, event: &ResponsesStreamEvent) -> Option<(String, MessageItemKey)> {
        let id = event_item_id(event).map(Digest::of);
        let index = event.output_index;
        let block = index.and_then(|index| self.blocks.get(&index));
        let open = match block {
            Some(BlockState::Text { item_id, key }) => Some((item_id, key)),
            _ => None,
        };
        let known = id.filter(|id| self.refusals.has_opened(*id));
        if let Some((item_id, key)) = open
            && known.is_none_or(|id| id == Digest::of(item_id))
        {
            return Some((item_id.clone(), key.clone()));
        }
        let names_it = known.is_some() || block.is_none();
        let at = names_it.then(|| self.refusals.only(known, index))??;
        self.refusals.messages.get(at).cloned()
    }

    pub(super) fn handle_refusal_delta(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let Some(delta) = event.delta.as_deref().filter(|delta| !delta.is_empty()) else {
            return Vec::new();
        };
        let source = Source::of(event);
        let mut lead = None;
        let (item, index) = match self.message_of(event) {
            Some(item) => {
                let index = event.content_index.unwrap_or(0);
                if !self.refusals.parts.contains_key(&(item.1.clone(), index)) {
                    lead = self.refusals.begun(source);
                }
                (item, Some(index))
            }
            None => (unopened_item(), self.refusals.unopened_part(source)),
        };
        let part = index.and_then(|index| Some((index, self.refusals.part(&item.1, index)?)));
        let Some((index, part)) = part else {
            self.report_refusal_cap();
            return Vec::new();
        };
        part.lead = part.lead.or(lead);
        part.push(delta);
        vec![self.refusal_chunk(&item, index, delta.to_owned())]
    }

    pub(super) fn handle_refusal_done(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let mut chunks = Vec::new();
        if let Some(whole) = event.refusal.as_ref().and_then(Value::as_str) {
            let named = self.message_of(event);
            self.settle_event_refusal(named.as_ref(), Source::of(event), whole, &mut chunks);
        }
        chunks
    }

    /// Settle the refusal parts of the finished message item `event` holds.
    pub(super) fn settle_item_refusals(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let mut chunks = Vec::new();
        let Some(finished) = event.item.as_ref().filter(|_| self.carries_unmodeled()) else {
            return chunks;
        };
        let named = self.message_of(event);
        if named.is_none() && item_type_of(finished) != "message" {
            return chunks;
        }
        let source = Source::of(event);
        for (index, whole) in refusal_parts(finished.get("content")) {
            let source = Source {
                content_index: Some(index),
                ..source
            };
            self.settle_event_refusal(named.as_ref(), source, &whole, &mut chunks);
        }
        chunks
    }

    /// Settle the `whole` text of the part an event names by `source`, one of
    /// the item `named`. With no such item, a copy of text from another source
    /// is a repeat only if nothing they say tells the two apart; the terminal
    /// body may still repeat that text once more.
    fn settle_event_refusal(
        &mut self,
        named: Option<&(String, MessageItemKey)>,
        source: Source,
        whole: &str,
        chunks: &mut Vec<ChatChunk>,
    ) {
        if let Some(item) = named {
            self.settle_refusal(item, source.content_index.unwrap_or(0), whole, chunks);
            return;
        }
        if whole.is_empty() {
            return;
        }
        if self.refusals.begun(source).is_none()
            && self
                .refusals
                .repeated(Whole::new(whole), |other| source.may_be(other))
                .is_some()
        {
            return;
        }
        match self.refusals.unopened_part(source) {
            Some(index) => self.settle_refusal(&unopened_item(), index, whole, chunks),
            None => self.report_refusal_cap(),
        }
    }

    /// Settle the refusal parts of the terminal `body`, each message those of
    /// the opened item it is, else of one that has shown the same text and is no
    /// other message of the body, else of a new one.
    pub(super) fn settle_body_refusals(&mut self, body: &Value) -> Vec<ChatChunk> {
        if !self.carries_unmodeled() {
            return Vec::new();
        }
        let output = body.get("output").and_then(Value::as_array);
        let messages: Vec<_> = output
            .into_iter()
            .flatten()
            .filter(|item| item_type_of(item) == "message")
            .map(|item| {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                (item, id)
            })
            .collect();
        let ids: Vec<_> = messages.iter().map(|(_, id)| *id).collect();
        let opened = pair_messages(&self.refusals.messages, &ids);
        let mut unpaired = self.refusals.unpaired(&opened);
        let mut chunks = Vec::new();
        for ((item, id), at) in messages.into_iter().zip(opened) {
            let parts = refusal_parts(item.get("content"));
            if parts.is_empty() {
                continue;
            }
            let message = at
                .or_else(|| unpaired.take_same_text(&parts))
                .and_then(|at| self.refusals.messages.get(at).cloned())
                .unwrap_or_else(|| (id.to_owned(), self.message_keys.next(id)));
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
        chunk.choices[0].delta.refusal = Some(delta);
        chunk
    }

    /// Whether this stream keeps the events and members the canonical chunk
    /// has no slot for: only on a lane whose client speaks the dialect this
    /// egress sends, the one client that can receive them.
    pub(super) fn carries_unmodeled(&self) -> bool {
        captures_stream_unknowns(self.provenance, self.auth_kind.egress_kind())
    }
}
