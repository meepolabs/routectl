//! Canonical `req.tools` + `req.tool_choice` -> Converse `toolConfig`
//! translation.
//!
//! Tool defs ride the `toolConfig.tools` array as a heterogeneous
//! union: each `CustomTool` produces a `{toolSpec}` block, optionally
//! followed by a `{cachePoint}` block when the canonical tool carries
//! a `cache_control` marker. tool_choice maps OpenAI / Anthropic
//! shapes onto the AWS `{auto:{}|any:{}|tool:{name}}` union; missing
//! or empty tool names drop the field entirely (AWS prefers no
//! tool_choice over an invalid one).
//!
//! Anthropic-defined tools (`ToolDef::Other`) have no `toolConfig` member:
//! for an Anthropic-dialect or library request on a Claude target they ride
//! `additionalModelRequestFields.tools` ([`insert_builtin_tools`]), and
//! otherwise drop, counted once per request.

use serde_json::{Map, Value};

use routectl_core::{
    ChatRequest, CustomTool, Result, ToolDef, TranslationKey, TranslationReason, TranslationReport,
    cache_control::CacheControl, sanitize_for_log,
};

use routectl_core::tool_def::{
    FreeformLoss, choice_forbids_calls, choice_names_left_out_freeform,
    demands_a_call_without_tools, holds_freeform_tool,
};
use routectl_core::wire_check::{EditKind, EditSite, EgressKind, forwards_unknowns};

use crate::anthropic_api::request::{HostedToolWithholdTally, translate_builtin_tools};
use crate::anthropic_family::{AnthropicFamily, anthropic_family};

use super::super::BedrockConfig;

use super::types::{
    CachePoint, ConverseContentBlock, ConverseInputSchema, ConverseMessage, ConverseSpecificTool,
    ConverseToolChoice, ConverseToolDef, ConverseToolSpec, EmptyObject, ToolConfig,
};

/// Reserved name for the dummy tool injected to satisfy Bedrock's
/// tool-history validation. The double-underscore prefix keeps it clear
/// of caller-supplied tool names (a caller tool named exactly this would
/// be a deliberate collision, not an accident).
///
/// Visible across the `converse` module tree so the response lanes can
/// recognize it if the model ever selects it (`toolChoice` is left absent,
/// so Converse defaults to `auto` and selection is possible).
pub(super) const HISTORY_COMPAT_TOOL_NAME: &str = "routectl__history_compat_noop";

/// Translate `req.tools` + `req.tool_choice` into AWS `toolConfig`.
///
/// Returns Ok(None) when there's nothing to send (no tools, or
/// `tool_choice == "none"`); cache_point siblings are interleaved
/// adjacent to their owning tool spec.
///
/// Every `ToolDef::Other` either rides the field bag (see
/// [`insert_builtin_tools`]) when `bag_carries_builtins`, or drops, counted
/// once per request.
///
/// `messages` is the already-translated Converse transcript. When it
/// carries a `toolResult` block but no usable tool defs survive, a single
/// reserved dummy `toolSpec` is injected: Bedrock rejects a request whose
/// transcript carries tool blocks unless `toolConfig` offers at least one
/// tool. The injection stops routectl from omitting a `toolConfig` the
/// wire requires; it does not promise the request then succeeds (an
/// unpaired `toolResult` can still be rejected for pairing reasons).
pub(super) fn build_tool_config(
    id: &str,
    req: &ChatRequest,
    messages: &[ConverseMessage],
    bag_carries_builtins: bool,
) -> Result<Option<ToolConfig>> {
    // Mirror the Anthropic egress: `tool_choice == "none"` strips both
    // tools and tool_choice on the Converse wire too. Converse has no
    // native "none" mode, and shipping tools without tool_choice would
    // let AWS auto-select. Both bare-string `"none"` and the Anthropic-
    // object `{"type":"none"}` shapes must suppress -- AWS Converse
    // defaults to `auto` when `toolChoice` is absent but `tools` is
    // present, so emitting tools-without-toolChoice would let the
    // model call tools the caller forbade. A `"none"` caller explicitly
    // forbade tools, so the dummy backfill never runs under it.
    let forbids_tools = choice_forbids_calls(req.tool_choice.as_ref());
    let freeform = FreeformLoss::of(req, !forbids_tools, |_| false);
    count_freeform_loss(id, freeform.reported(req));
    // TRANSLATION-DROP: structural -- a "none" tool_choice is the caller forbidding tool use, so omitting toolConfig delivers their instruction rather than losing it
    if forbids_tools {
        return Ok(None);
    }

    let tools: Vec<ConverseToolDef> = match req.tools.as_ref() {
        Some(canonical) => {
            let mut out = Vec::with_capacity(canonical.len());
            let mut builtin_dropped = false;
            let report = client_translation_report(req);
            for td in canonical {
                append_tool_with_cache_point(
                    id,
                    td,
                    bag_carries_builtins,
                    &mut out,
                    &mut builtin_dropped,
                    report,
                );
            }
            if builtin_dropped {
                // Once per REQUEST, not once per dropped tool: a request
                // offering three builtins is one drop event against this
                // lane's request-volume denominator.
                crate::translation_drop_metrics::record_translation_drop(
                    super::LANE,
                    "builtin_tool_unrepresentable",
                );
            }
            out
        }
        None => Vec::new(),
    };

    // Translated BEFORE the no-tools early returns, not after: a request whose
    // tool_choice is unrepresentable loses it whether or not a tool def survived,
    // and the population that reaches those returns is precisely the
    // malformed-tool_choice-without-tools case. Counting only the with-tools half
    // made drop_rate() read low for the requests most likely to be broken.
    let choice = req.tool_choice.as_ref().filter(|_| !freeform.tool_choice);
    let tool_choice = translate_tool_choice(id, choice);

    if tools.is_empty() {
        if bag_carries_builtins && offers_bag_tools(req) {
            drop_forcing_choice_beside_bag_tools(id, req, tool_choice.as_ref());
        }
        // No custom tool def survived (none supplied, an empty list, or
        // every entry was a builtin that rides the field bag or dropped).
        // A builtin-only request ships no `toolConfig`, which is the shape
        // Converse accepted with the tool in the bag. If the
        // translated transcript still carries a `toolResult`, backfill
        // exactly one reserved dummy so routectl stops omitting a
        // `toolConfig` the wire requires; otherwise absence is the
        // cleaner wire shape.
        if transcript_requires_tool_config(messages) {
            tracing::debug!(
                provider = id,
                "injecting reserved dummy toolSpec: Converse transcript carries a \
                 toolResult but the request offers no tools"
            );
            return Ok(Some(dummy_tool_config()));
        }
        // TRANSLATION-DROP: structural -- no tool def reached this point, so an absent toolConfig is the accurate wire shape; each tool that failed to translate was accounted for at its own arm, and the tool_choice was translated and tallied above this branch, a forcing one beside bag tools included
        return Ok(None);
    }
    Ok(Some(ToolConfig { tools, tool_choice }))
}

/// Count and log this request's freeform tools, which neither `toolConfig`
/// nor the field bag has a form for.
/// TRANSLATION-DROP: lane=bedrock-converse class=freeform_tool_unrepresentable test=a_converse_freeform_withhold_counts_once
fn count_freeform_loss(id: &str, loss: FreeformLoss) {
    crate::withheld_capability::warn_freeform_loss(id, loss);
    if loss.any() {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "freeform_tool_unrepresentable",
        );
    }
}

fn offers_bag_tools(req: &ChatRequest) -> bool {
    req.tools
        .as_deref()
        .is_some_and(|tools| tools.iter().any(|td| matches!(td, ToolDef::Other(_))))
}

/// A forcing `tool_choice` on a request whose only tools ride the field bag.
/// `toolChoice` lives inside `toolConfig`, which ships no tool here, and no
/// capture shows Converse honoring a choice that names a bag tool, so the
/// choice is not sent. `auto` loses nothing: it is what
/// Converse does when no `toolChoice` ships.
fn drop_forcing_choice_beside_bag_tools(
    id: &str,
    req: &ChatRequest,
    choice: Option<&ConverseToolChoice>,
) {
    let mode = match choice {
        None | Some(ConverseToolChoice::Auto { .. }) => return,
        Some(ConverseToolChoice::Any { .. }) => "any",
        Some(ConverseToolChoice::Tool { .. }) => "tool",
    };
    // TRANSLATION-DROP: lane=bedrock-converse class=forcing_tool_choice_without_tools test=a_tool_choice_naming_a_builtin_keeps_its_prior_translation
    crate::translation_drop_metrics::record_translation_drop(
        super::LANE,
        "forcing_tool_choice_without_tools",
    );
    crate::anthropic_api::wire_edits::declare(
        crate::wire_declare::tap(req),
        EditSite::DialectFieldStrip,
        "/tool_choice",
        EditKind::Remove,
    );
    tracing::warn!(
        provider = id,
        mode,
        "dropping a forcing tool_choice on Converse egress: no tool ships in toolConfig \
         for it to force"
    );
}

/// True when the translated Converse transcript carries at least one
/// `toolResult` block, which is what makes AWS demand a `toolConfig`.
///
/// Deliberately asymmetric: a lone `toolUse` does NOT qualify. The two
/// rejections are different classes. A `toolResult` without `toolConfig`
/// trips a Converse-API-level missing-required-FIELD check, which
/// supplying a dummy tool repairs. A `toolUse` without its following
/// `toolResult` trips a model-level message-PAIRING check ("The model
/// returned the following errors: ... tool_use ids were found without
/// tool_result blocks"), which no `toolConfig` can repair -- injecting
/// there would be a model-visible mutation with no possible benefit.
/// If AWS ever merges those two validators, this predicate needs
/// revisiting.
fn transcript_requires_tool_config(messages: &[ConverseMessage]) -> bool {
    messages.iter().any(|msg| {
        msg.content
            .iter()
            .any(|block| matches!(block, ConverseContentBlock::ToolResult { .. }))
    })
}

/// The reserved dummy tool config: one `toolSpec` with a do-not-call
/// description and an empty-object input schema. `tool_choice` is left
/// absent so Converse defaults to `auto` -- the model MAY ignore the
/// dummy; a forcing choice would compel a nonsensical call.
fn dummy_tool_config() -> ToolConfig {
    ToolConfig {
        tools: vec![ConverseToolDef::Spec {
            tool_spec: ConverseToolSpec {
                name: HISTORY_COMPAT_TOOL_NAME.to_string(),
                description: Some("history compatibility only; do not call".to_string()),
                input_schema: ConverseInputSchema {
                    json: serde_json::json!({"type": "object", "properties": {}}),
                },
            },
        }],
        tool_choice: None,
    }
}

/// Append a translated tool spec, then optionally a sibling
/// `{cachePoint}` block. Per AWS docs, `toolConfig.tools` is a union of
/// `{toolSpec}` and `{cachePoint}` entries -- emitting two adjacent
/// items is the wire-correct way to mark a cached tool.
///
/// A `ToolDef::Other` appends nothing: a freeform tool is counted by
/// [`count_freeform_loss`], and any other rides the field bag when
/// `bag_carries_builtins`, and is otherwise discarded with
/// `builtin_dropped` set, so the caller can bump the drop counter once for
/// the whole request rather than once per dropped tool. The dropped tool's
/// key is also recorded on `report` when one is listening.
fn append_tool_with_cache_point(
    id: &str,
    td: &ToolDef,
    bag_carries_builtins: bool,
    out: &mut Vec<ConverseToolDef>,
    builtin_dropped: &mut bool,
    report: Option<&TranslationReport>,
) {
    let builtin = match td {
        ToolDef::Custom(c) => {
            out.push(custom_tool_to_converse(c));
            if let Some(cc) = &c.cache_control {
                out.push(cache_point_tool_def(cc));
            }
            return;
        }
        ToolDef::Other(v) if bag_carries_builtins || holds_freeform_tool(v) => return,
        ToolDef::Other(v) => v,
    };
    // A tool kind another ingress dialect defines (a Responses shell or
    // file-search tool, ...) or one a non-Claude model would be
    // handed: Converse's `toolConfig.tools` union models only `{toolSpec}`
    // and `{cachePoint}`, and the field bag reaches the model as Anthropic
    // body fields, where only Anthropic's own tool kinds are measured to be
    // accepted. Synthesizing a `toolSpec` would offer the model a tool
    // nothing can execute.
    // TRANSLATION-DROP: lane=bedrock-converse class=builtin_tool_unrepresentable test=a_foreign_dialect_tool_kind_drops_and_bumps_the_drop_counter_once
    *builtin_dropped = true;
    report_builtin_withheld(report, builtin);
    tracing::warn!(
        provider = id,
        "dropping a non-Anthropic tool kind on Converse egress; \
         no equivalent shape available"
    );
}

/// Whether the request's Anthropic-defined tools ride the field bag: the
/// request is written in the Anthropic dialect whose tool kinds these are
/// (or built by a library caller), and the model id does not prove the
/// upstream is not Claude, which refuses Anthropic body fields in the bag.
pub(super) fn bag_carries_builtins(cfg: &BedrockConfig, req: &ChatRequest) -> bool {
    model_carries_builtins(&cfg.model_id, req)
}

fn model_carries_builtins(model_id: &str, req: &ChatRequest) -> bool {
    forwards_unknowns(req.routectl_internal.provenance, EgressKind::AnthropicApi)
        && anthropic_family(model_id) != AnthropicFamily::No
}

/// Whether the Converse body for `req` on `model_id` carries `td`, in
/// `toolConfig` or in the field bag.
pub fn carries_tool(model_id: &str, req: &ChatRequest, td: &ToolDef) -> bool {
    if choice_forbids_calls(req.tool_choice.as_ref()) {
        return false;
    }
    match td {
        ToolDef::Custom(_) => true,
        ToolDef::Other(_) => {
            model_carries_builtins(model_id, req)
                && crate::anthropic_api::request::carries_tool(td, req.tool_choice.as_ref())
        }
    }
}

/// Whether the Converse body leaves out `req.tool_choice` because it names a
/// freeform tool, or demands a call and no tool ships in `toolConfig`, the
/// only place a choice can go.
pub fn withholds_choice(model_id: &str, req: &ChatRequest) -> bool {
    choice_names_left_out_freeform(req, |td| carries_tool(model_id, req, td))
        || demands_a_call_without_tools(req, |td| matches!(td, ToolDef::Custom(_)))
}

/// Put the request's Anthropic-defined tools (`bash`, `memory`, the text
/// editor, server tools, ...) in the field bag's `tools`, each exactly as
/// the Anthropic egress writes it. Converse's `toolConfig.tools` union has
/// no member for a tool the provider defines, while the bag reaches Claude
/// as Anthropic body fields; the model's call to such a tool comes back as
/// an ordinary `toolUse` naming it. Custom tools stay in `toolConfig`.
///
/// Only when [`bag_carries_builtins`]; otherwise [`build_tool_config`]
/// drops them. A `"none"` tool_choice ships no tools here either, as it
/// ships no `toolConfig`. The Responses hosted tools are withheld as on the
/// Anthropic-shaped bodies and counted on this lane.
pub(super) fn insert_builtin_tools(
    cfg: &BedrockConfig,
    req: &ChatRequest,
    bag: &mut Map<String, Value>,
) {
    if !bag_carries_builtins(cfg, req) || choice_forbids_calls(req.tool_choice.as_ref()) {
        return;
    }
    let id = cfg.id.as_str();
    let Some(tools) = req.tools.as_deref() else {
        return;
    };
    let mut hosted = HostedToolWithholdTally::default();
    let builtins = translate_builtin_tools(tools, &mut hosted, crate::wire_declare::tap(req));
    hosted.warn(id);
    flush_hosted_tool_withholds(req, &hosted);
    if builtins.is_empty() {
        return;
    }
    match serde_json::to_value(&builtins) {
        Ok(v) => {
            bag.insert(BAG_TOOLS_KEY.to_string(), v);
        }
        Err(e) => tracing::error!(
            provider = id,
            error = %e,
            "Anthropic-defined tools failed to serialize for the Converse field bag"
        ),
    }
}

/// The field-bag key the Anthropic-defined tools ride under.
pub(super) const BAG_TOOLS_KEY: &str = "tools";

/// Count and report this request's withheld hosted tools on this lane, once
/// per request per kind. A background probe records nothing.
/// TRANSLATION-DROP: lane=bedrock-converse class=hosted_web_search_unrepresentable test=a_converse_hosted_web_search_withhold_counts_once_on_its_own_lane
/// TRANSLATION-DROP: policy-action class=hosted_mcp_tool_withheld test=a_converse_hosted_mcp_withhold_counts_one_policy_action
fn flush_hosted_tool_withholds(req: &ChatRequest, hosted: &HostedToolWithholdTally) {
    if req.routectl_internal.background_probe {
        return;
    }
    if hosted.web_search_withheld() {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "hosted_web_search_unrepresentable",
        );
        crate::anthropic_api::request::report_hosted_web_search_withheld(hosted, req);
    }
    if hosted.mcp_withheld() {
        crate::translation_drop_metrics::record_translation_policy_action(
            super::LANE,
            "hosted_mcp_tool_withheld",
        );
        report_tool_type_withheld(
            req,
            crate::anthropic_api::request::RESPONSES_HOSTED_MCP_TYPE,
        );
    }
}

/// Record `tool_type` as withheld on the attempt's translation report, under
/// the capability key the router derives from the same type. A background
/// probe records nothing.
fn report_tool_type_withheld(req: &ChatRequest, tool_type: &str) {
    record_tool_type(client_translation_report(req), tool_type);
}

fn report_builtin_withheld(report: Option<&TranslationReport>, builtin: &Value) {
    if let Some(tool_type) = builtin.get("type").and_then(Value::as_str) {
        record_tool_type(report, tool_type);
    }
}

fn record_tool_type(report: Option<&TranslationReport>, tool_type: &str) {
    let Some(report) = report else {
        return;
    };
    if let Some(key) = TranslationKey::from_tool_type(tool_type) {
        report.record(TranslationReason::HostedToolWithheld(key));
    }
}

/// The attempt's translation report, or `None` for a background probe: the
/// report describes what a client's request lost, and a probe is routectl's
/// own traffic.
const fn client_translation_report(req: &ChatRequest) -> Option<&TranslationReport> {
    if req.routectl_internal.background_probe {
        return None;
    }
    req.routectl_internal.translation_report.as_ref()
}

fn cache_point_tool_def(cc: &CacheControl) -> ConverseToolDef {
    ConverseToolDef::CachePoint {
        cache_point: CachePoint::default_with_ttl(Some(cc.effective_ttl().to_string())),
    }
}

fn custom_tool_to_converse(c: &CustomTool) -> ConverseToolDef {
    // The canonical CustomTool fields map 1:1 to ConverseToolSpec
    // without any per-shape transform. Routing through
    // anthropic_api::tools::translate_custom_tool would only
    // round-trip through AnthropicTool::Custom and back; skip the
    // indirection.
    ConverseToolDef::Spec {
        tool_spec: ConverseToolSpec {
            name: c.name.clone(),
            description: c.description.clone(),
            input_schema: ConverseInputSchema {
                json: c.input_schema.clone(),
            },
        },
    }
}

/// Per-REQUEST tally for the tool_choice family's drops on this lane.
///
/// Each field is a per-request FLAG, not an occurrence count: a request
/// carries exactly one `tool_choice`, and the two classes are the two
/// distinct operator problems a malformed one presents. The per-arm WARN
/// already carries the offending shape; the counters flushed here answer
/// "how often does this lane lose a caller's tool_choice" against the
/// lane's request-volume denominator.
///
/// The denominator itself is NOT touched here: the Converse egress owns
/// exactly one `record_translation_lane_seen` site, and a second would
/// understate the rate for the whole lane.
#[derive(Default)]
#[must_use = "a tally records nothing until flush() runs"]
struct ToolChoiceDropTally {
    shape_unrepresentable: bool,
    name_missing: bool,
}

impl ToolChoiceDropTally {
    /// Record that the caller's tool_choice named a mode or shape the
    /// Converse `toolChoice` union has no member for.
    const fn record_shape_unrepresentable(&mut self) {
        self.shape_unrepresentable = true;
    }

    /// Record that the caller asked for a specific tool but supplied no
    /// usable name for it.
    const fn record_name_missing(&mut self) {
        self.name_missing = true;
    }

    fn flush(self) {
        if self.shape_unrepresentable {
            crate::translation_drop_metrics::record_translation_drop(
                super::LANE,
                "tool_choice_shape_unrepresentable",
            );
        }
        if self.name_missing {
            crate::translation_drop_metrics::record_translation_drop(
                super::LANE,
                "tool_choice_name_missing",
            );
        }
    }
}

/// Map canonical `tool_choice` Value into AWS's union shape. Accepts
/// bare-string OpenAI shapes ("auto" / "required") and Anthropic-shape
/// objects ({"type":"tool","name":"X"}, {"type":"auto"}, ...) so the
/// Converse egress works for both ingress dialects without translation
/// at the canonical level. Unknown shapes drop with a WARN (let the
/// upstream surface its own error rather than guessing).
///
/// Owns the tally's whole lifetime: this is the one function every
/// request's tool_choice passes through exactly once, and nothing on the
/// path below it is fallible, so the flush cannot be skipped by an early
/// `?` the way a flush placed further out could be.
///
/// That "exactly once" holds only because the caller invokes this ABOVE its
/// no-tools early returns. It previously ran below them, so a malformed
/// tool_choice on a request offering no usable tools was lost with no log and
/// no count -- the half of the population most likely to be malformed.
fn translate_tool_choice(id: &str, tc: Option<&Value>) -> Option<ConverseToolChoice> {
    let mut tally = ToolChoiceDropTally::default();
    let out = translate_tool_choice_tallied(id, tc, &mut tally);
    tally.flush();
    out
}

fn translate_tool_choice_tallied(
    id: &str,
    tc: Option<&Value>,
    tally: &mut ToolChoiceDropTally,
) -> Option<ConverseToolChoice> {
    let tc = tc?;
    match tc {
        Value::String(s) => translate_tool_choice_string(id, s, tally),
        Value::Object(map) => translate_tool_choice_object(id, map, tally),
        // TRANSLATION-DROP: structural -- a null tool_choice is the caller declining to set one, so an absent toolChoice carries exactly what they sent
        Value::Null => None,
        Value::Bool(_) | Value::Number(_) | Value::Array(_) => {
            drop_tool_choice_of_unrepresentable_type(id, tc, tally)
        }
    }
}

/// A caller-stated `tool_choice` whose JSON type is neither a mode string nor
/// an object. The Converse `toolChoice` union has only object members, so a
/// number, boolean, or array has nothing to become -- the same loss the
/// string and object paths count, whichever JSON type produced it.
fn drop_tool_choice_of_unrepresentable_type(
    id: &str,
    tc: &Value,
    tally: &mut ToolChoiceDropTally,
) -> Option<ConverseToolChoice> {
    let json_type = match tc {
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        _ => "array",
    };
    // TRANSLATION-DROP: lane=bedrock-converse class=tool_choice_shape_unrepresentable test=converse_non_object_non_string_tool_choice_counts_once_and_null_counts_nothing
    tally.record_shape_unrepresentable();
    tracing::warn!(
        provider = id,
        json_type,
        "tool_choice of a JSON type no Converse member carries; dropping on Converse egress"
    );
    None
}

fn translate_tool_choice_string(
    id: &str,
    s: &str,
    tally: &mut ToolChoiceDropTally,
) -> Option<ConverseToolChoice> {
    match s {
        "auto" => Some(ConverseToolChoice::Auto {
            auto: EmptyObject {},
        }),
        "required" => Some(ConverseToolChoice::Any {
            any: EmptyObject {},
        }),
        "none" => None, // handled at the build_tool_config level
        // A bare-string mode token outside `auto` / `required` / `none` (a
        // future OpenAI spelling, or a client typo). The Converse
        // `toolChoice` union carries no free-form mode member, so there is
        // no shape to emit; guessing at the nearest mode would let the model
        // call tools the caller may have meant to forbid. Lane:
        // bedrock-converse, construction-time translation, cross-dialect by
        // construction. Baked seed verdict: it stands until this lane's own
        // wire evidence contradicts it, and is not eligible for deletion
        // until then.
        // TRANSLATION-DROP: lane=bedrock-converse class=tool_choice_shape_unrepresentable test=converse_unknown_bare_string_tool_choice_drops_and_counts_once
        other => {
            tally.record_shape_unrepresentable();
            tracing::warn!(
                provider = id,
                tool_choice = %sanitize_for_log(other),
                "unknown bare-string tool_choice; dropping on Converse egress"
            );
            None
        }
    }
}

fn translate_tool_choice_object(
    id: &str,
    map: &serde_json::Map<String, Value>,
    tally: &mut ToolChoiceDropTally,
) -> Option<ConverseToolChoice> {
    // A typed object that is complete says what it means, whatever Converse
    // key it also holds: the tools withheld were judged by its `type`.
    if is_complete_typed_choice(map) {
        return translate_typed_tool_choice(id, map, tally);
    }
    // Converse-shape passthrough: {"auto":{}} | {"any":{}} |
    // {"tool":{"name":"X"}} -- detect via top-level keys.
    match passthrough_converse_tool_choice(id, map, tally) {
        ConversePassthrough::Translated(c) => Some(c),
        // The object IS a Converse-shape `{"tool":{...}}` entry whose name is
        // unusable, which the passthrough has already reported. Terminal
        // rather than falling through, because the typed translation below
        // would read the same object as an unknown OBJECT SHAPE and report a
        // second, different loss for the one lost tool_choice.
        ConversePassthrough::NameMissing => None,
        ConversePassthrough::NotConverseShape => translate_typed_tool_choice(id, map, tally),
    }
}

/// Whether `map` has a `type` [`translate_typed_tool_choice`] reads and the
/// name that type needs.
fn is_complete_typed_choice(map: &serde_json::Map<String, Value>) -> bool {
    let is_name = |name: Option<&Value>| {
        name.and_then(Value::as_str)
            .is_some_and(|name| !name.is_empty())
    };
    match map.get("type").and_then(Value::as_str) {
        Some("auto" | "any" | "required") => true,
        Some("tool") => is_name(map.get("name")),
        Some("function") => is_name(map.get("function").and_then(|f| f.get("name"))),
        _ => false,
    }
}

/// What the Converse-shape passthrough made of the caller's object. Three
/// outcomes rather than an `Option`, because "this is a Converse `tool`
/// entry I cannot use" and "this is not a Converse shape at all" lead to
/// different places: only the latter may fall through to the typed
/// translation.
enum ConversePassthrough {
    Translated(ConverseToolChoice),
    NameMissing,
    NotConverseShape,
}

fn passthrough_converse_tool_choice(
    id: &str,
    map: &serde_json::Map<String, Value>,
    tally: &mut ToolChoiceDropTally,
) -> ConversePassthrough {
    if map.contains_key("auto") {
        return ConversePassthrough::Translated(ConverseToolChoice::Auto {
            auto: EmptyObject {},
        });
    }
    if map.contains_key("any") {
        return ConversePassthrough::Translated(ConverseToolChoice::Any {
            any: EmptyObject {},
        });
    }
    let Some(tool) = map.get("tool").and_then(|v| v.as_object()) else {
        return ConversePassthrough::NotConverseShape;
    };
    let name = tool.get("name").and_then(|n| n.as_str()).unwrap_or("");
    // A Converse-shape `{"tool":{...}}` entry whose name is absent, empty, or
    // not a string. `toolChoice.tool` requires the name, and AWS rejects the
    // member without it -- while substituting `{any:{}}` would force a
    // DIFFERENT tool than the one the caller named. Lane: bedrock-converse,
    // construction-time translation. Baked seed verdict: it stands until this
    // lane's own wire evidence contradicts it, and is not eligible for
    // deletion until then.
    // TRANSLATION-DROP: lane=bedrock-converse class=tool_choice_name_missing test=converse_passthrough_tool_choice_without_a_name_drops_and_counts_once
    if name.is_empty() {
        // AMBIGUOUS OBJECT: a `{"tool":{...}}` with no usable name that ALSO
        // carries a typed spelling (`{"tool":{}, "type":"tool", "name":"calc"}`)
        // is not a Converse-shape entry this can decide. Before the tally
        // existed, such an object fell through to the typed translation and
        // emitted the caller's named tool; making the name-missing case terminal
        // regressed that to dropping the tool_choice entirely. So defer, and let
        // the typed path own it -- recording nothing here, since nothing is lost
        // when the fall-through succeeds.
        if map.contains_key("type") {
            return ConversePassthrough::NotConverseShape;
        }
        tally.record_name_missing();
        tracing::warn!(
            provider = id,
            shape_type = map
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown"),
            "tool_choice missing or invalid name; dropping field"
        );
        return ConversePassthrough::NameMissing;
    }
    ConversePassthrough::Translated(ConverseToolChoice::Tool {
        tool: ConverseSpecificTool {
            name: name.to_string(),
        },
    })
}

/// Anthropic-shape: {"type":"auto"|"any"|"tool","name"?}.
/// OpenAI-shape: {"type":"function","function":{"name"}}.
fn translate_typed_tool_choice(
    id: &str,
    map: &serde_json::Map<String, Value>,
    tally: &mut ToolChoiceDropTally,
) -> Option<ConverseToolChoice> {
    match map.get("type").and_then(|v| v.as_str()) {
        Some("auto") => Some(ConverseToolChoice::Auto {
            auto: EmptyObject {},
        }),
        Some("any" | "required") => Some(ConverseToolChoice::Any {
            any: EmptyObject {},
        }),
        // Same loss as the passthrough's unusable-name arm, reached through
        // the Anthropic spelling: `{"type":"tool"}` with no usable `name`.
        // TRANSLATION-DROP: lane=bedrock-converse class=tool_choice_name_missing test=converse_anthropic_tool_choice_without_a_name_drops_and_counts_once
        Some("tool") => {
            let name = map.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() {
                tally.record_name_missing();
                tracing::warn!(
                    provider = id,
                    shape_type = "tool",
                    "tool_choice missing or invalid name; dropping field"
                );
                return None;
            }
            Some(ConverseToolChoice::Tool {
                tool: ConverseSpecificTool {
                    name: name.to_string(),
                },
            })
        }
        // Same loss again, reached through the OpenAI spelling:
        // `{"type":"function"}` with no usable `function.name`.
        // TRANSLATION-DROP: lane=bedrock-converse class=tool_choice_name_missing test=converse_openai_tool_choice_without_a_name_drops_and_counts_once
        Some("function") => {
            let name = map
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if name.is_empty() {
                tally.record_name_missing();
                tracing::warn!(
                    provider = id,
                    shape_type = "function",
                    "tool_choice missing or invalid name; dropping field"
                );
                return None;
            }
            Some(ConverseToolChoice::Tool {
                tool: ConverseSpecificTool {
                    name: name.to_string(),
                },
            })
        }
        // An object matching neither the Converse union nor a typed mode
        // spelling this egress reads. The Converse `toolChoice` union carries
        // only `{auto:{}} | {any:{}} | {tool:{name}}`, so there is no member
        // an unreadable object could become, and guessing at one would let
        // the model call tools on a request whose intent nobody can read.
        // Lane: bedrock-converse, construction-time translation,
        // cross-dialect by construction. Baked seed verdict: it stands until
        // this lane's own wire evidence contradicts it, and is not eligible
        // for deletion until then.
        // TRANSLATION-DROP: lane=bedrock-converse class=tool_choice_shape_unrepresentable test=converse_unknown_tool_choice_object_shape_drops_and_counts_once
        _ => {
            tally.record_shape_unrepresentable();
            tracing::warn!(
                provider = id,
                "unknown tool_choice object shape; dropping on Converse egress"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::CustomTool;
    use serde_json::json;
    use tracing_test::traced_test;

    use super::super::types::{ConverseMessage, ConverseToolResult, ConverseToolUse};

    const ID: &str = "bedrock:test-converse";

    fn claude_cfg() -> crate::bedrock::BedrockConfig {
        crate::bedrock::BedrockConfig {
            id: ID.into(),
            region: "us-west-2".into(),
            model_id: "us.anthropic.claude-sonnet-5-5".into(),
            api_shape: crate::bedrock::BedrockApiShape::Converse,
            creds: crate::bedrock::BedrockCreds::BearerKey { key: "test".into() },
            user_agent: None,
            header_extras: Vec::new(),
        }
    }

    /// `build_tool_config` with the gate production computes for `request`
    /// on a Claude target.
    fn build(request: &ChatRequest, messages: &[ConverseMessage]) -> Result<Option<ToolConfig>> {
        build_tool_config(
            ID,
            request,
            messages,
            bag_carries_builtins(&claude_cfg(), request),
        )
    }

    fn tool_use_msg() -> ConverseMessage {
        ConverseMessage {
            role: "assistant".to_string(),
            content: vec![ConverseContentBlock::ToolUse {
                tool_use: ConverseToolUse {
                    tool_use_id: "tu_1".to_string(),
                    name: "calc".to_string(),
                    input: json!({"expr": "2+2"}),
                },
            }],
        }
    }

    fn tool_result_msg() -> ConverseMessage {
        ConverseMessage {
            role: "user".to_string(),
            content: vec![ConverseContentBlock::ToolResult {
                tool_result: ConverseToolResult {
                    tool_use_id: "tu_1".to_string(),
                    content: vec![],
                    status: None,
                },
            }],
        }
    }

    fn plain_msg() -> ConverseMessage {
        ConverseMessage {
            role: "user".to_string(),
            content: vec![ConverseContentBlock::Text {
                text: "hello".to_string(),
            }],
        }
    }

    fn wire_history() -> Vec<ConverseMessage> {
        vec![tool_use_msg(), tool_result_msg()]
    }

    fn req(tool_choice: Option<Value>) -> ChatRequest {
        ChatRequest {
            tool_choice,
            ..Default::default()
        }
    }

    fn custom_tool() -> ToolDef {
        ToolDef::Custom(CustomTool {
            name: "get_weather".to_string(),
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
    fn injects_dummy_when_wire_history_but_no_tools() {
        // Arrange
        let request = req(None);
        let messages = wire_history();

        // Act
        let cfg = build(&request, &messages).unwrap().unwrap();

        // Assert: exactly one dummy toolSpec, auto/absent tool_choice.
        assert_eq!(cfg.tools.len(), 1);
        assert!(cfg.tool_choice.is_none(), "dummy must not force tool use");
        let ConverseToolDef::Spec { tool_spec } = &cfg.tools[0] else {
            panic!("expected a toolSpec entry");
        };
        assert_eq!(tool_spec.name, HISTORY_COMPAT_TOOL_NAME);
        assert_eq!(
            tool_spec.description.as_deref(),
            Some("history compatibility only; do not call")
        );
        assert_eq!(
            tool_spec.input_schema.json,
            json!({"type": "object", "properties": {}})
        );
    }

    #[test]
    fn dummy_serializes_to_expected_wire_shape() {
        // Arrange
        let cfg = build(&req(None), &wire_history()).unwrap().unwrap();

        // Act
        let v = serde_json::to_value(&cfg).unwrap();

        // Assert
        assert_eq!(
            v,
            json!({
                "tools": [{
                    "toolSpec": {
                        "name": HISTORY_COMPAT_TOOL_NAME,
                        "description": "history compatibility only; do not call",
                        "inputSchema": {"json": {"type": "object", "properties": {}}}
                    }
                }]
            })
        );
    }

    #[test]
    fn no_dummy_when_real_tools_present() {
        // Arrange: real tools plus wire history -- real tools win.
        let request = ChatRequest {
            tools: Some(vec![custom_tool()]),
            ..Default::default()
        };

        // Act
        let cfg = build(&request, &wire_history()).unwrap().unwrap();

        // Assert
        assert_eq!(cfg.tools.len(), 1);
        let ConverseToolDef::Spec { tool_spec } = &cfg.tools[0] else {
            panic!("expected a toolSpec entry");
        };
        assert_eq!(tool_spec.name, "get_weather");
    }

    #[test]
    fn no_dummy_when_tool_choice_none_bare() {
        let cfg = build(&req(Some(json!("none"))), &wire_history()).unwrap();
        assert!(cfg.is_none(), "bare-string none suppresses the dummy");
    }

    #[test]
    fn no_dummy_when_tool_choice_none_object() {
        let cfg = build(&req(Some(json!({"type": "none"}))), &wire_history()).unwrap();
        assert!(cfg.is_none(), "object-shape none suppresses the dummy");
    }

    #[test]
    fn no_dummy_when_no_wire_history() {
        // Arrange: no tools, and a transcript with no tool blocks.
        let messages = vec![plain_msg()];

        // Act
        let cfg = build(&req(None), &messages).unwrap();

        // Assert
        assert!(cfg.is_none(), "no history means no false-positive dummy");
    }

    #[test]
    fn no_dummy_when_only_tool_use_present() {
        // Arrange: a lone toolUse with no matching toolResult must not fire
        // the model-visible backfill. That shape is rejected by a
        // model-level pairing check ("tool_use ids were found without
        // tool_result blocks"), which a dummy toolConfig cannot repair, so
        // injecting one would mutate the request for no benefit.
        let messages = vec![tool_use_msg(), plain_msg()];

        // Act
        let cfg = build(&req(None), &messages).unwrap();

        // Assert
        assert!(cfg.is_none());
    }

    #[test]
    fn injects_dummy_when_only_tool_result_present() {
        // Arrange: a lone toolResult is what makes AWS demand a toolConfig
        // (a Converse-level missing-required-field rejection), so routectl
        // must stop omitting one.
        let messages = vec![plain_msg(), tool_result_msg()];

        // Act
        let cfg = build(&req(None), &messages).unwrap().unwrap();

        // Assert
        assert_eq!(cfg.tools.len(), 1);
        assert!(cfg.tool_choice.is_none(), "dummy must not force tool use");
        let ConverseToolDef::Spec { tool_spec } = &cfg.tools[0] else {
            panic!("expected a toolSpec entry");
        };
        assert_eq!(tool_spec.name, HISTORY_COMPAT_TOOL_NAME);
    }

    #[test]
    fn no_dummy_when_tool_result_and_tool_choice_none() {
        // KNOWN UNREPAIRED SHAPE. A toolResult with `tool_choice: "none"`
        // still gets no toolConfig, so AWS still rejects it. Repairing it
        // would mean shipping a tool the caller explicitly forbade --
        // Converse has no native "none" mode, so a present `tools` array
        // defaults to auto-selection. Violating stated caller intent is
        // worse than the rejection.
        let messages = vec![plain_msg(), tool_result_msg()];

        for choice in [json!("none"), json!({"type": "none"})] {
            let cfg = build(&req(Some(choice)), &messages).unwrap();
            assert!(cfg.is_none(), "none must keep the shape unrepaired");
        }
    }

    #[traced_test]
    #[test]
    fn warns_on_dummy_injection() {
        // Act
        let _ = build(&req(None), &wire_history()).unwrap();

        // Assert: an event fires, carrying the provider id and no tool args.
        assert!(logs_contain("injecting reserved dummy toolSpec"));
    }

    #[traced_test]
    #[test]
    fn warns_on_dummy_injection_for_lone_tool_result() {
        // Act
        let messages = vec![plain_msg(), tool_result_msg()];
        let _ = build(&req(None), &messages).unwrap();

        // Assert: the newly-covered path is never a silent mutation.
        assert!(logs_contain("injecting reserved dummy toolSpec"));
    }

    // -----------------------------------------------------------------
    // The non-custom tool drop and its per-request
    // `(bedrock-converse, builtin_tool_unrepresentable)` counter. Log
    // capture here uses `routectl_testkit::capture_events` rather than
    // `logs_contain`: the structured `provider` field is part of what the
    // drop reports, and a substring match on rendered output cannot see it.
    // -----------------------------------------------------------------

    /// A tool kind of another dialect, which the field bag does not carry.
    fn foreign_tool() -> ToolDef {
        ToolDef::Other(json!({
            "type": "local_shell",
            "name": "sentinel_foreign_tool",
        }))
    }

    fn responses_request(tools: Vec<ToolDef>) -> ChatRequest {
        let mut request = ChatRequest {
            tools: Some(tools),
            ..Default::default()
        };
        request.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;
        request
    }

    fn builtin_drop_count() -> u64 {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| {
                e.lane == "bedrock-converse" && e.drop_class == "builtin_tool_unrepresentable"
            })
            .map_or(0, |e| e.drop_count)
    }

    /// The emitted `toolConfig` wire value, so the absence assertion runs
    /// against the serialized body rather than the typed vec.
    fn emitted_tool_config(request: &ChatRequest) -> Value {
        let cfg = build(request, &[]).expect("translation ok");
        serde_json::to_value(&cfg).expect("toolConfig must serialize")
    }

    /// A tool kind of another dialect has no `toolSpec` shape and does not
    /// ride the field bag, so it drops; the counter advances once and the
    /// representable sibling still ships.
    #[test]
    fn a_foreign_dialect_tool_kind_drops_and_bumps_the_drop_counter_once() {
        // Arrange
        let before = builtin_drop_count();
        let request = responses_request(vec![foreign_tool(), custom_tool()]);

        // Act
        let mut wire = Value::Null;
        let events = routectl_testkit::capture_events(|| {
            wire = emitted_tool_config(&request);
        });
        let after = builtin_drop_count();

        // Assert 1 -- the WARN fired, carrying the provider id as a field.
        let warn = events
            .iter()
            .find(|e| {
                e.level == tracing::Level::WARN
                    && e.message
                        .contains("dropping a non-Anthropic tool kind on Converse egress")
            })
            .unwrap_or_else(|| panic!("the drop must warn; got: {events:?}"));
        assert_eq!(warn.field("provider"), Some(ID));

        // Assert 2 -- the tool's name is absent from the EMITTED WIRE VALUE.
        assert!(
            !wire.to_string().contains("sentinel_foreign_tool"),
            "the foreign tool must not reach toolConfig; emitted toolConfig: {wire}"
        );

        // Assert 3 -- positive control: the representable custom tool
        // survived in that same emitted value.
        assert!(
            wire.to_string().contains("get_weather"),
            "the representable sibling tool must survive; emitted toolConfig: {wire}"
        );

        assert_eq!(
            after - before,
            1,
            "the drop counter must advance by exactly one for this request"
        );
    }

    /// Two dropped tool kinds in ONE request is one drop EVENT, not two --
    /// the counter is bumped once per `build_tool_config` call.
    #[test]
    fn two_foreign_tool_kinds_in_one_request_bump_the_drop_counter_once() {
        // Arrange
        let before = builtin_drop_count();
        let request = responses_request(vec![
            foreign_tool(),
            ToolDef::Other(json!({"type": "local_shell"})),
            custom_tool(),
        ]);

        // Act
        let _ = build(&request, &[]).expect("translation ok");
        let after = builtin_drop_count();

        // Assert
        assert_eq!(
            after - before,
            1,
            "two dropped tools in one request is one drop event, not two"
        );
    }

    /// An Anthropic-dialect or library request's builtin is carried by the
    /// field bag, so `toolConfig` neither holds it nor counts a drop, and a
    /// builtin-only request ships no `toolConfig` at all. A Claude target is
    /// what the gate requires; a non-Claude one keeps the counted drop.
    #[test]
    fn a_bag_carried_builtin_stays_out_of_tool_config_and_counts_no_drop() {
        let bash = || ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}));
        let with = |provenance, tools| {
            let mut request = ChatRequest {
                tools: Some(tools),
                ..Default::default()
            };
            request.routectl_internal.provenance = provenance;
            request
        };
        let anthropic = routectl_core::RequestProvenance::AnthropicIngress;
        let library = routectl_core::RequestProvenance::Library;
        // (row, request, expected toolConfig)
        let rows = [
            (
                "anthropic ingress, builtin beside a custom tool",
                with(anthropic, vec![bash(), custom_tool()]),
                json!({"tools": [{"toolSpec": {
                    "name": "get_weather",
                    "inputSchema": {"json": {"type": "object"}}
                }}]}),
            ),
            (
                "anthropic ingress, builtin only",
                with(anthropic, vec![bash()]),
                Value::Null,
            ),
            (
                "library, builtin only",
                with(library, vec![bash()]),
                Value::Null,
            ),
        ];
        for (row, request, expected) in rows {
            // Arrange
            let before = builtin_drop_count();

            // Act
            let wire = emitted_tool_config(&request);

            // Assert
            assert_eq!(wire, expected, "{row}");
            assert_eq!(builtin_drop_count(), before, "{row}: nothing dropped");
        }
    }

    #[test]
    fn a_non_claude_target_keeps_the_builtin_drop_for_an_anthropic_request() {
        // Arrange
        let mut cfg = claude_cfg();
        cfg.model_id = "us.amazon.nova-2-lite-v1:0".into();
        let mut request = ChatRequest {
            tools: Some(vec![ToolDef::Other(
                json!({"type": "bash_20250124", "name": "bash"}),
            )]),
            ..Default::default()
        };
        request.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
        let before = builtin_drop_count();

        // Act
        let gate = bag_carries_builtins(&cfg, &request);
        let _ = build_tool_config(ID, &request, &[], gate).expect("translation ok");

        // Assert
        assert!(!gate, "a non-Claude model refuses Anthropic body fields");
        assert_eq!(builtin_drop_count() - before, 1);
    }

    /// A function-shaped `ToolDef::Other` built without the `ToolDef`
    /// deserializer is an unmodeled kind like any other: from another
    /// dialect it takes the drop and is counted once for the request.
    #[test]
    fn a_function_shaped_other_takes_the_builtin_drop_counted_once_per_request() {
        // Arrange
        let before = builtin_drop_count();
        let request = responses_request(vec![
            ToolDef::Other(json!({
                "type": "function",
                "function": {"name": "sentinel_chat_shaped", "parameters": {"type": "object"}}
            })),
            custom_tool(),
        ]);

        // Act
        let wire = emitted_tool_config(&request);
        let after = builtin_drop_count();

        // Assert
        assert!(
            !wire.to_string().contains("sentinel_chat_shaped"),
            "the function-shaped Other must not reach the wire: {wire}"
        );
        assert!(
            wire.to_string().contains("get_weather"),
            "the representable sibling must survive: {wire}"
        );
        assert_eq!(after - before, 1, "one counted drop for the request");
    }

    /// POSITIVE CONTROL: a request offering only representable custom tools
    /// warns not at all and advances no counter, proving the fixture above
    /// would have surfaced a WARN not actually tied to the builtin.
    #[test]
    fn custom_tools_only_advance_no_builtin_drop_counter() {
        // Arrange
        let before = builtin_drop_count();
        let request = ChatRequest {
            tools: Some(vec![custom_tool()]),
            ..Default::default()
        };

        // Act
        let mut wire = Value::Null;
        let events = routectl_testkit::capture_events(|| {
            wire = emitted_tool_config(&request);
        });
        let after = builtin_drop_count();

        // Assert
        assert!(
            wire.to_string().contains("get_weather"),
            "a representable tool must reach the upstream; emitted toolConfig: {wire}"
        );
        assert!(
            !events
                .iter()
                .any(|e| e.level == tracing::Level::WARN && e.message.contains("dropping")),
            "nothing was unrepresentable, so no drop WARN is owed; got: {events:?}"
        );
        assert_eq!(
            after, before,
            "a request with nothing dropped must not advance the counter"
        );
    }

    // -----------------------------------------------------------------
    // The tool_choice family's two drop classes and their per-REQUEST
    // counters. Each fixture drives the whole `build_tool_config` entry
    // point rather than the private arm, because the per-request placement
    // of the flush is part of what is pinned: a counter bumped inside the
    // arm would pass an arm-level test and still be wrong.
    // -----------------------------------------------------------------

    fn tool_choice_drop_count(class: &str) -> u64 {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == "bedrock-converse" && e.drop_class == class)
            .map_or(0, |e| e.drop_count)
    }

    fn shape_drop_count() -> u64 {
        tool_choice_drop_count("tool_choice_shape_unrepresentable")
    }

    fn name_drop_count() -> u64 {
        tool_choice_drop_count("tool_choice_name_missing")
    }

    /// One request offering a representable tool plus the given tool_choice.
    /// Returns the EMITTED WIRE VALUE of the whole `toolConfig` plus every
    /// captured event, so an absence assertion runs against the serialized
    /// body rather than the typed struct.
    fn emitted_with_tool_choice(choice: Value) -> (Value, Vec<routectl_testkit::CapturedEvent>) {
        let request = ChatRequest {
            tools: Some(vec![custom_tool()]),
            tool_choice: Some(choice),
            ..Default::default()
        };
        let mut wire = Value::Null;
        let events = routectl_testkit::capture_events(|| {
            wire = emitted_tool_config(&request);
        });
        (wire, events)
    }

    /// NEGATIVE CONTROL: a bare-string mode token the Converse `toolChoice`
    /// union has no member for drops, warns with the sanitized token, and
    /// counts once. Before this the arm warned and counted nothing.
    #[test]
    fn converse_unknown_bare_string_tool_choice_drops_and_counts_once() {
        // Arrange
        let before = shape_drop_count();

        // Act
        let (wire, events) = emitted_with_tool_choice(json!("marker_future_mode"));
        let after = shape_drop_count();

        // Assert 1 -- the WARN fired, carrying the provider and the token.
        let warn = events
            .iter()
            .find(|e| {
                e.level == tracing::Level::WARN
                    && e.message.contains("unknown bare-string tool_choice")
            })
            .unwrap_or_else(|| panic!("the drop must warn; got: {events:?}"));
        assert_eq!(warn.field("provider"), Some(ID));

        // Assert 2 -- no toolChoice on the emitted wire value, and no trace
        // of the unusable token riding along.
        assert!(
            !wire.to_string().contains("toolChoice")
                && !wire.to_string().contains("marker_future_mode"),
            "the unusable tool_choice must not reach the upstream; emitted: {wire}"
        );

        // Assert 3 -- positive control: the tools the request offered survived.
        assert!(
            wire.to_string().contains("get_weather"),
            "the request's tools must still ship; emitted: {wire}"
        );

        assert_eq!(
            after - before,
            1,
            "the drop must be counted exactly once for the request"
        );
    }

    /// NEGATIVE CONTROL: an object matching neither the Converse union nor a
    /// typed mode spelling drops and counts on the same class -- one lost
    /// tool_choice is one drop event whichever spelling produced it.
    #[test]
    fn converse_unknown_tool_choice_object_shape_drops_and_counts_once() {
        // Arrange
        let before = shape_drop_count();

        // Act
        let (wire, events) = emitted_with_tool_choice(json!({"marker_unknown_key": "x"}));
        let after = shape_drop_count();

        // Assert
        assert!(
            events.iter().any(|e| {
                e.level == tracing::Level::WARN
                    && e.message.contains("unknown tool_choice object shape")
            }),
            "the drop must warn; got: {events:?}"
        );
        assert!(
            !wire.to_string().contains("toolChoice"),
            "no toolChoice may be invented for an unreadable object; emitted: {wire}"
        );
        assert!(
            wire.to_string().contains("get_weather"),
            "the request's tools must still ship; emitted: {wire}"
        );
        assert_eq!(after - before, 1);
    }

    /// NEGATIVE CONTROL: the Converse-shape `{"tool":{...}}` passthrough with
    /// no usable name. Counts on the name class, and -- because the object IS
    /// a Converse `tool` entry -- must NOT also be reported as an unreadable
    /// object shape: one lost tool_choice is one drop event, not two on two
    /// classes.
    #[test]
    fn converse_passthrough_tool_choice_without_a_name_drops_and_counts_once() {
        // Arrange
        let before_name = name_drop_count();
        let before_shape = shape_drop_count();

        // Act
        let (wire, events) = emitted_with_tool_choice(json!({"tool": {"name": ""}}));
        let after_name = name_drop_count();
        let after_shape = shape_drop_count();

        // Assert 1 -- exactly one WARN, the name one.
        assert_eq!(
            events
                .iter()
                .filter(|e| e.level == tracing::Level::WARN)
                .count(),
            1,
            "one lost tool_choice owes exactly one WARN; got: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| e.message.contains("tool_choice missing or invalid name")),
            "the drop must warn about the name; got: {events:?}"
        );

        // Assert 2 -- nothing forced on the emitted wire value. Substituting
        // `{any:{}}` here would force a DIFFERENT tool than the caller named.
        assert!(
            !wire.to_string().contains("toolChoice"),
            "an unnamed forcing choice must not become a forcing one; emitted: {wire}"
        );

        // Assert 3 -- the name class advanced once, and the shape class not
        // at all: the object was recognized as a Converse `tool` entry.
        assert_eq!(after_name - before_name, 1);
        assert_eq!(
            after_shape, before_shape,
            "a recognized Converse tool entry must not also count as an unreadable shape"
        );
    }

    /// NEGATIVE CONTROL: the Anthropic spelling of the same loss.
    #[test]
    fn converse_anthropic_tool_choice_without_a_name_drops_and_counts_once() {
        // Arrange
        let before = name_drop_count();

        // Act
        let (wire, events) = emitted_with_tool_choice(json!({"type": "tool"}));
        let after = name_drop_count();

        // Assert
        let warn = events
            .iter()
            .find(|e| {
                e.level == tracing::Level::WARN
                    && e.message.contains("tool_choice missing or invalid name")
            })
            .unwrap_or_else(|| panic!("the drop must warn; got: {events:?}"));
        assert_eq!(warn.field("shape_type"), Some("tool"));
        assert!(!wire.to_string().contains("toolChoice"), "emitted: {wire}");
        assert_eq!(after - before, 1);
    }

    /// NEGATIVE CONTROL: the OpenAI spelling of the same loss.
    #[test]
    fn converse_openai_tool_choice_without_a_name_drops_and_counts_once() {
        // Arrange
        let before = name_drop_count();

        // Act
        let (wire, events) = emitted_with_tool_choice(json!({"type": "function", "function": {}}));
        let after = name_drop_count();

        // Assert
        let warn = events
            .iter()
            .find(|e| {
                e.level == tracing::Level::WARN
                    && e.message.contains("tool_choice missing or invalid name")
            })
            .unwrap_or_else(|| panic!("the drop must warn; got: {events:?}"));
        assert_eq!(warn.field("shape_type"), Some("function"));
        assert!(!wire.to_string().contains("toolChoice"), "emitted: {wire}");
        assert_eq!(after - before, 1);
    }

    /// POSITIVE CONTROL for every fixture above: each representable
    /// tool_choice spelling reaches the emitted wire value, warns not at all,
    /// and advances NEITHER counter. Without it the absence assertions above
    /// would pass against an egress that dropped every tool_choice.
    #[test]
    fn representable_tool_choices_survive_and_advance_no_counter() {
        for (choice, expected_member) in [
            (json!("auto"), "auto"),
            (json!("required"), "any"),
            (json!({"auto": {}}), "auto"),
            (json!({"any": {}}), "any"),
            (json!({"tool": {"name": "get_weather"}}), "tool"),
            (json!({"type": "auto"}), "auto"),
            (json!({"type": "any"}), "any"),
            (json!({"type": "tool", "name": "get_weather"}), "tool"),
            (
                json!({"type": "function", "function": {"name": "get_weather"}}),
                "tool",
            ),
        ] {
            // Arrange
            let before_name = name_drop_count();
            let before_shape = shape_drop_count();

            // Act
            let (wire, events) = emitted_with_tool_choice(choice.clone());

            // Assert
            assert!(
                !events.iter().any(|e| e.level == tracing::Level::WARN),
                "{choice} is representable and must not warn; got: {events:?}"
            );
            assert_eq!(
                wire["toolChoice"]
                    .as_object()
                    .and_then(|o| o.keys().next().map(String::as_str)),
                Some(expected_member),
                "{choice} must reach the wire as the {expected_member} member; emitted: {wire}"
            );
            assert_eq!(name_drop_count(), before_name, "{choice} counted a drop");
            assert_eq!(shape_drop_count(), before_shape, "{choice} counted a drop");
        }
    }
    /// Both directions of the split scalar arm. A `null` tool_choice is the
    /// caller declining to set one: nothing is lost, so nothing warns or
    /// counts. A number, boolean, or array is a caller-stated tool_choice no
    /// Converse member carries, and counts once per request on the same class
    /// the string and object paths use.
    #[test]
    fn converse_non_object_non_string_tool_choice_counts_once_and_null_counts_nothing() {
        // Arrange
        let before_null = shape_drop_count();
        let before_null_name = name_drop_count();

        // Act
        let (null_wire, null_events) = emitted_with_tool_choice(Value::Null);

        // Assert -- null records nothing and still ships the tools.
        assert_eq!(shape_drop_count(), before_null, "null counted a drop");
        assert_eq!(name_drop_count(), before_null_name, "null counted a drop");
        assert!(
            !null_events.iter().any(|e| e.level == tracing::Level::WARN),
            "null loses nothing and must not warn; got: {null_events:?}"
        );
        assert!(
            null_wire.to_string().contains("get_weather")
                && !null_wire.to_string().contains("toolChoice"),
            "null ships the tools with no toolChoice; emitted: {null_wire}"
        );

        for (choice, json_type) in [
            (json!(7), "number"),
            (json!(true), "bool"),
            (json!(["auto"]), "array"),
        ] {
            // Arrange
            let before = shape_drop_count();

            // Act
            let (wire, events) = emitted_with_tool_choice(choice.clone());
            let after = shape_drop_count();

            // Assert
            let warn = events
                .iter()
                .find(|e| {
                    e.level == tracing::Level::WARN
                        && e.message.contains("tool_choice of a JSON type")
                })
                .unwrap_or_else(|| panic!("{choice} must warn; got: {events:?}"));
            assert_eq!(warn.field("json_type"), Some(json_type));
            assert!(
                !wire.to_string().contains("toolChoice"),
                "{choice} must not reach the upstream; emitted: {wire}"
            );
            assert!(
                wire.to_string().contains("get_weather"),
                "the request's tools must still ship; emitted: {wire}"
            );
            assert_eq!(after - before, 1, "{choice} must count exactly once");
        }
    }

    #[test]
    fn an_unrepresentable_tool_choice_counts_even_when_no_tool_def_survives() {
        // The population that reaches build_tool_config's no-tools early returns
        // is precisely the malformed-tool_choice-without-tools case, so counting
        // only the with-tools half made drop_rate() read LOW for the requests most
        // likely to be broken. Measured before the fix: delta 0 without tools, 1
        // with them, for the same tool_choice.
        fn shape_count() -> u64 {
            crate::translation_drop_metrics::translation_drop_snapshot()
                .into_iter()
                .find(|e| {
                    e.lane == "bedrock-converse"
                        && e.drop_class == "tool_choice_shape_unrepresentable"
                })
                .map_or(0, |e| e.drop_count)
        }

        // Arrange: a tool_choice no Converse member can carry, and NO tool defs.
        let request = req(Some(json!("marker_future_mode")));
        let before = shape_count();

        // Act
        let out = build(&request, &[]).expect("builds");

        // Assert: absent toolConfig is still the right wire shape, and the lost
        // tool_choice is counted exactly once for the request.
        assert!(
            out.is_none(),
            "no tool def survived, so toolConfig is absent"
        );
        assert_eq!(
            shape_count() - before,
            1,
            "the lost tool_choice must count once even with no tools to force"
        );
    }
    #[test]
    fn an_ambiguous_tool_choice_still_reaches_the_typed_translation() {
        // REGRESSION GUARD. An object carrying BOTH an unusable Converse-shape
        // `tool` entry and a usable typed spelling must still emit the caller's
        // named tool. Making the name-missing case terminal dropped it entirely,
        // and no fixture covered the hybrid, so the suite could not see it.
        fn name_missing_count() -> u64 {
            crate::translation_drop_metrics::translation_drop_snapshot()
                .into_iter()
                .find(|e| {
                    e.lane == "bedrock-converse" && e.drop_class == "tool_choice_name_missing"
                })
                .map_or(0, |e| e.drop_count)
        }

        // Arrange
        let mut hybrid = req(Some(json!({"tool": {}, "type": "tool", "name": "calc"})));
        hybrid.tools = Some(vec![custom_tool()]);
        let before = name_missing_count();

        // Act
        let out = build(&hybrid, &[]).unwrap().unwrap();

        // Assert -- the named tool rides, and nothing was reported lost.
        assert_eq!(
            serde_json::to_value(&out.tool_choice).unwrap(),
            json!({"tool": {"name": "calc"}}),
            "the typed spelling must still translate"
        );
        assert_eq!(
            name_missing_count() - before,
            0,
            "nothing is lost when the fall-through succeeds, so nothing may be counted"
        );

        // Paired control: a PURE Converse-shape entry with no usable name is
        // still terminal and still counted, so the gate narrowed the decision
        // without disabling it.
        let mut pure = req(Some(json!({"tool": {}})));
        pure.tools = Some(vec![custom_tool()]);
        let before_pure = name_missing_count();
        let out_pure = build(&pure, &[]).unwrap().unwrap();
        assert!(
            out_pure.tool_choice.is_none(),
            "an unusable Converse-shape entry still drops"
        );
        assert_eq!(
            name_missing_count() - before_pure,
            1,
            "and still counts once"
        );
    }
}
