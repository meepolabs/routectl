//! Emission of carried members onto the openai-compat wire body.
//!
//! Canonical serialization skips every node's `extras`, so the serialized
//! `messages` array this egress starts from holds typed members only. When
//! the request speaks this wire's dialect, [`emit`] merges each message's and
//! each typed content part's carried members back onto the slot that node
//! serialized to. Typed and routectl-managed names stay reserved even when
//! the typed value is absent, and a member the slot already has is never
//! replaced. A request with no carried member is left byte-for-byte as
//! serialized.
//!
//! A tool declared in the Anthropic form has no such slot: it is sent as a
//! Chat function, and [`withhold_unsent_tool_members`] accounts for what that
//! leaves out.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use routectl_core::wire_check::{EditKind, EditSite, EgressKind, forwards_unknowns};
use routectl_core::{ChatRequest, ContentPart, CustomTool, Message, MessageContent, ToolDef};

use crate::managed_keys::{CarriedMember, ForeignDialectExtraTally};

/// Message members a reasoning dialect writes itself, reserved beside the
/// members `Message` types.
const DIALECT_MESSAGE_KEYS: [&str; 1] = ["reasoning_content"];

/// Whether `req`'s carried members may reach this wire: a library caller's,
/// or a Chat Completions client's. The Mantle lane sends the same dialect,
/// so the direct kind decides for both.
pub(super) fn emits_carriers(req: &ChatRequest) -> bool {
    forwards_unknowns(req.routectl_internal.provenance, EgressKind::OpenaiCompat)
}

/// Note in `tally`, and declare removed at the client's own tool index, each
/// tool member the Chat function shape has no slot for and
/// [`crate::managed_keys::withhold_carried_members`] does not account for: a
/// `defer_loading` hint, and, when this wire speaks the request's dialect,
/// every unmodeled member of a tool that was not declared as a Chat function.
/// A name that is not token-shaped is counted but left undeclared.
pub(super) fn withhold_unsent_tool_members(
    req: &ChatRequest,
    tally: &mut ForeignDialectExtraTally,
) {
    let tap = crate::wire_declare::tap(req);
    let same_dialect = emits_carriers(req);
    let mut unsent = BTreeSet::new();
    for (index, tool) in req.tools.iter().flatten().enumerate() {
        let ToolDef::Custom(custom) = tool else {
            continue;
        };
        for key in unsent_members(custom, same_dialect) {
            unsent.insert(CarriedMember {
                parent: "/tools/*",
                key,
            });
            if let Some(tap) = tap
                && let Some(path) =
                    crate::wire_declare::member_pointer(&format!("/tools/{index}"), key)
            {
                crate::wire_declare::declare(
                    tap,
                    EditSite::ManagedExtrasStrip,
                    path,
                    EditKind::Remove,
                );
            }
        }
    }
    tally.record_carried(&unsent);
}

fn unsent_members(custom: &CustomTool, same_dialect: bool) -> impl Iterator<Item = &str> {
    let hint = custom.defer_loading.map(|_| "defer_loading");
    custom
        .forwardable_extras()
        .filter(move |_| same_dialect)
        .map(|(key, _)| key.as_str())
        .chain(hint)
}

/// Merge the carried members of each of `messages` onto its serialized slot
/// in `slots`, the array `messages` serialized to, element for element.
pub(super) fn emit(slots: &mut Value, messages: &[Message]) {
    let Some(slots) = slots.as_array_mut() else {
        return;
    };
    for (slot, message) in slots.iter_mut().zip(messages) {
        if let Some(members) = slot.as_object_mut() {
            emit_message(members, message);
        }
    }
}

fn emit_message(members: &mut Map<String, Value>, message: &Message) {
    merge_members(
        members,
        message
            .forwardable_extras()
            .filter(|(key, _)| !DIALECT_MESSAGE_KEYS.contains(&key.as_str())),
    );
    let (MessageContent::Parts(parts), Some(Value::Array(part_slots))) =
        (&message.content, members.get_mut("content"))
    else {
        return;
    };
    for (part_slot, part) in part_slots.iter_mut().zip(parts) {
        if let (ContentPart::Known(known), Some(part_members)) = (part, part_slot.as_object_mut()) {
            merge_members(part_members, known.forwardable_extras());
        }
    }
}

fn merge_members<'a>(
    target: &mut Map<String, Value>,
    members: impl Iterator<Item = (&'a String, &'a Value)>,
) {
    for (key, value) in members {
        target.entry(key.clone()).or_insert_with(|| value.clone());
    }
}

#[cfg(test)]
#[path = "carriers_tests.rs"]
mod tests;
