//! Canonical -> Bedrock Converse request body translation.
//!
//! Mirrors `crate::anthropic_api::request::normalize` in shape but emits
//! AWS camelCase + the `additionalModelRequestFields` envelope. Reuses
//! the Anthropic-shape primitives (`translate_system`,
//! `lift_legacy_system_stripped`, `strip_text_after_tool_use`, `compose_thinking`)
//! where the canonical-side mapping is identical, then adapts to AWS
//! naming.
//!
//! The big "bag" for model-specific extras:
//! `additional_model_request_fields`. AWS forwards this verbatim to the
//! underlying model, so for Claude on Converse we route `thinking`,
//! `anthropic_beta`, `output_config`, and the request's extras (including
//! the operator's `payload_extras`) through it here. A top-level
//! `cache_control` marker is also forwarded inert into this bag (with a
//! WARN), since Converse does not honor a top-level marker for caching
//! -- only per-block `cachePoint` blocks cache. Non-Claude models on
//! Converse do not ignore these Anthropic keys: they refuse the request
//! (GPT models with `Unknown parameter: 'anthropic_beta'`, Nova and
//! Llama with `extraneous key [anthropic_beta] is not permitted`, and
//! the same for `output_config`). The router keeps client betas off
//! such a target by withholding every one of them; the operator's beta
//! floor still ships. For such a target the bag assembly keeps only what
//! the operator set (its `payload_extras` keys and beta floor), withholds
//! every other member, and counts the loss once.
//!
//! cache_control breakpoints don't translate to per-block markers on
//! the Converse wire -- AWS uses inline `cachePoint` blocks instead.
//! When a canonical block carries a cache_control marker, the Converse
//! emit sequence is:
//!
//!   - the original block (text / image / tool_use / tool_result / ...)
//!   - immediately followed by `{cachePoint: {type: "default", ttl?}}`
//!
//! mapping the cache_control TTL onto the cachePoint TTL field.
//!
//! The orchestrator runs `cache_control::validate` against the
//! collected breakpoints (tools / system / messages / top-level)
//! before serialization, mirroring the Anthropic egress so a
//! mis-shaped cache prefix surfaces as a clean 400 locally rather than
//! a vague AWS error.

use serde_json::Value;

use routectl_core::cache_control;
use routectl_core::wire_check::{EditKind, EditSite, EgressKind};
use routectl_core::{ChatRequest, Result};

use crate::allowed_tools::{ListConversion, convert_list};
use crate::anthropic_api::request::clamp_sampling_for_thinking;
use crate::anthropic_api::resolve_max_tokens;

use super::super::BedrockConfig;
use super::extras::build_additional_fields;
use super::messages::{SystemTurnPlacement, build_messages_counted, count_refused_request};
use super::system::{
    build_system, count_dropped_marker_members, count_dropped_system_parts,
    count_lifted_turn_markers, declare_moved_system_turns,
};
use super::tools::{
    BAG_TOOLS_KEY, HISTORY_COMPAT_TOOL_NAME, bag_carries_builtins, build_tool_config,
};
use super::types::{
    ConverseRequest, ConverseToolChoice, ConverseToolDef, InferenceConfig, ToolConfig,
};

/// JSON Pointer paths lifted out of the model-specific response bag
/// onto `additionalModelResponseFields`. AWS silently ignores absent
/// pointers, so sending the same set against every Converse-eligible
/// model is safe even when only Anthropic actually populates
/// `/stop_sequence`. Hoisted as a named const so the wire opt-in is
/// reviewable in one place.
const RESPONSE_FIELD_PATHS: &[&str] = &["/stop_sequence"];

// This lane withholds the fingerprint on several surfaces sharing one tally:
// the top-level `system` field, the Role::System message lift, a later system
// turn's text moved into a user message, a `developer` turn, and the
// `metadata` entry of the forward-compat extras bag. `merge_system_sources`
// concatenates rather than picks, so a caller supplying both system sources
// trips two sites on one request.
//
// Reachability: through the OpenAI and Responses ingresses the Role::System
// lift site sees only a system turn kept in place for its non-text parts; they
// promote every other one into `system` at parse time. It is fully live through
// the Anthropic ingress, which forwards them unlifted, and for a direct library
// caller.
pub(super) use crate::translation_drop_metrics::ClientFingerprintStripTally;

/// Count this request's fingerprint withhold on the converse lane. Production
/// code reaches it only through [`translate`], which owns the per-request
/// lifetime; a test exercising ONE strip site in isolation calls it directly.
pub(super) fn flush_fingerprint_tally(fingerprint: &ClientFingerprintStripTally) {
    if fingerprint.stripped() {
        crate::translation_drop_metrics::record_translation_policy_action(
            super::LANE,
            "client_fingerprint_stripped",
        );
    }
}

// ---------------------------------------------------------------------------
// Top-level translate
// ---------------------------------------------------------------------------

pub fn translate(cfg: &BedrockConfig, req: &ChatRequest) -> Result<ConverseRequest> {
    let req = &*crate::history_refusal::refusals_as_text(req);
    let _observation = crate::translation_drop_metrics::ObservationScope::enter(req);
    crate::tool_calls::refuse_past_freeform_calls(&cfg.id, &req.messages)
        .inspect_err(|_| count_refused_request(&cfg.id))?;
    let listed = convert_list(EgressKind::BedrockConverse, &cfg.model_id, req);
    if let Some(listed) = &listed {
        count_allowed_list(&cfg.id, listed);
    }
    let req = listed.as_ref().map_or(req, |listed| &listed.request);
    let mut fingerprint = ClientFingerprintStripTally::default();
    let translated = translate_tallied(cfg, req, &mut fingerprint);
    // Flushed on BOTH arms and outside every fallible step of the translation:
    // a request whose entire system IS the fingerprint block translates to no
    // system at all, and one that withholds a fingerprint and only then fails
    // to translate its messages was still counted by this lane's denominator.
    // Either shape missing from the numerator reads the action rate low for
    // precisely the requests that withhold the most.
    flush_fingerprint_tally(&fingerprint);
    translated
}

fn translate_tallied(
    cfg: &BedrockConfig,
    req: &ChatRequest,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Result<ConverseRequest> {
    // The canonical sampling knobs have no `inferenceConfig` home and are
    // gated out of the additionalModelRequestFields merge as canonical keys;
    // log once at DEBUG (an expected transform).
    crate::sampling_drop_guard::log_dropped_sampling_fields(&cfg.id, req, &[]);
    count_dropped_system_parts(req);
    count_dropped_marker_members(req);
    count_plaintext_reasoning(&cfg.id, req);
    count_own_search_blocks(&cfg.id, req);
    let mut placement = SystemTurnPlacement::default();
    let messages = build_messages_counted(
        &cfg.id,
        &req.messages,
        req.routectl_internal.search_results_as_json,
        &mut placement,
        fingerprint,
    );
    // Built before the message result is unwrapped, so a request whose
    // messages fail to translate still records the system strips it made.
    let system = build_system(req, &placement.lifted, fingerprint);
    count_lifted_turn_markers(req, &placement.lifted);
    let messages = messages?;
    declare_moved_system_turns(req, &placement.moved);
    let tool_config = build_tool_config(&cfg.id, req, &messages, bag_carries_builtins(cfg, req))?;
    // Reach into the post-translation toolChoice so build_additional_fields
    // can decide whether to strip thinking. Done here (not inside
    // build_additional_fields) so the extras module stays the single
    // source of truth for bag composition while toolChoice translation
    // stays in tools.rs.
    let tool_choice = tool_config.as_ref().and_then(|tc| tc.tool_choice.as_ref());
    let mut additional_model_request_fields =
        build_additional_fields(cfg, req, tool_choice, fingerprint);
    repair_output_schema(cfg, additional_model_request_fields.as_mut())?;
    count_reasoning_remainder(&cfg.id, req, additional_model_request_fields.as_ref());
    count_one_call_loss(
        &cfg.id,
        req,
        tool_config.as_ref(),
        additional_model_request_fields.as_ref(),
    );

    // The sampling clamp reads the thinking type the final bag carries:
    // build_additional_fields strips active thinking when toolChoice forces
    // tool use and keeps an inactive one, and the type it ships may be one
    // the canonical reasoning cannot express.
    let thinking_type = additional_model_request_fields
        .as_ref()
        .and_then(|bag| bag.pointer("/thinking/type"))
        .and_then(Value::as_str);
    let inference_config = build_inference_config(req, thinking_type);

    validate_breakpoints(req)?;
    report_withheld_controls(req, additional_model_request_fields.as_ref(), tool_choice);

    Ok(ConverseRequest {
        messages,
        system,
        inference_config,
        tool_config,
        additional_model_request_fields,
        additional_model_response_field_paths: Some(
            RESPONSE_FIELD_PATHS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        ),
    })
}

/// Declare the client's list of allowed tools rewritten or removed, and count
/// it once when the choice sent in its place says less.
/// TRANSLATION-DROP: lane=bedrock-converse class=tool_choice_shape_unrepresentable test=a_list_that_demands_nothing_or_allows_nothing_that_is_sent_is_counted_once
fn count_allowed_list(provider_id: &str, listed: &ListConversion) {
    let is_lossy = listed.account(EditSite::DialectFieldStrip);
    if is_lossy {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "tool_choice_shape_unrepresentable",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-converse egress: dropping a list of allowed tools; this format has none",
        );
    }
}

/// Report the controls this body went out without. Converse carries thinking
/// and structured output only in the field bag: its `toolSpec` has no `strict`
/// member, so a strict tool alone asks for nothing this body carries. It
/// carries a forced choice only in `toolConfig`.
fn report_withheld_controls(
    req: &ChatRequest,
    bag: Option<&Value>,
    tool_choice: Option<&ConverseToolChoice>,
) {
    let in_bag = bag.map_or_else(
        crate::withheld_capability::ShippedControls::default,
        crate::withheld_capability::ShippedControls::anthropic_shape,
    );
    let shipped = crate::withheld_capability::ShippedControls {
        forced_choice: matches!(
            tool_choice,
            Some(ConverseToolChoice::Any { .. } | ConverseToolChoice::Tool { .. })
        ),
        ..in_bag
    };
    crate::withheld_capability::report_withheld(req, shipped);
}

/// Declare a Responses client's reasoning remainder removed from the
/// request and count it once on the Converse lane when a control in it has
/// no slot in the field bag.
/// TRANSLATION-DROP: lane=bedrock-converse class=reasoning_controls_unrepresentable test=responses_reasoning_controls_count_once_and_are_declared_on_the_converse_lane
fn count_reasoning_remainder(provider_id: &str, req: &ChatRequest, bag: Option<&Value>) {
    let display = bag
        .and_then(|bag| bag.pointer("/thinking/display"))
        .and_then(Value::as_str);
    if crate::responses_reasoning::account_reasoning_remainder(req, display) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "reasoning_controls_unrepresentable",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-converse egress: Responses reasoning controls dropped; the field bag has no \
             slot for them",
        );
    }
}

/// Declare the client's parallel-calls choice removed, which routectl does
/// not carry to Converse, and count it once when the client asked for one
/// tool call at a time and the model may call one of its tools. The request
/// goes out as it would without the choice.
/// TRANSLATION-DROP: lane=bedrock-converse class=one_tool_call_not_carried test=a_one_call_request_goes_out_unchanged_and_counts_once_where_it_is_not_carried
fn count_one_call_loss(
    provider_id: &str,
    req: &ChatRequest,
    tool_config: Option<&ToolConfig>,
    bag: Option<&Value>,
) {
    let callable = tool_config.is_some_and(offers_client_tool)
        || bag.is_some_and(|bag| bag.get(BAG_TOOLS_KEY).is_some());
    if crate::parallel_tools::account_uncarried_choice(req, bag, callable) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "one_tool_call_not_carried",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-converse egress: the client's one-tool-call-at-a-time setting was not \
             sent; the reply may hold several calls",
        );
    }
}

/// Whether `config` offers a tool other than the reserved history one.
fn offers_client_tool(config: &ToolConfig) -> bool {
    config.tools.iter().any(|tool| match tool {
        ConverseToolDef::Spec { tool_spec } => tool_spec.name != HISTORY_COMPAT_TOOL_NAME,
        ConverseToolDef::CachePoint { .. } => false,
    })
}

/// Remove this request's plain-text prior-turn reasoning, which Converse
/// replays only as signed `reasoningContent` blocks, and count the loss once
/// on the Converse lane.
/// TRANSLATION-DROP: lane=bedrock-converse class=reasoning_plaintext_unsupported test=plain_text_history_reasoning_counts_once_and_is_declared_on_the_converse_lane
fn count_plaintext_reasoning(provider_id: &str, req: &ChatRequest) {
    if crate::plaintext_reasoning::strip_plaintext_reasoning(req, |_, typed| {
        super::messages::sent_reasoning_text(typed)
    }) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "reasoning_plaintext_unsupported",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-converse egress: plain-text history reasoning dropped; Converse replays \
             only signed reasoningContent blocks",
        );
    }
}

/// Declare the search blocks an earlier OpenAI reply was converted to left out
/// of the body and count the request once on the Converse lane when it holds
/// one: Claude refuses a search result without its own encrypted copy.
/// TRANSLATION-DROP: lane=bedrock-converse class=foreign_search_result test=converted_search_blocks_are_declared_and_counted_once_on_every_claude_lane
fn count_own_search_blocks(provider_id: &str, req: &ChatRequest) {
    if crate::hosted_search::declare_own_blocks_left_out(req) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "foreign_search_result",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-converse egress: dropping search blocks converted from another provider's \
             reply",
        );
    }
}

/// Supply the `additionalProperties: false` Anthropic requires on every object
/// of `output_config.format.schema`; Bedrock forwards the bag verbatim and does
/// not fill it in. Runs on the FINAL bag so it sees every `output_config`
/// writer. A schema past the walk's bounds fails the request here, before any send.
fn repair_output_schema(cfg: &BedrockConfig, bag: Option<&mut Value>) -> Result<()> {
    let Some(bag) = bag.and_then(Value::as_object_mut) else {
        return Ok(());
    };
    crate::anthropic_api::output_schema::inject_additional_properties_false(&cfg.id, bag)?
        .warn(&cfg.id);
    Ok(())
}

fn build_inference_config(
    req: &ChatRequest,
    thinking_type: Option<&str>,
) -> Option<InferenceConfig> {
    // Clamp sampling for thinking mode via the shared Anthropic-API helper:
    // Claude accepts only temperature=1.0 (and no top_p) while thinking, and
    // rejects a temperature+top_p pair otherwise. The Anthropic-API and
    // Bedrock-Invoke seams apply the identical clamp; Converse builds its
    // inferenceConfig independently, so it must call the same helper or the
    // clamp drifts.
    //
    // `thinking_type` is the type the final bag ships, `None` when no thinking
    // survived; a stripped or inactive type restores the caller's sampling,
    // matching the direct Anthropic path, which calls the same helper.
    let (temperature, top_p) =
        clamp_sampling_for_thinking(thinking_type, req.temperature, req.top_p);
    let cfg_inference = InferenceConfig {
        max_tokens: sent_max_tokens(req, thinking_type),
        temperature,
        top_p,
        stop_sequences: req.stop.clone(),
    };
    let any_set = cfg_inference.max_tokens.is_some()
        || cfg_inference.temperature.is_some()
        || cfg_inference.top_p.is_some()
        || cfg_inference.stop_sequences.is_some();
    if any_set { Some(cfg_inference) } else { None }
}

/// The `maxTokens` Converse sends: the caller's value, else the resolved
/// ceiling when the shipped thinking is the legacy `enabled` shape. That
/// shape's budget was sized below the resolved ceiling, and Claude requires
/// `max_tokens` above the budget, which the upstream's own default need not
/// be. Adaptive thinking sizes no budget and a stripped thinking ships none,
/// so both forward an omitted limit.
///
/// The pointer is relative to the Anthropic body, like the bag's thinking
/// declarations: a Converse rejection names `max_tokens` at the root.
fn sent_max_tokens(req: &ChatRequest, thinking_type: Option<&str>) -> Option<u32> {
    if req.max_tokens.is_some() || thinking_type != Some("enabled") {
        return req.max_tokens;
    }
    crate::anthropic_api::wire_edits::declare(
        crate::anthropic_api::wire_edits::tap_of(req),
        EditSite::RequiredFieldDefault,
        "/max_tokens",
        EditKind::Add,
    );
    Some(resolve_max_tokens(req))
}

// ---------------------------------------------------------------------------
// cache_control validation
// ---------------------------------------------------------------------------

/// Walk every position of the canonical request and run
/// `cache_control::validate` over the collected breakpoint sequence.
/// Delegates to the shared `CacheBreakpointSource` walk on
/// `ChatRequest` so the 4-breakpoint cap and 1h-after-5m TTL ordering
/// are caught locally before the body reaches AWS. The cachePoint
/// translation in `messages.rs` / `tools.rs` happens after this.
fn validate_breakpoints(req: &ChatRequest) -> Result<()> {
    cache_control::validate_source(req)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "request_tests_field_translation.rs"]
mod tests_field_translation;

#[cfg(test)]
#[path = "request_tests_parity.rs"]
mod tests_parity;

#[cfg(test)]
#[path = "request_tests_output_schema.rs"]
mod tests_output_schema;

#[cfg(test)]
#[path = "request_thinking_carrier_tests.rs"]
mod tests_thinking_carrier;

#[cfg(test)]
#[path = "request_client_output_format_tests.rs"]
mod tests_client_output_format;

#[cfg(test)]
#[path = "request_non_claude_bag_tests.rs"]
mod tests_non_claude_bag;

#[cfg(test)]
#[path = "request_empty_text_tests.rs"]
mod tests_empty_text;

#[cfg(test)]
#[path = "request_builtin_tools_tests.rs"]
mod tests_builtin_tools;

#[cfg(test)]
#[path = "request_later_system_turn_tests.rs"]
mod tests_later_system_turn;
