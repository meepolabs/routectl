//! InvokeModel adapter -- vendor-specific request body, with Anthropic
//! Messages JSON for Claude models.
//!
//! For Anthropic on Bedrock, the body shape is identical to the
//! Anthropic Messages API except:
//!   - `anthropic_version` is `"bedrock-2023-05-31"` (Bedrock-specific
//!     version string) and lives in the BODY, not in a header.
//!   - No auth headers (replaced by SigV4 signing on the HTTP layer).
//!   - Beta flags travel in the body's `anthropic_beta` array.
//!
//! We delegate body construction to `anthropic_api::request::normalize`
//! so the reasoning / cache_control / tool-use logic stays in one place,
//! then patch the result for Bedrock-specific fields.
//!
//! Response parsing is a direct call to `anthropic_api::response::normalize`
//! -- the Bedrock InvokeModel response shape for Anthropic models is
//! identical to the Anthropic Messages API response shape (which is
//! the whole point of the Invoke shape: pure passthrough).

use serde_json::Value;

use routectl_core::wire_check::{EditKind, EditSite, EgressKind};
use routectl_core::{
    ChatRequest, ChatResponse, Error, MessageContent, Result, Role, sanitize_for_log,
};

use crate::allowed_tools::{ListConversion, convert_list};
use crate::anthropic_api::wire_edits;

use super::BedrockConfig;
use super::betas::{operator_floor, withhold_betas};

/// The Bedrock-required `anthropic_version` body field. Distinct from
/// the Anthropic API's `anthropic-version: 2023-06-01` header.
const BEDROCK_ANTHROPIC_VERSION: &str = "bedrock-2023-05-31";

/// Provider-kind discriminator string for this Bedrock shape, read back by
/// `BedrockApiShape::provider_kind_str`.
pub(crate) const PROVIDER_KIND: &str = routectl_core::provider_kind::trace::BEDROCK_INVOKE;

/// The lane spelling every translation counter call on this egress uses.
/// Bound to `PROVIDER_KIND` so the telemetry lane and the `provider_kind=`
/// tracing field can never drift apart. A lane of its own, never the
/// anthropic lane: the body is assembled by the shared Anthropic normalizer,
/// but crediting that lane would mix Bedrock's volume into its rates.
pub(crate) const LANE: &str = PROVIDER_KIND;

/// Build the InvokeModel request body from a routectl `ChatRequest`.
///
/// For Anthropic Claude models the body is Anthropic Messages JSON
/// patched with Bedrock-specific fields. For non-Anthropic Bedrock-hosted
/// vendors, prefer Converse (vendor-neutral) -- the InvokeModel adapter
/// here does not currently shape Mistral/Llama/Cohere bodies.
///
/// No media-URL check runs here, unlike the Bedrock Mantle lanes. The AWS
/// InvokeModel Claude Messages request reference
/// (<https://docs.aws.amazon.com/bedrock/latest/userguide/model-parameters-anthropic-claude-messages-request-response.html>)
/// documents `base64` as the only image `source.type`, so Invoke has no
/// documented member it fetches; a url or S3 source is forwarded and the
/// upstream judges it.
pub fn normalize_request(cfg: &BedrockConfig, req: &ChatRequest) -> Result<Value> {
    let _observation = crate::translation_drop_metrics::ObservationScope::enter(req);
    // The one point every Invoke request passes exactly once, on both the Ok
    // and the Err arm, ahead of the first fallible step: this lane's
    // request-volume DENOMINATOR. Exactly one call site per lane.
    crate::translation_drop_metrics::record_translation_lane_seen(LANE);
    crate::tool_calls::refuse_past_freeform_calls(&cfg.id, &req.messages)?;
    count_plaintext_reasoning(&cfg.id, req);
    count_own_search_blocks(&cfg.id, req);
    let listed = convert_list(EgressKind::BedrockInvoke, &cfg.model_id, req);
    if let Some(listed) = &listed {
        count_allowed_list(&cfg.id, listed);
    }
    let req = listed.as_ref().map_or(req, |listed| &listed.request);
    let mut response_format = crate::anthropic_api::request::ResponseFormatTally::default();
    let mut foreign = crate::anthropic_api::request::ForeignDialectExtraTally::default();
    let mut system_parts = crate::anthropic_api::request::SystemPartDropTally::default();
    let mut hosted = crate::anthropic_api::request::HostedToolWithholdTally::default();
    let mut marker_members = crate::anthropic_api::request::CacheMarkerMemberTally::default();
    let mut tool_media = crate::anthropic_api::request::ToolResultMediaTally::default();
    // The same withheld set and operator floor the body beta withhold below
    // applies, so a member ships exactly when its gating beta does.
    let beta_gated = crate::beta_withhold::withheld_marker_members(
        &req.routectl_internal.withheld_betas,
        operator_floor(req),
    );
    let assembled = crate::anthropic_api::request::normalize_deferring_format_key_warn(
        &cfg.id,
        req,
        // Bedrock does not emulate context_management beta; no cache.
        false,
        None,
        // Bedrock Invoke is never the genuine Anthropic host: this lane
        // egresses to a Bedrock endpoint, so a routectl reasoning
        // envelope in a `redacted_thinking` block rides through
        // byte-for-byte. Stated EXPLICITLY here rather than inherited, so
        // the passthrough cannot be flipped by a default changing
        // elsewhere.
        false,
        // Bedrock InvokeModel accepts a mid-conversation `role: "system"`
        // turn on every Claude model a 2026-11-10 capture tried, so each turn
        // after the leading run, tool_addition / tool_removal blocks
        // included, is placed as on anthropic-api. With no
        // top-level system the shared assembly lifts the leading run into
        // one. Stated EXPLICITLY so a default changing elsewhere cannot flip
        // this lane.
        true,
        // No identity cloak runs on this lane.
        false,
        // The fingerprint strip inside the shared assembly is real here too,
        // and this lane does not count it yet: the Invoke seam strips the
        // fingerprint again on the assembled body below, so a per-request
        // count needs those surfaces sharing one tally. Recording it against
        // the anthropic lane instead would credit that lane with this one's
        // volume, so the tally is driven and dropped.
        &mut crate::anthropic_api::request::ClientFingerprintStripTally::default(),
        // The hosted web search withhold is counted on this lane below; the
        // hosted-MCP withhold in the same tally still happens on this lane's
        // body and is not counted on it yet.
        &mut hosted,
        &mut response_format,
        &mut foreign,
        &mut system_parts,
        crate::anthropic_api::request::MarkerMembers {
            beta_gated: &beta_gated,
            tally: &mut marker_members,
        },
        &mut tool_media,
    );
    // Flushed on BOTH arms of the assembly, so a request that dropped its
    // directive and then failed is still in the numerator its denominator
    // already counted.
    flush_response_format_tally(&response_format);
    flush_foreign_dialect_tally(&cfg.id, &foreign);
    flush_system_part_tally(&cfg.id, &system_parts);
    flush_hosted_web_search_tally(&hosted, req);
    flush_freeform_tally(&hosted);
    flush_builtin_tally(&hosted, req);
    flush_marker_member_tally(&cfg.id, &marker_members);
    flush_tool_result_media_tally(&cfg.id, &tool_media);
    let (mut body, deferred, origins) = assembled?;
    count_reasoning_remainder(&cfg.id, req, &body);
    let obj = body.as_object_mut().ok_or_else(|| {
        Error::Internal(format!(
            "provider `{}`: anthropic_api::request assembly returned non-object",
            cfg.id
        ))
    })?;

    // Bedrock requires the body-side anthropic_version. Override
    // anything the upstream normalizer may have added.
    obj.insert(
        "anthropic_version".into(),
        Value::String(BEDROCK_ANTHROPIC_VERSION.into()),
    );
    declare_anthropic_version(req);

    // Keep only the first occurrence of each flag. The router has already
    // unioned the operator's `header_extras` pins into the client list, and
    // the withhold below spares every pinned flag, so it is never removed.
    let deduped = dedup_betas(obj.get("anthropic_beta"));
    if !deduped.is_empty() {
        obj.insert("anthropic_beta".into(), Value::Array(deduped));
    }

    // Drop the request's withheld client flags (the router fills that set
    // from its seed and learned beta verdicts); every other flag reaches the
    // wire verbatim, and the operator floor is never withheld.
    withhold_client_betas(cfg, req, obj);

    // Stream flag is decided at HTTP level (different endpoint suffix),
    // not via a body field, so strip any leftover.
    let tap = wire_edits::tap_of(req);
    obj.remove("stream");
    wire_edits::declare_stream_strip(tap, req.stream);

    // Drop the Claude Code billing/attribution system block before the
    // body hits AWS. The body is in Anthropic wire shape (the shared
    // anthropic_api normalizer forwards `system` verbatim, which is
    // correct for the all-Anthropic path), but Bedrock is a third-party
    // upstream, so the client fingerprint the block carries must not
    // leave routectl here.
    strip_billing_system_field(&cfg.id, obj);

    // Drop the Anthropic `metadata` block before the body hits AWS. It
    // carries the client fingerprint (`user_id`, `account_uuid`) lifted
    // from the inbound request via the Anthropic ingress forward-compat
    // sweep (provider_extras -> body, merged inside the shared
    // normalizer above). Bedrock is always a third-party upstream, so
    // the CLIENT-path strip is unconditional. The operator's own
    // `payload_extras` `metadata` is restored: that is the operator's
    // choice, not a client fingerprint.
    strip_client_metadata(req, obj);

    // AWS Bedrock InvokeModel REJECTS a top-level `cache_control` body
    // field with HTTP 400 ("Extra inputs are not permitted") -- proven by
    // a live probe. The shared anthropic_api normalizer emits the
    // canonical `req.cache_control` as a top-level marker (correct for
    // Anthropic-direct, which honors it). Bedrock InvokeModel for
    // Anthropic instead honors a PER-BLOCK marker inside a content block,
    // where a single marker caches all prefixes up to ~20 blocks before
    // it. Lower the top-level marker to the last eligible block of a user
    // or assistant message (a `system` turn is never a target).
    let lowered = lower_top_level_cache_control_to_per_block(&cfg.id, obj)?;
    let client_message = match &lowered {
        Some(Lowered::Placed(placement)) => client_message_of(req, &origins, obj, placement),
        _ => None,
    };
    declare_cache_marker_lowering(tap, lowered, client_message);

    // Bedrock's InvokeModel takes the model identifier in the URL path
    // (`/model/{model_id}/invoke`), not the body. The Anthropic API
    // path requires it in the body, which `anthropic_api::request::
    // normalize` honors -- but Bedrock's strict-schema validator
    // rejects a body-side `model` with "Extra inputs are not
    // permitted". Strip it here on the Bedrock-Invoke seam.
    if obj.remove("model").is_some() {
        wire_edits::declare(tap, EditSite::UrlFieldRelocate, "/model", EditKind::Remove);
    }

    // Anthropic (and Invoke, carrying its body) rejects a tool_choice with
    // nothing to select. Remove an orphaned tool_choice on the body that
    // actually ships.
    super::body_fields::drop_orphan_tool_choice(
        &cfg.id,
        obj,
        super::body_fields::FilterContext::InvokeBody,
    );

    deferred.warn(&cfg.id);

    // Body-implied union (`beta_withhold::body_implied_betas`, empty on
    // Invoke today) and the beta assembly record, LAST so both read the body
    // that actually ships, and AFTER the withhold, so a withheld entry cannot
    // drop a flag the shipped body implies.
    if let Some(obj) = body.as_object_mut() {
        super::betas::union_and_deposit_betas(cfg, req, super::BedrockApiShape::Invoke, obj);
        super::betas::declare_invoke_body_betas(req, obj);
        super::body_fields::drop_unrepresentable_body_fields(
            &cfg.id,
            obj,
            super::body_fields::FilterContext::InvokeBody,
        );
    }
    crate::withheld_capability::report_withheld(
        req,
        crate::withheld_capability::ShippedControls::anthropic_shape(&body),
    );

    Ok(body)
}

/// Structured WARN on a 4xx other than 429 whose Invoke body carried mid-conversation
/// `role: "system"` turns, the Invoke twin of the anthropic-api line: the
/// shape is position-gated and model-gated upstream, so it is a candidate
/// cause no other log field names. A 429 says nothing about the body.
/// Carries the provider id, the status, a
/// bounded count and whether the body's `anthropic_beta` held the
/// mid-conversation-system flag; no message content.
pub(crate) fn log_system_role_turns_on_4xx(provider_id: &str, status: u16, body: &Value) {
    let system_role_turn_count =
        crate::anthropic_api::AnthropicApiProvider::count_system_role_turns(body);
    if !(400..500).contains(&status) || status == 429 || system_role_turn_count == 0 {
        return;
    }
    let has_mid_conversation_system_beta = body
        .get("anthropic_beta")
        .and_then(Value::as_array)
        .is_some_and(|flags| {
            flags.iter().any(|flag| {
                flag.as_str()
                    == Some(routectl_core::identity::anthropic::MID_CONVERSATION_SYSTEM_BETA)
            })
        });
    tracing::warn!(
        provider = %provider_id,
        status,
        system_role_turn_count,
        has_mid_conversation_system_beta,
        "bedrock-invoke 4xx on a body carrying mid-conversation system turns: \
         the wire role is position-gated (a system turn must precede an \
         assistant turn or end the array) and model-gated upstream",
    );
}

/// Declare the client's list of allowed tools rewritten or removed, and count
/// it once when the choice sent in its place says less.
/// TRANSLATION-DROP: lane=bedrock-invoke class=tool_choice_shape_unrepresentable test=a_list_that_demands_nothing_or_allows_nothing_that_is_sent_is_counted_once
fn count_allowed_list(provider_id: &str, listed: &ListConversion) {
    let is_lossy = listed.account(EditSite::DialectFieldStrip);
    if is_lossy && !listed.request.routectl_internal.background_probe {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "tool_choice_shape_unrepresentable",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-invoke egress: dropping a list of allowed tools; this format has none",
        );
    }
}

/// Declare the body `anthropic_version` this seam writes: an Add when the
/// client sent none, a Rewrite when it sent another value.
fn declare_anthropic_version(req: &ChatRequest) {
    let client = req
        .provider_extras
        .as_ref()
        .and_then(|extras| extras.get("anthropic_version"));
    let kind = match client {
        None => EditKind::Add,
        Some(v) if v.as_str() == Some(BEDROCK_ANTHROPIC_VERSION) => return,
        Some(_) => EditKind::Rewrite,
    };
    wire_edits::declare(
        wire_edits::tap_of(req),
        EditSite::RequiredFieldDefault,
        "/anthropic_version",
        kind,
    );
}

/// Count this request's `response_format` losses on the Invoke lane.
/// TRANSLATION-DROP: lane=bedrock-invoke class=response_format_keys_unrepresentable test=response_format_name_and_strict_count_once_on_the_invoke_lane
fn flush_response_format_tally(tally: &crate::anthropic_api::request::ResponseFormatTally) {
    if tally.unrecognized() {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "response_format_unrepresentable",
        );
    }
    if tally.format_keys_lost() {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "response_format_keys_unrepresentable",
        );
    }
}

/// Count this request's foreign-dialect client extras on the Invoke lane.
/// The shared Anthropic assembly withheld them: the Invoke body is Anthropic
/// Messages JSON, which refuses another dialect's keys as extra inputs.
/// TRANSLATION-DROP: lane=bedrock-invoke class=foreign_dialect_extra test=foreign_dialect_extras_are_absent_from_every_anthropic_shape_egress_and_counted_once
fn flush_foreign_dialect_tally(
    provider_id: &str,
    tally: &crate::anthropic_api::request::ForeignDialectExtraTally,
) {
    if tally.dropped() {
        crate::translation_drop_metrics::record_translation_drop(LANE, "foreign_dialect_extra");
        tracing::debug!(
            provider = %provider_id,
            keys = %tally.keys_for_log(),
            "bedrock-invoke egress: client extras from another ingress dialect dropped",
        );
    }
}

/// Count this request's withheld Responses hosted web search tool on the
/// Invoke lane and report it on the attempt's translation report. The shared
/// Anthropic assembly withheld it: Bedrock refuses the whole request on that
/// tool type. A background probe records nothing.
/// TRANSLATION-DROP: lane=bedrock-invoke class=hosted_web_search_unrepresentable test=a_bedrock_invoke_withhold_counts_once_on_its_own_lane
fn flush_hosted_web_search_tally(
    tally: &crate::anthropic_api::request::HostedToolWithholdTally,
    req: &ChatRequest,
) {
    if tally.web_search_withheld() && !req.routectl_internal.background_probe {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "hosted_web_search_unrepresentable",
        );
        crate::anthropic_api::request::report_tools_withheld(tally.web_search_keys(), req);
    }
}

/// Whether the Invoke body leaves out `req.tool_choice`: by the rule of the
/// Anthropic-shaped body it is built from, or as a demand for a call with no
/// tool at all, which this lane removes even when the client declared none.
pub fn withholds_choice(req: &ChatRequest) -> bool {
    crate::anthropic_api::request::withholds_choice(req)
        || routectl_core::tool_def::demands_a_call_without_tools(req, |td| {
            crate::anthropic_api::request::carries_tool(req, td)
        })
}

/// Count this request's withheld freeform tool on the Invoke lane.
/// TRANSLATION-DROP: lane=bedrock-invoke class=freeform_tool_unrepresentable test=an_anthropic_shaped_freeform_withhold_counts_once_on_its_own_lane
fn flush_freeform_tally(tally: &crate::anthropic_api::request::HostedToolWithholdTally) {
    if tally.freeform_withheld() {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "freeform_tool_unrepresentable",
        );
    }
}

/// Count this request's withheld tools that are no functions on the Invoke
/// lane, and report them: its client's format is not Anthropic's. The tally
/// holds none for a background probe.
/// TRANSLATION-DROP: lane=bedrock-invoke class=builtin_tool_unrepresentable test=the_loss_is_counted_reported_and_logged_once_and_each_tool_is_declared
fn flush_builtin_tally(
    tally: &crate::anthropic_api::request::HostedToolWithholdTally,
    req: &ChatRequest,
) {
    if tally.builtin_withheld() {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "builtin_tool_unrepresentable",
        );
        crate::anthropic_api::request::report_tools_withheld(tally.builtin_keys(), req);
    }
}

/// Count this request's removed cache-marker members on the Invoke lane. The
/// shared Anthropic assembly removed them: the request withholds their gating
/// beta from this lane, or is of another dialect. Names keys, never values.
/// TRANSLATION-DROP: lane=bedrock-invoke class=cache_control_members_dropped test=a_withheld_scope_beta_drops_scope_on_invoke_and_keeps_an_unrelated_member
fn flush_marker_member_tally(
    provider_id: &str,
    tally: &crate::anthropic_api::request::CacheMarkerMemberTally,
) {
    if tally.dropped() {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "cache_control_members_dropped",
        );
        tracing::debug!(
            provider = %provider_id,
            members = %tally.names_for_log(),
            "bedrock-invoke egress: cache_control members dropped; this lane withholds their \
             beta or the request is of another dialect",
        );
    }
}

/// Declare a Responses client's reasoning remainder removed from the body
/// and count the request once on the Invoke lane when a control in it has no
/// slot here.
/// TRANSLATION-DROP: lane=bedrock-invoke class=reasoning_controls_unrepresentable test=responses_reasoning_controls_count_once_and_are_declared_on_the_invoke_lane
fn count_reasoning_remainder(provider_id: &str, req: &ChatRequest, body: &Value) {
    let display = body.pointer("/thinking/display").and_then(Value::as_str);
    if crate::responses_reasoning::account_reasoning_remainder(req, display) {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "reasoning_controls_unrepresentable",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-invoke egress: Responses reasoning controls dropped; the body has no slot \
             for them",
        );
    }
}

/// Remove this request's plain-text prior-turn reasoning, which the Invoke
/// body replays only as signed thinking blocks, and count the loss once on
/// the Invoke lane.
/// TRANSLATION-DROP: lane=bedrock-invoke class=reasoning_plaintext_unsupported test=plain_text_history_reasoning_counts_once_and_is_declared_on_the_invoke_lane
fn count_plaintext_reasoning(provider_id: &str, req: &ChatRequest) {
    if crate::anthropic_api::request::strip_plaintext_reasoning(req) {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "reasoning_plaintext_unsupported",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-invoke egress: plain-text history reasoning dropped; the body replays \
             only signed thinking blocks",
        );
    }
}

/// Declare the search blocks an earlier OpenAI reply was converted to left out
/// of the body and count the request once on the Invoke lane when it holds
/// one: Claude refuses a search result without its own encrypted copy. The
/// shared Anthropic assembly leaves them out.
/// TRANSLATION-DROP: lane=bedrock-invoke class=foreign_search_result test=converted_search_blocks_are_declared_and_counted_once_on_every_claude_lane
fn count_own_search_blocks(provider_id: &str, req: &ChatRequest) {
    if crate::hosted_search::declare_own_blocks_left_out(req) {
        crate::translation_drop_metrics::record_translation_drop(LANE, "foreign_search_result");
        tracing::debug!(
            provider = %provider_id,
            "bedrock-invoke egress: dropping search blocks converted from another provider's reply",
        );
    }
}

/// Count this request's dropped non-text system-turn parts on the Invoke
/// lane. The shared Anthropic assembly lifted the turn's text into the
/// `system` field, which carries text only.
fn flush_system_part_tally(
    provider_id: &str,
    tally: &crate::anthropic_api::request::SystemPartDropTally,
) {
    if tally.dropped() {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "system_part_unrepresentable",
        );
        tracing::debug!(
            provider = %provider_id,
            "bedrock-invoke egress: non-text parts of a system-role turn dropped; the system \
             field carries text only",
        );
    }
}

/// Count this request's dropped tool-result media on the Invoke lane. The
/// shared Anthropic assembly replaced a tool turn's inline file bytes that
/// have no document form with the media placeholder.
/// TRANSLATION-DROP: lane=bedrock-invoke class=tool_result_media_unrepresentable test=a_tool_turn_inline_file_without_a_document_form_becomes_the_placeholder_on_invoke
fn flush_tool_result_media_tally(
    provider_id: &str,
    tally: &crate::anthropic_api::request::ToolResultMediaTally,
) {
    if tally.dropped() {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "tool_result_media_unrepresentable",
        );
        tracing::warn!(
            provider = %provider_id,
            "bedrock-invoke egress: dropping tool result file bytes with no document form; a \
             placeholder keeps their position",
        );
    }
}

/// Apply the shared Bedrock beta withhold to the body and count a withheld
/// client flag once per request, not once per flag.
fn withhold_client_betas(
    cfg: &BedrockConfig,
    req: &ChatRequest,
    obj: &mut serde_json::Map<String, Value>,
) {
    // The router put each withheld flag in the set because its seed or a
    // learned verdict says this lane's upstream rejects it, so the upstream
    // compels the loss.
    // TRANSLATION-DROP: lane=bedrock-invoke class=anthropic_beta_rejected_by_bedrock test=invoke_rejected_beta_withhold_bumps_the_drop_counter_once
    if withhold_betas(
        &cfg.id,
        obj,
        &req.routectl_internal.withheld_betas,
        operator_floor(req),
    ) {
        crate::translation_drop_metrics::record_translation_drop(
            LANE,
            "anthropic_beta_rejected_by_bedrock",
        );
    }
}

/// Drop the Claude Code billing/attribution block from the assembled
/// Anthropic-shape `system` body field. Handles both wire shapes: a flat
/// string `system` and an array of `{type:"text", text}` blocks. Removes
/// the `system` key entirely when nothing survives. Reuses the canonical
/// predicate in `crate::system_filter` for the prefix match.
fn strip_billing_system_field(id: &str, obj: &mut serde_json::Map<String, Value>) {
    let Some(system) = obj.get("system") else {
        return;
    };
    // `Some(v)` -> replace `system` with `v`; `None` -> remove `system`.
    // We only reach the assignment when a billing block was found, so the
    // event fires exactly when the body actually changes.
    let replacement: Option<Value> = match system {
        Value::String(s) if crate::system_filter::is_billing_attribution_block(s) => None,
        Value::Array(blocks) => {
            let kept: Vec<Value> = blocks
                .iter()
                .filter(|b| {
                    let text = b.get("text").and_then(Value::as_str).unwrap_or("");
                    !crate::system_filter::is_billing_attribution_block(text)
                })
                .cloned()
                .collect();
            if kept.len() == blocks.len() {
                return;
            }
            if kept.is_empty() {
                None
            } else {
                Some(Value::Array(kept))
            }
        }
        // A normal string system, or a non-string/non-array shape: nothing
        // to strip.
        _ => return,
    };
    tracing::debug!(
        provider = id,
        "bedrock-invoke egress: Claude Code billing/attribution system block dropped",
    );
    match replacement {
        Some(v) => {
            obj.insert("system".into(), v);
        }
        None => {
            obj.remove("system");
        }
    }
}

/// Drop the client-fingerprint `metadata` block from the assembled
/// Bedrock-Invoke body and restore the operator's own value
/// (`crate::operator_extras::operator_value`). The removal is declared on the wire tap
/// but not counted: this lane's fingerprint surfaces do not share one
/// per-request tally yet.
fn strip_client_metadata(req: &ChatRequest, obj: &mut serde_json::Map<String, Value>) {
    let key = super::CLIENT_FINGERPRINT_METADATA_KEY;
    let operator = crate::operator_extras::operator_value(req, key);
    obj.remove(key);
    if crate::operator_extras::client_value_differs(req, key, operator.as_ref()) {
        crate::operator_extras::declare_client_value_strip(req, key, operator.as_ref());
    }
    if let Some(v) = operator {
        obj.insert(key.to_string(), v);
    }
}

/// Lower a TOP-LEVEL `cache_control` body field to a PER-BLOCK marker on
/// the last cache_control-eligible content block. Bedrock Invoke rejects
/// a top-level `cache_control` with a 400, so the field never ships; the
/// per-block re-placement preserves the caller's caching intent.
///
/// The re-placement is computed on a CLONE of the messages array, the
/// resulting full breakpoint sequence is re-validated against the
/// canonical invariants, and only a valid arrangement is committed. The
/// pre-lowering validation in `anthropic_api::request::normalize` checked
/// a DIFFERENT arrangement (with the top-level marker, no per-block
/// insertion), so the lowered shape -- which can interact with an
/// already-marked forward-compat `Other` block the insertion scan skips
/// -- must be re-checked here before it ships.
///
/// Outcomes:
/// - `Ok(None)`: there was no top-level marker; `obj` is untouched.
/// - `Ok(Some(Lowered::Placed(_)))`: the top-level marker was removed and
///   lowered onto a block (or the last eligible block already carried one).
/// - `Ok(Some(Lowered::Dropped))`: the top-level marker was removed and
///   nothing could host it (no messages array, no eligible block). The
///   top-level form is broken on this wire, so re-emitting it is never
///   correct.
/// - `Err`: the lowered arrangement breaks a breakpoint rule. The caller's
///   top-level marker is restored first, so `obj` is left unmutated, and
///   the validator's error is returned rather than trimming the marker.
///
/// SEED-VERDICT: acceptance-seed -- the lowered breakpoint is accepted, so no
/// rejection could retire the lowering, and it moves the cache breakpoint:
/// prefix-changing, retirable only by a canary showing the top-level marker
/// accepted, and no canary samples this site yet.
fn lower_top_level_cache_control_to_per_block(
    provider_id: &str,
    obj: &mut serde_json::Map<String, Value>,
) -> Result<Option<Lowered>> {
    // Removed up front; the refusal path below puts it back.
    let Some(cc) = obj.remove("cache_control") else {
        return Ok(None);
    };
    // `cc` stays in scope for the whole function, so borrow the ttl for
    // logging rather than allocating a String.
    let ttl = cc.get("ttl").and_then(Value::as_str).unwrap_or("");

    let Some(messages) = obj.get("messages").and_then(Value::as_array) else {
        tracing::warn!(
            provider = provider_id,
            "bedrock-invoke egress: top-level cache_control dropped (no messages array to host a per-block marker)"
        );
        return Ok(Some(Lowered::Dropped));
    };

    // Compute the insertion on a CANDIDATE clone; do NOT mutate the live
    // `obj["messages"]` until the result is validated.
    let mut candidate = messages.clone();
    let Some(placement) = insert_marker_on_candidate(&mut candidate, &cc) else {
        tracing::warn!(
            provider = provider_id,
            "bedrock-invoke egress: top-level cache_control dropped (no eligible content block to host a per-block marker)"
        );
        return Ok(Some(Lowered::Dropped));
    };

    // Re-validate the FULL breakpoint sequence across tools -> system ->
    // (candidate) messages before committing. This catches arrangements
    // the pre-lowering validator never saw -- e.g. inserting a 5m marker
    // ahead of an already-marked 1h forward-compat `Other` block.
    if let Err(e) = validate_lowered_breakpoints(obj, &candidate) {
        obj.insert("cache_control".into(), cc);
        return Err(e);
    }

    // Valid -> commit the candidate.
    obj.insert("messages".into(), Value::Array(candidate));
    match placement.kind {
        InsertKind::NewTextBlock => tracing::debug!(
            provider = provider_id,
            ttl = %sanitize_for_log(ttl),
            "bedrock-invoke egress: lowered top-level cache_control to a new trailing text block"
        ),
        InsertKind::ExistingBlock => tracing::debug!(
            provider = provider_id,
            ttl = %sanitize_for_log(ttl),
            "bedrock-invoke egress: lowered top-level cache_control to the last eligible content block"
        ),
        InsertKind::AlreadyMarked => tracing::debug!(
            provider = provider_id,
            ttl = %sanitize_for_log(ttl),
            "bedrock-invoke egress: top-level cache_control removed; last eligible block already marked"
        ),
    }
    Ok(Some(Lowered::Placed(placement)))
}

/// The outcome of a lowering that found a top-level marker.
enum Lowered {
    /// The marker was removed and placed nowhere.
    Dropped,
    /// The marker was removed and placed on a block.
    Placed(MarkerPlacement),
}

/// Where the lowering put the marker: the message, and the block within it.
#[derive(Clone, Copy)]
struct MarkerPlacement {
    kind: InsertKind,
    message: usize,
    block: usize,
}

/// The index in the client's `messages` of the wire message `placement`
/// marked, or `None` when the wire message cannot be shown to be that client
/// message block for block: it is a turn of another role, a join of several
/// turns, or carries blocks the client's turn does not (replayed reasoning,
/// re-emitted tool calls).
fn client_message_of(
    req: &ChatRequest,
    origins: &crate::anthropic_api::request::WireOrigins,
    obj: &serde_json::Map<String, Value>,
    placement: &MarkerPlacement,
) -> Option<usize> {
    let client = origins.source_of(placement.message)?;
    let message = req.messages.get(client)?;
    let wire = obj.get("messages")?.as_array()?.get(placement.message)?;
    let wire_role = wire.get("role").and_then(Value::as_str);
    let same_role = matches!(
        (&message.role, wire_role),
        (Role::User, Some("user")) | (Role::Assistant, Some("assistant"))
    );
    let blocks = wire.get("content").and_then(Value::as_array)?;
    let same_blocks = match (&message.content, placement.kind) {
        (MessageContent::Text(_), InsertKind::NewTextBlock) => blocks.len() == 1,
        (MessageContent::Parts(parts), InsertKind::ExistingBlock | InsertKind::AlreadyMarked) => {
            parts.len() == blocks.len()
                && parts.iter().zip(blocks).all(|(part, block)| {
                    block.get("type").and_then(Value::as_str) == Some(part.type_tag())
                })
        }
        _ => false,
    };
    (same_role && same_blocks).then_some(client)
}

/// Declare the lowering's edits: the top-level marker removed and, when it
/// landed, the per-block marker added (or the trailing string turn
/// rewritten into the block that carries it) at `client_message`, the
/// client's index of the message that carries it. With no client index the
/// placement is left undeclared, so it stays a finding.
fn declare_cache_marker_lowering(
    tap: Option<&routectl_core::wire_check::WireTap>,
    lowered: Option<Lowered>,
    client_message: Option<usize>,
) {
    let Some(lowered) = lowered else {
        return;
    };
    wire_edits::declare(
        tap,
        EditSite::CacheMarkerLowering,
        "/cache_control",
        EditKind::Remove,
    );
    let (Lowered::Placed(placement), Some(message)) = (lowered, client_message) else {
        return;
    };
    match placement.kind {
        InsertKind::NewTextBlock => wire_edits::declare(
            tap,
            EditSite::CacheMarkerLowering,
            format!("/messages/{message}/content"),
            EditKind::Rewrite,
        ),
        InsertKind::ExistingBlock => wire_edits::declare(
            tap,
            EditSite::CacheMarkerLowering,
            format!(
                "/messages/{message}/content/{}/cache_control",
                placement.block
            ),
            EditKind::Add,
        ),
        InsertKind::AlreadyMarked => {}
    }
}

/// How the candidate placed the marker; drives the commit-time debug log.
#[derive(Clone, Copy)]
enum InsertKind {
    /// A trailing string-content message was converted to a one-element
    /// text block carrying the marker.
    NewTextBlock,
    /// The marker was inserted onto an existing eligible block.
    ExistingBlock,
    /// The last eligible block already carried a marker; nothing was added.
    AlreadyMarked,
}

/// Apply the per-block lowering to a CANDIDATE messages array in place.
/// Scans user and assistant messages last -> first; within each, blocks
/// last -> first. The first eligible block found is the target. A trailing
/// string-content message converts to a single text block carrying the
/// marker. A `system` turn is never a target: it ships as the client wrote
/// it, and the marker lands on the turn before it.
///
/// Returns `Some(placement)` describing where the marker went, or `None` if
/// there was no eligible target (caller drops the marker).
fn insert_marker_on_candidate(messages: &mut [Value], cc: &Value) -> Option<MarkerPlacement> {
    for (message, msg) in messages.iter_mut().enumerate().rev() {
        if msg.get("role").and_then(Value::as_str) == Some("system") {
            continue;
        }
        let Some(content) = msg.get_mut("content") else {
            continue;
        };

        if let Some(s) = content.as_str() {
            // Convert the trailing string turn to a one-element text block
            // carrying the marker. Realistic traffic (and the live probe)
            // sends a flat-string system + a string user message, so this
            // is the ONLY way to place a marker that caches the stable
            // system prefix; drop-only would cache nothing. The cacheable
            // prefix (tools / system / earlier messages) stays
            // byte-identical -- only this trailing turn is rewritten, and
            // deterministically so within a request.
            let text = s.to_owned();
            *content = Value::Array(vec![serde_json::json!({
                "type": "text",
                "text": text,
                "cache_control": cc.clone(),
            })]);
            return Some(MarkerPlacement {
                kind: InsertKind::NewTextBlock,
                message,
                block: 0,
            });
        }

        let Some(blocks) = content.as_array_mut() else {
            continue;
        };
        for (block, value) in blocks.iter_mut().enumerate().rev() {
            let Some(map) = value.as_object_mut() else {
                continue;
            };
            let is_eligible = map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(is_cache_control_eligible_block_type);
            if !is_eligible {
                continue;
            }
            if map.contains_key("cache_control") {
                // Already caches at/after this point; adding would
                // duplicate and risk the breakpoint cap. Top-level
                // removal alone is the fix here.
                return Some(MarkerPlacement {
                    kind: InsertKind::AlreadyMarked,
                    message,
                    block,
                });
            }
            map.insert("cache_control".into(), cc.clone());
            return Some(MarkerPlacement {
                kind: InsertKind::ExistingBlock,
                message,
                block,
            });
        }
    }
    None
}

/// Re-validate the post-lowering breakpoint sequence against the canonical
/// invariants. Walks the `cache_control` markers in cache-prefix order
/// across tools -> system -> (candidate) messages, builds
/// `routectl_core::cache_control::Breakpoint` values, and delegates to
/// `routectl_core::cache_control::validate` -- the single source of truth
/// for the count cap (<= MAX_BREAKPOINTS) and the TTL-ordering rule (1h
/// before 5m). Markers are pulled from the assembled JSON body directly
/// because the lowering operates on JSON, not the typed request.
fn validate_lowered_breakpoints(
    obj: &serde_json::Map<String, Value>,
    candidate_messages: &[Value],
) -> Result<()> {
    use routectl_core::cache_control::{Breakpoint, BreakpointPosition, CacheControl, validate};

    fn parse_marker(v: &Value) -> Option<CacheControl> {
        serde_json::from_value::<CacheControl>(v.clone()).ok()
    }

    let mut owned: Vec<(BreakpointPosition, CacheControl)> = Vec::new();

    // Tools first in the cache prefix.
    if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
        for t in tools {
            if let Some(cc) = t.get("cache_control").and_then(parse_marker) {
                owned.push((BreakpointPosition::Tools, cc));
            }
        }
    }

    // Then system blocks (array shape only carries per-block markers).
    if let Some(blocks) = obj.get("system").and_then(Value::as_array) {
        for b in blocks {
            if let Some(cc) = b.get("cache_control").and_then(parse_marker) {
                owned.push((BreakpointPosition::System, cc));
            }
        }
    }

    // Then the candidate messages, in order.
    for msg in candidate_messages {
        if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
            for b in blocks {
                if let Some(cc) = b.get("cache_control").and_then(parse_marker) {
                    owned.push((BreakpointPosition::Messages, cc));
                }
            }
        }
    }

    let bps: Vec<Breakpoint<'_>> = owned
        .iter()
        .map(|(position, control)| Breakpoint {
            position: *position,
            control,
        })
        .collect();
    validate(&bps)
}

/// The INSERTION-TARGET allow-list: the content block `type`s the
/// Bedrock-Invoke lowering will place a `cache_control` marker onto.
/// Forward-compat `Other` (unknown `type`) blocks and
/// `thinking` / `redacted_thinking` blocks are intentionally NEVER
/// insertion targets -- `Other` because its shape is opaque and
/// `thinking` / `redacted_thinking` because they are not valid cache
/// breakpoint targets. This predicate is deliberately NOT a mirror of the
/// sibling `anthropic_api::request::content_block_cache_control` walk
/// (which counts `Other` via a catch-all and does not list
/// `search_result` separately); that walk enumerates existing markers,
/// this list selects where to ADD one. Ordering safety against an
/// already-marked `Other` block is provided by the
/// clone -> validate -> refuse gate in
/// `lower_top_level_cache_control_to_per_block`, not by this predicate.
fn is_cache_control_eligible_block_type(block_type: &str) -> bool {
    matches!(
        block_type,
        "text" | "image" | "document" | "tool_use" | "tool_result" | "search_result"
    )
}

/// Each entry of `betas` (the body's `anthropic_beta` array, if any) at its
/// first occurrence, in order. Non-string entries are kept verbatim so the
/// upstream reports them rather than routectl dropping them silently.
fn dedup_betas(betas: Option<&Value>) -> Vec<Value> {
    let betas = betas
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    crate::beta_withhold::merge_unique(betas.iter().cloned(), Value::as_str)
}

/// Parse the Bedrock InvokeModel response body into a `ChatResponse`.
///
/// For Anthropic Claude models this is exactly the Anthropic Messages
/// API response shape, so we delegate.
pub fn normalize_response(provider_id: &str, raw: Value) -> Result<ChatResponse> {
    crate::anthropic_api::response::normalize(provider_id, raw)
}

// A `tool_choice` with no tools on the wire never ships.
#[cfg(test)]
#[path = "invoke_orphan_tool_choice_tests.rs"]
mod orphan_tool_choice_tests;

// The body's beta list ships with each flag once.
#[cfg(test)]
#[path = "invoke_beta_merge_tests.rs"]
mod beta_merge_tests;

// This lane's translation telemetry: its denominator and its drop counts.
#[cfg(test)]
#[path = "invoke_drop_counter_tests.rs"]
mod drop_counter_tests;

// Each body edit this seam makes is declared on the attempt's wire tap.
#[cfg(test)]
#[path = "invoke_wire_edits_tests.rs"]
mod wire_edits_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::{ChatRequest, Message, MessageContent, RefusalReason, Role};
    use serde_json::json;

    use crate::bedrock::{BedrockApiShape, BedrockCreds};

    fn fake_cfg() -> BedrockConfig {
        BedrockConfig {
            id: "bedrock:test".into(),
            region: "us-west-2".into(),
            model_id: "anthropic.claude-haiku-4-5".into(),
            api_shape: BedrockApiShape::Invoke,
            creds: BedrockCreds::BearerKey { key: "test".into() },
            user_agent: None,
            header_extras: Vec::new(),
        }
    }

    /// `req` as the dispatch layer leaves it after layering the operator's
    /// `payload_extras`: merged into `provider_extras` and recorded alone on
    /// the internal carrier.
    fn with_payload_extras(mut req: ChatRequest, extras: serde_json::Value) -> ChatRequest {
        req.provider_extras = Some(extras.clone());
        req.routectl_internal.operator_payload_extras = Some(std::sync::Arc::new(extras));
        req
    }

    fn user_req() -> ChatRequest {
        ChatRequest {
            model: "anthropic.claude-haiku-4-5".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hello".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            max_tokens: Some(64),
            stream: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn body_includes_bedrock_anthropic_version_and_beta_flags() {
        let cfg = fake_cfg();
        let mut req = user_req();
        req.anthropic_beta = vec!["context-1m-2025-08-07".into()];
        let body = normalize_request(&cfg, &req).unwrap();
        assert_eq!(body["anthropic_version"], json!("bedrock-2023-05-31"));
        assert_eq!(body["anthropic_beta"], json!(["context-1m-2025-08-07"]),);
        assert!(body.get("stream").is_none(), "stream should be stripped");
        assert!(
            body.get("model").is_none(),
            "model must be stripped: Bedrock takes it in the URL, not the body"
        );
    }

    /// Invoke runs no media-URL check: a url-type image source normalizes
    /// and reaches the body as written, for the upstream to judge.
    #[test]
    fn url_image_source_normalizes_unchecked() {
        // Arrange
        let source = json!({"type": "url", "url": "s3://example-bucket/a.png"});
        let mut req = user_req();
        req.messages = vec![Message {
            content: MessageContent::Parts(vec![routectl_core::ContentPart::Known(
                routectl_core::KnownContentPart::Image {
                    source: source.clone(),
                    cache_control: None,
                    extras: serde_json::Map::new(),
                },
            )]),
            ..req.messages[0].clone()
        }]
        .into();

        // Act
        let body = normalize_request(&fake_cfg(), &req).expect("no local refusal");

        // Assert
        assert_eq!(
            body["messages"][0]["content"][0]["source"], source,
            "{body}"
        );
    }

    fn turn(role: Role, text: &str) -> Message {
        Message {
            refusal: None,
            role,
            content: MessageContent::Text(text.into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// user, a mid-conversation system turn, then an assistant turn.
    fn with_system_turn(system: Option<&str>) -> ChatRequest {
        let mut req = user_req();
        req.system = system.map(|s| routectl_core::SystemContent::Text(s.into()));
        req.messages = vec![
            turn(Role::User, "hello"),
            turn(Role::System, "mid-conversation note"),
            turn(Role::Assistant, "ok"),
        ]
        .into();
        req
    }

    /// Lane pin: beside a top-level system, Bedrock InvokeModel carries a
    /// mid-conversation `role: "system"` turn in place, at its own index and
    /// with its own text, and leaves the top-level system as the client sent
    /// it. `tests/mid_conversation_tool_changes.rs` pins the tool-change
    /// blocks such a turn carries.
    #[test]
    fn a_system_turn_rides_the_invoke_body_in_place_beside_a_top_level_system() {
        // Arrange
        let req = with_system_turn(Some("be brief"));

        // Act
        let body = normalize_request(&fake_cfg(), &req).unwrap();

        // Assert
        assert_eq!(body["system"], json!("be brief"));
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": "hello"},
                {"role": "system", "content": "mid-conversation note"},
                {"role": "assistant", "content": "ok"},
            ])
        );
    }

    /// With no top-level system a turn after the first user turn is not part
    /// of the system prompt: it still rides in place, and no `system` ships.
    #[test]
    fn a_later_system_turn_rides_invoke_in_place_when_no_top_level_system_ships() {
        // Arrange
        let req = with_system_turn(None);

        // Act
        let body = normalize_request(&fake_cfg(), &req).unwrap();

        // Assert
        assert!(body.get("system").is_none(), "got: {body}");
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": "hello"},
                {"role": "system", "content": "mid-conversation note"},
                {"role": "assistant", "content": "ok"},
            ])
        );
    }

    #[test]
    fn payload_extras_cannot_override_managed_keys() {
        // An operator `payload_extras = { "messages" = [...] }` must not
        // replace the assembled history, and the Invoke seam's own
        // `anthropic_version` wins over any extras value.
        let cfg = fake_cfg();
        let req = with_payload_extras(
            user_req(),
            json!({
                // managed -- MUST be dropped:
                "messages": [{"role": "user", "content": "INJECTED"}],
                "system": "INJECTED",
                "anthropic_version": "evil-version",
                "max_tokens": 1,
                // long-tail -- MUST pass through:
                "metadata": {"user_id": "u-1"},
            }),
        );
        let body = normalize_request(&cfg, &req).unwrap();
        // Anthropic-version stays as the Bedrock-required value.
        assert_eq!(body["anthropic_version"], json!("bedrock-2023-05-31"));
        // Messages stays the user_req() text, NOT "INJECTED".
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_ne!(messages[0]["content"], "INJECTED");
        // System didn't get stomped.
        assert!(body.get("system").is_none() || body["system"] != "INJECTED");
        // max_tokens stays the request's value, not the override.
        assert_ne!(body["max_tokens"], 1);
        // Long-tail extras land verbatim.
        assert_eq!(body["metadata"]["user_id"], "u-1");
    }

    #[test]
    fn cache_control_on_user_text_round_trips_to_bedrock_invoke_body() {
        // Bedrock InvokeModel REJECTS a top-level cache_control body field
        // (HTTP 400), so the Bedrock-Invoke egress LOWERS the canonical
        // top-level marker to a per-block marker. Per-block markers the
        // caller already placed (here: the 1h system block and the 5m user
        // text block) are preserved byte-for-byte; the body must carry NO
        // top-level cache_control key after normalize.
        use routectl_core::{
            KnownContentPart, SystemBlock, cache_control::CacheControl, content_part::ContentPart,
            system_content::SystemContent,
        };

        let cfg = fake_cfg();
        let mut req = user_req();
        req.cache_control = Some(CacheControl::ephemeral_5m());
        req.system = Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "be helpful".into(),
            cache_control: Some(CacheControl::ephemeral_1h()),
            citations: None,
            extras: serde_json::Map::new(),
        }]));
        std::sync::Arc::make_mut(&mut req.messages)[0].content =
            MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
                text: "look".into(),
                citations: None,
                cache_control: Some(CacheControl::ephemeral_5m()),
                extras: serde_json::Map::new(),
            })]);

        let body = normalize_request(&cfg, &req).unwrap();

        // Top-level cache_control is lowered away (Bedrock 400s on it).
        assert!(
            body.get("cache_control").is_none(),
            "top-level cache_control must be removed for Bedrock-Invoke: {body}"
        );
        // System block preserved with its original cache_control.
        let sys = body["system"].as_array().unwrap();
        assert_eq!(sys[0]["cache_control"]["ttl"], "1h");
        // User text block already carried its own 5m marker; it is the
        // last eligible block and already marked, so it stays 5m.
        let blk = &body["messages"][0]["content"][0];
        assert_eq!(blk["cache_control"]["ttl"], "5m");
        // Bedrock-required version still set.
        assert_eq!(body["anthropic_version"], json!("bedrock-2023-05-31"));
    }

    /// Top-level 5m marker + a trailing Blocks-array user message whose
    /// last block carries no cache_control: the marker lowers onto that
    /// last block, and the top-level key is gone.
    #[test]
    fn top_level_cache_control_lowers_to_last_unmarked_block() {
        use routectl_core::{
            KnownContentPart, cache_control::CacheControl, content_part::ContentPart,
        };

        // Arrange
        let cfg = fake_cfg();
        let mut req = user_req();
        req.cache_control = Some(CacheControl::ephemeral_5m());
        std::sync::Arc::make_mut(&mut req.messages)[0].content =
            MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
                text: "look".into(),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            })]);

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        assert!(
            body.get("cache_control").is_none(),
            "top-level cache_control must be removed: {body}"
        );
        let blk = &body["messages"][0]["content"][0];
        assert_eq!(blk["cache_control"]["type"], "ephemeral");
        assert_eq!(blk["cache_control"]["ttl"], "5m");
    }

    /// Top-level 5m marker + last user message content is a STRING: the
    /// string converts to a one-element text-block array carrying the 5m
    /// marker; the top-level key is gone.
    #[test]
    fn top_level_cache_control_lowers_onto_stringified_content() {
        use routectl_core::cache_control::CacheControl;

        // Arrange: user_req() builds MessageContent::Text("hello"), which
        // the shared normalizer emits as a JSON string `content`.
        let cfg = fake_cfg();
        let mut req = user_req();
        req.cache_control = Some(CacheControl::ephemeral_5m());

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        assert!(
            body.get("cache_control").is_none(),
            "top-level cache_control must be removed: {body}"
        );
        let content = body["messages"][0]["content"]
            .as_array()
            .expect("string content converted to a block array");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "hello");
        assert_eq!(content[0]["cache_control"]["ttl"], "5m");
    }

    /// Top-level marker + the last eligible block already carries its own
    /// marker: the top-level key is removed, and the existing block marker
    /// is left UNCHANGED (no duplicate, no overwrite). The block's TTL is
    /// 1h and the top-level is 5m so the shared normalizer's prefix-order
    /// validation (longer TTLs before shorter) is satisfied before lowering
    /// runs.
    #[test]
    fn top_level_cache_control_does_not_override_existing_block_marker() {
        use routectl_core::{
            KnownContentPart, cache_control::CacheControl, content_part::ContentPart,
        };

        // Arrange
        let cfg = fake_cfg();
        let mut req = user_req();
        req.cache_control = Some(CacheControl::ephemeral_5m());
        std::sync::Arc::make_mut(&mut req.messages)[0].content =
            MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
                text: "look".into(),
                citations: None,
                cache_control: Some(CacheControl::ephemeral_1h()),
                extras: serde_json::Map::new(),
            })]);

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        assert!(
            body.get("cache_control").is_none(),
            "top-level cache_control must be removed: {body}"
        );
        let blk = &body["messages"][0]["content"][0];
        assert_eq!(
            blk["cache_control"]["ttl"], "1h",
            "existing block marker must be left unchanged, not overwritten: {body}"
        );
    }

    /// No top-level cache_control, but a per-block marker on a system
    /// block: the body is unchanged -- the per-block marker survives and
    /// no top-level key is introduced.
    #[test]
    fn no_top_level_cache_control_leaves_per_block_marker_untouched() {
        use routectl_core::{
            SystemBlock, cache_control::CacheControl, system_content::SystemContent,
        };

        // Arrange
        let cfg = fake_cfg();
        let mut req = user_req();
        req.cache_control = None;
        req.system = Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "be helpful".into(),
            cache_control: Some(CacheControl::ephemeral_1h()),
            citations: None,
            extras: serde_json::Map::new(),
        }]));

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        assert!(
            body.get("cache_control").is_none(),
            "no top-level cache_control must be introduced: {body}"
        );
        let sys = body["system"].as_array().unwrap();
        assert_eq!(sys[0]["cache_control"]["ttl"], "1h");
    }

    /// Determinism: lowering is a pure function of the input body, so two
    /// identical requests must serialize to byte-identical bodies.
    #[test]
    fn lowering_is_deterministic_across_identical_requests() {
        use routectl_core::{
            KnownContentPart, SystemBlock, cache_control::CacheControl, content_part::ContentPart,
            system_content::SystemContent,
        };

        // Arrange
        let cfg = fake_cfg();
        let mut req = user_req();
        req.cache_control = Some(CacheControl::ephemeral_5m());
        req.system = Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "be helpful".into(),
            cache_control: Some(CacheControl::ephemeral_1h()),
            citations: None,
            extras: serde_json::Map::new(),
        }]));
        std::sync::Arc::make_mut(&mut req.messages)[0].content =
            MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
                text: "look".into(),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            })]);

        // Act
        let first = normalize_request(&cfg, &req).unwrap().to_string();
        let second = normalize_request(&cfg, &req).unwrap().to_string();

        // Assert
        assert_eq!(first, second, "lowering must be byte-identical");
    }

    /// A lowering that would break a breakpoint rule refuses the request
    /// with the validator's reason and leaves the body as it came in. Rows:
    /// a top-level 5m lowered onto a text block ahead of an already-marked
    /// 1h forward-compat block (ttl order), and a top-level marker lowered
    /// onto the one unmarked block beside four marked ones (cap).
    #[test]
    fn lowering_that_breaks_a_breakpoint_rule_refuses_and_leaves_the_body_unmutated() {
        let mk = |ttl: &str| json!({"type": "ephemeral", "ttl": ttl});
        let rows = [
            (
                "5m lowered ahead of a 1h block",
                RefusalReason::CacheTtlOrder,
                json!([
                    {"type": "text", "text": "hi"},
                    {"type": "some_future_block", "cache_control": mk("1h")}
                ]),
            ),
            (
                "lowered marker is the fifth",
                RefusalReason::CacheBreakpointCap,
                json!([
                    {"type": "text", "text": "a", "cache_control": mk("5m")},
                    {"type": "text", "text": "b", "cache_control": mk("5m")},
                    {"type": "text", "text": "c", "cache_control": mk("5m")},
                    {"type": "text", "text": "d", "cache_control": mk("5m")},
                    {"type": "text", "text": "e"}
                ]),
            ),
        ];
        for (name, reason, content) in rows {
            // Arrange
            let mut obj = serde_json::Map::new();
            obj.insert("cache_control".into(), mk("5m"));
            obj.insert(
                "messages".into(),
                json!([{"role": "user", "content": content}]),
            );
            let before = obj.clone();

            // Act
            let result = lower_top_level_cache_control_to_per_block("bedrock:test", &mut obj);

            // Assert
            let err = result
                .err()
                .unwrap_or_else(|| panic!("{name}: must refuse"));
            assert_eq!(err.refusal_reason(), Some(reason), "{name}: {err}");
            assert_eq!(obj, before, "{name}: body must be left as it came in");
        }
    }

    /// No `messages` array to host a per-block marker: the top-level marker
    /// is dropped (drop-only via the no-messages warn path).
    #[test]
    fn top_level_cache_control_dropped_when_no_messages_array() {
        // Arrange
        let mut obj = serde_json::Map::new();
        obj.insert(
            "cache_control".into(),
            json!({"type": "ephemeral", "ttl": "5m"}),
        );

        // Act
        let lowered = lower_top_level_cache_control_to_per_block("bedrock:test", &mut obj);

        // Assert
        assert!(
            matches!(lowered, Ok(Some(Lowered::Dropped))),
            "the marker is dropped, not refused"
        );

        // Assert
        assert!(
            obj.get("cache_control").is_none(),
            "top-level cache_control must be removed even with no messages: {obj:?}"
        );
    }

    /// The only block is a `thinking` block (not an insertion target): the
    /// top-level marker is dropped and the thinking block is untouched.
    #[test]
    fn top_level_cache_control_dropped_when_no_eligible_block() {
        // Arrange
        let mut obj = serde_json::Map::new();
        obj.insert(
            "cache_control".into(),
            json!({"type": "ephemeral", "ttl": "5m"}),
        );
        obj.insert(
            "messages".into(),
            json!([{
                "role": "assistant",
                "content": [{"type": "thinking", "thinking": "hmm"}]
            }]),
        );

        // Act
        let lowered = lower_top_level_cache_control_to_per_block("bedrock:test", &mut obj);

        // Assert
        assert!(
            matches!(lowered, Ok(Some(Lowered::Dropped))),
            "the marker is dropped, not refused"
        );

        // Assert
        assert!(
            obj.get("cache_control").is_none(),
            "top-level cache_control must be removed: {obj:?}"
        );
        let block = &obj["messages"][0]["content"][0];
        assert!(
            block.get("cache_control").is_none(),
            "ineligible thinking block must not receive a marker: {obj:?}"
        );
    }

    /// Direct unit test of the post-lowering validator: a 1h-before-5m
    /// sequence is VALID, a 5m-before-1h sequence is INVALID, and a
    /// 5-marker sequence is INVALID (exceeds MAX_BREAKPOINTS).
    #[test]
    fn validate_lowered_breakpoints_enforces_count_and_ttl_order() {
        let mk = |ttl: &str| json!({"type": "ephemeral", "ttl": ttl});

        // VALID: 1h (system) then 5m (messages).
        let mut valid = serde_json::Map::new();
        valid.insert(
            "system".into(),
            json!([{"type": "text", "text": "s", "cache_control": mk("1h")}]),
        );
        let valid_msgs = vec![json!({
            "role": "user",
            "content": [{"type": "text", "text": "u", "cache_control": mk("5m")}]
        })];
        assert!(validate_lowered_breakpoints(&valid, &valid_msgs).is_ok());

        // INVALID: 5m (system) then 1h (messages).
        let mut bad_order = serde_json::Map::new();
        bad_order.insert(
            "system".into(),
            json!([{"type": "text", "text": "s", "cache_control": mk("5m")}]),
        );
        let bad_order_msgs = vec![json!({
            "role": "user",
            "content": [{"type": "text", "text": "u", "cache_control": mk("1h")}]
        })];
        assert!(validate_lowered_breakpoints(&bad_order, &bad_order_msgs).is_err());

        // INVALID: 5 markers exceeds MAX_BREAKPOINTS (4).
        let five = serde_json::Map::new();
        let five_msgs = vec![json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "a", "cache_control": mk("5m")},
                {"type": "text", "text": "b", "cache_control": mk("5m")},
                {"type": "text", "text": "c", "cache_control": mk("5m")},
                {"type": "text", "text": "d", "cache_control": mk("5m")},
                {"type": "text", "text": "e", "cache_control": mk("5m")}
            ]
        })];
        assert!(validate_lowered_breakpoints(&five, &five_msgs).is_err());
    }

    /// Structured output (`output_config.format`) flows through
    /// provider_extras -> Bedrock-Invoke body verbatim. Bedrock-Invoke
    /// for Claude is pure Anthropic-shape passthrough (only the
    /// `anthropic_version` body field differs from api.anthropic.com),
    /// so when the canonical request carries `output_config` in
    /// provider_extras (placed there by the Anthropic ingress, see
    /// `routectl_cli::ingress::anthropic::translate_request`), the
    /// Bedrock egress must emit the field unchanged. Bedrock-Invoke for
    /// Claude is pure Anthropic-shape passthrough; structured output
    /// (output_config.format) needs no extra translation on this seam.
    #[test]
    fn structured_output_format_passes_through_to_bedrock_invoke_body() {
        let cfg = fake_cfg();
        let mut req = user_req();
        req.provider_extras = Some(json!({
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "schema": {"type": "object", "properties": {"x": {"type": "integer"}}}
                }
            }
        }));
        let body = normalize_request(&cfg, &req).unwrap();
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert_eq!(body["output_config"]["format"]["schema"]["type"], "object");
        // Bedrock honors the format without a beta, so none is added.
        assert_eq!(body.get("anthropic_beta"), None, "{body}");
        // Bedrock-required version still set.
        assert_eq!(body["anthropic_version"], json!("bedrock-2023-05-31"));
    }

    /// The structured-outputs flag on an Invoke body is exactly what the
    /// client sent and the withhold kept: `output_config.format` adds nothing.
    #[test]
    fn structured_outputs_beta_on_invoke_is_the_clients_own() {
        const FLAG: &str = routectl_core::identity::anthropic::STRUCTURED_OUTPUTS_BETA;
        // (name, client betas, withheld, carries a format, wire anthropic_beta)
        type Row = (
            &'static str,
            &'static [&'static str],
            &'static [&'static str],
            bool,
            Option<serde_json::Value>,
        );
        let rows: [Row; 5] = [
            ("format, no client flag", &[], &[], true, None),
            (
                "format, client flag forwarded in place",
                &["flag-a", FLAG, "flag-b"],
                &[],
                true,
                Some(json!(["flag-a", FLAG, "flag-b"])),
            ),
            (
                "no format, client flag forwarded",
                &[FLAG],
                &[],
                false,
                Some(json!([FLAG])),
            ),
            (
                "format, withheld client flag dropped",
                &[FLAG, "flag-a"],
                &[FLAG],
                true,
                Some(json!(["flag-a"])),
            ),
            (
                "format, the only flag withheld",
                &[FLAG],
                &[FLAG],
                true,
                None,
            ),
        ];

        for (name, client, withheld, has_format, want) in rows {
            let mut req = user_req();
            req.anthropic_beta = client.iter().map(|f| (*f).to_string()).collect();
            req.routectl_internal.withheld_betas =
                withheld.iter().map(|f| (*f).to_string()).collect();
            if has_format {
                req.response_format = Some(json!({
                    "type": "json_schema",
                    "json_schema": {"name": "widget", "schema": {"type": "object"}},
                }));
            }

            let body = normalize_request(&fake_cfg(), &req).unwrap();

            assert_eq!(
                body["output_config"].get("format").is_some(),
                has_format,
                "{name}: premise: the format reaches the body; got: {body}"
            );
            assert_eq!(body.get("anthropic_beta"), want.as_ref(), "{name}");
        }
    }

    /// Client flags that no operator list or withheld set names reach the
    /// Invoke body verbatim and in order.
    #[test]
    fn client_betas_outside_every_list_reach_the_invoke_body_verbatim() {
        // Arrange
        let cfg = fake_cfg();
        let mut req = user_req();
        req.anthropic_beta = vec![
            "oauth-2025-04-20".into(),
            "made-up-flag".into(),
            "interleaved-thinking-2025-05-14".into(),
        ];

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        assert_eq!(
            body["anthropic_beta"],
            json!([
                "oauth-2025-04-20",
                "made-up-flag",
                "interleaved-thinking-2025-05-14"
            ])
        );
    }

    /// The Claude Code billing/attribution block must be dropped from the
    /// assembled Bedrock-Invoke body (Anthropic wire shape, Blocks form):
    /// AWS is a third-party upstream and must not receive the fingerprint.
    /// A normal sibling block survives.
    #[test]
    fn billing_block_dropped_from_invoke_body_keeps_normal_block() {
        use routectl_core::{SystemBlock, SystemContent};
        // Arrange
        let cfg = fake_cfg();
        let mut req = user_req();
        req.system = Some(SystemContent::Blocks(vec![
            SystemBlock {
                kind: "text".into(),
                text: "x-anthropic-billing-header: v=1; fp=secret".into(),
                cache_control: None,
                citations: None,
                extras: serde_json::Map::new(),
            },
            SystemBlock {
                kind: "text".into(),
                text: "you are helpful".into(),
                cache_control: None,
                citations: None,
                extras: serde_json::Map::new(),
            },
        ]));

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        let sys = body["system"].as_array().expect("system survives as array");
        assert_eq!(sys.len(), 1, "only the normal block survives, got: {body}");
        assert_eq!(sys[0]["text"], "you are helpful");
    }

    /// A mid-string occurrence of the billing prefix in the Invoke body is
    /// a normal prompt and must be preserved.
    #[test]
    fn invoke_body_preserves_mid_string_billing_prefix() {
        use routectl_core::{SystemBlock, SystemContent};
        // Arrange
        let cfg = fake_cfg();
        let mut req = user_req();
        req.system = Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "intro x-anthropic-billing-header: not at start".into(),
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        }]));

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        let sys = body["system"].as_array().expect("system survives as array");
        assert_eq!(sys.len(), 1);
        assert_eq!(
            sys[0]["text"],
            "intro x-anthropic-billing-header: not at start"
        );
    }

    /// The Anthropic `metadata` block carries client identity
    /// (`user_id`, `account_uuid`) and must NOT reach AWS -- a
    /// third-party upstream. It arrives via `provider_extras` (the
    /// Anthropic ingress forward-compat sweep), merges into the body
    /// inside `anthropic_api::request::normalize`, and is then stripped
    /// unconditionally on the Bedrock-Invoke seam.
    #[test]
    fn client_metadata_fingerprint_stripped_from_invoke_body() {
        use serde_json::json;
        // Arrange: client supplies a metadata fingerprint via
        // provider_extras and sets req.user (the canonical mirror).
        let cfg = fake_cfg();
        let mut req = user_req();
        req.user = Some("u-1".into());
        req.provider_extras = Some(json!({
            "metadata": {"user_id": "u-1", "account_uuid": "a-2"}
        }));

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert: no metadata key, and no fingerprint substring anywhere.
        assert!(
            body.get("metadata").is_none(),
            "client metadata fingerprint leaked to Bedrock-Invoke body: {body}"
        );
        let serialized = body.to_string();
        assert!(
            !serialized.contains("u-1"),
            "user_id fingerprint leaked into Invoke body: {serialized}"
        );
        assert!(
            !serialized.contains("a-2"),
            "account_uuid fingerprint leaked into Invoke body: {serialized}"
        );
    }

    /// Operator `payload_extras` `metadata` SURVIVES the strip while the
    /// client's members merged beside it are removed. Pins that
    /// `strip_client_metadata` restores from the operator's recorded layer,
    /// never from the client-derived merged value.
    #[test]
    fn operator_metadata_survives_while_client_metadata_stripped_from_invoke_body() {
        use serde_json::json;
        // Arrange: the operator layer carries `trace`; the client's sweep
        // merged its fingerprint members under the same key.
        let cfg = fake_cfg();
        let mut req = user_req();
        req.user = Some("u-1".into());
        req.provider_extras = Some(json!({
            "metadata": {"user_id": "u-1", "account_uuid": "a-2", "trace": "operator-set"}
        }));
        req.routectl_internal.operator_payload_extras = Some(std::sync::Arc::new(
            json!({"metadata": {"trace": "operator-set"}}),
        ));

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert: operator metadata survives, client fingerprint is gone.
        assert_eq!(
            body["metadata"]["trace"], "operator-set",
            "operator-deliberate metadata must survive: {body}"
        );
        assert!(
            body["metadata"].get("user_id").is_none(),
            "client metadata fingerprint must not survive: {body}"
        );
        let serialized = body.to_string();
        assert!(
            !serialized.contains("u-1"),
            "user_id fingerprint leaked into Invoke body: {serialized}"
        );
        assert!(
            !serialized.contains("a-2"),
            "account_uuid fingerprint leaked into Invoke body: {serialized}"
        );
    }

    #[test]
    fn response_format_inherited_from_anthropic_normalize_reaches_invoke_body() {
        // Bedrock Invoke delegates body construction to the Anthropic-API
        // normalizer, so honoring req.response_format there means the
        // output_config.format field rides through onto the Invoke body
        // (it survives the anthropic_beta withhold).
        // `name` is NOT carried: Anthropic's format object accepts only
        // `type` and `schema`, and AWS forwards the bag verbatim to the same
        // validator.
        let cfg = fake_cfg();
        let req = ChatRequest {
            model: "anthropic.claude-haiku-4-5".into(),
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
            response_format: Some(json!({
                "type": "json_schema",
                "json_schema": {"name": "widget", "schema": {"type": "object"}}
            })),
            ..Default::default()
        };

        let body = normalize_request(&cfg, &req).unwrap();

        assert_eq!(
            body["output_config"]["format"]["type"], "json_schema",
            "response_format must reach the Invoke body: {body}"
        );
        let fmt = body["output_config"]["format"]
            .as_object()
            .expect("format must be an object");
        let mut keys: Vec<&str> = fmt.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["schema", "type"],
            "Invoke output_config.format must carry exactly {{type, schema}}; got: {body}"
        );
    }

    /// An operator `payload_extras` `output_config` is not a managed key, so
    /// it reaches the Invoke body whole through the shared assembly's extras
    /// merge; the shared scrub must still remove the keys Anthropic rejects.
    #[test]
    fn operator_supplied_output_config_format_loses_name_and_strict() {
        let cfg = fake_cfg();
        let req = with_payload_extras(
            user_req(),
            json!({
                "output_config": {
                    "format": {
                        "type": "json_schema",
                        "name": "operator-widget",
                        "schema": {"type": "object"},
                        "strict": true
                    }
                }
            }),
        );

        let body = normalize_request(&cfg, &req).unwrap();

        let fmt = body["output_config"]["format"]
            .as_object()
            .expect("format must be an object");
        assert!(
            fmt.get("name").is_none() && fmt.get("strict").is_none(),
            "operator-supplied name/strict must not reach the Invoke wire: {body}"
        );
        assert!(
            !body.to_string().contains("operator-widget"),
            "the operator's schema name must not reach the wire: {body}"
        );
    }

    /// The Invoke lane delegates body construction to the anthropic-api
    /// normalizer, so the shared sampling leak-guard fires here too --
    /// attributed to the Bedrock provider id.
    #[test]
    fn sampling_fields_emit_one_debug_event_naming_dropped_fields() {
        use crate::sampling_drop_guard::test_support::sole_sampling_drop;

        let cfg = fake_cfg();
        let mut req = user_req();
        req.seed = Some(42);
        req.top_logprobs = Some(5);

        let mut body = None;
        let events = routectl_testkit::capture_events(|| {
            body = Some(normalize_request(&cfg, &req).unwrap())
        });
        let body = body.expect("normalize ran inside the capture");

        assert!(body.get("seed").is_none(), "got: {body}");
        let warn = sole_sampling_drop(&events, &cfg.id);
        assert_eq!(
            warn.field("dropped_fields"),
            Some(r#"["seed", "top_logprobs"]"#)
        );
        assert_eq!(warn.field("dropped_count"), Some("2"));
    }

    #[test]
    fn no_sampling_warn_when_no_sampling_field_set() {
        use crate::sampling_drop_guard::test_support::{sampling_drops, sole_sampling_drop};

        let cfg = fake_cfg();
        let req = user_req();
        let control_cfg = BedrockConfig {
            id: "bedrock:sampling-control".into(),
            ..fake_cfg()
        };
        let mut control = user_req();
        control.n = Some(3);

        let events = routectl_testkit::capture_events(|| {
            let _ = normalize_request(&cfg, &req).unwrap();
            let _ = normalize_request(&control_cfg, &control).unwrap();
        });

        // The control's dropped `n` proves the capture saw the callsite.
        sole_sampling_drop(&events, &control_cfg.id);
        assert!(
            sampling_drops(&events, &cfg.id).is_empty(),
            "no sampling field must mean no sampling drop event; captured {events:?}"
        );
    }

    /// Both sources of the unrepresentable `output_config.format` keys are
    /// live on this lane at once: the canonical `response_format` and an
    /// operator `payload_extras` object. The shared assembly defers its
    /// record and this seam emits it, so one request yields ONE line --
    /// emitting at both sites would double-count every such request.
    #[test]
    #[tracing_test::traced_test]
    fn dropped_format_keys_warn_once_across_both_write_paths() {
        let cfg = fake_cfg();
        let mut req = with_payload_extras(
            user_req(),
            json!({
                "output_config": {
                    "format": {
                        "type": "json_schema",
                        "name": "operator-widget",
                        "schema": {"type": "object"},
                        "strict": true
                    }
                }
            }),
        );
        req.response_format = Some(json!({
            "type": "json_schema",
            "json_schema": {
                "name": "caller-widget",
                "schema": {"type": "object"},
                "strict": true
            }
        }));

        let body = normalize_request(&cfg, &req).unwrap();

        let fmt = &body["output_config"]["format"];
        assert!(
            fmt.get("name").is_none() && fmt.get("strict").is_none(),
            "neither key may reach the wire from either path: {body}"
        );
        logs_assert(|lines: &[&str]| {
            let warns = lines
                .iter()
                .filter(|l| {
                    l.contains(crate::anthropic_api::request::OUTPUT_FORMAT_KEY_DROP_EVENT)
                        && l.contains("DEBUG")
                })
                .count();
            if warns == 1 {
                return Ok(());
            }
            Err(format!(
                "one request must produce exactly one dropped-format-key DEBUG line; got {warns}"
            ))
        });
    }

    /// An operator `payload_extras` `output_config` schema must ship with the
    /// `additionalProperties: false` repair: Anthropic (and AWS, which
    /// forwards to the same validator) rejects an object schema omitting it.
    #[test]
    fn operator_supplied_output_schema_is_repaired_on_the_invoke_body() {
        // Arrange
        let cfg = fake_cfg();
        let req = with_payload_extras(
            user_req(),
            json!({
                "output_config": {
                    "format": {
                        "type": "json_schema",
                        "schema": {
                            "type": "object",
                            "properties": {
                                "address": {
                                    "type": "object",
                                    "properties": {"street": {"type": "string"}}
                                }
                            }
                        }
                    }
                }
            }),
        );

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        let schema = &body["output_config"]["format"]["schema"];
        assert_eq!(
            schema["additionalProperties"],
            json!(false),
            "the merge-supplied root schema must ship repaired: {body}"
        );
        assert_eq!(
            schema["properties"]["address"]["additionalProperties"],
            json!(false),
            "a nested object omitting the key 400s even when the root carries it: {body}"
        );
    }

    /// A non-`false` `additionalProperties` from an operator `payload_extras`
    /// schema beside a `response_format` one yields ONE WARN for the request.
    /// An operator counting these lines would otherwise double-count it.
    #[test]
    fn additional_properties_forward_warns_once_across_both_write_paths() {
        // Arrange
        let cfg = fake_cfg();
        let mut req = with_payload_extras(
            user_req(),
            json!({
                "output_config": {
                    "format": {
                        "type": "json_schema",
                        "schema": {"type": "object", "additionalProperties": true}
                    }
                }
            }),
        );
        req.response_format = Some(json!({
            "type": "json_schema",
            "json_schema": {
                "name": "caller-widget",
                "schema": {"type": "object", "additionalProperties": true}
            }
        }));

        // Act
        let mut body = serde_json::Value::Null;
        let events = routectl_testkit::capture_events(|| {
            body = normalize_request(&cfg, &req).unwrap();
        });

        // Assert
        assert_eq!(
            body["output_config"]["format"]["schema"]["additionalProperties"],
            json!(true),
            "a present non-false value is forwarded verbatim, never overwritten: {body}"
        );
        let warns: Vec<&routectl_testkit::CapturedEvent> = events
            .iter()
            .filter(|e| e.field("event") == Some("output_schema_additional_properties_not_false"))
            .collect();
        assert_eq!(
            warns.len(),
            1,
            "one request must produce exactly one additionalProperties WARN; got {events:?}"
        );
        assert_eq!(warns[0].level, tracing::Level::WARN);
    }

    /// This lane egresses to a Bedrock endpoint, never to the genuine
    /// Anthropic host, so a routectl reasoning envelope inside a
    /// `redacted_thinking` block rides through byte-for-byte. Pins the
    /// EXPLICIT passthrough this call site selects, so a later edit that
    /// flips the shared normalizer's terminal-host argument here shows up
    /// as a failing test rather than as a silent wire change.
    #[test]
    fn reasoning_envelope_passes_through_verbatim_on_bedrock_invoke() {
        // Arrange
        use routectl_core::{ContentPart, KnownContentPart, reasoning_envelope};
        let envelope = reasoning_envelope::wrap(
            routectl_core::OPENAI_RESPONSES_V1,
            Some("rs_42"),
            "rsn_abc123-payload",
        );
        let cfg = fake_cfg();
        let mut req = user_req();
        req.messages = vec![
            req.messages[0].clone(),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::RedactedThinking {
                        data: envelope.clone(),
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::Text {
                        text: "answer".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                ]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into();

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        let data: Vec<&str> = body["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .filter_map(|m| m["content"].as_array())
            .flatten()
            .filter(|b| b["type"] == "redacted_thinking")
            .filter_map(|b| b["data"].as_str())
            .collect();
        assert_eq!(
            data,
            vec![envelope.as_str()],
            "Bedrock Invoke must keep the envelope verbatim: {body}"
        );
    }
}
