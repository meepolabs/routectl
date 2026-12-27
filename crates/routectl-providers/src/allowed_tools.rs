//! A choice that limits a turn to some of its tools, in the format of the body
//! it is sent in.
//!
//! OpenAI's Responses API takes such a list and Gemini takes the names of one
//! that demands a call. Every other format is sent an ordinary choice in its
//! place, chosen before the body is built, so that nothing after it meets a
//! list.

use std::borrow::Cow;
use std::collections::HashSet;

use routectl_core::tool_def::{
    AllowedTools, RESPONSES_HOSTED_WEB_SEARCH_TYPES, holds_freeform_tool, is_hosted_search_tool,
};
use routectl_core::wire_check::EgressKind;
use routectl_core::{ChatRequest, RequestProvenance, ToolDef};
use serde_json::{Map, Value, json};

use crate::withheld_capability::{egress_can_forbid_calls, egress_carries_tool};

/// A request whose list was replaced for one egress.
#[derive(Debug)]
pub struct ListConversion {
    /// The request to build the body from; only its choice differs.
    pub request: ChatRequest,
    /// Whether the new choice says less than the list did.
    #[cfg_attr(
        not(any(
            feature = "anthropic-api",
            feature = "openai-compat",
            feature = "openai-responses"
        )),
        allow(dead_code)
    )]
    is_lossy: bool,
    /// Whether the list demanded a call and allows no tool the body carries.
    pub withholds_call: bool,
}

/// Replace the allowed-tools list of `req` for the body `egress` builds on the
/// wire model `upstream`; `None` when `req` has none or the egress reads the
/// list itself.
pub fn convert_list(
    egress: EgressKind,
    upstream: &str,
    req: &ChatRequest,
) -> Option<ListConversion> {
    let list = AllowedTools::of(req.tool_choice.as_ref()?)?;
    let is_flat = match egress {
        EgressKind::OpenaiResponses => {
            if req.routectl_internal.provenance == RequestProvenance::ResponsesIngress {
                return None;
            }
            true
        }
        EgressKind::Gemini | EgressKind::Local => return None,
        EgressKind::AnthropicApi
        | EgressKind::AnthropicApiMantle
        | EgressKind::BedrockInvoke
        | EgressKind::BedrockConverse
        | EgressKind::OpenaiCompat
        | EgressKind::OpenaiCompatMantle
        | EgressKind::OpenaiResponsesMantle => false,
    };
    let tools = req.tools.as_deref().unwrap_or_default();
    let carries = |td: &ToolDef| egress_carries_tool(egress, upstream, req, td);
    let callable: Vec<&ToolDef> = list.allowed(tools).filter(|td| carries(td)).collect();
    let forced = || the_one_choice(egress, &callable).filter(|_| list.is_required());

    let (choice, is_lossy) = if !list.is_well_formed() || !tools.iter().any(carries) {
        (None, true)
    } else if callable.is_empty() {
        let none = egress_can_forbid_calls(egress).then(|| json!({"type": "none"}));
        (none, true)
    } else if is_flat {
        (Some(flat_list(&list, &callable, req)), false)
    } else if let Some(forced) = forced() {
        (Some(forced), false)
    } else {
        (list.is_required().then(|| json!("required")), true)
    };
    Some(ListConversion {
        request: ChatRequest {
            tool_choice: choice,
            ..req.clone()
        },
        is_lossy,
        withholds_call: list.is_required() && callable.is_empty(),
    })
}

/// `req` as the body of `egress` is built from it: with an ordinary choice
/// where its format has no list of allowed tools. For a caller that must know
/// before the body exists.
#[must_use]
pub fn without_allowed_list<'r>(
    egress: EgressKind,
    upstream: &str,
    req: &'r ChatRequest,
) -> Cow<'r, ChatRequest> {
    convert_list(egress, upstream, req)
        .map_or(Cow::Borrowed(req), |listed| Cow::Owned(listed.request))
}

/// The choice that forces the one tool `callable` amounts to; `None` for
/// several, and for a tool no choice on these formats can name.
fn the_one_choice(egress: EgressKind, callable: &[&ToolDef]) -> Option<Value> {
    let mut choices = callable.iter().map(|td| choice_of(egress, td));
    let first = choices.next()??;
    choices
        .all(|other| other.as_ref() == Some(&first))
        .then_some(first)
}

fn choice_of(egress: EgressKind, td: &ToolDef) -> Option<Value> {
    let name = match td {
        ToolDef::Custom(c) => c.name.as_str(),
        ToolDef::Other(v) if holds_freeform_tool(v) => return None,
        ToolDef::Other(v) if egress == EgressKind::AnthropicApi && is_openai_search(v) => {
            return Some(json!({"type": "web_search"}));
        }
        ToolDef::Other(v) => v.get("name")?.as_str()?,
    };
    Some(json!({"type": "function", "function": {"name": name}}))
}

fn is_openai_search(tool: &Value) -> bool {
    let kind = tool.get("type").and_then(Value::as_str);
    kind.is_some_and(|kind| RESPONSES_HOSTED_WEB_SEARCH_TYPES.contains(&kind))
}

/// What an entry of OpenAI's list says of `tool`, which is a declared tool or
/// a client's own entry.
fn entry_of(tool: &Value) -> Value {
    let members = ["type", "name", "server_label"].into_iter();
    let held = members.filter_map(|key| Some((key.to_owned(), tool.get(key)?.clone())));
    Value::Object(held.collect::<Map<_, _>>())
}

fn is_mcp(tool: &Value) -> bool {
    tool.get("type").is_some_and(|kind| kind == "mcp")
}

/// Whether `entry` allows one tool of an MCP server, not the whole server.
fn names_server_tool(entry: &Value) -> bool {
    is_mcp(entry) && entry.get("name").is_some_and(|name| !name.is_null())
}

/// OpenAI's own form of `list`, which allows `callable`.
fn flat_list(list: &AllowedTools<'_>, callable: &[&ToolDef], req: &ChatRequest) -> Value {
    let is_search_converted =
        req.routectl_internal.provenance == RequestProvenance::AnthropicIngress;
    let mut written: HashSet<Value> = HashSet::new();
    let mut entries: Vec<Value> = Vec::new();
    let mut push = |entry: Value| {
        if written.insert(entry.clone()) {
            entries.push(entry);
        }
    };
    for td in callable {
        match td {
            ToolDef::Custom(c) => push(json!({"type": "function", "name": c.name})),
            ToolDef::Other(v) if is_hosted_search_tool(v) && is_search_converted => {
                push(json!({"type": "web_search"}));
            }
            ToolDef::Other(v) if is_mcp(v) => {
                for entry in list.entries_for(td) {
                    let is_one_tool = names_server_tool(entry);
                    push(entry_of(if is_one_tool { entry } else { v }));
                }
            }
            ToolDef::Other(v) => push(entry_of(v)),
        }
    }
    let mode = if list.is_required() {
        "required"
    } else {
        "auto"
    };
    json!({"type": "allowed_tools", "mode": mode, "tools": entries})
}

#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-compat",
    feature = "openai-responses"
))]
impl ListConversion {
    /// Declare the edit under `site` and, where no choice is left, record the
    /// forced choice as withheld. Returns whether the lane has a loss to count.
    pub fn account(&self, site: routectl_core::wire_check::EditSite) -> bool {
        use routectl_core::wire_check::EditKind;

        let kind = if self.request.tool_choice.is_some() {
            EditKind::Rewrite
        } else {
            crate::withheld_capability::report_choice_withheld(&self.request);
            EditKind::Remove
        };
        if let Some(tap) = crate::wire_declare::tap(&self.request) {
            crate::wire_declare::declare(tap, site, "/tool_choice", kind);
        }
        self.is_lossy
    }
}
