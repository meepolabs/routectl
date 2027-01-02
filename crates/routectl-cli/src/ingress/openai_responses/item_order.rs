//! Record of which client `input[]` items each canonical message holds, in
//! the client's order. Canonical folds the reasoning, message and call
//! items of an assistant turn into one message whose fields keep no order
//! between them, so the order rides `RoutectlInternal::responses_item_order`
//! for the Responses egress.

use serde_json::Value;

use routectl_core::{Message, ResponsesTurnItem, ResponsesTurnItemKind, ResponsesTurnItems};

/// The record under construction, one entry per canonical message so far.
/// Each method notes the client item at `index` right after it was folded
/// into the last of `messages`.
#[derive(Default)]
pub(super) struct ItemOrder {
    turns: Vec<ResponsesTurnItems>,
    /// How many `reasoning_details` of the last message are noted.
    noted_details: usize,
}

impl ItemOrder {
    /// Note a `message` item.
    pub(super) fn message(&mut self, messages: &[Message], index: usize) {
        self.push(messages, index, ResponsesTurnItemKind::Message);
    }

    /// Note a `function_call_output` item.
    pub(super) fn tool_output(&mut self, messages: &[Message], index: usize, item: &Value) {
        let is_list = item.get("output").is_some_and(Value::is_array);
        self.push(
            messages,
            index,
            ResponsesTurnItemKind::ToolOutput { is_list },
        );
    }

    /// Note a `function_call` item.
    pub(super) fn function_call(&mut self, messages: &[Message], index: usize) {
        let call_id = messages
            .last()
            .and_then(|message| message.tool_calls.as_ref()?.last()?.get("id")?.as_str())
            .unwrap_or("")
            .to_owned();
        self.push(
            messages,
            index,
            ResponsesTurnItemKind::FunctionCall { call_id },
        );
    }

    /// Note a `reasoning` item, unless it added no detail to the message.
    pub(super) fn reasoning(&mut self, messages: &[Message], index: usize, item: &Value) {
        self.open_turns(messages);
        let held = messages.last().map_or(0, |m| m.reasoning_details.len());
        let details = held - self.noted_details;
        if details == 0 {
            return;
        }
        self.noted_details = held;
        let id = item.get("id").and_then(Value::as_str).map(str::to_owned);
        self.push(
            messages,
            index,
            ResponsesTurnItemKind::Reasoning { id, details },
        );
    }

    /// The finished record, without the messages at the ascending indices
    /// `lifted`.
    pub(super) fn without(self, lifted: &[usize]) -> Vec<ResponsesTurnItems> {
        self.turns
            .into_iter()
            .enumerate()
            .filter(|(message, _)| lifted.binary_search(message).is_err())
            .map(|(_, turn)| turn)
            .collect()
    }

    fn push(&mut self, messages: &[Message], index: usize, kind: ResponsesTurnItemKind) {
        self.open_turns(messages);
        if let Some(turn) = self.turns.last_mut() {
            turn.items.push(ResponsesTurnItem { index, kind });
        }
    }

    fn open_turns(&mut self, messages: &[Message]) {
        for message in &messages[self.turns.len()..] {
            self.noted_details = 0;
            self.turns.push(ResponsesTurnItems {
                role: message.role.clone(),
                items: Vec::new(),
            });
        }
    }
}
