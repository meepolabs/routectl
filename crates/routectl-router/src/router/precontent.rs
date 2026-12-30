//! Content-free labels and classes for the chunks the streaming pre-content
//! guard buffers before first content.
//!
//! When the guard gives up (buffer overflow, or the upstream closes before
//! any content), its error names the ordered kinds of what it held, and a
//! closed stream's finish reasons in fixed words, so the fallback WARN shows
//! the stream's shape without carrying any text, ids, model names or token
//! counts.

use std::borrow::Cow;

use routectl_core::{
    ChatChunk, OpaqueSseEvent, OpenAiChatEnvelope, ResponsesEnvelope, UpstreamMeta,
    finish_reason_word, is_refused_or_cut,
};

/// Stable label for a chunk that is NOT content-bearing. First match wins:
/// carriage > role > empty_text > empty_reasoning > finish > usage >
/// upstream_meta > empty_choices > other.
///
/// Callers only pass chunks the content check rejected; a content-bearing
/// chunk is never buffered, so its label here is meaningless.
pub(super) fn precontent_kind(chunk: &ChatChunk) -> &'static str {
    let deltas = || chunk.choices.iter().map(|choice| &choice.delta);
    if is_carriage_only(chunk) {
        "carriage"
    } else if deltas().any(|d| d.role.is_some()) {
        "role"
    } else if deltas().any(|d| d.content.is_some()) {
        "empty_text"
    } else if deltas().any(|d| d.reasoning.is_some()) {
        "empty_reasoning"
    } else if chunk.choices.iter().any(|c| c.finish_reason.is_some()) {
        "finish"
    } else if chunk.usage.is_some() {
        "usage"
    } else if classified_meta(chunk).is_some() {
        "upstream_meta"
    } else if chunk.choices.is_empty() {
        "empty_choices"
    } else {
        "other"
    }
}

/// True when `chunk` has exactly one choice, at index 0, carrying only an
/// empty reasoning string, and the chunk carries nothing else besides its
/// id/model stamps and Chat envelope members (see [`is_chat_member_carriage`]).
/// A long thinking block streams many of these before its first typed
/// detail; they show the upstream is alive and are not metadata. Multi-choice chunks never match, so each choice keeps its own
/// buffered entry for replay.
pub(super) fn is_empty_reasoning_only(chunk: &ChatChunk) -> bool {
    let [choice] = chunk.choices.as_slice() else {
        return false;
    };
    let delta = &choice.delta;
    chunk.usage.is_none()
        && classified_meta(chunk).is_none_or(|meta| is_chat_member_carriage(&meta))
        && chunk.opaque_events.is_empty()
        && choice.index == 0
        && choice.finish_reason.is_none()
        && choice.matched_stop_sequence.is_none()
        && delta.role.is_none()
        && delta.content.is_none()
        && delta.refusal.is_none()
        && delta.reasoning.as_deref() == Some("")
        && delta.reasoning_details.is_empty()
        && delta.tool_calls.is_none()
}

/// True when everything `chunk` carries besides its id/model stamps is
/// carriage for a same-dialect client: unmodeled members of a known event
/// (`OpaqueSseEvent::KnownEventExtras`), Responses output item members, Chat
/// chunk and choice members, and the wire-dialect stamp that routes them. Such a chunk exists only because
/// the upstream event produced nothing canonical, so the same stream without
/// carriage would not have had it.
pub(super) fn is_carriage_only(chunk: &ChatChunk) -> bool {
    let carries_events = !chunk.opaque_events.is_empty()
        && chunk
            .opaque_events
            .iter()
            .all(|event| matches!(event, OpaqueSseEvent::KnownEventExtras { .. }));
    let (meta_is_carriage, carries_items) =
        classified_meta(chunk).map_or((true, false), |meta| carriage_meta(&meta));
    (carries_events || carries_items)
        && meta_is_carriage
        && chunk.usage.is_none()
        && chunk.choices.iter().all(|choice| {
            let delta = &choice.delta;
            choice.finish_reason.is_none()
                && choice.matched_stop_sequence.is_none()
                && delta.role.is_none()
                && delta.content.is_none()
                && delta.refusal.is_none()
                && delta.reasoning.is_none()
                && delta.reasoning_details.is_empty()
                && delta.tool_calls.is_none()
        })
}

/// The carrier these labels and predicates read. An unmarked carrier is
/// the chunk's own, borrowed as it is. A refusal is evidence for the fold,
/// not a pre-content shape, so a marked carrier reads as the same carrier
/// unmarked, and as none when the mark was all it held: a refused chunk with
/// no refusal text is buffered, counted and labelled as the same chunk
/// unmarked.
fn classified_meta(chunk: &ChatChunk) -> Option<Cow<'_, UpstreamMeta>> {
    let meta = chunk.upstream_meta.as_ref()?;
    if !meta.refused() {
        return Some(Cow::Borrowed(meta));
    }
    let unmarked = meta.clone().without_refusal();
    (unmarked != UpstreamMeta::default()).then_some(Cow::Owned(unmarked))
}

/// Whether `meta` holds nothing but carriage, and whether it carries any
/// Responses output item members or Chat envelope members. A Chat envelope
/// holding a `system_fingerprint` is metadata, not carriage.
fn carriage_meta(meta: &UpstreamMeta) -> (bool, bool) {
    let mut rest = meta.clone();
    rest.wire_dialect = None;
    let chat = rest.openai_chat.take();
    let carries_chat = chat
        .as_ref()
        .is_some_and(OpenAiChatEnvelope::carries_only_members);
    let envelope = rest.openai_responses.take().unwrap_or_default();
    let carries_items =
        !envelope.added_item_members.is_empty() || !envelope.item_members.is_empty();
    let mut envelope_rest = envelope;
    envelope_rest.added_item_members = Default::default();
    envelope_rest.item_members = Default::default();
    let only_carriage = rest == UpstreamMeta::default()
        && envelope_rest == ResponsesEnvelope::default()
        && (chat.is_none() || carries_chat);
    (only_carriage, carries_items || carries_chat)
}

/// True when `meta` holds only Chat chunk or choice members and the
/// wire-dialect stamp that routes them.
fn is_chat_member_carriage(meta: &UpstreamMeta) -> bool {
    meta.openai_responses.is_none()
        && meta
            .openai_chat
            .as_ref()
            .is_some_and(OpenAiChatEnvelope::carries_only_members)
        && carriage_meta(meta).0
}

/// Ordered run-length summary of the kinds of `chunks`, e.g.
/// `role, empty_reasoning, usage x2, finish`; `none` when there are no chunks.
pub(super) fn precontent_summary<'a>(chunks: impl IntoIterator<Item = &'a ChatChunk>) -> String {
    let mut runs: Vec<(&'static str, usize)> = Vec::new();
    for kind in chunks.into_iter().map(precontent_kind) {
        match runs.last_mut() {
            Some((last, count)) if *last == kind => *count += 1,
            _ => runs.push((kind, 1)),
        }
    }
    if runs.is_empty() {
        return "none".to_owned();
    }
    runs.iter()
        .map(|&(kind, count)| {
            if count == 1 {
                kind.to_owned()
            } else {
                format!("{kind} x{count}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The finish reasons `chunks` carry, in the order sent.
fn finish_reasons(chunks: &[ChatChunk]) -> impl Iterator<Item = &str> {
    chunks
        .iter()
        .flat_map(|chunk| &chunk.choices)
        .filter_map(|choice| choice.finish_reason.as_deref())
}

/// True when at least one choice of `chunks` finished and every one that did
/// was refused, blocked or cut at the length limit.
pub(super) fn ends_refused_or_cut(chunks: &[ChatChunk]) -> bool {
    let mut reasons = finish_reasons(chunks).peekable();
    reasons.peek().is_some() && reasons.all(is_refused_or_cut)
}

/// The fixed words of the finish reasons `chunks` carry, each once in the
/// order sent, e.g. `length, stop`; empty when no choice finished.
pub(super) fn finish_reason_words(chunks: &[ChatChunk]) -> String {
    let mut words: Vec<&'static str> = Vec::new();
    for word in finish_reasons(chunks).map(finish_reason_word) {
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words.join(", ")
}
