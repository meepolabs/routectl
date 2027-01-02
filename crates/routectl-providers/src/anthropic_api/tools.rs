//! Canonical `req.tools` + `req.tool_choice` -> Anthropic wire
//! translation.
//!
//! `translate_tool_carrying` maps a `ToolDef` onto an `AnthropicTool`: typed
//! `CustomTool` carries cache_control / defer_loading / strict / type
//! tag through (an OpenAI Chat function arrives here already parsed into
//! `CustomTool`); a `ToolDef::Other` that is sent goes verbatim as
//! `AnthropicTool::Builtin`.
//! `translate_tools` runs that over a request's list after withholding
//! the OpenAI Responses hosted tools: the hosted-MCP tool (`type: "mcp"`),
//! whose credentials must not reach an Anthropic-shaped upstream, and the
//! hosted web search tool (`type: "web_search"` and its preview and dated
//! forms), whose type an Anthropic-format upstream rejects. A freeform tool,
//! which has no JSON schema and no Anthropic equivalent, is withheld the same
//! way. A Chat or Responses client's other tools that are no functions are
//! withheld whatever their type: only an Anthropic client's, or a library
//! caller's, are written in this format. A `tool_choice` naming one is
//! withheld with it.
//! `translate_tool_choice` maps OpenAI / Anthropic tool_choice shapes
//! onto the Anthropic `{type:auto|any|tool}` form.

use std::collections::HashSet;

use serde_json::{Value, json};

pub use routectl_core::tool_def::is_hosted_search_type;
use routectl_core::tool_def::{
    FreeformLoss, RESPONSES_HOSTED_WEB_SEARCH_TYPES, choice_forbids_calls,
    choice_names_left_out_freeform, declares_tools, demands_a_call_without_tools,
    holds_freeform_tool, left_out_selection,
};
use routectl_core::wire_check::{EditKind, EditSite, EgressKind, WireTap, forwards_unknowns};
use routectl_core::{ChatRequest, CustomTool, ToolDef, TranslationKey};

use super::carriers::Carriers;
use super::types::AnthropicTool;

/// Anthropic `tool_choice.type` values that force tool use. Pairing
/// either with `thinking` causes a 400 (extended-thinking docs).
pub(super) const TOOL_CHOICE_TYPE_ANY: &str = "any";
pub(super) const TOOL_CHOICE_TYPE_TOOL: &str = "tool";

fn translate_custom_tool(c: &CustomTool, carriers: Carriers) -> AnthropicTool {
    AnthropicTool::Custom {
        name: c.name.clone(),
        description: c.description.clone(),
        input_schema: c.input_schema.clone(),
        cache_control: c.cache_control.clone(),
        defer_loading: c.defer_loading,
        strict: c.strict,
        type_tag: c.type_tag.clone(),
        extras: carriers.custom_tool(c),
    }
}

/// Translate one tool, a typed custom tool also emitting the members
/// `carriers` lets it carry.
fn translate_tool_carrying(td: &ToolDef, carriers: Carriers) -> AnthropicTool {
    match td {
        ToolDef::Custom(c) => translate_custom_tool(c, carriers),
        ToolDef::Other(v) => AnthropicTool::Builtin(v.clone()),
    }
}

/// The OpenAI Responses hosted-MCP tool `type`. Anthropic's own connector
/// types (`mcp_toolset`, the `mcp_servers` body field) are distinct and are
/// not matched.
pub const RESPONSES_HOSTED_MCP_TYPE: &str = "mcp";

/// A foreign tool an Anthropic-shaped body withholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostedTool {
    /// Carries the caller's remote-server credentials; no Anthropic
    /// equivalent.
    Mcp,
    /// An Anthropic-format upstream refuses the whole request on its type.
    WebSearch,
}

fn hosted_tool_of_type(tool_type: &str) -> Option<HostedTool> {
    if tool_type == RESPONSES_HOSTED_MCP_TYPE {
        Some(HostedTool::Mcp)
    } else if RESPONSES_HOSTED_WEB_SEARCH_TYPES.contains(&tool_type) {
        Some(HostedTool::WebSearch)
    } else {
        None
    }
}

/// Whether an Anthropic-shaped body carries no tools at all under
/// `tool_choice`: the bare OpenAI `"none"`, which has no Anthropic form.
pub(super) fn choice_suppresses_tools(tool_choice: Option<&Value>) -> bool {
    matches!(tool_choice, Some(Value::String(s)) if s == "none")
}

/// The client's index of each tool in `req.tools`, in order: the places no
/// earlier step declared a tool removed from. The tools a Responses client
/// declares inside a namespace have no place of their own, so only an
/// Anthropic client's are named exactly.
pub fn client_places(req: &ChatRequest) -> impl Iterator<Item = usize> {
    let removed: HashSet<usize> = req
        .routectl_internal
        .declared_edits
        .iter()
        .filter(|edit| edit.kind() == EditKind::Remove)
        .filter_map(|edit| edit.path().strip_prefix("/tools/")?.parse().ok())
        .collect();
    (0..).filter(move |place| !removed.contains(place))
}

/// Where a tool of an assembled Anthropic-shaped body comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentToolPlace {
    /// Its index in `req.tools`.
    pub canonical: usize,
    /// Its index in the client's own list.
    pub client: usize,
}

/// The place of each tool in the body assembled from `req`, in the body's
/// order.
fn places_of_sent(req: &ChatRequest) -> impl Iterator<Item = SentToolPlace> {
    client_places(req)
        .zip(req.tools.iter().flatten().enumerate())
        .filter(|(_, (_, td))| carries_tool(req, td))
        .map(|(client, (canonical, _))| SentToolPlace { canonical, client })
}

/// The place of tool `index` of the body assembled from `req`, or `None` when
/// that body has no such tool. A cloak that sorts the tools runs on that body
/// later, so its order is not known here.
#[must_use]
pub fn place_of_sent_tool(req: &ChatRequest, index: usize) -> Option<SentToolPlace> {
    places_of_sent(req).nth(index)
}

/// The client's index of each tool in the body assembled from `req`, in the
/// body's order.
pub(super) fn client_places_of_sent(req: &ChatRequest) -> Vec<usize> {
    places_of_sent(req).map(|place| place.client).collect()
}

/// Whether an Anthropic-shaped body carries `td`, one of `req.tools`.
pub fn carries_tool(req: &ChatRequest, td: &ToolDef) -> bool {
    !choice_suppresses_tools(req.tool_choice.as_ref()) && withhold_of(req, td).is_none()
}

/// Whether the tools of `req` that are no functions are written in Anthropic's
/// format: an Anthropic client's, and a library caller's. The three
/// Anthropic-shaped bodies send one wire dialect, so the direct kind decides
/// for all of them.
pub fn speaks_builtins(req: &ChatRequest) -> bool {
    forwards_unknowns(req.routectl_internal.provenance, EgressKind::AnthropicApi)
}

/// Whether `td` is the element of `req.tools` that routectl wrote itself; a
/// client's tool with the same content is another element.
fn is_own_search(req: &ChatRequest, td: &ToolDef) -> bool {
    let own = req
        .routectl_internal
        .claude_search_at
        .and_then(|at| req.tools.as_deref()?.get(at));
    own.is_some_and(|own| std::ptr::eq(own, td))
}

/// Why an Anthropic-shaped body leaves a tool out.
#[derive(Debug, Clone, Copy)]
enum Withhold<'t> {
    Freeform,
    Hosted(HostedTool, &'t str),
    /// Any other tool that is no function, of a client of another format.
    Builtin(Option<&'t str>),
}

fn withhold_of<'t>(req: &ChatRequest, td: &'t ToolDef) -> Option<Withhold<'t>> {
    let ToolDef::Other(v) = td else {
        return None;
    };
    if holds_freeform_tool(v) {
        Some(Withhold::Freeform)
    } else if let Some((kind, tool_type)) = withheld_kind(v) {
        Some(Withhold::Hosted(kind, tool_type))
    } else {
        (!speaks_builtins(req) && !is_own_search(req, td)).then(|| Withhold::Builtin(type_tag(v)))
    }
}

fn type_tag(v: &Value) -> Option<&str> {
    v.as_object()?.get("type")?.as_str()
}

/// Whether `req.tool_choice` is left out with a freeform tool: it names one,
/// or has the `custom` form, which the Messages format does not have.
pub(super) fn withholds_freeform_choice(req: &ChatRequest) -> bool {
    let choice = req.tool_choice.as_ref();
    choice.and_then(type_tag) == Some("custom")
        || choice_names_left_out_freeform(req, |td| carries_tool(req, td))
}

/// The tool that is no function which `req.tool_choice` selects and a client of
/// another format is not sent: its own value, or the choice's when that selects
/// by kind.
fn left_out_by_choice(req: &ChatRequest) -> Option<&Value> {
    if speaks_builtins(req) {
        return None;
    }
    left_out_selection(req, |td| carries_tool(req, td))
}

/// Whether an Anthropic-shaped body leaves out `req.tool_choice`, or sends
/// `auto` for it, because what it asks for was left out: a freeform tool,
/// another that is no function, or every tool the client declared.
pub fn withholds_choice(req: &ChatRequest) -> bool {
    withholds_freeform_choice(req)
        || left_out_by_choice(req).is_some()
        || (declares_tools(req) && demands_a_call_without_tools(req, |td| carries_tool(req, td)))
}

/// The withheld hosted tool `v`, a tool or a `tool_choice` naming one, stands for.
fn withheld_kind(v: &Value) -> Option<(HostedTool, &str)> {
    let tool_type = type_tag(v)?;
    hosted_tool_of_type(tool_type).map(|kind| (kind, tool_type))
}

/// What one request withheld of one hosted tool.
#[derive(Debug, Default)]
struct WithheldCount {
    tools: usize,
    tool_choice: bool,
}

impl WithheldCount {
    const fn any(&self) -> bool {
        self.tools > 0 || self.tool_choice
    }

    const fn add(&mut self, site: Site) {
        match site {
            Site::Tool => self.tools += 1,
            Site::ToolChoice => self.tool_choice = true,
        }
    }
}

/// Per-request record of the tools withheld from an Anthropic-shaped body
/// (Responses hosted, freeform, and any other that is no function of a client
/// of another format): the tools themselves and a `tool_choice` naming one.
/// All but the freeform ones are recorded by [`translate_tools`] and
/// [`translate_tool_choice_withholding_tools`], the freeform loss by
/// [`Self::note_freeform`]; [`Self::warn`] emits the request's WARNs, and only
/// the caller that owns the request's telemetry lane counts it.
#[must_use = "a withhold tally counts nothing until its lane flushes it"]
#[derive(Debug, Default)]
pub struct ToolWithholdTally {
    mcp: WithheldCount,
    web_search: WithheldCount,
    freeform: FreeformLoss,
    web_search_types: Vec<TranslationKey>,
    builtin: WithheldCount,
    builtin_types: Vec<TranslationKey>,
}

impl ToolWithholdTally {
    pub const fn mcp_withheld(&self) -> bool {
        self.mcp.any()
    }

    pub const fn web_search_withheld(&self) -> bool {
        self.web_search.any()
    }

    pub const fn note_freeform(&mut self, loss: FreeformLoss) {
        self.freeform = loss;
    }

    pub const fn freeform_withheld(&self) -> bool {
        self.freeform.any()
    }

    /// The capability key of each withheld web search type, first-seen order.
    pub fn web_search_keys(&self) -> &[TranslationKey] {
        &self.web_search_types
    }

    pub const fn builtin_withheld(&self) -> bool {
        self.builtin.any()
    }

    /// The capability key of each tool type [`Self::builtin_withheld`] stands
    /// for, first-seen order.
    pub fn builtin_keys(&self) -> &[TranslationKey] {
        &self.builtin_types
    }

    fn record(&mut self, kind: HostedTool, tool_type: &str, site: Site) {
        let count = match kind {
            HostedTool::Mcp => &mut self.mcp,
            HostedTool::WebSearch => {
                push_key(&mut self.web_search_types, tool_type);
                &mut self.web_search
            }
        };
        count.add(site);
    }

    /// Record nothing for a background probe: it is routectl's own traffic.
    fn record_builtin(&mut self, req: &ChatRequest, tool_type: Option<&str>, site: Site) {
        if req.routectl_internal.background_probe {
            return;
        }
        if let Some(tool_type) = tool_type {
            push_key(&mut self.builtin_types, tool_type);
        }
        self.builtin.add(site);
    }

    /// At most one WARN per kind of loss per request, carrying only
    /// counts: the label, URL, tool name, filters and credentials are never
    /// logged.
    pub(crate) fn warn(&self, provider_id: &str) {
        if self.mcp.any() {
            tracing::warn!(
                provider = provider_id,
                tool_type = RESPONSES_HOSTED_MCP_TYPE,
                count = self.mcp.tools,
                tool_choice_withheld = self.mcp.tool_choice,
                "anthropic-shaped egress: Responses hosted-MCP tool withheld (no Anthropic \
                 equivalent; its credentials are not forwarded)",
            );
        }
        if self.web_search.any() {
            tracing::warn!(
                provider = provider_id,
                count = self.web_search.tools,
                tool_choice_withheld = self.web_search.tool_choice,
                "anthropic-shaped egress: Responses hosted web search tool withheld (the \
                 Anthropic Messages format has no tool of that type); the turn runs without it",
            );
        }
        if self.builtin.any() {
            tracing::warn!(
                provider = provider_id,
                count = self.builtin.tools,
                tool_choice_withheld = self.builtin.tool_choice,
                "anthropic-shaped egress: tool that is no function withheld (the client's format \
                 is not Anthropic's); the turn runs without it. To use such a tool, route the \
                 request to an openai-responses provider that is not on Bedrock Mantle",
            );
        }
        crate::withheld_capability::warn_freeform_loss(provider_id, self.freeform);
    }
}

fn push_key(keys: &mut Vec<TranslationKey>, tool_type: &str) {
    if let Some(key) = TranslationKey::from_tool_type(tool_type)
        && !keys.contains(&key)
    {
        keys.push(key);
    }
}

#[derive(Debug, Clone, Copy)]
enum Site {
    Tool,
    ToolChoice,
}

/// Translate the request's tool list for an Anthropic-shaped body.
///
/// The Responses hosted tools are withheld rather than forwarded as
/// builtins: a hosted-MCP tool carries the caller's remote-server
/// credentials (`authorization`, `headers`) and has no Anthropic equivalent,
/// and an Anthropic-format upstream rejects the whole request on the
/// undated hosted web search type. A freeform tool is withheld because
/// it has no Anthropic equivalent, and any other that is no function when the
/// client's format is not Anthropic's ([`speaks_builtins`]).
pub(super) fn translate_tools(
    req: &ChatRequest,
    tally: &mut ToolWithholdTally,
    tap: Option<&WireTap>,
    carriers: Carriers,
) -> Vec<AnthropicTool> {
    let tools = req.tools.as_deref().unwrap_or_default();
    let mut out = Vec::with_capacity(tools.len());
    for (index, td) in client_places(req).zip(tools) {
        match withhold_of(req, td) {
            None => {
                out.push(translate_tool_carrying(td, carriers));
                continue;
            }
            Some(Withhold::Hosted(kind, tool_type)) => tally.record(kind, tool_type, Site::Tool),
            Some(Withhold::Builtin(tool_type)) => tally.record_builtin(req, tool_type, Site::Tool),
            Some(Withhold::Freeform) => {}
        }
        super::wire_edits::declare(
            tap,
            EditSite::HostedToolWithhold,
            format!("/tools/{index}"),
            EditKind::Remove,
        );
    }
    out
}

/// The builtin tools an Anthropic-shaped body carries for `req`, in request
/// order: every [`translate_tools`] entry that is not a typed custom tool,
/// with the Responses hosted tools withheld into `tally`, and the freeform
/// ones left out, exactly as that translation withholds them.
#[cfg(feature = "bedrock")]
pub fn translate_builtin_tools(
    req: &ChatRequest,
    tally: &mut ToolWithholdTally,
    tap: Option<&WireTap>,
) -> Vec<AnthropicTool> {
    translate_tools(req, tally, tap, Carriers::Withhold)
        .into_iter()
        .filter(|tool| matches!(tool, AnthropicTool::Builtin(_)))
        .collect()
}

/// [`translate_tool_choice`], except that a choice left out with a freeform
/// tool (`names_freeform`, by [`withholds_freeform_choice`]), one that selects
/// another left-out tool that is no function, or a Responses hosted-tool choice
/// (`{"type":"mcp","server_label":..,"name":..}`, `{"type":"web_search_preview"}`
/// and the other hosted web search types) names a tool [`translate_tools`]
/// withheld. Forwarding it would force a tool the upstream never received
/// (and, for MCP, leak the label), so it becomes `{"type":"auto"}`, or no
/// `tool_choice` at all when no tool reaches the wire (Anthropic rejects a
/// `tool_choice` without `tools`).
pub(super) fn translate_tool_choice_withholding_tools(
    req: &ChatRequest,
    names_freeform: bool,
    has_tools: bool,
    has_wire_tools: bool,
    tally: &mut ToolWithholdTally,
    tap: Option<&WireTap>,
) -> Option<Value> {
    let tc = req.tool_choice.as_ref();
    let left_out = if names_freeform {
        None
    } else {
        left_out_by_choice(req)
    };
    if let Some((kind, tool_type)) = tc.into_iter().chain(left_out).find_map(withheld_kind) {
        tally.record(kind, tool_type, Site::ToolChoice);
    } else if let Some(tool) = left_out {
        tally.record_builtin(req, type_tag(tool), Site::ToolChoice);
    } else if !names_freeform {
        return translate_tool_choice(tc, has_tools);
    }
    let edit = if has_wire_tools {
        EditKind::Rewrite
    } else {
        EditKind::Remove
    };
    super::wire_edits::declare(tap, EditSite::HostedToolWithhold, "/tool_choice", edit);
    has_wire_tools.then(|| json!({"type": "auto"}))
}

/// Translate canonical `tool_choice` values into the Anthropic-shape
/// object the Messages API requires.
///
/// Mapping:
///   - bare `"auto"` -> `{"type":"auto"}`
///   - bare `"required"` -> `{"type":"any"}`
///   - bare `"none"` -> field dropped; the caller must also drop
///     `tools` (otherwise Anthropic defaults to `auto` and may call
///     them, silently flipping the caller's "do not call tools" intent)
///   - bare tool-name string `"X"` -> `{"type":"tool","name":"X"}`
///     (CCR / Cursor-compat "force this tool")
///   - OpenAI `{"type":"function","function":{"name":X}}` ->
///     `{"type":"tool","name":X}`
///   - already-Anthropic shape -> passthrough
///   - anything else -> passthrough (let the upstream decide)
pub(super) fn translate_tool_choice(tc: Option<&Value>, has_tools: bool) -> Option<Value> {
    log_tool_choice_translation(tc, has_tools);
    map_tool_choice(tc)
}

fn log_tool_choice_translation(tc: Option<&Value>, has_tools: bool) {
    match tc {
        Some(Value::String(s)) if s == "none" && has_tools => tracing::debug!(
            "tool_choice=\"none\" with tools present: routectl drops both fields so \
             Anthropic cannot auto-select (Anthropic has no native equivalent of \
             OpenAI's \"none\")"
        ),
        Some(Value::Object(map))
            if map.get("type").and_then(Value::as_str) == Some("function")
                && map
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .is_none() =>
        {
            tracing::warn!(
                "tool_choice with type=\"function\" but missing function.name; \
                 passed through as-is and Anthropic will reject it"
            );
        }
        _ => {}
    }
}

/// The mapping [`translate_tool_choice`] applies, without its diagnostics.
fn map_tool_choice(tc: Option<&Value>) -> Option<Value> {
    let tc = tc?;
    match tc {
        Value::String(s) => match s.as_str() {
            "auto" => Some(json!({"type": "auto"})),
            "required" => Some(json!({"type": TOOL_CHOICE_TYPE_ANY})),
            "none" => None,
            _ => Some(json!({"type": TOOL_CHOICE_TYPE_TOOL, "name": s})),
        },
        Value::Object(map) if map.get("type").and_then(Value::as_str) == Some("function") => {
            match map
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
            {
                Some(n) => Some(json!({"type": TOOL_CHOICE_TYPE_TOOL, "name": n})),
                None => Some(tc.clone()),
            }
        }
        _ => Some(tc.clone()),
    }
}

/// The forcing type (`any` or `tool`) of the `tool_choice` this egress
/// ships for the canonical `tc`; `None` when it does not force tool use. A
/// Responses hosted-tool choice ships as `auto` or not at all, and
/// `parallel_tool_calls` only adds a flag, so the mapping alone decides.
pub(super) fn forced_tool_choice_type(tc: Option<&Value>) -> Option<&'static str> {
    forcing_type(&map_tool_choice(tc)?)
}

/// The forcing type of the wire `tool_choice` object `choice`; `None` for any
/// form the Messages format does not define as forcing tool use.
pub fn forcing_type(choice: &Value) -> Option<&'static str> {
    match type_tag(choice)? {
        TOOL_CHOICE_TYPE_ANY => Some(TOOL_CHOICE_TYPE_ANY),
        TOOL_CHOICE_TYPE_TOOL => Some(TOOL_CHOICE_TYPE_TOOL),
        _ => None,
    }
}

/// Key the OpenAI dialect uses to request serial tool calls. Rides
/// `provider_extras` on the Anthropic egress (never a canonical
/// `ChatRequest` field) and is consumed here into the Anthropic-native
/// `disable_parallel_tool_use` toggle. See `apply_parallel_tool_use`.
pub use crate::parallel_tools::PARALLEL_TOOL_CALLS_KEY;

/// Read the OpenAI-dialect `parallel_tool_calls` toggle (a JSON bool)
/// out of `provider_extras`. Returns `None` when the key is absent or
/// not a bool -- the two cases that must NOT drive the inversion.
pub(super) fn parallel_tool_calls_extra(extras: Option<&Value>) -> Option<bool> {
    crate::parallel_tools::carried_choice(extras)
}

/// Declare the client's bool `parallel_tool_calls` consumed: it rides the
/// wire only as `tool_choice.disable_parallel_tool_use`, never as its own
/// key. A non-bool value drives nothing and is left undeclared.
pub(super) fn declare_parallel_tool_calls_consumed(tap: Option<&WireTap>, parallel: Option<bool>) {
    if parallel.is_some() {
        super::wire_edits::declare(
            tap,
            EditSite::ParallelToolCallsProjection,
            "/parallel_tool_calls",
            EditKind::Remove,
        );
    }
}

/// Fold the OpenAI-dialect `parallel_tool_calls` toggle into the
/// Anthropic-native `disable_parallel_tool_use` field on the translated
/// `tool_choice` object.
///
/// Only `parallel == Some(false)` is load-bearing: OpenAI clients that
/// disable parallel tool calls expect at most one tool call, and without
/// the inversion Anthropic may return several. It maps to
/// `disable_parallel_tool_use: true`. When no explicit `tool_choice`
/// survived translation but tools are on the wire, synthesize
/// `{"type":"auto","disable_parallel_tool_use":true}` so the toggle has a
/// carrier (Anthropic defaults tool selection to `auto`). A choice that forbids
/// calls has none to limit.
///
/// `Some(true)` and absent leave the object untouched: `true` is
/// Anthropic's own default (the field is omitted), and an absent toggle
/// must not clobber a native / round-trip `disable_parallel_tool_use`
/// already present on the object. The raw `parallel_tool_calls` key is
/// stripped from the Anthropic wire separately (managed-key path).
pub(super) fn apply_parallel_tool_use(
    provider_id: &str,
    tool_choice: Option<Value>,
    parallel: Option<bool>,
    has_wire_tools: bool,
) -> Option<Value> {
    if parallel != Some(false) {
        return tool_choice;
    }
    match tool_choice {
        Some(tc) if choice_forbids_calls(Some(&tc)) => Some(tc),
        Some(mut tc) => {
            if let Some(obj) = tc.as_object_mut() {
                obj.insert("disable_parallel_tool_use".into(), Value::Bool(true));
                tracing::debug!(
                    provider = provider_id,
                    "parallel_tool_calls=false -> disable_parallel_tool_use=true \
                     on Anthropic tool_choice"
                );
            }
            Some(tc)
        }
        None if has_wire_tools => {
            tracing::debug!(
                provider = provider_id,
                "parallel_tool_calls=false with tools and no explicit tool_choice \
                 -> synthesized auto tool_choice with disable_parallel_tool_use=true"
            );
            Some(json!({"type": "auto", "disable_parallel_tool_use": true}))
        }
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Carriers, apply_parallel_tool_use, parallel_tool_calls_extra, translate_tool_carrying,
        translate_tool_choice,
    };
    use crate::anthropic_api::types::AnthropicTool;
    use routectl_core::ToolDef;
    use serde_json::json;

    #[test]
    fn every_other_tool_passes_through_verbatim_as_a_builtin() {
        for (row, value) in [
            (
                "anthropic builtin",
                json!({"type": "web_search_20250305", "name": "web_search"}),
            ),
            (
                "chat-shaped value built without the deserializer",
                json!({"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}),
            ),
            (
                "unknown kind",
                json!({"type": "future_kind", "config": {"a": 1}}),
            ),
        ] {
            for carriers in [Carriers::Emit, Carriers::Withhold] {
                // Act
                let tool = translate_tool_carrying(&ToolDef::Other(value.clone()), carriers);

                // Assert
                assert!(
                    matches!(&tool, AnthropicTool::Builtin(v) if *v == value),
                    "{row} ({carriers:?}): {tool:?}"
                );
            }
        }
    }

    // --- bare tool-name string -> {type:tool, name} ---

    #[test]
    fn bare_tool_name_string_becomes_tool_object() {
        let tc = json!("get_weather");
        let out = translate_tool_choice(Some(&tc), true).unwrap();
        assert_eq!(out, json!({"type": "tool", "name": "get_weather"}));
    }

    #[test]
    fn bare_string_auto_required_none_unchanged() {
        assert_eq!(
            translate_tool_choice(Some(&json!("auto")), true).unwrap(),
            json!({"type": "auto"})
        );
        assert_eq!(
            translate_tool_choice(Some(&json!("required")), true).unwrap(),
            json!({"type": "any"})
        );
        // "none" with tools present drops the field entirely.
        assert!(translate_tool_choice(Some(&json!("none")), true).is_none());
    }

    #[test]
    fn nested_function_object_still_maps_to_tool() {
        let tc = json!({"type": "function", "function": {"name": "calc"}});
        let out = translate_tool_choice(Some(&tc), true).unwrap();
        assert_eq!(out, json!({"type": "tool", "name": "calc"}));
    }

    // --- parallel_tool_calls extraction ---

    #[test]
    fn parallel_extra_reads_bool() {
        assert_eq!(
            parallel_tool_calls_extra(Some(&json!({"parallel_tool_calls": false}))),
            Some(false)
        );
        assert_eq!(
            parallel_tool_calls_extra(Some(&json!({"parallel_tool_calls": true}))),
            Some(true)
        );
    }

    #[test]
    fn parallel_extra_none_when_absent_or_not_bool() {
        assert_eq!(parallel_tool_calls_extra(None), None);
        assert_eq!(parallel_tool_calls_extra(Some(&json!({"other": 1}))), None);
        assert_eq!(
            parallel_tool_calls_extra(Some(&json!({"parallel_tool_calls": "false"}))),
            None
        );
    }

    // --- apply_parallel_tool_use inversion ---

    #[test]
    fn parallel_false_sets_disable_on_existing_choice() {
        let tc = Some(json!({"type": "tool", "name": "calc"}));
        let out = apply_parallel_tool_use("p", tc, Some(false), true).unwrap();
        assert_eq!(out["type"], "tool");
        assert_eq!(out["name"], "calc");
        assert_eq!(out["disable_parallel_tool_use"], true);
    }

    #[test]
    fn parallel_false_synthesizes_auto_when_no_choice_but_tools() {
        let out = apply_parallel_tool_use("p", None, Some(false), true).unwrap();
        assert_eq!(
            out,
            json!({"type": "auto", "disable_parallel_tool_use": true})
        );
    }

    #[test]
    fn parallel_false_no_synthesis_without_tools() {
        assert!(apply_parallel_tool_use("p", None, Some(false), false).is_none());
    }

    #[test]
    fn parallel_true_omits_disable_field() {
        let tc = Some(json!({"type": "auto"}));
        let out = apply_parallel_tool_use("p", tc, Some(true), true).unwrap();
        assert!(out.get("disable_parallel_tool_use").is_none());
        assert_eq!(out, json!({"type": "auto"}));
    }

    #[test]
    fn parallel_absent_leaves_native_disable_untouched() {
        // An Anthropic round-trip carried disable_parallel_tool_use:false;
        // an absent toggle must not overwrite it.
        let tc = Some(json!({"type": "auto", "disable_parallel_tool_use": false}));
        let out = apply_parallel_tool_use("p", tc, None, true).unwrap();
        assert_eq!(out["disable_parallel_tool_use"], false);
    }
}
