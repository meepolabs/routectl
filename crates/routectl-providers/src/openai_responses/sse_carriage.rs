//! Event-by-event carriage of what the canonical chunk cannot hold, for a
//! client that speaks the Responses dialect: a stream event of a type the
//! parser does not model, and the unmodeled members of an event it does.
//!
//! Each rides on the first chunk the event produced, or on a carrier chunk
//! of its own when it produced none, never on a later event's chunk, so the
//! ingress re-emits it in upstream order. The ingress re-stamps the members
//! it manages (`sequence_number`, `output_index`, `item_id`).
//!
//! An item sent in pieces may produce nothing canonical until it is done. The
//! ingress renders such pieces as one event or none, keeping the first value of
//! each member, so only that first value is carried: a carrier chunk per piece
//! would grow with the length of the item.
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
//!
//! The work of finding a repeat grows with what the upstream sends, not with
//! that times what it sent before: texts are looked up by digest, and a stream
//! compares a bounded amount ([`MAX_LOOKS`]). Past it a text that would have to
//! be searched for counts as new.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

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

/// `event_type` when events of it each carry one piece of an item.
fn piece_event_type(event_type: &str) -> Option<&'static str> {
    MANAGED_EVENT_MEMBERS
        .iter()
        .map(|(known, _)| *known)
        .find(|known| *known == event_type && known.ends_with(PIECE_SUFFIX))
}

const OUTPUT_ITEM_ADDED: &str = "response.output_item.added";

/// The ending of every event type that carries one piece of an item.
const PIECE_SUFFIX: &str = ".delta";

/// How many members one stream remembers having carried for pieces. Past it a
/// member not remembered is carried each time it comes.
pub(super) const MAX_PIECE_MEMBERS: usize = 1024;

/// The members carried for pieces that produced no chunk: the `output_index`
/// of the pieces, their event type and a digest of the member's name, so that a
/// long name costs no more than a short one.
#[derive(Debug, Default)]
pub(super) struct PieceMembers(BTreeSet<(Option<u32>, &'static str, Digest)>);

impl PieceMembers {
    /// Note the member `name`; whether it was not noted before.
    fn is_new(&mut self, index: Option<u32>, event_type: &'static str, name: &str) -> bool {
        let member = (index, event_type, Digest::of(name));
        if self.0.len() >= MAX_PIECE_MEMBERS {
            return !self.0.contains(&member);
        }
        self.0.insert(member)
    }

    fn forget_item(&mut self, index: Option<u32>) {
        self.0.retain(|(of, ..)| *of != index);
    }

    fn forget_pieces(&mut self, index: Option<u32>, event_type: &str) {
        self.0
            .retain(|(of, kind, _)| (*of, *kind) != (index, event_type));
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }
}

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

/// The id and key of a message item.
type Item = (Arc<str>, MessageItemKey);

/// The id, the `output_index` or both an event names a message item by.
type Name = (Option<Arc<str>>, Option<u32>);

fn unopened_item() -> Item {
    (Arc::default(), UNOPENED)
}

/// How many whole texts one part remembers.
pub(super) const MAX_REMEMBERED_WHOLES: usize = 8;

/// How much one stream may compare in search of the message or part a text
/// repeats: a look per candidate, and one more per [`LOOK_BYTES`] of the text.
/// Far more than a stream needs whose messages do not all say the same.
pub(super) const MAX_LOOKS: usize = 1 << 16;

const LOOK_BYTES: usize = 256;

#[cfg(test)]
thread_local! {
    /// The candidates looked at and the bytes hashed, compared or copied to
    /// settle refusals on this thread.
    pub(super) static WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_work(amount: usize) {
    WORK.with(|work| work.set(work.get() + amount));
}

#[cfg(not(test))]
const fn count_work(_amount: usize) {}

/// Count a comparison of `bytes` as `spent`; `false` past [`MAX_LOOKS`].
const fn spend(spent: &mut usize, bytes: usize) -> bool {
    *spent = spent.saturating_add(1 + bytes / LOOK_BYTES);
    *spent <= MAX_LOOKS
}

/// An FNV-1a digest that grows with its text. It finds the texts that may be
/// equal without rereading them; only the texts themselves decide.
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
        count_work(text.len());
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
    /// Whom [`Refusals::by_text`] names for this part's texts; `None` for a
    /// part no later text is looked up in.
    holder: Option<Holder>,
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
            digest == whole.digest && {
                count_work(shown.len());
                self.sent[shown] == *whole.text
            }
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

/// Whose text a [`RefusalPart`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Holder {
    /// The part of [`UNOPENED`] this source streams into, until a message
    /// item's whole copy repeated it.
    Unopened(Source),
    /// The message at this place in [`Refusals::messages`].
    Message(usize),
}

/// The message items of a stream and the refusal parts emitted for them.
/// Outlives the item blocks: the terminal body may be the only place a
/// finished item's refusal appears.
#[derive(Debug, Default)]
pub(super) struct Refusals {
    /// The message items, in the order they opened.
    messages: Vec<Item>,
    /// The places in `messages` of the items an event may name by id, by
    /// `output_index` or by both.
    named: BTreeMap<Name, Vec<usize>>,
    /// The place in `messages` of each key.
    places: BTreeMap<MessageItemKey, usize>,
    /// The part of [`UNOPENED`] each source streams into.
    unopened: BTreeMap<Source, u32>,
    parts: BTreeMap<(MessageItemKey, u32), RefusalPart>,
    /// The holders of each text a part has shown, a message's by the part's
    /// position too.
    by_text: BTreeMap<(Option<u32>, Digest), BTreeSet<Holder>>,
    /// The position and message of each part that goes on from a part of
    /// [`UNOPENED`]: the text the two make is not in `by_text`.
    led: BTreeSet<(u32, usize)>,
    /// How much of [`MAX_LOOKS`] is used up.
    spent: usize,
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
        let id: Arc<str> = item_id.into();
        let mut names = vec![(None, Some(output_index))];
        if !id.is_empty() {
            names.extend([
                (Some(Arc::clone(&id)), None),
                (Some(Arc::clone(&id)), Some(output_index)),
            ]);
        }
        for name in names {
            self.named.entry(name).or_default().push(at);
        }
        self.messages.push((id, key.clone()));
        self.places.insert(key.clone(), at);
    }

    /// The one message that opened under this name.
    fn only(&self, item_id: Option<Arc<str>>, output_index: Option<u32>) -> Option<&Item> {
        match self.named.get(&(item_id, output_index))?.as_slice() {
            [at] => self.messages.get(*at),
            _ => None,
        }
    }

    /// A copy of `item_id`; `None` for a long one past [`MAX_LOOKS`].
    fn copy_id(&mut self, item_id: &str) -> Option<String> {
        let cost = item_id.len() / LOOK_BYTES;
        self.spent = self.spent.saturating_add(cost);
        (cost == 0 || self.spent <= MAX_LOOKS).then(|| {
            count_work(item_id.len());
            item_id.to_owned()
        })
    }

    fn has_opened(&self, item_id: &Arc<str>) -> bool {
        self.named.contains_key(&(Some(Arc::clone(item_id)), None))
    }

    /// The message item keyed `key`.
    fn item(&self, key: &MessageItemKey) -> Option<Item> {
        self.messages.get(*self.places.get(key)?).cloned()
    }

    /// Whether the part `at` exists or may be created to emit text; `false`
    /// for one past the cap.
    fn admit(&mut self, at: &(MessageItemKey, u32)) -> bool {
        if self.parts.get(at).is_some_and(|part| part.emits) {
            return true;
        }
        if self.emitting >= MAX_OUTPUT_BLOCKS {
            self.past_cap = true;
            return false;
        }
        self.emitting += 1;
        self.update(at, |part| part.emits = true);
        true
    }

    /// `change` the part `at`, a new one if there is none, and keep `by_text`
    /// in step with it.
    fn update<R>(
        &mut self,
        at: &(MessageItemKey, u32),
        change: impl FnOnce(&mut RefusalPart) -> R,
    ) -> R {
        let part = self.parts.entry(at.clone()).or_insert_with(|| RefusalPart {
            holder: self.places.get(&at.0).copied().map(Holder::Message),
            ..RefusalPart::default()
        });
        let texts = |part: &RefusalPart| -> Vec<_> {
            let position = matches!(part.holder, Some(Holder::Message(_))).then_some(at.1);
            let keys = part.shown().map(|digest| (position, digest));
            part.holder
                .map(|holder| keys.map(|key| (key, holder)).collect())
                .unwrap_or_default()
        };
        let before = texts(part);
        let changed = change(part);
        let after = texts(part);
        for (key, holder) in before {
            if let Some(holders) = self.by_text.get_mut(&key) {
                holders.remove(&holder);
                if holders.is_empty() {
                    self.by_text.remove(&key);
                }
            }
        }
        for (key, holder) in after {
            self.by_text.entry(key).or_default().insert(holder);
        }
        changed
    }

    /// Add `delta` to the part of `key` at `index`. `false` for one past the
    /// cap.
    fn push(&mut self, key: &MessageItemKey, index: u32, source: Source, delta: &str) -> bool {
        let at = (key.clone(), index);
        let begins = *key != UNOPENED && !self.parts.contains_key(&at);
        let lead = self.begun(source).filter(|_| begins);
        if !self.admit(&at) {
            return false;
        }
        self.update(&at, |part| {
            part.lead = part.lead.or(lead);
            part.push(delta);
        });
        if lead.is_some()
            && let Some(place) = self.places.get(key)
        {
            self.led.insert((index, *place));
        }
        true
    }

    /// The index of the part of [`UNOPENED`] that `source` streams into, when
    /// it has one.
    fn begun(&self, source: Source) -> Option<u32> {
        self.unopened.get(&source).copied()
    }

    /// The part of [`UNOPENED`] that `source` streams into, a new one if it
    /// has none.
    fn unopened_part(&mut self, source: Source) -> Option<u32> {
        if let Some(index) = self.begun(source) {
            return Some(index);
        }
        let index = u32::try_from(self.unopened.len()).ok()?;
        let at = (UNOPENED, index);
        if !self.admit(&at) {
            return None;
        }
        self.update(&at, |part| part.holder = Some(Holder::Unopened(source)));
        self.unopened.insert(source, index);
        Some(index)
    }

    /// The unmatched part of [`UNOPENED`] that has shown `whole`, among those
    /// whose source `may_repeat`. Not looked for once the cap tripped: no
    /// later part is emitted.
    fn repeated(
        &mut self,
        whole: Whole<'_>,
        may_repeat: impl Fn(Source) -> bool,
    ) -> Option<(MessageItemKey, u32)> {
        if self.past_cap {
            return None;
        }
        let mut spent = self.spent;
        let holders = self.by_text.get(&(None, whole.digest))?;
        let found = holders
            .iter()
            .inspect(|_| count_work(1))
            .take_while(|_| spend(&mut spent, whole.text.len()))
            .find_map(|holder| {
                let Holder::Unopened(source) = *holder else {
                    return None;
                };
                let at = (UNOPENED, self.begun(source).filter(|_| may_repeat(source))?);
                self.parts.get(&at)?.has_shown(whole).then_some(at)
            });
        self.spent = spent;
        found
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

    /// The place in `messages` of the message each of a terminal body's `ids`
    /// is; `None` for one that is not clearly any.
    ///
    /// Messages sharing an id pair in order, unless the body has fewer of them.
    /// A message with no id is the one opened at its place when the body has as
    /// many messages as opened and each with a known id is in its own place; so
    /// is one with an unknown id, when the body has no known id at all or the
    /// one opened there had none.
    fn pair(&self, ids: &[&str]) -> Vec<Option<usize>> {
        count_work(1 + ids.len());
        let mut in_body: BTreeMap<&str, usize> = BTreeMap::new();
        for id in ids.iter().filter(|id| !id.is_empty()) {
            *in_body.entry(*id).or_default() += 1;
        }
        let mut uses_known_ids = false;
        let mut by_id = BTreeMap::new();
        for (id, count) in in_body {
            if let Some(places) = self.named.get(&(Some(id.into()), None)) {
                uses_known_ids = true;
                if count >= places.len() {
                    by_id.insert(id, places.iter().copied());
                }
            }
        }
        let paired: Vec<_> = ids.iter().map(|id| by_id.get_mut(id)?.next()).collect();
        let in_place = self.messages.len() == ids.len()
            && paired
                .iter()
                .enumerate()
                .all(|(place, at)| at.is_none_or(|at| at == place));
        paired
            .into_iter()
            .zip(ids)
            .enumerate()
            .map(|(place, (at, id))| {
                let by_place = in_place
                    && (id.is_empty() || !uses_known_ids || self.messages[place].0.is_empty());
                at.or_else(|| by_place.then_some(place))
            })
            .collect()
    }

    /// Take the message, not one of `taken`, that has shown the most of a body
    /// message's `parts`, each at its own position, if one has shown any.
    fn take_same_text(
        &mut self,
        parts: &[(u32, String)],
        taken: &mut BTreeSet<usize>,
    ) -> Option<usize> {
        let mut spent = self.spent;
        let mut shown: BTreeMap<usize, usize> = BTreeMap::new();
        for (index, text) in parts.iter().filter(|(_, text)| !text.is_empty()) {
            let whole = Whole::new(text);
            let same = self.by_text.get(&(Some(*index), whole.digest));
            let same = same
                .into_iter()
                .flatten()
                .filter_map(|holder| match holder {
                    Holder::Message(at) => Some(*at),
                    Holder::Unopened(_) => None,
                });
            let led = self.led.range((*index, 0)..=(*index, usize::MAX));
            let holders: BTreeSet<_> = same
                .chain(led.map(|(_, at)| *at))
                .inspect(|_| count_work(1))
                .take_while(|_| spend(&mut spent, text.len()))
                .filter(|at| !taken.contains(at))
                .filter(|at| self.has_shown(&(self.messages[*at].1.clone(), *index), whole))
                .collect();
            for at in holders {
                *shown.entry(at).or_default() += 1;
            }
        }
        self.spent = spent;
        let (same, _) = shown
            .into_iter()
            .max_by_key(|(at, count)| (*count, Reverse(*at)))?;
        taken.insert(same);
        Some(same)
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
            self.update(&repeated, |part| part.holder = None);
            self.update(&at, |part| part.take_unread(whole, false));
            return None;
        }
        let continues = self.parts.get(&at).is_some_and(|part| part.emits);
        if !self.admit(&at) {
            return None;
        }
        Some(self.update(&at, |part| part.take_unread(whole, continues)))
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

    /// `carried`, the members of a `kind` event, less those an earlier piece of
    /// the same item already carried, when the event is a piece that
    /// `produced_nothing`. Any other event keeps all of its members.
    pub(super) fn fold_piece_members(
        &mut self,
        kind: &str,
        produced_nothing: bool,
        carried: Option<OpaqueSseEvent>,
    ) -> Option<OpaqueSseEvent> {
        let Some(OpaqueSseEvent::KnownEventExtras {
            event_type,
            upstream_index,
            mut members,
        }) = carried
        else {
            return carried;
        };
        if kind == OUTPUT_ITEM_ADDED {
            self.piece_members.forget_item(upstream_index);
        } else if let Some(piece) = piece_event_type(kind) {
            if produced_nothing {
                let seen = &mut self.piece_members;
                members.retain(|name, _| seen.is_new(upstream_index, piece, name));
            } else {
                self.piece_members.forget_pieces(upstream_index, piece);
            }
        }
        (!members.is_empty()).then_some(OpaqueSseEvent::KnownEventExtras {
            event_type,
            upstream_index,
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
        self.refusals.note_message(output_index, item_id, key);
    }

    /// The id and key of the message item `event` names; `None` when it names
    /// none, or not clearly one. Its id and its index must agree, but an id no
    /// message opened with does not count against the one at its index.
    fn message_of(&self, event: &ResponsesStreamEvent) -> Option<Item> {
        let id = event_item_id(event).map(Arc::from);
        let index = event.output_index;
        let block = index.and_then(|index| self.blocks.get(&index));
        let known = id.filter(|id| self.refusals.has_opened(id));
        if let Some(BlockState::Text { item_id, key }) = block
            && known.as_ref().is_none_or(|id| **id == **item_id)
        {
            return self.refusals.item(key);
        }
        let names_it = known.is_some() || block.is_none();
        names_it.then(|| self.refusals.only(known, index))?.cloned()
    }

    pub(super) fn handle_refusal_delta(&mut self, event: &ResponsesStreamEvent) -> Vec<ChatChunk> {
        let Some(delta) = event.delta.as_deref().filter(|delta| !delta.is_empty()) else {
            return Vec::new();
        };
        let source = Source::of(event);
        let (item, index) = match self.message_of(event) {
            Some(item) => (item, Some(event.content_index.unwrap_or(0))),
            None => (unopened_item(), self.refusals.unopened_part(source)),
        };
        let pushed = index.filter(|index| self.refusals.push(&item.1, *index, source, delta));
        let Some(index) = pushed else {
            self.report_refusal_cap();
            return Vec::new();
        };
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
        let Some(finished) = event.item.as_ref() else {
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
        named: Option<&Item>,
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
        let output = body.get("output").and_then(Value::as_array);
        let messages: Vec<_> = output
            .into_iter()
            .flatten()
            .filter(|item| item_type_of(item) == "message")
            .map(|item| {
                let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                (id, refusal_parts(item.get("content")))
            })
            .collect();
        let ids: Vec<_> = messages.iter().map(|(id, _)| *id).collect();
        let opened = self.refusals.pair(&ids);
        let mut taken = opened.iter().flatten().copied().collect();
        let mut chunks = Vec::new();
        for ((id, parts), at) in messages.into_iter().zip(opened) {
            if parts.is_empty() {
                continue;
            }
            let message = at
                .or_else(|| self.refusals.take_same_text(&parts, &mut taken))
                .and_then(|at| self.refusals.messages.get(at).cloned())
                .unwrap_or_else(|| (id.into(), self.message_keys.next(id)));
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
        item: &Item,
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
    /// The next text chunk names its own part again. A chunk that switches items
    /// names the id of its own, unless [`Refusals::copy_id`] refuses it.
    fn refusal_chunk(&mut self, (item_id, key): &Item, index: u32, delta: String) -> ChatChunk {
        self.last_text_part = None;
        let switches_item = self.last_refusal_item.as_ref() != Some(key);
        let item_id = (switches_item && !item_id.is_empty())
            .then(|| self.refusals.copy_id(item_id))
            .flatten();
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
