//! `additionalModelRequestFields` bag assembly for AWS Converse.
//!
//! AWS Converse forwards this bag verbatim to the underlying model. For
//! Claude on Converse it carries the same fields routectl puts on a
//! direct Anthropic-API body: `thinking`, `anthropic_beta`, top-level
//! `cache_control`, `output_config`, the Anthropic-defined `tools`, plus the
//! request's extras (the client's
//! forward-compat sweep and the operator's `payload_extras`).
//!
//! Routectl-managed keys are shielded from extras overrides via
//! `managed_keys::is_managed_key` -- an extras entry cannot silently replace
//! the `thinking` block we computed.

use serde_json::{Map, Value};

use crate::anthropic_family::{AnthropicFamily, anthropic_family};
use routectl_core::{AnthropicThinking, ChatRequest, RequestProvenance, sanitize_for_log};

use routectl_core::wire_check::{EditKind, EditSite, EgressKind};

use crate::anthropic_api::request::{
    AnthropicFormat, DroppedFormatKeys, build_output_config, client_sent_output_config_effort,
    compose_thinking, is_active_thinking_type, peek_thinking,
};
use crate::anthropic_api::types::WireThinking;
use crate::managed_keys::{
    Dialect, ForeignDialectExtraTally, MatchingIngress, client_extras_for, is_managed_key,
    readable_extra,
};

use super::super::betas::{operator_floor, union_and_deposit_betas, withhold_betas};
use super::super::{BedrockApiShape, BedrockConfig};
use super::request::ClientFingerprintStripTally;
use super::types::ConverseToolChoice;

/// Build the `additionalModelRequestFields` bag. Returns None when no
/// fields land in the bag (avoids emitting `additionalModelRequestFields:
/// {}` upstream).
///
/// `anthropic_beta` drops the request's withheld client flags exactly as
/// the Invoke adapter does (see `super::super::betas`). AWS validates the
/// flag set independently per-request whether the body shape is
/// Invoke (Anthropic-shape body) or Converse (`additionalModelRequestFields`).
/// The Invoke gotcha applies on both paths: a single unsupported flag
/// 400s the entire request.
///
/// The post-translation `tool_choice` reference is consumed solely by
/// `strip_thinking_when_tool_choice_forces_use` -- when toolChoice
/// resolves to `{any:{}}` or `{tool:{name}}`, Anthropic forbids pairing
/// active thinking with that tool_choice and the Converse upstream 400s.
/// The strip removes active thinking from the final bag while leaving
/// toolChoice intact (the caller's intent to force a tool is preserved).
pub(super) fn build_additional_fields(
    cfg: &BedrockConfig,
    req: &ChatRequest,
    tool_choice: Option<&ConverseToolChoice>,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Option<Value> {
    let mut bag: Map<String, Value> = Map::new();
    let mut foreign = ForeignDialectExtraTally::default();
    insert_thinking(req, &mut bag);
    // After `insert_thinking`, which writes `output_config` wholesale, and
    // before the `response_format` conversion, whose `or_insert` then leaves
    // the client's format in place.
    insert_client_output_format(req, &mut bag, &mut foreign);
    let converted_format_keys = insert_response_format(req, &mut bag);
    insert_anthropic_beta(req, &mut bag);
    insert_top_level_cache_control(req, &mut bag);
    super::tools::insert_builtin_tools(cfg, req, &mut bag);
    let provider_actions = insert_provider_extras(cfg, req, &mut bag, fingerprint, &mut foreign);
    // Converse sends no ingress's wire shape, so carried members never ride
    // it; they count with the request's foreign top-level keys.
    crate::managed_keys::withhold_carried_members(req, EgressKind::BedrockConverse, &mut foreign);
    // Once per REQUEST per class, never once per withheld key: a bag whose
    // extras collide on three managed keys is one policy-action event against
    // this lane's request-volume denominator. Flushed here, outside any
    // fallible body, so a request that later fails still counts.
    //
    // The fingerprint strip is deliberately NOT among these: it fires from
    // three surfaces of one request across two modules, so its tally is owned
    // by the whole-request translation and flushed there.
    provider_actions.flush();
    flush_foreign_dialect_tally(cfg, &foreign);

    // Anthropic forbids active `thinking` alongside a `tool_choice` that
    // forces tool use. Strip it from the bag when toolChoice has resolved to
    // `{any:{}}` or `{tool:{name}}`. Runs after every bag writer so the check
    // operates on the fully composed bag (insert_thinking + provider_extras,
    // filtered for managed keys), matching the wire body the request will
    // carry.
    strip_thinking_when_tool_choice_forces_use(cfg, req, &mut bag, tool_choice);

    // After every bag writer and the forced-tool strip, and before the passes
    // that read the bag, so a withheld member neither counts its converted
    // format's lost keys, implies a beta, nor draws the inert-cache warning.
    // Before the beta withhold too: on a non-Claude model the router has
    // already marked every client flag withheld, and the projection must see
    // those flags to declare and count their loss as its own.
    project_bag_for_non_claude(cfg, req, &mut bag);

    // Drop the request's router-withheld client flags; every other flag
    // reaches the wire verbatim and the operator floor is never withheld.
    // Invoke applies the same withhold. See `super::super::betas` for the
    // full contract. After the projection, a non-Claude bag holds only the
    // operator floor, so this drops and counts nothing there.
    withhold_client_betas(cfg, req, &mut bag);
    let converted_format_keys = if bag.contains_key("output_config") {
        count_converted_format_key_loss(converted_format_keys)
    } else {
        DroppedFormatKeys::default()
    };
    warn_inert_top_level_cache_control(&bag);

    // Scrub the `output_config.format` keys Anthropic cannot represent from
    // the fully composed bag, so every path that can write the field is
    // covered rather than just the shared converter. One DEBUG line for the request,
    // from whichever path supplied the keys.
    converted_format_keys
        .merged(crate::anthropic_api::request::drop_unrepresentable_output_format_keys(&mut bag))
        .emit(&cfg.id);

    // The display-updates beta is implied by the final bag rather than
    // opted into by the client, so it unions here, after the withhold and
    // every strip that could change what ships: a withheld entry cannot drop
    // it, and a bag whose `thinking` was removed does not gain it. An empty
    // bag implies nothing, so the union never fills one. Structured outputs
    // imply no beta on this lane: a client's own structured-outputs flag is
    // forwarded or withheld like any other client flag.
    union_and_deposit_betas(cfg, req, BedrockApiShape::Converse, &mut bag);
    let mut bag = Value::Object(bag);

    if let Some(obj) = bag.as_object_mut() {
        super::super::body_fields::drop_unrepresentable_body_fields(
            &cfg.id,
            obj,
            super::super::body_fields::FilterContext::ConverseAdditionalFields,
        );
        if obj.is_empty() {
            return None;
        }
    }
    Some(bag)
}

/// Per-request record of `additionalModelRequestFields` entries WITHHELD
/// during bag assembly by the PROVIDER-EXTRAS path (the Anthropic ingress's
/// forward-compat sweep). Lane: bedrock-converse. The class here is a policy
/// action rather than a drop -- the Converse bag could carry the value and the
/// upstream would accept it; routectl refuses to let a swept key override one
/// it manages. The field is a per-request FLAG rather than a key count: the
/// per-key log already names the offending key, and the `(lane, class)`
/// counters are per-REQUEST by contract.
///
/// The client-fingerprint strip this path also performs is NOT a field here:
/// it fires from two further surfaces outside this module, so the whole-request
/// translation owns that tally and this path records into the one it is handed.
#[must_use = "the tally must be flushed once per request or the policy-action count is lost"]
#[derive(Default)]
struct ProviderExtrasPolicyActions {
    provider_extra_managed_key_conflict: bool,
}

impl ProviderExtrasPolicyActions {
    fn flush(&self) {
        if self.provider_extra_managed_key_conflict {
            crate::translation_drop_metrics::record_translation_policy_action(
                super::LANE,
                "provider_extra_managed_key_conflict",
            );
        }
    }
}

/// Layer canonical `req.provider_extras` (the Anthropic ingress's
/// forward-compat sweep destination) into the bag. Without this, top-
/// level Anthropic body fields routectl doesn't model
/// (`context_management`, `mcp_servers`, `container`, the legacy-
/// merged `output_config.format`, ...) silently disappear at the
/// Converse egress because they're stored in `provider_extras`, not
/// on canonical's typed surface.
///
/// Source: `req.provider_extras`, mostly the Anthropic ingress's
/// forward-compat sweep. Withholding here is by design
/// (the swept key conflicts with a key routectl builds itself, e.g.
/// `thinking`) and was flooding `routectl-warn.log` on every
/// claude-code request. The refusal log fires at DEBUG with neutral
/// phrasing.
///
/// Only a request from the Anthropic ingress (or a library caller) forwards
/// its swept keys here: the bag reaches Claude as Anthropic body fields.
/// Another dialect's keys are withheld into `foreign`; the operator's
/// `payload_extras` forward whatever the provenance.
///
/// Returns the request's policy-action flags for the caller to flush once.
fn insert_provider_extras(
    cfg: &BedrockConfig,
    req: &ChatRequest,
    bag: &mut Map<String, Value>,
    fingerprint: &mut ClientFingerprintStripTally,
    foreign: &mut ForeignDialectExtraTally,
) -> ProviderExtrasPolicyActions {
    let mut actions = ProviderExtrasPolicyActions::default();
    let mut client_extras = client_extras_for(
        req,
        Dialect::BedrockConverse,
        MatchingIngress::Http(RequestProvenance::AnthropicIngress),
        &[crate::bedrock::CLIENT_FINGERPRINT_METADATA_KEY],
    );
    crate::parallel_tools::claim_foreign_key(req, &mut client_extras.foreign_keys);
    foreign.record(&client_extras.foreign_keys);
    crate::managed_keys::declare_foreign_keys(
        crate::anthropic_api::wire_edits::tap_of(req),
        &client_extras.foreign_keys,
    );
    let Some(extras) = client_extras
        .forwardable
        .as_deref()
        .and_then(Value::as_object)
    else {
        return actions;
    };
    for (k, v) in extras {
        // Read by `insert_client_output_format` under the same dialect rule,
        // which counted it there when another dialect's client sent it.
        if k == CLIENT_OUTPUT_CONFIG_KEY && foreign.contains(CLIENT_OUTPUT_CONFIG_KEY) {
            continue;
        }
        // A Responses client's reasoning remainder is no override of the
        // managed `reasoning` key: the request translation declares it and
        // counts its loss under its own class.
        if k == crate::responses_reasoning::REASONING_REMAINDER_KEY
            && crate::responses_reasoning::reasoning_remainder(req).is_some()
        {
            continue;
        }
        // A swept forward-compat key that collides with a field routectl
        // itself computes cannot be forwarded: the bag has exactly one slot
        // per key, and letting the client value win would silently replace
        // the `thinking` block (or the Converse body field) routectl derived
        // from canonical. Baked seed verdict per foundations sec 14.
        // SEED-VERDICT: structural -- the bag has one slot per key, so a
        // client value cannot coexist with the field routectl derives.
        // TRANSLATION-DROP: policy-action class=provider_extra_managed_key_conflict test=provider_extra_managed_key_conflict_bumps_the_policy_action_counter_once
        if is_managed_key(Dialect::BedrockConverse, k) {
            actions.provider_extra_managed_key_conflict = true;
            tracing::debug!(
                provider = %cfg.id,
                key = %sanitize_for_log(k),
                "forward-compat extra would override routectl-managed key; \
                 dropped (Converse)"
            );
            continue;
        }
        // Withhold the client's `metadata` block: it carries the client
        // fingerprint (`user_id`, `account_uuid`) and Bedrock is always a
        // third-party upstream. The operator's own `payload_extras` value
        // takes its slot. The drop is deliberate and NOT representability-driven: the wire
        // would carry the block fine, and routectl declines to send it.
        //
        // One of THREE surfaces of this lane that withhold the same
        // fingerprint; they share the request's tally so a client sending it
        // on more than one still counts as one policy action. Counted only
        // when the client contributed something the operator's value lacks.
        // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=client_fingerprint_strip_bumps_the_policy_action_counter_once
        if k == crate::bedrock::CLIENT_FINGERPRINT_METADATA_KEY {
            let operator = crate::operator_extras::operator_value(req, k);
            if crate::operator_extras::client_value_differs(req, k, operator.as_ref()) {
                fingerprint.record();
                crate::operator_extras::declare_client_value_strip(req, k, operator.as_ref());
                tracing::debug!(
                    provider = %cfg.id,
                    "stripped client metadata fingerprint from Converse \
                     additionalModelRequestFields (third-party upstream)"
                );
            }
            if let Some(v) = operator {
                bag.insert(k.clone(), v);
            }
            continue;
        }
        bag.insert(k.clone(), v.clone());
    }
    actions
}

/// Count this request's foreign-dialect client extras on the Converse lane.
/// AWS hands the bag to the model as model-specific parameters, and Claude
/// refuses another dialect's keys there as extra inputs.
/// TRANSLATION-DROP: lane=bedrock-converse class=foreign_dialect_extra test=foreign_dialect_extras_are_absent_from_every_anthropic_shape_egress_and_counted_once
fn flush_foreign_dialect_tally(cfg: &BedrockConfig, tally: &ForeignDialectExtraTally) {
    if tally.dropped() {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "foreign_dialect_extra",
        );
        tracing::debug!(
            provider = %cfg.id,
            keys = %tally.keys_for_log(),
            "bedrock-converse egress: client extras from another ingress dialect dropped",
        );
    }
}

/// Top-level extras key whose `format` member the Converse bag reads.
const CLIENT_OUTPUT_CONFIG_KEY: &str = "output_config";

/// Merge the Anthropic client's own `output_config.format` into the bag's
/// `output_config`, beside any effort `insert_thinking` composed.
/// `output_config` is a managed bag key, so `insert_provider_extras` withholds
/// the client's object whole; `format` is the one member forwarded, as the
/// Anthropic egress forwards it. The final-bag passes scrub, repair and gate
/// it like a converted format.
///
/// Read under the same dialect rule as every other client extra: only from
/// the Anthropic ingress or a library caller, otherwise only the operator's
/// own `payload_extras` value. Another dialect's `output_config` is noted in
/// `foreign`, so it counts once with the request's other foreign keys.
fn insert_client_output_format(
    req: &ChatRequest,
    bag: &mut Map<String, Value>,
    foreign: &mut ForeignDialectExtraTally,
) {
    let read = readable_extra(
        req,
        RequestProvenance::AnthropicIngress,
        CLIENT_OUTPUT_CONFIG_KEY,
    );
    if read.foreign {
        foreign.record(&[CLIENT_OUTPUT_CONFIG_KEY]);
        crate::managed_keys::declare_foreign_keys(
            crate::anthropic_api::wire_edits::tap_of(req),
            &[CLIENT_OUTPUT_CONFIG_KEY],
        );
    }
    let Some(format) = read.value.and_then(|config| config.get("format")) else {
        return;
    };
    crate::anthropic_api::request::set_output_config_format(bag, format.clone());
}

/// Honor the canonical structured-output directive on the Converse bag by
/// mapping `req.response_format` (OpenAI-shape) onto Anthropic's
/// `output_config.format`, the shape AWS forwards verbatim to Claude. Uses
/// the same shared converter as the Anthropic-API egress so both Claude
/// seams emit the identical wire field. Merges into any `output_config`
/// `insert_thinking` already wrote (its effort), preserving that sibling;
/// a caller-supplied `output_config.format` is left untouched.
///
/// Non-Claude Converse models refuse Anthropic bag keys outright rather than
/// ignoring them, so the format written here is later withheld for such a
/// model with the rest of `output_config` (see
/// [`project_bag_for_non_claude`]); an operator
/// `[capability.overrides]` `unsupported` declaration is what routes a
/// structured-output request away from one instead.
///
/// An unrecognized type tag is counted here, once per request: this runs once
/// per bag assembly and nothing it does can fail afterwards. The conversion's
/// lost `name` / `strict` are returned rather than counted, since only the
/// final bag knows whether the format ships. A conversion that loses to the
/// client's own format loses nothing and reports nothing.
fn insert_response_format(req: &ChatRequest, bag: &mut Map<String, Value>) -> DroppedFormatKeys {
    let Some(rf) = req.response_format.as_ref() else {
        return DroppedFormatKeys::default();
    };
    match crate::anthropic_api::request::response_format_to_anthropic_format(rf) {
        AnthropicFormat::Mapped(format, dropped) => {
            if !crate::anthropic_api::request::set_output_config_format(bag, format) {
                return DroppedFormatKeys::default();
            }
            dropped
        }
        AnthropicFormat::UnrecognizedType => {
            crate::translation_drop_metrics::record_translation_drop(
                super::LANE,
                "response_format_unrepresentable",
            );
            DroppedFormatKeys::default()
        }
        AnthropicFormat::PlainText | AnthropicFormat::Malformed => DroppedFormatKeys::default(),
    }
}

/// Count a shipped `response_format` conversion's lost `name` / `strict` once
/// for the request, and hand the keys on for the request's one DEBUG line.
/// TRANSLATION-DROP: lane=bedrock-converse class=response_format_keys_unrepresentable test=response_format_name_and_strict_count_once_on_the_converse_lane
fn count_converted_format_key_loss(dropped: DroppedFormatKeys) -> DroppedFormatKeys {
    if dropped.any() {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "response_format_keys_unrepresentable",
        );
    }
    dropped
}

/// Keep only what the operator set in the bag of a model whose id proves it
/// is not Claude: each top-level `payload_extras` key routectl does not
/// manage, with the operator's own value, and `anthropic_beta` cut to the
/// operator floor. Every other member is withheld. The bag's writers all
/// emit Anthropic-format members, and Nova, Llama and GPT refuse such a key
/// outright (`extraneous key [...] is not permitted`, `Unknown parameter`),
/// so the rule is by source rather than by a list of known members. An id
/// that proves nothing (an inference-profile ARN) keeps the bag whole, as a
/// Claude id does.
///
/// Each withheld member is declared removed at its own pointer, and a member
/// cut to the operator's part (a client flag beside an operator beta pin, a
/// client value merged under an operator key) declared rewritten; a key that
/// is not token-shaped stays undeclared. The request counts once, whatever it
/// lost. Runs before the router-selected beta withhold, so the client flags
/// the router marked withheld for this model are this pass's loss.
/// TRANSLATION-DROP: lane=bedrock-converse class=anthropic_format_unrepresentable test=a_non_claude_converse_bag_withholds_every_anthropic_member_and_counts_once
fn project_bag_for_non_claude(
    cfg: &BedrockConfig,
    req: &ChatRequest,
    bag: &mut Map<String, Value>,
) {
    if anthropic_family(&cfg.model_id) != AnthropicFamily::No {
        return;
    }
    let tap = crate::anthropic_api::wire_edits::tap_of(req);
    let mut withheld: Vec<String> = Vec::new();
    for (key, value) in std::mem::take(bag) {
        if let Some(kept) = operator_member(req, &key, &value) {
            if kept != value {
                declare_bag_member(tap, &key, EditKind::Rewrite);
                withheld.push(key.clone());
            }
            bag.insert(key, kept);
            continue;
        }
        declare_bag_member(tap, &key, EditKind::Remove);
        withheld.push(key);
    }
    if withheld.is_empty() {
        return;
    }
    crate::translation_drop_metrics::record_translation_drop(
        super::LANE,
        "anthropic_format_unrepresentable",
    );
    tracing::debug!(
        provider = %cfg.id,
        model = %sanitize_for_log(&cfg.model_id),
        members = %sanitize_for_log(&withheld.join(",")),
        "dropped Anthropic-format members from Converse additionalModelRequestFields: \
         the non-Claude model refuses them"
    );
}

/// The value a bag member keeps on a non-Claude model, or `None` when it is
/// withheld: the operator floor of `anthropic_beta`, or the operator's own
/// `payload_extras` value for a key routectl does not manage, cut to what the
/// attempt's merged extras still carry so a client value merged under it does
/// not ride along.
fn operator_member(req: &ChatRequest, key: &str, value: &Value) -> Option<Value> {
    if key == "anthropic_beta" {
        let floor = operator_floor(req);
        let kept: Vec<Value> = value
            .as_array()?
            .iter()
            .filter(|flag| flag.as_str().is_some_and(|f| floor.iter().any(|o| o == f)))
            .cloned()
            .collect();
        return (!kept.is_empty()).then_some(Value::Array(kept));
    }
    if is_managed_key(Dialect::BedrockConverse, key) {
        return None;
    }
    let operator = req
        .routectl_internal
        .operator_payload_extras
        .as_deref()?
        .get(key)?;
    let merged = req.provider_extras.as_ref()?.get(key)?;
    crate::operator_extras::retained_operator_value(operator, merged)
}

fn declare_bag_member(tap: Option<&routectl_core::wire_check::WireTap>, key: &str, kind: EditKind) {
    if let Some(path) = crate::wire_declare::member_pointer("", key) {
        crate::anthropic_api::wire_edits::declare(tap, EditSite::DialectFieldStrip, path, kind);
    }
}

/// AWS Converse caches only through per-block `cachePoint` blocks and ignores
/// a top-level marker in the bag, so a shipped one is inert: warn so a caller
/// who set it knows the caching it asked for will not happen on this path.
fn warn_inert_top_level_cache_control(bag: &Map<String, Value>) {
    if bag.contains_key("cache_control") {
        tracing::warn!(
            "top-level cache_control on Converse path does not produce \
             caching (only per-block cachePoint does); forwarding inert \
             in additionalModelRequestFields"
        );
    }
}

/// Compose the bag's `thinking` through the Anthropic egress's own
/// `compose_thinking`, so Converse emits what that egress emits: an
/// Anthropic client's object as sent, or a translation of canonical
/// reasoning. `display` rides verbatim and an absent one stays absent:
/// Converse accepted and honored the field on `enabled` and `adaptive`
/// when measured live, and the upstream default is model-dependent.
fn insert_thinking(req: &ChatRequest, bag: &mut Map<String, Value>) {
    let thinking = compose_thinking(req);
    if let Some(v) = thinking.as_ref().and_then(|t| serde_json::to_value(t).ok()) {
        bag.insert("thinking".to_string(), v);
    }
    if let Some(effort) = output_config_effort(req, thinking.as_ref()) {
        bag.insert(
            "output_config".to_string(),
            serde_json::json!({"effort": effort}),
        );
    }
}

/// The bag's `output_config.effort`.
///
/// Without a thinking carrier, the Anthropic egress's `build_output_config`
/// decides it (adaptive thinking only). With one, an effort the client sent
/// in its own `output_config` is forwarded as sent beside whatever thinking
/// type ships, including "none". Otherwise routectl composes an effort only
/// beside adaptive thinking, as the Anthropic egress does: a repaired retry
/// that ships enabled thinking to a model without adaptive carries no effort
/// for that model to refuse. The composed effort is the canonical one
/// translated, where "none" means omit (a carrier can stand on a request
/// whose effort came from another dialect's reasoning switch), then mapped
/// into Anthropic's range.
fn output_config_effort(req: &ChatRequest, thinking: Option<&WireThinking>) -> Option<String> {
    if matches!(
        req.routectl_internal.anthropic_thinking,
        AnthropicThinking::NotCaptured
    ) {
        return build_output_config(req, thinking).map(|oc| oc.effort);
    }
    let effort = req.reasoning.as_ref()?.effort.as_deref()?;
    if client_sent_output_config_effort(req) {
        return Some(effort.to_string());
    }
    if thinking.and_then(WireThinking::thinking_type) != Some("adaptive") {
        return None;
    }
    crate::effort::wire_effort(effort)
        .map(|level| crate::effort::anthropic_effort_level(level).to_string())
}

/// The `output_config.effort` the bag carries for `req` on `model_id`: none on
/// a model whose id names another vendor, which takes no Anthropic field, and
/// none where a composed effort goes with thinking a forced tool choice strips.
///
/// The forced choice is read as `emitted_thinking_type` reads it. Logs nothing.
pub fn emitted_effort(model_id: &str, req: &ChatRequest) -> Option<String> {
    if anthropic_family(model_id) == AnthropicFamily::No {
        return None;
    }
    let thinking = peek_thinking(req);
    let effort = output_config_effort(req, thinking.as_ref())?;
    let is_stripped = thinking
        .as_ref()
        .and_then(WireThinking::thinking_type)
        .is_some_and(is_active_thinking_type)
        && crate::anthropic_api::emitted_thinking_type(req).is_none();
    (!is_stripped || client_sent_output_config_effort(req)).then_some(effort)
}

/// The canonical `anthropic_beta` (header-lifted by the Anthropic ingress,
/// with the operator's `header_extras` pins already unioned in by the
/// router), each flag once at its first-seen position.
fn insert_anthropic_beta(req: &ChatRequest, bag: &mut Map<String, Value>) {
    let betas = crate::beta_withhold::merge_unique(
        req.anthropic_beta
            .iter()
            .map(|flag| Value::String(flag.clone())),
        Value::as_str,
    );
    if !betas.is_empty() {
        bag.insert("anthropic_beta".to_string(), Value::Array(betas));
    }
}

/// Apply the shared Bedrock beta withhold to the bag and count a withheld
/// client flag once per request, not once per flag.
fn withhold_client_betas(cfg: &BedrockConfig, req: &ChatRequest, bag: &mut Map<String, Value>) {
    // The router put each withheld flag in the set because its seed or a
    // learned verdict says this lane's upstream rejects it, so the upstream
    // compels the loss.
    // TRANSLATION-DROP: lane=bedrock-converse class=anthropic_beta_rejected_by_bedrock test=bedrock_rejected_beta_withhold_bumps_the_drop_counter_once
    if withhold_betas(
        &cfg.id,
        bag,
        &req.routectl_internal.withheld_betas,
        operator_floor(req),
    ) {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "anthropic_beta_rejected_by_bedrock",
        );
    }
}

fn insert_top_level_cache_control(req: &ChatRequest, bag: &mut Map<String, Value>) {
    if let Some(cc) = req.cache_control.as_ref() {
        // Forwarded inert so the bag mirrors the Anthropic shape; the warning
        // fires after the non-Claude projection, only for a marker that ships.
        let mut cc = cc.clone();
        let _ = crate::cache_marker_members::MemberStrip::All.apply(&mut cc);
        if let Ok(v) = serde_json::to_value(&cc) {
            bag.insert("cache_control".to_string(), v);
        }
    }
}

/// The Converse half of the anthropic-api egress's forced-tool rule
/// (`crate::anthropic_api::extras::shipped_thinking`):
/// AWS forwards the bag verbatim to Claude, which 400s on active thinking
/// beside a forcing tool choice. When the post-translation `toolChoice` is
/// `Any` or `Tool` and the bag's `thinking.type` is `enabled` or `adaptive`,
/// strip `thinking` (NOT `toolChoice`; the caller's intent to force a tool is
/// preserved). `disabled`, `between_tools`, and an unknown type ride as sent.
/// The bag's `output_config.effort` goes with the stripped thinking only when
/// routectl composed it; the client's own effort stays.
///
/// A baked seed, as on the anthropic-api egress: the rejection names no
/// field path and no envelope of it is captured.
///
/// The declared pointer is relative to the bag, like every Converse thinking
/// declaration: the bag carries the Anthropic body's fields, and the
/// rejection parser drops the bag prefix from the paths it names.
fn strip_thinking_when_tool_choice_forces_use(
    cfg: &BedrockConfig,
    req: &ChatRequest,
    bag: &mut Map<String, Value>,
    tool_choice: Option<&ConverseToolChoice>,
) {
    let variant = match tool_choice {
        Some(ConverseToolChoice::Any { .. }) => "any",
        Some(ConverseToolChoice::Tool { .. }) => "tool",
        Some(ConverseToolChoice::Auto { .. }) | None => return,
    };
    let is_active = bag
        .get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        .is_some_and(is_active_thinking_type);
    if !is_active {
        return;
    }
    bag.remove("thinking");
    crate::anthropic_api::wire_edits::declare(
        crate::anthropic_api::wire_edits::tap_of(req),
        EditSite::ThinkingStripForcedToolUse,
        "/thinking",
        EditKind::Remove,
    );
    if !client_sent_output_config_effort(req) {
        crate::effort::drop_orphaned_output_config_effort(bag);
    }
    tracing::debug!(
        provider = %cfg.id,
        tool_choice_type = variant,
        "stripped active thinking from Converse additionalModelRequestFields: \
         toolChoice forces tool use; Anthropic forbids the combo"
    );
}

// The floor and client beta lists merge into the bag's `anthropic_beta`.
#[cfg(test)]
#[path = "extras_beta_merge_tests.rs"]
mod beta_merge_tests;

#[cfg(test)]
#[path = "extras_composed_effort_tests.rs"]
mod composed_effort_tests;

#[cfg(test)]
mod tests {
    use super::super::request::ClientFingerprintStripTally;
    use super::super::types::{ConverseSpecificTool, ConverseToolChoice, EmptyObject};
    use super::{build_additional_fields, strip_thinking_when_tool_choice_forces_use};
    use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
    use crate::managed_keys::{Dialect, is_managed_key};
    use routectl_core::{ChatRequest, Message, MessageContent, ReasoningConfig, Role};
    use tracing_test::traced_test;

    #[test]
    fn output_config_is_managed_key() {
        // Regression: adaptive-thinking writes output_config into the
        // bag; an operator-supplied value must not silently override.
        assert!(is_managed_key(Dialect::BedrockConverse, "output_config"));
    }

    #[test]
    fn standard_managed_keys_are_recognized() {
        for k in [
            "messages",
            "system",
            "inferenceConfig",
            "toolConfig",
            "additionalModelResponseFieldPaths",
            "anthropic_beta",
            "thinking",
            "cache_control",
        ] {
            assert!(
                is_managed_key(Dialect::BedrockConverse, k),
                "expected {k:?} managed"
            );
        }
    }

    #[test]
    fn non_managed_keys_pass_through() {
        for k in ["top_k", "service_tier", "container"] {
            assert!(
                !is_managed_key(Dialect::BedrockConverse, k),
                "expected {k:?} NOT managed"
            );
        }
    }

    /// The Anthropic `metadata` block carries client identity
    /// (`user_id`, `account_uuid`) and must NOT reach AWS via the
    /// CLIENT provider_extras path -- Bedrock is always a third-party
    /// upstream. `insert_provider_extras` skips it so it never lands in
    /// `additionalModelRequestFields`. (The operator's own `payload_extras`
    /// metadata takes its slot; see `metadata_and_beta_trace_tests`.)
    #[test]
    fn client_metadata_fingerprint_skipped_from_converse_bag() {
        use serde_json::{Map, json};
        // Arrange: client supplies a metadata fingerprint via
        // provider_extras and sets req.user (the canonical mirror).
        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.user = Some("u-1".into());
        req.provider_extras = Some(json!({
            "metadata": {"user_id": "u-1", "account_uuid": "a-2"}
        }));

        // Act: drive insert_provider_extras directly so the assertion
        // targets the client path in isolation.
        let mut bag: Map<String, serde_json::Value> = Map::new();
        // Drives the helper in isolation and never flushes, so the tally is
        // deliberately discarded.
        let _ = super::insert_provider_extras(
            &cfg,
            &req,
            &mut bag,
            &mut ClientFingerprintStripTally::default(),
            &mut super::ForeignDialectExtraTally::default(),
        );

        // Assert: no metadata key, and no fingerprint substring.
        assert!(
            !bag.contains_key("metadata"),
            "client metadata fingerprint leaked into Converse bag: {bag:?}"
        );
        let serialized = serde_json::Value::Object(bag).to_string();
        assert!(
            !serialized.contains("u-1"),
            "user_id fingerprint leaked into Converse bag: {serialized}"
        );
        assert!(
            !serialized.contains("a-2"),
            "account_uuid fingerprint leaked into Converse bag: {serialized}"
        );
    }

    /// A top-level cache_control on the Converse path is forwarded inert
    /// into the bag (no wire change) but must emit a WARN so a caller who
    /// asked for caching knows it will not happen via this path.
    #[traced_test]
    #[test]
    fn top_level_cache_control_warns_and_forwards_inert() {
        // Arrange
        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.cache_control = Some(routectl_core::cache_control::CacheControl::ephemeral_1h());

        // Act
        let bag = build_additional_fields(
            &cfg,
            &req,
            None,
            &mut ClientFingerprintStripTally::default(),
        )
        .expect("bag should be present");

        // Assert: WARN fired, and the marker is still forwarded inert
        // (wire shape unchanged from the prior drop-silently behavior
        // except for the log).
        assert!(
            logs_contain("top-level cache_control on Converse path does not produce caching"),
            "expected a WARN when top-level cache_control reaches Converse"
        );
        assert!(
            bag.get("cache_control")
                .and_then(|v| v.as_object())
                .is_some_and(|o| !o.is_empty()),
            "top-level cache_control must still be forwarded inert as a \
             non-empty object: {bag:?}"
        );
    }

    /// No top-level cache_control means no WARN -- the common path stays
    /// quiet.
    #[test]
    fn no_top_level_cache_control_does_not_warn() {
        // Arrange: req_with_thinking carries no cache_control; the control
        // carries one, proving the capture would see the WARN.
        let cfg = fake_cfg();
        let req = req_with_thinking();
        let mut control = req_with_thinking();
        control.cache_control = Some(routectl_core::cache_control::CacheControl::ephemeral_1h());

        // Act: the WARN carries no provider field, so the two assemblies run
        // in separate captures and the control's count is pinned alongside.
        let assemble = |r: &ChatRequest| {
            routectl_testkit::capture_events(|| {
                let _ = build_additional_fields(
                    &cfg,
                    r,
                    None,
                    &mut ClientFingerprintStripTally::default(),
                );
            })
        };
        let control_events = assemble(&control);
        let events = assemble(&req);

        // Assert
        assert_eq!(
            converse_cache_control_warns(&control_events),
            1,
            "the marked control must warn once; captured {control_events:?}"
        );
        assert_eq!(
            converse_cache_control_warns(&events),
            0,
            "WARN must not fire when no top-level cache_control is present; captured {events:?}"
        );
    }

    fn converse_cache_control_warns(events: &[routectl_testkit::CapturedEvent]) -> usize {
        events
            .iter()
            .filter(|e| {
                e.message
                    .contains("top-level cache_control on Converse path does not produce caching")
            })
            .count()
    }

    // -----------------------------------------------------------------
    // toolChoice + thinking conflict resolution (Converse parallel)
    //
    // Anthropic-on-Converse honors the same constraint as Anthropic
    // direct: a `thinking` block in `additionalModelRequestFields`
    // alongside `toolChoice` set to `{any:{}}` or `{tool:{name}}` causes
    // AWS to forward to Anthropic which 400s. The strip removes thinking
    // from the bag (NOT toolChoice; the caller's intent to force a tool
    // is preserved).
    // -----------------------------------------------------------------

    /// Test config with `max_tokens > 1024` so legacy thinking is
    /// composed onto the bag.
    fn fake_cfg() -> BedrockConfig {
        BedrockConfig {
            id: "bedrock:test-converse".into(),
            region: "us-west-2".into(),
            model_id: "anthropic.claude-sonnet-4-5".into(),
            api_shape: BedrockApiShape::Converse,
            creds: BedrockCreds::BearerKey { key: "test".into() },
            user_agent: None,
            header_extras: Vec::new(),
        }
    }

    /// Helper: build a ChatRequest with reasoning enabled (-> thinking
    /// composition) at a `max_tokens` that fits the legacy floor.
    fn req_with_thinking() -> ChatRequest {
        ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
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
            max_tokens: Some(2048),
            reasoning: Some(ReasoningConfig {
                effort: Some("high".into()),
                max_tokens: None,
                exclude: None,
                enabled: Some(true),
            }),
            ..Default::default()
        }
    }

    /// True when `thinking` is absent from the wire bag. A `None` bag
    /// (no fields at all) and a `Some(obj)` without a `thinking` key
    /// are both wire-equivalent: nothing thinking-related reaches AWS.
    fn bag_thinking_absent(bag: &Option<serde_json::Value>) -> bool {
        match bag {
            None => true,
            Some(v) => v.as_object().is_none_or(|o| o.get("thinking").is_none()),
        }
    }

    #[test]
    fn tool_choice_any_with_thinking_strips_thinking() {
        // Arrange
        let cfg = fake_cfg();
        let req = req_with_thinking();
        let tc = ConverseToolChoice::Any {
            any: EmptyObject {},
        };

        // Act
        let bag = build_additional_fields(
            &cfg,
            &req,
            Some(&tc),
            &mut ClientFingerprintStripTally::default(),
        );

        // Assert: thinking dropped. Because thinking was the only field
        // in the bag, the now-empty bag collapses to None -- either way
        // thinking is gone from the wire.
        assert!(
            bag_thinking_absent(&bag),
            "thinking must be stripped when toolChoice is Any, got: {bag:?}"
        );
    }

    #[test]
    fn tool_choice_tool_with_thinking_strips_thinking() {
        // Arrange: the Claude Code WebSearch shape that motivated the fix.
        let cfg = fake_cfg();
        let req = req_with_thinking();
        let tc = ConverseToolChoice::Tool {
            tool: ConverseSpecificTool {
                name: "web_search".into(),
            },
        };

        // Act
        let bag = build_additional_fields(
            &cfg,
            &req,
            Some(&tc),
            &mut ClientFingerprintStripTally::default(),
        );

        // Assert: thinking dropped (bag collapses to None when empty).
        assert!(
            bag_thinking_absent(&bag),
            "thinking must be stripped when toolChoice is Tool, got: {bag:?}"
        );
    }

    #[test]
    fn tool_choice_auto_with_thinking_keeps_thinking() {
        // Regression guard: Auto does not force tool use, so thinking
        // must survive in the bag.
        let cfg = fake_cfg();
        let req = req_with_thinking();
        let tc = ConverseToolChoice::Auto {
            auto: EmptyObject {},
        };

        let bag = build_additional_fields(
            &cfg,
            &req,
            Some(&tc),
            &mut ClientFingerprintStripTally::default(),
        )
        .expect("bag should be present");
        let bag = bag.as_object().expect("bag is an object");

        assert_eq!(
            bag.get("thinking").and_then(|v| v.get("type")),
            Some(&serde_json::Value::String("adaptive".into())),
            "thinking must survive on toolChoice Auto, got: {bag:?}"
        );
    }

    #[test]
    fn no_tool_choice_with_thinking_keeps_thinking() {
        // Regression guard: absent toolChoice never triggers the strip.
        let cfg = fake_cfg();
        let req = req_with_thinking();

        let bag = build_additional_fields(
            &cfg,
            &req,
            None,
            &mut ClientFingerprintStripTally::default(),
        )
        .expect("bag should be present");
        let bag = bag.as_object().expect("bag is an object");

        assert_eq!(
            bag.get("thinking").and_then(|v| v.get("type")),
            Some(&serde_json::Value::String("adaptive".into())),
            "thinking must survive when toolChoice is absent, got: {bag:?}"
        );
    }

    #[test]
    fn forced_tool_choice_strips_effort_but_preserves_sibling_format() {
        // Arrange: directly invoke the strip function on a bag carrying
        // adaptive thinking + output_config with both effort and a
        // structured-output format sibling. The strip must drop only
        // effort; format is orthogonal and must survive -- parallel to
        // the anthropic_api request.rs test
        // `forced_tool_choice_strips_effort_but_preserves_sibling_format`.
        use serde_json::{Map, json};

        let cfg = fake_cfg();
        let mut bag: Map<String, serde_json::Value> = Map::new();
        bag.insert("thinking".to_string(), json!({"type": "adaptive"}));
        bag.insert(
            "output_config".to_string(),
            json!({
                "effort": "high",
                "format": {
                    "type": "json_schema",
                    "schema": {"type": "object", "required": ["x"]}
                }
            }),
        );
        let tc = ConverseToolChoice::Tool {
            tool: ConverseSpecificTool {
                name: "web_search".into(),
            },
        };

        // Act
        strip_thinking_when_tool_choice_forces_use(&cfg, &req_with_thinking(), &mut bag, Some(&tc));

        // Assert: thinking gone, effort gone, format preserved.
        assert!(
            !bag.contains_key("thinking"),
            "thinking must be stripped; got: {bag:?}"
        );
        let oc = bag
            .get("output_config")
            .expect("output_config must survive when format sibling remains");
        assert!(
            oc.get("effort").is_none(),
            "effort must be stripped; got: {oc}"
        );
        assert_eq!(oc["format"]["type"], "json_schema");
        assert_eq!(oc["format"]["schema"]["required"][0], "x");
    }

    /// A request carrying `response_format` maps to `output_config.format`
    /// in the Converse bag, which implies no structured-outputs beta: the
    /// bag's `anthropic_beta` is what the client sent minus what the withhold
    /// removed.
    #[test]
    fn structured_outputs_beta_on_converse_is_the_clients_own() {
        use serde_json::json;

        const FLAG: &str = routectl_core::identity::anthropic::STRUCTURED_OUTPUTS_BETA;
        // (name, client betas, withheld, wire anthropic_beta)
        type Row = (
            &'static str,
            &'static [&'static str],
            &'static [&'static str],
            Option<serde_json::Value>,
        );
        let rows: [Row; 4] = [
            ("no client flag", &[], &[], None),
            (
                "client flag forwarded in place",
                &["flag-a", FLAG, "flag-b"],
                &[],
                Some(json!(["flag-a", FLAG, "flag-b"])),
            ),
            (
                "withheld client flag dropped",
                &[FLAG, "flag-a"],
                &[FLAG],
                Some(json!(["flag-a"])),
            ),
            ("the only flag withheld", &[FLAG], &[FLAG], None),
        ];

        for (name, client, withheld, want) in rows {
            let mut req = req_with_thinking();
            req.anthropic_beta = client.iter().map(|f| (*f).to_string()).collect();
            req.routectl_internal.withheld_betas =
                withheld.iter().map(|f| (*f).to_string()).collect();
            req.response_format = Some(json!({
                "type": "json_schema",
                "json_schema": {"name": "widget", "schema": {"type": "object"}},
            }));

            let bag = build_additional_fields(
                &fake_cfg(),
                &req,
                None,
                &mut ClientFingerprintStripTally::default(),
            )
            .expect("bag should be present");
            let bag = bag.as_object().expect("bag is an object");

            assert!(
                bag.get("output_config")
                    .and_then(|oc| oc.get("format"))
                    .is_some(),
                "{name}: premise: the format reaches the bag; got: {bag:?}"
            );
            assert_eq!(bag.get("anthropic_beta"), want.as_ref(), "{name}");
        }
    }

    /// Regression guard: a bag with no `output_config.format` gains no
    /// structured-outputs beta. A bag with one gains none either; the table
    /// test above covers that case.
    #[test]
    fn no_structured_output_format_gains_no_beta() {
        let flag = routectl_core::identity::anthropic::STRUCTURED_OUTPUTS_BETA;
        let cfg = fake_cfg();
        let req = req_with_thinking();

        let bag = build_additional_fields(
            &cfg,
            &req,
            None,
            &mut ClientFingerprintStripTally::default(),
        )
        .expect("bag should be present");
        let bag = bag.as_object().expect("bag is an object");

        assert!(
            bag.get("output_config")
                .and_then(|oc| oc.get("format"))
                .is_none(),
            "precondition: no structured-output directive in this request; got: {bag:?}"
        );
        let carries_flag = bag
            .get("anthropic_beta")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.iter().any(|b| b.as_str() == Some(flag)));
        assert!(
            !carries_flag,
            "no structured-output format must yield no structured-outputs beta; got: {bag:?}"
        );
    }

    /// The Converse seam emits the SAME single drop diagnostic as the
    /// Anthropic egress -- one WARN per bag assembly, naming which keys were
    /// omitted and never the caller's schema name.
    #[test]
    fn bag_assembly_warns_once_for_the_dropped_format_keys() {
        use serde_json::json;

        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.response_format = Some(json!({
            "type": "json_schema",
            "json_schema": {
                "name": "secret-widget-name",
                "schema": {"type": "object"},
                "strict": true
            }
        }));

        let mut bag = None;
        let events = routectl_testkit::capture_events(|| {
            bag = build_additional_fields(
                &cfg,
                &req,
                None,
                &mut ClientFingerprintStripTally::default(),
            );
        });
        let bag = bag.expect("bag should be present");

        let fmt = bag["output_config"]["format"]
            .as_object()
            .expect("format must be an object");
        assert!(
            fmt.get("name").is_none() && fmt.get("strict").is_none(),
            "neither key may reach the Converse bag; got: {bag}"
        );
        let drops: Vec<_> = events
            .iter()
            .filter(|e| {
                e.field("event")
                    == Some(crate::anthropic_api::request::OUTPUT_FORMAT_KEY_DROP_EVENT)
            })
            .collect();
        assert_eq!(
            drops.len(),
            1,
            "expected exactly one dropped-format-key event; captured {events:?}"
        );
        assert_eq!(drops[0].level, tracing::Level::DEBUG, "{:?}", drops[0]);
        assert_eq!(drops[0].field("provider"), Some(cfg.id.as_str()));
        assert_eq!(drops[0].field("dropped_name"), Some("true"));
        assert_eq!(drops[0].field("dropped_strict"), Some("true"));
        // The drop event above is the capture-is-live control for this scan.
        assert!(
            events
                .iter()
                .all(|e| !format!("{e:?}").contains("secret-widget-name")),
            "the caller-controlled schema name must never be logged; captured {events:?}"
        );
    }

    // -- thinking.display forwarding -----------------------------------

    const THINKING_DISPLAY_UPDATES_BETA: &str = "thinking-display-updates-2026-08-18";

    /// Helper: `req_with_thinking()` with the display string an Anthropic
    /// ingress captured on the carrier (`None` = the caller sent no display).
    fn req_with_display(display: Option<&str>) -> ChatRequest {
        let mut req = req_with_thinking();
        req.routectl_internal.anthropic_thinking_display = display.map(str::to_string);
        req
    }

    fn bag_for(cfg: &BedrockConfig, req: &ChatRequest) -> serde_json::Value {
        build_additional_fields(cfg, req, None, &mut ClientFingerprintStripTally::default())
            .expect("thinking fills the bag")
    }

    fn bag_betas(bag: &serde_json::Value) -> Vec<String> {
        bag.get("anthropic_beta")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|b| b.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Each display state a caller can send: the bag's `thinking` object is
    /// byte-identical to the direct-Anthropic serialization of the same
    /// request, so a present display rides verbatim and an absent one stays
    /// absent (never defaulted). Converse accepted and honored `display` on
    /// the `enabled` shape (sonnet-4-6, opus-4-6) when measured live.
    #[test]
    fn converse_bag_forwards_display_verbatim_on_the_enabled_shape() {
        for display in [None, Some("summarized"), Some("omitted")] {
            // Arrange
            let cfg = fake_cfg();
            let mut req = req_with_display(display);
            if let Some(reasoning) = req.reasoning.as_mut() {
                reasoning.max_tokens = Some(1500);
            }
            let direct = serde_json::to_value(
                crate::anthropic_api::request::build_thinking(&req).expect("thinking is active"),
            )
            .expect("thinking serializes");

            // Act
            let bag = bag_for(&cfg, &req);

            // Assert
            assert_eq!(
                bag["thinking"]["type"], "enabled",
                "precondition: the enabled shape must be the one under test"
            );
            assert_eq!(
                bag["thinking"], direct,
                "Converse must carry the same thinking bytes as the direct path \
                 (display={display:?})"
            );
            assert_eq!(
                bag["thinking"].get("display").and_then(|d| d.as_str()),
                display,
                "display must be forwarded verbatim, absent staying absent"
            );
            assert!(
                !bag_betas(&bag)
                    .iter()
                    .any(|b| b == THINKING_DISPLAY_UPDATES_BETA),
                "only `updates` earns the display beta; got: {bag}"
            );
        }
    }

    /// A display value this hub does not model forwards verbatim, without
    /// gaining the `updates` beta: upstream owns the vocabulary.
    #[test]
    fn converse_bag_forwards_unknown_display_without_a_beta() {
        // Arrange
        let cfg = fake_cfg();
        let req = req_with_display(Some("future-mode"));

        // Act
        let bag = bag_for(&cfg, &req);

        // Assert
        assert_eq!(bag["thinking"]["display"], "future-mode");
        assert!(
            bag.get("anthropic_beta").is_none(),
            "an unknown display must not manufacture any beta; got: {bag}"
        );
    }

    /// `updates` is gated behind its own beta. The flag is implied by the
    /// shipped bag rather than opted into by the client, so a withheld entry
    /// naming it cannot drop it.
    #[test]
    fn updates_display_unions_its_beta_past_a_withheld_entry_naming_it() {
        // Arrange
        let cfg = fake_cfg();
        let mut req = req_with_display(Some("updates"));
        req.anthropic_beta = vec![THINKING_DISPLAY_UPDATES_BETA.to_string()];
        req.routectl_internal.withheld_betas =
            std::iter::once(THINKING_DISPLAY_UPDATES_BETA.to_string()).collect();

        // Act
        let bag = bag_for(&cfg, &req);

        // Assert
        assert_eq!(bag["thinking"]["display"], "updates");
        assert_eq!(
            bag_betas(&bag),
            vec![THINKING_DISPLAY_UPDATES_BETA.to_string()],
            "the updates beta must ride exactly once; got: {bag}"
        );
    }

    /// A client that already sent the beta (header-lifted) gets it once,
    /// in its original position, not a second copy appended by the union.
    #[test]
    fn updates_display_beta_is_not_duplicated_when_the_client_sent_it() {
        // Arrange
        let cfg = fake_cfg();
        let mut req = req_with_display(Some("updates"));
        req.anthropic_beta = vec![
            THINKING_DISPLAY_UPDATES_BETA.to_string(),
            "context-1m-2025-08-07".to_string(),
        ];

        // Act
        let bag = bag_for(&cfg, &req);

        // Assert
        assert_eq!(
            bag_betas(&bag),
            vec![
                THINKING_DISPLAY_UPDATES_BETA.to_string(),
                "context-1m-2025-08-07".to_string(),
            ],
            "the client-sent flag must be neither duplicated nor reordered; got: {bag}"
        );
    }

    /// When a forcing tool_choice strips thinking, no display ships, so its
    /// beta must not ship either. The non-forcing control proves the same
    /// request otherwise gains the flag.
    #[test]
    fn updates_display_beta_is_withheld_when_forced_tool_choice_strips_thinking() {
        // Arrange
        let cfg = fake_cfg();
        let req = req_with_display(Some("updates"));
        let forced = ConverseToolChoice::Any {
            any: EmptyObject {},
        };

        // Act
        let stripped = build_additional_fields(
            &cfg,
            &req,
            Some(&forced),
            &mut ClientFingerprintStripTally::default(),
        );
        let control = bag_for(&cfg, &req);

        // Assert
        assert!(
            bag_thinking_absent(&stripped),
            "precondition: the forcing tool_choice strips thinking; got: {stripped:?}"
        );
        let stripped_betas = stripped.as_ref().map(bag_betas).unwrap_or_default();
        assert!(
            !stripped_betas
                .iter()
                .any(|b| b == THINKING_DISPLAY_UPDATES_BETA),
            "no thinking on the wire -> no display beta; got: {stripped:?}"
        );
        assert!(
            bag_betas(&control)
                .iter()
                .any(|b| b == THINKING_DISPLAY_UPDATES_BETA),
            "positive control: without the forcing choice the beta rides; got: {control}"
        );
    }

    // -----------------------------------------------------------------
    // The three `additionalModelRequestFields` policy-action classes and
    // their per-request counters. None is a wire-representability loss: the
    // bag could carry every one of these values, and routectl withholds
    // them, so they count on the policy-action counter and never on the drop
    // counter. Log capture uses `routectl_testkit::capture_events` because
    // the withheld KEY rides as a structured field, which a substring match
    // on rendered output cannot assert.
    // -----------------------------------------------------------------

    fn bag_policy_action_count(class: &str) -> u64 {
        crate::translation_drop_metrics::translation_policy_action_snapshot()
            .into_iter()
            .find(|e| e.lane == "bedrock-converse" && e.policy_class == class)
            .map_or(0, |e| e.action_count)
    }

    /// The drop counter for the same `(lane, class)` pair, read so each
    /// pinning test can prove the class left the DROP vocabulary rather than
    /// merely arriving in the policy one.
    fn bag_drop_count(class: &str) -> u64 {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == "bedrock-converse" && e.drop_class == class)
            .map_or(0, |e| e.drop_count)
    }

    /// The EMITTED WIRE VALUE for the bag: what actually rides in
    /// `additionalModelRequestFields`. A key can only be proven dropped
    /// against this, never against an intermediate typed view.
    /// Drive the bag builder the way the request translation does: with a
    /// fingerprint tally that is flushed once after the build. The flush is
    /// the translation's in production, so a test reading the strip counter
    /// back has to close the same loop or it reads a tally nobody emptied.
    fn emitted_bag(cfg: &BedrockConfig, req: &ChatRequest) -> serde_json::Value {
        let mut fingerprint = ClientFingerprintStripTally::default();
        let bag = build_additional_fields(cfg, req, None, &mut fingerprint)
            .unwrap_or(serde_json::Value::Null);
        super::super::request::flush_fingerprint_tally(&fingerprint);
        bag
    }

    /// NEGATIVE CONTROL. A forward-compat swept key colliding with a
    /// routectl-managed field cannot be forwarded (one slot per key), so it
    /// is withheld at DEBUG and the counter advances once for the request.
    #[test]
    fn provider_extra_managed_key_conflict_bumps_the_policy_action_counter_once() {
        // Arrange -- `thinking` is managed; `top_k` is representable.
        let before = bag_policy_action_count("provider_extra_managed_key_conflict");
        let drops_before = bag_drop_count("provider_extra_managed_key_conflict");
        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.provider_extras = Some(serde_json::json!({
            "thinking": {"type": "sentinel-client-thinking"},
            "top_k": 40,
        }));

        // Act
        let mut bag = serde_json::Value::Null;
        let events = routectl_testkit::capture_events(|| {
            bag = emitted_bag(&cfg, &req);
        });
        let after = bag_policy_action_count("provider_extra_managed_key_conflict");
        let drops_after = bag_drop_count("provider_extra_managed_key_conflict");

        // Assert 1 -- the DEBUG fired, naming the key as a structured field.
        let event = events
            .iter()
            .find(|e| {
                e.message
                    .contains("forward-compat extra would override routectl-managed key")
            })
            .unwrap_or_else(|| panic!("the conflict must be logged; got: {events:?}"));
        assert_eq!(event.field("key"), Some("thinking"));

        // Assert 2 -- the client's colliding value is absent from the
        // EMITTED bag; the routectl-derived `thinking` is what shipped.
        assert!(
            !bag.to_string().contains("sentinel-client-thinking"),
            "the colliding client value must not reach the upstream; emitted bag: {bag}"
        );

        // Assert 3 -- positive control: the non-colliding sibling survived
        // in that same emitted bag.
        assert_eq!(
            bag.get("top_k"),
            Some(&serde_json::json!(40)),
            "a non-managed extra must survive the drop; emitted bag: {bag}"
        );

        assert_eq!(
            after - before,
            1,
            "the conflict counter must advance by exactly one for this request"
        );
        // Assert 4 -- the class left the DROP vocabulary: refusing an
        // override is not a representability loss, and the two vocabularies
        // must stay disjoint.
        assert_eq!(
            drops_after, drops_before,
            "a policy action must not also count as a translation drop"
        );
    }

    /// Two colliding keys in ONE request is one policy-action EVENT, not two.
    #[test]
    fn two_provider_extra_conflicts_bump_the_policy_action_counter_once() {
        // Arrange
        let before = bag_policy_action_count("provider_extra_managed_key_conflict");
        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.provider_extras = Some(serde_json::json!({
            "thinking": {"type": "evil"},
            "toolConfig": {"tools": []},
        }));

        // Act
        let _ = emitted_bag(&cfg, &req);
        let after = bag_policy_action_count("provider_extra_managed_key_conflict");

        // Assert
        assert_eq!(
            after - before,
            1,
            "two colliding keys in one request is one policy-action event, not two"
        );
    }

    /// POSITIVE CONTROL: extras that collide with nothing advance no
    /// conflict counter and log no conflict at all.
    #[test]
    fn non_colliding_provider_extras_advance_no_conflict_counter() {
        // Arrange
        let before = bag_policy_action_count("provider_extra_managed_key_conflict");
        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.provider_extras = Some(serde_json::json!({"top_k": 40}));

        // Act
        let mut bag = serde_json::Value::Null;
        let events = routectl_testkit::capture_events(|| {
            bag = emitted_bag(&cfg, &req);
        });
        let after = bag_policy_action_count("provider_extra_managed_key_conflict");

        // Assert
        assert_eq!(bag.get("top_k"), Some(&serde_json::json!(40)));
        assert!(
            !events
                .iter()
                .any(|e| e.message.contains("would override routectl-managed key")),
            "nothing collided, so nothing is owed a conflict log; got: {events:?}"
        );
        assert_eq!(after, before);
    }

    /// NEGATIVE CONTROL. The client fingerprint block is stripped on this
    /// seam because Bedrock is always a third-party upstream. The strip is
    /// deliberate and NOT representability-driven -- the wire would carry
    /// the block fine, and routectl declines to send it -- so it counts as a
    /// policy action, never as a translation drop.
    #[test]
    fn client_fingerprint_strip_bumps_the_policy_action_counter_once() {
        // Arrange
        let before = bag_policy_action_count("client_fingerprint_stripped");
        let drops_before = bag_drop_count("client_fingerprint_stripped");
        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.provider_extras = Some(serde_json::json!({
            "metadata": {"user_id": "sentinel-user", "account_uuid": "sentinel-account"},
            "top_k": 40,
        }));

        // Act
        let mut bag = serde_json::Value::Null;
        let events = routectl_testkit::capture_events(|| {
            bag = emitted_bag(&cfg, &req);
        });
        let after = bag_policy_action_count("client_fingerprint_stripped");
        let drops_after = bag_drop_count("client_fingerprint_stripped");

        // Assert 1 -- the strip was logged.
        assert!(
            events
                .iter()
                .any(|e| e.message.contains("stripped client metadata fingerprint")),
            "the strip must be logged; got: {events:?}"
        );

        // Assert 2 -- neither fingerprint value reaches the upstream in ANY
        // form. Asserting against the serialized bag rather than a key check
        // is what catches a value riding inside a nested member.
        let serialized = bag.to_string();
        for leak in ["sentinel-user", "sentinel-account"] {
            assert!(
                !serialized.contains(leak),
                "`{leak}` must not reach the third-party upstream; emitted bag: {serialized}"
            );
        }

        // Assert 3 -- positive control: the non-fingerprint sibling survived.
        assert_eq!(
            bag.get("top_k"),
            Some(&serde_json::json!(40)),
            "a non-fingerprint extra must survive the strip; emitted bag: {bag}"
        );

        assert_eq!(
            after - before,
            1,
            "the fingerprint-strip counter must advance by exactly one"
        );
        // Assert 4 -- the class left the DROP vocabulary. This class fires
        // on nearly every request to this lane, which is exactly why it must
        // never be in the drop rate's numerator.
        assert_eq!(
            drops_after, drops_before,
            "a privacy strip must not also count as a translation drop"
        );
    }

    /// POSITIVE CONTROL: extras carrying no fingerprint block advance no
    /// strip counter.
    #[test]
    fn extras_without_a_fingerprint_advance_no_strip_counter() {
        // Arrange
        let before = bag_policy_action_count("client_fingerprint_stripped");
        let cfg = fake_cfg();
        let mut req = req_with_thinking();
        req.provider_extras = Some(serde_json::json!({"top_k": 40}));

        // Act
        let bag = emitted_bag(&cfg, &req);
        let after = bag_policy_action_count("client_fingerprint_stripped");

        // Assert
        assert_eq!(bag.get("top_k"), Some(&serde_json::json!(40)));
        assert_eq!(after, before);
    }

    /// SINGLE-SOURCE pin for this lane's unrecognized `response_format` drop:
    /// absent from the emitted bag, counted once, and a mapped directive
    /// beside it as the positive control.
    #[test]
    fn an_unrecognized_response_format_is_absent_from_the_converse_bag_and_counted() {
        // Arrange
        let cfg = fake_cfg();
        let mut dropped = req_with_thinking();
        dropped.response_format = Some(serde_json::json!({"type": "zz_grammar_mode"}));
        let mut mapped = req_with_thinking();
        mapped.response_format = Some(serde_json::json!({"type": "json_object"}));

        // Act
        let before = bag_drop_count("response_format_unrepresentable");
        let dropped_bag = emitted_bag(&cfg, &dropped);
        let between = bag_drop_count("response_format_unrepresentable");
        let mapped_bag = emitted_bag(&cfg, &mapped);
        let after = bag_drop_count("response_format_unrepresentable");

        // Assert
        let rendered = serde_json::to_string(&dropped_bag).expect("bag serializes");
        assert!(!rendered.contains("zz_grammar_mode"), "{rendered}");
        assert!(
            dropped_bag
                .get("output_config")
                .and_then(|oc| oc.get("format"))
                .is_none(),
            "{rendered}"
        );
        assert_eq!(between - before, 1);
        assert_eq!(mapped_bag["output_config"]["format"]["type"], "json_object");
        assert_eq!(after, between, "a mapped directive loses nothing");
    }
}
