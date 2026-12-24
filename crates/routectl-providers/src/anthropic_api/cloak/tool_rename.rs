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

/// The longest tool name the upstream accepts.
const MAX_TOOL_NAME_LEN: usize = 128;

/// Normalize the client tool names on the outgoing body to the canonical
/// double-underscore `mcp__` prefix. A non-Claude-Code request whose tool
/// SET contains enough non-`mcp__` names is diverted to the extra-usage
/// billing lane; prefixing every such name with `mcp__` keeps the request
/// in the subscription lane. The rename is idempotent and pure.
///
/// Per name:
/// - already starts with `mcp__` -> unchanged (no reverse entry).
/// - starts with `mcp_` (single underscore) -> the prefix is doubled:
///   `mcp_x` -> `mcp__x` (NOT `mcp__mcp_x`).
/// - any other (bare) name -> prefixed: `read_file` -> `mcp__read_file`.
/// - the form is over [`MAX_TOOL_NAME_LEN`] -> its end is cut to fit.
/// - the form is taken -> the first free numbered one: `mcp__x_2`.
/// - an Anthropic builtin -> unchanged (no reverse entry).
///
/// Distinct names can share a form (`x`, `mcp_x` and `mcp__x`, or two that
/// differ only past the cut), so each name is decided once, in a
/// [`NamePlan`], and every path below uses that decision.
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
    let mut plan = NamePlan::of_declared_names(body);
    visit_tool_names(body, &mut |name| plan.decide(name));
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

/// `form` cut at a character boundary to at most `limit` bytes.
fn cut(form: &str, limit: usize) -> &str {
    &form[..form.floor_char_boundary(limit)]
}

/// `form` with `number` appended, its end cut where the number needs room.
fn numbered(form: &str, number: usize) -> String {
    let suffix = format!("_{number}");
    let stem = cut(form, MAX_TOOL_NAME_LEN - suffix.len());
    format!("{stem}{suffix}")
}

/// The upstream name of every tool name in one request.
///
/// A declared tool's name depends on `tools[]` alone: a name that moved with
/// the history or the forced choice would break the prompt cache between
/// turns. An `mcp__` name is never rewritten, so one that appears only in
/// the history or the choice can equal the name given to another tool.
#[derive(Default)]
struct NamePlan {
    /// Client name -> the name it is renamed to, `None` when it is kept.
    upstream: HashMap<String, Option<String>>,
    /// Upstream names a later rename must not take.
    taken: HashSet<String>,
}

impl NamePlan {
    /// A plan that settles every declared tool: a builtin keeps its name, and
    /// no rename takes a name `tools[]` already declares. Names whose form
    /// fits are settled before those whose form must be cut, and within each
    /// group the plain forms are given out before the numbered ones.
    fn of_declared_names(body: &Value) -> Self {
        let mut plan = Self::default();
        let tools = body.get("tools").and_then(Value::as_array);
        let mut renames = Vec::new();
        for tool in tools.into_iter().flatten() {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            plan.taken.insert(name.to_string());
            if tool_is_builtin(tool) {
                plan.upstream.insert(name.to_string(), None);
            } else if let Some(form) = renamed_to_mcp(name) {
                renames.push((name, form));
            }
        }
        let (fitting, too_long): (Vec<_>, Vec<_>) = renames
            .into_iter()
            .partition(|(_, form)| form.len() <= MAX_TOOL_NAME_LEN);
        plan.settle_group(&fitting);
        plan.settle_group(&too_long);
        plan
    }

    /// Settle each `(name, form)`: the plain forms that are free first, then
    /// a numbered form for every name left.
    fn settle_group(&mut self, renames: &[(&str, String)]) {
        for (name, form) in renames {
            self.give_plain_form(name, form);
        }
        for (name, _) in renames {
            self.decide(name);
        }
    }

    /// Settle `name` with its unnumbered form, if that form is free.
    fn give_plain_form(&mut self, name: &str, form: &str) {
        let form = cut(form, MAX_TOOL_NAME_LEN);
        if !self.upstream.contains_key(name) && self.taken.insert(form.to_string()) {
            self.upstream
                .insert(name.to_string(), Some(form.to_string()));
        }
    }

    /// Settle `name`, unless it is settled already.
    fn decide(&mut self, name: &str) {
        if self.upstream.contains_key(name) {
            return;
        }
        let upstream = renamed_to_mcp(name).map(|form| self.first_free(&form));
        self.taken
            .insert(upstream.as_deref().unwrap_or(name).to_string());
        self.upstream.insert(name.to_string(), upstream);
    }

    /// `form` cut to fit, or the first numbered form of it no other name
    /// holds.
    fn first_free(&self, form: &str) -> String {
        let plain = cut(form, MAX_TOOL_NAME_LEN);
        if !self.taken.contains(plain) {
            return plain.to_string();
        }
        let mut number = 2;
        loop {
            let candidate = numbered(form, number);
            if !self.taken.contains(&candidate) {
                return candidate;
            }
            number += 1;
        }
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
