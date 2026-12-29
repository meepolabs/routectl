//! Typed tool definitions on the request.
//!
//! The hub stores a tool def in one of two shapes:
//!
//! - `ToolDef::Custom(CustomTool)` -- a function the caller executes, in
//!   one canonical form with first-class `cache_control`, `defer_loading`,
//!   and `strict`. Every wire spelling of such a function lands here: the
//!   Anthropic custom tool, the OpenAI Chat function (`{type: "function",
//!   function: {...}}`, lifted by the `ToolDef` deserializer for every
//!   caller), and the flat OpenAI Responses function (`{type: "function",
//!   name, ...}`, lifted at the Responses ingress through
//!   `CustomTool::from_responses_function`). A lifted Chat function keeps
//!   its unmodeled members (function-level in `extras`, tool-level in
//!   [`ChatFunctionForm`]) for the Chat egress to send back. The Responses
//!   egress decides which replayed inline declarations already declare a
//!   canonical function through `CustomTool::responses_function_name`, the
//!   allocation-free predicate that normalization is built on.
//! - `ToolDef::Other(Value)` -- a tool kind routectl does not model:
//!   Anthropic built-in tools (`bash_*`, `code_execution_*`,
//!   `web_search_*`), server-side and hosted tools, namespace containers,
//!   the Responses freeform `custom` tool, the OpenAI Chat freeform tool
//!   (`{type: "custom", custom: {name, ...}}`), and future shapes, kept
//!   verbatim. The Anthropic and Bedrock-Invoke egresses re-emit this Value
//!   as-is for an Anthropic client or a library caller and leave it out for
//!   any other; OpenAI-compat egress drops with a `tracing::warn!`. A
//!   freeform tool ([`is_freeform_tool`]) differs: the OpenAI-compat egress
//!   sends the nested form a Chat client or library caller declared, the
//!   OpenAI Responses egress sends a Responses client's (except to Bedrock
//!   Mantle), and it is left out everywhere else ([`FreeformLoss`]).
//!
//! Discrimination on the wire: the `type` field decides. Absent or
//! `"custom"` -> `Custom`, except that a Chat freeform tool -> `Other`.
//! `"function"` with a nested `function` object
//! carrying a string `name` -> `Custom`. Anything else -> `Other`, value
//! unchanged. This avoids `name`-based heuristics that would falsely absorb
//! builtin tools (which also carry `name`) into the typed variant. A legacy
//! bare-function element (`{function: {name, ...}}`, no `type`, no
//! top-level `name`) is lifted into `Custom` rather than failing on the
//! missing `name`.

use std::cell::LazyCell;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::ChatRequest;
use crate::cache_control::CacheControl;
use crate::member_slots::take_members_outside;

/// Tool definition variants. See module docs.
#[derive(Debug, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "a request holds a handful of tools, nearly all Custom; boxing the common variant \
              costs an allocation per tool to save bytes on the rare Other"
)]
pub enum ToolDef {
    /// A caller-executed function, whichever wire form declared it: an
    /// Anthropic custom tool, an OpenAI Chat function, or a flat Responses
    /// function.
    Custom(CustomTool),
    /// A tool kind routectl does not model (Anthropic built-in tools,
    /// server-side and hosted tools, future wire shapes); never a Chat
    /// function.
    /// Preserved verbatim through Anthropic / Bedrock-Invoke egresses for an
    /// Anthropic client or a library caller (except the OpenAI Responses
    /// hosted-MCP and hosted web search tools and a freeform tool, which they
    /// withhold);
    /// OpenAI-compat egresses drop with a warn, except the Chat freeform
    /// tool of a request in their own dialect.
    Other(Value),
}

/// Anthropic-shape custom tool. `input_schema` defaults to an empty
/// object schema so a minimal `{name}` tool round-trips.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomTool {
    /// Tool name the model calls.
    pub name: String,
    /// Human-readable tool description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema for the tool's input arguments. `inputSchema` (the
    /// MCP / Agent SDK spelling) is accepted on the wire as an exact
    /// alias; carrying both spellings on one tool is a duplicate-field
    /// error. Always serialized as `input_schema`.
    #[serde(default = "empty_object_schema", alias = "inputSchema")]
    pub input_schema: Value,
    /// Optional cache breakpoint marker on this tool definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    /// Anthropic deferred-loading hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// Strict schema-adherence flag (OpenAI structured tools).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
    /// Optional `type` discriminant. Anthropic accepts `"custom"` or
    /// absence; we round-trip whichever the wire used.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub type_tag: Option<String>,
    /// Unmodeled wire members of this node, filled by the `ToolDef`
    /// deserializer for a same-dialect egress to re-emit; for a lifted Chat
    /// function, the members of its `function` object. Never written by
    /// canonical serialization, and never filled by `CustomTool`'s own
    /// `Deserialize`.
    #[serde(skip)]
    pub extras: Map<String, Value>,
    /// The OpenAI Chat function form this tool was declared in, filled by
    /// the `ToolDef` deserializer; `None` for every other form. The
    /// function object's own unmodeled members ride `extras`.
    #[serde(skip)]
    pub chat_function: Option<ChatFunctionForm>,
}

/// What a Chat egress needs beyond a [`CustomTool`]'s typed fields to send
/// back the `{type: "function", function: {...}}` value a client declared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatFunctionForm {
    /// Members of the tool object other than `type`, `function`, and a
    /// `cache_control` that fills the typed slot.
    pub outer: Map<String, Value>,
    /// True when the client's `function` object had no `parameters`;
    /// `input_schema` then holds the empty object schema.
    pub parameters_omitted: bool,
}

/// Wire member names [`CustomTool`] models, its `inputSchema` alias
/// included. Every other member of a custom tool object is an extra.
pub(crate) const CUSTOM_TOOL_MEMBERS: [&str; 8] = [
    "name",
    "description",
    "input_schema",
    "inputSchema",
    "cache_control",
    "defer_loading",
    "strict",
    "type",
];

fn empty_object_schema() -> Value {
    serde_json::json!({"type": "object", "properties": {}})
}

impl CustomTool {
    /// The JSON Schema declared for the tool's arguments; `None` when a Chat
    /// client's function declared no `parameters`.
    pub fn declared_parameters(&self) -> Option<&Value> {
        let omitted = self
            .chat_function
            .as_ref()
            .is_some_and(|form| form.parameters_omitted);
        (!omitted).then_some(&self.input_schema)
    }

    /// The members of a lifted Chat function's `function` object the lift
    /// did not type; empty for every other form.
    pub fn chat_function_members(&self) -> impl Iterator<Item = (&String, &Value)> {
        let is_chat_function = self.chat_function.is_some();
        self.extras.iter().filter(move |_| is_chat_function)
    }

    /// The members of a lifted Chat function's tool object beside `type`
    /// and `function` the lift did not type; empty for every other form.
    pub fn chat_tool_members(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.chat_function.iter().flat_map(|form| form.outer.iter())
    }

    /// The Chat Completions tool value of a lifted Chat function, as the
    /// client declared it: `None` unless [`Self::chat_function`] is set.
    /// Typed members win a name clash with a carried one. The cache marker
    /// is not part of it: no Chat wire carries one.
    pub fn chat_function_value(&self) -> Option<Value> {
        let form = self.chat_function.as_ref()?;
        let mut func = Map::new();
        func.insert("name".into(), Value::String(self.name.clone()));
        if let Some(description) = &self.description {
            func.insert("description".into(), Value::String(description.clone()));
        }
        if let Some(parameters) = self.declared_parameters() {
            func.insert("parameters".into(), parameters.clone());
        }
        if let Some(strict) = self.strict {
            func.insert("strict".into(), Value::Bool(strict));
        }
        for (key, value) in &self.extras {
            func.entry(key.clone()).or_insert_with(|| value.clone());
        }
        let mut tool = Map::new();
        tool.insert("type".into(), Value::String("function".into()));
        tool.insert("function".into(), Value::Object(func));
        for (key, value) in &form.outer {
            tool.entry(key.clone()).or_insert_with(|| value.clone());
        }
        Some(Value::Object(tool))
    }

    /// If `v` is a flat OpenAI Responses function declaration (`{type:
    /// "function", name, description?, parameters?, strict?}`), normalize it
    /// into a canonical `CustomTool`: `parameters` becomes `input_schema`
    /// (defaulting to an empty object schema) and every member outside
    /// [`RESPONSES_FUNCTION_MEMBERS`] lands in `extras`, for a Responses
    /// egress to send back. Returns `None` for any other `type`, a missing or non-string
    /// `name`, or a present field whose value does not fit its canonical
    /// type (e.g. a numeric `description`).
    ///
    /// Accepts exactly the values [`CustomTool::responses_function_name`]
    /// accepts, so the Responses ingress (admission into `req.tools`) and the
    /// Responses egress (duplicate suppression against a replayed inline
    /// declaration) agree on which raw declarations count as functions.
    pub fn from_responses_function(v: &Value) -> Option<Self> {
        let name = Self::responses_function_name(v)?;
        let field = |key: &str| v.get(key).filter(|f| !f.is_null());
        Some(Self {
            name: name.to_owned(),
            description: field("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            input_schema: v
                .get("parameters")
                .cloned()
                .unwrap_or_else(empty_object_schema),
            cache_control: None,
            defer_loading: None,
            strict: field("strict").and_then(Value::as_bool),
            type_tag: None,
            extras: responses_function_extras(v),
            chat_function: None,
        })
    }

    /// The name of `v` if [`CustomTool::from_responses_function`] would
    /// accept it, borrowed from `v` itself; `None` exactly when that
    /// normalization returns `None`. Accepted shape: `type` is the string
    /// `"function"`, `name` is a string, `parameters` is any JSON value (the
    /// canonical schema is an untyped `Value`, and JSON Schema admits boolean
    /// schemas), and each of `description` (string) and `strict` (bool) is
    /// absent, `null`, or of that type. Allocates nothing, so a caller that
    /// only needs the name never copies the schema.
    pub fn responses_function_name(v: &Value) -> Option<&str> {
        let obj = v.as_object()?;
        if obj.get("type").and_then(Value::as_str) != Some("function") {
            return None;
        }
        let fits = |key: &str, is_type: fn(&Value) -> bool| {
            obj.get(key).is_none_or(|f| f.is_null() || is_type(f))
        };
        let fields_fit = fits("description", Value::is_string) && fits("strict", Value::is_boolean);
        if !fields_fit {
            return None;
        }
        obj.get("name").and_then(Value::as_str)
    }
}

/// Member names of a flat Responses function declaration that
/// [`CustomTool::from_responses_function`] reads into typed fields. Every
/// other member of the declaration is an extra.
pub const RESPONSES_FUNCTION_MEMBERS: [&str; 5] =
    ["type", "name", "description", "parameters", "strict"];

/// The members of the Responses function declaration `v` outside
/// [`RESPONSES_FUNCTION_MEMBERS`].
fn responses_function_extras(v: &Value) -> Map<String, Value> {
    v.as_object()
        .map(|obj| {
            obj.iter()
                .filter(|(key, _)| !RESPONSES_FUNCTION_MEMBERS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// `type` tag of a Responses tool container that groups member declarations
/// under one namespace name (`{type: "namespace", name, tools: [...]}`).
const RESPONSES_NAMESPACE_TYPE: &str = "namespace";

/// If `v` is a Responses namespace container with a string `name` and an
/// array `tools`, its name and the entries declared directly inside it.
/// Returns `None` for any other value, so a caller treats it as an ordinary
/// declaration.
///
/// One level deep: a namespace nested inside the container is skipped (and
/// logged at DEBUG), never walked, because a namespaced call carries exactly
/// one namespace on the way back.
pub fn responses_namespace_members(v: &Value) -> Option<(&str, impl Iterator<Item = &Value>)> {
    let obj = v.as_object()?;
    if obj.get("type").and_then(Value::as_str) != Some(RESPONSES_NAMESPACE_TYPE) {
        return None;
    }
    let namespace = obj.get("name").and_then(Value::as_str)?;
    let members = obj.get("tools").and_then(Value::as_array)?;
    let walk = members.iter().filter(move |member| {
        let nested = member.get("type").and_then(Value::as_str) == Some(RESPONSES_NAMESPACE_TYPE);
        if nested {
            tracing::debug!(
                namespace = %crate::log_safe::sanitize_for_log(namespace),
                "responses namespace nested inside a namespace is not flattened"
            );
        }
        !nested
    });
    Some((namespace, walk))
}

/// Whether `v` is an OpenAI Chat freeform tool: `type` is `"custom"`,
/// `custom` is an object with a string `name`, and there is no top-level
/// `name` (a null one counts as none), which an Anthropic custom tool and the
/// flat Responses freeform tool both carry. A Chat `tool_choice` naming such a tool has the same
/// shape.
pub fn is_chat_freeform_tool(v: &Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    obj.get("type").and_then(Value::as_str) == Some("custom")
        && obj.get("name").is_none_or(Value::is_null)
        && obj
            .get("custom")
            .and_then(Value::as_object)
            .and_then(|custom| custom.get("name"))
            .is_some_and(Value::is_string)
}

/// Whether `v`, a [`ToolDef::Other`] value, is a freeform tool: one whose
/// input is free text, in the nested Chat form ([`is_chat_freeform_tool`]) or
/// the flat Responses one (`{type: "custom", name, format?}`). A `custom`
/// tool that declares a JSON Schema and no `format` is a function instead.
pub fn is_freeform_tool(v: &Value) -> bool {
    let has = |member: &str| v.get(member).is_some_and(|m| !m.is_null());
    is_chat_freeform_tool(v)
        || (v.get("type").and_then(Value::as_str) == Some("custom")
            && (has("format") || !(has("input_schema") || has("inputSchema"))))
}

/// The name a freeform tool declares; `None` for any other tool.
pub fn freeform_tool_name(v: &Value) -> Option<&str> {
    let at = if is_chat_freeform_tool(v) {
        "/custom/name"
    } else {
        "/name"
    };
    is_freeform_tool(v)
        .then(|| v.pointer(at).and_then(Value::as_str))
        .flatten()
}

/// Whether `declared`, a [`ToolDef::Other`] value, is a freeform tool or a
/// namespace container that holds one. An egress whose format has none leaves
/// out either whole.
pub fn holds_freeform_tool(declared: &Value) -> bool {
    holds_freeform(declared, &|_| true)
}

/// Whether `declared`, a tool or a namespace container at any depth, is or
/// holds a freeform tool `matches` accepts.
pub fn holds_freeform(declared: &Value, matches: &impl Fn(&Value) -> bool) -> bool {
    if declared.get("type").and_then(Value::as_str) == Some(RESPONSES_NAMESPACE_TYPE) {
        let members = declared.get("tools").and_then(Value::as_array);
        return members
            .into_iter()
            .flatten()
            .any(|member| holds_freeform(member, matches));
    }
    is_freeform_tool(declared) && matches(declared)
}

/// The declarations a Responses client made outside `req.tools`: those in an
/// `additional_tools` input item, and the top-level namespace containers,
/// whose members are not all in `req.tools`.
pub fn declared_outside_tools(req: &ChatRequest) -> impl Iterator<Item = &Value> {
    let internal = &req.routectl_internal;
    let inline = internal
        .responses_input_passthrough
        .iter()
        .filter(|p| p.item.get("type").and_then(Value::as_str) == Some("additional_tools"))
        .filter_map(|p| p.item.get("tools").and_then(Value::as_array))
        .flatten();
    let containers = internal.responses_namespaces.containers.iter();
    inline.chain(containers.map(|container| &container.raw))
}

/// Whether `req` declares a freeform tool that `matches` accepts and the body
/// leaves out. `carries` is the egress's own rule for a tool in `req.tools`;
/// what a client declared elsewhere counts as left out.
fn leaves_out_freeform(
    req: &ChatRequest,
    carries: &impl Fn(&ToolDef) -> bool,
    matches: &impl Fn(&Value) -> bool,
) -> bool {
    req.tools
        .iter()
        .flatten()
        .any(|td| matches!(td, ToolDef::Other(v) if holds_freeform(v, matches)) && !carries(td))
        || declared_outside_tools(req).any(|declared| holds_freeform(declared, matches))
}

/// The OpenAI Responses hosted web search tool `type`s, exactly as the
/// Responses API reference lists them (`WebSearch` and `WebSearchPreview`).
/// Anthropic's own server tool is typed `web_search_<8 digits>` and matches
/// none of them.
pub const RESPONSES_HOSTED_WEB_SEARCH_TYPES: &[&str] = &[
    "web_search",
    "web_search_2025_08_26",
    "web_search_preview",
    "web_search_preview_2025_03_11",
];

/// Whether `tool_type` is one of Claude's own search tools, which it types
/// with a date: `web_search_<8 digits>`.
pub fn is_claude_search_type(tool_type: &str) -> bool {
    tool_type
        .strip_prefix("web_search_")
        .is_some_and(|date| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `tool_type` is a provider-run web search tool: one of the Responses
/// hosted types, or Anthropic's own `web_search_<8 digits>`.
pub fn is_hosted_search_type(tool_type: &str) -> bool {
    RESPONSES_HOSTED_WEB_SEARCH_TYPES.contains(&tool_type) || is_claude_search_type(tool_type)
}

/// Whether `declared`, a [`ToolDef::Other`] value, is a provider-run web
/// search tool.
pub fn is_hosted_search_tool(declared: &Value) -> bool {
    declared
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(is_hosted_search_type)
}

/// The Chat Completions request member that asks for a web search.
pub const CHAT_SEARCH_OPTION: &str = "web_search_options";

/// Offer the hosted web search a Chat request with [`CHAT_SEARCH_OPTION`] set to
/// `option` asks for, beside its tools. The tool holds the option as written:
/// each egress reads the settings its own search tool has from it. Only for a
/// request that declares no hosted search itself, so the two cannot be mixed up.
pub fn offer_chat_search(req: &mut ChatRequest, option: &Map<String, Value>) {
    let search = serde_json::json!({"type": "web_search", CHAT_SEARCH_OPTION: option});
    req.tools
        .get_or_insert_default()
        .push(ToolDef::Other(search));
    req.routectl_internal.chat_search_offered = true;
}

/// The option the tool `td` of `req` was made from by [`offer_chat_search`];
/// `None` for a tool the client declared, whatever members it has.
pub fn chat_search_option<'a>(
    req: &ChatRequest,
    td: &'a ToolDef,
) -> Option<&'a Map<String, Value>> {
    match td {
        ToolDef::Other(v) if req.routectl_internal.chat_search_offered => {
            let is_search = is_hosted_search_tool(v);
            v.get(CHAT_SEARCH_OPTION).filter(|_| is_search)?.as_object()
        }
        _ => None,
    }
}

/// The search option `req` still offers a search for; `None` once the search
/// was left out.
pub fn offered_chat_search(req: &ChatRequest) -> Option<&Map<String, Value>> {
    let mut tools = req.tools.iter().flatten();
    tools.find_map(|td| chat_search_option(req, td))
}

/// Whether the client declared any tool, in `req.tools` or beside it.
pub fn declares_tools(req: &ChatRequest) -> bool {
    req.tools.as_deref().is_some_and(|tools| !tools.is_empty())
        || declared_outside_tools(req).next().is_some()
}

/// Whether `choice` forbids every tool call: `"none"`, or an object of that
/// `type`.
pub fn choice_forbids_calls(choice: Option<&Value>) -> bool {
    choice.is_some_and(|c| c == "none" || c.get("type").is_some_and(|kind| kind == "none"))
}

/// Whether a `name` in `choice` names no tool of the request, by its `type`: a
/// mode says whether to call, a list names the tools in its entries, and `mcp`
/// selects a tool of a remote server. Every other type can name one, as `tool`,
/// `function` and `custom` do, and so can a choice with no type.
fn name_is_no_tool_of_the_request(choice: &Value) -> bool {
    matches!(
        choice.get("type").and_then(Value::as_str),
        Some("auto" | "any" | "required" | "none" | "allowed_tools" | "mcp")
    )
}

/// Whether `choice` demands some tool call, whichever tool: OpenAI's
/// `"required"`, Anthropic's `{type: "any"}` or Converse's `{any: {}}`.
pub fn demands_some_call(choice: &Value) -> bool {
    match choice.get("type").and_then(Value::as_str) {
        Some(kind) => matches!(kind, "any" | "required"),
        None => choice == "required" || choice.get("any").is_some(),
    }
}

/// Whether `choice`, or an entry of its allowed-tools list, names the hosted web
/// search: by any search type, or by a tool name in any dialect's shape, a bare
/// string included. A name counts only beside a `type` that can name a tool of
/// the request, or beside none, and one that a tool the client runs itself holds
/// means that tool. `is_search` says which of `tools` are the search.
pub fn choice_names_search(
    choice: &Value,
    tools: &[ToolDef],
    is_search: impl Fn(&ToolDef) -> bool,
) -> bool {
    let is_own_name = |td: &ToolDef, name: &str| match td {
        ToolDef::Other(v) => is_search(td) && v.get("name").is_some_and(|own| own == name),
        ToolDef::Custom(_) => false,
    };
    is_hosted_search_tool(choice)
        || chosen_name(choice)
            .filter(|_| !name_is_no_tool_of_the_request(choice))
            .is_some_and(|name| {
                !tools.iter().any(|td| client_tool_name(td) == Some(name))
                    && (is_hosted_search_type(name) || tools.iter().any(|td| is_own_name(td, name)))
            })
}

/// Whether `choice` leaves only the hosted web search to call: it names it, or it
/// is an allowed-tools list that demands a call, one entry names the search and
/// none allows another tool the body carries. A list with another `mode`, or with
/// none, demands nothing. `is_search` is as in [`choice_names_search`], and
/// `carries` as in [`FreeformLoss::of`].
pub fn choice_leaves_only_search(
    choice: &Value,
    tools: &[ToolDef],
    is_search: impl Fn(&ToolDef) -> bool,
    carries: impl Fn(&ToolDef) -> bool,
) -> bool {
    let Some(list) = AllowedTools::of(choice).filter(AllowedTools::is_required) else {
        return choice_names_search(choice, tools, is_search);
    };
    let is_allowed = |td: &ToolDef| list.entries.iter().any(|entry| entry_allows(entry, td));
    list.entries
        .iter()
        .any(|entry| choice_names_search(entry, tools, &is_search))
        && !tools
            .iter()
            .any(|td| !is_search(td) && carries(td) && is_allowed(td))
}

/// The `type` of a choice that limits a turn to some of its tools.
const ALLOWED_TOOLS: &str = "allowed_tools";

/// An allowed-tools choice, read from either client shape: its members stand
/// beside `type`, or under `allowed_tools`, which wins when both are there.
#[derive(Debug, Clone, Copy)]
pub struct AllowedTools<'c> {
    mode: Option<&'c str>,
    entries: &'c [Value],
}

impl<'c> AllowedTools<'c> {
    /// The list `choice` holds; `None` for a choice of any other type.
    pub fn of(choice: &'c Value) -> Option<Self> {
        if choice.get("type")? != ALLOWED_TOOLS {
            return None;
        }
        let list = choice.get(ALLOWED_TOOLS).unwrap_or(choice);
        let entries = list.get("tools").and_then(Value::as_array);
        Some(Self {
            mode: list.get("mode").and_then(Value::as_str),
            entries: entries.map_or(&[], Vec::as_slice),
        })
    }

    /// Whether the list demands a call to one of its entries.
    pub fn is_required(&self) -> bool {
        self.mode == Some("required") && !self.entries.is_empty()
    }

    /// Whether the list has a mode the format defines and names a tool.
    pub fn is_well_formed(&self) -> bool {
        matches!(self.mode, Some("auto" | "required")) && !self.entries.is_empty()
    }

    /// The tools among `tools` that an entry allows, each once.
    pub fn allowed<'t>(&self, tools: &'t [ToolDef]) -> impl Iterator<Item = &'t ToolDef> {
        let is_search = |td: &ToolDef| matches!(td, ToolDef::Other(v) if is_hosted_search_tool(v));
        let entries = self.entries;
        // One answer for every search tool: each entry is compared with all of
        // `tools` to get it.
        let names_search = LazyCell::new(move || {
            let mut entries = entries.iter();
            entries.any(|entry| choice_names_search(entry, tools, is_search))
        });
        tools.iter().filter(move |td| {
            if is_search(td) {
                *names_search
            } else {
                entries.iter().any(|entry| entry_allows(entry, td))
            }
        })
    }

    /// The entries that allow `td`, a tool other than the hosted web search.
    pub fn entries_for(&self, td: &ToolDef) -> impl Iterator<Item = &'c Value> {
        self.entries.iter().filter(|entry| entry_allows(entry, td))
    }
}

/// `choice` without the entries of its allowed-tools list that `is_left_out`
/// accepts; `None` when that leaves the list empty. Any other choice is
/// returned as it is.
pub fn choice_without_entries(
    choice: &Value,
    is_left_out: impl Fn(&Value) -> bool,
) -> Option<Value> {
    let mut kept = choice.clone();
    if AllowedTools::of(choice).is_none() {
        return Some(kept);
    }
    let list = if choice.get(ALLOWED_TOOLS).is_some() {
        "/allowed_tools/tools"
    } else {
        "/tools"
    };
    let Some(entries) = kept.pointer_mut(list).and_then(Value::as_array_mut) else {
        return Some(kept);
    };
    let allowed = entries.len();
    entries.retain(|entry| !is_left_out(entry));
    let is_emptied = entries.is_empty() && allowed > 0;
    (!is_emptied).then_some(kept)
}

/// Whether the allowed-tools entry `entry` allows `td`: by name when it carries
/// one that can name a tool of the request, else by type, and by the server it
/// labels.
fn entry_allows(entry: &Value, td: &ToolDef) -> bool {
    let named = chosen_name(entry).filter(|_| !name_is_no_tool_of_the_request(entry));
    if let Some(own) = client_tool_name(td) {
        return named == Some(own) && !is_hosted_search_tool(entry);
    }
    match (td, named) {
        (ToolDef::Custom(_), _) => false,
        (ToolDef::Other(v), Some(name)) => v.get("name").is_some_and(|own| own == name),
        (ToolDef::Other(v), None) => choice_selects(entry, v),
    }
}

/// Whether `choice`, or an entry of an allowed-tools list, selects `declared`,
/// a tool as its client wrote it, in that client's own format: by type, by the
/// server it labels, and by name where both have one and the choice's can name
/// a tool of the request.
pub fn choice_selects(choice: &Value, declared: &Value) -> bool {
    let named = chosen_name(choice).filter(|_| !name_is_no_tool_of_the_request(choice));
    let own_name = declared.get("name").and_then(Value::as_str);
    declared
        .get("type")
        .is_some_and(|t| choice.get("type") == Some(t))
        && choice
            .get("server_label")
            .is_none_or(|label| declared.get("server_label") == Some(label))
        && named
            .zip(own_name)
            .is_none_or(|(chosen, own)| chosen == own)
}

/// The tool name a choice, or an entry of an allowed-tools list, carries.
fn chosen_name(choice: &Value) -> Option<&str> {
    ["", "/name", "/function/name", "/custom/name", "/tool/name"]
        .iter()
        .find_map(|at| choice.pointer(at).and_then(Value::as_str))
}

/// The name of a tool the client runs itself: a function or a freeform tool.
fn client_tool_name(td: &ToolDef) -> Option<&str> {
    match td {
        ToolDef::Custom(c) => Some(&c.name),
        ToolDef::Other(v) => freeform_tool_name(v),
    }
}

/// Whether `req.tool_choice` demands some tool call, whichever tool, of a body
/// with no tool to call; `carries` says which of `req.tools` it holds.
pub fn demands_a_call_without_tools(req: &ChatRequest, carries: impl Fn(&ToolDef) -> bool) -> bool {
    req.tool_choice.as_ref().is_some_and(demands_some_call)
        && !req.tools.iter().flatten().any(carries)
}

/// What `req.tool_choice` selects that is no function and that the body leaves
/// out: the choice itself when its `type` stands for a kind of tool, or the
/// declared tool when `carries` accepts none of the name it gives. `None` for
/// any other choice. Only for an egress that sends no tool a choice can select
/// by kind.
pub fn left_out_selection(req: &ChatRequest, carries: impl Fn(&ToolDef) -> bool) -> Option<&Value> {
    let choice = req.tool_choice.as_ref()?;
    if name_is_no_tool_of_the_request(choice) {
        return None;
    }
    let kind = choice.get("type").and_then(Value::as_str);
    if kind.is_some_and(|kind| !matches!(kind, "function" | "tool" | "custom")) {
        return Some(choice);
    }
    let name = chosen_name(choice)
        .filter(|name| !choice.is_string() || !matches!(*name, "auto" | "required" | "none"))?;
    let mut left_out = None;
    for td in req.tools.iter().flatten() {
        match td {
            ToolDef::Custom(c) if c.name == name => return None,
            ToolDef::Other(v) if v.get("name").is_some_and(|own| own == name) => {
                if carries(td) {
                    return None;
                }
                left_out = left_out.or(Some(v));
            }
            _ => {}
        }
    }
    left_out
}

/// Whether `req.tool_choice` names a freeform tool the body leaves out, so
/// the choice is left out with it; `carries` as in [`FreeformLoss::of`].
///
/// It does as a bare string, or in an object of any `type` that is not a mode
/// or another kind of selector. A name the body still has a tool for keeps
/// the choice, except in one typed `custom`: that form means a freeform tool,
/// so it is left out unless it names only tools that are sent.
pub fn choice_names_left_out_freeform(
    req: &ChatRequest,
    carries: impl Fn(&ToolDef) -> bool,
) -> bool {
    let Some(choice) = req.tool_choice.as_ref() else {
        return false;
    };
    if name_is_no_tool_of_the_request(choice) {
        return false;
    }
    let kind = choice.get("type").and_then(Value::as_str);
    let named: Vec<&str> = ["", "/function/name", "/custom/name", "/tool/name", "/name"]
        .iter()
        .filter_map(|at| choice.pointer(at).and_then(Value::as_str))
        .filter(|name| !choice.is_string() || !matches!(*name, "auto" | "required" | "none"))
        .collect();
    let is_named = |name: Option<&str>| name.is_some_and(|name| named.contains(&name));
    let names_left_out = leaves_out_freeform(req, &carries, &|v| is_named(freeform_tool_name(v)));
    let names_another = req.tools.iter().flatten().any(|td| match td {
        ToolDef::Custom(c) => is_named(Some(&c.name)),
        ToolDef::Other(v) => {
            let name = freeform_tool_name(v).or_else(|| v.get("name").and_then(Value::as_str));
            is_named(name) && carries(td)
        }
    });
    if kind == Some("custom") {
        names_left_out || !names_another
    } else {
        names_left_out && !names_another
    }
}

/// What an egress whose format has no form for a freeform tool leaves out of
/// a request. Holds no caller value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FreeformLoss {
    /// A declared tool, wherever the client declared it.
    pub tools: bool,
    /// A `tool_choice` naming one.
    pub tool_choice: bool,
    /// A Responses client's past `custom_tool_call` or its result.
    pub past_items: bool,
}

impl FreeformLoss {
    /// The loss in `req` for an egress that sends the tools `carries` accepts.
    /// With `offers_tools` false the body has no tools because the client
    /// forbade calls, so only past items are lost.
    pub fn of(req: &ChatRequest, offers_tools: bool, carries: impl Fn(&ToolDef) -> bool) -> Self {
        let past = &req.routectl_internal.responses_input_passthrough;
        Self {
            tools: offers_tools && leaves_out_freeform(req, &carries, &|_| true),
            tool_choice: offers_tools && choice_names_left_out_freeform(req, &carries),
            past_items: past.iter().any(|p| {
                matches!(
                    p.item.get("type").and_then(Value::as_str),
                    Some("custom_tool_call" | "custom_tool_call_output")
                )
            }),
        }
    }

    /// The loss to log and count: none for a background probe, routectl's own
    /// traffic.
    #[must_use]
    pub fn reported(self, req: &ChatRequest) -> Self {
        if req.routectl_internal.background_probe {
            Self::default()
        } else {
            self
        }
    }

    /// Whether anything is lost.
    pub const fn any(self) -> bool {
        self.tools || self.tool_choice || self.past_items
    }
}

impl ToolDef {
    /// Cache_control if the tool def carries one. The validator uses this
    /// to count breakpoints. Owned because for the `Other` variant the
    /// marker lives inside an arbitrary `Value` and is parsed on demand.
    ///
    /// On `Other` variants with a present-but-malformed `cache_control`
    /// payload (e.g. wrong type, unknown TTL), the parse failure is
    /// logged via `tracing::warn!` and the function returns `None`.
    /// Without this, malformed builtin-tool cache_control would
    /// silently fail to count toward the breakpoint cap, AND would
    /// re-serialize to upstream verbatim where it produces a vague
    /// 400. The WARN gives operators a server-side breadcrumb;
    /// downstream validators still treat this as "no breakpoint",
    /// matching pre-fix behavior so callers don't trip on a new
    /// hard error.
    pub fn cache_control(&self) -> Option<CacheControl> {
        match self {
            Self::Custom(c) => c.cache_control.clone(),
            Self::Other(v) => {
                let raw = v.as_object().and_then(|o| o.get("cache_control"))?;
                match serde_json::from_value::<CacheControl>(raw.clone()) {
                    Ok(cc) => Some(cc),
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "ToolDef::Other carried a malformed cache_control; \
                             ignored for breakpoint counting (upstream may reject the request)",
                        );
                        None
                    }
                }
            }
        }
    }
}

impl Serialize for ToolDef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Custom(c) => c.serialize(serializer),
            Self::Other(v) => v.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ToolDef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let type_field = value
            .as_object()
            .and_then(|o| o.get("type"))
            .and_then(|t| t.as_str());
        match type_field {
            Some("custom") if is_chat_freeform_tool(&value) => Ok(Self::Other(value)),
            // Absent or "custom" -> typed Custom variant, deserialized from
            // the same Value (rather than re-serialized). Members it does
            // not model are moved into `extras` first; a legacy `function`
            // object the lift consumed is gone by then.
            None | Some("custom") => {
                let mut value = if type_field.is_none() {
                    lift_bare_function(value)
                } else {
                    value
                };
                let extras = value
                    .as_object_mut()
                    .map(|obj| take_members_outside(obj, &CUSTOM_TOOL_MEMBERS))
                    .unwrap_or_default();
                serde_json::from_value::<CustomTool>(value)
                    .map(|tool| Self::Custom(CustomTool { extras, ..tool }))
                    .map_err(serde::de::Error::custom)
            }
            // A Chat function with a malformed `function` object stays
            // opaque, value unchanged.
            Some("function") => {
                let lifted = value.as_object().and_then(CustomTool::from_openai_function);
                Ok(lifted.map_or(Self::Other(value), Self::Custom))
            }
            // Builtin or unknown discriminator -> opaque passthrough.
            Some(_) => Ok(Self::Other(value)),
        }
    }
}

impl CustomTool {
    /// Lift a Chat function tool (`{type: "function", function: {name,
    /// description?, parameters?, strict?}}`) into a [`CustomTool`]; `None`
    /// when `function` is not an object, its `name` is missing or not a string,
    /// or a non-null `cache_control` is not a cache marker. A `description` or
    /// `strict` that is not of its type, and a null `cache_control`, are
    /// carried rather than typed, so the Chat egress sends them back as written.
    fn from_openai_function(tool: &Map<String, Value>) -> Option<Self> {
        let func = tool.get("function")?.as_object()?;
        let name = func.get("name")?.as_str()?;
        let description = func.get("description").and_then(Value::as_str);
        let strict = func.get("strict").and_then(Value::as_bool);
        let cache_control = match tool.get("cache_control") {
            None | Some(Value::Null) => None,
            Some(marker) => Some(serde_json::from_value::<CacheControl>(marker.clone()).ok()?),
        };
        let is_typed = |key: &str| match key {
            "name" | "parameters" => true,
            "description" => description.is_some(),
            "strict" => strict.is_some(),
            _ => false,
        };
        let marker_typed = cache_control.is_some();
        let is_consumed = |key: &str| match key {
            "type" | "function" => true,
            "cache_control" => marker_typed,
            _ => false,
        };
        Some(Self {
            name: name.to_owned(),
            description: description.map(str::to_owned),
            input_schema: func
                .get("parameters")
                .cloned()
                .unwrap_or_else(empty_object_schema),
            cache_control,
            defer_loading: None,
            strict,
            type_tag: None,
            extras: members_where(func, |key| !is_typed(key)),
            chat_function: Some(ChatFunctionForm {
                outer: members_where(tool, |key| !is_consumed(key)),
                parameters_omitted: !func.contains_key("parameters"),
            }),
        })
    }
}

/// A copy of the members of `obj` whose name passes `keep`.
fn members_where(obj: &Map<String, Value>, keep: impl Fn(&str) -> bool) -> Map<String, Value> {
    obj.iter()
        .filter(|(key, _)| keep(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Rewrite a legacy bare-function element -- `{function: {name,
/// description?, parameters?, strict?}}` with no `type` and no top-level
/// `name` -- into the canonical `CustomTool` wire shape. Any other value is
/// returned unchanged, so a conventional custom tool that also happens to
/// carry a `function` key keeps its own top-level fields.
fn lift_bare_function(value: Value) -> Value {
    let Value::Object(mut obj) = value else {
        return value;
    };
    if obj.contains_key("name") {
        return Value::Object(obj);
    }
    let func = match obj.remove("function") {
        Some(Value::Object(func)) => func,
        Some(other) => {
            obj.insert("function".into(), other);
            return Value::Object(obj);
        }
        None => return Value::Object(obj),
    };
    for (from, to) in [
        ("name", "name"),
        ("description", "description"),
        ("parameters", "input_schema"),
        ("strict", "strict"),
    ] {
        if let Some(v) = func.get(from) {
            obj.entry(to).or_insert_with(|| v.clone());
        }
    }
    Value::Object(obj)
}

#[cfg(test)]
#[path = "tool_def_extras_tests.rs"]
mod extras_tests;

#[cfg(test)]
#[path = "tool_def_search_choice_tests.rs"]
mod search_choice_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_custom_tool_round_trips() {
        let v = json!({
            "name": "calculator",
            "description": "do math",
            "input_schema": {"type": "object", "properties": {"a": {"type": "number"}}},
            "cache_control": {"type": "ephemeral", "ttl": "1h"}
        });
        let td: ToolDef = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(&td, ToolDef::Custom(_)));
        assert_eq!(td.cache_control().unwrap().effective_ttl(), "1h");
        assert_eq!(serde_json::to_value(&td).unwrap(), v);
    }

    #[test]
    fn explicit_type_custom_round_trips() {
        let v = json!({
            "type": "custom",
            "name": "calc",
            "input_schema": {"type": "object"}
        });
        let td: ToolDef = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(&td, ToolDef::Custom(_)));
        assert_eq!(serde_json::to_value(&td).unwrap(), v);
    }

    fn chat_custom(v: Value) -> CustomTool {
        match serde_json::from_value::<ToolDef>(v).unwrap() {
            ToolDef::Custom(c) => c,
            ToolDef::Other(other) => panic!("expected Custom, got Other({other})"),
        }
    }

    #[test]
    fn chat_function_tool_parses_to_custom() {
        // Arrange
        let v = json!({
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "Get weather",
                "parameters": {"type": "object", "required": ["city"]},
                "strict": true
            }
        });

        // Act
        let c = chat_custom(v);

        // Assert
        assert_eq!(c.name, "get_weather");
        assert_eq!(c.description.as_deref(), Some("Get weather"));
        assert_eq!(
            c.input_schema,
            json!({"type": "object", "required": ["city"]})
        );
        assert_eq!(c.strict, Some(true));
        assert_eq!(c.type_tag, None);
        assert!(c.extras.is_empty(), "{:?}", c.extras);
        assert_eq!(
            c.chat_function,
            Some(ChatFunctionForm {
                outer: Map::new(),
                parameters_omitted: false
            })
        );
    }

    #[test]
    fn chat_function_level_unmodeled_members_land_in_extras() {
        // (row, function object, expected extras)
        let rows = [
            (
                "unknown member",
                json!({"name": "t", "parameters": {}, "x_vendor": {"n": "caf\u{e9}"}}),
                json!({"x_vendor": {"n": "caf\u{e9}"}}),
            ),
            (
                "null description and strict",
                json!({"name": "t", "description": null, "strict": null}),
                json!({"description": null, "strict": null}),
            ),
            (
                "mistyped description",
                json!({"name": "t", "description": 7}),
                json!({"description": 7}),
            ),
            (
                "canonical spelling is a member here",
                json!({"name": "t", "input_schema": {"type": "object"}}),
                json!({"input_schema": {"type": "object"}}),
            ),
            (
                "typed only",
                json!({"name": "t", "parameters": {}, "strict": false}),
                json!({}),
            ),
        ];
        for (row, func, expected) in rows {
            // Act
            let c = chat_custom(json!({"type": "function", "function": func}));

            // Assert
            assert_eq!(Value::Object(c.extras), expected, "row `{row}`");
        }
    }

    #[test]
    fn chat_tool_level_members_beside_type_function_and_cache_control_land_in_the_carrier() {
        // Arrange
        let v = json!({
            "type": "function",
            "function": {"name": "t"},
            "cache_control": {"type": "ephemeral"},
            "x_outer": [1, 2],
            "name": "outer-name"
        });

        // Act
        let c = chat_custom(v);

        // Assert
        let form = c.chat_function.expect("a Chat function form");
        assert_eq!(
            Value::Object(form.outer),
            json!({"x_outer": [1, 2], "name": "outer-name"})
        );
        assert!(form.parameters_omitted);
        assert_eq!(c.name, "t");
    }

    #[test]
    fn chat_function_top_level_cache_control_fills_the_typed_slot() {
        // Arrange
        let v = json!({
            "type": "function",
            "function": {"name": "t", "parameters": {"type": "object"}},
            "cache_control": {"type": "ephemeral", "ttl": "1h"}
        });

        // Act
        let td: ToolDef = serde_json::from_value(v).unwrap();

        // Assert
        assert_eq!(
            td.cache_control().map(|cc| cc.effective_ttl().to_owned()),
            Some("1h".into())
        );
        let ToolDef::Custom(c) = td else {
            panic!("expected Custom");
        };
        assert!(c.chat_function.expect("form").outer.is_empty());
    }

    #[test]
    fn chat_function_null_cache_control_is_carried_not_typed() {
        // Act
        let c = chat_custom(json!({"type": "function", "function": {"name": "t"},
                                   "cache_control": null}));

        // Assert
        assert_eq!(c.cache_control, None);
        assert_eq!(
            Value::Object(c.chat_function.expect("form").outer),
            json!({"cache_control": null})
        );
    }

    #[test]
    fn chat_function_value_replays_the_declared_value() {
        for v in [
            json!({"type": "function", "function": {"name": "t"}}),
            json!({"type": "function", "x": 1,
                   "function": {"name": "t", "description": null, "strict": null, "y": [true]}}),
            json!({"type": "function",
                   "function": {"name": "t", "description": "d", "parameters": {"type": "object"},
                                "strict": true}}),
            json!({"type": "function", "cache_control": null, "function": {"name": "t",
                   "parameters": null}}),
        ] {
            // Act
            let replayed = chat_custom(v.clone()).chat_function_value();

            // Assert
            assert_eq!(replayed.as_ref(), Some(&v), "{v}");
        }
    }

    #[test]
    fn chat_function_value_lets_typed_members_win_a_name_clash() {
        // Arrange
        let mut c = chat_custom(json!({"type": "function", "function": {"name": "typed"}}));
        c.extras.insert("name".into(), json!("carried"));
        c.chat_function
            .as_mut()
            .expect("form")
            .outer
            .insert("type".into(), json!("carried"));

        // Act
        let replayed = c.chat_function_value().expect("a Chat function");

        // Assert
        assert_eq!(replayed["function"]["name"], "typed");
        assert_eq!(replayed["type"], "function");
    }

    #[test]
    fn chat_function_value_is_none_for_other_forms() {
        let anthropic = chat_custom(json!({"name": "t", "x": 1}));
        let bare = chat_custom(json!({"function": {"name": "t"}}));

        assert_eq!(anthropic.chat_function_value(), None);
        assert_eq!(bare.chat_function_value(), None);
    }

    #[test]
    fn malformed_chat_functions_stay_other_with_the_value_unchanged() {
        for v in [
            json!({"type": "function"}),
            json!({"type": "function", "function": "get_weather"}),
            json!({"type": "function", "function": null}),
            json!({"type": "function", "function": ["name"]}),
            json!({"type": "function", "function": {}}),
            json!({"type": "function", "function": {"description": "nameless"}}),
            json!({"type": "function", "function": {"name": 7}}),
            json!({"type": "function", "function": {"name": null}}),
            json!({"type": "function", "name": "flat", "parameters": {}}),
            json!({"type": "function", "function": {"name": "t"}, "cache_control": "ephemeral"}),
        ] {
            // Act
            let td: ToolDef = serde_json::from_value(v.clone()).unwrap();

            // Assert
            assert!(matches!(&td, ToolDef::Other(o) if *o == v), "{v}: {td:?}");
        }
    }

    #[test]
    fn non_function_tool_kinds_stay_other_with_the_value_unchanged() {
        for v in [
            json!({"type": "bash_20250124", "name": "bash"}),
            json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 3}),
            json!({"type": "web_search", "external_web_access": true}),
            json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"}),
            json!({"type": "namespace", "name": "ns", "tools": [
                {"type": "function", "function": {"name": "inner"}}]}),
            json!({"type": "future_kind_2099", "function": {"name": "looks_like_one"}}),
        ] {
            // Act
            let td: ToolDef = serde_json::from_value(v.clone()).unwrap();

            // Assert
            assert!(matches!(&td, ToolDef::Other(o) if *o == v), "{v}: {td:?}");
        }
    }

    #[test]
    fn chat_freeform_custom_tool_stays_other_with_the_value_unchanged() {
        for v in [
            json!({"type": "custom", "custom": {"name": "free"}}),
            json!({"type": "custom", "x_outer": 1, "custom": {"name": "free", "description": "d",
                   "format": {"type": "grammar", "grammar": {"syntax": "regex",
                              "definition": "caf\u{e9}+"}}, "x_inner": [null]}}),
        ] {
            // Act
            let td: ToolDef = serde_json::from_value(v.clone()).unwrap();

            // Assert
            assert!(matches!(&td, ToolDef::Other(o) if *o == v), "{v}: {td:?}");
        }
    }

    #[test]
    fn a_freeform_tool_is_told_from_a_function_and_from_other_kinds() {
        for (v, want) in [
            (
                json!({"type": "custom", "custom": {"name": "f"}}),
                Some("f"),
            ),
            (
                json!({"type": "custom", "name": null, "custom": {"name": "f"}, "input_schema": {}}),
                Some("f"),
            ),
            (json!({"type": "custom", "name": "f"}), Some("f")),
            (
                json!({"type": "custom", "name": "f", "format": {"type": "text"}}),
                Some("f"),
            ),
            (
                json!({"type": "custom", "name": "f", "format": {}, "input_schema": {}}),
                Some("f"),
            ),
            (
                json!({"type": "custom", "name": "f", "input_schema": null}),
                Some("f"),
            ),
            (
                json!({"type": "custom", "name": "f", "input_schema": {}}),
                None,
            ),
            (
                json!({"type": "custom", "name": "f", "inputSchema": {}}),
                None,
            ),
            (json!({"type": "function", "name": "f"}), None),
            (json!({"type": "bash_20250124", "name": "f"}), None),
            (json!({"name": "f"}), None),
            (json!("custom"), None),
        ] {
            assert_eq!(freeform_tool_name(&v), want, "{v}");
        }
        assert!(is_freeform_tool(&json!({"type": "custom"})), "nameless");
    }

    #[test]
    fn malformed_chat_freeform_tools_are_still_refused_for_the_missing_name() {
        for v in [
            json!({"type": "custom"}),
            json!({"type": "custom", "custom": null}),
            json!({"type": "custom", "custom": "free"}),
            json!({"type": "custom", "custom": [{"name": "free"}]}),
            json!({"type": "custom", "custom": {"description": "nameless"}}),
            json!({"type": "custom", "custom": {"name": 7}}),
            json!({"type": "custom", "custom": {"name": null}}),
            json!({"type": "custom", "function": {"name": "f"}}),
            json!({"custom": {"name": "untyped"}}),
        ] {
            // Act
            let err = serde_json::from_value::<ToolDef>(v.clone()).unwrap_err();

            // Assert
            assert!(
                err.to_string().contains("missing field `name`"),
                "{v}: {err}"
            );
        }
    }

    #[test]
    fn a_top_level_name_beside_a_custom_object_keeps_the_custom_arm_and_a_null_one_does_not() {
        // Act
        let c = chat_custom(json!({"type": "custom", "name": "top", "custom": {"name": "inner"}}));
        let unnamed = json!({"type": "custom", "name": null, "custom": {"name": "inner"}});
        let null_name = serde_json::from_value::<ToolDef>(unnamed.clone()).unwrap();

        // Assert
        assert_eq!(c.name, "top");
        assert_eq!(
            Value::Object(c.extras),
            json!({"custom": {"name": "inner"}})
        );
        assert!(matches!(&null_name, ToolDef::Other(v) if *v == unnamed));
    }

    #[test]
    fn anthropic_builtin_tool_falls_to_other() {
        let v = json!({
            "type": "bash_20250124",
            "name": "bash"
        });
        let td: ToolDef = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(&td, ToolDef::Other(_)));
        assert_eq!(serde_json::to_value(&td).unwrap(), v);
    }

    #[test]
    fn minimal_custom_tool_uses_default_input_schema() {
        let v = json!({"name": "noop"});
        let td: ToolDef = serde_json::from_value(v).unwrap();
        if let ToolDef::Custom(c) = td {
            assert_eq!(c.name, "noop");
            assert_eq!(c.input_schema["type"], "object");
        } else {
            panic!("expected Custom variant");
        }
    }

    #[test]
    fn camelcase_input_schema_yields_the_same_schema_as_snake_case() {
        // Arrange
        let schema = json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"]
        });
        let snake = json!({"name": "read_file", "input_schema": schema.clone()});
        let camel = json!({"name": "read_file", "inputSchema": schema.clone()});

        // Act
        let from_snake: ToolDef = serde_json::from_value(snake).unwrap();
        let from_camel: ToolDef = serde_json::from_value(camel).unwrap();

        // Assert
        let (ToolDef::Custom(s), ToolDef::Custom(c)) = (&from_snake, &from_camel) else {
            panic!("expected Custom for both spellings: {from_snake:?} / {from_camel:?}");
        };
        assert_eq!(c.input_schema, schema);
        assert_eq!(c.input_schema, s.input_schema);
    }

    #[test]
    fn camelcase_input_schema_serializes_under_the_canonical_key() {
        // Arrange
        let v = json!({"name": "t", "inputSchema": {"type": "object", "required": ["x"]}});

        // Act
        let td: ToolDef = serde_json::from_value(v).unwrap();
        let out = serde_json::to_value(&td).unwrap();

        // Assert
        assert_eq!(out["input_schema"]["required"], json!(["x"]));
        assert!(out.get("inputSchema").is_none(), "{out}");
    }

    #[test]
    fn both_schema_spellings_on_one_tool_is_rejected() {
        // Arrange
        let v = json!({
            "name": "t",
            "input_schema": {"type": "object"},
            "inputSchema": {"type": "object", "required": ["x"]}
        });

        // Act
        let err = serde_json::from_value::<ToolDef>(v).unwrap_err();

        // Assert
        assert!(err.to_string().contains("duplicate field"), "{err}");
    }

    #[test]
    fn bare_function_element_without_type_becomes_custom_tool() {
        // Arrange
        let v = json!({
            "function": {
                "name": "get_weather",
                "description": "Get weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}},
                "strict": true
            }
        });

        // Act
        let td: ToolDef = serde_json::from_value(v).unwrap();

        // Assert
        let ToolDef::Custom(c) = td else {
            panic!("expected Custom variant");
        };
        assert_eq!(c.name, "get_weather");
        assert_eq!(c.description.as_deref(), Some("Get weather"));
        assert_eq!(c.input_schema["properties"]["city"]["type"], "string");
        assert_eq!(c.strict, Some(true));
        assert_eq!(c.type_tag, None);
    }

    #[test]
    fn bare_function_element_without_parameters_gets_default_schema() {
        // Arrange
        let v = json!({"function": {"name": "noop"}});

        // Act
        let td: ToolDef = serde_json::from_value(v).unwrap();

        // Assert
        let ToolDef::Custom(c) = td else {
            panic!("expected Custom variant");
        };
        assert_eq!(c.name, "noop");
        assert_eq!(c.input_schema, empty_object_schema());
    }

    #[test]
    fn bare_function_element_without_a_name_is_still_rejected() {
        // Arrange
        let v = json!({"function": {"description": "nameless"}});

        // Act
        let err = serde_json::from_value::<ToolDef>(v).unwrap_err();

        // Assert
        assert!(err.to_string().contains("name"), "{err}");
    }

    #[test]
    fn top_level_name_wins_over_a_nested_function_object() {
        // Arrange: a conventional custom tool that happens to carry a
        // `function` key keeps its own top-level fields.
        let v = json!({
            "name": "outer",
            "input_schema": {"type": "object", "required": ["a"]},
            "function": {"name": "inner", "parameters": {"type": "object"}}
        });

        // Act
        let td: ToolDef = serde_json::from_value(v).unwrap();

        // Assert
        let ToolDef::Custom(c) = td else {
            panic!("expected Custom variant");
        };
        assert_eq!(c.name, "outer");
        assert_eq!(c.input_schema["required"], json!(["a"]));
    }

    #[test]
    fn responses_function_normalizes_to_custom_tool_with_renamed_schema() {
        // Arrange
        let v = json!({
            "type": "function",
            "name": "shell",
            "description": "run a command",
            "parameters": {"type": "object", "required": ["cmd"]},
            "strict": true
        });

        // Act
        let c = CustomTool::from_responses_function(&v).expect("normalizes");

        // Assert
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            json!({
                "name": "shell",
                "description": "run a command",
                "input_schema": {"type": "object", "required": ["cmd"]},
                "strict": true
            })
        );
    }

    #[test]
    fn responses_function_without_parameters_gets_default_schema() {
        // Arrange
        let v = json!({"type": "function", "name": "noop"});

        // Act
        let c = CustomTool::from_responses_function(&v).expect("normalizes");

        // Assert
        assert_eq!(c.input_schema, empty_object_schema());
        assert_eq!(c.description, None);
        assert_eq!(c.strict, None);
    }

    #[test]
    fn responses_function_carries_members_outside_the_flat_function_shape_as_extras() {
        // Arrange: canonical-only and alias spellings are not part of the
        // flat Responses function shape, so none becomes a typed field; each
        // rides `extras` with any other member the shape does not type.
        let v = json!({
            "type": "function",
            "name": "shell",
            "description": "run",
            "parameters": {"type": "object"},
            "strict": true,
            "inputSchema": {"type": "object", "required": ["alias"]},
            "cache_control": {"type": "ephemeral"},
            "defer_loading": true,
            "future_member": {"n": "caf\u{e9}"}
        });

        // Act
        let c = CustomTool::from_responses_function(&v).expect("normalizes");

        // Assert
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            json!({"name": "shell", "description": "run",
                   "input_schema": {"type": "object"}, "strict": true})
        );
        assert_eq!(
            Value::Object(c.extras),
            json!({"inputSchema": {"type": "object", "required": ["alias"]},
                   "cache_control": {"type": "ephemeral"},
                   "defer_loading": true,
                   "future_member": {"n": "caf\u{e9}"}})
        );
    }

    #[test]
    fn responses_function_with_only_typed_members_carries_no_extras() {
        // Arrange
        let v = json!({"type": "function", "name": "shell", "description": "run",
                       "parameters": {}, "strict": false});

        // Act
        let c = CustomTool::from_responses_function(&v).expect("normalizes");

        // Assert
        assert!(c.extras.is_empty(), "{:?}", c.extras);
    }

    /// Values that are not a well-formed flat Responses function
    /// declaration, one mistyped or missing field per case.
    fn malformed_responses_functions() -> Vec<Value> {
        vec![
            json!(null),
            json!("function"),
            json!([{"type": "function", "name": "shell"}]),
            json!({"name": "shell"}),
            json!({"type": "custom", "name": "shell"}),
            json!({"type": "web_search", "name": "shell"}),
            json!({"type": ["function"], "name": "shell"}),
            json!({"type": "function"}),
            json!({"type": "function", "name": null}),
            json!({"type": "function", "name": 7}),
            json!({"type": "function", "name": "shell", "description": 42}),
            json!({"type": "function", "name": "shell", "description": ["a"]}),
            json!({"type": "function", "name": "shell", "strict": "yes"}),
            json!({"type": "function", "name": "shell", "strict": 1}),
            json!({"type": "function", "function": {"name": "shell"}}),
        ]
    }

    #[test]
    fn responses_function_rejects_values_that_are_not_well_formed_functions() {
        for v in malformed_responses_functions() {
            // Act
            let normalized = CustomTool::from_responses_function(&v);
            let name = CustomTool::responses_function_name(&v);

            // Assert
            assert!(
                normalized.is_none(),
                "{v} must not normalize: {normalized:?}"
            );
            assert!(name.is_none(), "{v} must not yield a name: {name:?}");
        }
    }

    #[test]
    fn responses_function_name_agrees_with_normalization_on_well_formed_functions() {
        for v in [
            json!({"type": "function", "name": "shell"}),
            json!({"type": "function", "name": "", "parameters": {}}),
            json!({
                "type": "function",
                "name": "shell",
                "description": "run",
                "parameters": {"type": "object"},
                "strict": false
            }),
            json!({
                "type": "function",
                "name": "shell",
                "description": null,
                "parameters": null,
                "strict": null
            }),
            json!({"type": "function", "name": "shell", "extra": 42, "inputSchema": 7}),
        ] {
            // Act
            let normalized = CustomTool::from_responses_function(&v);
            let name = CustomTool::responses_function_name(&v);

            // Assert
            let normalized = normalized.unwrap_or_else(|| panic!("{v} must normalize"));
            assert_eq!(name, Some(normalized.name.as_str()), "{v}");
        }
    }

    #[test]
    fn responses_function_carries_any_parameters_value_verbatim() {
        for params in [
            json!(42),
            json!("{}"),
            json!([{"type": "object"}]),
            json!(true),
            json!(false),
            json!(null),
            json!({}),
            json!({"type": "object", "required": ["cmd"]}),
        ] {
            // Arrange
            let v = json!({"type": "function", "name": "shell", "parameters": params});

            // Act
            let normalized = CustomTool::from_responses_function(&v);
            let name = CustomTool::responses_function_name(&v);

            // Assert
            let normalized = normalized.unwrap_or_else(|| panic!("{v} must normalize"));
            assert_eq!(normalized.input_schema, params, "{v}");
            assert_eq!(name, Some("shell"), "{v}");
        }
    }

    #[test]
    fn responses_function_null_fields_normalize_as_their_serde_defaults() {
        // A present `null` maps the way serde maps it onto the canonical
        // fields: `None` for the optional ones, a literal null schema for
        // `input_schema` (its default applies only when the key is absent).
        // Arrange
        let v = json!({
            "type": "function",
            "name": "shell",
            "description": null,
            "parameters": null,
            "strict": null
        });

        // Act
        let c = CustomTool::from_responses_function(&v).expect("normalizes");

        // Assert
        assert_eq!(c.description, None);
        assert_eq!(c.strict, None);
        assert_eq!(c.input_schema, Value::Null);
    }

    #[test]
    fn responses_function_name_borrows_the_declarations_own_name() {
        // Arrange
        let v = json!({"type": "function", "name": "shell", "parameters": {"type": "object"}});

        // Act
        let name = CustomTool::responses_function_name(&v).expect("a function");

        // Assert
        let original = v["name"].as_str().expect("string name");
        assert!(
            std::ptr::eq(name, original),
            "the name must point into the declaration, not a copy"
        );
    }

    #[test]
    fn cache_control_extracts_from_other_variant() {
        let v = json!({
            "type": "web_search_20250901",
            "name": "search",
            "cache_control": {"type": "ephemeral"}
        });
        let td: ToolDef = serde_json::from_value(v).unwrap();
        assert!(td.cache_control().is_some());
    }
}
