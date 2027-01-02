//! Reduces a streamed reply to the one choice shown to a client whose format
//! holds one answer.
//!
//! Choice 0 is shown as soon as it has content. Content of a later choice is
//! held until choice 0 finishes without any, or the stream ends: then the
//! lowest index with content is shown, in its own order and live from there.
//! If none has content when choice 0 finishes, the first to send any is shown.
//! What is held is the content of the undecided choices, bounded only by what
//! the upstream sends.

use std::collections::BTreeMap;

use futures::stream::{self, BoxStream, StreamExt as _};
use routectl_core::{ChatChunk, ChunkChoice, ChunkDelta, OpaqueSseEvent, Result};

/// `upstream` with only the shown choice. A stream of choice 0 alone passes
/// unchanged, each chunk as it arrives.
pub fn only_shown_choice(
    upstream: BoxStream<'static, Result<ChatChunk>>,
) -> BoxStream<'static, Result<ChatChunk>> {
    let mut shown = ShownChoice::default();
    upstream
        .map(Some)
        .chain(stream::once(std::future::ready(None)))
        .flat_map(move |item| {
            stream::iter(match item {
                Some(Ok(chunk)) => shown.admit(chunk).into_iter().map(Ok).collect(),
                ending => {
                    let held = shown.settle().into_iter().map(Ok);
                    held.chain(ending).collect::<Vec<_>>()
                }
            })
        })
        .boxed()
}

#[derive(Default)]
struct ShownChoice {
    picked: Option<u32>,
    has_several: bool,
    /// Content and finish reasons per index, while none is picked.
    held: BTreeMap<u32, Vec<ChunkChoice>>,
    /// The first finish of the shown choice of several. It goes out last:
    /// usage that a sibling's chunk carries must not close the reply.
    finish: Option<ChunkChoice>,
    /// Whether the shown choice has finished: a later finish is dropped.
    has_finished: bool,
}

impl ShownChoice {
    /// What the client is shown of `chunk`: the chunk with its usage,
    /// metadata and events, then each delta to show in a chunk of its own.
    fn admit(&mut self, mut chunk: ChatChunk) -> Vec<ChatChunk> {
        self.has_several |= chunk.choices.iter().any(|choice| choice.index != 0);
        let is_choice_0 = |choice: &ChunkChoice| choice.index == 0 && has_content(&choice.delta);
        let is_undecided = self.picked.is_none();
        if is_undecided && (has_opaque_content(&chunk) || chunk.choices.iter().any(is_choice_0)) {
            self.picked = Some(0);
        }
        if self.picked == Some(0) && !self.has_several && self.held.is_empty() {
            let finishes = |choice: &ChunkChoice| choice.finish_reason.is_some();
            self.has_finished |= chunk.choices.iter().any(finishes);
            return vec![chunk];
        }
        let mut shown = Vec::new();
        for choice in std::mem::take(&mut chunk.choices) {
            let is_blank = choice.finish_reason.is_none() && !has_content(&choice.delta);
            if is_blank {
                if choice.index == 0 && !self.has_several {
                    chunk.choices.push(choice);
                }
            } else if is_undecided {
                self.held.entry(choice.index).or_default().push(choice);
            } else if self.picked == Some(choice.index) {
                shown.push(choice);
            }
        }
        if is_undecided {
            if self.picked.is_none() && self.held.contains_key(&0) {
                self.picked = self.lowest_with_content();
            }
            shown = self.release();
        }
        std::iter::once(chunk).chain(self.deltas(shown)).collect()
    }

    /// What is still held as the stream ends. With no content anywhere, the
    /// finish of the lowest index is shown.
    fn settle(&mut self) -> Vec<ChatChunk> {
        if self.picked.is_none() {
            let lowest = self.held.keys().next().copied();
            self.picked = self.lowest_with_content().or(lowest);
        }
        let held = self.release();
        let mut chunks = self.deltas(held);
        chunks.extend(self.finish.take().map(chunk_of));
        chunks
    }

    fn lowest_with_content(&self) -> Option<u32> {
        let has_any = |choices: &[ChunkChoice]| choices.iter().any(|c| has_content(&c.delta));
        let mut held = self.held.iter();
        held.find_map(|(index, choices)| has_any(choices).then_some(*index))
    }

    /// The held choices of the picked index; the others are dropped.
    fn release(&mut self) -> Vec<ChunkChoice> {
        let Some(picked) = self.picked else {
            return Vec::new();
        };
        let mut held = std::mem::take(&mut self.held);
        held.remove(&picked).unwrap_or_default()
    }

    /// The content of `shown`, its finish reason kept back.
    fn deltas(&mut self, shown: Vec<ChunkChoice>) -> Vec<ChatChunk> {
        let mut chunks = Vec::new();
        for mut choice in shown {
            if choice.finish_reason.is_some() {
                let finish = ChunkChoice {
                    index: choice.index,
                    delta: ChunkDelta::default(),
                    finish_reason: choice.finish_reason.take(),
                    matched_stop_sequence: choice.matched_stop_sequence.take(),
                };
                if !std::mem::replace(&mut self.has_finished, true) {
                    self.finish = Some(finish);
                }
            }
            if has_content(&choice.delta) {
                chunks.push(chunk_of(choice));
            }
        }
        chunks
    }
}

fn chunk_of(choice: ChunkChoice) -> ChatChunk {
    ChatChunk {
        choices: vec![choice],
        ..ChatChunk::default()
    }
}

/// Whether `delta` is content by the rule that commits a stream to its
/// provider, the router's `is_content_bearing`.
pub fn has_content(delta: &ChunkDelta) -> bool {
    let is_text = |text: &Option<String>| text.as_deref().is_some_and(|text| !text.is_empty());
    is_text(&delta.content)
        || is_text(&delta.refusal)
        || is_text(&delta.reasoning)
        || !delta.reasoning_details.is_empty()
        || delta
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty())
}

/// Whether `chunk` carries an opaque block or event, content by that same
/// rule and part of choice 0.
pub fn has_opaque_content(chunk: &ChatChunk) -> bool {
    chunk
        .opaque_events
        .iter()
        .any(|event| !matches!(event, OpaqueSseEvent::KnownEventExtras { .. }))
}

#[cfg(test)]
#[path = "shown_choice_tests.rs"]
mod tests;
