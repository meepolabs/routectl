//! The client's own order of `input[]` items, for a request that arrived in
//! the Responses dialect. Canonical folds one assistant turn's reasoning,
//! message and calls into fields that keep no order between them; the
//! ingress records the order, and this module puts the emitted items back
//! in it.
//!
//! The router may change a request between the two. The record is used only
//! while it names the same messages, by count and role. Within a turn a
//! recorded item is found by its identity: a call by its id, reasoning by
//! its id (or, while no detail is missing, by its share of the details). An
//! emitted item the record does not know follows the one before it of its
//! kind, or opens the turn. An item is never dropped or repeated here, and
//! items never leave their message, so an output stays after its call.

use std::borrow::Cow;

use routectl_core::{
    ChatRequest, Message, ReasoningDetail, ResponsesTurnItemKind, ResponsesTurnItems,
};

use super::messages::retain_replayable_reasoning;
use super::types::ResponseInputItem;

/// Where the emitted items of a request came from: the client's record of
/// its items, and the client `input[]` index of each item emitted so far,
/// never decreasing. Without a record that describes the request's messages
/// it knows no index.
#[derive(Debug, Default)]
pub(super) struct Placement<'a> {
    turns: Option<&'a [ResponsesTurnItems]>,
    indices: Vec<usize>,
}

impl<'a> Placement<'a> {
    pub(super) fn for_request(req: &'a ChatRequest) -> Self {
        let turns = req.routectl_internal.responses_item_order.as_slice();
        let fits = turns.len() == req.messages.len()
            && turns.iter().zip(req.messages.iter()).all(|(turn, msg)| {
                !turn.items.is_empty()
                    && std::mem::discriminant(&turn.role) == std::mem::discriminant(&msg.role)
            });
        Self {
            turns: fits.then_some(turns),
            indices: Vec::new(),
        }
    }

    /// The client's items of the message at `index`.
    pub(super) fn turn(&self, index: usize) -> Option<&'a ResponsesTurnItems> {
        self.turns?.get(index)
    }

    /// The client index of the emitted item at `position`.
    pub(super) fn client_index(&self, position: usize) -> Option<usize> {
        self.indices.get(position).copied()
    }

    /// Whether the emitted items follow the client's order.
    pub(super) const fn follows_client(&self) -> bool {
        self.turns.is_some()
    }

    /// Give every item emitted since the last call, `emitted` in total, the
    /// client index the message at `message` opens at.
    pub(super) fn fill(&mut self, message: usize, emitted: usize) {
        if let Some(turn) = self.turn(message) {
            self.indices.resize(emitted, opening_index(turn));
        }
    }
}

/// Details that lift into one reasoning item, and its client index.
pub(super) struct ReasoningRun<'a> {
    pub(super) details: Cow<'a, [ReasoningDetail]>,
    pub(super) index: Option<usize>,
}

/// Split `details` into the client's reasoning items. Without a record they
/// are one run, which lifts into one item per id. When some are missing,
/// each id is one run, at the first item recorded under it.
pub(super) fn reasoning_runs<'a>(
    turn: Option<&ResponsesTurnItems>,
    details: &'a [ReasoningDetail],
) -> Vec<ReasoningRun<'a>> {
    let Some(turn) = turn else {
        return vec![ReasoningRun {
            details: Cow::Borrowed(details),
            index: None,
        }];
    };
    let recorded = recorded_reasoning(turn);
    if let Some(runs) = whole_runs(&recorded, details) {
        return runs;
    }
    let mut ids: Vec<Option<&str>> = Vec::new();
    for detail in details {
        if !ids.contains(&detail.id.as_deref()) {
            ids.push(detail.id.as_deref());
        }
    }
    ids.into_iter()
        .map(|id| ReasoningRun {
            details: details
                .iter()
                .filter(|detail| detail.id.as_deref() == id)
                .cloned()
                .collect(),
            index: recorded
                .iter()
                .find(|(_, recorded, _)| *recorded == id)
                .map(|(index, _, _)| *index),
        })
        .collect()
}

/// `(client index, id, detail count)` of each recorded reasoning item.
fn recorded_reasoning(turn: &ResponsesTurnItems) -> Vec<(usize, Option<&str>, usize)> {
    turn.items
        .iter()
        .filter_map(|item| match &item.kind {
            ResponsesTurnItemKind::Reasoning { id, details } => {
                Some((item.index, id.as_deref(), *details))
            }
            _ => None,
        })
        .collect()
}

/// One run per recorded item, when `details` still holds exactly the
/// details recorded for all of them.
fn whole_runs<'a>(
    recorded: &[(usize, Option<&str>, usize)],
    details: &'a [ReasoningDetail],
) -> Option<Vec<ReasoningRun<'a>>> {
    let mut rest = details;
    let mut runs = Vec::with_capacity(recorded.len());
    for (index, id, count) in recorded {
        let (own, after) = rest.split_at_checked(*count)?;
        if own.iter().any(|detail| detail.id.as_deref() != *id) {
            return None;
        }
        runs.push(ReasoningRun {
            details: Cow::Borrowed(own),
            index: Some(*index),
        });
        rest = after;
    }
    rest.is_empty().then_some(runs)
}

/// The replayable reasoning items of one assistant turn, each with its
/// client index.
#[derive(Default)]
pub(super) struct TurnReasoning {
    items: Vec<ResponseInputItem>,
    indices: Vec<Option<usize>>,
}

impl TurnReasoning {
    /// Add the items of `items` that may ship, all from the client item at
    /// `index`.
    pub(super) fn extend(&mut self, index: Option<usize>, mut items: Vec<ResponseInputItem>) {
        retain_replayable_reasoning(&mut items);
        self.items.extend(items);
        self.indices.resize(self.items.len(), index);
    }

    pub(super) const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Append one assistant turn to `out`: in the client's order with a record,
/// else its reasoning, its message, then its calls.
pub(super) fn emit_turn(
    turn: Option<&ResponsesTurnItems>,
    msg: &Message,
    reasoning: TurnReasoning,
    message: Option<ResponseInputItem>,
    calls: Vec<ResponseInputItem>,
    out: &mut Vec<ResponseInputItem>,
    placement: &mut Placement<'_>,
) {
    let Some(turn) = turn else {
        out.extend(reasoning.items);
        out.extend(message);
        out.extend(calls);
        return;
    };
    let message_index = turn
        .items
        .iter()
        .find(|item| item.kind == ResponsesTurnItemKind::Message)
        .map(|item| item.index);
    let call_indices = recorded_call_indices(turn, msg);
    let mut placed: Vec<(usize, ResponseInputItem)> = Vec::new();
    placed.extend(following(turn, reasoning.items, reasoning.indices));
    placed.extend(following(turn, message, vec![message_index]));
    placed.extend(following(turn, calls, call_indices));
    placed.sort_by_key(|(index, _)| *index);
    for (index, item) in placed {
        placement.indices.push(index);
        out.push(item);
    }
}

/// The client index of each of `msg.tool_calls`: the first item recorded
/// under its id that no earlier call took.
fn recorded_call_indices(turn: &ResponsesTurnItems, msg: &Message) -> Vec<Option<usize>> {
    let mut recorded: Vec<(usize, &str)> = turn
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ResponsesTurnItemKind::FunctionCall { call_id } => Some((item.index, call_id.as_str())),
            _ => None,
        })
        .collect();
    msg.tool_calls
        .iter()
        .flatten()
        .map(|call| {
            let id = call.get("id").and_then(|id| id.as_str()).unwrap_or("");
            let at = recorded.iter().position(|(_, recorded)| *recorded == id)?;
            Some(recorded.remove(at).0)
        })
        .collect()
}

/// `items` of one kind with their client indices, an item without one
/// taking that of the item before it.
fn following(
    turn: &ResponsesTurnItems,
    items: impl IntoIterator<Item = ResponseInputItem>,
    indices: Vec<Option<usize>>,
) -> Vec<(usize, ResponseInputItem)> {
    let mut last = opening_index(turn);
    items
        .into_iter()
        .zip(indices.into_iter().chain(std::iter::repeat(None)))
        .map(|(item, index)| {
            last = index.unwrap_or(last);
            (last, item)
        })
        .collect()
}

fn opening_index(turn: &ResponsesTurnItems) -> usize {
    turn.items.first().map_or(0, |item| item.index)
}
