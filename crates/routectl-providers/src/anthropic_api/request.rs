//! Request normalization: routectl shape -> Anthropic wire format.
//!
//! v0.4.0: rewritten to consume the typed canonical (ContentPart,
//! SystemContent, ToolDef) so cache_control round-trips end-to-end on
//! the Anthropic-in / Anthropic-out and Anthropic-in / Bedrock-Invoke-out
//! paths. Forward-compat: ContentPart::Other and ToolDef::Other pass
//! through verbatim, so a new Anthropic block or builtin tool ships
//! without code edits here.
//!
//! Translation rules:
//! - `req.system` is read directly into the wire `system` field (Text or
//!   Blocks). The `Role::System` lift is the `req.system`-ABSENT path
//!   only: when no canonical system is supplied, the leading run of
//!   Role::System messages in `req.messages` is lifted as the system
//!   prompt. Every other system turn rides the wire as a `role: "system"`
//!   message, or in the adjacent user turn where a system turn cannot
//!   stand, or, when that user turn cannot hold all of it, is lifted after
//!   the leading run (see `messages::LaterSystemTurns`).
//! - User content is translated typed-block-by-typed-block. Unknown
//!   blocks pass through via ContentPart::Other -> ContentBlock::Other.
//! - Assistant content with reasoning_details (multi-turn tool-use)
//!   continues to require a signature on each thinking block.
//! - Tool message: the canonical Tool role becomes a user message with
//!   a tool_result block, same as today.
//! - Tools: ToolDef::Custom -> AnthropicTool::Custom (cache_control,
//!   defer_loading, strict, optional type_tag); ToolDef::Other ->
//!   AnthropicTool::Builtin (passthrough Value), except the OpenAI
//!   Responses hosted-MCP and hosted web search tools, which are withheld.
//!   Off the Mantle lane a Responses client's hosted web search is first
//!   converted to Claude's own (`hosted_search`), and ships.
//! - Top-level cache_control and anthropic_beta are set on the body.
//! - cache_control::validate runs before serialization
//!   unconditionally (release builds too): it protects direct /
//!   library callers without an ingress from cap/ordering
//!   violations, in all build modes.
//!
//! This file is the orchestrator. The per-shape translation primitives
//! live in sibling modules: `system` (system prompt), `tools` (tool +
//! tool_choice), `messages` (per-role content blocks + replay
//! invariants), and `extras` (thinking-budget composition + post-merge
//! body reconciliation). `normalize` wires them together and owns the
//! top-level body assembly plus the cache_control breakpoint validation.

use std::borrow::Cow;

use serde_json::Value;

use routectl_core::cache_control::{self, BreakpointPosition};
use routectl_core::tool_def::{FreeformLoss, choice_forbids_calls, declares_tools};
use routectl_core::wire_check::{EditKind, EditSite, EgressKind, WireTap};
use routectl_core::{
    ChatRequest, ContentPart, CoreHistoryReasoning, Error, Message, MessageContent, Result, Role,
    TranslationKey, TranslationReason,
};

use crate::managed_keys::{Dialect, client_extras_for};

// `ReasoningDetail` and `ReasoningDetailKind` are referenced by the inline
// test modules below via `use super::*;`; the orchestrator code does not use
// them directly, so the import is test-gated to avoid unused-import warnings
// in release builds.
#[cfg(test)]
use routectl_core::{ReasoningDetail, ReasoningDetailKind};

use super::types::{
    AnthropicContent, AnthropicRequest, AnthropicSystem, AnthropicTool, ContentBlock,
};

// Primitives used only by the orchestrator below.
use super::extras::{
    MESSAGES_INGRESS, ThinkingStrip, merge_provider_extras, reconcile_output_config_effort,
    resolve_max_tokens, shipped_thinking,
};
pub(crate) use super::messages::WireOrigins;
pub(crate) use super::messages::sent_reasoning_text;
use super::messages::{
    LaterSystemTurns, SystemTurnPolicy, normalize_replay_invariants_tracked, translate_messages,
};
use super::tools::{
    apply_parallel_tool_use, declare_parallel_tool_calls_consumed, parallel_tool_calls_extra,
    translate_tool_choice_withholding_tools, translate_tools, withholds_freeform_choice,
};
use crate::allowed_tools::{ListConversion, convert_list};

// Re-exports for callers outside this module. The Bedrock egress reuses
// the canonical-side Anthropic-shape primitives via
// `crate::anthropic_api::request::<name>`; keeping these paths stable
// means those call sites need no edits across the file split.
// The Bedrock Converse egress composes its bag `thinking` and adaptive
// effort through the same two functions this egress uses; its tests compare
// against the canonical translation directly.
use super::carriers::Carriers;
#[cfg(all(test, feature = "bedrock"))]
pub(crate) use super::extras::build_thinking;
pub(crate) use super::extras::{build_output_config, is_active_thinking_type};
#[cfg(feature = "bedrock")]
pub(crate) use super::extras::{client_sent_output_config_effort, compose_thinking, peek_thinking};
pub(crate) use super::system::translate_system;
use super::system::translate_system_carrying;
// The billing-aware lift is used by BOTH the anthropic-api orchestrator
// below and the Bedrock Converse egress, so it is visible crate-wide and
// needs no feature gate: the orchestrator in this file consumes it in
// every build. Converse once used an unfiltered variant, which was safe
// only while it lifted exclusively when no top-level system existed; now
// that it merges both sources, an unfiltered lift would forward a
// client-fingerprinting block to a third-party upstream whenever both are
// present.
pub(crate) use super::system::lift_legacy_system_stripped;

// `effort_ratio` is surfaced only for the inline test modules below (via
// `use super::*;`); test-gated so it does not register as an unused
// re-export in release builds.
#[cfg(test)]
use super::extras::effort_ratio;

// ---------------------------------------------------------------------------
// Per-request policy-action tallies
// ---------------------------------------------------------------------------

// This path withholds the fingerprint on three surfaces sharing one tally: the
// canonical top-level `system`, the `Role::System` legacy lift, and forwarded
// system turns. The two system-field surfaces are exclusive in one assembly
// today -- the lift runs only when no canonical system survives -- but the
// class is counted per request, not per branch.
pub(crate) use super::tools::{HostedToolWithholdTally, carries_tool, withholds_choice};
#[cfg(feature = "bedrock")]
pub(crate) use super::tools::{
    RESPONSES_HOSTED_MCP_TYPE, speaks_builtins, translate_builtin_tools,
};
pub(crate) use crate::managed_keys::ForeignDialectExtraTally;
pub(crate) use crate::translation_drop_metrics::ClientFingerprintStripTally;

/// Count this request's hosted-MCP tool withhold on the anthropic lane and
/// report it on the attempt's translation report. A policy action rather than
/// a drop: the tool carries the caller's remote-server credentials, and
/// routectl withholds it from this upstream whatever the upstream would make
/// of it. Takes the request so a background probe records nothing -- see
/// `super::probe_aware_metrics`.
/// TRANSLATION-DROP: policy-action class=hosted_mcp_tool_withheld test=an_anthropic_request_carrying_a_hosted_mcp_tool_counts_one_policy_action
fn flush_hosted_mcp_withheld(hosted: &HostedToolWithholdTally, req: &ChatRequest) {
    if !(hosted.mcp_withheld() && super::is_client_traffic(req)) {
        return;
    }
    crate::translation_drop_metrics::record_translation_policy_action(
        super::LANE,
        "hosted_mcp_tool_withheld",
    );
    let Some(report) = req.routectl_internal.translation_report.as_ref() else {
        return;
    };
    if let Some(key) = TranslationKey::from_tool_type(super::tools::RESPONSES_HOSTED_MCP_TYPE) {
        report.record(TranslationReason::HostedToolWithheld(key));
    }
}

/// Count this request's hosted web search tool withhold on the anthropic lane
/// and report it on the attempt's translation report. The Anthropic Messages
/// format has no tool of the Responses hosted web search type, so the
/// upstream would refuse the whole request. A background probe records
/// nothing.
/// TRANSLATION-DROP: lane=anthropic class=hosted_web_search_unrepresentable test=an_anthropic_request_carrying_the_hosted_web_search_counts_one_drop
fn flush_hosted_web_search_withheld(hosted: &HostedToolWithholdTally, req: &ChatRequest) {
    if hosted.web_search_withheld() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "hosted_web_search_unrepresentable",
        );
        report_tools_withheld(hosted.web_search_keys(), req);
    }
}

/// Count this request's freeform tool withhold on the anthropic lane. The
/// Anthropic Messages format has no free-text tool. A background probe records
/// nothing.
/// TRANSLATION-DROP: lane=anthropic class=freeform_tool_unrepresentable test=an_anthropic_shaped_freeform_withhold_counts_once_on_its_own_lane
fn flush_freeform_withheld(hosted: &HostedToolWithholdTally, req: &ChatRequest) {
    if hosted.freeform_withheld() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "freeform_tool_unrepresentable",
        );
    }
}

/// Count this request's withheld tools that are no functions on the anthropic
/// lane, and report them: its client's format is not Anthropic's. A background
/// probe records nothing.
/// TRANSLATION-DROP: lane=anthropic class=builtin_tool_unrepresentable test=the_loss_is_counted_reported_and_logged_once_and_each_tool_is_declared
fn flush_builtin_withheld(hosted: &HostedToolWithholdTally, req: &ChatRequest) {
    if hosted.builtin_withheld() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "builtin_tool_unrepresentable",
        );
        report_tools_withheld(hosted.builtin_keys(), req);
    }
}

/// Record each withheld tool type on the attempt's translation report, under
/// the capability key the router derives from the same type.
pub(crate) fn report_tools_withheld(keys: &[TranslationKey], req: &ChatRequest) {
    if let Some(report) = req.routectl_internal.translation_report.as_ref() {
        for key in keys {
            report.record(TranslationReason::HostedToolWithheld(key.clone()));
        }
    }
}

/// Count this request's fingerprint withhold on the anthropic lane. Takes the
/// request so a background probe records nothing -- see
/// `super::probe_aware_metrics`.
fn flush_fingerprint_tally(fingerprint: &ClientFingerprintStripTally, req: &ChatRequest) {
    if fingerprint.stripped() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_policy_action(
            super::LANE,
            "client_fingerprint_stripped",
        );
    }
}

/// Per-request record that this assembly dropped the non-text parts of a
/// `Role::System` turn. An ingress keeps such a turn in place rather than lift
/// it; when the turn does not ride the wire as a system turn, its text is
/// lifted into the `system` field, which carries text blocks only, so its
/// images, documents and forward-compat parts are lost. Caller-owned for the
/// same reason as [`ResponseFormatTally`].
#[must_use = "a system-part drop counts nothing until its lane flushes it"]
#[derive(Debug, Default)]
pub(crate) struct SystemPartDropTally {
    dropped: bool,
}

impl SystemPartDropTally {
    const fn record(&mut self) {
        self.dropped = true;
    }

    /// Whether this request lost a non-text system-turn part.
    pub(crate) const fn dropped(&self) -> bool {
        self.dropped
    }
}

/// Per-request record that a canonical tool turn's file part lost its inline
/// bytes to the media placeholder: the file has no document form on this
/// wire, and the opaque block it would otherwise ride in carries the bytes
/// in a JSON field rather than a media slot. Caller-owned for the same
/// reason as [`ResponseFormatTally`].
#[must_use = "a tool-result media drop counts nothing until its lane flushes it"]
#[derive(Debug, Default)]
pub(crate) struct ToolResultMediaTally {
    dropped: bool,
}

impl ToolResultMediaTally {
    /// Whether this request lost tool-result media to the placeholder.
    pub(crate) const fn dropped(&self) -> bool {
        self.dropped
    }
}

/// Count this request's dropped tool-result media on the anthropic lane.
/// Takes the request so a background probe records nothing.
/// TRANSLATION-DROP: lane=anthropic class=tool_result_media_unrepresentable test=a_tool_turn_inline_file_without_a_document_form_becomes_the_placeholder_on_anthropic_api
fn flush_tool_result_media_tally(tally: &ToolResultMediaTally, id: &str, req: &ChatRequest) {
    if tally.dropped() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "tool_result_media_unrepresentable",
        );
        tracing::warn!(
            provider = id,
            "anthropic-api egress: dropping tool result file bytes with no document form; a \
             placeholder keeps their position",
        );
    }
}

pub(crate) use crate::cache_marker_members::CacheMarkerMemberTally;
use crate::cache_marker_members::MemberStrip;

/// How the assembly treats the unmodeled members of the request's cache
/// markers: `beta_gated` names the members whose gating beta this lane
/// withholds from the request (see
/// [`crate::beta_withhold::withheld_marker_members`]), and `tally` records a
/// request that lost any. A request of another dialect loses every member.
pub(crate) struct MarkerMembers<'a> {
    pub(crate) beta_gated: &'a [&'static str],
    pub(crate) tally: &'a mut CacheMarkerMemberTally,
}

/// Count this request's removed cache-marker members on the anthropic lane.
/// Takes the request so a background probe records nothing. Names keys, never
/// values.
/// TRANSLATION-DROP: lane=anthropic class=cache_control_members_dropped test=a_withheld_scope_beta_drops_scope_counts_once_and_declares_it_on_anthropic_api
fn flush_marker_member_tally(tally: &CacheMarkerMemberTally, id: &str, req: &ChatRequest) {
    if tally.dropped() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "cache_control_members_dropped",
        );
        tracing::debug!(
            provider = id,
            members = %tally.names_for_log(),
            "anthropic-api egress: cache_control members dropped; this lane withholds their \
             beta or the request is of another dialect",
        );
    }
}

/// Declare this request's plain-text prior-turn reasoning removed, judging
/// a typed duplicate by what the Anthropic-shaped assembly sends, and say
/// whether any was lost. Bedrock Invoke shares the assembly and the rule.
pub(crate) fn strip_plaintext_reasoning(req: &ChatRequest) -> bool {
    let history_reasoning = req
        .routectl_internal
        .history_reasoning
        .unwrap_or(CoreHistoryReasoning::Auto);
    crate::plaintext_reasoning::strip_plaintext_reasoning(req, |_, typed| {
        sent_reasoning_text(history_reasoning, typed)
    })
}

/// Remove this request's plain-text prior-turn reasoning, which the Messages
/// API replays only as signed thinking blocks, and count the loss once on
/// the anthropic lane. Bedrock Mantle Anthropic counts here too. Takes the
/// request so a background probe records nothing.
/// TRANSLATION-DROP: lane=anthropic class=reasoning_plaintext_unsupported test=plain_text_history_reasoning_counts_once_and_is_declared_on_the_anthropic_lane
fn count_plaintext_reasoning(id: &str, req: &ChatRequest) {
    if strip_plaintext_reasoning(req) && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "reasoning_plaintext_unsupported",
        );
        tracing::debug!(
            provider = id,
            "anthropic-api egress: plain-text history reasoning dropped; the Messages API \
             replays only signed thinking blocks",
        );
    }
}

/// Declare the search blocks an earlier OpenAI reply was converted to left out
/// of the body and count the request once on the anthropic lane when it holds
/// one: Claude refuses a search result without its own encrypted copy. Bedrock
/// Mantle Anthropic counts here too. Takes the request so a background probe
/// records nothing.
/// TRANSLATION-DROP: lane=anthropic class=foreign_search_result test=converted_search_blocks_are_declared_and_counted_once_on_every_claude_lane
fn count_own_search_blocks(id: &str, req: &ChatRequest) {
    if crate::hosted_search::declare_own_blocks_left_out(req) && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "foreign_search_result",
        );
        tracing::debug!(
            provider = id,
            "anthropic-api egress: dropping search blocks converted from another provider's reply",
        );
    }
}

/// Count this request once on the anthropic lane when its hosted search held a
/// setting Claude's search tool has none for. Takes the request so a
/// background probe records nothing.
/// TRANSLATION-DROP: lane=anthropic class=search_setting_unsupported test=a_search_setting_claude_has_none_for_counts_once
fn count_search_setting(id: &str, req: &ChatRequest) {
    if super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "search_setting_unsupported",
        );
        tracing::debug!(
            provider = id,
            "anthropic-api egress: dropping a web search setting Claude's search tool has none for",
        );
    }
}

/// Declare a Responses client's reasoning remainder removed from the body
/// and count the request once on the anthropic lane when a control in it has
/// no slot here. Bedrock Mantle Anthropic counts here too. Takes the request
/// so a background probe records nothing.
/// TRANSLATION-DROP: lane=anthropic class=reasoning_controls_unrepresentable test=responses_reasoning_controls_count_once_and_are_declared_on_the_anthropic_lane
fn count_reasoning_remainder(id: &str, req: &ChatRequest, body: &Value) {
    let display = body.pointer("/thinking/display").and_then(Value::as_str);
    if crate::responses_reasoning::account_reasoning_remainder(req, display)
        && super::is_client_traffic(req)
    {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "reasoning_controls_unrepresentable",
        );
        tracing::debug!(
            provider = id,
            "anthropic-api egress: Responses reasoning controls dropped; the Messages API has \
             no slot for them",
        );
    }
}

/// Count this request's dropped non-text system-turn parts on the anthropic
/// lane. Takes the request so a background probe records nothing.
fn flush_system_part_tally(tally: &SystemPartDropTally, id: &str, req: &ChatRequest) {
    if tally.dropped() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "system_part_unrepresentable",
        );
        tracing::debug!(
            provider = id,
            "anthropic-api egress: non-text parts or carried members of a system-role turn \
             dropped; the system field carries text only",
        );
    }
}

/// Per-request record of what the canonical `response_format` lost on its way
/// to `output_config.format`: a type tag [`response_format_to_anthropic_format`]
/// cannot map, or a mapped `json_schema` whose `name` / `strict` the format
/// object cannot carry. Caller-owned for the same reason as
/// [`ClientFingerprintStripTally`]: the assembly that records into it serves
/// two telemetry lanes, so each lane flushes it under its own lane constant,
/// outside every fallible step.
#[must_use = "a response_format loss counts nothing until its lane flushes it"]
#[derive(Debug, Default)]
pub(crate) struct ResponseFormatTally {
    unrecognized: bool,
    format_keys_lost: bool,
}

impl ResponseFormatTally {
    const fn record_unrecognized(&mut self) {
        self.unrecognized = true;
    }

    const fn record_format_keys_lost(&mut self) {
        self.format_keys_lost = true;
    }

    /// Whether this request's structured-output directive was dropped for an
    /// unrecognized type tag.
    pub(crate) const fn unrecognized(&self) -> bool {
        self.unrecognized
    }

    /// Whether this request's converted format shipped without the `name` /
    /// `strict` its `json_schema` carried.
    pub(crate) const fn format_keys_lost(&self) -> bool {
        self.format_keys_lost
    }
}

/// Count this request's `response_format` losses on the anthropic lane.
/// Takes the request so a background probe records nothing -- see
/// `super::probe_aware_metrics`.
/// TRANSLATION-DROP: lane=anthropic class=response_format_keys_unrepresentable test=response_format_name_and_strict_count_once_on_the_anthropic_lane
fn flush_response_format_tally(tally: &ResponseFormatTally, req: &ChatRequest) {
    if tally.unrecognized() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "response_format_unrepresentable",
        );
    }
    if tally.format_keys_lost() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "response_format_keys_unrepresentable",
        );
    }
}

/// Count this request's foreign-dialect client extras on the anthropic lane:
/// keys a client of another ingress dialect sent, spelled for that dialect's
/// upstream, which Anthropic Messages refuses as extra inputs. Takes the
/// request so a background probe records nothing. Names keys, never values.
/// TRANSLATION-DROP: lane=anthropic class=foreign_dialect_extra test=foreign_dialect_extras_are_absent_from_every_anthropic_shape_egress_and_counted_once
fn flush_foreign_dialect_tally(tally: &ForeignDialectExtraTally, id: &str, req: &ChatRequest) {
    if tally.dropped() && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "foreign_dialect_extra",
        );
        tracing::debug!(
            provider = id,
            keys = %tally.keys_for_log(),
            "anthropic-api egress: client extras from another ingress dialect dropped",
        );
    }
}

/// Account for the members `req`'s carrier nodes hold. A request of another
/// dialect emits none of them: each is declared removed and the request is
/// noted in `foreign`. A same-dialect request emits them, all but a
/// message's own cache marker, which is declared removed.
fn account_carried_members(req: &ChatRequest, foreign: &mut ForeignDialectExtraTally) {
    if Carriers::for_request(req) == Carriers::Emit {
        crate::managed_keys::declare_message_cache_marker(
            super::wire_edits::tap_of(req),
            &req.messages,
            "/messages/*",
        );
    } else {
        crate::managed_keys::withhold_carried_members(req, EgressKind::AnthropicApi, foreign);
    }
}

/// Which `Role::System` turns the legacy lift consumes and where the rest
/// ride, for a request on a lane that does (`forward_system_turns`) or does
/// not accept an in-message system turn.
///
/// With no in-message system role every turn is lifted. Otherwise the
/// leading run is the system prompt and is lifted when no canonical system
/// ships (`filtered_system`), and every later turn is an instruction kept at
/// its position. A client speaking the Anthropic wire gets its turns where
/// it put them; any other request has each turn the lift did not take (a
/// later one, or a leading one kept beside the canonical system) placed
/// where the wire accepts it, the walk leaving to the lift only a turn it
/// can place nowhere. When the cloak will relocate the client system
/// (`cloak_relocates_system`), it removes every system turn after the
/// assembly, folds the leading run into its opening reminder and lands a
/// later turn beside its user message, so the leading run, and any turn the
/// walk would lift, stays where it stands for it.
fn resolve_system_turn_policy(
    req: &ChatRequest,
    forward_system_turns: bool,
    cloak_relocates_system: bool,
    filtered_system: Option<&routectl_core::SystemContent>,
) -> SystemTurnPolicy {
    if !forward_system_turns {
        return SystemTurnPolicy::Lift;
    }
    let later =
        if req.routectl_internal.provenance == routectl_core::RequestProvenance::AnthropicIngress {
            LaterSystemTurns::AsSent
        } else {
            LaterSystemTurns::PositionChecked
        };
    SystemTurnPolicy::Place {
        leading: routectl_core::leading_system_turn_count(&req.messages),
        lift_leading: filtered_system.is_none(),
        relocated_after: cloak_relocates_system,
        later,
    }
}

/// Declare removed each carried member of every `Role::System` turn the
/// legacy lift consumes: the lifted text keeps no message or block of its
/// own to carry them. Returns whether any turn carried one. A name that is
/// not token-shaped is left undeclared, so it still surfaces as a finding.
fn declare_lifted_turn_members<'m>(
    tap: Option<&WireTap>,
    turns: impl Iterator<Item = (usize, &'m Message)>,
) -> bool {
    let mut carried = false;
    for (index, msg) in turns {
        if !matches!(msg.role, Role::System) {
            continue;
        }
        let parent = format!("/messages/{index}");
        for (key, _) in msg.forwardable_extras() {
            carried = true;
            declare_member_removed(tap, &parent, key);
        }
        let MessageContent::Parts(parts) = &msg.content else {
            continue;
        };
        for (block, part) in parts.iter().enumerate() {
            let ContentPart::Known(known) = part else {
                continue;
            };
            let parent = format!("{parent}/content/{block}");
            for (key, _) in known.forwardable_extras() {
                carried = true;
                declare_member_removed(tap, &parent, key);
            }
        }
    }
    carried
}

fn declare_member_removed(tap: Option<&WireTap>, parent: &str, key: &str) {
    if let Some(path) = crate::wire_declare::member_pointer(parent, key) {
        super::wire_edits::declare(
            tap,
            routectl_core::wire_check::EditSite::DialectFieldStrip,
            path,
            routectl_core::wire_check::EditKind::Remove,
        );
    }
}

/// The `Role::System` turns the legacy lift consumes, each with its index in
/// `req.messages`: the turns the policy lifts, then each position-checked
/// turn the walk could not place.
struct LiftedTurns<'a> {
    messages: Cow<'a, [Message]>,
    indices: Vec<usize>,
}

impl<'a> LiftedTurns<'a> {
    fn of(req: &'a ChatRequest, policy: SystemTurnPolicy, later: &[usize]) -> Self {
        let lifted = policy.lifted_messages(&req.messages);
        let mut indices: Vec<usize> = (0..lifted.len()).collect();
        if later.is_empty() {
            return Self {
                messages: Cow::Borrowed(lifted),
                indices,
            };
        }
        let later = later
            .iter()
            .filter_map(|&index| req.messages.get(index).map(|msg| (index, msg)));
        let mut messages = lifted.to_vec();
        for (index, msg) in later {
            indices.push(index);
            messages.push(msg.clone());
        }
        Self {
            messages: Cow::Owned(messages),
            indices,
        }
    }

    fn turns(&self) -> impl Iterator<Item = (usize, &Message)> {
        self.indices.iter().copied().zip(self.messages.iter())
    }
}

/// The wire `system` field: the canonical system, then the text the legacy
/// lift takes from `lifted`, counting and declaring what the lift loses.
#[allow(clippy::too_many_arguments)]
fn build_wire_system(
    id: &str,
    filtered_system: Option<&routectl_core::SystemContent>,
    lifted: &LiftedTurns<'_>,
    carriers: Carriers,
    fingerprint: &mut ClientFingerprintStripTally,
    system_parts: &mut SystemPartDropTally,
    tap: Option<&WireTap>,
) -> Option<AnthropicSystem> {
    // A lifted system turn's non-text parts have no home in the `system`
    // field, which carries text blocks only.
    // TRANSLATION-DROP: lane=anthropic class=system_part_unrepresentable test=a_non_text_system_part_the_lift_cannot_carry_is_counted_on_the_anthropic_lane
    // TRANSLATION-DROP: lane=bedrock-invoke class=system_part_unrepresentable test=a_non_text_system_part_is_counted_on_the_invoke_lane
    if crate::system_filter::carries_non_text_system_part(&lifted.messages) {
        system_parts.record();
    }
    // The same class: a lifted turn's carried members have no home in the
    // `system` field either. A request whose members never ride this wire
    // was already counted with its foreign-dialect extras.
    if carriers == Carriers::Emit && declare_lifted_turn_members(tap, lifted.turns()) {
        system_parts.record();
    }
    let primary = filtered_system.map(|system| translate_system_carrying(system, carriers));
    if lifted.messages.is_empty() {
        return primary;
    }
    // Legacy lift: strip the billing block from the lifted text too.
    // lift_legacy_system_stripped joins Role::System messages into one
    // flat system text. Filter each text part through the
    // same billing predicate so the fingerprint never reaches a
    // third-party host via this path either. A separate flag keeps
    // the log line one-per-strip: the req.system branch already
    // warned if it dropped.
    //
    // On a lane with no in-message system role every Role::System turn
    // is lifted, after the canonical system when one is present, since
    // the text of each turn left here would otherwise be lost. On a lane
    // that has one, the leading run is lifted when no canonical system
    // ships: it is the system prompt. Any other turn (a later one, or a
    // leading one kept beside the canonical system) is placed by its
    // position and is lifted only when it can stand neither there nor in
    // the adjacent user message.
    let mut legacy_dropped = false;
    let lifted_content = lift_legacy_system_stripped(&lifted.messages, &mut legacy_dropped);
    if legacy_dropped {
        tracing::debug!(
            provider = id,
            "anthropic-api egress: Claude Code billing/attribution system block \
                 dropped (legacy Role::System path)",
        );
        // Same class, same tally, for the same reason stated at the
        // canonical-system site -- one record per request, not one per
        // surface that withheld the fingerprint.
        // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=the_legacy_lift_billing_strip_counts_one_policy_action
        fingerprint.record();
    }
    let legacy = lifted_content.as_ref().map(translate_system);
    let lifted_block = match (&primary, &legacy) {
        (Some(AnthropicSystem::Blocks(blocks)), Some(_)) => Some(blocks.len()),
        _ => None,
    };
    let into_string = matches!(
        (&primary, &legacy),
        (Some(AnthropicSystem::Text(_)), Some(_))
    );
    super::wire_edits::declare_system_turn_lift(tap, lifted.turns(), lifted_block, into_string);
    super::system::append_system(primary, legacy)
}

// ---------------------------------------------------------------------------
// Sampling clamp (shared with the Bedrock egresses)
// ---------------------------------------------------------------------------

/// Clamp sampling params for Claude thinking mode. While thinking spends
/// reasoning budget (`is_active_thinking_type`: `enabled` and `adaptive`)
/// Anthropic accepts only `temperature = 1.0` and no `top_p`, so a client
/// temperature is rewritten to 1.0 and `top_p` is dropped. A request with no
/// client temperature ships none: 1.0 is the documented default.
/// `thinking_type` is the EMITTED `thinking.type`; any other type, or none,
/// keeps the caller's sampling. Anthropic also rejects a request carrying
/// both `temperature` and `top_p`, so outside active thinking `top_p`
/// survives only when no temperature is in play; temperature wins.
///
/// Shared by the Anthropic-API egress (`normalize` below, inherited by the
/// Bedrock-Invoke seam) and the Bedrock-Converse `inferenceConfig` builder so
/// the clamp cannot drift between the two seams that build sampling
/// independently. Returns `(temperature, top_p)`.
pub(crate) fn clamp_sampling_for_thinking(
    thinking_type: Option<&str>,
    temperature: Option<f64>,
    top_p: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    if thinking_type.is_some_and(is_active_thinking_type) {
        // Baked seed verdict: the refusal depends on the emitted thinking
        // type, but learned verdicts key one field per target, so a learned
        // drop would also strip temperature from non-thinking requests.
        // SEED-VERDICT: acceptance-seed -- the refusal is conditional on
        // active thinking, which a one-field learned verdict cannot express.
        return (temperature.map(|_| 1.0f64), None);
    }
    // Baked seed verdict: the refusal depends on the other sampling key being
    // present, so a learned one-field drop would also strip `top_p` from
    // requests that send it alone, which the host accepts.
    // SEED-VERDICT: acceptance-seed -- the refusal is conditional on both
    // sampling keys being present, which a one-field learned verdict cannot
    // express.
    let top_p = if temperature.is_some() { None } else { top_p };
    (temperature, top_p)
}

/// Map the canonical OpenAI-shape `response_format` onto the Anthropic-shape
/// `output_config.format` object. This is the inverse of the openai-compat
/// wire-lift (`openai_compat::wire_lift::response_format`):
///
///   `{type:json_schema, json_schema:{schema, name?, strict?}}`
///       -> `{type:json_schema, schema}`
///   `{type:json_object}` -> `{type:json_object}`
///
/// `name` and `strict` are NOT carried across: Anthropic's
/// `output_config.format` accepts only `type` and `schema`, and a body
/// carrying either key is rejected outright (measured 2026-08-11: HTTP 400
/// `output_config.format.name: Extra inputs are not permitted`, same for
/// `.strict`). The caller's `json_schema.schema` rides through untouched.
/// See `drop_unrepresentable_output_format_keys`, which closes the same gap
/// for a caller-supplied `output_config.format` that never passes through
/// here.
///
/// Returns the mapped format plus which unrepresentable keys the source
/// carried, so the caller can fold them into the single per-request
/// diagnostic. A plain `text` directive maps to nothing and loses nothing;
/// every other outcome drops the directive with a WARN, and the
/// unrecognized-type outcome is reported separately so each lane sharing this
/// converter can count it under its own lane. Shared with the Bedrock-Converse
/// bag builder so both Claude seams map the directive the same way.
pub(crate) fn response_format_to_anthropic_format(response_format: &Value) -> AnthropicFormat {
    let Some(obj) = response_format.as_object() else {
        tracing::warn!(
            "response_format is not an object; dropping structured-output \
             directive on Anthropic egress"
        );
        return AnthropicFormat::Malformed;
    };
    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        tracing::warn!(
            "response_format carries no string type token; dropping \
             structured-output directive on Anthropic egress"
        );
        return AnthropicFormat::Malformed;
    };
    match kind {
        "json_schema" => {
            let Some(js) = obj.get("json_schema").and_then(Value::as_object) else {
                tracing::warn!(
                    "response_format json_schema is absent or not an object; \
                     dropping structured-output directive on Anthropic egress"
                );
                return AnthropicFormat::Malformed;
            };
            let Some(schema) = js.get("schema").cloned() else {
                tracing::warn!(
                    "response_format json_schema carries no json_schema.schema; \
                     dropping structured-output directive on Anthropic egress"
                );
                return AnthropicFormat::Malformed;
            };
            let mut format = serde_json::Map::new();
            format.insert("type".into(), Value::from("json_schema"));
            format.insert("schema".into(), schema);
            let dropped = DroppedFormatKeys {
                name: js.contains_key("name"),
                strict: js.contains_key("strict"),
            };
            AnthropicFormat::Mapped(Value::Object(format), dropped)
        }
        "json_object" => AnthropicFormat::Mapped(
            serde_json::json!({"type": "json_object"}),
            DroppedFormatKeys::default(),
        ),
        // TRANSLATION-DROP: structural -- `text` asks for the default unstructured
        // output, which a body with no `output_config.format` already gets.
        "text" => AnthropicFormat::PlainText,
        // `output_config.format` has no member for a structured-output mode
        // outside the ones above, and a guessed mapping would constrain the
        // output in a way the caller never asked for. Each lane sharing this
        // converter counts the drop once per request under its own lane.
        // TRANSLATION-DROP: lane=anthropic class=response_format_unrepresentable test=an_unrecognized_response_format_is_absent_from_the_anthropic_body_and_counted
        // TRANSLATION-DROP: lane=bedrock-invoke class=response_format_unrepresentable test=an_unrecognized_response_format_is_absent_from_the_invoke_body_and_counted
        // TRANSLATION-DROP: lane=bedrock-converse class=response_format_unrepresentable test=an_unrecognized_response_format_is_absent_from_the_converse_bag_and_counted
        other => {
            tracing::warn!(
                response_format_type = other,
                "unrecognized response_format shape; dropping structured-output \
                 directive on Anthropic egress"
            );
            AnthropicFormat::UnrecognizedType
        }
    }
}

/// What [`response_format_to_anthropic_format`] made of a canonical
/// `response_format`.
pub(crate) enum AnthropicFormat {
    /// The directive maps onto `output_config.format`, with the source keys
    /// that format cannot carry.
    Mapped(Value, DroppedFormatKeys),
    /// The default unstructured mode: nothing to map and nothing lost.
    PlainText,
    /// A type tag outside `json_schema` / `json_object` / `text`. Dropped, and
    /// counted by each lane on its own drop counter.
    UnrecognizedType,
    /// Not an object, no string type token, or a `json_schema` with no
    /// schema. Dropped with the WARN only.
    Malformed,
}

/// Insert `format` under `output_config.format` in `obj`, preserving any
/// existing `output_config` sub-keys (e.g. `effort`). A `format` already
/// present is left untouched (a caller-supplied `output_config.format` wins
/// over the canonical `response_format`). Creates `output_config` when
/// absent. Shared with the Bedrock-Converse bag builder.
///
/// Returns whether `format` was inserted, so a caller can tell a format that
/// ships from one discarded in favour of the caller's own.
pub(crate) fn set_output_config_format(
    obj: &mut serde_json::Map<String, Value>,
    format: Value,
) -> bool {
    let oc = obj
        .entry("output_config")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !oc.is_object() {
        // A pre-existing non-object output_config (null / scalar / array,
        // e.g. from a malformed provider_extras forward-compat sweep) cannot
        // carry a `format` sibling. Anthropic requires output_config to be an
        // object, so replace the malformed value with a fresh object rather
        // than silently dropping the caller's structured-output directive.
        *oc = Value::Object(serde_json::Map::new());
    }
    let Some(oc_obj) = oc.as_object_mut() else {
        return false;
    };
    match oc_obj.entry("format") {
        serde_json::map::Entry::Occupied(_) => false,
        serde_json::map::Entry::Vacant(slot) => {
            slot.insert(format);
            true
        }
    }
}

/// Structured event name for the `output_config.format` key drop, so an
/// operator can filter the diagnostic without matching on message text.
pub(crate) const OUTPUT_FORMAT_KEY_DROP_EVENT: &str = "output_config_format_keys_dropped";

/// Which `output_config.format` keys a normalization omitted, accumulated
/// across the two paths that can carry them (the `response_format` converter
/// and the assembled-body scrub) so a request yields ONE diagnostic rather
/// than one per path.
///
/// A fixed pair of static field names, so no sampling: `BoundedLogSample`
/// exists to cap arbitrarily-large diagnostic collections and would be
/// cargo-culting here.
#[derive(Clone, Copy, Default)]
pub(crate) struct DroppedFormatKeys {
    name: bool,
    strict: bool,
}

impl DroppedFormatKeys {
    /// Whether either key was omitted.
    pub(crate) const fn any(self) -> bool {
        self.name || self.strict
    }

    /// Union of two paths' omissions.
    pub(crate) const fn merged(self, other: Self) -> Self {
        Self {
            name: self.name || other.name,
            strict: self.strict || other.strict,
        }
    }

    /// Emit the aggregated DEBUG line, if either key was omitted. Called exactly
    /// once per normalization, after every path that can carry the keys has
    /// run.
    ///
    /// The text states only what is certain: the keys are not representable
    /// in Anthropic's `output_config.format`, so they were omitted. It must
    /// NOT claim that output validation was weakened -- Anthropic's format
    /// object has no `strict` member to honor in the first place, so what the
    /// omission changes upstream is not something routectl can assert.
    pub(crate) fn emit(self, provider: &str) {
        if !self.any() {
            return;
        }
        // Never log the caller's `name` VALUE -- it is caller-controlled.
        tracing::debug!(
            provider = provider,
            event = OUTPUT_FORMAT_KEY_DROP_EVENT,
            dropped_name = self.name,
            dropped_strict = self.strict,
            "output_config.format keys omitted: Anthropic's structured-output \
             format object cannot represent them (it accepts `type` and \
             `schema`) and rejects a body carrying either. The caller's schema \
             ships unchanged."
        );
    }
}

/// The two deferred `output_config` diagnostics of ONE normalization, kept
/// together so the caller that emits them cannot emit one and forget the
/// other. See [`normalize_deferring_format_key_warn`].
pub(crate) struct DeferredOutputConfigDiagnostics {
    dropped_format_keys: DroppedFormatKeys,
    repair: super::output_schema::AdditionalPropertiesRepair,
}

impl DeferredOutputConfigDiagnostics {
    /// Emit both aggregated diagnostics. Called exactly once per request, after
    /// every pass that can write `output_config` has run.
    pub(crate) fn warn(&self, provider: &str) {
        self.dropped_format_keys.emit(provider);
        self.repair.warn(provider);
    }
}

/// Remove `name` and `strict` from `output_config.format` on an ASSEMBLED
/// body (or Converse bag), whatever path put them there. Reports what it
/// removed; the caller aggregates and emits the single line.
///
/// Anthropic's `output_config.format` accepts only `type` and `schema`;
/// measured 2026-08-11 against the live wire, a body carrying either key is
/// rejected with HTTP 400 (`output_config.format.name: Extra inputs are not
/// permitted`, same for `.strict`) while the bare `{type, schema}` shape is
/// accepted. `{name, schema, strict}` is the conventional OpenAI-shape
/// structured-output request, so this is the common path, not an edge case.
///
/// Reading the assembled object is load-bearing rather than belt-and-braces:
/// `output_config` is deliberately not a routectl-managed key (see
/// `managed_keys::is_managed_key`), so `merge_provider_extras` forwards a
/// caller's whole `output_config` verbatim and
/// `set_output_config_format`'s `or_insert` leaves it untouched -- a
/// caller-supplied `output_config.format` never passes through
/// `response_format_to_anthropic_format` at all. Same posture as
/// `beta_withhold::body_implied_betas` and
/// `reconcile_output_config_effort`, and for the same reason.
///
/// Applies uniformly to all three Claude seams (Anthropic egress,
/// Bedrock-Converse bag, Bedrock-Invoke via the shared normalizer). Bedrock
/// acceptance of the two keys was MEASURED (2026-08-12, us-west-2,
/// claude-haiku-4-5, both lanes direct to AWS): Bedrock rejects both with the
/// identical "Extra inputs are not permitted" string a valid json_schema
/// format is otherwise accepted (200) -- because AWS forwards the field
/// verbatim to the same Anthropic validator. So the uniform drop is correct
/// and the seams do not diverge; if that ever changes, re-splitting is a
/// change to this one function and its three call sites.
///
/// Baked seed verdict: the field-repair table has no row for either format
/// key, so a refusal naming one resolves to nothing and is never repaired or
/// learned. Uncounted: only the `response_format` conversion is a
/// representability loss, and it is counted where it runs.
/// SEED-VERDICT: acceptance-seed -- the field-repair table has no row for the
/// output format keys, so a refusal naming one is never repaired or learned.
pub(crate) fn drop_unrepresentable_output_format_keys(
    obj: &mut serde_json::Map<String, Value>,
) -> DroppedFormatKeys {
    let Some(format) = obj
        .get_mut("output_config")
        .and_then(Value::as_object_mut)
        .and_then(|oc| oc.get_mut("format"))
        .and_then(Value::as_object_mut)
    else {
        return DroppedFormatKeys::default();
    };
    DroppedFormatKeys {
        name: format.remove("name").is_some(),
        strict: format.remove("strict").is_some(),
    }
}

// ---------------------------------------------------------------------------
// cache_control validation
// ---------------------------------------------------------------------------

/// Walk all positions of the ASSEMBLED `AnthropicRequest` and validate the
/// collected breakpoint sequence (1h-after-5m ordering, 5+ count) before it
/// ships upstream.
///
/// This deliberately validates the POST-assembly wire body, NOT the canonical
/// `ChatRequest`. Assembly is lossy -- `tool_choice="none"` suppresses tools,
/// the billing-attribution strip drops a block, a legacy `Role::System` lift
/// flattens its cache_control away (that lift runs only when NO canonical
/// `req.system` is present; with one present the system turns ride the wire in
/// place and keep their per-block markers), and consecutive `Role::Tool` turns
/// collapse into one message of unmarked `ToolResult` blocks -- so this walk
/// counts what ACTUALLY ships. It is load-bearing and is NOT replaceable with
/// `validate_source(req)` on the
/// canonical request: that would change the cap/ordering outcome for every
/// suppressed / stripped / lifted / collapsed request. The canonical
/// pre-assembly walk lives in routectl-core cache_control.rs
/// (`CacheBreakpointSource for ChatRequest`), whose doc comment points back
/// here for this list rather than restating it.
fn validate_breakpoints(ar: &AnthropicRequest) -> Result<()> {
    cache_control::validate_source(ar)
}

impl cache_control::CacheBreakpointSource for AnthropicRequest {
    fn cache_breakpoints(&self) -> Vec<cache_control::OwnedBreakpoint> {
        use cache_control::OwnedBreakpoint;
        let mut bps: Vec<OwnedBreakpoint> = Vec::new();

        // Tools come first in the cache prefix. `Custom` carries a typed
        // marker; `Builtin` carries it inside raw JSON, parsed on demand.
        if let Some(tools) = &self.tools {
            for t in tools {
                if let Some(cc) = anthropic_tool_cache_control(t) {
                    // borrowed ref -> clone to own (asymmetry: the
                    // builtin helper below already returns owned).
                    bps.push(OwnedBreakpoint::new(BreakpointPosition::Tools, cc.clone()));
                } else if let Some(cc) = builtin_tool_cache_control(t) {
                    bps.push(OwnedBreakpoint::new(BreakpointPosition::Tools, cc));
                }
            }
        }

        // Then system blocks.
        if let Some(AnthropicSystem::Blocks(blocks)) = &self.system {
            for b in blocks {
                if let Some(cc) = b.cache_control.as_ref() {
                    bps.push(OwnedBreakpoint::new(BreakpointPosition::System, cc.clone()));
                }
            }
        }

        // Then messages.
        for m in &*self.messages {
            if let AnthropicContent::Blocks(blocks) = &m.content {
                for b in blocks {
                    if let Some(cc) = content_block_cache_control(b) {
                        bps.push(OwnedBreakpoint::new(
                            BreakpointPosition::Messages,
                            cc.clone(),
                        ));
                    }
                }
            }
        }

        // Top-level auto-cache marker.
        if let Some(cc) = self.cache_control.as_ref() {
            bps.push(OwnedBreakpoint::new(
                BreakpointPosition::TopLevel,
                cc.clone(),
            ));
        }

        bps
    }
}

/// Pull an owned `cache_control` out of an `AnthropicTool::Builtin`'s
/// raw JSON. Returns `None` for the typed `Custom` variant (handled by
/// `anthropic_tool_cache_control`) and for any builtin without a
/// parseable marker.
fn builtin_tool_cache_control(t: &AnthropicTool) -> Option<routectl_core::CacheControl> {
    match t {
        AnthropicTool::Builtin(v) => v
            .as_object()
            .and_then(|o| o.get("cache_control"))
            .and_then(|cc| serde_json::from_value::<routectl_core::CacheControl>(cc.clone()).ok()),
        _ => None,
    }
}

const fn content_block_cache_control(b: &ContentBlock) -> Option<&routectl_core::CacheControl> {
    match b {
        ContentBlock::Text { cache_control, .. }
        | ContentBlock::Image { cache_control, .. }
        | ContentBlock::Document { cache_control, .. }
        | ContentBlock::Thinking { cache_control, .. }
        | ContentBlock::RedactedThinking { cache_control, .. }
        | ContentBlock::ToolUse { cache_control, .. }
        | ContentBlock::ToolResult { cache_control, .. }
        | ContentBlock::Other { cache_control, .. } => cache_control.as_ref(),
    }
}

const fn anthropic_tool_cache_control(t: &AnthropicTool) -> Option<&routectl_core::CacheControl> {
    match t {
        AnthropicTool::Custom { cache_control, .. } => cache_control.as_ref(),
        AnthropicTool::Builtin(_) => None,
    }
}

// ---------------------------------------------------------------------------
// Top-level normalize
// ---------------------------------------------------------------------------

/// `terminal_anthropic_host` states whether this body egresses to the
/// GENUINE Anthropic host. It is the resolved value of
/// `routectl_core::identity::anthropic::is_anthropic_api_host` on the
/// egress base_url -- resolved once by the caller that owns the base_url,
/// never re-derived here or below. It gates exactly one wire difference:
/// a `redacted_thinking` block carrying a routectl reasoning envelope is
/// omitted on the terminal host and ships byte-for-byte everywhere else. Callers with no Anthropic host in play
/// (the Bedrock Invoke lane) pass `false`.
/// Assemble the body and RETURN the deferred `output_config` diagnostics
/// instead of emitting them, for a caller that owns its own lane and emits
/// them once after its own seam edits (Bedrock Invoke). Emitting here as well
/// would double-warn for a single request.
///
/// `forward_system_turns` states whether this lane targets the Anthropic
/// Messages API, which accepts a mid-conversation `role: "system"` turn in
/// `messages[]`. When true, the leading run of `Role::System` turns is
/// lifted only when no canonical `req.system` ships, and every other turn
/// rides the wire (see `resolve_system_turn_policy`). When false the turns
/// are lift-consumed, so a lane whose target API has no such role never
/// ships one: every `Role::System` turn is lifted, after the canonical
/// system when one is present.
/// Stated at each call site, not defaulted.
///
/// `cloak_relocates_system` states whether the identity cloak will relocate
/// the client system of this body after assembly, removing every
/// `role: "system"` message; the caller that runs the cloak decides it.
///
/// `fingerprint` is the caller-owned per-request tally for the client
/// fingerprint this function withholds. It is recorded into, never flushed
/// here: the flush belongs to whoever owns the request's lifetime AND knows
/// which telemetry lane the request is on, and this function serves two
/// (anthropic-api through [`normalize_for_lane`], bedrock-invoke through its own
/// seam). `hosted` is the same shape of caller-owned tally for the
/// Responses hosted tools withheld from the translated `tools` list, and
/// `response_format` for a structured-output directive dropped for an
/// unrecognized type tag or converted without its `name` / `strict`, and
/// `foreign` for client extras withheld because
/// another ingress dialect sent them.
///
/// The caller reports the controls its finished body lacks
/// ([`crate::withheld_capability::report_withheld`]): a seam may still remove
/// one.
///
/// Also returns the index in `req.messages` each wire message started from,
/// for a seam that edits the assembled `messages` and declares the edit where
/// the client's body holds it.
///
/// Every other caller wants [`normalize_for_lane`], which emits before returning.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub(crate) fn normalize_deferring_format_key_warn(
    id: &str,
    req: &ChatRequest,
    context_management: bool,
    thinking_cache: Option<
        &std::sync::RwLock<crate::anthropic_api::context_management::ThinkingCache>,
    >,
    terminal_anthropic_host: bool,
    forward_system_turns: bool,
    cloak_relocates_system: bool,
    fingerprint: &mut ClientFingerprintStripTally,
    hosted: &mut HostedToolWithholdTally,
    response_format: &mut ResponseFormatTally,
    foreign: &mut ForeignDialectExtraTally,
    system_parts: &mut SystemPartDropTally,
    marker_members: MarkerMembers<'_>,
    tool_media: &mut ToolResultMediaTally,
) -> Result<(Value, DeferredOutputConfigDiagnostics, WireOrigins)> {
    let req = &*crate::history_refusal::refusals_as_text(req);
    // The canonical sampling knobs have no Anthropic Messages home and are
    // gated out of the provider_extras merge as canonical keys; log once at
    // DEBUG (an expected transform). Bedrock-Invoke delegates body construction here,
    // so this single call also covers that lane (with its own provider id).
    crate::sampling_drop_guard::log_dropped_sampling_fields(id, req, &[]);
    // Mantle and Bedrock Invoke share this assembly and send the same wire
    // dialect, so the direct kind decides for all three.
    account_carried_members(req, foreign);
    crate::tool_result_blocks::refuse_images_by_file_id(id, &req.messages)?;

    // Prefer canonical req.system; fall back to lifting Role::System
    // messages for direct callers that bypass an ingress.
    //
    // Strip the Claude Code billing/attribution block unconditionally.
    // An anthropic-api provider can be pointed at a third-party host
    // (api-key OR oauth, non-Anthropic base_url); the OAuth-gated cloak
    // would not fire there, so the client fingerprint would otherwise
    // leak. Stripping here -- on the always-run normalize path -- closes
    // that for every anthropic-api egress.
    let mut billing_dropped = false;
    let filtered_system = req
        .system
        .as_ref()
        // A blank canonical system (`"system": ""`, whitespace-only, or
        // blocks whose every text is blank) is treated as "no canonical
        // system supplied" -- the same reading as None -- so it falls
        // through to the Role::System lift below rather than suppressing
        // it. It carries no instruction, so it must never reach the wire as
        // `system: ""`, and it must not silently discard a system prompt a
        // direct caller put in the messages array.
        .filter(|s| !s.is_blank())
        .and_then(|s| crate::system_filter::strip_billing_attribution(s, &mut billing_dropped));
    if billing_dropped {
        tracing::debug!(
            provider = id,
            "anthropic-api egress: Claude Code billing/attribution system block dropped",
        );
        // Withheld by routectl, not by the wire: real Anthropic would accept
        // the block, and routectl declines to forward the client fingerprint
        // it carries. Recorded into the request's tally rather than counted
        // here, because the legacy-lift branch below withholds the SAME class
        // from the same request and one request is one action.
        // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=the_canonical_system_billing_strip_counts_one_policy_action
        fingerprint.record();
        if let Some(system) = req.system.as_ref() {
            super::wire_edits::declare_canonical_billing_strip(
                super::wire_edits::tap_of(req),
                system,
            );
        }
    }

    // The wire system field and the messages array are two halves of one
    // decision, so the policy is resolved ONCE here from the same filtered
    // canonical system the system-field branch below consumes. Resolved
    // BEFORE the replay-invariant walk because that walk's whole-turn drop
    // is positional: it must only refuse a drop after a system turn that
    // actually reaches the wire.
    let system_turns = resolve_system_turn_policy(
        req,
        forward_system_turns,
        cloak_relocates_system,
        filtered_system.as_ref(),
    );

    // A `Role::Tool` turn with no tool_call_id is rejected upfront
    // (always, independent of history_reasoning): the egress builds its
    // tool_result block from that id. A client-authored tool_result part
    // is relayed with its id as sent.
    //
    // Thinking blocks must carry a `signature` for multi-turn replay on
    // real Anthropic. Cross-provider fallback (e.g. deepseek ->
    // Anthropic) and SDKs that don't round-trip the signature field can
    // produce unsigned blocks, so by default routectl STRIPS them and
    // forwards a body Anthropic accepts rather than 400ing the request.
    //
    // The strip is gated on `history_reasoning`: `Preserve` keeps
    // unsigned thinking on the wire because deepseek v4's `/anthropic`
    // endpoint emits unsigned thinking AND 400s the next turn unless it
    // is echoed back verbatim. `Auto` (the unset/None default) and
    // `Strip` both strip -- real-Anthropic-safe. The dispatch layer
    // resolves the per-model policy onto `routectl_internal`; library
    // callers that never set it get `Auto` = strip.
    let tap = super::wire_edits::tap_of(req);
    let hr = req
        .routectl_internal
        .history_reasoning
        .unwrap_or(CoreHistoryReasoning::Auto);
    let mut envelopes = crate::anthropic_api::envelope_policy::ForeignEnvelopeTally::new(
        id,
        terminal_anthropic_host,
    );
    let replay = normalize_replay_invariants_tracked(id, req, hr, system_turns, &mut envelopes)?;
    let messages = replay.messages;

    let max_tokens = resolve_max_tokens(req);
    if req.max_tokens.is_none() {
        super::wire_edits::declare(
            tap,
            routectl_core::wire_check::EditSite::RequiredFieldDefault,
            "/max_tokens",
            routectl_core::wire_check::EditKind::Add,
        );
    }
    let carriers = Carriers::for_request(req);
    // The walk runs before the `system` field is built: a turn it can place
    // neither in place nor in the adjacent user message is lifted there,
    // after the leading run.
    let source_indices = replay.source_indices.as_deref();
    let walked_policy = system_turns.through(source_indices);
    let translated = translate_messages(
        replay.skips,
        &messages,
        source_indices,
        walked_policy,
        fingerprint,
        tap,
        carriers,
    )?;
    tool_media.dropped |= translated.tool_result_media_dropped;
    let mut anthropic_messages = translated.messages;
    let wire_origins = translated.origins.through(source_indices);
    super::wire_edits::declare_tool_id_sanitize(
        tap,
        &req.messages,
        system_turns,
        &translated.lifted_later,
    );

    let lifted = LiftedTurns::of(req, system_turns, &translated.lifted_later);
    let system = build_wire_system(
        id,
        filtered_system.as_ref(),
        &lifted,
        carriers,
        fingerprint,
        system_parts,
        tap,
    );

    // When context_management emulation is active, re-inject cached
    // thinking blocks before ToolUse blocks per the clear_thinking_20251015
    // edit spec. Collect any cache-miss ids for soft-fail below.
    let clear_thinking_misses: Vec<String> = if context_management {
        if let Some(tc) = thinking_cache {
            let apply_result = crate::anthropic_api::context_management::apply_clear_thinking_edit(
                &mut anthropic_messages,
                req.provider_extras.as_ref(),
                tc,
                id,
                &mut envelopes,
            );
            apply_result.missed_tool_ids
        } else {
            vec![]
        }
    } else {
        vec![]
    };
    // Both channels that can construct a `redacted_thinking` block have
    // run, so the tally is complete: one line per request, never one per
    // channel.
    envelopes.flush();

    let (thinking, strip) = shipped_thinking(req, !clear_thinking_misses.is_empty());
    report_thinking_strip(id, req, strip, &clear_thinking_misses);
    let output_config = build_output_config(req, thinking.as_ref());

    // tool_choice="none" forbids tool use; Anthropic has no native
    // equivalent for the bare-string OpenAI form, so strip BOTH the
    // field and the tools list. The Anthropic-shape `{"type":"none"}`
    // object form passes through above and Anthropic suppresses tool
    // use server-side, so it doesn't need the extra strip.
    let suppress_tools = super::tools::choice_suppresses_tools(req.tool_choice.as_ref());
    let choice = req.tool_choice.as_ref();
    let freeform = FreeformLoss {
        tool_choice: withholds_freeform_choice(req),
        ..FreeformLoss::of(req, !choice_forbids_calls(choice), |td| {
            carries_tool(req, td)
        })
    };
    hosted.note_freeform(freeform.reported(req));
    let has_tools = req.tools.as_ref().is_some_and(|t| !t.is_empty());
    let tools = if suppress_tools {
        None
    } else {
        // A list the hosted-tool withholds emptied ships as `[]`, so each
        // removal stays a declared `/tools/<i>` edit.
        req.tools
            .as_ref()
            .map(|_| translate_tools(req, hosted, tap, carriers))
    };

    let thinking_type = thinking
        .as_ref()
        .and_then(super::types::WireThinking::thinking_type);
    let (temperature, top_p) =
        clamp_sampling_for_thinking(thinking_type, req.temperature, req.top_p);
    super::wire_edits::declare_sampling_clamp(tap, req, temperature, top_p);

    // Fold the OpenAI-dialect `parallel_tool_calls` toggle (riding
    // provider_extras) into Anthropic's native `disable_parallel_tool_use`
    // on the translated tool_choice. `has_wire_tools` reflects the tools
    // that actually ship (post `tool_choice="none"` suppression), so a
    // suppressed request never synthesizes an `auto` carrier. The raw
    // `parallel_tool_calls` key is stripped from the wire in the
    // Anthropic managed-key path (`managed_keys::is_managed_key`).
    let parallel = parallel_tool_calls_extra(req.provider_extras.as_ref());
    declare_parallel_tool_calls_consumed(tap, parallel);
    let has_wire_tools = tools.as_ref().is_some_and(|t| !t.is_empty());
    let tool_choice = apply_parallel_tool_use(
        id,
        translate_tool_choice_withholding_tools(
            req,
            freeform.tool_choice,
            has_tools,
            has_wire_tools,
            hosted,
            tap,
        ),
        parallel,
        has_wire_tools,
    );
    // A choice left over once the withholds emptied the list has no tool to
    // select, so it is withheld with them.
    let tool_choice = if declares_tools(req) && !suppress_tools && !has_wire_tools {
        if tool_choice.is_some() {
            super::wire_edits::declare(
                tap,
                EditSite::HostedToolWithhold,
                "/tool_choice",
                EditKind::Remove,
            );
        }
        None
    } else {
        tool_choice
    };
    hosted.warn(id);

    let ar = AnthropicRequest {
        model: req.model.clone(),
        messages: anthropic_messages,
        max_tokens,
        system,
        thinking,
        output_config,
        temperature,
        top_p,
        stop_sequences: req.stop.clone(),
        stream: None, // caller sets this
        tools,
        tool_choice,
        cache_control: req.cache_control.clone(),
        anthropic_beta: req.anthropic_beta.clone(),
    };

    validate_breakpoints(&ar)?;

    let mut body = serde_json::to_value(&ar)
        .map_err(|e| Error::Internal(format!("provider `{id}`: serialize request body: {e}")))?;
    let member_strip = match carriers {
        Carriers::Withhold => MemberStrip::All,
        Carriers::Emit if marker_members.beta_gated.is_empty() => MemberStrip::None,
        Carriers::Emit => MemberStrip::Named(marker_members.beta_gated),
    };
    crate::cache_marker_members::strip_and_record(
        req,
        &mut body,
        member_strip,
        marker_members.tally,
    );

    let client_extras = client_extras_for(req, Dialect::AnthropicApi, MESSAGES_INGRESS, &[]);
    foreign.record(&client_extras.foreign_keys);
    crate::managed_keys::declare_foreign_keys(tap, &client_extras.foreign_keys);
    merge_provider_extras(id, &mut body, client_extras.forwardable.as_deref());

    // Honor the canonical structured-output directive: map req.response_format
    // (OpenAI-shape) onto Anthropic's output_config.format. Runs after the
    // provider_extras merge so an Anthropic-ingress round-trip that already
    // carried output_config.format keeps its value (caller wins).
    let mut dropped_format_keys = DroppedFormatKeys::default();
    if let Some(rf) = req.response_format.as_ref() {
        match response_format_to_anthropic_format(rf) {
            AnthropicFormat::Mapped(format, dropped) => {
                // A conversion that loses to the caller's own format loses
                // nothing: its keys never reach the wire either way.
                if let Some(obj) = body.as_object_mut()
                    && set_output_config_format(obj, format)
                {
                    dropped_format_keys = dropped;
                    if dropped.any() {
                        response_format.record_format_keys_lost();
                    }
                }
            }
            AnthropicFormat::UnrecognizedType => response_format.record_unrecognized(),
            AnthropicFormat::PlainText | AnthropicFormat::Malformed => {}
        }
    }

    // Scrub the two keys Anthropic's output_config.format cannot represent,
    // on the assembled body: the converter above no longer emits them, but a
    // caller-supplied output_config rides through provider_extras verbatim and
    // wins over the converter, so this is the only pass that sees that path.
    // The record is RETURNED, not emitted: the emitting wrapper (or the
    // Bedrock-Invoke seam) owns the one line per request.
    if let Some(obj) = body.as_object_mut() {
        dropped_format_keys =
            dropped_format_keys.merged(drop_unrepresentable_output_format_keys(obj));
    }

    // Repair the ONE field Anthropic requires on every object in
    // output_config.format.schema: `additionalProperties: false`. Runs on the
    // assembled body AFTER the provider-extras merge and the converter, for
    // the same reason the key scrub above does -- a caller-supplied
    // output_config.format wins via `entry().or_insert()`, so a converter-side
    // repair would be a no-op for exactly the callers that omit the key.
    //
    // The record is RETURNED, not emitted, for the same reason as the key
    // scrub above: the emitting wrapper (or the Bedrock-Invoke seam) owns the
    // one WARN per request.
    let repair = match body.as_object_mut() {
        Some(obj) => super::output_schema::inject_additional_properties_false(id, obj)?,
        None => super::output_schema::AdditionalPropertiesRepair::default(),
    };
    super::wire_edits::declare_schema_injections(super::wire_edits::tap_of(req), &repair);

    // When context_management emulation is active we have already applied
    // the edits above. Strip the `context_management` body key so it is
    // never forwarded to the upstream (non-Anthropic providers reject it).
    if context_management && let Some(obj) = body.as_object_mut() {
        obj.remove("context_management");
        declare_context_management_emulation(req);
    }

    // Runs after the provider_extras merge, which lays the client's
    // `output_config` over the composed one.
    reconcile_output_config_effort(req, &mut body);
    super::wire_edits::declare_effort_edits(tap, req, &body);
    Ok((
        body,
        DeferredOutputConfigDiagnostics {
            dropped_format_keys,
            repair,
        },
        wire_origins,
    ))
}

/// Declare the client's `context_management` removed, when the emulation
/// implements every edit it asks for. An edit type the emulation does not
/// implement is removed with the key but left undeclared, so the wire check
/// still reports it.
fn declare_context_management_emulation(req: &ChatRequest) {
    let fully_emulated = req
        .provider_extras
        .as_ref()
        .and_then(|extras| extras.get("context_management"))
        .is_some_and(crate::anthropic_api::context_management::is_fully_emulated);
    if fully_emulated {
        super::wire_edits::declare(
            super::wire_edits::tap_of(req),
            routectl_core::wire_check::EditSite::ContextManagementEmulation,
            "/context_management",
            routectl_core::wire_check::EditKind::Remove,
        );
    }
}

/// Declare and log the pass that removed composed `thinking`. A
/// context-management cache miss (cold-start or TTL eviction) leaves no
/// thinking blocks in history for a request that demands thinking, a shape
/// non-Anthropic upstreams 400 on; the turn then runs without thinking, so
/// the withhold is also counted once per request. Takes the request so a
/// background probe records nothing.
/// TRANSLATION-DROP: lane=anthropic class=context_management_thinking_withheld test=a_context_management_cache_miss_counts_once_and_declares_the_thinking_removed
fn report_thinking_strip(
    id: &str,
    req: &ChatRequest,
    strip: Option<ThinkingStrip>,
    missed_tool_ids: &[String],
) {
    let tap = super::wire_edits::tap_of(req);
    match strip {
        Some(ThinkingStrip::ForcedToolUse(tool_choice_type)) => {
            super::wire_edits::declare(
                tap,
                routectl_core::wire_check::EditSite::ThinkingStripForcedToolUse,
                "/thinking",
                routectl_core::wire_check::EditKind::Remove,
            );
            tracing::debug!(
                provider = id,
                tool_choice_type,
                "stripped active thinking from outgoing body: tool_choice forces tool use; \
                 Anthropic forbids the combo"
            );
        }
        Some(ThinkingStrip::ContextCacheMiss) => {
            super::wire_edits::declare(
                tap,
                routectl_core::wire_check::EditSite::ContextManagementEmulation,
                "/thinking",
                routectl_core::wire_check::EditKind::Remove,
            );
            if super::is_client_traffic(req) {
                crate::translation_drop_metrics::record_translation_drop(
                    super::LANE,
                    "context_management_thinking_withheld",
                );
            }
            tracing::debug!(
                provider = id,
                missed_tool_ids = ?missed_tool_ids,
                "context_management: cache miss for tool_use ids; \
                 stripped `thinking` from body to avoid upstream 400 \
                 (cold-start or TTL eviction)"
            );
        }
        None => {}
    }
}

/// [`normalize_for_lane`] with the cache-marker members the request withholds
/// a beta for under the operator floor alone, for a test that assembles
/// without a provider.
#[cfg(test)]
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub(crate) fn normalize(
    id: &str,
    req: &ChatRequest,
    context_management: bool,
    thinking_cache: Option<
        &std::sync::RwLock<crate::anthropic_api::context_management::ThinkingCache>,
    >,
    terminal_anthropic_host: bool,
    forward_system_turns: bool,
    mantle_lane: bool,
) -> Result<Value> {
    let beta_gated = crate::beta_withhold::withheld_marker_members(
        &req.routectl_internal.withheld_betas,
        &req.routectl_internal.operator_betas,
    );
    normalize_for_lane(
        id,
        req,
        context_management,
        thinking_cache,
        terminal_anthropic_host,
        forward_system_turns,
        false,
        mantle_lane,
        &beta_gated,
    )
    .map(|(body, _)| body)
}

/// Assemble the Anthropic Messages body and emit the deferred
/// `output_config` diagnostics.
///
/// The emitting wrapper over [`normalize_deferring_format_key_warn`]: it owns
/// the ONE `output_config` warning per diagnostic for the request. Callers
/// that keep writing to `output_config` after assembly must use the deferring
/// variant and emit once themselves, or the request warns twice.
///
/// It also owns this lane's TELEMETRY lifetime: the denominator bump on the
/// way in and the per-request policy-action flush on the way out. The
/// deferring variant is deliberately NOT the owner, because Bedrock-Invoke
/// calls it directly and that request belongs to a different lane -- counting
/// there would credit anthropic-api with Bedrock's volume.
///
/// `beta_gated` names the cache-marker members whose gating beta this lane
/// withholds from the request; the caller owns the lane's beta floor, so it
/// decides them (see [`crate::beta_withhold::withheld_marker_members`]).
/// `cloak_relocates_system` is as on [`normalize_deferring_format_key_warn`].
///
/// Also returns the index in `req.messages` each wire message started from,
/// for the cloak, which edits the assembled `messages` and declares each edit
/// where the client's body holds it.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub(crate) fn normalize_for_lane(
    id: &str,
    req: &ChatRequest,
    context_management: bool,
    thinking_cache: Option<
        &std::sync::RwLock<crate::anthropic_api::context_management::ThinkingCache>,
    >,
    terminal_anthropic_host: bool,
    forward_system_turns: bool,
    cloak_relocates_system: bool,
    mantle_lane: bool,
    beta_gated: &[&'static str],
) -> Result<(Value, WireOrigins)> {
    let _observation = crate::translation_drop_metrics::ObservationScope::enter(req);
    // The one point every anthropic-api egress request passes exactly once,
    // on both the Ok and the Err arm: `complete`, `stream` and `count_tokens`
    // all reach the wire body through here and nowhere else, and it precedes
    // the first fallible step. This is the DENOMINATOR for this lane's
    // translation counters -- a raw action count with no request-volume
    // figure behind it cannot tell a lane that withholds on every request
    // from one that withheld once all week. Exactly one call site per lane; a
    // second anywhere would understate the rate for the whole lane.
    //
    // A BACKGROUND PROBE is excluded, for the same reason it is excluded from
    // the classification numerators: every rate on this lane must divide one
    // population, and that population is CLIENT traffic. Counting probes in the
    // denominator while excluding them from the numerators would drag every
    // rate down by an amount set by probe scheduling; counting them in both
    // would report routectl's own traffic as if a client had sent it. So the
    // request leaves this lane's statistics entirely -- it still translates and
    // still ships, since the probe's whole purpose is to reproduce the wire
    // shape under test.
    if super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_lane_seen(super::LANE);
    }
    crate::tool_calls::refuse_past_freeform_calls(id, &req.messages)?;
    count_plaintext_reasoning(id, req);
    count_own_search_blocks(id, req);
    let egress = if mantle_lane {
        EgressKind::AnthropicApiMantle
    } else {
        EgressKind::AnthropicApi
    };
    let listed = convert_list(egress, &req.model, req);
    if let Some(listed) = &listed {
        count_allowed_list(id, listed);
    }
    let req = listed.as_ref().map_or(req, |listed| &listed.request);
    let converted = if mantle_lane {
        None
    } else {
        crate::hosted_search::convert_for_claude(req).map(|(mut converted, lost_setting)| {
            crate::managed_keys::take_search_option(req, &mut converted);
            (converted, lost_setting)
        })
    };
    let req = match &converted {
        Some((converted, lost_setting)) => {
            if *lost_setting {
                count_search_setting(id, converted);
            }
            converted
        }
        None => req,
    };
    let mut fingerprint = ClientFingerprintStripTally::default();
    let mut hosted = HostedToolWithholdTally::default();
    let mut response_format = ResponseFormatTally::default();
    let mut foreign = ForeignDialectExtraTally::default();
    let mut system_parts = SystemPartDropTally::default();
    let mut marker_members = CacheMarkerMemberTally::default();
    let mut tool_media = ToolResultMediaTally::default();
    let assembled = normalize_deferring_format_key_warn(
        id,
        req,
        context_management,
        thinking_cache,
        terminal_anthropic_host,
        forward_system_turns,
        cloak_relocates_system,
        &mut fingerprint,
        &mut hosted,
        &mut response_format,
        &mut foreign,
        &mut system_parts,
        MarkerMembers {
            beta_gated,
            tally: &mut marker_members,
        },
        &mut tool_media,
    );
    // Flushed on BOTH arms and outside every fallible step of the assembly: a
    // request whose entire system IS the fingerprint block assembles to no
    // system at all, and one that withheld a fingerprint and only then failed
    // its replay-invariant walk was still counted by this lane's denominator.
    // Either shape missing from the numerator reads the action rate low for
    // precisely the requests that withhold the most.
    flush_fingerprint_tally(&fingerprint, req);
    flush_hosted_mcp_withheld(&hosted, req);
    flush_hosted_web_search_withheld(&hosted, req);
    flush_freeform_withheld(&hosted, req);
    flush_builtin_withheld(&hosted, req);
    flush_response_format_tally(&response_format, req);
    flush_foreign_dialect_tally(&foreign, id, req);
    flush_system_part_tally(&system_parts, id, req);
    flush_marker_member_tally(&marker_members, id, req);
    flush_tool_result_media_tally(&tool_media, id, req);
    let (mut body, deferred, origins) = assembled?;
    count_reasoning_remainder(id, req, &body);
    if mantle_lane {
        withhold_mantle_credential_fields(id, &mut body, req);
        #[cfg(feature = "bedrock")]
        withhold_mantle_client_metadata(&mut body, req);
        #[cfg(feature = "bedrock")]
        refuse_unforwardable_mantle_media(id, &body)?;
    }
    deferred.warn(id);
    crate::withheld_capability::report_withheld(
        req,
        crate::withheld_capability::ShippedControls::anthropic_shape(&body),
    );
    Ok((body, origins))
}

/// Declare the client's list of allowed tools rewritten or removed, and count
/// it once when the choice sent in its place says less.
/// TRANSLATION-DROP: lane=anthropic class=tool_choice_shape_unrepresentable test=a_list_that_demands_nothing_or_allows_nothing_that_is_sent_is_counted_once
fn count_allowed_list(provider_id: &str, listed: &ListConversion) {
    let req = &listed.request;
    let is_lossy = listed.account(EditSite::DialectFieldStrip);
    if is_lossy && super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "tool_choice_shape_unrepresentable",
        );
        tracing::debug!(
            provider = %provider_id,
            "anthropic-api egress: dropping a list of allowed tools; this format has none",
        );
    }
}

/// Replace the `metadata` of a Bedrock Mantle body with the operator's own
/// `payload_extras` value, by the same rule as the Bedrock Invoke and
/// Converse seams: the client's block (Claude Code's `user_id`,
/// `account_uuid`) never reaches AWS.
#[cfg(feature = "bedrock")]
fn withhold_mantle_client_metadata(body: &mut Value, req: &ChatRequest) {
    let key = crate::bedrock::CLIENT_FINGERPRINT_METADATA_KEY;
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    let operator = crate::operator_extras::operator_value(req, key);
    obj.remove(key);
    if crate::operator_extras::client_value_differs(req, key, operator.as_ref()) {
        crate::operator_extras::declare_client_value_strip(req, key, operator.as_ref());
    }
    if let Some(v) = operator {
        obj.insert(key.to_string(), v);
    }
}

/// Refuse a Bedrock Mantle body whose `system`, `messages` or custom tools
/// carry a media URL the upstream would fetch under the operator's AWS
/// identity, unless it is `https` or `data`. Walks the final body, so a
/// block copied verbatim and a nested `tool_result` are checked like a
/// translated one. The only skipped subtrees are a `tool_use` part's
/// `input` in `messages` and a custom tool's `input_schema` and
/// `input_examples`; a tool of any other `type` is a server tool definition
/// and is not walked.
#[cfg(feature = "bedrock")]
fn refuse_unforwardable_mantle_media(id: &str, body: &Value) -> Result<()> {
    use crate::mantle::MediaWalkRoot;

    for (member, walk_root) in [
        ("system", MediaWalkRoot::Content),
        ("messages", MediaWalkRoot::AnthropicMessages),
    ] {
        if let Some(value) = body.get(member) {
            crate::mantle::refuse_unforwardable_media_urls(id, walk_root, value, member)?;
        }
    }
    let tools = body.get("tools").and_then(Value::as_array);
    for (index, tool) in tools.into_iter().flatten().enumerate() {
        if let Some(members) = custom_tool_members_outside_schema(tool) {
            crate::mantle::refuse_unforwardable_media_urls(
                id,
                MediaWalkRoot::Content,
                &members,
                &format!("tools[{index}]"),
            )?;
        }
    }
    Ok(())
}

/// Members of a custom tool that hold a schema or sample tool arguments
/// rather than content the upstream fetches.
#[cfg(feature = "bedrock")]
const CUSTOM_TOOL_UNWALKED_MEMBERS: [&str; 2] = ["input_schema", "input_examples"];

/// A wire custom tool (no `type`, or `type: "custom"`) without its
/// [`CUSTOM_TOOL_UNWALKED_MEMBERS`]. `None` for any other tool.
#[cfg(feature = "bedrock")]
fn custom_tool_members_outside_schema(tool: &Value) -> Option<Value> {
    let members = tool.as_object()?;
    match members.get("type") {
        None => {}
        Some(kind) if kind.as_str() == Some("custom") => {}
        Some(_) => return None,
    }
    let walked = members
        .iter()
        .filter(|(key, _)| !CUSTOM_TOOL_UNWALKED_MEMBERS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Some(Value::Object(walked))
}

/// Remove `mcp_servers` from a Bedrock Mantle body, client and operator
/// values alike: its entries can carry a connector credential issued for a
/// remote MCP server, never for this upstream. Runs as the LAST mutation of
/// [`normalize_for_lane`], after every provider-extras merge, so no assembly writer can
/// reintroduce the key; `count_tokens` builds its body from this one. Logs
/// the key name only: a value may hold a credential.
/// TRANSLATION-DROP: policy-action class=credential_bearing_field_withheld test=mantle_mcp_servers_is_absent_from_the_body_and_counted_once
fn withhold_mantle_credential_fields(id: &str, body: &mut Value, req: &ChatRequest) {
    const FIELD: &str = "mcp_servers";
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if obj.remove(FIELD).is_none() {
        return;
    }
    super::wire_edits::declare(
        super::wire_edits::tap_of(req),
        routectl_core::wire_check::EditSite::ManagedExtrasStrip,
        "/mcp_servers",
        routectl_core::wire_check::EditKind::Remove,
    );
    tracing::debug!(
        provider = id,
        field = FIELD,
        "anthropic-api Mantle egress: credential-bearing body field dropped before egress",
    );
    if super::is_client_traffic(req) {
        crate::translation_drop_metrics::record_translation_policy_action(
            super::LANE,
            "credential_bearing_field_withheld",
        );
    }
}

#[cfg(test)]
#[path = "request_body_beta_tests.rs"]
mod body_beta_tests;

// A blank canonical req.system never reaches the wire as `system: ""`.
#[cfg(test)]
#[path = "request_empty_system_tests.rs"]
mod empty_system_tests;

// Tests for context_management emulation in normalize().
#[cfg(test)]
#[path = "request_context_management_normalize_tests.rs"]
mod context_management_normalize_tests;

#[cfg(test)]
#[path = "request_multi_turn_tool_use_tests.rs"]
mod multi_turn_tool_use_tests;

// The caller's effort on the Anthropic-shape egress ships as sent.
#[cfg(test)]
#[path = "request_anthropic_effort_clamp_tests.rs"]
mod anthropic_effort_clamp_tests;

// The inbound `thinking.display` carrier survives body assembly and the
// OAuth cloak.
#[cfg(test)]
#[path = "request_thinking_display_carrier_tests.rs"]
mod thinking_display_carrier_tests;

// The emitted `thinking` per ingress carrier state, on the anthropic-api,
// Bedrock Invoke and count_tokens bodies.
#[cfg(test)]
#[path = "request_thinking_carrier_tests.rs"]
pub(crate) mod thinking_carrier_tests;

// Canonical reasoning ships one thinking mapping on every Claude lane.
#[cfg(test)]
#[path = "request_thinking_mapping_tests.rs"]
mod thinking_mapping_tests;

// Client extras reach the Anthropic-shape bodies only from the Anthropic
// ingress or a library caller, across anthropic-api, Invoke and Converse.
#[cfg(all(test, feature = "bedrock"))]
#[path = "request_foreign_dialect_extras_tests.rs"]
mod foreign_dialect_extras_tests;

// The sampling clamp and the public thinking-type read key off the emitted
// thinking type.
// Carried unknown members on the same-dialect Anthropic-shaped bodies.
#[cfg(test)]
#[path = "request_carrier_emission_tests.rs"]
mod carrier_emission_tests;

#[cfg(test)]
#[path = "request_thinking_sampling_tests.rs"]
mod thinking_sampling_tests;

// effort_ratio parity: every token in VALID_EFFORT_TOKENS must have a
// non-default arm in effort_ratio, guarding against a new token silently
// falling through to the 0.50 default.
#[cfg(test)]
#[path = "request_effort_ratio_parity_tests.rs"]
mod effort_ratio_parity_tests;

// response_format honoring: the canonical OpenAI-shape structured-output
// directive maps onto Anthropic's output_config.format.
#[cfg(test)]
mod reasoning_leak_guard_tests {
    use super::normalize;
    use routectl_core::{ChatRequest, Message, MessageContent, Role};
    use serde_json::json;

    fn user_req() -> ChatRequest {
        ChatRequest {
            model: "claude-sonnet-4-5".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            max_tokens: Some(1024),
            ..Default::default()
        }
    }

    #[test]
    fn responses_reasoning_context_mode_dropped() {
        // A Responses-ingress request carrying reasoning context/mode routed
        // to the Anthropic egress does NOT emit them. The fidelity WARN for
        // the drop is emitted router-side, per dispatched target.
        let mut req = user_req();
        req.provider_extras = Some(json!({"reasoning": {"context": "all_turns", "mode": "pro"}}));

        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();

        assert!(body.get("reasoning").is_none());
        assert!(body.get("context").is_none());
        assert!(body.get("mode").is_none());
    }
}

#[cfg(test)]
mod sampling_leak_guard_tests {
    use super::normalize;
    use crate::sampling_drop_guard::test_support::{sampling_drops, sole_sampling_drop};
    use routectl_core::{ChatRequest, Message, MessageContent, Role};

    const CONTROL_PROVIDER: &str = "anthropic:sampling-control";

    fn user_req() -> ChatRequest {
        ChatRequest {
            model: "claude-sonnet-4-5".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            max_tokens: Some(1024),
            ..Default::default()
        }
    }

    #[test]
    fn sampling_fields_emit_one_debug_event_naming_dropped_fields() {
        let mut req = user_req();
        req.n = Some(3);
        req.seed = Some(42);
        req.logprobs = Some(true);
        req.top_logprobs = Some(5);
        req.logit_bias = Some(serde_json::json!({"1": -100}));
        req.presence_penalty = Some(0.5);
        req.frequency_penalty = Some(0.25);

        let mut body = None;
        let events = routectl_testkit::capture_events(|| {
            body =
                Some(normalize("anthropic:test", &req, false, None, false, true, false).unwrap());
        });
        let body = body.expect("normalize ran inside the capture");

        assert!(body.get("n").is_none());
        assert!(body.get("logprobs").is_none());
        // This egress honors none of the seven, so the event names all of
        // them -- unaffected by any other egress gaining a translation.
        let warn = sole_sampling_drop(&events, "anthropic:test");
        assert_eq!(
            warn.field("dropped_fields"),
            Some(
                r#"["n", "seed", "logprobs", "top_logprobs", "logit_bias", "presence_penalty", "frequency_penalty"]"#
            )
        );
        assert_eq!(warn.field("dropped_count"), Some("7"));
    }

    #[test]
    fn no_sampling_warn_when_no_sampling_field_set() {
        let req = user_req();
        let mut control = user_req();
        control.n = Some(3);

        let events = routectl_testkit::capture_events(|| {
            let _ = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
            let _ = normalize(CONTROL_PROVIDER, &control, false, None, false, true, false).unwrap();
        });

        // The control's dropped `n` proves the capture saw the callsite.
        sole_sampling_drop(&events, CONTROL_PROVIDER);
        assert!(
            sampling_drops(&events, "anthropic:test").is_empty(),
            "no sampling field must mean no sampling drop event; captured {events:?}"
        );
    }
}

#[cfg(test)]
mod response_format_tests {
    use super::normalize;
    use routectl_core::{ChatRequest, Message, MessageContent, Role};
    use routectl_testkit::CapturedEvent;
    use serde_json::json;

    const FORMAT_CONTROL_PROVIDER: &str = "anthropic:format-control";

    /// Captured dropped-format-key events attributed to `provider`, at any
    /// level, so an absence check also catches a downgraded emission.
    fn format_key_drops<'a>(events: &'a [CapturedEvent], provider: &str) -> Vec<&'a CapturedEvent> {
        events
            .iter()
            .filter(|e| e.field("event") == Some(super::OUTPUT_FORMAT_KEY_DROP_EVENT))
            .filter(|e| e.field("provider") == Some(provider))
            .collect()
    }

    /// The single DEBUG-level dropped-format-key event for `provider`.
    fn sole_format_key_drop<'a>(events: &'a [CapturedEvent], provider: &str) -> &'a CapturedEvent {
        let drops = format_key_drops(events, provider);
        assert_eq!(
            drops.len(),
            1,
            "expected exactly one dropped-format-key event for {provider}; captured {events:?}"
        );
        assert_eq!(drops[0].level, tracing::Level::DEBUG, "{:?}", drops[0]);
        drops[0]
    }

    /// The exact member set Anthropic's `output_config.format` accepts for a
    /// json_schema directive. Asserted as a SET rather than snapshotted: an
    /// absent-key assertion is what catches a re-added `name`/`strict`, while
    /// a snapshot merely records whatever shape ships.
    fn assert_json_schema_format_members(fmt: &serde_json::Value) {
        let obj = fmt.as_object().expect("format must be an object");
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["schema", "type"],
            "output_config.format must carry exactly {{type, schema}}; got: {fmt}"
        );
        assert!(
            obj.get("name").is_none(),
            "`name` is rejected by Anthropic and must be absent; got: {fmt}"
        );
        assert!(
            obj.get("strict").is_none(),
            "`strict` is rejected by Anthropic and must be absent; got: {fmt}"
        );
    }

    fn user_req(response_format: Option<serde_json::Value>) -> ChatRequest {
        ChatRequest {
            model: "claude-sonnet-4-5".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            max_tokens: Some(1024),
            response_format,
            ..Default::default()
        }
    }

    /// The conventional OpenAI-shape structured-output request: `name` and
    /// `strict` alongside the schema. Anthropic 400s on either key
    /// (`Extra inputs are not permitted`), so the emitted format carries the
    /// schema and nothing else.
    #[test]
    fn json_schema_response_format_maps_to_output_config_format() {
        let req = user_req(Some(json!({
            "type": "json_schema",
            "json_schema": {
                "name": "widget",
                "schema": {"type": "object", "required": ["x"]},
                "strict": true
            }
        })));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        let fmt = &body["output_config"]["format"];
        assert_eq!(fmt["type"], "json_schema", "got: {body}");
        assert_eq!(fmt["schema"]["required"][0], "x", "got: {body}");
        assert_json_schema_format_members(fmt);
    }

    /// The caller's schema is forwarded intact -- only the two unrepresentable
    /// sibling keys are omitted. Discarding a caller's JSON-schema keyword
    /// would be silent constraint loss and is deliberately NOT done.
    ///
    /// `additionalProperties: false` IS added, on the root and on every nested
    /// object: Anthropic rejects an object schema that omits it, and its only
    /// accepted value is `false`, so supplying it discards no caller intent.
    /// Adding a mandatory key is not the same act as dropping a constraint.
    #[test]
    fn caller_schema_keywords_survive_the_key_drop() {
        let schema = json!({
            "type": "object",
            "properties": {"n": {"type": "integer", "minimum": 3}},
            "required": ["n"]
        });
        let req = user_req(Some(json!({
            "type": "json_schema",
            "json_schema": {"name": "widget", "schema": schema.clone(), "strict": true}
        })));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        let mut expected = schema;
        expected["additionalProperties"] = json!(false);
        assert_eq!(
            body["output_config"]["format"]["schema"], expected,
            "every caller keyword must survive; only the mandatory \
             additionalProperties is added: {body}"
        );
    }

    /// The `provider_extras` bypass: a caller-supplied `output_config.format`
    /// wins over the canonical `response_format` and so never passes through
    /// `response_format_to_anthropic_format`. The assembled-body scrub is the
    /// only pass that closes this path.
    #[test]
    fn caller_supplied_output_config_format_loses_name_and_strict() {
        let mut req = user_req(None);
        req.provider_extras = Some(json!({
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "name": "caller-widget",
                    "schema": {"type": "object"},
                    "strict": true
                }
            }
        }));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        let fmt = &body["output_config"]["format"];
        assert_json_schema_format_members(fmt);
        assert!(
            !body.to_string().contains("caller-widget"),
            "the caller's schema name must not reach the wire: {body}"
        );
    }

    #[test]
    fn one_warn_per_normalization_names_no_caller_value() {
        let req = user_req(Some(json!({
            "type": "json_schema",
            "json_schema": {
                "name": "secret-widget-name",
                "schema": {"type": "object"},
                "strict": true
            }
        })));

        let events = routectl_testkit::capture_events(|| {
            let _ = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        });

        let warn = sole_format_key_drop(&events, "anthropic:test");
        assert_eq!(warn.field("dropped_name"), Some("true"));
        assert_eq!(warn.field("dropped_strict"), Some("true"));
        assert!(
            events
                .iter()
                .all(|e| !format!("{e:?}").contains("secret-widget-name")),
            "the caller-controlled schema name must never be logged; captured {events:?}"
        );
    }

    /// The drop diagnostic is feature-triggered: a conforming directive that
    /// carries neither key produces no WARN.
    #[test]
    fn no_warn_when_neither_key_present() {
        let req = user_req(Some(json!({
            "type": "json_schema",
            "json_schema": {"schema": {"type": "object"}}
        })));
        let control = user_req(Some(json!({
            "type": "json_schema",
            "json_schema": {"name": "w", "schema": {"type": "object"}}
        })));

        let mut body = None;
        let events = routectl_testkit::capture_events(|| {
            body =
                Some(normalize("anthropic:test", &req, false, None, false, true, false).unwrap());
            let _ = normalize(
                FORMAT_CONTROL_PROVIDER,
                &control,
                false,
                None,
                false,
                true,
                false,
            )
            .unwrap();
        });
        let body = body.expect("normalize ran inside the capture");

        assert_json_schema_format_members(&body["output_config"]["format"]);
        // The control's dropped `name` proves the capture saw the callsite.
        sole_format_key_drop(&events, FORMAT_CONTROL_PROVIDER);
        assert!(
            format_key_drops(&events, "anthropic:test").is_empty(),
            "a directive with neither key must not warn; captured {events:?}"
        );
    }

    #[test]
    fn json_object_response_format_maps_to_output_config_format() {
        let req = user_req(Some(json!({"type": "json_object"})));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        assert_eq!(
            body["output_config"]["format"]["type"], "json_object",
            "got: {body}"
        );
    }

    #[test]
    fn text_response_format_emits_no_output_config() {
        // A plain-text directive is not structured output; nothing maps.
        let req = user_req(Some(json!({"type": "text"})));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        assert!(body.get("output_config").is_none(), "got: {body}");
    }

    #[test]
    fn absent_response_format_emits_no_output_config() {
        let req = user_req(None);
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        assert!(body.get("output_config").is_none(), "got: {body}");
    }

    #[test]
    fn caller_provider_extras_output_config_format_wins() {
        // An Anthropic-ingress round-trip carries output_config.format in
        // provider_extras; the canonical response_format must not clobber it.
        let mut req = user_req(Some(json!({"type": "json_object"})));
        req.provider_extras = Some(json!({
            "output_config": {"format": {"type": "json_schema", "schema": {"type": "string"}}}
        }));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        assert_eq!(
            body["output_config"]["format"]["type"], "json_schema",
            "provider_extras format must win: {body}"
        );
    }

    #[test]
    fn null_provider_extras_output_config_does_not_drop_response_format() {
        // A malformed forward-compat sweep leaves output_config as JSON null
        // in provider_extras; merge_provider_extras copies it into the body.
        // response_format honoring must still emit output_config.format by
        // replacing the non-object value, not silently no-op.
        let mut req = user_req(Some(json!({"type": "json_object"})));
        req.provider_extras = Some(json!({"output_config": null}));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        assert_eq!(
            body["output_config"]["format"]["type"], "json_object",
            "response_format must survive a null provider_extras output_config: {body}"
        );
    }

    #[test]
    fn scalar_provider_extras_output_config_does_not_drop_response_format() {
        let mut req = user_req(Some(json!({"type": "json_object"})));
        req.provider_extras = Some(json!({"output_config": 7}));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        assert_eq!(
            body["output_config"]["format"]["type"], "json_object",
            "response_format must survive a scalar provider_extras output_config: {body}"
        );
    }

    #[test]
    fn array_provider_extras_output_config_does_not_drop_response_format() {
        let mut req = user_req(Some(json!({"type": "json_object"})));
        req.provider_extras = Some(json!({"output_config": [1, 2, 3]}));
        let body = normalize("anthropic:test", &req, false, None, false, true, false).unwrap();
        assert_eq!(
            body["output_config"]["format"]["type"], "json_object",
            "response_format must survive an array provider_extras output_config: {body}"
        );
    }
}

// Unit coverage for the shared set_output_config_format helper: a
// pre-existing non-object output_config (null / scalar / array) must be
// replaced with an object carrying the format rather than dropping it.
#[cfg(test)]
mod set_output_config_format_tests {
    use super::set_output_config_format;
    use serde_json::{Map, Value, json};

    fn format() -> Value {
        json!({"type": "json_object"})
    }

    #[test]
    fn creates_output_config_when_absent() {
        let mut obj: Map<String, Value> = Map::new();
        assert!(set_output_config_format(&mut obj, format()));
        assert_eq!(obj["output_config"]["format"]["type"], "json_object");
    }

    #[test]
    fn preserves_existing_object_siblings() {
        let mut obj: Map<String, Value> = Map::new();
        obj.insert("output_config".into(), json!({"effort": "high"}));
        set_output_config_format(&mut obj, format());
        assert_eq!(obj["output_config"]["effort"], "high");
        assert_eq!(obj["output_config"]["format"]["type"], "json_object");
    }

    #[test]
    fn caller_format_wins_over_response_format() {
        let mut obj: Map<String, Value> = Map::new();
        obj.insert(
            "output_config".into(),
            json!({"format": {"type": "json_schema", "schema": {"type": "string"}}}),
        );
        assert!(
            !set_output_config_format(&mut obj, format()),
            "a discarded format reports that it was not inserted"
        );
        assert_eq!(obj["output_config"]["format"]["type"], "json_schema");
    }

    #[test]
    fn replaces_null_output_config() {
        let mut obj: Map<String, Value> = Map::new();
        obj.insert("output_config".into(), Value::Null);
        set_output_config_format(&mut obj, format());
        assert_eq!(obj["output_config"]["format"]["type"], "json_object");
    }

    #[test]
    fn replaces_scalar_output_config() {
        let mut obj: Map<String, Value> = Map::new();
        obj.insert("output_config".into(), json!(7));
        set_output_config_format(&mut obj, format());
        assert_eq!(obj["output_config"]["format"]["type"], "json_object");
    }

    #[test]
    fn replaces_array_output_config() {
        let mut obj: Map<String, Value> = Map::new();
        obj.insert("output_config".into(), json!([1, 2, 3]));
        set_output_config_format(&mut obj, format());
        assert_eq!(obj["output_config"]["format"]["type"], "json_object");
    }
}

// The OpenAI-dialect parallel_tool_calls toggle folds into
// Anthropic's disable_parallel_tool_use on tool_choice, and the raw key
// never reaches the assembled Anthropic body.
#[cfg(test)]
mod parallel_tool_calls_tests {
    use super::normalize;
    use routectl_core::{ChatRequest, Message, MessageContent, Role, ToolDef};
    use serde_json::{Value, json};

    fn tool_req(
        tool_choice: Option<Value>,
        provider_extras: Option<Value>,
        with_tools: bool,
    ) -> ChatRequest {
        let tools = with_tools.then(|| {
            vec![
                serde_json::from_value::<ToolDef>(json!({
                    "type": "function",
                    "function": {"name": "get_weather", "parameters": {"type": "object"}}
                }))
                .expect("a Chat function tool"),
            ]
        });
        ChatRequest {
            model: "claude-sonnet-4-5".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            max_tokens: Some(1024),
            tools,
            tool_choice,
            provider_extras,
            ..Default::default()
        }
    }

    fn run(req: &ChatRequest) -> Value {
        normalize("anthropic:test", req, false, None, false, true, false).unwrap()
    }

    #[test]
    fn parallel_false_sets_disable_on_existing_choice() {
        let req = tool_req(
            Some(json!("get_weather")),
            Some(json!({"parallel_tool_calls": false})),
            true,
        );
        let body = run(&req);
        assert_eq!(body["tool_choice"]["type"], "tool", "got: {body}");
        assert_eq!(body["tool_choice"]["name"], "get_weather", "got: {body}");
        assert_eq!(
            body["tool_choice"]["disable_parallel_tool_use"], true,
            "got: {body}"
        );
    }

    #[test]
    fn parallel_false_synthesizes_auto_when_no_choice_but_tools() {
        let req = tool_req(None, Some(json!({"parallel_tool_calls": false})), true);
        let body = run(&req);
        assert_eq!(body["tool_choice"]["type"], "auto", "got: {body}");
        assert_eq!(
            body["tool_choice"]["disable_parallel_tool_use"], true,
            "got: {body}"
        );
    }

    #[test]
    fn parallel_true_omits_disable_field() {
        let req = tool_req(
            Some(json!("auto")),
            Some(json!({"parallel_tool_calls": true})),
            true,
        );
        let body = run(&req);
        assert_eq!(body["tool_choice"]["type"], "auto", "got: {body}");
        assert!(
            body["tool_choice"]
                .get("disable_parallel_tool_use")
                .is_none(),
            "Some(true) must not add the field: {body}"
        );
    }

    #[test]
    fn absent_toggle_leaves_native_disable_untouched() {
        // Anthropic-ingress round-trip carried disable_parallel_tool_use;
        // no parallel_tool_calls key means we must not overwrite it.
        let req = tool_req(
            Some(json!({"type": "auto", "disable_parallel_tool_use": true})),
            None,
            true,
        );
        let body = run(&req);
        assert_eq!(
            body["tool_choice"]["disable_parallel_tool_use"], true,
            "native value must survive: {body}"
        );
    }

    #[test]
    fn raw_parallel_tool_calls_key_never_on_body() {
        let req = tool_req(
            Some(json!("get_weather")),
            Some(json!({"parallel_tool_calls": false})),
            true,
        );
        let body = run(&req);
        assert!(
            body.get("parallel_tool_calls").is_none(),
            "raw parallel_tool_calls must be stripped from the Anthropic wire: {body}"
        );
    }
}
