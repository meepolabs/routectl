//! Feature-key derivation for the alias-chain pre-filter.
//!
//! `[capability.overrides.<spec>].unsupported` is an operator-supplied
//! list of feature keys (e.g. `web_search`, `computer_use`) the operator
//! has declared a provider or model does not support. Before walking the
//! alias chain, the router maps the request's tool definitions to feature
//! keys and filters out any chain entry whose override lists ANY of those
//! keys. The result is
//! the original chain minus skipped providers; an empty chain after
//! filter surfaces as `Error::NotImplemented` rather than walking and
//! getting per-target 400s from each upstream that can't handle the
//! feature.
//!
//! Pattern-matches on `ToolDef::Other(v)["type"]` for tool-type keys
//! (e.g. `web_search`, `computer_use`); `Other` holds only tool kinds
//! routectl does not model, so a caller-executed function in any wire form
//! (an OpenAI Chat function included) is a `ToolDef::Custom` and mints no
//! tool-type key. A Chat freeform tool rides `Other` but is caller-executed
//! too, so it mints none either. The `structured_output` key is
//! NOT tool-type-derived -- it is request-derived from three sources:
//!
//! - `provider_extras["output_config"]["format"]` set to a non-null
//!   value (Anthropic structured outputs), OR
//! - the canonical top-level `response_format` directive
//!   (`{type:"json_schema"|"json_object", ...}`), the OpenAI-shape slot
//!   populated by the OpenAI-chat and OpenAI-Responses ingresses, OR
//! - any tool requesting strict / constrained decoding: a
//!   `ToolDef::Custom` with `strict == Some(true)` (an OpenAI Chat
//!   function's `function.strict` lands there), or a `ToolDef::Other(v)`
//!   carrying `v["strict"] == true`.
//!
//! All rely on constrained decoding, which some upstreams (e.g. a
//! Bedrock Invoke leg on certain Claude models) do not enforce, yielding
//! malformed `tool_use` JSON the client cannot parse. Declaring
//! `unsupported = ["structured_output"]` in that provider's
//! `[capability.overrides]` entry steers these requests to a leg that DOES
//! enforce it.

pub use routectl_core::capability::FORCED_TOOL_CHOICE;
use routectl_core::capability::STRUCTURED_OUTPUT as STRUCTURED_OUTPUT_KEY;
use routectl_core::capability::{
    COMPUTER_USE, MODEL_ACCESS, PROMPT_CACHING, REASONING_REPLAY, THINKING,
};
use routectl_core::tool_def::{
    choice_forbids_calls, declared_outside_tools, demands_some_call, freeform_tool_name,
    is_chat_freeform_tool, is_hosted_search_tool, offered_chat_search, responses_namespace_members,
};
use routectl_core::{ChatRequest, ContentPart, Message, MessageContent, Role, ToolDef};
use routectl_providers::anthropic_api::is_hosted_search_type;
use serde_json::Value;

use crate::capability_matcher::PREFILL;
use crate::capability_strip::CONTEXT_MANAGEMENT;

/// Derive feature keys from the request's `tools` array and
/// `provider_extras`. Tool-type keys come from `ToolDef::Other(v)
/// ["type"]` strings canonicalized by [`canonical_tool_key`], so
/// `web_search_20250305` and `web_search_20251102` both reduce to
/// `web_search` and `computer_20250124` keys as `computer_use`. Returns a
/// deduped list in first-seen order.
///
/// Skips `ToolDef::Custom`, a Chat freeform tool, `Other` entries without a
/// string `type`, and a `type` with any `.`-separated segment in the
/// envelope-field or the beta-flag namespace, or one that names
/// [`MODEL_ACCESS`], for tool-type derivation. Additionally appends the
/// request-derived
/// `structured_output` key (after any tool-type keys) when the request
/// needs constrained decoding -- see the module docs for the three
/// trigger sources (`output_config.format`, a strict tool, or the
/// canonical top-level `response_format`). Pure: takes only what it
/// reads, holds no router state.
pub fn derive_feature_keys(
    tools: &[ToolDef],
    provider_extras: Option<&Value>,
    response_format: Option<&Value>,
) -> Vec<String> {
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut keys: Vec<String> = Vec::new();
    for tool in tools {
        match tool {
            ToolDef::Custom(_) => continue,
            ToolDef::Other(v) if is_chat_freeform_tool(v) => continue,
            ToolDef::Other(v) => {
                let Some(type_str) = v.get("type").and_then(|t| t.as_str()) else {
                    continue;
                };
                // The envelope-field namespace is minted only from the closed
                // repair table, never from a client-chosen tool type -- not
                // even one segment of a dotted type, which Bedrock key
                // normalization can reduce the type to.
                if crate::field_capability::token_reaches_field_namespace(type_str)
                    || token_reaches_beta_namespace(type_str)
                {
                    continue;
                }
                let key = canonical_tool_key(type_str);
                if key_reaches_model_access(key) {
                    continue;
                }
                if seen.insert(key.to_string()) {
                    keys.push(key.to_string());
                }
            }
        }
    }
    // The canonical top-level `response_format` directive is forwarded by
    // the router call sites (`req.response_format.as_ref()`), so a family
    // whose config marks `structured_output` unsupported routes away
    // proactively rather than being admitted and caught reactively.
    if needs_structured_output(tools, provider_extras, response_format)
        && seen.insert(STRUCTURED_OUTPUT_KEY.to_string())
    {
        keys.push(STRUCTURED_OUTPUT_KEY.to_string());
    }
    keys
}

/// Capabilities no request yields as a feature key by using them: each is read
/// off a response or a rejection, or handled outside the chain filter. A client
/// tool type of the same name says nothing about them.
const NOT_REQUEST_KEYS: [&str; 5] = [
    THINKING,
    PROMPT_CACHING,
    REASONING_REPLAY,
    PREFILL,
    CONTEXT_MANAGEMENT,
];

/// Whether a request that uses the capability `key` names can yield `key` as a
/// feature key, so the chain filter reads a learned refusal of it. `key` is a
/// catalog, tool or history key; the field and beta namespaces and
/// [`MODEL_ACCESS`] have their own readers and answer `false`.
///
/// The namespace of a qualified key (`reasoning_replay:<scheme>`) decides for
/// it. A key in a form [`derive_feature_keys`] never stores (a dated tool type)
/// is one no request looks up.
pub fn request_can_yield(key: &str) -> bool {
    let namespace = key.split_once(':').map_or(key, |(namespace, _)| namespace);
    if NOT_REQUEST_KEYS.contains(&namespace) {
        return false;
    }
    let tool = ToolDef::Other(serde_json::json!({ "type": key }));
    derive_feature_keys(&[tool], None, None) == [key]
}

/// Capability key for `tool_addition` / `tool_removal` blocks carried in a
/// prior `role: "system"` turn: mid-conversation tool changes. A model that
/// does not take them refuses the whole request, and the router learns that
/// per lane only after a retry with the blocks stripped succeeds.
pub const TOOL_CHANGES: &str = "tool_changes";

/// The content-block `type` tags that announce a mid-conversation tool
/// change.
const TOOL_CHANGE_BLOCK_TYPES: [&str; 2] = ["tool_addition", "tool_removal"];

/// Whether `part` is a `tool_addition` / `tool_removal` block. The canonical
/// model has no type for one, so it rides as the forward-compat catchall.
pub fn is_tool_change_block(part: &ContentPart) -> bool {
    matches!(part, ContentPart::Other { type_tag, .. }
        if TOOL_CHANGE_BLOCK_TYPES.contains(&type_tag.as_str()))
}

/// The feature keys a request's message history yields, for the sibling
/// derivation beside [`derive_feature_keys`]: [`TOOL_CHANGES`] when a
/// `role: "system"` turn carries a tool-change block. A block in any other
/// role yields nothing, since no egress forwards one there as a tool change.
/// Pure, like [`derive_feature_keys`].
pub fn derive_history_feature_keys(messages: &[Message]) -> Vec<String> {
    let carries_tool_change = messages.iter().any(|msg| {
        matches!(msg.role, Role::System)
            && matches!(&msg.content, MessageContent::Parts(parts)
                if parts.iter().any(is_tool_change_block))
    });
    if carries_tool_change {
        vec![TOOL_CHANGES.to_string()]
    } else {
        Vec::new()
    }
}

/// Whether any `.`-separated segment of a client tool `type` sits in the
/// beta-flag namespace. A beta key is minted only from the `anthropic-beta`
/// header path; Bedrock key normalization can reduce a dotted type to one
/// segment, so a segment alone must not reach it either.
fn token_reaches_beta_namespace(token: &str) -> bool {
    token
        .split('.')
        .any(crate::beta_capability::capability_key_is_beta)
}

/// Whether a canonical tool key is, or can be reduced by Bedrock key
/// normalization to, [`MODEL_ACCESS`], which only the router itself adds.
fn key_reaches_model_access(key: &str) -> bool {
    key.split('.').any(|segment| segment == MODEL_ACCESS)
}

/// True when the request needs constrained decoding; see
/// [`routectl_core::capability::requests_structured_output`], which the
/// egresses read too, so a request this keys as structured output is the one
/// an egress reports withheld when its body carries no such control.
fn needs_structured_output(
    tools: &[ToolDef],
    provider_extras: Option<&Value>,
    response_format: Option<&Value>,
) -> bool {
    routectl_core::capability::requests_structured_output(tools, provider_extras, response_format)
}

/// How a `tool_choice` directive forces tool use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolChoiceForce<'a> {
    /// Some tool must be called, the model picks which.
    AnyTool,
    /// The named tool must be called.
    Named(&'a str),
}

/// Classify `tool_choice` by the force it applies, or `None` when it
/// forces nothing. A bounded, syntactic read across the three dialects the
/// canonical slot carries verbatim: Anthropic (`{type:any}`,
/// `{type:tool,name}`), OpenAI (`"required"`, `{type:function,function:{name}}`)
/// and Converse (`{any:{}}`, `{tool:{name}}`). `auto`, `none`, a named force
/// with no usable name, and any unrecognized shape force nothing.
pub fn tool_choice_force(tool_choice: Option<&Value>) -> Option<ToolChoiceForce<'_>> {
    let choice = tool_choice?;
    if demands_some_call(choice) {
        return Some(ToolChoiceForce::AnyTool);
    }
    match choice {
        Value::String(s) => (s == "any").then_some(ToolChoiceForce::AnyTool),
        Value::Object(map) => match map.get("type").and_then(Value::as_str) {
            Some("tool") => named_force(map.get("name")),
            Some("function") => named_force(map.get("function").and_then(|f| f.get("name"))),
            Some(_) => None,
            None => named_force(map.get("tool").and_then(|t| t.get("name"))),
        },
        _ => None,
    }
}

/// Whether `tool_choice`, or one entry of its allowed-tools list, names a
/// hosted web search tool: by its type, or by a tool name in any dialect's
/// shape. A name one of the client's own tools, a function or a freeform tool,
/// holds means that tool.
pub fn names_search(choice: &Value, tools: &[ToolDef]) -> bool {
    let is_search_name = |name: &str| {
        !tools.iter().any(|td| client_tool_name(td) == Some(name))
            && (is_hosted_search_type(name)
                || tools.iter().any(|td| {
                    hosted_search_key(td).is_some()
                        && matches!(td, ToolDef::Other(v)
                            if v.get("name").and_then(Value::as_str) == Some(name))
                }))
    };
    choice.as_str().is_some_and(is_search_name)
        || names_search_type(choice)
        || named_tool(choice).is_some_and(is_search_name)
}

fn names_search_type(choice: &Value) -> bool {
    choice
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(is_hosted_search_type)
}

/// The name of a tool the client runs itself: a function or a freeform tool.
fn client_tool_name(td: &ToolDef) -> Option<&str> {
    match td {
        ToolDef::Custom(c) => Some(&c.name),
        ToolDef::Other(v) => freeform_tool_name(v),
    }
}

/// The tool name a `tool_choice` object or an allowed-tools entry carries.
fn named_tool(choice: &Value) -> Option<&str> {
    ["/name", "/function/name", "/custom/name", "/tool/name"]
        .iter()
        .find_map(|path| choice.pointer(path).and_then(Value::as_str))
}

/// Whether the allowed-tools entry `entry` allows `td`: by name when it
/// carries one, else by type.
fn entry_allows(entry: &Value, td: &ToolDef) -> bool {
    let named = named_tool(entry);
    if let Some(own) = client_tool_name(td) {
        return named == Some(own) && !names_search_type(entry);
    }
    match (td, named) {
        (ToolDef::Custom(_), _) => false,
        (ToolDef::Other(v), Some(name)) => v.get("name").and_then(Value::as_str) == Some(name),
        (ToolDef::Other(v), None) => v.get("type").is_some_and(|t| entry.get("type") == Some(t)),
    }
}

/// The entries of an allowed-tools `tool_choice` that demands a call to one
/// of them, in the flat Responses shape or the nested Chat one.
///
/// Only `mode: "required"` demands a call. The ingresses pass the object
/// through as sent, so a list can arrive with no mode; nothing in it then
/// asks for more than the `auto` a request with tools defaults to.
fn required_allowed_tools(tool_choice: &Value) -> Option<&[Value]> {
    if tool_choice.get("type").and_then(Value::as_str) != Some("allowed_tools") {
        return None;
    }
    let list = tool_choice.get("allowed_tools").unwrap_or(tool_choice);
    if list.get("mode").and_then(Value::as_str) != Some("required") {
        return None;
    }
    list.get("tools")?.as_array().map(Vec::as_slice)
}

/// The feature key of a hosted web search tool, or `None` for any other tool.
fn hosted_search_key(td: &ToolDef) -> Option<&str> {
    let ToolDef::Other(v) = td else {
        return None;
    };
    v.get("type")
        .and_then(Value::as_str)
        .filter(|tool_type| is_hosted_search_type(tool_type))
        .map(canonical_tool_key)
}

/// What a request that carries a hosted web search needs of it on one target.
/// The chain filter and the repair of a refused search both read this, so a
/// search one of them leaves out is never one the other insists on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchNeed {
    /// `tool_choice` forces search itself, or demands some tool call and no
    /// other tool it allows reaches the target.
    Required,
    /// Every tool the client declared is a hosted web search and calls are
    /// allowed: the request exists to search, though nothing demands it.
    Only,
    /// The client offers search beside other tools, or forbids calls, or asks
    /// for it by a Chat request's option: the turn runs without it.
    Optional,
}

/// The [`SearchNeed`] of `req`, or `None` when it carries no hosted web search
/// tool. `carries` answers whether the target's body would carry a given tool.
pub fn search_need(req: &ChatRequest, carries: impl Fn(&ToolDef) -> bool) -> Option<SearchNeed> {
    let tools = req.tools.as_deref().unwrap_or(&[]);
    if !tools.iter().any(is_hosted_search) {
        return None;
    }
    if offered_chat_search(req).is_some() {
        return Some(SearchNeed::Optional);
    }
    let reaches_another = |is_allowed: &dyn Fn(&ToolDef) -> bool| {
        tools
            .iter()
            .any(|td| !is_hosted_search(td) && carries(td) && is_allowed(td))
    };
    let is_required = req.tool_choice.as_ref().is_some_and(|choice| {
        if let Some(entries) = required_allowed_tools(choice) {
            return entries.iter().any(|entry| names_search(entry, tools))
                && !reaches_another(&|td| entries.iter().any(|entry| entry_allows(entry, td)));
        }
        names_search(choice, tools)
            || (tool_choice_force(Some(choice)) == Some(ToolChoiceForce::AnyTool)
                && !reaches_another(&|_| true))
    });
    Some(if is_required {
        SearchNeed::Required
    } else if tools.iter().all(is_hosted_search)
        && declared_outside_tools(req).all(declares_only_search)
        && !choice_forbids_calls(req.tool_choice.as_ref())
    {
        SearchNeed::Only
    } else {
        SearchNeed::Optional
    })
}

/// Whether `declared`, a tool a Responses client declared outside `req.tools`,
/// is a hosted web search or a namespace container of nothing else.
fn declares_only_search(declared: &Value) -> bool {
    is_hosted_search_tool(declared)
        || responses_namespace_members(declared)
            .is_some_and(|(_, mut members)| members.all(is_hosted_search_tool))
}

/// Whether the target's body carries a hosted web search tool of `req`.
pub fn sends_search(req: &ChatRequest, carries: impl Fn(&ToolDef) -> bool) -> bool {
    req.tools
        .iter()
        .flatten()
        .any(|td| is_hosted_search(td) && carries(td))
}

/// The feature key of each hosted web search tool of `req`, each once.
pub fn hosted_search_keys(req: &ChatRequest) -> Vec<&str> {
    let mut keys: Vec<&str> = Vec::new();
    for key in req.tools.iter().flatten().filter_map(hosted_search_key) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// Whether `td` is a hosted web search tool.
pub fn is_hosted_search(td: &ToolDef) -> bool {
    hosted_search_key(td).is_some()
}

/// What one target's body does with the tools behind a hosted web search key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchDelivery {
    /// The body carries at least one of them.
    Sent,
    /// The body carries none of them.
    Withheld,
}

/// How a target delivers the hosted web search tools behind `feature`, or
/// `None` when `feature` is not the key of one `req` carries. `carries` is as
/// in [`search_need`].
pub fn search_delivery(
    req: &ChatRequest,
    feature: &str,
    carries: impl Fn(&ToolDef) -> bool,
) -> Option<SearchDelivery> {
    let tools = req.tools.as_deref().unwrap_or(&[]);
    let mut behind_key = tools
        .iter()
        .filter(|td| hosted_search_key(td) == Some(feature))
        .peekable();
    behind_key.peek()?;
    Some(if behind_key.any(carries) {
        SearchDelivery::Sent
    } else {
        SearchDelivery::Withheld
    })
}

/// The key [`derive_feature_keys`] gives a flat Responses freeform tool.
pub const FREEFORM_TOOL: &str = "custom";

/// The features [`freeform_withheld`] judges.
pub const FREEFORM_KEYS: [&str; 2] = [FREEFORM_TOOL, FORCED_TOOL_CHOICE];

/// Whether a target's body leaves out what `feature` stands for because it is
/// a freeform tool, or a `tool_choice` that names one or has no tool left to
/// call, that the target is not sent. The turn runs without it, so the
/// target's answer says nothing about the feature. `carries` is as in
/// [`search_delivery`].
pub fn freeform_withheld(
    req: &ChatRequest,
    feature: &str,
    carries: impl Fn(&ToolDef) -> bool,
    withholds_choice: impl FnOnce() -> bool,
) -> bool {
    let tools = req.tools.as_deref().unwrap_or(&[]);
    let mints_key = |td: &&ToolDef| {
        matches!(td, ToolDef::Other(v) if !is_chat_freeform_tool(v)
            && v.get("type").and_then(Value::as_str) == Some(FREEFORM_TOOL))
    };
    match feature {
        FREEFORM_TOOL => {
            let mut freeform = tools.iter().filter(mints_key).peekable();
            freeform.peek().is_some() && !freeform.any(carries)
        }
        FORCED_TOOL_CHOICE => withholds_choice(),
        _ => false,
    }
}

fn named_force(name: Option<&Value>) -> Option<ToolChoiceForce<'_>> {
    name.and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(ToolChoiceForce::Named)
}

/// The capability key for a built-in tool `type`: the type with its date
/// suffix stripped ([`strip_date_suffix`]), except that the bare `computer`
/// type keys as [`COMPUTER_USE`], the name operator overrides and `essential`
/// lists already use. Every other type, including
/// `computer_toolset`, keys as itself.
pub fn canonical_tool_key(tool_type: &str) -> &str {
    match strip_date_suffix(tool_type) {
        "computer" => COMPUTER_USE,
        key => key,
    }
}

/// Strip a trailing `-YYYYMMDD` or `_YYYYMMDD` suffix if present.
/// Returns the input unchanged when the trailing 9 chars don't match
/// the date pattern (separator byte + 8 ASCII digits).
pub fn strip_date_suffix(s: &str) -> &str {
    if s.len() < 9 {
        return s;
    }
    let bytes = s.as_bytes();
    let suffix_start = s.len() - 9;
    let sep = bytes[suffix_start];
    if sep != b'-' && sep != b'_' {
        return s;
    }
    let date_bytes = &bytes[suffix_start + 1..];
    if date_bytes.iter().all(u8::is_ascii_digit) {
        &s[..suffix_start]
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::CustomTool;
    use serde_json::json;

    fn custom_tool(name: &str) -> ToolDef {
        ToolDef::Custom(CustomTool {
            name: name.into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })
    }

    #[test]
    fn strip_date_suffix_handles_dash() {
        assert_eq!(strip_date_suffix("web-search-20250305"), "web-search");
    }

    #[test]
    fn strip_date_suffix_handles_underscore() {
        assert_eq!(strip_date_suffix("web_search_20250305"), "web_search");
        assert_eq!(strip_date_suffix("computer_use_20250124"), "computer_use");
    }

    #[test]
    fn strip_date_suffix_no_match_passes_through() {
        assert_eq!(strip_date_suffix("web_search"), "web_search");
        assert_eq!(strip_date_suffix("custom_tool"), "custom_tool");
    }

    #[test]
    fn strip_date_suffix_short_string_passes_through() {
        // Less than 9 chars total -- no trailing date pattern fits.
        assert_eq!(strip_date_suffix("abc"), "abc");
        assert_eq!(strip_date_suffix("12345678"), "12345678");
    }

    #[test]
    fn strip_date_suffix_non_digit_after_separator_passes_through() {
        // Has 9-char tail but tail isn't separator-then-8-digits.
        assert_eq!(strip_date_suffix("foo-bar20250305"), "foo-bar20250305");
        assert_eq!(
            strip_date_suffix("web_search_abcdef12"),
            "web_search_abcdef12"
        );
    }

    #[test]
    fn strip_date_suffix_separator_alone_passes_through() {
        // Exactly 9 chars but not separator + 8 digits.
        assert_eq!(strip_date_suffix("a_bcdefgh"), "a_bcdefgh");
    }

    fn strict_custom_tool(name: &str, strict: Option<bool>) -> ToolDef {
        ToolDef::Custom(CustomTool {
            name: name.into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: None,
            defer_loading: None,
            strict,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })
    }

    fn history_turn(role: routectl_core::Role, parts: serde_json::Value) -> Message {
        Message {
            refusal: None,
            role,
            content: MessageContent::Parts(
                serde_json::from_value(parts).expect("client blocks decode"),
            ),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    #[test]
    fn a_tool_change_block_in_a_system_turn_yields_the_tool_changes_key() {
        use routectl_core::Role;
        let text = json!({"type": "text", "text": "note"});
        let addition = json!({"type": "tool_addition", "tools": [{"name": "lookup"}]});
        let removal = json!({"type": "tool_removal", "tools": [{"name": "lookup"}]});
        let rows: [(&str, Vec<Message>, bool); 6] = [
            (
                "addition in a system turn",
                vec![history_turn(Role::System, json!([addition, text]))],
                true,
            ),
            (
                "removal in a system turn",
                vec![history_turn(Role::System, json!([removal]))],
                true,
            ),
            (
                "text-only system turn",
                vec![history_turn(Role::System, json!([text]))],
                false,
            ),
            (
                "addition in a user turn",
                vec![history_turn(Role::User, json!([addition]))],
                false,
            ),
            (
                "another unknown block in a system turn",
                vec![history_turn(
                    Role::System,
                    json!([{"type": "future_block"}]),
                )],
                false,
            ),
            ("no messages", vec![], false),
        ];
        for (name, messages, expected) in rows {
            let keys = derive_history_feature_keys(&messages);

            let want: Vec<String> = if expected {
                vec![TOOL_CHANGES.to_string()]
            } else {
                Vec::new()
            };
            assert_eq!(keys, want, "{name}");
        }
    }

    #[test]
    fn derive_returns_empty_for_no_tools() {
        assert!(derive_feature_keys(&[], None, None).is_empty());
    }

    #[test]
    fn derive_returns_empty_for_only_custom_tools() {
        let tools = vec![custom_tool("calc"), custom_tool("send_email")];
        assert!(derive_feature_keys(&tools, None, None).is_empty());
    }

    /// Mutation checks: drop the namespace refusal in `derive_feature_keys` ->
    /// red; reduce it to a whole-token test -> red on the dotted types.
    #[test]
    fn derive_skips_a_tool_type_in_the_field_namespace() {
        let key = crate::field_capability::field_capability_key("thinking.enabled.display")
            .expect("a qualified path");
        let segment = crate::field_capability::field_capability_key("thinking").expect("a path");
        let tools = vec![
            ToolDef::Other(json!({ "type": key })),
            ToolDef::Other(json!({ "type": format!(".{segment}.enabled") })),
            ToolDef::Other(json!({ "type": format!("toolConfig.{segment}") })),
            ToolDef::Other(json!({ "type": format!("additionalModelRequestFields.{segment}") })),
            ToolDef::Other(json!({ "type": "web_search_20250305" })),
        ];
        assert_eq!(derive_feature_keys(&tools, None, None), vec!["web_search"]);
    }

    /// Mutation check: drop the beta refusal in `derive_feature_keys` -> red.
    #[test]
    fn derive_skips_a_tool_type_in_the_beta_namespace() {
        let key = crate::beta_capability::beta_capability_key("context-management-2025-06-27")
            .expect("a well-formed flag");
        let tools = vec![
            ToolDef::Other(json!({ "type": key })),
            ToolDef::Other(json!({ "type": format!("toolConfig.{key}") })),
            ToolDef::Other(json!({ "type": format!("additionalModelRequestFields.{key}") })),
            ToolDef::Other(json!({ "type": "web_search_20250305" })),
        ];
        assert_eq!(derive_feature_keys(&tools, None, None), vec!["web_search"]);
    }

    #[test]
    fn derive_extracts_web_search_from_anthropic_builtin() {
        let tools = vec![ToolDef::Other(json!({
            "type": "web_search_20250305",
            "name": "search"
        }))];
        assert_eq!(derive_feature_keys(&tools, None, None), vec!["web_search"]);
    }

    #[test]
    fn derive_keys_the_dated_computer_type_as_computer_use() {
        let tools = vec![ToolDef::Other(json!({
            "type": "computer_20250124",
            "name": "computer"
        }))];
        assert_eq!(
            derive_feature_keys(&tools, None, None),
            vec!["computer_use"]
        );
    }

    #[test]
    fn derive_keeps_computer_toolset_as_its_own_key() {
        let tools = vec![ToolDef::Other(json!({
            "type": "computer_toolset_20260801",
            "name": "computer"
        }))];
        assert_eq!(
            derive_feature_keys(&tools, None, None),
            vec!["computer_toolset"]
        );
    }

    #[test]
    fn canonical_tool_key_maps_only_the_bare_computer_type() {
        for (tool_type, expected) in [
            ("computer_20250124", "computer_use"),
            ("computer", "computer_use"),
            ("computer_use_20250124", "computer_use"),
            ("computer_toolset_20260801", "computer_toolset"),
            ("web_search_20250305", "web_search"),
            ("advisor", "advisor"),
        ] {
            assert_eq!(canonical_tool_key(tool_type), expected, "{tool_type}");
        }
    }

    #[test]
    fn derive_emits_structured_output_when_output_config_format_present() {
        // Anthropic structured outputs land at
        // provider_extras["output_config"]["format"]; a non-null format
        // object means the request needs constrained decoding.
        let extras = json!({
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "schema": {"type": "object"}
                }
            }
        });
        let keys = derive_feature_keys(&[], Some(&extras), None);
        assert_eq!(keys, vec!["structured_output"]);
    }

    #[test]
    fn derive_no_structured_output_when_output_config_without_format() {
        // output_config present but carrying no `format` -> not a
        // structured-output request, no key emitted.
        let extras = json!({
            "output_config": {
                "effort": "high"
            }
        });
        assert!(derive_feature_keys(&[], Some(&extras), None).is_empty());
    }

    #[test]
    fn derive_no_structured_output_when_format_is_null() {
        // An explicit null format is the same as absent -- no constraint.
        let extras = json!({
            "output_config": {
                "format": null
            }
        });
        assert!(derive_feature_keys(&[], Some(&extras), None).is_empty());
    }

    #[test]
    fn derive_no_structured_output_when_extras_not_object() {
        // provider_extras that is not an object (e.g. a bare array)
        // cannot carry output_config; no key.
        let extras = json!([1, 2, 3]);
        assert!(derive_feature_keys(&[], Some(&extras), None).is_empty());
    }

    #[test]
    fn derive_emits_structured_output_for_strict_custom_tool() {
        // A strict custom tool relies on constrained decoding too.
        let tools = vec![strict_custom_tool("lookup", Some(true))];
        assert_eq!(
            derive_feature_keys(&tools, None, None),
            vec!["structured_output"]
        );
    }

    #[test]
    fn derive_no_structured_output_for_non_strict_custom_tool() {
        // strict: Some(false) and strict: None both mean no constraint.
        let off = vec![strict_custom_tool("lookup", Some(false))];
        assert!(derive_feature_keys(&off, None, None).is_empty());
        let unset = vec![strict_custom_tool("lookup", None)];
        assert!(derive_feature_keys(&unset, None, None).is_empty());
    }

    #[test]
    fn derive_emits_structured_output_for_strict_other_tool() {
        // A forward-compat Other tool carrying "strict": true also
        // demands constrained decoding.
        let tools = vec![ToolDef::Other(json!({
            "type": "some_builtin",
            "name": "thing",
            "strict": true
        }))];
        let keys = derive_feature_keys(&tools, None, None);
        // The Other tool also carries a `type`, so its tool-type key must
        // co-occur with structured_output (tool-type first, SO appended).
        assert_eq!(
            keys,
            vec!["some_builtin".to_string(), "structured_output".to_string()]
        );
    }

    fn chat_tool(value: Value) -> ToolDef {
        serde_json::from_value(value).expect("a Chat function tool")
    }

    #[test]
    fn derive_mints_no_function_key_for_a_chat_function_tool() {
        let tools = vec![chat_tool(json!({
            "type": "function",
            "function": {"name": "lookup", "parameters": {"type": "object"}}
        }))];
        assert!(derive_feature_keys(&tools, None, None).is_empty());
    }

    #[test]
    fn derive_emits_structured_output_for_a_strict_chat_function_tool() {
        let tools = vec![chat_tool(json!({
            "type": "function",
            "function": {"name": "lookup", "parameters": {"type": "object"}, "strict": true}
        }))];
        assert_eq!(
            derive_feature_keys(&tools, None, None),
            vec!["structured_output"]
        );
    }

    #[test]
    fn derive_appends_structured_output_after_tool_type_keys() {
        // structured_output co-occurring with a web_search tool: both
        // keys present, tool-type key first, structured_output appended.
        let tools = vec![ToolDef::Other(json!({
            "type": "web_search_20250305",
            "name": "search"
        }))];
        let extras = json!({
            "output_config": { "format": {"type": "json_schema"} }
        });
        assert_eq!(
            derive_feature_keys(&tools, Some(&extras), None),
            vec!["web_search".to_string(), "structured_output".to_string()]
        );
    }

    #[test]
    fn derive_dedups_structured_output_from_both_sources() {
        // A strict custom tool AND an output_config.format both fire;
        // the key appears exactly once.
        let tools = vec![strict_custom_tool("lookup", Some(true))];
        let extras = json!({
            "output_config": { "format": {"type": "json_schema"} }
        });
        assert_eq!(
            derive_feature_keys(&tools, Some(&extras), None),
            vec!["structured_output".to_string()]
        );
    }

    #[test]
    fn derive_dedups_multiple_versions_of_same_feature() {
        // `web_search_20250305` and `web_search_20251102` both reduce
        // to `web_search`; the deduper keeps only one entry.
        let tools = vec![
            ToolDef::Other(json!({"type": "web_search_20250305", "name": "search"})),
            ToolDef::Other(json!({"type": "web_search_20251102", "name": "search"})),
        ];
        assert_eq!(derive_feature_keys(&tools, None, None), vec!["web_search"]);
    }

    #[test]
    fn derive_keeps_distinct_features_in_order() {
        // Multiple distinct features keep first-seen order so the log
        // / error message lists them deterministically.
        let tools = vec![
            ToolDef::Other(json!({"type": "web_search_20250305", "name": "search"})),
            ToolDef::Other(json!({"type": "computer_use_20250124", "name": "computer"})),
        ];
        assert_eq!(
            derive_feature_keys(&tools, None, None),
            vec!["web_search".to_string(), "computer_use".to_string()]
        );
    }

    #[test]
    fn derive_skips_other_with_non_string_type() {
        let tools = vec![ToolDef::Other(json!({
            "type": 42,
            "name": "weird"
        }))];
        assert!(derive_feature_keys(&tools, None, None).is_empty());
    }

    #[test]
    fn derive_skips_other_without_type_field() {
        let tools = vec![ToolDef::Other(json!({
            "name": "no_type"
        }))];
        assert!(derive_feature_keys(&tools, None, None).is_empty());
    }

    #[test]
    fn derive_keeps_custom_and_other_in_mixed_list() {
        // Custom tools get skipped; Other tools contribute their key.
        let tools = vec![
            custom_tool("calc"),
            ToolDef::Other(json!({"type": "web_search_20250305", "name": "search"})),
        ];
        assert_eq!(derive_feature_keys(&tools, None, None), vec!["web_search"]);
    }

    #[test]
    fn a_chat_freeform_tool_mints_no_key_and_a_flat_custom_kind_still_does() {
        let nested = ToolDef::Other(json!({"type": "custom", "custom": {"name": "free"}}));
        let flat = ToolDef::Other(json!({"type": "custom", "name": "free"}));

        assert!(derive_feature_keys(&[nested], None, None).is_empty());
        assert_eq!(derive_feature_keys(&[flat], None, None), vec!["custom"]);

        let strict = |mut tool: Value| {
            tool["strict"] = json!(true);
            derive_feature_keys(&[ToolDef::Other(tool)], None, None)
        };
        assert!(strict(json!({"type": "custom", "custom": {"name": "free"}})).is_empty());
        assert_eq!(
            strict(json!({"type": "custom", "name": "free"})),
            vec!["custom", "structured_output"]
        );
    }

    #[test]
    fn derive_handles_unversioned_other_type() {
        // Some upstreams ship unversioned built-in tool types; those
        // pass through verbatim as the feature key.
        let tools = vec![ToolDef::Other(json!({"type": "bash", "name": "bash"}))];
        assert_eq!(derive_feature_keys(&tools, None, None), vec!["bash"]);
    }

    #[test]
    fn needs_structured_output_true_for_json_schema_response_format() {
        // The OpenAI-chat / Responses ingresses populate the canonical
        // response_format slot; a json_schema directive needs constrained
        // decoding, so the gate-input predicate must fire.
        let rf = json!({
            "type": "json_schema",
            "json_schema": {"name": "r", "schema": {"type": "object"}}
        });
        assert!(needs_structured_output(&[], None, Some(&rf)));
    }

    #[test]
    fn needs_structured_output_true_for_json_object_response_format() {
        let rf = json!({"type": "json_object"});
        assert!(needs_structured_output(&[], None, Some(&rf)));
    }

    #[test]
    fn needs_structured_output_false_for_text_response_format() {
        // A plain-text directive is not a structured-output request.
        let rf = json!({"type": "text"});
        assert!(!needs_structured_output(&[], None, Some(&rf)));
    }

    #[test]
    fn needs_structured_output_false_when_response_format_absent() {
        assert!(!needs_structured_output(&[], None, None));
    }

    #[test]
    fn derive_feature_keys_forwards_response_format_json_schema() {
        // The router call sites forward `req.response_format.as_ref()`, so a
        // canonical json_schema directive with no tools and no output_config
        // still derives `structured_output` here -- the proactive route-away
        // leg for a family that cannot enforce constrained decoding.
        let rf = json!({
            "type": "json_schema",
            "json_schema": {"name": "r", "schema": {"type": "object"}}
        });
        assert_eq!(
            derive_feature_keys(&[], None, Some(&rf)),
            vec!["structured_output".to_string()]
        );
    }

    #[test]
    fn tool_choice_force_classifies_general_forces_in_every_dialect() {
        // Anthropic `any`, OpenAI `required` (bare and typed), and the
        // Converse `{any:{}}` union member all force SOME tool.
        for tc in [
            json!({"type": "any"}),
            json!("required"),
            json!("any"),
            json!({"type": "required"}),
            json!({"any": {}}),
        ] {
            assert_eq!(
                tool_choice_force(Some(&tc)),
                Some(ToolChoiceForce::AnyTool),
                "tool_choice {tc}"
            );
        }
    }

    #[test]
    fn tool_choice_force_classifies_named_forces_in_every_dialect() {
        // Anthropic `{type:tool,name}`, OpenAI `{type:function,function:{name}}`,
        // and Converse `{tool:{name}}` each force the tool they name.
        for tc in [
            json!({"type": "tool", "name": "lookup"}),
            json!({"type": "function", "function": {"name": "lookup"}}),
            json!({"tool": {"name": "lookup"}}),
        ] {
            assert_eq!(
                tool_choice_force(Some(&tc)),
                Some(ToolChoiceForce::Named("lookup")),
                "tool_choice {tc}"
            );
        }
    }

    #[test]
    fn tool_choice_force_is_none_for_auto_none_absent_and_unreadable_shapes() {
        // Auto and none in every spelling, a named force with no usable name
        // (no egress can send it as a force), and non-directive JSON all
        // force nothing.
        for tc in [
            json!("auto"),
            json!("none"),
            json!({"type": "auto"}),
            json!({"type": "none"}),
            json!({"auto": {}}),
            json!({"type": "tool"}),
            json!({"type": "tool", "name": ""}),
            json!({"type": "function", "function": {}}),
            json!({"tool": {}}),
            json!({"type": "something_new"}),
            json!(null),
            json!(true),
            json!(["any"]),
        ] {
            assert_eq!(tool_choice_force(Some(&tc)), None, "tool_choice {tc}");
        }
        assert_eq!(tool_choice_force(None), None);
    }

    #[test]
    fn derive_feature_keys_ignores_text_response_format() {
        // A plain-text directive is not a structured-output request, so no
        // key is derived even when it is forwarded.
        let rf = json!({"type": "text"});
        assert!(derive_feature_keys(&[], None, Some(&rf)).is_empty());
    }
}
