//! Streamed tool-call identity on the OpenAI Chat wire: a call's `id`,
//! `type` and `function.name` go out once per `(choice index, tool call
//! index)` slot. OpenAI's own stream names them on the first delta only, and
//! the openai-python SDK appends every later string it sees for the same
//! index, so a repeated id or name reaches the client doubled. Egress lanes
//! may repeat identity on every canonical delta; this strips the copies at
//! the one renderer whose clients append.

use std::collections::HashMap;

use routectl_core::{ChatChunk, Error, Result};
use serde_json::{Map, Value};

/// Highest tool call index (exclusive) a slot may key on, matching the cap
/// the Anthropic and Responses stream renderers apply.
pub(super) const MAX_TOOL_CALL_INDEX: u64 = 4096;

/// Most slots one stream may hold across all choices.
pub(super) const MAX_IDENTITY_SLOTS: usize = 4096;

#[derive(Debug, Clone, Copy)]
enum Field {
    Id,
    Type,
    Name,
}

const FIELDS: [Field; 3] = [Field::Id, Field::Type, Field::Name];

impl Field {
    const fn key(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Type => "type",
            Self::Name => "name",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Type => "type",
            Self::Name => "function.name",
        }
    }

    fn container(self, call: &mut Map<String, Value>) -> Option<&mut Map<String, Value>> {
        match self {
            Self::Id | Self::Type => Some(call),
            Self::Name => call.get_mut("function").and_then(Value::as_object_mut),
        }
    }

    fn sighted(self, call: &Map<String, Value>) -> bool {
        let container = match self {
            Self::Id | Self::Type => Some(call),
            Self::Name => call.get("function").and_then(Value::as_object),
        };
        container
            .and_then(|c| c.get(self.key()))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    }
}

#[derive(Debug, Default)]
struct SlotIdentity {
    id: Option<String>,
    kind: Option<String>,
    name: Option<String>,
}

impl SlotIdentity {
    const fn held_mut(&mut self, field: Field) -> &mut Option<String> {
        match field {
            Field::Id => &mut self.id,
            Field::Type => &mut self.kind,
            Field::Name => &mut self.name,
        }
    }
}

/// The identity each slot of one stream has already sent.
#[derive(Debug, Default)]
pub(super) struct ToolCallIdentity {
    slots: HashMap<(u32, u32), SlotIdentity>,
}

impl ToolCallIdentity {
    /// Remove from `chunk` every identity field its slot already sent.
    ///
    /// A field is kept on its first non-empty sighting; an empty or absent
    /// value leaves the slot waiting. A later equal copy is removed (the key,
    /// never an empty string, which the client would append). `index` and
    /// `function.arguments` always pass. Errors, ending the stream, on a
    /// later different value, on an identity-bearing entry whose `index` is
    /// missing, not a non-negative integer, or at or past
    /// [`MAX_TOOL_CALL_INDEX`], and on a new slot past [`MAX_IDENTITY_SLOTS`].
    pub(super) fn emit_once(&mut self, chunk: &mut ChatChunk) -> Result<()> {
        for choice in &mut chunk.choices {
            let choice_index = choice.index;
            let Some(calls) = choice.delta.tool_calls.as_mut() else {
                continue;
            };
            for call in calls.iter_mut() {
                if let Some(call) = call.as_object_mut() {
                    self.apply_call(choice_index, call)?;
                }
            }
        }
        Ok(())
    }

    fn apply_call(&mut self, choice_index: u32, call: &mut Map<String, Value>) -> Result<()> {
        if !FIELDS.iter().any(|field| field.sighted(call)) {
            return Ok(());
        }
        let key = (choice_index, tool_index(call)?);
        let slot = self.slot_mut(key)?;
        for field in FIELDS {
            apply_field(field, call, slot, key)?;
        }
        Ok(())
    }

    fn slot_mut(&mut self, key: (u32, u32)) -> Result<&mut SlotIdentity> {
        if !self.slots.contains_key(&key) && self.slots.len() >= MAX_IDENTITY_SLOTS {
            return Err(Error::Streaming(format!(
                "openai ingress: more than {MAX_IDENTITY_SLOTS} streamed tool calls in one response"
            )));
        }
        Ok(self.slots.entry(key).or_default())
    }
}

fn tool_index(call: &Map<String, Value>) -> Result<u32> {
    call.get("index")
        .and_then(Value::as_u64)
        .filter(|index| *index < MAX_TOOL_CALL_INDEX)
        .and_then(|index| u32::try_from(index).ok())
        .ok_or_else(|| {
            Error::Streaming(format!(
                "openai ingress: streamed tool call has no index below {MAX_TOOL_CALL_INDEX}"
            ))
        })
}

fn apply_field(
    field: Field,
    call: &mut Map<String, Value>,
    slot: &mut SlotIdentity,
    (choice, index): (u32, u32),
) -> Result<()> {
    let Some(container) = field.container(call) else {
        return Ok(());
    };
    let Some(seen) = container
        .get(field.key())
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let held = slot.held_mut(field);
    match held {
        None => *held = Some(seen.to_owned()),
        Some(sent) if sent == seen => {
            container.remove(field.key());
        }
        Some(_) => {
            return Err(Error::Streaming(format!(
                "openai ingress: streamed tool call {} changed within one call \
                 (choice {choice}, index {index})",
                field.label()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "openai_tool_identity_tests.rs"]
mod tests;
