//! Leaving a hosted web search out of a turn that runs without it.
//!
//! The chain filter does it before sending, on a target known to refuse the
//! search; the learning engine does it after a refusal, and learns the refusal
//! only when the retry succeeds. Both decide by the same reading of what the
//! client's request needs ([`crate::feature_keys::SearchNeed`]): a search the
//! client requires, or one that is all the request offers, is never left out.
//! That depends on the request, so the key is no row of the key-only strip
//! table ([`crate::capability_strip`]).

use routectl_core::tool_def::{declares_tools, is_hosted_search_tool, is_hosted_search_type};
use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{ChatRequest, ResponsesPassthroughItem, ToolDef};
use serde_json::{Value, json};

use super::edit_declare::{declare, fidelity_dialect};
use super::{DispatchTarget, Router};
use crate::capability_strip::tool_choice_is_mandatory;
use crate::feature_keys::{
    SearchDelivery, SearchNeed, hosted_search_keys, is_hosted_search, names_search,
};

/// Whether `key` is the capability key of a hosted web search tool.
pub(super) fn names_a_search_key(key: &str) -> bool {
    is_hosted_search_type(key)
}

/// Whether the attempt `req` requires its hosted web search. An earlier strip
/// can leave a choice only search can answer, on a request that did not.
pub(super) fn requires_search(target: &DispatchTarget, req: &ChatRequest) -> bool {
    target.wire().search_need(req) == Some(SearchNeed::Required)
}

/// The keys of the hosted web search tools of the client's `req` that `target`
/// is sent.
pub(super) fn sent_search_keys(target: &DispatchTarget, req: &ChatRequest) -> Vec<String> {
    hosted_search_keys(req)
        .into_iter()
        .filter(|key| target.search_delivery(req, key) == Some(SearchDelivery::Sent))
        .map(str::to_string)
        .collect()
}

impl Router {
    /// The keys of the hosted web search tools of the client's `req` whose
    /// refusal on `target` is answered by leaving them out.
    pub(super) fn removable_search_keys(
        &self,
        target: &DispatchTarget,
        req: &ChatRequest,
    ) -> Vec<String> {
        hosted_search_keys(req)
            .into_iter()
            .filter(|key| self.may_leave_out_search(target, req, key))
            .map(str::to_string)
            .collect()
    }
}

/// Remove every hosted web search tool of `req`, wherever the client declared
/// it, and every entry of an allowed-tools choice that names one. A list left
/// empty allowed nothing else, so calls are then forbidden; a request left
/// with no tool drops a choice that demands none. Returns whether a tool was
/// removed.
pub(super) fn leave_out_search(req: &mut ChatRequest) -> bool {
    let tools = req.tools.as_deref().unwrap_or_default();
    if !tools.iter().any(is_hosted_search) {
        return false;
    }
    let slots = flat_search_slots(req);
    if let Some(choice) = req.tool_choice.as_ref() {
        req.tool_choice = Some(choice_without_search(choice, tools));
    }
    if let Some(tools) = req.tools.as_mut() {
        tools.retain(|td| !is_hosted_search(td));
    }
    if req.tools.as_ref().is_some_and(Vec::is_empty) {
        req.tools = None;
    }
    // A Responses target is sent these as the client wrote them.
    let internal = &mut req.routectl_internal;
    for container in &mut internal.responses_namespaces.containers {
        drop_search_members(&mut container.raw);
        container.index -= slots.iter().filter(|slot| **slot < container.index).count();
    }
    let past_items = internal.responses_input_passthrough.iter_mut();
    for past in past_items.filter(|past| declares_more_tools(past)) {
        drop_search_members(&mut past.item);
    }
    if !declares_tools(req) && !tool_choice_is_mandatory(req.tool_choice.as_ref()) {
        req.tool_choice = None;
    }
    true
}

/// Whether a preserved input item declares tools; the `tools` of any other are
/// part of the conversation so far.
fn declares_more_tools(past: &ResponsesPassthroughItem) -> bool {
    past.item["type"] == "additional_tools"
}

/// Remove the hosted web search tools from the `tools` of `declared`, and of
/// any namespace container inside it.
fn drop_search_members(declared: &mut Value) {
    if let Some(members) = declared.get_mut("tools").and_then(Value::as_array_mut) {
        members.retain(|member| !is_hosted_search_tool(member));
        members.iter_mut().for_each(drop_search_members);
    }
}

fn choice_without_search(choice: &Value, tools: &[ToolDef]) -> Value {
    let mut kept = choice.clone();
    if choice["type"] != "allowed_tools" {
        return kept;
    }
    let list = if choice.get("allowed_tools").is_some() {
        "/allowed_tools/tools"
    } else {
        "/tools"
    };
    let Some(entries) = kept.pointer_mut(list).and_then(Value::as_array_mut) else {
        return kept;
    };
    let allowed = entries.len();
    entries.retain(|entry| !names_search(entry, tools));
    if entries.is_empty() && allowed > 0 {
        return json!("none");
    }
    kept
}

/// [`leave_out_search`], declaring each removal under `site` where the
/// client's own body holds it, on a target that shares the client's format.
pub(super) fn leave_out_and_declare(
    target: &DispatchTarget,
    req: &mut ChatRequest,
    site: EditSite,
) -> bool {
    let removed = fidelity_dialect(target, req).map(|_| search_pointers(req));
    let choice = req.tool_choice.clone();
    if !leave_out_search(req) {
        return false;
    }
    if let Some(removed) = removed {
        for pointer in removed {
            declare(req, site, pointer, EditKind::Remove);
        }
        if req.tool_choice != choice {
            let kind = if req.tool_choice.is_some() {
                EditKind::Rewrite
            } else {
                EditKind::Remove
            };
            declare(req, site, "/tool_choice", kind);
        }
    }
    true
}

/// Where the client's body declares each hosted web search tool of `req`.
fn search_pointers(req: &ChatRequest) -> Vec<String> {
    let internal = &req.routectl_internal;
    let flat = flat_search_slots(req).into_iter();
    let mut pointers: Vec<String> = flat.map(|slot| format!("/tools/{slot}")).collect();
    for container in &internal.responses_namespaces.containers {
        push_member_pointers(
            &format!("/tools/{}", container.index),
            &container.raw,
            &mut pointers,
        );
    }
    for (rank, past) in internal.responses_input_passthrough.iter().enumerate() {
        if !declares_more_tools(past) {
            continue;
        }
        let at = past.modeled_prefix + rank;
        push_member_pointers(&format!("/input/{at}"), &past.item, &mut pointers);
    }
    pointers
}

fn push_member_pointers(parent: &str, declared: &Value, pointers: &mut Vec<String>) {
    let members = declared.get("tools").and_then(Value::as_array);
    for (at, member) in members.into_iter().flatten().enumerate() {
        let pointer = format!("{parent}/tools/{at}");
        if is_hosted_search_tool(member) {
            pointers.push(pointer);
        } else {
            push_member_pointers(&pointer, member, pointers);
        }
    }
}

/// The place in the client's top-level `tools` of each hosted web search tool
/// declared there directly.
///
/// `req.tools` also lists the members of namespace containers, which have no
/// place of their own, and no longer lists a tool an earlier edit removed.
fn flat_search_slots(req: &ChatRequest) -> Vec<usize> {
    let namespaces = &req.routectl_internal.responses_namespaces;
    let edits = &req.routectl_internal.declared_edits;
    let is_taken = |slot: &usize| {
        namespaces.containers.iter().any(|c| c.index == *slot)
            || edits.iter().any(|edit| {
                edit.kind() == EditKind::Remove && edit.path() == format!("/tools/{slot}")
            })
    };
    let tools = req.tools.as_deref().unwrap_or_default();
    let is_member = |at: usize, td: &ToolDef| match td {
        ToolDef::Custom(c) => namespaces.members.contains_key(&c.name),
        ToolDef::Other(v) => match v.get("name").and_then(Value::as_str) {
            Some(name) => namespaces.members.contains_key(name),
            None => {
                let is_same = |td: &&ToolDef| matches!(td, ToolDef::Other(other) if other == v);
                let occurrence = tools[..at].iter().filter(is_same).count();
                let mut unnamed = namespaces.unnamed_members.iter();
                unnamed.any(|m| m.occurrence == occurrence && m.raw == *v)
            }
        },
    };
    let flat = tools
        .iter()
        .enumerate()
        .filter(|(at, td)| !is_member(*at, td));
    flat.zip((0..).filter(|slot| !is_taken(slot)))
        .filter(|((_, td), _)| is_hosted_search(td))
        .map(|(_, slot)| slot)
        .collect()
}

#[cfg(test)]
#[path = "search_repair_tests.rs"]
mod search_repair_tests;
