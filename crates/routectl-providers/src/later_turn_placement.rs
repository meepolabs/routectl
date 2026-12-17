//! Placement of later system turns on a wire with no in-message system role.
//!
//! The leading run of system turns is the system prompt. A later one is an
//! instruction at its position, so on a wire that alternates user and peer
//! (assistant / model) turns its content rides in the adjacent user message:
//! appended to the user message just emitted, or else prepended to the next
//! one (after the tool results that must open a message answering a tool
//! call). With neither, a user message holding only that content is
//! synthesized where alternation allows it: before a peer turn or at the end,
//! but never after a peer turn that calls a tool, whose next user message
//! must carry the results. A turn that cannot be placed is left in `lifted`
//! for the lane to lift into its system surface.
//!
//! The placer is generic over the lane's message type ([`TurnShape`]); the
//! lane converts each later turn into its own blocks and decides with
//! [`WholeMoveRule`] whether the whole turn reaches the wire.

use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent};

/// What the placer needs to know about one lane's wire message.
pub trait TurnShape: Sized {
    /// One content block of a message.
    type Block;
    /// The role a user message carries.
    const USER: &'static str;
    /// The role the other party's turns carry.
    const PEER: &'static str;

    fn role(&self) -> &str;
    fn blocks_mut(&mut self) -> &mut Vec<Self::Block>;
    /// Whether this peer turn calls a tool, so the next user message must
    /// open with its results.
    fn calls_tool(&self) -> bool;
    /// Whether `block` belongs to the run that opens a user message
    /// answering a tool call, ahead of which nothing may be placed.
    fn opens_tool_answer(block: &Self::Block) -> bool;
    /// Append a message of `role` to `out`, the lane's way (coalescing into
    /// a same-role last message where the wire requires it).
    fn append(out: &mut Vec<Self>, role: &'static str, blocks: Vec<Self::Block>);
}

/// Where each later system turn of one request went.
pub struct LaterTurnPlacement<T: TurnShape> {
    pending: Vec<(usize, Vec<T::Block>, bool)>,
    /// Canonical indices of later turns whose whole content rides in a user
    /// message.
    pub moved: Vec<usize>,
    /// Canonical indices of later turns left for the lane to lift.
    pub lifted: Vec<usize>,
}

impl<T: TurnShape> Default for LaterTurnPlacement<T> {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            moved: Vec::new(),
            lifted: Vec::new(),
        }
    }
}

impl<T: TurnShape> LaterTurnPlacement<T> {
    /// Place the later turn at canonical `index`, already converted to the
    /// lane's non-empty `blocks`; `whole` is whether every part of it reaches
    /// the wire.
    pub fn place_blocks(
        &mut self,
        out: &mut [T],
        index: usize,
        blocks: Vec<T::Block>,
        whole: bool,
    ) {
        match out.last_mut() {
            Some(last) if last.role() == T::USER && self.pending.is_empty() => {
                self.note_placed(index, whole);
                last.blocks_mut().extend(blocks);
            }
            _ => self.pending.push((index, blocks, whole)),
        }
    }

    /// Emit a user message, opening with any pending later turns after its
    /// leading tool results.
    pub fn push_user(&mut self, out: &mut Vec<T>, mut blocks: Vec<T::Block>) {
        if !self.pending.is_empty() {
            let at = blocks
                .iter()
                .take_while(|b| T::opens_tool_answer(b))
                .count();
            let pending = self.take_pending();
            blocks.splice(at..at, pending);
        }
        T::append(out, T::USER, blocks);
    }

    /// Emit a peer turn, placing any pending later turns before it first.
    pub fn push_peer(&mut self, out: &mut Vec<T>, blocks: Vec<T::Block>) {
        self.flush_pending(out);
        T::append(out, T::PEER, blocks);
    }

    /// Place what is still pending at the end of the conversation.
    pub fn finish(&mut self, out: &mut Vec<T>) {
        self.flush_pending(out);
    }

    /// Synthesize a user message for the pending turns where alternation
    /// allows one, else leave them for the lane to lift.
    fn flush_pending(&mut self, out: &mut Vec<T>) {
        if self.pending.is_empty() {
            return;
        }
        let allowed = out
            .last()
            .is_none_or(|last| last.role() == T::PEER && !last.calls_tool());
        if allowed {
            let blocks = self.take_pending();
            T::append(out, T::USER, blocks);
        } else {
            self.lifted
                .extend(self.pending.drain(..).map(|(index, _, _)| index));
        }
    }

    fn take_pending(&mut self) -> Vec<T::Block> {
        let mut blocks = Vec::new();
        for (index, turn, whole) in std::mem::take(&mut self.pending) {
            self.note_placed(index, whole);
            blocks.extend(turn);
        }
        blocks
    }

    fn note_placed(&mut self, index: usize, whole: bool) {
        if whole {
            self.moved.push(index);
        }
    }
}

/// When a later system turn placed in a user message counts as moved whole,
/// so the lane declares the client's message removed rather than leaving the
/// difference visible.
///
/// A turn moves whole when nothing was withheld from it, it carries no
/// unmodeled member on the message, and every part is a text part with no
/// unmodeled member. The two lanes differ only where the fields say so.
#[derive(Clone, Copy)]
pub struct WholeMoveRule {
    /// The lane carries a text part's cache marker into the user message
    /// (Converse writes a `{cachePoint}` after the text). A marker on blank
    /// text has no text to anchor it and still makes the turn partial. When
    /// false, any marker makes the turn partial.
    pub carries_cache_marker: bool,
    /// A citation on a text part makes the turn partial. Converse treats it
    /// so; Gemini does not, and declares such a turn moved whole.
    pub citation_is_partial: bool,
}

impl WholeMoveRule {
    /// Whether every part of the later turn `msg` reaches the wire; `withheld`
    /// is whether the billing/attribution block was withheld from it.
    pub fn moves_whole(self, msg: &Message, withheld: bool) -> bool {
        !withheld && msg.extras.is_empty() && self.content_moves_whole(&msg.content)
    }

    fn content_moves_whole(self, content: &MessageContent) -> bool {
        match content {
            MessageContent::Text(_) | MessageContent::Null => true,
            MessageContent::Parts(parts) => parts.iter().all(|part| match part {
                ContentPart::Known(KnownContentPart::Text {
                    text,
                    citations,
                    cache_control,
                    extras,
                }) => {
                    extras.is_empty()
                        && (citations.is_none() || !self.citation_is_partial)
                        && (cache_control.is_none()
                            || (self.carries_cache_marker && !text.trim().is_empty()))
                }
                _ => false,
            }),
        }
    }
}

#[cfg(test)]
#[path = "later_turn_placement_tests.rs"]
mod tests;
