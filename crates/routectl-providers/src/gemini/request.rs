//! Canonical -> Gemini `generateContent` request body translation.
//!
//! Translates a `ChatRequest` into a `GenerateContentRequest`.
//! Gemini's message model differs from OpenAI/Anthropic:
//!
//!   - System messages: collected into `systemInstruction.parts` (no role).
//!   - User messages: `contents` entry with role "user".
//!   - Assistant messages: `contents` entry with role "model".
//!   - Tool result messages: a user-turn `contents` entry with role "user"
//!     carrying `functionResponse` parts. Gemini receives tool results as a
//!     user turn (not a separate "tool" role).

use std::collections::HashMap;

use serde_json::Value;

use routectl_core::cache_control::{BreakpointPosition, CacheBreakpointSource};
use routectl_core::tool_def::{
    AllowedTools, FreeformLoss, choice_forbids_calls, choice_names_left_out_freeform,
    demands_a_call_without_tools, holds_freeform_tool, is_hosted_search_tool,
};
use routectl_core::wire_check::{EditKind, EditSite, EgressKind};
use routectl_core::{ChatRequest, ReasoningDetail, RefusalReason, Result, sanitize_for_log};
use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent, Role, ToolDef};

use crate::later_turn_placement::{LaterTurnPlacement, TurnShape, WholeMoveRule};
use crate::managed_keys::{
    Dialect, ForeignDialectExtraTally, MatchingIngress, client_extras_for, declare_foreign_keys,
    is_managed_key, withhold_carried_members,
};
use crate::translation_drop_metrics::{
    ClientFingerprintStripTally, record_translation_drop, record_translation_lane_seen,
    record_translation_policy_action,
};

use super::GEMINI_FORMAT;
use super::schema::SchemaBudget;
use super::types::{
    Content, FunctionCallPart, FunctionCallingConfig, FunctionDeclaration, FunctionResponsePart,
    GeminiTool, GenerateContentRequest, GenerationConfig, InlineData, Part, SystemInstruction,
    ThinkingConfig, ToolConfig,
};

/// The lane spelling every `record_translation_drop` /
/// `record_translation_lane_seen` call on this egress uses. Bound to
/// `PROVIDER_KIND` rather than re-spelled so the telemetry lane and the
/// provider kind can never drift apart.
const LANE: &str = super::PROVIDER_KIND;

/// Per-request tally of the deliberate drops this egress performs while
/// assembling a body. Each flag records "this request lost at least one of
/// these", so [`flush`](GeminiDropTally::flush) bumps each `(lane, class)`
/// counter once per REQUEST rather than once per dropped block: a turn with
/// three unrepresentable images is one drop event, not three.
///
/// Threaded through `build_contents` -> `content_to_parts` ->
/// `content_part_to_part`, through `build_tools_and_config`, and through
/// `build_generation_config` -> `build_response_format`; then flushed from
/// `translate_counted` on both the Ok and the Err arm -- which is also why the
/// lane-seen denominator is bumped there unconditionally: that flush is the
/// one point in this egress every request passes exactly once, dropped
/// content or not.
///
/// Every drop below already emits its own diagnostic at the arm that performs
/// it, EXCEPT `schema_keyword_unsupported`: `clean_schema` is a pure function
/// by contract, so its aggregated DEBUG is emitted here instead. A schema over the
/// cleaner's ceilings is a refusal, not a drop: it is neither tallied nor
/// counted, and the flush still runs on that Err arm.
#[derive(Default)]
struct GeminiDropTally {
    cache_control_unsupported: bool,
    image_source_no_inline_bytes: bool,
    image_url_data_uri_unparseable: bool,
    file_no_inline_bytes: bool,
    document_source_no_inline_bytes: bool,
    redacted_thinking_unsupported: bool,
    foreign_reasoning_unreplayable: bool,
    unknown_content_block_unrepresentable: bool,
    tool_call_no_function_object: bool,
    tool_def_unnamed: bool,
    freeform_tool_unrepresentable: bool,
    hosted_web_search_unrepresentable: bool,
    response_format_unrepresentable: bool,
    schema_keyword_unsupported: bool,
    reasoning_effort_unrecognized: bool,
    system_part_unrepresentable: bool,
    tool_result_media_unrepresentable: bool,
    tool_choice_shape_unrepresentable: bool,
}

impl GeminiDropTally {
    fn flush(&self, provider_id: &str) {
        record_translation_lane_seen(LANE);
        if self.reasoning_effort_unrecognized {
            tracing::warn!(
                provider = %provider_id,
                "gemini: dropping an unrecognized reasoning effort token; the \
                 caller's stated effort reaches neither thinkingLevel nor \
                 thinkingBudget, so the model applies its own default"
            );
        }
        if self.schema_keyword_unsupported {
            tracing::debug!(
                provider = %provider_id,
                "gemini: dropping JSON Schema keywords or entries Gemini's Schema proto \
                 cannot carry from a tool or response_format schema; the stated \
                 constraint does not reach the model"
            );
        }
        for (fired, class) in [
            (self.cache_control_unsupported, "cache_control_unsupported"),
            (
                self.image_source_no_inline_bytes,
                "image_source_no_inline_bytes",
            ),
            (
                self.image_url_data_uri_unparseable,
                "image_url_data_uri_unparseable",
            ),
            (self.file_no_inline_bytes, "file_no_inline_bytes"),
            (
                self.document_source_no_inline_bytes,
                "document_source_no_inline_bytes",
            ),
            (
                self.redacted_thinking_unsupported,
                "redacted_thinking_unsupported",
            ),
            (
                self.foreign_reasoning_unreplayable,
                "foreign_reasoning_unreplayable",
            ),
            (
                self.unknown_content_block_unrepresentable,
                "unknown_content_block_unrepresentable",
            ),
            (
                self.tool_call_no_function_object,
                "tool_call_no_function_object",
            ),
            (self.tool_def_unnamed, "tool_def_unnamed"),
            (
                self.freeform_tool_unrepresentable,
                "freeform_tool_unrepresentable",
            ),
            (
                self.hosted_web_search_unrepresentable,
                "hosted_web_search_unrepresentable",
            ),
            (
                self.response_format_unrepresentable,
                "response_format_unrepresentable",
            ),
            (
                self.schema_keyword_unsupported,
                "schema_keyword_unsupported",
            ),
            (
                self.reasoning_effort_unrecognized,
                "reasoning_effort_unrecognized",
            ),
            (
                self.system_part_unrepresentable,
                "system_part_unrepresentable",
            ),
            (
                self.tool_result_media_unrepresentable,
                "tool_result_media_unrepresentable",
            ),
            (
                self.tool_choice_shape_unrepresentable,
                "tool_choice_shape_unrepresentable",
            ),
        ] {
            if fired {
                record_translation_drop(LANE, class);
            }
        }
    }
}

/// Build a `GenerateContentRequest` from a canonical `ChatRequest`.
///
/// The config's `id` is used only for error attribution.
#[cfg(test)]
pub fn translate(provider_id: &str, req: &ChatRequest) -> Result<GenerateContentRequest> {
    let mut fingerprint = ClientFingerprintStripTally::default();
    let built = translate_counted(provider_id, req, &mut fingerprint);
    flush_fingerprint_tally(&fingerprint);
    built
}

/// The full outgoing body: the translated request, serialized, with the
/// forwardable payload extras merged over it. One fingerprint tally spans
/// translation and the extras merge, flushed once outside every fallible
/// step, so a request withholding the fingerprint on several surfaces -- or
/// withholding it and then failing -- counts exactly once. The ingress-extras
/// withhold is reported there too, for the same reason.
pub(super) fn provider_body(provider_id: &str, req: &ChatRequest) -> Result<Value> {
    let req = &*crate::history_refusal::refusals_as_text(req);
    let _observation = crate::translation_drop_metrics::ObservationScope::enter(req);
    // The empty tally counts the refused request toward the lane's volume.
    crate::tool_calls::refuse_past_freeform_calls(provider_id, &req.messages)
        .inspect_err(|_| GeminiDropTally::default().flush(provider_id))?;
    let mut client_extras = client_extras_for(
        req,
        Dialect::Gemini,
        MatchingIngress::LibraryOnly,
        &[CLIENT_METADATA_KEY],
    );
    crate::parallel_tools::claim_foreign_key(req, &mut client_extras.foreign_keys);
    let mut fingerprint = ClientFingerprintStripTally::default();
    let body = assemble_provider_body(
        provider_id,
        req,
        client_extras.forwardable.as_deref(),
        &mut fingerprint,
    );
    flush_fingerprint_tally(&fingerprint);
    report_withheld_ingress_extras(provider_id, &client_extras.foreign_keys);
    declare_foreign_keys(crate::wire_declare::tap(req), &client_extras.foreign_keys);
    withhold_foreign_carried_members(provider_id, req);
    if let Ok(body) = body.as_ref() {
        count_one_call_loss(provider_id, req, body);
        crate::withheld_capability::report_withheld(
            req,
            crate::withheld_capability::ShippedControls::gemini(body),
        );
    }
    body
}

/// Declare the client's parallel-calls choice removed, which routectl does
/// not carry to Gemini, and count it once when the client asked for one tool
/// call at a time and the model may call a tool. The request goes out as it
/// would without the choice.
/// TRANSLATION-DROP: lane=gemini class=one_tool_call_not_carried test=a_one_call_request_goes_out_unchanged_and_counts_once_where_it_is_not_carried
fn count_one_call_loss(provider_id: &str, req: &ChatRequest, body: &Value) {
    let mode = body.pointer("/toolConfig/functionCallingConfig/mode");
    let callable = body.get("tools").is_some() && mode.and_then(Value::as_str) != Some("NONE");
    if crate::parallel_tools::account_uncarried_choice(req, Some(body), callable) {
        record_translation_drop(LANE, "one_tool_call_not_carried");
        tracing::debug!(
            provider = %provider_id,
            "gemini egress: the client's one-tool-call-at-a-time setting was not sent; the \
             reply may hold several calls",
        );
    }
}

/// Withhold the members an HTTP client carried on its messages, parts, tools
/// and system blocks: they were spelled for that client's dialect, and no
/// Gemini node emits them. Each is declared removed and the request counts
/// once. Separate from the top-level ingress-extras withhold: that one is a
/// routectl policy over keys Gemini would accept, this one a member the
/// translation has no slot for. Names keys, never values.
/// TRANSLATION-DROP: lane=gemini class=foreign_dialect_extra test=an_anthropic_client_carried_member_is_absent_from_the_gemini_body_declared_and_counted_once
fn withhold_foreign_carried_members(provider_id: &str, req: &ChatRequest) {
    let mut withheld = ForeignDialectExtraTally::default();
    withhold_carried_members(req, EgressKind::Gemini, &mut withheld);
    if withheld.dropped() {
        record_translation_drop(LANE, "foreign_dialect_extra");
        tracing::debug!(
            provider = %provider_id,
            keys = %withheld.keys_for_log(),
            "gemini egress: carried members from another ingress dialect dropped",
        );
    }
}

/// `extras` is the layer [`client_extras_for`] chose for this request: a
/// library caller's own `provider_extras`, or for a request that arrived
/// through an HTTP ingress (none speaks this dialect) only the operator's
/// `payload_extras` still dispatched on this attempt.
fn assemble_provider_body(
    provider_id: &str,
    req: &ChatRequest,
    extras: Option<&Value>,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Result<Value> {
    let translated = translate_counted(provider_id, req, fingerprint)?;
    let mut body = serde_json::to_value(&translated).map_err(|e| {
        routectl_core::Error::Internal(format!(
            "provider `{provider_id}`: serialize request body: {e}"
        ))
    })?;
    // The merge is shallow: an entry colliding with a routectl-managed key --
    // including the whole `generationConfig` object -- is dropped with a WARN,
    // so no field nested inside one is reachable. See `managed_keys::is_managed_key`.
    if let Some(extras) = extras {
        merge_payload_extras(provider_id, &mut body, extras);
    }
    strip_client_metadata(provider_id, req, &mut body, fingerprint);
    Ok(body)
}

/// Withheld by routectl, not by the wire: Gemini would accept these keys.
/// `keys` are the request's foreign keys: absent from the operator layer, or
/// carrying a client contribution the operator's value does not. `metadata`
/// is never among them; [`strip_client_metadata`] counts it on the
/// fingerprint tally. One count and one DEBUG per request, naming only
/// sanitized keys -- a value may be a credential
/// (`mcp_servers[].authorization_token`), so none is ever logged.
/// TRANSLATION-DROP: policy-action class=ingress_extra_withheld test=anthropic_ingress_mcp_servers_never_reach_the_gemini_body_and_count_one_withhold
fn report_withheld_ingress_extras(provider_id: &str, keys: &[&str]) {
    if keys.is_empty() {
        return;
    }
    record_translation_policy_action(LANE, "ingress_extra_withheld");
    tracing::debug!(
        provider = %provider_id,
        keys = %sanitize_for_log(&keys.join(",")),
        count = keys.len(),
        "gemini egress: client-supplied ingress extras dropped (third-party upstream; \
         only operator payload_extras forward)",
    );
}

/// Top-level extras key carrying the Anthropic client identity block
/// (`user_id`, `account_uuid`).
const CLIENT_METADATA_KEY: &str = "metadata";

/// Withhold the client's `metadata` block from the Gemini body, whatever the
/// request's provenance, while keeping an operator's own `payload_extras`
/// value for the key. The merged `provider_extras` cannot tell the two apart,
/// so the operator layer the dispatch step recorded is what gets restored.
///
/// Withheld by routectl, not by the wire, and one of three surfaces of this
/// lane that withhold client identity; all share the request's tally, so a
/// request carrying it on several still counts once. Deliberately does not
/// log the value.
/// TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=ingress_metadata_is_withheld_from_the_gemini_body_and_counted
fn strip_client_metadata(
    provider_id: &str,
    req: &ChatRequest,
    body: &mut Value,
    fingerprint: &mut ClientFingerprintStripTally,
) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    obj.remove(CLIENT_METADATA_KEY);
    let Some(merged) = req
        .provider_extras
        .as_ref()
        .and_then(|v| v.get(CLIENT_METADATA_KEY))
    else {
        return;
    };
    let operator = req
        .routectl_internal
        .operator_payload_extras
        .as_ref()
        .and_then(|v| v.get(CLIENT_METADATA_KEY));
    if operator != Some(merged) {
        fingerprint.record();
        tracing::debug!(
            provider = %provider_id,
            "gemini egress: client-supplied top-level metadata dropped (third-party upstream)",
        );
    }
    if let Some(v) = operator {
        obj.insert(CLIENT_METADATA_KEY.to_string(), v.clone());
    }
}

fn translate_counted(
    provider_id: &str,
    req: &ChatRequest,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Result<GenerateContentRequest> {
    let mut tally = GeminiDropTally::default();
    let built = build_body(provider_id, req, &mut tally, fingerprint);
    tally.flush(provider_id);
    built
}

fn flush_fingerprint_tally(fingerprint: &ClientFingerprintStripTally) {
    if fingerprint.stripped() {
        record_translation_policy_action(LANE, "client_fingerprint_stripped");
    }
}

/// Count the client thinking choice this wire loses when an Anthropic client
/// sent a `thinking.type` canonical reasoning cannot express:
/// `thinkingConfig` is built from the canonical config alone, which holds the
/// default for it. Runs ahead of every fallible step of the build.
/// TRANSLATION-DROP: lane=gemini class=thinking_type_unrepresentable test=an_unmodeled_thinking_type_counts_one_gemini_drop
fn count_unmodeled_thinking_type(req: &ChatRequest) {
    if crate::translation_drop_metrics::carries_unmodeled_thinking_type(req) {
        record_translation_drop(LANE, "thinking_type_unrepresentable");
    }
}

/// Remove this request's plain-text prior-turn reasoning, which Gemini
/// replays only as thought parts carrying their signature, and count the
/// loss once on the gemini lane.
/// TRANSLATION-DROP: lane=gemini class=reasoning_plaintext_unsupported test=plain_text_history_reasoning_counts_once_and_is_declared_on_the_gemini_lane
fn count_plaintext_reasoning(provider_id: &str, req: &ChatRequest) {
    if crate::plaintext_reasoning::strip_plaintext_reasoning(req, |_, typed| {
        sent_reasoning_text(typed)
    }) {
        record_translation_drop(LANE, "reasoning_plaintext_unsupported");
        tracing::debug!(
            provider = %provider_id,
            "gemini egress: plain-text history reasoning dropped; Gemini replays only signed \
             thought parts",
        );
    }
}

/// Assemble the wire body. Separated from `translate_counted` only so the tally
/// flush there runs on the Err arm too, without an early `?` skipping it.
fn build_body(
    provider_id: &str,
    req: &ChatRequest,
    tally: &mut GeminiDropTally,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Result<GenerateContentRequest> {
    count_unmodeled_thinking_type(req);
    count_plaintext_reasoning(provider_id, req);
    log_dropped_cache_control(provider_id, req, tally);
    // `seed`, `presence_penalty` and `frequency_penalty` are translated onto
    // `generationConfig`; the remaining canonical sampling knobs have no
    // usable home here and are gated out of the provider_extras merge as
    // canonical keys, so log once at DEBUG naming those (an expected transform).
    crate::sampling_drop_guard::log_dropped_sampling_fields(
        provider_id,
        req,
        HONORED_SAMPLING_FIELDS,
    );
    note_dropped_system_parts(provider_id, req, tally);
    crate::tool_result_blocks::refuse_images_by_file_id(provider_id, &req.messages)?;
    let mut placement = SystemTurnPlacement::default();
    let contents = build_contents(provider_id, req, tally, &mut placement, fingerprint);
    // Built before the contents result is unwrapped, so a request whose
    // contents fail to translate still records the system strips it made.
    let system_instruction = build_system_instruction(req, &placement.lifted, fingerprint);
    let contents = contents?;
    declare_moved_system_turns(req, &placement.moved);
    let mut schema_budget = super::schema::SchemaBudget::default();
    let (tools, tool_config) = build_tools_and_config(provider_id, req, tally, &mut schema_budget)?;
    let generation_config = build_generation_config(provider_id, req, tally, &mut schema_budget)?;

    Ok(GenerateContentRequest {
        contents,
        system_instruction,
        tools,
        tool_config,
        generation_config,
    })
}

/// Cache-prefix surfaces carrying a caller `cache_control` marker that the
/// Gemini egress drops. Gemini uses implicit prefix caching (automatic, with
/// no caller-controllable breakpoint surface), so every supplied marker is
/// dropped -- this only names which surfaces carried one. Pure function of
/// `req`: no logging, no mutation, so the detection can be unit-tested
/// directly. Unlike the openai-responses egress, `system` is NOT excluded --
/// Gemini's system-instruction assembly drops the marker without its own log,
/// so reporting it here is the only breadcrumb the operator gets.
fn dropped_cache_surfaces(req: &ChatRequest) -> Vec<&'static str> {
    let mut surfaces: Vec<&'static str> = Vec::new();
    for bp in req.cache_breakpoints() {
        let name = match bp.position {
            BreakpointPosition::Tools => "tools",
            BreakpointPosition::System => "system",
            BreakpointPosition::Messages => "messages",
            BreakpointPosition::TopLevel => "top-level",
        };
        if !surfaces.contains(&name) {
            surfaces.push(name);
        }
    }
    surfaces
}

/// Emit one DEBUG naming every cache-prefix surface carrying a caller
/// `cache_control` marker that the Gemini egress drops. Matches the
/// openai-compat / openai-responses egress convention so an operator routing
/// cache-hinted traffic to a Gemini target sees the same breadcrumb on this
/// leg as on the others. Logs only the surface name(s) + a count: no message
/// content, no bodies, no secrets.
///
/// Cross-dialect translation lane: an Anthropic-shaped `cache_control`
/// breakpoint marker reaching the Gemini egress. Drop rather than forward --
/// Gemini's prefix caching is implicit and automatic, with no
/// caller-controllable breakpoint field anywhere in `GenerateContentRequest`
/// to translate the marker onto. Baked seed verdict: deletion-blocked pending
/// this lane's own wire evidence, not a permanent design decision.
/// TRANSLATION-DROP: lane=gemini class=cache_control_unsupported test=cache_control_drop_bumps_the_counter_once_per_request
fn log_dropped_cache_control(provider_id: &str, req: &ChatRequest, tally: &mut GeminiDropTally) {
    let surfaces = dropped_cache_surfaces(req);
    if surfaces.is_empty() {
        return;
    }
    tally.cache_control_unsupported = true;
    tracing::debug!(
        provider = %provider_id,
        dropped_surfaces = ?surfaces,
        dropped_count = surfaces.len(),
        "gemini egress: cache_control dropped (Gemini uses implicit prefix \
         caching, no breakpoint surface)"
    );
}

// ---------------------------------------------------------------------------
// System instruction
// ---------------------------------------------------------------------------

/// A system-role turn's text reaches `systemInstruction`, whose parts carry
/// text only; its images, documents and forward-compat parts are lost.
/// TRANSLATION-DROP: lane=gemini class=system_part_unrepresentable test=a_non_text_system_part_is_counted_on_the_gemini_lane
fn note_dropped_system_parts(provider_id: &str, req: &ChatRequest, tally: &mut GeminiDropTally) {
    if !crate::system_filter::carries_non_text_system_part(&req.messages) {
        return;
    }
    tally.system_part_unrepresentable = true;
    tracing::debug!(
        provider = %provider_id,
        "gemini egress: non-text parts of a system-role turn dropped; systemInstruction \
         carries text only"
    );
}

/// The instruction: the text of the leading run of system-role messages,
/// then of each later one `build_contents` could not place (`lifted_later`,
/// canonical indices), then the top-level system. A later system turn is an
/// instruction at its position and rides in the adjacent user content.
fn build_system_instruction(
    req: &ChatRequest,
    lifted_later: &[usize],
    fingerprint: &mut ClientFingerprintStripTally,
) -> Option<SystemInstruction> {
    // Collect system-role messages. Blank texts contribute nothing -- an
    // empty part in systemInstruction is meaningless and the other
    // Anthropic-shape egresses already drop it.
    //
    // The billing/attribution strip runs on BOTH system surfaces: Gemini is a
    // third-party upstream that must not receive the client fingerprint the
    // block carries, and a client can deliver it on either one.
    let mut message_withheld = false;
    let leading = &req.messages[..routectl_core::leading_system_turn_count(&req.messages)];
    let lifted: Vec<Message> = leading
        .iter()
        .chain(lifted_later.iter().filter_map(|&i| req.messages.get(i)))
        .cloned()
        .collect();
    let mut texts =
        crate::system_filter::system_role_texts_stripped(&lifted, &mut message_withheld);
    // Withheld by routectl, not by the wire: a `systemInstruction` part would
    // carry the text fine. One class and one tally across both sites, so a
    // request stripping on both surfaces is still one action. The pin names
    // the SINGLE-SOURCE test: a both-sources request sets the shared tally
    // from the sibling site too, so only a fingerprint on this surface alone
    // fails when this record is deleted.
    // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_a_system_role_message_is_withheld_from_gemini_and_counted
    if message_withheld {
        fingerprint.record();
        tracing::debug!(
            model = %sanitize_for_log(&req.model),
            "gemini egress: Claude Code billing/attribution block dropped from a \
             system-role message",
        );
    }

    // Lift top-level `system` field if present (Anthropic ingress path).
    // A blank canonical system (`"system": ""`, whitespace-only, or blocks
    // whose every text is blank) carries no instruction, so it contributes
    // nothing: Gemini would otherwise receive a systemInstruction holding an
    // empty text part.
    use routectl_core::SystemContent;
    let mut system_withheld = false;
    let filtered_system = req
        .system
        .as_ref()
        .filter(|s| !s.is_blank())
        .and_then(|s| crate::system_filter::strip_billing_attribution(s, &mut system_withheld));
    // The second site of the one policy action above, sharing its tally.
    // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_the_top_level_system_is_withheld_from_gemini_and_counted
    if system_withheld {
        fingerprint.record();
        tracing::debug!(
            model = %sanitize_for_log(&req.model),
            "gemini egress: Claude Code billing/attribution system block dropped",
        );
    }
    if let Some(system) = filtered_system {
        match system {
            SystemContent::Text(t) => texts.push(t),
            SystemContent::Blocks(blocks) => {
                for block in blocks {
                    if !block.text.trim().is_empty() {
                        texts.push(block.text);
                    }
                }
            }
        }
    }

    if texts.is_empty() {
        return None;
    }
    Some(SystemInstruction {
        parts: texts.into_iter().map(text_part).collect(),
    })
}

// ---------------------------------------------------------------------------
// Contents array
// ---------------------------------------------------------------------------

fn build_contents(
    provider_id: &str,
    req: &ChatRequest,
    tally: &mut GeminiDropTally,
    placement: &mut SystemTurnPlacement,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Result<Vec<Content>> {
    let mut contents: Vec<Content> = Vec::new();
    let mut tool_name_by_id: HashMap<String, String> = HashMap::new();
    let leading = routectl_core::leading_system_turn_count(&req.messages);

    for (index, msg) in req.messages.iter().enumerate() {
        match &msg.role {
            // TRANSLATION-DROP: structural -- the leading run's text reaches the wire via `build_system_instruction`, and any non-text part is counted there; a second copy in `contents` would duplicate it
            Role::System if index < leading => {}
            Role::System => {
                place_later_turn(placement, &mut contents, index, msg, fingerprint);
            }
            Role::User => {
                let parts = content_to_parts(provider_id, &msg.content, &tool_name_by_id, tally)?;
                if !parts.is_empty() {
                    placement.push_user(&mut contents, parts);
                }
            }
            Role::Assistant => {
                index_tool_call_names(msg, &mut tool_name_by_id);
                // Reasoning replay: Gemini-origin thinking is echoed back
                // as thought parts (carrying the thoughtSignature) ahead of
                // the visible output, so the model can continue its prior
                // chain-of-thought. Foreign-provider reasoning is skipped.
                let mut parts = reasoning_details_to_thought_parts(&msg.reasoning_details, tally);
                // A functionCall can reach this turn from either tool-call
                // shape: an Anthropic-canonical `ToolUse` content-part (handled
                // in `content_to_parts`) or the OpenAI-shape `tool_calls` array.
                parts.extend(content_to_parts(
                    provider_id,
                    &msg.content,
                    &tool_name_by_id,
                    tally,
                )?);
                if let Some(tool_calls_raw) = &msg.tool_calls {
                    for tc in tool_calls_raw {
                        if let Some(p) = tool_call_to_function_call_part(provider_id, tc, tally)? {
                            parts.push(p);
                        }
                    }
                }
                inject_skip_signature_sentinel(&req.model, &mut parts);
                if !parts.is_empty() {
                    placement.push_peer(&mut contents, parts);
                }
            }
            Role::Tool => {
                // Tool results come back as a user-turn functionResponse.
                // Gemini does not have a separate "tool" role -- the
                // tool result is a user turn carrying functionResponse parts.
                // Gemini correlates functionResponse -> functionCall BY NAME,
                // but OpenAI tool-role / Anthropic tool_result messages carry
                // only a correlation id, not the tool name. Recover the name
                // from the prior assistant tool call keyed on that id.
                let tool_name = recover_tool_name(
                    provider_id,
                    msg.tool_call_id.as_deref(),
                    &tool_name_by_id,
                    msg.name.as_deref(),
                );
                let response_content = match &msg.content {
                    MessageContent::Text(t) => {
                        serde_json::json!({"content": t})
                    }
                    MessageContent::Parts(parts) => {
                        serde_json::json!({"content": tool_turn_text(provider_id, parts, tally)})
                    }
                    MessageContent::Null => serde_json::json!({}),
                };
                placement.push_user(
                    &mut contents,
                    vec![function_response_part(FunctionResponsePart {
                        name: tool_name,
                        response: response_content,
                    })],
                );
            }
            // Gemini's role vocabulary is closed and has no equivalent for
            // an unrecognized role, so it forwards as the closest legal
            // role -- "user", the same treatment `Role::Tool` gets above --
            // with one DEBUG naming the dropped tag rather than a silent
            // coercion. This is a forward-compat seed: not yet eligible for
            // removal until real unrecognized-role traffic is observed.
            Role::Other(tag) => {
                tracing::debug!(
                    provider = provider_id,
                    role = %sanitize_for_log(tag),
                    "gemini egress: unrecognized message role forwarded as user"
                );
                let Some(msg) = withhold_developer_billing_block(provider_id, msg, fingerprint)
                else {
                    continue;
                };
                let parts = content_to_parts(provider_id, &msg.content, &tool_name_by_id, tally)?;
                if !parts.is_empty() {
                    placement.push_user(&mut contents, parts);
                }
            }
        }
    }
    placement.finish(&mut contents);

    Ok(contents)
}

/// Where each later system turn of one request went (see
/// `crate::later_turn_placement`). Gemini has no in-message system role, so
/// a later turn's text rides as text parts in the adjacent user content,
/// after any `functionResponse` parts that open it. A turn that cannot be
/// placed is left in `lifted` for `build_system_instruction`.
type SystemTurnPlacement = LaterTurnPlacement<Content>;

impl TurnShape for Content {
    type Block = Part;
    const USER: &'static str = "user";
    const PEER: &'static str = "model";

    fn role(&self) -> &str {
        &self.role
    }

    fn blocks_mut(&mut self) -> &mut Vec<Part> {
        &mut self.parts
    }

    fn calls_tool(&self) -> bool {
        self.parts.iter().any(|p| p.function_call.is_some())
    }

    fn opens_tool_answer(part: &Part) -> bool {
        part.function_response.is_some()
    }

    fn append(out: &mut Vec<Self>, role: &'static str, parts: Vec<Part>) {
        out.push(Self {
            role: role.into(),
            parts,
        });
    }
}

/// Place the later system turn `msg` at canonical `index`.
fn place_later_turn(
    placement: &mut SystemTurnPlacement,
    contents: &mut [Content],
    index: usize,
    msg: &Message,
    fingerprint: &mut ClientFingerprintStripTally,
) {
    let (texts, whole) = later_turn_texts(msg, fingerprint);
    if texts.is_empty() {
        // TRANSLATION-DROP: structural -- a later system turn with no text left after the billing strip has nothing to place; the strip and any non-text part are counted at their own sites
        return;
    }
    let parts = texts.into_iter().map(text_part).collect();
    placement.place_blocks(contents, index, parts, whole);
}

/// A later system turn's text parts with the billing/attribution block
/// withheld, and whether every part of the turn reaches the wire (plain text
/// only, nothing withheld, and no cache marker, which Gemini cannot carry;
/// its loss is counted by `log_dropped_cache_control`). Withheld by routectl, not by the wire: a user
/// text part would carry the block fine, and this upstream must not receive
/// the client fingerprint. One more site of the lane's one policy action,
/// sharing its tally.
/// TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_a_later_system_turn_is_withheld_from_gemini_and_counted
fn later_turn_texts(
    msg: &Message,
    fingerprint: &mut ClientFingerprintStripTally,
) -> (Vec<String>, bool) {
    let mut withheld = false;
    let texts =
        crate::system_filter::system_role_texts_stripped(std::slice::from_ref(msg), &mut withheld);
    if withheld {
        fingerprint.record();
        tracing::debug!(
            "gemini egress: Claude Code billing/attribution block dropped from a later \
             system-role turn",
        );
    }
    let whole = !texts.is_empty() && GEMINI_WHOLE_MOVE.moves_whole(msg, withheld);
    (texts, whole)
}

/// Gemini has no slot for a cache marker, so a marked text part makes the
/// turn partial; a citation on a text part does not.
const GEMINI_WHOLE_MOVE: WholeMoveRule = WholeMoveRule {
    carries_cache_marker: false,
    citation_is_partial: false,
};

/// Declare each later system turn whose whole content moved into a user
/// content removed at the client's own message index. A turn whose client
/// index cannot be resolved is left undeclared, so the difference stays
/// visible.
fn declare_moved_system_turns(req: &ChatRequest, moved: &[usize]) {
    let Some(tap) = crate::wire_declare::tap(req) else {
        return;
    };
    for &index in moved {
        if let Some(client) = crate::wire_declare::client_message_index(req, index) {
            crate::wire_declare::declare(
                tap,
                routectl_core::wire_check::EditSite::SystemMessageLift,
                format!("/messages/{client}"),
                routectl_core::wire_check::EditKind::Remove,
            );
        }
    }
}

/// `msg` with the billing/attribution block withheld when it is a `developer`
/// turn, which carries system authority, or `None` when nothing is left of it.
/// Withheld by routectl, not by the wire: the coerced user turn would carry
/// the text fine, and this upstream must not receive the client fingerprint.
/// One more site of the lane's one policy action, sharing its tally.
/// TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_a_developer_turn_is_withheld_from_gemini_and_counted
fn withhold_developer_billing_block<'m>(
    provider_id: &str,
    msg: &'m Message,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Option<std::borrow::Cow<'m, Message>> {
    if !crate::system_filter::system_message_carries_billing_block(msg) {
        return Some(std::borrow::Cow::Borrowed(msg));
    }
    fingerprint.record();
    tracing::debug!(
        provider = %provider_id,
        "gemini egress: Claude Code billing/attribution block dropped from a developer-role \
         message",
    );
    crate::system_filter::without_billing_attribution(msg).map(std::borrow::Cow::Owned)
}

/// Record an assistant turn's tool calls in the `correlation-id -> tool-name`
/// index. Gemini keys `functionResponse` on the tool NAME, but cross-dialect
/// tool loops (OpenAI tool-role, Anthropic tool_result) carry only the
/// correlation id on the result message. Both assistant tool-call shapes are
/// indexed: the OpenAI `tool_calls` array (`{id, function:{name}}`) and
/// Anthropic `tool_use` content blocks (`{id, name}`). Clients reuse ids
/// across turns, so a later call overwrites an earlier one: a result then
/// resolves to the nearest preceding call with its id.
fn index_tool_call_names(msg: &Message, index: &mut HashMap<String, String>) {
    if let Some(tool_calls) = &msg.tool_calls {
        for tc in tool_calls {
            let id = tc.get("id").and_then(Value::as_str);
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str);
            if let (Some(id), Some(name)) = (id, name)
                && !id.is_empty()
                && !name.is_empty()
            {
                index.insert(id.to_string(), name.to_string());
            }
        }
    }
    if let MessageContent::Parts(parts) = &msg.content {
        for part in parts {
            if let ContentPart::Known(KnownContentPart::ToolUse { id, name, .. }) = part
                && !id.is_empty()
                && !name.is_empty()
            {
                index.insert(id.clone(), name.clone());
            }
        }
    }
}

/// Resolve the Gemini `functionResponse.name` for a tool-result message.
/// Prefer a name recovered from the prior tool call keyed on the correlation
/// id; fall back to any name the ingress carried; last, an empty name with a
/// WARN (Gemini cannot correlate a nameless functionResponse).
fn recover_tool_name(
    provider_id: &str,
    correlation_id: Option<&str>,
    tool_name_by_id: &HashMap<String, String>,
    carried_name: Option<&str>,
) -> String {
    if let Some(id) = correlation_id
        && let Some(name) = tool_name_by_id.get(id)
    {
        return name.clone();
    }
    if let Some(name) = carried_name.filter(|n| !n.is_empty()) {
        return name.to_string();
    }
    tracing::warn!(
        provider = %provider_id,
        correlation_id = %sanitize_for_log(correlation_id.unwrap_or_default()),
        "gemini: could not recover tool name for functionResponse; Gemini may fail to correlate"
    );
    String::new()
}

fn content_to_parts(
    provider_id: &str,
    content: &MessageContent,
    tool_name_by_id: &HashMap<String, String>,
    tally: &mut GeminiDropTally,
) -> Result<Vec<Part>> {
    match content {
        MessageContent::Text(t) => {
            if t.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![text_part(t.clone())])
            }
        }
        MessageContent::Parts(parts) => {
            let mut out = Vec::new();
            for p in parts {
                if let Some(part) = content_part_to_part(provider_id, p, tool_name_by_id, tally)? {
                    out.push(part);
                }
            }
            Ok(out)
        }
        MessageContent::Null => Ok(Vec::new()),
    }
}

/// Cross-dialect translation lane: an Anthropic-shaped `RedactedThinking`
/// block reaching the Gemini egress. Drop rather than forward -- Gemini's
/// `Part` has no redacted-thinking slot, unlike the Converse egress, which
/// carries the identical opaque payload verbatim in its own `redactedContent`
/// field. This is a baked seed verdict: deletion-blocked pending per-lane
/// wire evidence, not a permanent design decision to leave uninstrumented.
/// TRANSLATION-DROP: lane=gemini class=redacted_thinking_unsupported test=redacted_thinking_drop_bumps_the_counter_once_per_request
fn drop_redacted_thinking(provider_id: &str, tally: &mut GeminiDropTally) -> Result<Option<Part>> {
    tally.redacted_thinking_unsupported = true;
    tracing::debug!(
        provider = %provider_id,
        "gemini: dropping redacted-thinking part (no wire slot on this egress)"
    );
    Ok(None)
}

fn content_part_to_part(
    provider_id: &str,
    part: &ContentPart,
    tool_name_by_id: &HashMap<String, String>,
    tally: &mut GeminiDropTally,
) -> Result<Option<Part>> {
    match part {
        ContentPart::Known(known) => match known {
            KnownContentPart::Text { text, .. } => Ok(Some(text_part(text.clone()))),
            KnownContentPart::Image { source, .. } => {
                // Anthropic image source: only {type:"base64", media_type,
                // data} carries inline bytes we can map to inlineData. A
                // {type:"url"} source (which the Anthropic ingress accepts
                // verbatim) has no bytes at all -- dropping it with a WARN
                // beats emitting an inlineData that claims a media type it
                // has no payload for. Mirrors the Converse egress
                // (`bedrock::converse::messages::translate_image_source`).
                //
                // Cross-dialect translation lane: an Anthropic-shaped image
                // block reaching the Gemini egress. Baked seed verdict:
                // deletion-blocked pending this lane's own wire evidence.
                // TRANSLATION-DROP: lane=gemini class=image_source_no_inline_bytes test=image_source_drop_bumps_the_counter_once_per_request
                let kind = source.get("type").and_then(Value::as_str);
                if kind != Some("base64") {
                    tally.image_source_no_inline_bytes = true;
                    tracing::warn!(
                        provider = %provider_id,
                        source_type = %sanitize_for_log(kind.unwrap_or("<missing>")),
                        "gemini: dropping non-base64 image source"
                    );
                    return Ok(None);
                }
                let data = source
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if data.is_empty() {
                    tally.image_source_no_inline_bytes = true;
                    tracing::warn!(
                        provider = %provider_id,
                        "gemini: dropping base64 image source with empty data"
                    );
                    return Ok(None);
                }
                let mime = source
                    .get("media_type")
                    .and_then(Value::as_str)
                    .unwrap_or("image/jpeg");
                Ok(Some(inline_data_part(InlineData {
                    mime_type: mime.to_string(),
                    data: data.to_string(),
                })))
            }
            KnownContentPart::ImageUrl { image_url, .. } => {
                // OpenAI image_url: {url} -- Gemini inlineData needs base64.
                let url = image_url
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // URI schemes are case-insensitive (RFC 3986 sec 3.1), so
                // `DATA:` is the same scheme as `data:`. Matching only the
                // lowercase spelling would send a legal mixed-case data URI
                // down the text fall-through -- the exact billed-as-prose
                // failure this guard exists to prevent. Compared as bytes:
                // byte 5 of client text need not be a char boundary.
                if url
                    .as_bytes()
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
                {
                    // A data: URI must never reach the text fall-through:
                    // the whole base64 payload would ship upstream as prose,
                    // billed as input text, with no image and no diagnostic.
                    // Unparseable -> drop with a WARN.
                    //
                    // Cross-dialect translation lane: an OpenAI-shaped
                    // `image_url` block reaching the Gemini egress. Baked seed
                    // verdict: deletion-blocked pending this lane's own wire
                    // evidence.
                    // TRANSLATION-DROP: lane=gemini class=image_url_data_uri_unparseable test=image_url_data_uri_drop_bumps_the_counter_once_per_request
                    let Some(inline) = data_uri_inline_data(url) else {
                        tally.image_url_data_uri_unparseable = true;
                        tracing::warn!(
                            provider = %provider_id,
                            "gemini: dropping data: image_url that is not a supported base64 image URI"
                        );
                        return Ok(None);
                    };
                    return Ok(Some(inline_data_part(inline)));
                }
                // Non-data URL (https://, gs://): Gemini does not accept
                // arbitrary remote URLs in inlineData, so pass the URL along
                // as text -- a deliberate best-effort passthrough, unlike the
                // data: case there is no payload being smuggled.
                Ok(Some(text_part(url.to_string())))
            }
            KnownContentPart::ToolUse {
                id: _, name, input, ..
            } => {
                // Assistant ToolUse block -> functionCall part.
                Ok(Some(function_call_part(FunctionCallPart {
                    name: name.clone(),
                    args: input.clone(),
                })))
            }
            KnownContentPart::ToolResult {
                content,
                tool_use_id,
                ..
            } => {
                // ToolResult in a parts array -> functionResponse. Gemini
                // correlates by name, which the block does not carry; recover
                // it from the prior tool call keyed on tool_use_id.
                let name = recover_tool_name(
                    provider_id,
                    Some(tool_use_id.as_str()),
                    tool_name_by_id,
                    None,
                );
                Ok(Some(function_response_part(FunctionResponsePart {
                    name,
                    response: tool_result_response(provider_id, content, tally),
                })))
            }
            KnownContentPart::Thinking {
                thinking,
                signature,
                extras: _,
            } => {
                // Assistant reasoning replayed back as a thought part so
                // the model can continue its chain-of-thought. The
                // signature is Gemini's `thoughtSignature` from a prior
                // turn (when this reasoning originated from Gemini).
                Ok(Some(thought_part(thinking.clone(), signature.clone())))
            }
            KnownContentPart::RedactedThinking { .. } => drop_redacted_thinking(provider_id, tally),
            KnownContentPart::File { file, .. } => {
                // Canonical `file` IS the inner OpenAI object
                // (`{filename, file_data}` or `{file_id}`), matching how
                // `anthropic_api::parts::parse_file_document_source` and
                // `bedrock::converse::messages::file_data_to_document_source`
                // read it. Only the base64 `file_data` form carries bytes;
                // the `file_id` reference form and any non-base64-data-URI
                // `file_data` are dropped with a WARN rather than emitted as
                // a part whose payload Gemini cannot decode.
                //
                // Cross-dialect translation lane: an OpenAI-shaped `file`
                // block reaching the Gemini egress. A `file_id` names an
                // upload in the OpenAI Files namespace, which Gemini cannot
                // resolve, and Gemini's `Part` has no
                // reference-by-id member to forward it into. Baked seed
                // verdict: deletion-blocked pending this lane's own wire
                // evidence.
                // TRANSLATION-DROP: lane=gemini class=file_no_inline_bytes test=file_no_inline_bytes_drop_bumps_the_counter_once_per_request
                let file_data = file.get("file_data").and_then(Value::as_str);
                let Some((media_type, b64)) = file_data.and_then(split_base64_data_uri) else {
                    tally.file_no_inline_bytes = true;
                    tracing::warn!(
                        provider = %provider_id,
                        has_file_data = file_data.is_some(),
                        "gemini: dropping file part with no inline base64 file_data"
                    );
                    return Ok(None);
                };
                // RFC 2397 permits omitting the media type; only then does
                // the filename extension get a say.
                let mime_type = if media_type.is_empty() {
                    let filename = file
                        .get("filename")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    mime_from_filename(filename).to_string()
                } else {
                    media_type
                };
                Ok(Some(inline_data_part(InlineData {
                    mime_type,
                    data: b64.to_string(),
                })))
            }
            KnownContentPart::Document { source, .. } => {
                // Anthropic document: a text source forwards as text; only a
                // base64 source carries bytes for inlineData. A url source
                // (which the Anthropic ingress accepts verbatim) has none --
                // dropping it with a WARN beats emitting a zero-byte PDF.
                // Mirrors the `Image` arm above.
                //
                // Cross-dialect translation lane: an Anthropic-shaped
                // `document` block reaching the Gemini egress. Baked seed
                // verdict: deletion-blocked pending this lane's own wire
                // evidence.
                // TRANSLATION-DROP: lane=gemini class=document_source_no_inline_bytes test=document_source_drop_bumps_the_counter_once_per_request
                if let Some(t) = source.get("text").and_then(Value::as_str) {
                    return Ok(Some(text_part(t.to_string())));
                }
                let kind = source.get("type").and_then(Value::as_str);
                if kind != Some("base64") {
                    tally.document_source_no_inline_bytes = true;
                    tracing::warn!(
                        provider = %provider_id,
                        source_type = %sanitize_for_log(kind.unwrap_or("<missing>")),
                        "gemini: dropping non-base64 document source"
                    );
                    return Ok(None);
                }
                let data = source
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if data.is_empty() {
                    tally.document_source_no_inline_bytes = true;
                    tracing::warn!(
                        provider = %provider_id,
                        "gemini: dropping base64 document source with empty data"
                    );
                    return Ok(None);
                }
                let mime = source
                    .get("media_type")
                    .and_then(Value::as_str)
                    .unwrap_or("application/pdf");
                Ok(Some(inline_data_part(InlineData {
                    mime_type: mime.to_string(),
                    data: data.to_string(),
                })))
            }
        },
        ContentPart::Other {
            type_tag, extras, ..
        } => {
            // Unknown block type: log and skip to keep the request valid.
            //
            // Cross-dialect translation lane: any block whose `type` tag the
            // canonical schema does not model, reaching the Gemini egress.
            // Drop rather than forward -- `Part` is a closed oneof with no
            // passthrough member, so an unmodeled block has no field to land
            // in, and stringifying it would bill the caller for prose the
            // model reads as literal JSON. DEBUG rather than WARN: an
            // unrecognized tag is expected background traffic from newer
            // clients rather than a defect being tracked to a fix. Baked seed
            // verdict: deletion-blocked pending this lane's own wire evidence.
            // TRANSLATION-DROP: lane=gemini class=unknown_content_block_unrepresentable test=unknown_content_block_drop_bumps_the_counter_once_per_request
            tally.unknown_content_block_unrepresentable = true;
            tracing::debug!(
                provider = %provider_id,
                type_tag = %sanitize_for_log(type_tag),
                "gemini: skipping unknown content block type"
            );
            let _ = extras;
            Ok(None)
        }
    }
}

/// The text a canonical tool turn's `functionResponse` carries: its text
/// parts joined by newlines, with the media placeholder where a media part
/// sat. Other non-text parts carry nothing into the response.
fn tool_turn_text(provider_id: &str, parts: &[ContentPart], tally: &mut GeminiDropTally) -> String {
    let mut texts: Vec<String> = Vec::with_capacity(parts.len());
    for part in parts {
        match part {
            ContentPart::Known(KnownContentPart::Text { text, .. }) => texts.push(text.clone()),
            media if is_media_part(media) => {
                texts.push(drop_tool_result_media(provider_id, media.type_tag(), tally).into());
            }
            _ => {}
        }
    }
    texts.join("\n")
}

/// Whether a canonical part is an image or file, or holds inline media.
fn is_media_part(part: &ContentPart) -> bool {
    match part {
        ContentPart::Known(
            KnownContentPart::Image { .. }
            | KnownContentPart::ImageUrl { .. }
            | KnownContentPart::File { .. }
            | KnownContentPart::Document { .. },
        ) => true,
        ContentPart::Other { extras, .. } => extras
            .values()
            .any(crate::tool_result_blocks::carries_inline_media),
        ContentPart::Known(_) => false,
    }
}

/// An Anthropic-shape `tool_result.content` as the `functionResponse`
/// carries it: verbatim, except that each element holding inline media is
/// replaced by a text block naming the omission, and a bare object holding
/// media by the placeholder string. A url image reference carries no bytes
/// and stays, and so does content that is one string: that is the text the
/// tool wrote, as every other lane sends it.
fn tool_result_response(provider_id: &str, content: &Value, tally: &mut GeminiDropTally) -> Value {
    let block_type = |v: &Value| {
        v.get("type")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default()
    };
    match content {
        Value::Array(blocks) => Value::Array(
            blocks
                .iter()
                .map(|block| {
                    if crate::tool_result_blocks::carries_inline_media(block) {
                        let text = drop_tool_result_media(provider_id, &block_type(block), tally);
                        serde_json::json!({"type": "text", "text": text})
                    } else {
                        block.clone()
                    }
                })
                .collect(),
        ),
        Value::String(_) => content.clone(),
        other if crate::tool_result_blocks::carries_inline_media(other) => {
            Value::String(drop_tool_result_media(provider_id, &block_type(other), tally).into())
        }
        other => other.clone(),
    }
}

/// Drop one piece of tool-result media and return the placeholder text
/// that keeps its position. `functionResponse` is structured data the
/// model reads as text, so bytes placed there would bill as prose and carry
/// no image; the `parts` member that can hold media is limited to newer
/// models and has no wire evidence on this egress yet.
/// TRANSLATION-DROP: lane=gemini class=tool_result_media_unrepresentable test=tool_result_media_drops_with_a_placeholder_and_one_count
fn drop_tool_result_media(
    provider_id: &str,
    block_type: &str,
    tally: &mut GeminiDropTally,
) -> &'static str {
    tally.tool_result_media_unrepresentable = true;
    tracing::warn!(
        provider = %provider_id,
        block_type = %sanitize_for_log(block_type),
        "gemini: dropping tool result media; a placeholder keeps its position"
    );
    crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER
}

/// Convert an OpenAI-shape tool_call JSON value to a `functionCall` Part.
///
/// The canonical `Message.tool_calls` field carries `Vec<Value>` in the
/// OpenAI shape: `{id, type:"function", function:{name, arguments}}`.
///
/// Cross-dialect translation lane: an OpenAI-shaped `tool_calls` entry
/// reaching the Gemini egress. A value with no `function` object carries no
/// name and no arguments, and Gemini's `functionCall` requires a name to
/// correlate the later `functionResponse` -- so drop rather than forward an
/// unnamed call the model can neither identify nor answer. DEBUG rather than
/// WARN: a malformed entry is a client-shape problem, not a routectl
/// translation defect. Baked seed verdict: deletion-blocked pending this
/// lane's own wire evidence.
/// TRANSLATION-DROP: lane=gemini class=tool_call_no_function_object test=tool_call_without_function_drop_bumps_the_counter_once_per_request
fn tool_call_to_function_call_part(
    provider_id: &str,
    tc: &Value,
    tally: &mut GeminiDropTally,
) -> Result<Option<Part>> {
    let func = if let Some(f) = tc.get("function") {
        f
    } else {
        tally.tool_call_no_function_object = true;
        tracing::debug!(
            provider = %provider_id,
            "gemini: tool_call missing 'function' field; skipping"
        );
        return Ok(None);
    };
    let name = func
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    // `arguments` is a JSON string in the OpenAI shape; parse it into an object.
    let args_str = func
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    let args: Value = serde_json::from_str(args_str).unwrap_or_else(|_| {
        tracing::debug!(
            provider = %provider_id,
            fn_name = %sanitize_for_log(&name),
            "gemini: could not parse tool_call arguments as JSON; using empty object"
        );
        serde_json::json!({})
    });
    // A native-Gemini tool turn round-trips a real thoughtSignature that the
    // response translator captured directly onto the tool_call value. Preserve
    // it verbatim so replay continues the model's chain-of-thought; foreign
    // history has none, and the caller may inject the skip-validation sentinel.
    let thought_signature = tc
        .get("thought_signature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(std::string::ToString::to_string);
    let mut part = function_call_part(FunctionCallPart { name, args });
    part.thought_signature = thought_signature;
    Ok(Some(part))
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// Sentinel `thoughtSignature` that tells Gemini-3+ to skip signature
/// validation on a replayed `functionCall` whose tool history originated from a
/// non-Gemini provider (no genuine signature to preserve). Byte-identical to
/// the value the tensorzero and adk-python gateways inject.
const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";

/// Inject the skip-validation sentinel onto the FIRST `functionCall` part of a
/// replayed model turn when the target is Gemini-3+ and that part carries no
/// genuine captured signature.
///
/// Gemini-3+ validates a `thoughtSignature` on every replayed `functionCall`.
/// Native-Gemini history carries a real signature (captured by the response
/// translator onto the tool_call it round-trips); foreign history -- whether it
/// arrived as an OpenAI-shape `tool_calls` array or an Anthropic-canonical
/// `ToolUse` content-part -- carries none, so a single sentinel on the first
/// functionCall of the turn lets Gemini accept the unsigned foreign call.
/// Parallel calls after the first do not need it. Gemini-2 must NOT get the
/// sentinel -- a synthetic signature there opens a new reject path. Operates on
/// the fully-assembled parts so BOTH tool-call sources are covered by one pass.
fn inject_skip_signature_sentinel(model: &str, parts: &mut [Part]) {
    if gemini_generation(model).is_none_or(|g| g < THINKING_LEVEL_MIN_GENERATION) {
        return;
    }
    if let Some(first_fc) = parts.iter_mut().find(|p| p.function_call.is_some())
        && first_fc.thought_signature.is_none()
    {
        first_fc.thought_signature = Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR.to_string());
    }
}

/// The function name an unmodeled tool declares, or `""`: the only thing a
/// Gemini declaration can be built from.
fn unmodeled_tool_name(tool: &Value) -> &str {
    tool.get("name").and_then(Value::as_str).unwrap_or_default()
}

/// Whether a Gemini body carries a declaration for `td`.
pub fn carries_tool(td: &ToolDef) -> bool {
    match td {
        ToolDef::Custom(_) => true,
        ToolDef::Other(v) => {
            !holds_freeform_tool(v)
                && !is_hosted_search_tool(v)
                && !unmodeled_tool_name(v).is_empty()
        }
    }
}

/// Note and log this request's freeform tools: a function declaration takes
/// JSON arguments and has no member for a grammar, so none is sent.
/// TRANSLATION-DROP: lane=gemini class=freeform_tool_unrepresentable test=a_gemini_freeform_withhold_counts_once
fn note_freeform_loss(
    provider_id: &str,
    req: &ChatRequest,
    tally: &mut GeminiDropTally,
) -> FreeformLoss {
    let loss = FreeformLoss::of(req, !forbids_calls(req), carries_tool);
    let reported = loss.reported(req);
    tally.freeform_tool_unrepresentable = reported.any();
    crate::withheld_capability::warn_freeform_loss(provider_id, reported);
    loss
}

/// Whether the client forbade tool calls, which [`build_tool_config`] turns
/// into `NONE`.
fn forbids_calls(req: &ChatRequest) -> bool {
    choice_forbids_calls(req.tool_choice.as_ref())
}

/// The function names the client's list of allowed tools leaves callable, each
/// once.
fn allowed_names<'t>(list: &AllowedTools<'_>, tools: &'t [ToolDef]) -> Vec<&'t str> {
    let mut names: Vec<&str> = Vec::new();
    for td in list.allowed(tools).filter(|td| carries_tool(td)) {
        let name = match td {
            ToolDef::Custom(c) => c.name.as_str(),
            ToolDef::Other(v) => unmodeled_tool_name(v),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Note, log and declare a list of allowed tools this body does not carry as
/// one: Gemini takes the names only beside a demand for a call.
/// TRANSLATION-DROP: lane=gemini class=tool_choice_shape_unrepresentable test=gemini_gets_the_names_a_required_list_allows
fn note_list_loss(provider_id: &str, req: &ChatRequest, tally: &mut GeminiDropTally) {
    let Some(list) = req.tool_choice.as_ref().and_then(AllowedTools::of) else {
        return;
    };
    let tools = req.tools.as_deref().unwrap_or_default();
    if list.is_required() && !allowed_names(&list, tools).is_empty() {
        return;
    }
    tally.tool_choice_shape_unrepresentable = true;
    tracing::debug!(
        provider = %provider_id,
        "gemini egress: dropping a list of allowed tools; it is taken only with a demand for a \
         call to one that is sent",
    );
    if let Some(tap) = crate::wire_declare::tap(req) {
        let is_removed = !list.is_well_formed() || !tools.iter().any(carries_tool);
        let kind = if is_removed {
            EditKind::Remove
        } else {
            EditKind::Rewrite
        };
        crate::wire_declare::declare(tap, EditSite::DialectFieldStrip, "/tool_choice", kind);
    }
}

/// Whether the Gemini body leaves out `req.tool_choice` because it names a
/// freeform tool, demands a call and no declaration is sent, or is a list that
/// demands a call and allows none of them.
pub fn withholds_choice(req: &ChatRequest) -> bool {
    let tools = req.tools.as_deref().unwrap_or_default();
    let list = req.tool_choice.as_ref().and_then(AllowedTools::of);
    if list.is_some_and(|list| list.is_required() && allowed_names(&list, tools).is_empty()) {
        return true;
    }
    choice_names_left_out_freeform(req, carries_tool)
        || demands_a_call_without_tools(req, carries_tool)
}

fn build_tools_and_config(
    provider_id: &str,
    req: &ChatRequest,
    tally: &mut GeminiDropTally,
    budget: &mut SchemaBudget,
) -> Result<(Option<Vec<GeminiTool>>, Option<ToolConfig>)> {
    let freeform = note_freeform_loss(provider_id, req, tally);
    note_list_loss(provider_id, req, tally);
    let tool_defs = match &req.tools {
        Some(t) if !t.is_empty() => t,
        _ => return Ok((None, None)),
    };

    let mut declarations: Vec<FunctionDeclaration> = Vec::new();
    for def in tool_defs {
        match def {
            ToolDef::Custom(custom) => {
                let parameters = custom
                    .declared_parameters()
                    .map(|schema| {
                        clean_caller_schema(provider_id, SCHEMA_SURFACE_TOOL, schema, tally, budget)
                    })
                    .transpose()?;
                declarations.push(FunctionDeclaration {
                    name: custom.name.clone(),
                    description: custom.description.clone(),
                    parameters,
                });
            }
            ToolDef::Other(v) if holds_freeform_tool(v) => {}
            // A search the provider runs. Declared by its `name`, it would be a
            // function the client never offered and cannot answer.
            // TRANSLATION-DROP: lane=gemini class=hosted_web_search_unrepresentable test=a_gemini_hosted_web_search_withhold_counts_once
            ToolDef::Other(v) if is_hosted_search_tool(v) => {
                tally.hosted_web_search_unrepresentable = true;
                tracing::debug!(
                    provider = %provider_id,
                    "gemini egress: hosted web search tool withheld; this format has no form \
                     for it",
                );
            }
            ToolDef::Other(v) => {
                // An unmodeled kind with a top-level `name` becomes a
                // declaration from its top-level members; a Chat function
                // never reaches here (it parses to `Custom`).
                let name = unmodeled_tool_name(v);
                // Cross-dialect translation lane: an OpenAI-shaped hosted-tool
                // declaration reaching the Gemini egress. Gemini's
                // `functionDeclarations` models only caller-executed functions
                // -- there is no member for a provider-hosted tool, and no
                // name to build one from. Drop rather than forward: Gemini
                // rejects an unknown tool shape outright, and an empty-named
                // declaration is worse still, a tool the model can call and
                // nothing can answer. Baked seed verdict: deletion-blocked
                // pending this lane's own wire evidence.
                // TRANSLATION-DROP: lane=gemini class=tool_def_unnamed test=unnamed_tool_def_drop_bumps_the_counter_once_per_request
                if name.is_empty() {
                    // Hosted / unknown tool shape (file_search,
                    // codex namespaces) carries no usable function name. Gemini
                    // rejects unknown tool shapes, so forwarding verbatim would
                    // turn a silent drop into a loud 400; an empty-named
                    // declaration is a silently broken tool the model may call.
                    // Skip with a structured WARN, mirroring openai-compat.
                    let kind = v.get("type").and_then(Value::as_str).unwrap_or("unknown");
                    tally.tool_def_unnamed = true;
                    tracing::warn!(
                        provider = %provider_id,
                        tool_type = %sanitize_for_log(kind),
                        "gemini: skipping tool def with no usable function name; \
                         hosted / unknown tool shapes are not representable"
                    );
                    continue;
                }
                let description = v
                    .get("description")
                    .and_then(Value::as_str)
                    .map(std::string::ToString::to_string);
                let parameters = v
                    .get("parameters")
                    .map(|p| {
                        clean_caller_schema(provider_id, SCHEMA_SURFACE_TOOL, p, tally, budget)
                    })
                    .transpose()?;
                declarations.push(FunctionDeclaration {
                    name: name.to_string(),
                    description,
                    parameters,
                });
            }
        }
    }

    // A canonical `tool_choice` on a request whose every tool declaration was
    // itself dropped has nowhere to land: Gemini rejects a `toolConfig` that
    // names no `functionDeclarations`, so dropping the forcing keeps the rest
    // of the request working where forwarding would fail it outright. Not
    // separately counted -- the declaration drop that emptied the list is
    // already counted as `tool_def_unnamed`, or for freeform and search tools
    // under their own classes, and counting the consequence again
    // would double-report one loss.
    if declarations.is_empty() {
        // No usable declarations survive (e.g. every ToolDef was a nameless
        // hosted-tool shape). Emitting a `toolConfig` with no `tools` makes
        // Gemini reject the request ("Function calling config is set without
        // function_declarations"), so omit BOTH. Warn only when a tool_choice
        // was set, since that is the intent being dropped.
        if req.tool_choice.is_some() && !freeform.tool_choice && !forbids_calls(req) {
            tracing::warn!(
                provider = %provider_id,
                "gemini: no tool declarations survived; dropping tool_choice \
                 (a toolConfig with no functionDeclarations is rejected)"
            );
        }
        return Ok((None, None));
    }

    // Reconcile the choice against the declarations that actually survived.
    let surviving_names: Vec<&str> = declarations.iter().map(|d| d.name.as_str()).collect();
    let auto = Value::from("auto");
    let choice = if freeform.tool_choice {
        Some(&auto)
    } else {
        req.tool_choice.as_ref()
    };
    let tool_config = match choice.and_then(AllowedTools::of) {
        Some(list) => list_config(&list, tool_defs),
        None => build_tool_config(provider_id, choice, &surviving_names),
    };
    let tools = Some(vec![GeminiTool {
        function_declarations: declarations,
    }]);
    Ok((tools, tool_config))
}

/// `surface` value of the ceiling-refusal WARN for a tool `parameters` schema.
const SCHEMA_SURFACE_TOOL: &str = "tool";
/// `surface` value of the ceiling-refusal WARN for a `responseSchema`.
const SCHEMA_SURFACE_RESPONSE_FORMAT: &str = "response_format";

/// Clean one caller schema for `surface`, folding the cleaner's loss report
/// into the request's tally and its spend into the request's `budget`. A
/// request whose schemas together pass the cleaner's ceilings is refused with
/// one WARN naming only the ceiling: never the schema, its property names, or
/// its ref pointers, which are caller content.
fn clean_caller_schema(
    provider_id: &str,
    surface: &'static str,
    schema: &Value,
    tally: &mut GeminiDropTally,
    budget: &mut SchemaBudget,
) -> Result<Value> {
    match super::schema::clean_schema_reporting(schema, budget) {
        Ok((cleaned, schema_dropped)) => {
            tally.schema_keyword_unsupported |= schema_dropped;
            Ok(cleaned)
        }
        Err(too_large) => {
            tracing::warn!(
                provider = %provider_id,
                surface,
                limit = too_large.limit,
                max = too_large.max,
                "gemini: caller schema exceeds the cleaning ceiling; refusing the request"
            );
            Err(routectl_core::Error::normalize_request(
                provider_id,
                format!("{surface} {too_large}"),
                RefusalReason::GeminiSeed,
            ))
        }
    }
}

/// The `toolConfig` for a list of allowed tools; `None` for a list that is not
/// well formed.
fn list_config(list: &AllowedTools<'_>, tools: &[ToolDef]) -> Option<ToolConfig> {
    if !list.is_well_formed() {
        return None;
    }
    let names = allowed_names(list, tools);
    let mode = match (names.is_empty(), list.is_required()) {
        (true, _) => "NONE",
        (false, true) => "ANY",
        (false, false) => "AUTO",
    };
    let allowed_function_names =
        (mode == "ANY").then(|| names.into_iter().map(str::to_string).collect());
    Some(ToolConfig {
        function_calling_config: FunctionCallingConfig {
            mode: mode.to_string(),
            allowed_function_names,
        },
    })
}

fn build_tool_config(
    provider_id: &str,
    tool_choice: Option<&Value>,
    surviving_names: &[&str],
) -> Option<ToolConfig> {
    let choice = tool_choice?;

    let mode = if choice.is_string() {
        match choice.as_str().unwrap_or("auto") {
            "none" => "NONE",
            "required" => "ANY",
            _ => "AUTO",
        }
    } else if let Some(obj) = choice.as_object() {
        // {type:"function", function:{name}} shape
        if choice_forbids_calls(Some(choice)) {
            "NONE"
        } else if obj.get("type").and_then(Value::as_str) == Some("function") {
            "ANY"
        } else {
            "AUTO"
        }
    } else {
        "AUTO"
    };

    let allowed_function_names = if mode == "ANY" {
        if let Some(func) = choice.get("function") {
            func.get("name")
                .and_then(Value::as_str)
                .map(|n| vec![n.to_string()])
        } else {
            None
        }
    } else {
        None
    };

    // A forced tool_choice that names a tool with no surviving declaration
    // would point Gemini at a function it never received. Drop the forcing
    // (omit toolConfig, letting the model default to AUTO over the surviving
    // tools) rather than emit a config Gemini rejects.
    if let Some(names) = &allowed_function_names
        && names.iter().any(|n| !surviving_names.contains(&n.as_str()))
    {
        tracing::warn!(
            provider = %provider_id,
            forced = ?names,
            "gemini: tool_choice forced a tool with no surviving declaration; \
             dropping the forcing"
        );
        return None;
    }

    Some(ToolConfig {
        function_calling_config: FunctionCallingConfig {
            mode: mode.to_string(),
            allowed_function_names,
        },
    })
}

// ---------------------------------------------------------------------------
// GenerationConfig
// ---------------------------------------------------------------------------

/// Canonical sampling knobs this egress translates onto `generationConfig`
/// (see [`build_generation_config`]), so the shared drop guard must not name
/// them. Canonical names, not their camelCase wire spellings -- the guard
/// speaks only canonical schema names and never learns a dialect's wire
/// shape.
///
/// The other four canonical knobs stay dropped. `logit_bias` has no
/// counterpart in Gemini's documented `generationConfig` field list. `n`,
/// `logprobs` and `top_logprobs` DO have counterparts (`candidateCount`,
/// `responseLogprobs`, `logprobs`) and are still declined, because
/// routectl's own response side cannot deliver them: response translation
/// keeps only the first candidate and emits no logprobs, so requesting
/// either would bill the caller for output routectl discards. They become
/// candidates only once the response side carries them.
const HONORED_SAMPLING_FIELDS: &[&str] = &["seed", "presence_penalty", "frequency_penalty"];

fn build_generation_config(
    provider_id: &str,
    req: &ChatRequest,
    tally: &mut GeminiDropTally,
    budget: &mut SchemaBudget,
) -> Result<Option<GenerationConfig>> {
    let thinking_config = build_thinking_config(req, tally);
    let (response_mime_type, response_schema) =
        build_response_format(provider_id, req, tally, budget)?;

    let has_any = req.temperature.is_some()
        || req.top_p.is_some()
        || req.max_tokens.is_some()
        || req.stop.is_some()
        || req.seed.is_some()
        || req.presence_penalty.is_some()
        || req.frequency_penalty.is_some()
        || thinking_config.is_some()
        || response_mime_type.is_some();

    if !has_any {
        return Ok(None);
    }

    // topK is unreachable on this egress: it is not in the canonical
    // schema, and `payload_extras` cannot supply it either because the
    // merge is top-level only and drops the whole managed
    // `generationConfig` object (see `managed_keys::is_managed_key`). Emitting
    // it would require a field here.
    // seed / penalties are forwarded exactly as the caller set them:
    // Gemini's own reference publishes no range for them on this endpoint,
    // so a local clamp would invent a bound and silently change the
    // caller's sampling. Upstream's rejection is the truthful error.
    Ok(Some(GenerationConfig {
        temperature: req.temperature,
        top_p: req.top_p,
        max_output_tokens: req.max_tokens,
        stop_sequences: req.stop.clone(),
        seed: req.seed,
        presence_penalty: req.presence_penalty,
        frequency_penalty: req.frequency_penalty,
        response_mime_type,
        response_schema,
        thinking_config,
    }))
}

/// Dynamic-budget sentinel: tells Gemini to size the thinking budget
/// itself. Used when reasoning is enabled without an explicit budget or
/// effort level.
const THINKING_BUDGET_DYNAMIC: i32 = -1;

/// First Gemini generation that replaced the numeric `thinkingBudget`
/// with the qualitative `thinkingLevel` string in the wire oneof.
const THINKING_LEVEL_MIN_GENERATION: u32 = 3;

/// Parse the major generation number a Gemini model id expresses, e.g.
/// `2` from `gemini-2.5-pro`, `3` from `gemini-3.5-flash` or
/// `models/gemini-3.1-pro-preview`. Returns `None` when the id carries no
/// `gemini-<n>` version segment (unversioned or foreign ids), so callers
/// fall back to the legacy budget path. Reads only what the catalog id
/// already expresses -- no hardcoded model list.
fn gemini_generation(model: &str) -> Option<u32> {
    let after = model.rsplit("gemini-").next()?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok()
}

/// True when the model's generation uses `thinkingLevel` (Gemini-3+)
/// rather than the numeric `thinkingBudget`. Unknown / unversioned ids
/// default to the legacy budget path.
fn uses_thinking_level(model: &str) -> bool {
    gemini_generation(model).is_some_and(|g| g >= THINKING_LEVEL_MIN_GENERATION)
}

/// Map a canonical effort token (or a budget-derived level) to the
/// Gemini-3 `thinkingLevel` vocabulary (`minimal` | `low` | `medium` |
/// `high`). The six canonical tokens collapse onto Gemini's four: `xhigh`
/// and `max` saturate to `high`; `none` maps to the lowest `minimal`.
/// Returns `None` for any token outside the canonical set so the caller
/// omits the field and lets the model apply its default -- mirroring how
/// the budget path drops an unrecognized effort.
fn thinking_level_from_effort(effort: &str) -> Option<&'static str> {
    match effort {
        "none" | "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" | "xhigh" | "max" => Some("high"),
        _ => None,
    }
}

/// Map the canonical `reasoning` controls to Gemini's `thinkingConfig`.
///
/// Selects the oneof arm by model generation:
///   - Gemini-3+ -> `thinkingLevel` (string)
///   - older     -> `thinkingBudget` (numeric)
///
/// Within each arm:
///   - `enabled: Some(false)`         -> None (reasoning explicitly off)
///   - explicit `max_tokens` (budget) -> budget verbatim / budget-derived level
///   - explicit `effort`              -> level via the effort table
///   - reasoning present otherwise    -> dynamic budget (-1) / omitted level
///
/// `include_thoughts` is true whenever thinking is on and not excluded,
/// so thought summaries stream back and map to canonical reasoning.
/// Exactly one of `thinking_budget` / `thinking_level` is ever populated.
fn build_thinking_config(req: &ChatRequest, tally: &mut GeminiDropTally) -> Option<ThinkingConfig> {
    let reasoning = req.reasoning.as_ref()?;
    if reasoning.enabled == Some(false) {
        return None;
    }

    let include_thoughts = Some(reasoning.exclude != Some(true));

    if uses_thinking_level(&req.model) {
        let thinking_level = if let Some(budget) = reasoning.max_tokens {
            // Map an explicit numeric budget onto Gemini-3's level scale:
            // budget -> canonical token -> Gemini level.
            thinking_level_from_effort(crate::effort::level_from_budget(budget))
        } else if let Some(effort) = reasoning.effort.as_deref() {
            // TRANSLATION-DROP: lane=gemini class=reasoning_effort_unrecognized test=unrecognized_reasoning_effort_drop_bumps_the_counter_once
            // Cross-dialect translation lane: `reasoning.effort` is a
            // free-form client string, so a token outside the canonical
            // vocabulary maps to no Gemini level. Drop rather than forward --
            // `thinkingLevel` is a closed enum upstream and an invalid value
            // 400s the request, while omitting the field lets the model apply
            // its default. The caller's stated effort IS lost, which is why
            // this counts rather than being structural. Baked seed verdict,
            // deletion-blocked pending this lane's own wire evidence.
            let level = thinking_level_from_effort(effort);
            if level.is_none() {
                tally.reasoning_effort_unrecognized = true;
            }
            level
        } else {
            None
        };
        return Some(ThinkingConfig {
            thinking_budget: None,
            thinking_level: thinking_level.map(str::to_string),
            include_thoughts,
        });
    }

    let thinking_budget = if let Some(budget) = reasoning.max_tokens {
        // Gemini's thinkingBudget is i32; clamp rather than cast so a
        // pathological u32 cannot wrap into a negative sentinel
        // (-1 = dynamic, 0 = disabled).
        Some(i32::try_from(budget).unwrap_or(i32::MAX))
    } else if let Some(effort) = reasoning.effort.as_deref() {
        crate::effort::budget_from_level(effort).map(|b| i32::try_from(b).unwrap_or(i32::MAX))
    } else {
        Some(THINKING_BUDGET_DYNAMIC)
    };

    Some(ThinkingConfig {
        thinking_budget,
        thinking_level: None,
        include_thoughts,
    })
}

/// Map the canonical OpenAI-shape `response_format` to Gemini's
/// `responseMimeType` + `responseSchema`. Returns `(mime, schema)`:
///
/// - `{type:"json_schema", json_schema:{schema}}` -> `("application/json", Some(schema))`
/// - `{type:"json_object"}` -> `("application/json", None)`
/// - anything else / absent -> `(None, None)`
///
/// `responseSchema` is the SAME `Schema` proto as
/// `functionDeclarations[].parameters`, so the caller schema goes through
/// `clean_schema` exactly like tool parameters do -- a raw pydantic/zod
/// schema (`additionalProperties`, `$defs`/`$ref`, `allOf`, `$schema`) 400s
/// otherwise. The Gemini-2.0+ `responseJsonSchema` field is a DIFFERENT,
/// full-JSON-Schema field: if a path emitting it is ever added, it must NOT
/// be cleaned, since the OpenAPI-subset fixes corrupt valid JSON Schema.
///
/// Cross-dialect translation lane: an OpenAI-shape `response_format` reaching
/// the Gemini egress. Only the two shapes above have a `responseMimeType` to
/// map onto; an unrecognized `type` names a structured-output mode Gemini's
/// `generationConfig` has no field for, so it is dropped rather than
/// forwarded, since a `responseMimeType` guessed from an unknown tag would
/// constrain the output in a way the caller never asked for. Baked seed
/// verdict: deletion-blocked pending this lane's own wire evidence.
/// TRANSLATION-DROP: lane=gemini class=response_format_unrepresentable test=unrecognized_response_format_drop_bumps_the_counter_once_per_request
fn build_response_format(
    provider_id: &str,
    req: &ChatRequest,
    tally: &mut GeminiDropTally,
    budget: &mut SchemaBudget,
) -> Result<(Option<String>, Option<Value>)> {
    let format = match req.response_format.as_ref() {
        Some(f) => f,
        None => return Ok((None, None)),
    };
    let kind = format.get("type").and_then(Value::as_str);
    match kind {
        Some("json_schema") => {
            let schema = format
                .get("json_schema")
                .and_then(|js| js.get("schema"))
                .map(|s| {
                    clean_caller_schema(
                        provider_id,
                        SCHEMA_SURFACE_RESPONSE_FORMAT,
                        s,
                        tally,
                        budget,
                    )
                })
                .transpose()?;
            if schema.is_none() {
                tracing::warn!(
                    "response_format json_schema carries no json_schema.schema; \
                     emitting responseMimeType without responseSchema"
                );
            }
            Ok((Some("application/json".to_string()), schema))
        }
        Some("json_object") => Ok((Some("application/json".to_string()), None)),
        _ => {
            tally.response_format_unrepresentable = true;
            tracing::warn!(
                response_format_type = kind.unwrap_or("<absent>"),
                "unrecognized response_format shape; dropping structured-output \
                 directive on Gemini egress"
            );
            Ok((None, None))
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const fn text_part(text: String) -> Part {
    Part {
        text: Some(text),
        inline_data: None,
        function_call: None,
        function_response: None,
        thought: None,
        thought_signature: None,
    }
}

/// A thinking part replayed back to the model on a follow-up turn. The
/// `signature` is the opaque `thoughtSignature` Gemini handed back on a
/// prior turn; the text is the reasoning summary.
const fn thought_part(text: String, signature: Option<String>) -> Part {
    Part {
        text: Some(text),
        inline_data: None,
        function_call: None,
        function_response: None,
        thought: Some(true),
        thought_signature: signature,
    }
}

const fn inline_data_part(inline_data: InlineData) -> Part {
    Part {
        text: None,
        inline_data: Some(inline_data),
        function_call: None,
        function_response: None,
        thought: None,
        thought_signature: None,
    }
}

const fn function_call_part(call: FunctionCallPart) -> Part {
    Part {
        text: None,
        inline_data: None,
        function_call: Some(call),
        function_response: None,
        thought: None,
        thought_signature: None,
    }
}

const fn function_response_part(response: FunctionResponsePart) -> Part {
    Part {
        text: None,
        inline_data: None,
        function_call: None,
        function_response: Some(response),
        thought: None,
        thought_signature: None,
    }
}

/// The text the Gemini egress sends for `typed`, or `None` when it sends
/// none: a detail's [`replayed_thought_text`], or any thinking part's own
/// text.
fn sent_reasoning_text(typed: crate::plaintext_reasoning::TypedReasoning<'_>) -> Option<&str> {
    use crate::plaintext_reasoning::TypedReasoning;
    match typed {
        TypedReasoning::Detail(detail) => replayed_thought_text(detail),
        TypedReasoning::Part(part) => crate::plaintext_reasoning::thinking_text(part),
    }
}

/// The text a reasoning detail replays as a thought part: the
/// `payload.text` of a detail in the Gemini format, `None` for any other.
fn replayed_thought_text(detail: &ReasoningDetail) -> Option<&str> {
    (detail.format.as_deref() == Some(GEMINI_FORMAT))
        .then(|| detail.payload.get("text").and_then(Value::as_str))
        .flatten()
}

/// Replay assistant reasoning_details as Gemini thought parts. Only
/// details tagged with `GEMINI_FORMAT` are echoed back: their
/// `payload.text` is the thinking summary and `payload.thought_signature`
/// is the opaque token Gemini requires verbatim for chain-of-thought
/// continuity. Foreign-provider reasoning (e.g. Anthropic, OpenAI) is
/// skipped -- replaying it without a matching Gemini signature would not
/// continue the model's reasoning and risks an upstream reject.
///
/// Cross-dialect translation lane: an assistant `reasoning_details` entry
/// from a non-Gemini provider (or a Gemini-tagged one with no `payload.text`)
/// reaching the Gemini egress. Drop rather than forward -- Gemini validates
/// the `thoughtSignature` on a replayed thought part, and foreign reasoning
/// has no signature it would accept, so forwarding trades a lost summary for
/// a rejected request. DEBUG rather than WARN: mixed-provider history is
/// ordinary traffic in a router, not a defect being tracked to a fix. Mirrors
/// the Converse egress's `ReasoningSkipTally`. Baked seed verdict:
/// deletion-blocked pending this lane's own wire evidence.
/// TRANSLATION-DROP: lane=gemini class=foreign_reasoning_unreplayable test=foreign_reasoning_drop_bumps_the_counter_once_per_request
fn reasoning_details_to_thought_parts(
    details: &[ReasoningDetail],
    tally: &mut GeminiDropTally,
) -> Vec<Part> {
    let mut parts: Vec<Part> = Vec::new();
    let mut skipped = 0usize;
    for detail in details {
        let Some(text) = replayed_thought_text(detail) else {
            skipped += 1;
            continue;
        };
        let signature = detail
            .payload
            .get("thought_signature")
            .and_then(Value::as_str)
            .map(std::string::ToString::to_string);
        parts.push(thought_part(text.to_string(), signature));
    }
    if skipped > 0 {
        tally.foreign_reasoning_unreplayable = true;
        tracing::debug!(
            skipped_count = skipped,
            "gemini: skipping reasoning details with no replayable Gemini thought \
             payload (foreign-provider reasoning carries no accepted thoughtSignature)"
        );
    }
    parts
}

/// Shallow-merge canonical `provider_extras` (the router's dispatch-time
/// merge of provider + model `payload_extras`) into the outgoing Gemini
/// body so operator-supplied top-level knobs like `safetySettings` reach
/// the wire. Entries that collide with a routectl-managed key (canonical
/// fields or a Gemini wire-owned key per
/// [`is_managed_key`]) are
/// dropped with a WARN so neither an operator nor a client smuggling
/// extras through an ingress can clobber the assembled `contents` /
/// `generationConfig` / `tools` / etc.
///
/// A POLICY ACTION, not a wire-representability drop: the upstream would
/// accept the colliding value on the wire, and routectl refuses it to keep
/// its own assembled body authoritative. The canonical field the entry
/// collides with still reaches the wire, translated. Shares its class literal
/// with the Converse egress's client-path guard, which refuses the same
/// override for the same reason -- one operator-facing label per action, keyed
/// apart by lane.
///
/// Counted once per REQUEST, not once per colliding key: this runs once per
/// request from the provider's own `normalize_request`, and the lane's
/// denominator is already bumped by the translation tally that ran before it,
/// so no new lane-seen site is added.
/// TRANSLATION-DROP: policy-action class=provider_extra_managed_key_conflict test=payload_extras_managed_key_override_bumps_the_policy_action_counter_once
pub fn merge_payload_extras(provider_id: &str, body: &mut Value, extras: &Value) {
    let (Some(body_obj), Some(extra_obj)) = (body.as_object_mut(), extras.as_object()) else {
        return;
    };
    let mut refused_a_managed_key = false;
    for (k, v) in extra_obj {
        if is_managed_key(Dialect::Gemini, k) {
            refused_a_managed_key = true;
            tracing::warn!(
                provider = %provider_id,
                key = %sanitize_for_log(k),
                "gemini: payload_extras attempted to override routectl-managed key; dropped"
            );
            continue;
        }
        body_obj.insert(k.clone(), v.clone());
    }
    if refused_a_managed_key {
        record_translation_policy_action(LANE, "provider_extra_managed_key_conflict");
    }
}

/// Parse an RFC 2397 base64 image data URI into Gemini `inlineData`.
///
/// Splits on `;base64,` FIRST, then takes the bare media type from the
/// prefix: RFC 2397 allows `;<param>` between the media type and the
/// `;base64` flag, and browser tooling emits `;charset=utf-8`. A
/// positional first-semicolon parse mis-reads that form entirely.
/// Mirrors `anthropic_api::parts::parse_image_url_source`, which is the
/// tested reference for this parse; the media type is lowercased so the
/// wire body stays deterministic across casing variants (RFC 2045 says
/// MIME types are case-insensitive).
///
/// `None` when the URI has no `;base64,` separator, no media type, or an
/// empty payload -- the caller drops the block with a WARN rather than
/// emit an image part with no bytes.
fn data_uri_inline_data(url: &str) -> Option<InlineData> {
    let (media_type, b64) = split_base64_data_uri(url)?;
    if media_type.is_empty() {
        return None;
    }
    Some(InlineData {
        mime_type: media_type,
        data: b64.to_string(),
    })
}

/// Split a base64 `data:` URI into its lowercased media type and payload.
///
/// The media type may come back empty: RFC 2397 permits omitting it
/// (`data:;base64,...`), and the file egress then falls back to the
/// filename extension. Callers that have no such fallback treat an empty
/// media type as unparseable.
///
/// `None` when the URI is not a `data:` URI, has no `;base64,`
/// separator, or has an empty payload.
fn split_base64_data_uri(url: &str) -> Option<(String, &str)> {
    // Scheme match is case-insensitive (RFC 3986 sec 3.1); the callers
    // admit `DATA:` too, so stripping only the lowercase spelling here
    // would turn a legal mixed-case URI into a drop.
    let rest = url
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("data:"))
        .and_then(|_| url.get(5..))?;
    let (mt_with_params, b64) = rest.split_once(";base64,")?;
    if b64.is_empty() {
        return None;
    }
    let media_type = mt_with_params
        .split(';')
        .next()
        .unwrap_or(mt_with_params)
        .to_ascii_lowercase();
    Some((media_type, b64))
}

fn mime_from_filename(filename: &str) -> &'static str {
    let ext = filename.rfind('.').map_or("", |i| &filename[i + 1..]);
    match ext.to_lowercase().as_str() {
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampling_drop_guard::test_support::{sampling_drops, sole_sampling_drop};
    use routectl_core::{
        CacheControl, ChatRequest, Message, MessageContent, RequestProvenance, Role,
    };
    use routectl_core::{SystemBlock, SystemContent};
    use serde_json::json;
    use tracing_test::traced_test;

    const SAMPLING_CONTROL_PROVIDER: &str = "gemini:sampling-control";
    const CACHE_CONTROL_PROVIDER: &str = "gemini:cache-control";

    fn make_user(text: &str) -> Message {
        Message {
            role: Role::User,
            content: MessageContent::Text(text.into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn make_assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: MessageContent::Text(text.into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn make_system(text: &str) -> Message {
        Message {
            role: Role::System,
            content: MessageContent::Text(text.into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn base_req() -> ChatRequest {
        ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hello")].into(),
            ..Default::default()
        }
    }

    #[test]
    fn simple_text_message_maps_to_user_content() {
        let req = base_req();
        let body = translate("gemini:test", &req).expect("translate ok");

        assert_eq!(body.contents.len(), 1);
        assert_eq!(body.contents[0].role, "user");
        assert_eq!(body.contents[0].parts[0].text.as_deref(), Some("hello"));
        assert!(body.system_instruction.is_none());
    }

    #[test]
    fn multi_turn_user_model_roles() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![
                make_user("hi"),
                make_assistant("hello back"),
                make_user("thanks"),
            ]
            .into(),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        assert_eq!(body.contents.len(), 3);
        assert_eq!(body.contents[0].role, "user");
        assert_eq!(body.contents[1].role, "model");
        assert_eq!(body.contents[2].role, "user");
    }

    #[test]
    fn system_message_lifted_into_system_instruction() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_system("you are helpful"), make_user("hi")].into(),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        // System message stays out of contents[].
        assert_eq!(body.contents.len(), 1);
        let si = body.system_instruction.expect("system_instruction present");
        assert_eq!(si.parts[0].text.as_deref(), Some("you are helpful"));
    }

    /// A canonical `system` supplied as an empty string carries no
    /// instruction: the body must omit `systemInstruction` entirely rather
    /// than ship a part holding an empty text.
    #[test]
    fn empty_canonical_system_text_emits_no_system_instruction() {
        // Arrange
        let req = ChatRequest {
            system: Some(SystemContent::Text(String::new())),
            ..base_req()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        assert!(
            body.system_instruction.is_none(),
            "an empty canonical system must omit systemInstruction"
        );
        let wire = serde_json::to_value(&body).expect("serialize ok");
        assert!(
            wire.get("systemInstruction").is_none(),
            "no systemInstruction key on the wire: {wire}"
        );
    }

    /// Whitespace-only canonical system is equally meaningless.
    #[test]
    fn whitespace_only_canonical_system_text_emits_no_system_instruction() {
        // Arrange
        let req = ChatRequest {
            system: Some(SystemContent::Text("   \n\t ".into())),
            ..base_req()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        assert!(body.system_instruction.is_none());
        let wire = serde_json::to_value(&body).expect("serialize ok");
        assert!(wire.get("systemInstruction").is_none(), "{wire}");
    }

    /// Blocks whose every text is blank must not emit a systemInstruction
    /// holding empty parts.
    #[test]
    fn all_blank_canonical_system_blocks_emit_no_system_instruction() {
        // Arrange
        let req = ChatRequest {
            system: Some(SystemContent::Blocks(vec![
                SystemBlock {
                    kind: "text".into(),
                    text: String::new(),
                    cache_control: None,
                    citations: None,
                    extras: serde_json::Map::new(),
                },
                SystemBlock {
                    kind: "text".into(),
                    text: "  ".into(),
                    cache_control: None,
                    citations: None,
                    extras: serde_json::Map::new(),
                },
            ])),
            ..base_req()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        assert!(body.system_instruction.is_none());
        let wire = serde_json::to_value(&body).expect("serialize ok");
        assert!(wire.get("systemInstruction").is_none(), "{wire}");
    }

    /// Regression guard: the blank screen must not swallow a real prompt.
    #[test]
    fn blank_block_beside_real_block_keeps_only_the_real_text() {
        // Arrange
        let req = ChatRequest {
            system: Some(SystemContent::Blocks(vec![
                SystemBlock {
                    kind: "text".into(),
                    text: "  ".into(),
                    cache_control: None,
                    citations: None,
                    extras: serde_json::Map::new(),
                },
                SystemBlock {
                    kind: "text".into(),
                    text: "be helpful".into(),
                    cache_control: None,
                    citations: None,
                    extras: serde_json::Map::new(),
                },
            ])),
            ..base_req()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        let si = body.system_instruction.expect("real block survives");
        assert_eq!(si.parts.len(), 1);
        assert_eq!(si.parts[0].text.as_deref(), Some("be helpful"));
    }

    /// A blank canonical system does not suppress the Role::System lift:
    /// blank reads as "no canonical system supplied", so a direct caller's
    /// system message still reaches the wire.
    #[test]
    fn blank_canonical_system_still_lifts_system_messages() {
        // Arrange
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_system("you are helpful"), make_user("hi")].into(),
            system: Some(SystemContent::Text(String::new())),
            ..Default::default()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        let si = body.system_instruction.expect("lifted system survives");
        assert_eq!(si.parts.len(), 1);
        assert_eq!(si.parts[0].text.as_deref(), Some("you are helpful"));
    }

    /// A blank Role::System message contributes no empty part either.
    #[test]
    fn blank_system_message_emits_no_system_instruction() {
        // Arrange
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_system("   "), make_user("hi")].into(),
            ..Default::default()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        assert!(body.system_instruction.is_none());
    }

    #[test]
    fn assistant_tool_calls_become_function_call_parts() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![Message {
                role: Role::Assistant,
                content: MessageContent::Null,
                refusal: None,
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
                })]),
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        assert_eq!(body.contents.len(), 1);
        assert_eq!(body.contents[0].role, "model");
        let fc = body.contents[0].parts[0]
            .function_call
            .as_ref()
            .expect("function_call part");
        assert_eq!(fc.name, "get_weather");
        assert_eq!(fc.args["city"], "Paris");
    }

    #[test]
    fn tool_result_becomes_function_response_user_turn() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![Message {
                role: Role::Tool,
                content: MessageContent::Text("sunny".into()),
                refusal: None,
                reasoning: None,
                reasoning_details: Vec::new(),
                name: Some("get_weather".into()),
                tool_call_id: Some("call_1".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        assert_eq!(body.contents.len(), 1);
        assert_eq!(body.contents[0].role, "user");
        let fr = body.contents[0].parts[0]
            .function_response
            .as_ref()
            .expect("function_response part");
        assert_eq!(fr.name, "get_weather");
    }

    #[test]
    fn nameless_tool_result_recovers_name_from_prior_openai_tool_call() {
        // Arrange: an OpenAI-shape assistant tool_call carrying the name +
        // id, followed by a tool-role result that omits the name (only the
        // tool_call_id survives cross-dialect).
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Null,
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![json!({
                "id": "call_42",
                "type": "function",
                "function": {"name": "get_weather", "arguments": "{}"}
            })]),
            extras: serde_json::Map::new(),
        };
        let tool_result = Message {
            role: Role::Tool,
            content: MessageContent::Text("sunny".into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: Some("call_42".into()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        };
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("weather?"), assistant, tool_result].into(),
            ..Default::default()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert: the functionResponse recovered the name by id match.
        let tool_turn = body.contents.last().expect("tool result turn");
        let fr = tool_turn.parts[0]
            .function_response
            .as_ref()
            .expect("function_response part");
        assert_eq!(fr.name, "get_weather");
    }

    #[test]
    fn nameless_tool_result_recovers_name_from_prior_anthropic_tool_use() {
        use routectl_core::{ContentPart, KnownContentPart};
        // Arrange: an Anthropic-shape assistant tool_use block (id + name)
        // followed by a tool-role result keyed only on tool_call_id.
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::ToolUse {
                id: "toolu_7".into(),
                name: "lookup".into(),
                input: json!({}),
                cache_control: None,
                extras: serde_json::Map::new(),
            })]),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        };
        let tool_result = Message {
            role: Role::Tool,
            content: MessageContent::Text("42".into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: Some("toolu_7".into()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        };
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("q"), assistant, tool_result].into(),
            ..Default::default()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        let tool_turn = body.contents.last().expect("tool result turn");
        let fr = tool_turn.parts[0]
            .function_response
            .as_ref()
            .expect("function_response part");
        assert_eq!(fr.name, "lookup");
    }

    #[test]
    fn tool_result_falls_back_to_empty_name_when_no_match() {
        // Arrange: a tool result whose id matches no prior tool call and
        // carries no name -- Gemini cannot correlate; name stays empty.
        let tool_result = Message {
            role: Role::Tool,
            content: MessageContent::Text("orphan".into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: Some("unknown_id".into()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        };
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![tool_result].into(),
            ..Default::default()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        let fr = body.contents[0].parts[0]
            .function_response
            .as_ref()
            .expect("function_response part");
        assert_eq!(fr.name, "");
    }

    #[test]
    fn tool_result_prefers_recovered_name_over_carried_name() {
        // Arrange: id match wins over any name the ingress happened to carry.
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Null,
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![json!({
                "id": "call_9",
                "type": "function",
                "function": {"name": "canonical_name", "arguments": "{}"}
            })]),
            extras: serde_json::Map::new(),
        };
        let tool_result = Message {
            role: Role::Tool,
            content: MessageContent::Text("x".into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: Some("stale_name".into()),
            tool_call_id: Some("call_9".into()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        };
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("q"), assistant, tool_result].into(),
            ..Default::default()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        let fr = body.contents.last().unwrap().parts[0]
            .function_response
            .as_ref()
            .expect("function_response part");
        assert_eq!(fr.name, "canonical_name");
    }

    #[test]
    fn reused_tool_call_id_resolves_to_the_nearest_preceding_assistant_call() {
        fn assistant_calling(name: &str) -> Message {
            Message {
                tool_calls: Some(vec![json!({
                    "id": "call_0",
                    "type": "function",
                    "function": {"name": name, "arguments": "{}"}
                })]),
                content: MessageContent::Null,
                ..make_assistant("")
            }
        }
        fn nameless_result() -> Message {
            Message {
                role: Role::Tool,
                tool_call_id: Some("call_0".into()),
                ..make_user("done")
            }
        }
        // (row, messages, expected functionResponse.name)
        let rows: [(&str, Vec<Message>, &str); 2] = [
            (
                "result after the second call",
                vec![
                    make_user("q"),
                    assistant_calling("read_file"),
                    make_user("again"),
                    assistant_calling("write_file"),
                    nameless_result(),
                ],
                "write_file",
            ),
            (
                "result between the two calls",
                vec![
                    make_user("q"),
                    assistant_calling("read_file"),
                    nameless_result(),
                    assistant_calling("write_file"),
                ],
                "read_file",
            ),
        ];

        for (row, messages, expected) in rows {
            // Arrange
            let req = ChatRequest {
                model: "gemini-2.5-pro".into(),
                messages: messages.into(),
                ..Default::default()
            };

            // Act
            let body = translate("gemini:test", &req).expect("translate ok");

            // Assert
            let names: Vec<&str> = body
                .contents
                .iter()
                .flat_map(|c| &c.parts)
                .filter_map(|p| p.function_response.as_ref())
                .map(|fr| fr.name.as_str())
                .collect();
            assert_eq!(names, [expected], "row: {row}");
        }
    }

    #[test]
    fn tools_become_function_declarations() {
        use routectl_core::{CustomTool, ToolDef};
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("call something")].into(),
            tools: Some(vec![ToolDef::Custom(CustomTool {
                name: "my_fn".into(),
                description: Some("does stuff".into()),
                input_schema: json!({"type":"object","properties":{}}),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            })]),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        let tools = body.tools.expect("tools present");
        assert_eq!(tools[0].function_declarations[0].name, "my_fn");
        assert_eq!(
            tools[0].function_declarations[0].description.as_deref(),
            Some("does stuff")
        );
    }

    #[test]
    fn custom_tool_parameters_are_gemini_cleaned() {
        use routectl_core::{CustomTool, ToolDef};
        // Arrange: a caller schema carrying constructs Gemini rejects raw.
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("go")].into(),
            tools: Some(vec![ToolDef::Custom(CustomTool {
                name: "f".into(),
                description: None,
                input_schema: json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "mode": {"oneOf": [{"type": "string"}]},
                        "count": {"type": ["integer", "null"]}
                    }
                }),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            })]),
            ..Default::default()
        };

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert: the emitted parameters are in the Gemini subset.
        let params = body.tools.expect("tools")[0].function_declarations[0]
            .parameters
            .clone()
            .expect("parameters");
        assert!(params.get("$schema").is_none());
        assert!(params.get("additionalProperties").is_none());
        assert_eq!(params["type"], "OBJECT");
        assert!(params["properties"]["mode"].get("oneOf").is_none());
        assert_eq!(params["properties"]["mode"]["anyOf"][0]["type"], "STRING");
        assert_eq!(params["properties"]["count"]["type"], "INTEGER");
        assert_eq!(params["properties"]["count"]["nullable"], true);
    }

    // ---------------------------------------------------------------------------
    // nameless ToolDef::Other is skipped-with-warn, never emitted
    // ---------------------------------------------------------------------------

    fn req_with_tools(tools: Vec<routectl_core::ToolDef>) -> ChatRequest {
        ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("go")].into(),
            tools: Some(tools),
            ..Default::default()
        }
    }

    #[traced_test]
    #[test]
    fn nameless_other_tool_is_skipped_with_warn_not_emitted() {
        use routectl_core::ToolDef;
        // Arrange: a hosted-tool shape carrying no usable function name.
        let req = req_with_tools(vec![ToolDef::Other(json!({"type": "file_search"}))]);

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert: no tools emitted (the only def was skipped), and a WARN fired.
        assert!(
            body.tools.is_none(),
            "a nameless tool def must not produce an empty-named declaration"
        );
        assert!(
            logs_contain("skipping tool def with no usable function name"),
            "the skip must be surfaced with a structured WARN"
        );
    }

    #[test]
    fn nameless_other_tool_does_not_starve_named_siblings() {
        use routectl_core::{CustomTool, ToolDef};
        // Arrange: a nameless hosted tool alongside a named Other and a Custom.
        let req = req_with_tools(vec![
            ToolDef::Other(json!({"type": "file_search"})),
            ToolDef::Other(json!({"type": "bash_20250124", "name": "lookup"})),
            ToolDef::Custom(CustomTool {
                name: "calc".into(),
                description: None,
                input_schema: json!({"type": "object", "properties": {}}),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            }),
        ]);

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert: only the two named tools survive; the nameless one is gone.
        let decls = &body.tools.expect("tools present")[0].function_declarations;
        let names: Vec<&str> = decls.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["lookup", "calc"]);
        assert!(
            !names.iter().any(|n| n.is_empty()),
            "no empty-named declaration may be emitted"
        );
    }

    #[test]
    fn a_top_level_named_other_tool_emits_a_declaration_from_its_top_level_members() {
        use routectl_core::ToolDef;
        for (row, tool, expected) in [
            (
                "anthropic builtin",
                json!({"type": "bash_20250124", "name": "bash"}),
                json!({"name": "bash"}),
            ),
            (
                "top-level parameters",
                json!({
                    "type": "future_kind",
                    "name": "get_weather",
                    "description": "look up weather",
                    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
                }),
                json!({
                    "name": "get_weather",
                    "description": "look up weather",
                    "parameters": {"type": "OBJECT", "properties": {"city": {"type": "STRING"}}}
                }),
            ),
        ] {
            // Arrange
            let req = req_with_tools(vec![ToolDef::Other(tool)]);

            // Act
            let body = translate("gemini:test", &req).expect("translate ok");

            // Assert
            let wire = serde_json::to_value(&body).expect("body serializes");
            assert_eq!(
                wire.pointer("/tools/0/functionDeclarations"),
                Some(&json!([expected])),
                "{row}: {wire}"
            );
        }
    }

    // ---------------------------------------------------------------------------
    // skip_thought_signature_validator sentinel + provenance
    // ---------------------------------------------------------------------------

    fn assistant_with_tool_calls(model: &str, tool_calls: Vec<Value>) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            messages: vec![Message {
                role: Role::Assistant,
                content: MessageContent::Null,
                refusal: None,
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(tool_calls),
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        }
    }

    fn model_turn_function_parts(body: &GenerateContentRequest) -> Vec<&Part> {
        body.contents
            .iter()
            .find(|c| c.role == "model")
            .expect("model turn")
            .parts
            .iter()
            .filter(|p| p.function_call.is_some())
            .collect()
    }

    fn foreign_tool_call(name: &str) -> Value {
        json!({
            "id": format!("call_{name}"),
            "type": "function",
            "function": {"name": name, "arguments": "{}"}
        })
    }

    #[test]
    fn gemini2_foreign_tool_history_gets_no_sentinel() {
        // Arrange: foreign tool-call history replayed to a Gemini-2 target.
        let req = assistant_with_tool_calls("gemini-2.5-pro", vec![foreign_tool_call("f")]);

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert: no sentinel -- a synthetic signature on Gemini-2 risks a new
        // reject path.
        let parts = model_turn_function_parts(&body);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].thought_signature, None);
    }

    #[test]
    fn gemini3_foreign_tool_history_gets_sentinel_on_first_call_only() {
        // Arrange: two parallel foreign tool calls in one turn, Gemini-3 target.
        let req = assistant_with_tool_calls(
            "gemini-3.5-flash",
            vec![foreign_tool_call("a"), foreign_tool_call("b")],
        );

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert: only the first functionCall carries the sentinel.
        let parts = model_turn_function_parts(&body);
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0].thought_signature.as_deref(),
            Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR)
        );
        assert_eq!(
            parts[1].thought_signature, None,
            "parallel calls after the first do not get the sentinel"
        );
    }

    #[test]
    fn gemini3_single_foreign_tool_call_gets_sentinel() {
        // Arrange: a single foreign tool call, Gemini-3 target.
        let req = assistant_with_tool_calls("gemini-3.5-flash", vec![foreign_tool_call("solo")]);

        // Act
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert
        let parts = model_turn_function_parts(&body);
        assert_eq!(parts.len(), 1);
        assert_eq!(
            parts[0].thought_signature.as_deref(),
            Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR)
        );
    }

    #[test]
    fn gemini3_native_signature_preserved_not_overwritten_by_sentinel() {
        // Arrange: a native-Gemini tool turn whose signature was captured onto
        // the tool_call by the response translator (round-tripped end to end):
        // build a Gemini response with a functionCall part carrying a real
        // thoughtSignature, translate it to canonical, and replay the resulting
        // tool_calls to a Gemini-3 target.
        use crate::gemini::response;
        use crate::gemini::types::{
            Candidate, GenerateContentResponse, ResponseContent, ResponseFunctionCall, ResponsePart,
        };

        let resp = GenerateContentResponse {
            candidates: vec![Candidate {
                content: Some(ResponseContent {
                    parts: vec![ResponsePart {
                        text: None,
                        function_call: Some(ResponseFunctionCall {
                            name: "native_fn".into(),
                            args: json!({"x": 1}),
                        }),
                        thought_signature: Some("real-sig-123".into()),
                        ..Default::default()
                    }],
                    role: Some("model".into()),
                }),
                finish_reason: Some("STOP".into()),
                index: 0,
            }],
            usage_metadata: None,
            model_version: None,
            response_id: Some("r".into()),
            prompt_feedback: None,
        };
        let canonical = response::translate("gemini:test", resp).expect("response translate");
        let tool_calls = canonical.choices[0]
            .message
            .tool_calls
            .clone()
            .expect("tool_calls captured");

        // Act: replay that captured history to a Gemini-3 target.
        let req = assistant_with_tool_calls("gemini-3.5-flash", tool_calls);
        let body = translate("gemini:test", &req).expect("translate ok");

        // Assert: the genuine signature survives verbatim; the sentinel never
        // overwrites it.
        let parts = model_turn_function_parts(&body);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].thought_signature.as_deref(), Some("real-sig-123"));
    }

    fn anthropic_tooluse_turn(model: &str) -> ChatRequest {
        use routectl_core::{ContentPart, KnownContentPart};
        ChatRequest {
            model: model.into(),
            messages: vec![Message {
                role: Role::Assistant,
                content: MessageContent::Parts(vec![ContentPart::Known(
                    KnownContentPart::ToolUse {
                        id: "toolu_1".into(),
                        name: "get_weather".into(),
                        input: json!({"city": "Paris"}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    },
                )]),
                refusal: None,
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        }
    }

    #[test]
    fn gemini3_anthropic_tooluse_content_part_gets_sentinel() {
        // Anthropic-canonical assistant turns carry tool calls as ToolUse
        // content-parts with `tool_calls: None`. That functionCall is foreign
        // to Gemini and must get the skip-validation sentinel on Gemini-3.
        let req = anthropic_tooluse_turn("gemini-3.5-flash");
        let body = translate("gemini:test", &req).expect("translate ok");

        let parts = model_turn_function_parts(&body);
        assert_eq!(parts.len(), 1);
        assert_eq!(
            parts[0].function_call.as_ref().expect("fc").name,
            "get_weather"
        );
        assert_eq!(
            parts[0].thought_signature.as_deref(),
            Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR)
        );
    }

    #[test]
    fn gemini2_anthropic_tooluse_content_part_gets_no_sentinel() {
        // The same foreign ToolUse content-part replayed to a Gemini-2 target
        // must NOT get a synthetic signature.
        let req = anthropic_tooluse_turn("gemini-2.5-pro");
        let body = translate("gemini:test", &req).expect("translate ok");

        let parts = model_turn_function_parts(&body);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].thought_signature, None);
    }

    #[test]
    fn gemini3_native_signed_first_call_preserved_when_mixed_with_content() {
        // A turn mixing a visible-text content part with a native-Gemini signed
        // tool_call: the genuine signature on the first functionCall survives
        // and the skip-validation sentinel never overwrites it.
        let signed_call = json!({
            "id": "call_native",
            "type": "function",
            "function": {"name": "native_fn", "arguments": "{}"},
            "thought_signature": "real-sig-xyz"
        });
        let req = ChatRequest {
            model: "gemini-3.5-flash".into(),
            messages: vec![Message {
                role: Role::Assistant,
                content: MessageContent::Text("here goes".into()),
                refusal: None,
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![signed_call]),
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        let parts = model_turn_function_parts(&body);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].thought_signature.as_deref(), Some("real-sig-xyz"));
    }

    // ---------------------------------------------------------------------------
    // toolConfig is never emitted without surviving declarations
    // ---------------------------------------------------------------------------

    fn nameless_tool_req_with_choice(choice: Value) -> ChatRequest {
        use routectl_core::ToolDef;
        ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("go")].into(),
            tools: Some(vec![ToolDef::Other(json!({"type": "web_search"}))]),
            tool_choice: Some(choice),
            ..Default::default()
        }
    }

    #[test]
    fn all_tools_skipped_with_auto_choice_omits_tool_config() {
        let req = nameless_tool_req_with_choice(json!("auto"));
        let body = translate("gemini:test", &req).expect("translate ok");
        assert!(body.tools.is_none());
        assert!(
            body.tool_config.is_none(),
            "a toolConfig with no functionDeclarations is rejected by Gemini"
        );
    }

    #[test]
    fn all_tools_skipped_with_required_choice_omits_tool_config() {
        let req = nameless_tool_req_with_choice(json!("required"));
        let body = translate("gemini:test", &req).expect("translate ok");
        assert!(body.tools.is_none());
        assert!(
            body.tool_config.is_none(),
            "required must not force ANY-mode with no declarations"
        );
    }

    #[test]
    fn all_tools_skipped_with_named_choice_omits_tool_config() {
        let req = nameless_tool_req_with_choice(
            json!({"type": "function", "function": {"name": "web_search"}}),
        );
        let body = translate("gemini:test", &req).expect("translate ok");
        assert!(body.tools.is_none());
        assert!(body.tool_config.is_none());
    }

    fn single_custom_tool_req(choice: Value) -> ChatRequest {
        use routectl_core::{CustomTool, ToolDef};
        ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("go")].into(),
            tools: Some(vec![ToolDef::Custom(CustomTool {
                name: "calc".into(),
                description: None,
                input_schema: json!({"type": "object", "properties": {}}),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            })]),
            tool_choice: Some(choice),
            ..Default::default()
        }
    }

    #[test]
    fn forcing_a_skipped_tool_drops_the_forcing_but_keeps_survivor() {
        // A survivor exists, but the forced name names a tool that is not among
        // the surviving declarations: emit the survivor, drop the forcing.
        let req = single_custom_tool_req(json!({"type": "function", "function": {"name": "gone"}}));
        let body = translate("gemini:test", &req).expect("translate ok");
        assert!(body.tools.is_some(), "the surviving tool is still emitted");
        assert!(
            body.tool_config.is_none(),
            "forcing a tool with no surviving declaration must be dropped"
        );
    }

    #[test]
    fn forcing_a_surviving_tool_keeps_the_config() {
        // Guard against over-dropping: a forced name that IS among survivors
        // still produces ANY-mode with allowedFunctionNames.
        let req = single_custom_tool_req(json!({"type": "function", "function": {"name": "calc"}}));
        let body = translate("gemini:test", &req).expect("translate ok");
        let tc = body.tool_config.expect("tool_config present");
        assert_eq!(tc.function_calling_config.mode, "ANY");
        assert_eq!(
            tc.function_calling_config.allowed_function_names.as_deref(),
            Some(["calc".to_string()].as_slice())
        );
    }

    #[test]
    fn tool_choice_none_maps_to_mode_none() {
        use routectl_core::{CustomTool, ToolDef};
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            tools: Some(vec![ToolDef::Custom(CustomTool {
                name: "f".into(),
                description: None,
                input_schema: json!({"type":"object","properties":{}}),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            })]),
            tool_choice: Some(json!("none")),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        let tc = body.tool_config.expect("tool_config");
        assert_eq!(tc.function_calling_config.mode, "NONE");
    }

    #[test]
    fn generation_config_fields_populate_correctly() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            temperature: Some(0.7),
            top_p: Some(0.9),
            max_tokens: Some(512),
            stop: Some(vec!["END".into()]),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");

        let gc = body.generation_config.expect("generation_config");
        assert_eq!(gc.temperature, Some(0.7));
        assert_eq!(gc.top_p, Some(0.9));
        assert_eq!(gc.max_output_tokens, Some(512));
        assert_eq!(
            gc.stop_sequences.as_deref(),
            Some(["END".to_string()].as_slice())
        );
    }

    #[test]
    fn generation_config_omits_max_output_tokens_the_client_did_not_send() {
        let mut req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            temperature: Some(0.7),
            ..Default::default()
        };
        req.routectl_internal.max_output_tokens = 8192;

        let gc = translate("gemini:test", &req)
            .expect("translate ok")
            .generation_config
            .expect("generation_config");

        assert_eq!(gc.temperature, Some(0.7));
        assert_eq!(gc.max_output_tokens, None);
    }

    fn req_with_reasoning(r: routectl_core::ReasoningConfig) -> ChatRequest {
        ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            reasoning: Some(r),
            ..Default::default()
        }
    }

    #[test]
    fn thinking_config_from_effort_uses_budget_table() {
        let req = req_with_reasoning(routectl_core::ReasoningConfig {
            effort: Some("high".into()),
            ..Default::default()
        });
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");
        // "high" -> 24576 from the shared effort table.
        assert_eq!(tc.thinking_budget, Some(24576));
        assert_eq!(tc.include_thoughts, Some(true));
    }

    #[test]
    fn thinking_config_from_explicit_budget() {
        let req = req_with_reasoning(routectl_core::ReasoningConfig {
            max_tokens: Some(2048),
            ..Default::default()
        });
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");
        assert_eq!(tc.thinking_budget, Some(2048));
    }

    #[test]
    fn thinking_disabled_when_reasoning_enabled_false() {
        let req = req_with_reasoning(routectl_core::ReasoningConfig {
            enabled: Some(false),
            ..Default::default()
        });
        // No other generationConfig knobs set -> the whole block is None.
        assert!(
            translate("gemini:test", &req)
                .expect("translate")
                .generation_config
                .is_none()
        );
    }

    #[test]
    fn thinking_exclude_sets_include_thoughts_false() {
        let req = req_with_reasoning(routectl_core::ReasoningConfig {
            max_tokens: Some(100),
            exclude: Some(true),
            ..Default::default()
        });
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");
        assert_eq!(tc.include_thoughts, Some(false));
    }

    /// An Anthropic-ingress `thinking.display: "updates"` reaches this
    /// egress as the carrier string PLUS `exclude: Some(true)`. Gemini
    /// reads only the semantic channel, so the unmodeled display string
    /// must not change what lands on the wire.
    #[test]
    fn anthropic_updates_display_carrier_still_excludes_thoughts() {
        // Arrange
        let mut req = req_with_reasoning(routectl_core::ReasoningConfig {
            max_tokens: Some(100),
            exclude: Some(true),
            ..Default::default()
        });
        req.routectl_internal.anthropic_thinking_display = Some("updates".into());

        // Act
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");

        // Assert
        assert_eq!(tc.include_thoughts, Some(false));
    }

    // ---------------------------------------------------------------------------
    // thinkingLevel vs thinkingBudget by model generation (Gemini-3 oneof)
    // ---------------------------------------------------------------------------

    fn req_gen3_reasoning(r: routectl_core::ReasoningConfig) -> ChatRequest {
        ChatRequest {
            model: "gemini-3.5-flash".into(),
            messages: vec![make_user("hi")].into(),
            reasoning: Some(r),
            ..Default::default()
        }
    }

    #[test]
    fn gemini3_model_emits_thinking_level_not_budget() {
        // Arrange: a Gemini-3 model with an effort level.
        let req = req_gen3_reasoning(routectl_core::ReasoningConfig {
            effort: Some("high".into()),
            ..Default::default()
        });

        // Act
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");

        // Assert: level set, numeric budget absent.
        assert_eq!(tc.thinking_level.as_deref(), Some("high"));
        assert_eq!(tc.thinking_budget, None);
    }

    #[test]
    fn older_gemini_model_still_emits_thinking_budget_not_level() {
        // Arrange: a Gemini-2.5 model with the same effort.
        let req = req_with_reasoning(routectl_core::ReasoningConfig {
            effort: Some("high".into()),
            ..Default::default()
        });

        // Act
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");

        // Assert: numeric budget set, level absent.
        assert_eq!(tc.thinking_budget, Some(24576));
        assert_eq!(tc.thinking_level, None);
    }

    #[test]
    fn thinking_config_oneof_serializes_exactly_one_arm() {
        // Arrange: a Gemini-3 request whose thinkingConfig must carry the
        // level arm only, never the numeric budget.
        let req = req_gen3_reasoning(routectl_core::ReasoningConfig {
            effort: Some("medium".into()),
            ..Default::default()
        });

        // Act: serialize the assembled body to the wire shape.
        let body = translate("gemini:test", &req).expect("translate");
        let value = serde_json::to_value(&body).expect("serialize");
        let thinking = &value["generationConfig"]["thinkingConfig"];

        // Assert: thinkingLevel present, thinkingBudget absent -- the oneof
        // is never double-populated on the wire.
        assert_eq!(thinking["thinkingLevel"], "medium");
        assert!(
            thinking.get("thinkingBudget").is_none(),
            "budget arm must not serialize alongside level: {thinking}"
        );
    }

    #[test]
    fn gemini3_explicit_budget_maps_to_level() {
        // Arrange: a Gemini-3 model given a numeric budget. Gemini-3 takes
        // no numeric budget, so it is mapped onto the level scale (2048
        // falls in the medium band).
        let req = req_gen3_reasoning(routectl_core::ReasoningConfig {
            max_tokens: Some(2048),
            ..Default::default()
        });

        // Act
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");

        // Assert
        assert_eq!(tc.thinking_level.as_deref(), Some("medium"));
        assert_eq!(tc.thinking_budget, None);
    }

    #[test]
    fn gemini3_saturates_xhigh_and_max_to_high() {
        for effort in ["xhigh", "max"] {
            let req = req_gen3_reasoning(routectl_core::ReasoningConfig {
                effort: Some(effort.into()),
                ..Default::default()
            });
            let tc = translate("gemini:test", &req)
                .expect("translate")
                .generation_config
                .expect("generation_config")
                .thinking_config
                .expect("thinking_config");
            assert_eq!(
                tc.thinking_level.as_deref(),
                Some("high"),
                "{effort} must saturate to high"
            );
            assert_eq!(tc.thinking_budget, None);
        }
    }

    #[test]
    fn gemini3_dynamic_reasoning_omits_both_arms() {
        // Arrange: reasoning present but neither effort nor budget given.
        // Gemini-3 has no dynamic-level sentinel, so both arms are omitted
        // and the model applies its own default.
        let req = req_gen3_reasoning(routectl_core::ReasoningConfig::default());

        // Act
        let tc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .thinking_config
            .expect("thinking_config");

        // Assert
        assert_eq!(tc.thinking_level, None);
        assert_eq!(tc.thinking_budget, None);
        assert_eq!(tc.include_thoughts, Some(true));
    }

    #[test]
    fn gemini_generation_parsed_generically_from_id() {
        // Bare parser: reads the generation the catalog id expresses, no
        // hardcoded model list.
        assert_eq!(gemini_generation("gemini-2.5-pro"), Some(2));
        assert_eq!(gemini_generation("gemini-3.5-flash"), Some(3));
        assert_eq!(gemini_generation("models/gemini-3.1-pro-preview"), Some(3));
        assert_eq!(gemini_generation("gemini-pro"), None);
        assert!(uses_thinking_level("gemini-3.5-flash"));
        assert!(!uses_thinking_level("gemini-2.5-pro"));
        assert!(!uses_thinking_level("gemini-pro"));
    }

    #[test]
    fn response_format_json_schema_maps_to_response_schema() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            response_format: Some(json!({
                "type": "json_schema",
                "json_schema": {"schema": {"type": "object", "properties": {}}}
            })),
            ..Default::default()
        };
        let gc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config");
        assert_eq!(gc.response_mime_type.as_deref(), Some("application/json"));
        // responseSchema shares the Schema proto with tool parameters, so it
        // is cleaned: the type token is Gemini's uppercase TYPE enum.
        assert_eq!(gc.response_schema.expect("schema")["type"], "OBJECT");
    }

    #[test]
    fn response_format_pydantic_shaped_schema_is_cleaned_on_the_wire() {
        // A pydantic-emitted schema carries additionalProperties, $defs and a
        // $ref to a nested model, plus an allOf wrapper. The keywords must be
        // gone from the wire; the nested shape and the wrapped branch must
        // survive inlined and merged.
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            response_format: Some(json!({
                "type": "json_schema",
                "json_schema": {"schema": {
                    "type": "object",
                    "additionalProperties": false,
                    "$defs": {
                        "Address": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {"city": {"type": "string"}}
                        }
                    },
                    "properties": {
                        "home": {"$ref": "#/$defs/Address"},
                        "note": {"allOf": [{"type": "string"}]}
                    },
                    "required": ["home"]
                }}
            })),
            ..Default::default()
        };
        let schema = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .response_schema
            .expect("response_schema");

        assert_eq!(schema["type"], "OBJECT");
        assert!(schema.get("additionalProperties").is_none());
        assert!(schema.get("$defs").is_none());
        let home = &schema["properties"]["home"];
        assert!(home.get("$ref").is_none(), "$ref must be inlined away");
        assert_eq!(home["type"], "OBJECT");
        assert!(home.get("additionalProperties").is_none());
        assert_eq!(home["properties"]["city"]["type"], "STRING");
        let note = &schema["properties"]["note"];
        assert!(note.get("allOf").is_none());
        assert_eq!(
            note["type"], "STRING",
            "the allOf branch is merged, not lost"
        );
        assert_eq!(schema["required"], json!(["home"]));
    }

    #[test]
    fn response_format_zod_shaped_schema_drops_dollar_schema() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            response_format: Some(json!({
                "type": "json_schema",
                "json_schema": {"schema": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {"count": {"type": ["integer", "null"]}}
                }}
            })),
            ..Default::default()
        };
        let schema = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config")
            .response_schema
            .expect("response_schema");

        assert!(schema.get("$schema").is_none());
        assert!(schema.get("additionalProperties").is_none());
        assert_eq!(schema["type"], "OBJECT");
        assert_eq!(schema["properties"]["count"]["type"], "INTEGER");
        assert_eq!(schema["properties"]["count"]["nullable"], true);
    }

    #[test]
    fn response_format_json_schema_without_schema_emits_mime_only() {
        // The loss is warned at the call site; the wire keeps the JSON mime so
        // the request still asks for JSON rather than failing.
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            response_format: Some(json!({"type": "json_schema"})),
            ..Default::default()
        };
        let gc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config");
        assert_eq!(gc.response_mime_type.as_deref(), Some("application/json"));
        assert!(gc.response_schema.is_none());
    }

    #[test]
    fn response_format_json_object_sets_mime_without_schema() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            response_format: Some(json!({"type": "json_object"})),
            ..Default::default()
        };
        let gc = translate("gemini:test", &req)
            .expect("translate")
            .generation_config
            .expect("generation_config");
        assert_eq!(gc.response_mime_type.as_deref(), Some("application/json"));
        assert!(gc.response_schema.is_none());
    }

    #[test]
    fn gemini_reasoning_details_replayed_as_thought_parts() {
        // One Gemini-origin detail (replayed) + one foreign detail (skipped).
        let assistant = Message {
            role: Role::Assistant,
            content: MessageContent::Text("the answer".into()),
            refusal: None,
            reasoning: None,
            reasoning_details: vec![
                routectl_core::ReasoningDetail {
                    kind: routectl_core::ReasoningDetailKind::Text,
                    id: None,
                    format: Some(crate::gemini::GEMINI_FORMAT.to_string()),
                    index: Some(0),
                    payload: json!({"text": "prior thought", "thought_signature": "sig9"}),
                },
                routectl_core::ReasoningDetail {
                    kind: routectl_core::ReasoningDetailKind::Text,
                    id: None,
                    format: Some("anthropic-v1".to_string()),
                    index: Some(0),
                    payload: json!({"text": "foreign reasoning"}),
                },
            ],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        };
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("q"), assistant].into(),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate");
        let model_turn = body
            .contents
            .iter()
            .find(|c| c.role == "model")
            .expect("model turn");
        let thoughts: Vec<&Part> = model_turn
            .parts
            .iter()
            .filter(|p| p.thought == Some(true))
            .collect();
        assert_eq!(thoughts.len(), 1, "only the Gemini-origin detail replays");
        assert_eq!(thoughts[0].text.as_deref(), Some("prior thought"));
        assert_eq!(thoughts[0].thought_signature.as_deref(), Some("sig9"));
        // The thought part precedes the visible answer text.
        assert_eq!(
            model_turn.parts.last().unwrap().text.as_deref(),
            Some("the answer")
        );
    }

    #[test]
    fn responses_reasoning_context_mode_dropped() {
        // A Responses-ingress request carrying reasoning context/mode routed
        // to the Gemini egress does NOT emit them. The fidelity WARN for the
        // drop is emitted router-side, per dispatched target.
        let mut req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            ..Default::default()
        };
        req.provider_extras = Some(json!({"reasoning": {"context": "all_turns", "mode": "pro"}}));

        let r = translate("gemini:test", &req).expect("translate");
        let body = serde_json::to_value(&r).unwrap();
        // Merge the remainder as the real path does; managed key -> dropped.
        let mut body = body;
        merge_payload_extras(
            "gemini:test",
            &mut body,
            req.provider_extras.as_ref().unwrap(),
        );

        assert!(body.get("reasoning").is_none());
        assert!(body.get("context").is_none());
        assert!(body.get("mode").is_none());
    }

    #[test]
    fn all_seven_sampling_knobs_split_between_wire_and_one_debug_event() {
        let mut req = base_req();
        req.n = Some(3);
        req.seed = Some(42);
        req.logprobs = Some(true);
        req.top_logprobs = Some(2);
        req.logit_bias = Some(json!({"1": -100}));
        req.presence_penalty = Some(1.75);
        req.frequency_penalty = Some(-0.5);

        let mut translated = None;
        let events = routectl_testkit::capture_events(|| {
            translated = Some(translate("gemini:test", &req).expect("translate"));
        });
        let body =
            serde_json::to_value(translated.expect("translate ran inside the capture")).unwrap();
        let gc = body
            .get("generationConfig")
            .and_then(Value::as_object)
            .expect("generationConfig emitted");

        // The three translated knobs ride the wire under their documented
        // camelCase keys, with the caller's values unclamped.
        assert_eq!(gc.get("seed"), Some(&json!(42)));
        assert_eq!(gc.get("presencePenalty"), Some(&json!(1.75)));
        assert_eq!(gc.get("frequencyPenalty"), Some(&json!(-0.5)));

        // The four declined knobs reach the wire under no spelling.
        for key in [
            "n",
            "candidateCount",
            "logprobs",
            "responseLogprobs",
            "topLogprobs",
            "logit_bias",
            "logitBias",
        ] {
            assert!(
                gc.get(key).is_none(),
                "generationConfig must not carry {key}"
            );
            assert!(body.get(key).is_none(), "body must not carry {key}");
        }

        // One event, naming exactly the four dropped knobs and no value.
        let warn = sole_sampling_drop(&events, "gemini:test");
        assert_eq!(
            warn.field("dropped_fields"),
            Some(r#"["n", "logprobs", "top_logprobs", "logit_bias"]"#)
        );
        assert_eq!(warn.field("dropped_count"), Some("4"));
        assert!(
            !format!("{warn:?}").contains("-100"),
            "no caller value may be logged: {warn:?}"
        );
    }

    #[test]
    fn seed_alone_still_emits_generation_config() {
        let mut req = base_req();
        req.seed = Some(9);

        let r = translate("gemini:test", &req).expect("translate");
        let body = serde_json::to_value(&r).unwrap();

        assert_eq!(
            body.pointer("/generationConfig/seed"),
            Some(&json!(9)),
            "a request whose only config knob is seed must still emit generationConfig"
        );
    }

    #[test]
    fn presence_penalty_alone_still_emits_generation_config() {
        let mut req = base_req();
        req.presence_penalty = Some(0.25);

        let r = translate("gemini:test", &req).expect("translate");
        let body = serde_json::to_value(&r).unwrap();

        assert_eq!(
            body.pointer("/generationConfig/presencePenalty"),
            Some(&json!(0.25))
        );
    }

    #[test]
    fn frequency_penalty_alone_still_emits_generation_config() {
        let mut req = base_req();
        req.frequency_penalty = Some(-1.5);

        let r = translate("gemini:test", &req).expect("translate");
        let body = serde_json::to_value(&r).unwrap();

        assert_eq!(
            body.pointer("/generationConfig/frequencyPenalty"),
            Some(&json!(-1.5))
        );
    }

    #[test]
    fn no_sampling_warn_when_only_translated_knobs_set() {
        let mut req = base_req();
        req.seed = Some(42);
        req.presence_penalty = Some(0.5);
        req.frequency_penalty = Some(0.5);
        let mut control = base_req();
        control.n = Some(3);

        let events = routectl_testkit::capture_events(|| {
            let _ = translate("gemini:test", &req).expect("translate");
            let _ = translate(SAMPLING_CONTROL_PROVIDER, &control).expect("translate");
        });

        // The control's dropped `n` proves the capture saw the callsite.
        sole_sampling_drop(&events, SAMPLING_CONTROL_PROVIDER);
        assert!(
            sampling_drops(&events, "gemini:test").is_empty(),
            "no dropped knob must mean no sampling drop event; captured {events:?}"
        );
    }

    #[test]
    fn no_sampling_warn_when_no_sampling_field_set() {
        let req = base_req();
        let mut control = base_req();
        control.n = Some(3);

        let events = routectl_testkit::capture_events(|| {
            let _ = translate("gemini:test", &req).expect("translate");
            let _ = translate(SAMPLING_CONTROL_PROVIDER, &control).expect("translate");
        });

        // The control's dropped `n` proves the capture saw the callsite.
        sole_sampling_drop(&events, SAMPLING_CONTROL_PROVIDER);
        assert!(
            sampling_drops(&events, "gemini:test").is_empty(),
            "no dropped knob must mean no sampling drop event; captured {events:?}"
        );
    }

    #[test]
    fn payload_extras_merges_non_canonical_key() {
        let mut body = json!({"contents": []});
        let extras = json!({"safetySettings": [{"category": "HARM_CATEGORY_HATE_SPEECH"}]});
        merge_payload_extras("gemini:test", &mut body, &extras);
        assert!(
            body.get("safetySettings").is_some(),
            "safetySettings must merge in"
        );
    }

    #[test]
    fn payload_extras_drops_canonical_managed_key() {
        // `tools` is a routectl-managed canonical key (and a real Gemini
        // body key) -- payload_extras must not be allowed to clobber it.
        let mut body = json!({"contents": [], "tools": [{"functionDeclarations": []}]});
        let extras = json!({"tools": "operator-clobber", "safetySettings": []});
        merge_payload_extras("gemini:test", &mut body, &extras);
        assert!(
            body["tools"].is_array(),
            "assembled tools must be preserved"
        );
        assert!(body.get("safetySettings").is_some());
    }

    #[test]
    fn payload_extras_cannot_clobber_gemini_structural_keys() {
        // contents / generationConfig are Gemini wire-owned keys (NOT
        // canonical names), but a client can smuggle them via provider_extras
        // through an ingress. They must be dropped, not allowed to replace
        // the routectl-assembled body.
        let mut body = json!({
            "contents": [{"role": "user", "parts": [{"text": "real"}]}],
            "generationConfig": {"temperature": 0.5}
        });
        let extras = json!({
            "contents": "client-clobber",
            "generationConfig": {"temperature": 9.9},
            "systemInstruction": {"parts": [{"text": "evil"}]},
            "toolConfig": "x"
        });
        merge_payload_extras("gemini:test", &mut body, &extras);
        assert!(body["contents"].is_array(), "assembled contents preserved");
        assert_eq!(
            body["generationConfig"]["temperature"], 0.5,
            "assembled generationConfig must not be replaced"
        );
        assert!(
            body.get("systemInstruction").is_none(),
            "smuggled systemInstruction must be dropped"
        );
        assert!(body.get("toolConfig").is_none());
    }

    /// Mirror `GeminiProvider::normalize_request`'s body pipeline
    /// (translate -> serialize -> merge extras) so the merge runs against
    /// the exact assembled body an operator's `payload_extras` would hit.
    fn normalize_body(provider_id: &str, req: &ChatRequest, extras: &Value) -> Value {
        let translated = translate(provider_id, req).expect("translate");
        let mut body = serde_json::to_value(&translated).expect("serialize");
        merge_payload_extras(provider_id, &mut body, extras);
        body
    }

    #[test]
    #[traced_test]
    fn payload_extras_generation_config_topk_never_reaches_wire() {
        // An operator setting `payload_extras.generationConfig.topK` gets a
        // silent no-op today: the whole managed `generationConfig` object is
        // dropped. This pins that -- a comment cannot be gated, a test can.
        let mut req = base_req();
        // Force a real generationConfig into the body so the assertion below
        // lands on a present object rather than an absent one.
        req.max_tokens = Some(256);
        let extras = json!({ "generationConfig": { "topK": 40 } });

        let body = normalize_body("gemini:test", &req, &extras);

        let rendered = serde_json::to_string(&body).expect("render");
        assert!(
            !rendered.contains("topK"),
            "topK must not reach the wire by any path; got {rendered}"
        );
        assert!(
            body["generationConfig"].is_object(),
            "precondition: the body must carry an assembled generationConfig"
        );
        assert!(
            body["generationConfig"].get("topK").is_none(),
            "the assembled generationConfig must not gain topK"
        );
        logs_assert(|lines: &[&str]| {
            let hits = lines
                .iter()
                .filter(|l| {
                    l.contains("WARN")
                        && l.contains("payload_extras attempted to override")
                        && l.contains("generationConfig")
                })
                .count();
            if hits == 1 {
                Ok(())
            } else {
                Err(format!(
                    "expected exactly one managed-key WARN naming generationConfig, got {hits}"
                ))
            }
        });
    }

    #[test]
    fn payload_extras_safety_settings_still_reaches_wire() {
        // The correction must not over-claim in the other direction: a
        // top-level `safetySettings` extra is NOT managed and must merge in.
        let req = base_req();
        let extras = json!({
            "safetySettings": [
                { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "BLOCK_NONE" }
            ]
        });

        let body = normalize_body("gemini:test", &req, &extras);

        assert_eq!(
            body["safetySettings"][0]["category"], "HARM_CATEGORY_HARASSMENT",
            "top-level safetySettings must reach the body"
        );
    }

    // ---------------------------------------------------------------------------
    // cache_control drop-with-warn (Gemini has no caller breakpoint surface)
    // ---------------------------------------------------------------------------

    #[test]
    fn dropped_cache_surfaces_names_every_carrier() {
        // Arrange: a top-level marker AND a system-block marker.
        let mut req = base_req();
        req.cache_control = Some(CacheControl::ephemeral_5m());
        req.system = Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "sys".into(),
            cache_control: Some(CacheControl::ephemeral_5m()),
            citations: None,
            extras: serde_json::Map::new(),
        }]));

        // Act
        let surfaces = dropped_cache_surfaces(&req);

        // Assert: both surfaces reported (Gemini logs system too, unlike
        // the Responses egress).
        assert!(surfaces.contains(&"top-level"), "got: {surfaces:?}");
        assert!(surfaces.contains(&"system"), "got: {surfaces:?}");
    }

    #[test]
    fn dropped_cache_surfaces_empty_for_clean_request() {
        // Arrange: no cache_control anywhere.
        let req = base_req();

        // Act + Assert
        assert!(dropped_cache_surfaces(&req).is_empty());
    }

    #[traced_test]
    #[test]
    fn warn_fires_for_cache_control_bearing_request() {
        // Arrange: a request carrying a top-level cache_control breakpoint.
        let mut req = base_req();
        req.cache_control = Some(CacheControl::ephemeral_5m());

        // Act
        let _ = translate("gemini:test", &req).expect("translate ok");

        // Assert: the drop diagnostic fired, consistent with the other
        // cache-less egresses.
        assert!(
            logs_contain("cache_control dropped"),
            "drop diagnostic must fire when cache_control is present"
        );
    }

    #[test]
    fn no_warn_for_clean_request() {
        // Arrange: no cache_control -> no diagnostic. The marked control
        // proves the capture would have seen the diagnostic.
        let req = base_req();
        let mut control = base_req();
        control.cache_control = Some(CacheControl::ephemeral_5m());

        // Act
        let events = routectl_testkit::capture_events(|| {
            let _ = translate("gemini:test", &req).expect("translate ok");
            let _ = translate(CACHE_CONTROL_PROVIDER, &control).expect("translate ok");
        });

        // Assert
        let drops = |provider: &str| {
            events
                .iter()
                .filter(|e| e.message.contains("cache_control dropped"))
                .filter(|e| e.field("provider") == Some(provider))
                .count()
        };
        assert_eq!(
            drops(CACHE_CONTROL_PROVIDER),
            1,
            "the marked control must log its drop; captured {events:?}"
        );
        assert_eq!(
            drops("gemini:test"),
            0,
            "no drop diagnostic without a cache_control marker; captured {events:?}"
        );
    }

    // -- image translation ------------------------------------------------

    fn user_with_parts(parts: Vec<ContentPart>) -> Message {
        Message {
            role: Role::User,
            content: MessageContent::Parts(parts),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// Every `Part` the Gemini body carries for a single-part user turn.
    /// A turn whose parts are all dropped is elided from `contents`
    /// entirely (pre-existing behavior), so this flattens rather than
    /// indexing a turn that may not exist.
    fn parts_for(part: ContentPart) -> Vec<Part> {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![user_with_parts(vec![part])].into(),
            ..Default::default()
        };
        let body = translate("gemini:test", &req).expect("translate ok");
        body.contents.into_iter().flat_map(|c| c.parts).collect()
    }

    fn image_url_part(url: &str) -> ContentPart {
        ContentPart::Known(KnownContentPart::ImageUrl {
            image_url: json!({"url": url}),
            cache_control: None,
            extras: serde_json::Map::new(),
        })
    }

    fn image_source_part(source: Value) -> ContentPart {
        ContentPart::Known(KnownContentPart::Image {
            source,
            cache_control: None,
            extras: serde_json::Map::new(),
        })
    }

    #[test]
    fn data_uri_image_url_maps_to_inline_data() {
        // Arrange: the plain RFC 2397 base64 form.
        let part = image_url_part("data:image/png;base64,iVBORw0KGgo=");

        // Act
        let parts = parts_for(part);

        // Assert
        let inline = parts[0].inline_data.as_ref().expect("inlineData part");
        assert_eq!(inline.mime_type, "image/png");
        assert_eq!(inline.data, "iVBORw0KGgo=");
    }

    #[test]
    fn parameterized_data_uri_image_url_maps_to_inline_data() {
        // Arrange: RFC 2397 allows `;<param>` between the media type and the
        // `;base64` flag, and browser tooling emits `;charset=utf-8`. A
        // positional first-semicolon parse mis-reads this and would ship the
        // whole base64 payload upstream as a text part.
        let part = image_url_part("data:image/png;charset=utf-8;base64,iVBORw0KGgo=");

        // Act
        let parts = parts_for(part);

        // Assert
        let inline = parts[0].inline_data.as_ref().expect("inlineData part");
        assert_eq!(inline.mime_type, "image/png");
        assert_eq!(inline.data, "iVBORw0KGgo=");
        assert!(parts[0].text.is_none(), "must not also emit a text part");
    }

    /// URI schemes are case-insensitive (RFC 3986 sec 3.1), so `DATA:` names
    /// the same scheme as `data:`. A lowercase-only match would send this
    /// legal spelling down the text fall-through and ship the base64 payload
    /// upstream as prose -- the failure the guard exists to prevent.
    #[test]
    fn mixed_case_data_uri_scheme_maps_to_inline_data() {
        // Arrange
        let part = image_url_part("DATA:image/PNG;base64,iVBORw0KGgo=");

        // Act
        let parts = parts_for(part);

        // Assert
        let inline = parts[0].inline_data.as_ref().expect("inlineData part");
        assert_eq!(inline.mime_type, "image/png", "media type is lowercased");
        assert_eq!(inline.data, "iVBORw0KGgo=");
        assert!(parts[0].text.is_none(), "must not also emit a text part");
    }

    #[test]
    #[traced_test]
    fn unparseable_data_uri_image_url_drops_with_warn() {
        // Arrange: a data: URI with no `;base64,` separator. Passing this
        // through as text would smuggle the payload upstream as billed prose.
        let part = image_url_part("data:image/png,notbase64payload");

        // Act
        let parts = parts_for(part);

        // Assert
        assert!(parts.is_empty(), "no part may carry the data: URI onward");
        assert!(logs_contain("dropping data: image_url"));
    }

    #[test]
    #[traced_test]
    fn empty_payload_data_uri_image_url_drops_with_warn() {
        // Arrange: truncated upload -- media type present, zero bytes.
        let part = image_url_part("data:image/png;base64,");

        // Act
        let parts = parts_for(part);

        // Assert
        assert!(parts.is_empty());
        assert!(logs_contain("dropping data: image_url"));
    }

    #[test]
    fn remote_image_url_still_passes_through_as_text() {
        // Arrange: Gemini does not accept arbitrary remote URLs in
        // inlineData; forwarding the URL as text is a deliberate
        // best-effort choice and must stay.
        let part = image_url_part("https://example.com/cat.png");

        // Act
        let parts = parts_for(part);

        // Assert
        assert_eq!(
            parts[0].text.as_deref(),
            Some("https://example.com/cat.png")
        );
        assert!(parts[0].inline_data.is_none());
    }

    #[test]
    fn base64_image_source_maps_to_inline_data() {
        // Arrange: the Anthropic-shape source that genuinely carries bytes.
        let part = image_source_part(json!({
            "type": "base64",
            "media_type": "image/png",
            "data": "iVBORw0KGgo=",
        }));

        // Act
        let parts = parts_for(part);

        // Assert
        let inline = parts[0].inline_data.as_ref().expect("inlineData part");
        assert_eq!(inline.mime_type, "image/png");
        assert_eq!(inline.data, "iVBORw0KGgo=");
    }

    #[test]
    #[traced_test]
    fn url_image_source_drops_with_warn() {
        // Arrange: a legal Anthropic url-shape source, which the Anthropic
        // ingress accepts verbatim. It has no media_type and no data, so the
        // old code emitted inlineData{image/jpeg, ""} -- a JPEG with no bytes.
        let part = image_source_part(json!({
            "type": "url",
            "url": "https://example.com/cat.png",
        }));

        // Act
        let parts = parts_for(part);

        // Assert
        assert!(parts.is_empty(), "a source with no bytes must be dropped");
        assert!(logs_contain("dropping non-base64 image source"));
    }

    #[test]
    #[traced_test]
    fn base64_image_source_with_empty_data_drops_with_warn() {
        // Arrange: correct source type, truncated payload.
        let part = image_source_part(json!({
            "type": "base64",
            "media_type": "image/png",
            "data": "",
        }));

        // Act
        let parts = parts_for(part);

        // Assert
        assert!(parts.is_empty());
        assert!(logs_contain("empty data"));
    }

    /// Canonical `File.file` holds the INNER OpenAI object -- the same shape
    /// the Anthropic and Converse egresses read (`file.file_data`).
    fn file_part(file: Value) -> ContentPart {
        ContentPart::Known(KnownContentPart::File {
            file,
            cache_control: None,
            extras: serde_json::Map::new(),
        })
    }

    fn document_part(source: Value) -> ContentPart {
        ContentPart::Known(KnownContentPart::Document {
            source,
            title: None,
            citations: None,
            cache_control: None,
            extras: serde_json::Map::new(),
        })
    }

    #[test]
    fn openai_file_part_maps_to_inline_data() {
        // Arrange: the base64-upload form an OpenAI client sends.
        let part = file_part(json!({
            "filename": "report.pdf",
            "file_data": "data:application/pdf;base64,JVBERi0xLjQK",
        }));

        // Act
        let parts = parts_for(part);

        // Assert
        let inline = parts[0].inline_data.as_ref().expect("inlineData part");
        assert_eq!(inline.mime_type, "application/pdf", "mime from the URI");
        assert_eq!(inline.data, "JVBERi0xLjQK", "data: prefix stripped");
    }

    /// RFC 2397 allows omitting the media type. Only then does the filename
    /// extension get a say in the mime.
    #[test]
    fn file_part_without_uri_media_type_falls_back_to_filename() {
        // Arrange
        let part = file_part(json!({
            "filename": "report.pdf",
            "file_data": "data:;base64,JVBERi0xLjQK",
        }));

        // Act
        let parts = parts_for(part);

        // Assert
        let inline = parts[0].inline_data.as_ref().expect("inlineData part");
        assert_eq!(inline.mime_type, "application/pdf");
        assert_eq!(inline.data, "JVBERi0xLjQK");
    }

    /// Assert a drop diagnostic was emitted at WARN, not merely that the
    /// message text appears somewhere. `logs_contain` alone would stay green
    /// if a future edit downgraded these to `debug!`, which production log
    /// filtering hides -- silently restoring the invisible-content-loss the
    /// drop-with-warn behavior exists to prevent.
    fn assert_warned(events: &[routectl_testkit::CapturedEvent], needle: &str) {
        assert!(
            events
                .iter()
                .any(|e| e.level == tracing::Level::WARN && e.message.contains(needle)),
            "expected a WARN containing {needle:?}; got {:?}",
            events
                .iter()
                .map(|e| (e.level, e.message.as_str()))
                .collect::<Vec<_>>()
        );
    }

    /// Assert an expected-transform diagnostic was emitted exactly once, at
    /// DEBUG: one record per request, kept out of the default WARN stream.
    fn assert_debug_once(events: &[routectl_testkit::CapturedEvent], needle: &str) {
        let matching: Vec<_> = events
            .iter()
            .filter(|e| e.message.contains(needle))
            .map(|e| e.level)
            .collect();
        assert_eq!(
            matching,
            vec![tracing::Level::DEBUG],
            "expected exactly one DEBUG containing {needle:?}; got {:?}",
            events
                .iter()
                .map(|e| (e.level, e.message.as_str()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn file_id_only_file_part_drops_with_warn() {
        // Arrange: the previously-uploaded reference form carries no bytes.
        let part = file_part(json!({"file_id": "file-abc123"}));

        // Act
        let mut parts = Vec::new();
        let events = routectl_testkit::capture_events(|| parts = parts_for(part));

        // Assert
        assert!(parts.is_empty(), "a reference-only file part has no bytes");
        assert_warned(&events, "dropping file part");
    }

    #[test]
    fn non_data_uri_file_data_drops_with_warn() {
        // Arrange: file_data that is not an RFC 2397 base64 URI. Emitting it
        // verbatim would ship unparseable bytes as a document part.
        let part = file_part(json!({
            "filename": "report.pdf",
            "file_data": "https://example.com/report.pdf",
        }));

        // Act
        let mut parts = Vec::new();
        let events = routectl_testkit::capture_events(|| parts = parts_for(part));

        // Assert
        assert!(parts.is_empty());
        assert_warned(&events, "dropping file part");
    }

    #[test]
    fn text_document_source_takes_the_text_fast_path() {
        // Arrange
        let part = document_part(json!({"type": "text", "text": "hello doc"}));

        // Act
        let parts = parts_for(part);

        // Assert
        assert_eq!(parts[0].text.as_deref(), Some("hello doc"));
        assert!(parts[0].inline_data.is_none());
    }

    #[test]
    fn base64_document_source_maps_to_inline_data() {
        // Arrange
        let part = document_part(json!({
            "type": "base64",
            "media_type": "application/pdf",
            "data": "JVBERi0xLjQK",
        }));

        // Act
        let parts = parts_for(part);

        // Assert
        let inline = parts[0].inline_data.as_ref().expect("inlineData part");
        assert_eq!(inline.mime_type, "application/pdf");
        assert_eq!(inline.data, "JVBERi0xLjQK");
    }

    #[test]
    fn url_document_source_drops_with_warn() {
        // Arrange: a legal Anthropic url-shape source, which the Anthropic
        // ingress accepts verbatim. It has no bytes, so the old code emitted
        // inlineData{application/pdf, ""} -- a zero-byte PDF.
        let part = document_part(json!({
            "type": "url",
            "url": "https://example.com/report.pdf",
        }));

        // Act
        let mut parts = Vec::new();
        let events = routectl_testkit::capture_events(|| parts = parts_for(part));

        // Assert
        assert!(parts.is_empty(), "a source with no bytes must be dropped");
        assert_warned(&events, "dropping non-base64 document source");
    }

    #[test]
    fn base64_document_source_with_empty_data_drops_with_warn() {
        // Arrange: correct source type, truncated payload.
        let part = document_part(json!({
            "type": "base64",
            "media_type": "application/pdf",
            "data": "",
        }));

        // Act
        let mut parts = Vec::new();
        let events = routectl_testkit::capture_events(|| parts = parts_for(part));

        // Assert
        assert!(parts.is_empty());
        assert_warned(&events, "dropping base64 document source with empty data");
    }

    fn redacted_thinking_part(data: &str) -> ContentPart {
        ContentPart::Known(KnownContentPart::RedactedThinking {
            data: data.into(),
            extras: serde_json::Map::new(),
        })
    }

    fn thinking_part(thinking: &str) -> ContentPart {
        ContentPart::Known(KnownContentPart::Thinking {
            thinking: thinking.into(),
            signature: None,
            extras: serde_json::Map::new(),
        })
    }

    #[test]
    fn redacted_thinking_part_drops_with_warn() {
        // Arrange: Gemini's Part has no redacted-thinking slot.
        let part = redacted_thinking_part("AAECAwQF");

        // Act
        let mut parts = Vec::new();
        let events = routectl_testkit::capture_events(|| parts = parts_for(part));

        // Assert
        assert!(
            parts.is_empty(),
            "a redacted-thinking part has no wire slot"
        );
        assert_debug_once(&events, "dropping redacted-thinking part");
    }

    #[test]
    fn ordinary_thinking_part_survives_with_no_warn() {
        // Arrange: the positive control -- an un-redacted thinking part
        // travels the sibling `Thinking` arm, which must stay unaffected.
        let part = thinking_part("reasoning about the answer");

        // Act
        let mut parts = Vec::new();
        let events = routectl_testkit::capture_events(|| parts = parts_for(part));

        // Assert
        assert_eq!(parts.len(), 1, "an ordinary thinking part must survive");
        assert!(
            !events.iter().any(|e| e.level == tracing::Level::WARN
                || e.message.contains("redacted-thinking")),
            "an ordinary thinking part must not warn or report a redacted drop: {events:?}"
        );
    }

    fn make_other(tag: &str, text: &str) -> Message {
        Message {
            role: Role::Other(tag.to_string()),
            content: MessageContent::Text(text.into()),
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// An unrecognized role forwards its content as a "user" turn and
    /// emits exactly one DEBUG naming the original tag.
    #[test]
    fn unrecognized_role_forwards_as_user_with_debug() {
        // Arrange
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_other("narrator", "hello there")].into(),
            ..Default::default()
        };

        // Act
        let mut contents = Vec::new();
        let events = routectl_testkit::capture_events(|| {
            contents = build_contents(
                "prov",
                &req,
                &mut GeminiDropTally::default(),
                &mut SystemTurnPlacement::default(),
                &mut ClientFingerprintStripTally::default(),
            )
            .unwrap();
        });

        // Assert
        assert_eq!(contents.len(), 1, "the turn must survive translation");
        assert_eq!(
            contents[0].role, "user",
            "must forward as the closest legal role"
        );
        let debug_events: Vec<_> = events
            .iter()
            .filter(|e| e.level == tracing::Level::DEBUG && e.field("role") == Some("narrator"))
            .collect();
        assert_eq!(
            debug_events.len(),
            1,
            "exactly one DEBUG must name the dropped role tag, got: {events:?}"
        );
    }

    /// Sibling positive control: a recognized `Role::User` turn takes the
    /// ordinary path and emits no such DEBUG, proving the assertion above
    /// actually exercises the `Role::Other` arm rather than firing regardless
    /// of role.
    #[test]
    fn known_user_role_emits_no_unrecognized_role_debug() {
        // Arrange
        let req = base_req();

        // Act
        let mut contents = Vec::new();
        let events = routectl_testkit::capture_events(|| {
            contents = build_contents(
                "prov",
                &req,
                &mut GeminiDropTally::default(),
                &mut SystemTurnPlacement::default(),
                &mut ClientFingerprintStripTally::default(),
            )
            .unwrap();
        });

        // Assert
        assert_eq!(contents.len(), 1);
        assert_eq!(contents[0].role, "user");
        assert!(
            !events
                .iter()
                .any(|e| e.message.contains("unrecognized message role")),
            "a recognized role must not trip the unrecognized-role fallback, got: {events:?}"
        );
    }

    // The three-assertion pinning set for every counted drop, plus the lane
    // denominator, lives in a sibling fragment so this file stays navigable.
    include!("request_drop_counter_tests.rs");
    include!("request_tool_result_media_tests.rs");
    include!("request_fingerprint_tests.rs");
    include!("request_extras_boundary_tests.rs");
    include!("request_later_system_turn_tests.rs");
}
