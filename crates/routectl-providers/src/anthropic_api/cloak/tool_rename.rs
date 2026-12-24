//! Normalizes tool names to the mcp__ prefix and records the per-request
//! reverse map that restores the client's names on the response.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

/// The single-underscore `mcp_` prefix: a non-Claude-Code tool name shape
/// that, alongside any other non-`mcp__` name, trips the Anthropic
/// subscription billing classifier. Used to detect the prefix-doubling
/// subcase so the result is `mcp__<rest>` rather than `mcp__mcp_<rest>`.
const MCP_SINGLE_PREFIX: &str = "mcp_";

/// The canonical double-underscore prefix the classifier accepts.
const MCP_DOUBLE_PREFIX: &str = "mcp__";

/// Normalize the client tool names on the outgoing body to the canonical
/// double-underscore `mcp__` prefix. A non-Claude-Code request whose tool
/// SET contains enough non-`mcp__` names is diverted to the extra-usage
/// billing lane; prefixing every such name with `mcp__` keeps the request
/// in the subscription lane. The rename is prefix-only (the original name
/// is preserved as the suffix, internal separators untouched), idempotent
/// and pure.
///
/// Per name:
/// - already starts with `mcp__` -> unchanged (no reverse entry).
/// - starts with `mcp_` (single underscore) -> the prefix is doubled:
///   `mcp_x` -> `mcp__x` (NOT `mcp__mcp_x`).
/// - any other (bare) name -> prefixed: `read_file` -> `mcp__read_file`.
///
/// Distinct names can share a form (`x`, `mcp_x` and `mcp__x`), so each name
/// is decided once, in a [`NamePlan`], and every path below uses that
/// decision. A name whose form another name holds keeps its own name, and
/// so does an Anthropic builtin.
///
/// Returns the per-request reverse map (renamed upstream name -> original
/// client name) containing ONLY names actually renamed.
///
/// Paths walked (serde_json `Value`, by path not typed enum, so unknown
/// forward-compat block types are still handled correctly):
/// - `tools[].name`
/// - `tool_choice.name` (when `tool_choice.type == "tool"`)
/// - `messages[].content[]` entries of type `tool_use` (`.name`)
/// - `messages[].content[]` entries of type `tool_reference` (`.tool_name`)
/// - nested `tool_result.content[]` entries of type `tool_reference`
///   (`.tool_name`)
pub(super) fn normalize_tool_names_to_mcp(body: &mut Value) -> HashMap<String, String> {
    let mut plan = NamePlan::reserving_declared_names(body);
    visit_tool_names(body, &mut |name| plan.decide(name));
    if plan.kept_a_name {
        tracing::warn!(
            "cloak tool-name rename skipped: renamed form collides with another \
             tool name in the request"
        );
    }
    visit_tool_names(body, &mut |name| {
        if let Some(Some(upstream)) = plan.upstream.get(name.as_str()) {
            name.clone_from(upstream);
        }
    });
    plan.into_reverse()
}

/// Compute the canonical `mcp__` form of a tool name, or `None` if it
/// already starts with `mcp__` (idempotent: no rename, no reverse entry).
/// A single-underscore `mcp_` prefix is doubled (`mcp_x` -> `mcp__x`); any
/// other (bare) name is prefixed (`read_file` -> `mcp__read_file`).
fn renamed_to_mcp(name: &str) -> Option<String> {
    if name.starts_with(MCP_DOUBLE_PREFIX) {
        return None;
    }
    if let Some(suffix) = name.strip_prefix(MCP_SINGLE_PREFIX) {
        return Some(format!("{MCP_DOUBLE_PREFIX}{suffix}"));
    }
    Some(format!("{MCP_DOUBLE_PREFIX}{name}"))
}

/// The upstream name of every tool name in one request.
///
/// A declared tool's name depends on `tools[]` alone: a name that moved with
/// the history or the forced choice would break the prompt cache between
/// turns. An `mcp__` name is never rewritten, so one that appears only in
/// the history or the choice shares the form of a name decided before it.
#[derive(Default)]
struct NamePlan {
    /// Client name -> the name it is renamed to, `None` when it is kept.
    upstream: HashMap<String, Option<String>>,
    /// Upstream names a later rename must not take.
    taken: HashSet<String>,
    /// Some name was kept because its form was taken.
    kept_a_name: bool,
}

impl NamePlan {
    /// A plan in which every builtin keeps its name and no rename can take a
    /// name `tools[]` already declares.
    fn reserving_declared_names(body: &Value) -> Self {
        let mut plan = Self::default();
        let tools = body.get("tools").and_then(Value::as_array);
        for tool in tools.into_iter().flatten() {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            plan.taken.insert(name.to_string());
            if tool_is_builtin(tool) {
                plan.upstream.insert(name.to_string(), None);
            }
        }
        plan
    }

    /// Settle `name`, unless it is settled already.
    fn decide(&mut self, name: &str) {
        if self.upstream.contains_key(name) {
            return;
        }
        let upstream = match renamed_to_mcp(name) {
            None => {
                self.taken.insert(name.to_string());
                None
            }
            Some(form) if self.taken.insert(form.clone()) => Some(form),
            Some(_) => {
                self.kept_a_name = true;
                None
            }
        };
        self.upstream.insert(name.to_string(), upstream);
    }

    fn into_reverse(self) -> HashMap<String, String> {
        self.upstream
            .into_iter()
            .filter_map(|(client, upstream)| Some((upstream?, client)))
            .collect()
    }
}

/// True for an Anthropic native builtin tool (web_search, bash, ...): an
/// object with a non-empty `"type"` other than `"custom"`.
fn tool_is_builtin(tool: &Value) -> bool {
    tool.get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.is_empty() && t != "custom")
}

/// Visit every tool name on the body: `tools[]` in order, then the message
/// history, then the forced `tool_choice`. The order decides which name gets
/// a shared form, so the choice, which a client changes freely between
/// turns, comes last.
fn visit_tool_names(body: &mut Value, visit: &mut impl FnMut(&mut String)) {
    for tool in elements_mut(body, "tools") {
        visit_field(tool, "name", visit);
    }
    for message in elements_mut(body, "messages") {
        for part in elements_mut(message, "content") {
            visit_content_part(part, visit);
        }
    }
    if let Some(choice) = body.get_mut("tool_choice")
        && choice.get("type").and_then(Value::as_str) == Some("tool")
    {
        visit_field(choice, "name", visit);
    }
}

/// Visit the names in a single `messages[].content[]` entry by its `type`:
/// `tool_use` -> `.name`; `tool_reference` -> `.tool_name`;
/// `tool_result` -> its nested `content[]` `tool_reference`s.
fn visit_content_part(part: &mut Value, visit: &mut impl FnMut(&mut String)) {
    match part.get("type").and_then(Value::as_str) {
        Some("tool_use") => visit_field(part, "name", visit),
        Some("tool_reference") => visit_field(part, "tool_name", visit),
        Some("tool_result") => {
            for nested in elements_mut(part, "content") {
                if nested.get("type").and_then(Value::as_str) == Some("tool_reference") {
                    visit_field(nested, "tool_name", visit);
                }
            }
        }
        _ => {}
    }
}

fn elements_mut<'a>(value: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> {
    value
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

fn visit_field(value: &mut Value, field: &str, visit: &mut impl FnMut(&mut String)) {
    if let Some(Value::String(name)) = value.get_mut(field) {
        visit(name);
    }
}
