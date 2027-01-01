//! Welds the rejection parser to the committed rejection corpus: every
//! captured envelope has a stated outcome (a row, a localized path with no
//! row, or no localization), every grounded row is reached by a capture, and
//! near-miss wording resolves to nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use routectl_core::capability::{COMPUTER_USE, FailurePhase, SignalTier};
use routectl_core::error::Error;
use routectl_core::failure_class::{ClassifiedFailure, FailureClass, MatchedBy};
use routectl_core::wire_check::EgressKind;
use routectl_core::{MAX_ERROR_BODY_BYTES, ParsedErrorBody, UpstreamBody};
use serde_json::{Value, json};

use super::super::field_repair::{FieldRepairRow, FieldTransform, closed_table, grounded_table};
use super::super::learn_engine::SentEffort;
use super::super::wire_rejection::effort_and_thinking;
use super::{
    EchoedLimit, FieldIdentity, LocalizedPath, RejectionKind, RejectionValue, THINKING_TYPES,
    localize, parse_rejection, rejected_wire_path,
};

const BEDROCK_CAPTURE: &str = include_str!("../../tests/fixtures/bedrock_validation_capture.json");
const EFFORT_CAPTURE: &str = include_str!("../../tests/fixtures/effort_capture.json");
const FORCED_TOOL_CHOICE_CAPTURE: &str =
    include_str!("../../tests/fixtures/forced_tool_choice_capture.json");

const ANTHROPIC: &str = "anthropic-api";
const BEDROCK: &str = "bedrock";
const OPENAI_COMPAT: &str = "openai-compat";
const OPENAI_RESPONSES: &str = "openai-responses";

const DISPLAY_PATH: &str = "thinking.enabled.display";
const DISPLAY_MESSAGE: &str = "thinking.enabled.display: Input should be 'summarized', 'omitted'";
const CONVERSE_WRAPPER: &str = "The model returned the following errors: ";
const THINKING_DISABLED_PATH: &str = "thinking.type.disabled";
const THINKING_ADAPTIVE_PATH: &str = "thinking.type.adaptive";
const TEMPERATURE_PATH: &str = "temperature";
const MAX_TOKENS_PATH: &str = "max_tokens";
const EFFORT_PATH: &str = "output_config.effort";
const EFFORT_XHIGH: &str = "output_config.effort.xhigh";
/// The off-switch template exactly as the committed Bedrock capture spells it.
const THINKING_SWITCH_MESSAGE: &str = "To turn thinking off on this model, send \"thinking\": \
     {\"type\": \"between_tools\"} instead of {\"type\": \"disabled\"}. The model does not \
     think before responding.";

use RejectionKind::{InvalidValue, UnsupportedField};
use SignalTier::{Inferred, SelfIdentifying};

/// What the parser makes of one captured envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    /// Resolved to the closed-table row with this path.
    Row(&'static str, SignalTier, RejectionKind),
    /// Localized a path that has no row, shown canonicalized with a trailing
    /// `[]` when the raw path ended in an index.
    Unresolved(String, SignalTier, RejectionKind),
    /// No arm localized a path.
    NotLocalized,
}

/// What the parser makes of one envelope drawn by a request whose sent
/// effort level is not known.
fn outcome(kind: &str, status: u16, body: &str) -> Outcome {
    outcome_sent(kind, status, body, SentEffort::Unknown)
}

/// What the parser makes of one envelope drawn by a request that sent the
/// effort level `sent`.
fn outcome_sent(kind: &str, status: u16, body: &str, sent: SentEffort) -> Outcome {
    let egress = crate::router::field_repair::direct_egress(kind);
    outcome_on(kind, egress, status, body, sent)
}

/// The egress a committed fixture was captured on: Converse where its note says
/// so, else the direct one of its kind.
pub(super) fn captured_egress(
    kind: &str,
    fixture: &Value,
) -> Option<routectl_core::wire_check::EgressKind> {
    let note = fixture["note"].as_str().unwrap_or_default();
    if kind == BEDROCK && note.contains(", Converse, ") {
        return Some(routectl_core::wire_check::EgressKind::BedrockConverse);
    }
    crate::router::field_repair::direct_egress(kind)
}

fn outcome_on(
    kind: &str,
    egress: Option<routectl_core::wire_check::EgressKind>,
    status: u16,
    body: &str,
    sent: SentEffort,
) -> Outcome {
    let body = UpstreamBody::new(body);
    if let Some(named) = parse_rejection(
        crate::router::FieldRepairTable::default(),
        kind,
        egress,
        status,
        body.parsed(),
        sent,
    ) {
        return Outcome::Row(named.row.path, named.tier, named.kind);
    }
    match body
        .parsed()
        .and_then(|p| localize(kind, egress, status, p))
    {
        Some(LocalizedPath {
            segments,
            ends_in_index,
            tier,
            kind,
            ..
        }) => {
            let marker = if ends_in_index { "[]" } else { "" };
            Outcome::Unresolved(format!("{}{marker}", segments.join(".")), tier, kind)
        }
        None => Outcome::NotLocalized,
    }
}

fn unresolved(path: &str, tier: SignalTier, kind: RejectionKind) -> Outcome {
    Outcome::Unresolved(path.to_string(), tier, kind)
}

fn anthropic_body(message: &str) -> String {
    json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
        .to_string()
}

fn bedrock_body(message: &str) -> String {
    json!({ "message": message }).to_string()
}

fn openai_body(message: &str, param: Option<&str>) -> String {
    json!({"error": {"message": message, "type": "invalid_request_error", "param": param}})
        .to_string()
}

fn openai_coded_body(message: &str, param: Option<&str>, code: &str) -> String {
    json!({
        "error": {"message": message, "type": "invalid_request_error", "param": param, "code": code}
    })
    .to_string()
}

fn rejections_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rejections")
}

/// The status and body of the committed `rejections/<kind>/<case>.json`.
fn fixture(kind: &str, case: &str) -> (u16, String) {
    let file = rejections_dir().join(kind).join(format!("{case}.json"));
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let status = u16::try_from(fixture["status"].as_u64().unwrap()).unwrap();
    (status, fixture["body"].as_str().unwrap().to_string())
}

/// The replacements `localize` reads from `body`, or `None` when it
/// localizes nothing.
fn replacements(kind: &str, status: u16, body: &str) -> Option<Vec<String>> {
    let body = UpstreamBody::new(body);
    let localized = localize(
        kind,
        crate::router::field_repair::direct_egress(kind),
        status,
        body.parsed()?,
    )?;
    Some(
        localized
            .replacements
            .iter()
            .map(|token| (*token).to_string())
            .collect(),
    )
}

/// The egress a capture record's lane sends through.
fn capture_egress(lane: &str) -> EgressKind {
    match lane {
        "anthropic-oauth" => EgressKind::AnthropicApi,
        "bedrock-invoke" => EgressKind::BedrockInvoke,
        "bedrock-converse" => EgressKind::BedrockConverse,
        "codex" => EgressKind::OpenaiResponses,
        "mantle-responses" => EgressKind::OpenaiResponsesMantle,
        "openrouter-anthropic" => EgressKind::OpenaiCompat,
        other => panic!("capture lane {other} has no egress mapping"),
    }
}

/// The effort level the request that drew the `<kind>/<case>` fixture sent,
/// read from its capture record's request shape by the egress reader itself;
/// unknown for a fixture with no capture record.
fn captured_sent_effort(fixture: &str) -> SentEffort {
    let capture: Value = serde_json::from_str(EFFORT_CAPTURE).unwrap();
    capture["cases"]
        .get(fixture)
        .map_or(SentEffort::Unknown, |case| {
            let egress = capture_egress(case["lane"].as_str().unwrap());
            effort_and_thinking(egress, &case["request_shape"]).0
        })
}

/// Every `rejections/<kind>/<case>.json` fixture, keyed `<kind>/<case>`, with
/// the outcome the parser reaches for it on the lane kind its directory names,
/// given the effort level its captured request sent.
fn corpus_outcomes() -> BTreeMap<String, Outcome> {
    let mut outcomes = BTreeMap::new();
    for kind_dir in std::fs::read_dir(rejections_dir()).expect("rejections dir") {
        let kind_dir = kind_dir.expect("dir entry").path();
        let kind = kind_dir.file_name().unwrap().to_str().unwrap().to_string();
        for file in std::fs::read_dir(&kind_dir).expect("kind dir") {
            let file = file.expect("file entry").path();
            let case = file.file_stem().unwrap().to_str().unwrap().to_string();
            let fixture: Value =
                serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
            let status = u16::try_from(fixture["status"].as_u64().unwrap()).unwrap();
            let body = fixture["body"].as_str().unwrap();
            let key = format!("{kind}/{case}");
            let sent = captured_sent_effort(&key);
            let egress = captured_egress(&kind, &fixture);
            outcomes.insert(key, outcome_on(&kind, egress, status, body, sent));
        }
    }
    outcomes
}

/// Every Bedrock validation canary, keyed by its capture name.
fn bedrock_canary_outcomes() -> BTreeMap<String, Outcome> {
    let capture: Value = serde_json::from_str(BEDROCK_CAPTURE).unwrap();
    capture["canaries"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, canary)| {
            let status = u16::try_from(canary["status"].as_u64().unwrap()).unwrap();
            let body = canary["body"].as_str().unwrap();
            (name.clone(), outcome(BEDROCK, status, body))
        })
        .collect()
}

#[test]
fn every_committed_rejection_fixture_resolves_to_a_row_or_is_reported_unresolved() {
    let expected: BTreeMap<String, Outcome> = [
        (
            "anthropic-api/beta-prompt-caching-scope-mantle",
            Outcome::NotLocalized,
        ),
        ("anthropic-api/beta-two-flags-mantle", Outcome::NotLocalized),
        (
            "anthropic-api/context-window-exceeded-messages",
            Outcome::NotLocalized,
        ),
        (
            "anthropic-api/count-tokens-thinking-adaptive-display-enum",
            unresolved("thinking.adaptive.display", SelfIdentifying, InvalidValue),
        ),
        (
            "anthropic-api/count-tokens-thinking-display-enum",
            Outcome::Row(DISPLAY_PATH, SelfIdentifying, InvalidValue),
        ),
        // The generic top-level message; the accepted set is only in
        // `metadata.raw`.
        (
            "anthropic-api/effort-invalid-value-openrouter",
            Outcome::NotLocalized,
        ),
        // Each effort fixture resolves to the row of the level its captured
        // request sent. A bogus level is out of rank, so it names no row.
        (
            "anthropic-api/effort-invalid-value-opus-4-8",
            unresolved(EFFORT_PATH, SelfIdentifying, InvalidValue),
        ),
        // A refusal of the effort parameter itself names neither a level
        // nor a path.
        (
            "anthropic-api/effort-parameter-unsupported-haiku-4-5",
            Outcome::NotLocalized,
        ),
        // Its Mantle capture, the anthropic Mantle pass-through control.
        (
            "anthropic-api/effort-parameter-unsupported-control-mantle",
            Outcome::NotLocalized,
        ),
        (
            "anthropic-api/effort-xhigh-unsupported-opus-4-5",
            Outcome::Row(EFFORT_XHIGH, SelfIdentifying, InvalidValue),
        ),
        (
            "anthropic-api/effort-xhigh-unsupported-sonnet-4-6",
            Outcome::Row(EFFORT_XHIGH, SelfIdentifying, InvalidValue),
        ),
        // The opus-4-5 refusal again, sent with no thinking object: the
        // missing thinking shape does not keep the sent level's row from
        // being named.
        (
            "anthropic-api/effort-xhigh-unsupported-thinking-absent-opus-4-5",
            Outcome::Row(EFFORT_XHIGH, SelfIdentifying, InvalidValue),
        ),
        // Effort sent with thinking disabled: the thinking refusal wins and
        // the effort level is never named.
        (
            "anthropic-api/effort-xhigh-thinking-disabled-opus-5-5",
            Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/inference-geo-unsupported-organization",
            unresolved("inference_geo", SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/max-tokens-above-model-limit-mantle",
            Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "anthropic-api/max-tokens-above-model-limit-messages",
            Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "anthropic-api/model-not-found-oauth-mythos-5-1",
            Outcome::NotLocalized,
        ),
        (
            "anthropic-api/oauth-token-invalid-anthropic",
            Outcome::NotLocalized,
        ),
        // The bare adaptive thinking refusal names no wire path in prose;
        // its exact text names the adaptive row, on the native endpoint,
        // Mantle, Invoke and Converse alike.
        (
            "anthropic-api/thinking-adaptive-unsupported-opus-4-5",
            Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/thinking-display-enum",
            Outcome::Row(DISPLAY_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "anthropic-api/thinking-display-enum-mantle",
            Outcome::Row(DISPLAY_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "anthropic-api/thinking-type-adaptive-unsupported-haiku-4-5-mantle",
            Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/thinking-type-adaptive-unsupported-mantle",
            Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/thinking-type-disabled-unsupported",
            Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/thinking-type-disabled-unsupported-mantle",
            Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/thinking-type-disabled-unsupported-opus-5-5-mantle",
            Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/thinking-type-enabled-unsupported-mantle",
            Outcome::Row("thinking.type.enabled", SelfIdentifying, UnsupportedField),
        ),
        (
            "anthropic-api/thinking-type-enabled-unsupported-sonnet-5-mantle",
            Outcome::Row("thinking.type.enabled", SelfIdentifying, UnsupportedField),
        ),
        // Names a refused tool type in prose, with the model id and a
        // model-specific list of accepted types around it; no wire path. The
        // capability matcher attributes it instead (see the tool-type corpus
        // test below).
        (
            "anthropic-api/tool-type-computer-unsupported-messages",
            Outcome::NotLocalized,
        ),
        // The tagged-union refusal's `tools.0:` prefix reads as the tools
        // array, which has no row.
        (
            "anthropic-api/tool-type-namespace-unsupported-messages",
            unresolved("tools[]", Inferred, InvalidValue),
        ),
        (
            "bedrock/beta-bag-key-extraneous-converse",
            Outcome::NotLocalized,
        ),
        (
            "bedrock/beta-bag-key-unknown-parameter-converse",
            Outcome::NotLocalized,
        ),
        (
            "bedrock/beta-redact-thinking-converse",
            Outcome::NotLocalized,
        ),
        ("bedrock/beta-redact-thinking-invoke", Outcome::NotLocalized),
        (
            "bedrock/data-retention-mode-unavailable-invoke",
            Outcome::NotLocalized,
        ),
        (
            "bedrock/effort-extra-input-invoke-opus-4-5",
            Outcome::Row(EFFORT_XHIGH, SelfIdentifying, UnsupportedField),
        ),
        (
            "bedrock/effort-invalid-value-invoke-opus-4-5-beta",
            Outcome::Row(EFFORT_XHIGH, SelfIdentifying, InvalidValue),
        ),
        // The serde unknown-variant message names a variant, not a path:
        // only the effort levels in its list imply the field.
        (
            "bedrock/effort-unknown-variant-converse-opus-4-8",
            unresolved(EFFORT_PATH, Inferred, InvalidValue),
        ),
        (
            "bedrock/effort-unknown-variant-invoke-opus-4-8",
            unresolved(EFFORT_PATH, Inferred, InvalidValue),
        ),
        (
            "bedrock/effort-xhigh-unsupported-converse-sonnet-4-6",
            Outcome::Row(EFFORT_XHIGH, SelfIdentifying, InvalidValue),
        ),
        (
            "bedrock/effort-xhigh-unsupported-invoke-sonnet-4-6",
            Outcome::Row(EFFORT_XHIGH, SelfIdentifying, InvalidValue),
        ),
        ("bedrock/input-too-long-converse", Outcome::NotLocalized),
        ("bedrock/input-too-long-invoke", Outcome::NotLocalized),
        (
            "bedrock/max-tokens-above-model-limit",
            Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "bedrock/max-tokens-above-model-limit-invoke",
            Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, InvalidValue),
        ),
        ("bedrock/model-end-of-life-converse", Outcome::NotLocalized),
        (
            "bedrock/search-result-field-unsupported",
            Outcome::Row("searchResult", SelfIdentifying, UnsupportedField),
        ),
        (
            "bedrock/temperature-field-unsupported",
            Outcome::Row(TEMPERATURE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "bedrock/thinking-adaptive-unsupported-converse-haiku-4-5",
            Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "bedrock/thinking-adaptive-unsupported-invoke-haiku-4-5",
            Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "bedrock/thinking-type-disabled-unsupported",
            Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "bedrock/thinking-type-enabled-unsupported",
            Outcome::Row("thinking.type.enabled", SelfIdentifying, UnsupportedField),
        ),
        // The serde refusal of a thinking type outside the model's variant
        // list, which names `thinking` and `type` in its own prose.
        (
            "bedrock/thinking-type-adaptive-unknown-variant-converse",
            Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField),
        ),
        // A model the route does not serve, `param` null: the compat Mantle
        // pass-through control.
        (
            "openai-compat/model-unsupported-on-route-control-mantle",
            Outcome::NotLocalized,
        ),
        // Range errors that name the parameter only in prose, with a null or
        // absent `param`: known forms on the direct Chat lane.
        (
            "openai-compat/temperature-out-of-range-deepseek",
            Outcome::Row(TEMPERATURE_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "openai-compat/temperature-out-of-range-openrouter",
            Outcome::Row(TEMPERATURE_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "openai-compat/unsupported-parameter-temperature",
            Outcome::Row(TEMPERATURE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/unsupported-parameter-top-p",
            Outcome::Row("top_p", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/unsupported-parameter-top-p-mantle",
            Outcome::Row("top_p", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/unsupported-parameter-presence-penalty",
            Outcome::Row("presence_penalty", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/unsupported-parameter-presence-penalty-mantle",
            Outcome::Row("presence_penalty", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/unsupported-parameter-frequency-penalty",
            Outcome::Row("frequency_penalty", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/unsupported-parameter-frequency-penalty-mantle",
            Outcome::Row("frequency_penalty", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/unsupported-parameter-parallel-tool-calls",
            Outcome::Row("parallel_tool_calls", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/parallel-tool-calls-feature-flat",
            Outcome::Row("parallel_tool_calls", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-compat/parallel-tool-calls-unprocessable-entity",
            Outcome::Row("parallel_tool_calls", SelfIdentifying, UnsupportedField),
        ),
        // The grammar reads the `max_tokens` path, but the compat Mantle lane
        // admits no row on it: the egress's reasoning-model rename is what
        // keeps this refusal from being drawn.
        (
            "openai-compat/unsupported-parameter-max-tokens-mantle",
            Outcome::Row("max_tokens", SelfIdentifying, UnsupportedField),
        ),
        // The grammar reads the row, but its `unsupported_value` code takes
        // the refusal out of the class the field gate passes on openai-compat,
        // so `rejected_field` refuses a live rejection with this envelope
        // before `parse_rejection` runs and it names no row.
        (
            "openai-compat/unsupported-value-temperature-mantle",
            Outcome::Row(TEMPERATURE_PATH, SelfIdentifying, InvalidValue),
        ),
        // A model the Responses API does not serve, `param` null: the
        // responses Mantle pass-through control.
        (
            "openai-responses/model-unsupported-api-control-mantle",
            Outcome::NotLocalized,
        ),
        (
            "openai-responses/model-not-supported-chatgpt-account-codex",
            Outcome::NotLocalized,
        ),
        (
            "openai-responses/oauth-token-invalid-issuer-codex",
            Outcome::NotLocalized,
        ),
        // `reasoning.effort` is the Responses spelling of the effort field.
        (
            "openai-responses/reasoning-effort-invalid-value-codex",
            unresolved(EFFORT_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "openai-responses/reasoning-effort-invalid-value-codex-gpt-5-6",
            unresolved(EFFORT_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "openai-responses/reasoning-effort-invalid-value-mantle",
            unresolved(EFFORT_PATH, SelfIdentifying, InvalidValue),
        ),
        // A level the model does not take, though the route's schema does.
        (
            "openai-responses/reasoning-effort-max-unsupported-mantle",
            Outcome::Row("output_config.effort.max", SelfIdentifying, InvalidValue),
        ),
        (
            "openai-responses/reasoning-effort-minimal-unsupported-codex",
            Outcome::Row(
                "output_config.effort.minimal",
                SelfIdentifying,
                InvalidValue,
            ),
        ),
        (
            "openai-responses/reasoning-effort-minimal-unsupported-mantle",
            Outcome::Row(
                "output_config.effort.minimal",
                SelfIdentifying,
                InvalidValue,
            ),
        ),
        // The unsupported-parameter template naming its own `error.param`
        // localizes the member; the lane's view has no row for it, so the
        // generic carried-member arm is what can act on it.
        (
            "openai-responses/unsupported-parameter-frequency-penalty-mantle",
            unresolved("frequency_penalty", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-responses/unsupported-parameter-presence-penalty-mantle",
            unresolved("presence_penalty", SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-responses/unsupported-parameter-temperature-mantle",
            unresolved(TEMPERATURE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "openai-responses/unsupported-parameter-top-p-mantle",
            unresolved("top_p", SelfIdentifying, UnsupportedField),
        ),
    ]
    .into_iter()
    .map(|(case, outcome)| (case.to_string(), outcome))
    .collect();

    assert_eq!(corpus_outcomes(), expected);
}

#[test]
fn every_bedrock_validation_canary_resolves_to_a_row_or_is_reported_unresolved() {
    let expected: BTreeMap<String, Outcome> = [
        ("advisor-tool", Outcome::NotLocalized),
        ("computer-aws-sonnet-4-6", Outcome::NotLocalized),
        ("computer-aws-sonnet-5", Outcome::NotLocalized),
        ("converse-advisor-composed", Outcome::NotLocalized),
        (
            "converse-field-probe",
            unresolved(
                "thinking.adaptive.routectl_probe_garbage",
                SelfIdentifying,
                UnsupportedField,
            ),
        ),
        ("converse-web-search-composed", Outcome::NotLocalized),
        (
            "schema-error-converse-sonnet-4-6",
            unresolved("output_config.format.schema", Inferred, InvalidValue),
        ),
        (
            "schema-error-invoke-sonnet-4-6",
            unresolved("output_config.format.schema", Inferred, InvalidValue),
        ),
        (
            "structured-output-converse-opus-5-5",
            unresolved("output_config.format", SelfIdentifying, UnsupportedField),
        ),
        (
            "structured-output-invoke-opus-5-5",
            unresolved("output_config.format", SelfIdentifying, UnsupportedField),
        ),
        ("supp-bad-model-id", Outcome::NotLocalized),
        // Names no field: the refused input is a `tool_addition` /
        // `tool_removal` block in a prior system turn, history content no
        // closed-table row carries. The tool-change repair reads this
        // envelope instead and learns `tool_changes` after a stripped retry
        // succeeds (`tool_change_repair`, whose tests weld that reading to
        // this same canary).
        ("tool-changes-sonnet-5", Outcome::NotLocalized),
        (
            "tool-removal-messages-opus-5-5",
            unresolved("messages.content[]", Inferred, InvalidValue),
        ),
        (
            "toolset-name-opus-5-5",
            unresolved("tools.computer_toolset_20260801", Inferred, InvalidValue),
        ),
        ("unknown-beta", Outcome::NotLocalized),
        (
            "unknown-body-field",
            unresolved(
                "routectl_envelope_probe_field",
                SelfIdentifying,
                UnsupportedField,
            ),
        ),
        (
            "web-search-pydantic-sonnet-4-6",
            unresolved("tools[]", Inferred, InvalidValue),
        ),
        ("web-search-template-sonnet-5", Outcome::NotLocalized),
    ]
    .into_iter()
    .map(|(case, outcome)| (case.to_string(), outcome))
    .collect();

    assert_eq!(bedrock_canary_outcomes(), expected);
}

/// Every committed rejection fixture, whatever lane captured it, read as an
/// anthropic-api `BadRequest`: only the captured refused-tool-type envelope
/// names a capability, and it names `computer_use` as self-identifying wire
/// evidence.
#[test]
fn only_the_tool_type_fixture_attributes_a_capability_on_anthropic_api() {
    let mut attributed = BTreeMap::new();
    let mut read = 0;
    for kind_dir in std::fs::read_dir(rejections_dir()).expect("rejections dir") {
        let kind_dir = kind_dir.expect("dir entry").path();
        let kind = kind_dir.file_name().unwrap().to_str().unwrap().to_string();
        for file in std::fs::read_dir(&kind_dir).expect("kind dir") {
            let case = file.expect("file entry").path();
            let case = case.file_stem().unwrap().to_str().unwrap().to_string();
            let (status, body) = fixture(&kind, &case);
            let err = Error::upstream_full("p", status, body, None, None, None);
            let class = ClassifiedFailure {
                class: FailureClass::BadRequest,
                matched_by: MatchedBy::Status,
            };
            if let Some(resolved) =
                crate::capability_matcher::resolve_requested_capability(ANTHROPIC, &err, &class)
            {
                attributed.insert(format!("{kind}/{case}"), resolved);
            }
            read += 1;
        }
    }

    assert!(read > 20, "premise: the whole corpus was read, got {read}");
    assert_eq!(
        attributed,
        BTreeMap::from([(
            "anthropic-api/tool-type-computer-unsupported-messages".to_string(),
            (COMPUTER_USE.to_string(), SelfIdentifying, FailurePhase::F1,),
        )]),
    );
}

#[test]
fn the_forced_tool_choice_location_prefix_is_an_inferred_unresolved_path() {
    let capture: Value = serde_json::from_str(FORCED_TOOL_CHOICE_CAPTURE).unwrap();
    let anthropic = &capture["anthropic_api"];
    let status = u16::try_from(anthropic["status"].as_u64().unwrap()).unwrap();

    let reached = outcome(ANTHROPIC, status, anthropic["body"].as_str().unwrap());

    assert_eq!(reached, unresolved("tool_choice", Inferred, InvalidValue));
}

/// Every grounded row with a field of its own is reached as a row by a
/// committed fixture. A ranked row's last segment is a level, and which level
/// a refusal names is the sent request's, not the envelope's, so the ranked
/// family is grounded on its folded field instead: see
/// [`the_ranked_effort_family_is_grounded_per_spelling_and_grammar`].
#[test]
fn every_grounded_row_is_reached_by_a_committed_fixture() {
    let reached: Vec<&'static str> = corpus_outcomes()
        .into_values()
        .chain(bedrock_canary_outcomes().into_values())
        .filter_map(|outcome| match outcome {
            Outcome::Row(path, ..) => Some(path),
            _ => None,
        })
        .collect();

    for row in grounded_table().iter().filter(|row| !is_ranked(row)) {
        assert!(
            reached.contains(&row.path),
            "grounded row {} is reached by no committed rejection fixture",
            row.path,
        );
    }
}

/// The file-name prefix of a committed capture taken on the token-count
/// endpoint rather than on a completion.
const COUNT_TOKENS_CAPTURE_PREFIX: &str = "count-tokens-";

/// The one lane kind whose count endpoint a committed capture grounds.
const COUNT_GROUNDED_KIND: &str = ANTHROPIC;

/// A row is count-validated exactly when a committed count capture on the
/// grounded kind resolves to it: the flag is a claim that a count refuses the
/// field the way a completion does, so a row may carry it only on that
/// evidence, and a row the evidence names may not drop it.
///
/// Mutation checks: set `count_tokens_validates: true` on any other grounded
/// row -> red (a validated row no count capture grounds); set it back to
/// false on the display row -> red (a grounded row left unvalidated).
#[test]
fn a_row_is_count_validated_exactly_when_a_committed_count_capture_grounds_it() {
    let grounding: BTreeSet<&'static str> = corpus_outcomes()
        .into_iter()
        .filter(|(case, _)| {
            case.strip_prefix(COUNT_GROUNDED_KIND)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|name| name.starts_with(COUNT_TOKENS_CAPTURE_PREFIX))
        })
        .filter_map(|(_, outcome)| match outcome {
            Outcome::Row(path, ..) => Some(path),
            _ => None,
        })
        .collect();
    let validated: BTreeSet<&'static str> = grounded_table()
        .iter()
        .filter(|row| row.count_tokens_validates)
        .map(|row| row.path)
        .collect();

    assert_eq!(
        grounding,
        BTreeSet::from([DISPLAY_PATH]),
        "control: the committed count captures resolve to the display row",
    );
    assert_eq!(validated, grounding);
}

fn is_ranked(row: &FieldRepairRow) -> bool {
    matches!(row.transform, FieldTransform::RankedRewrite { .. })
}

/// How one committed envelope reads the ranked family's field: the lane kind
/// that spells it, then the grammar (tier and kind, by name, and whether the
/// template echoes the refused level).
type Grammar = (String, String, String, bool);

fn grammar(kind: &str, tier: SignalTier, rejection: RejectionKind, echoed: bool) -> Grammar {
    (
        kind.to_string(),
        format!("{tier:?}"),
        format!("{rejection:?}"),
        echoed,
    )
}

/// The grammars the committed corpus localizes onto `identity`.
fn grammars_localizing(identity: &FieldIdentity) -> BTreeSet<Grammar> {
    let mut grammars = BTreeSet::new();
    for kind_dir in std::fs::read_dir(rejections_dir()).expect("rejections dir") {
        let kind_dir = kind_dir.expect("dir entry").path();
        let kind = kind_dir.file_name().unwrap().to_str().unwrap().to_string();
        for file in std::fs::read_dir(&kind_dir).expect("kind dir") {
            let case = file.expect("file entry").path();
            let case = case.file_stem().unwrap().to_str().unwrap().to_string();
            let (status, body) = fixture(&kind, &case);
            let body = UpstreamBody::new(body);
            let Some(localized) = body.parsed().and_then(|p| {
                localize(
                    &kind,
                    crate::router::field_repair::direct_egress(&kind),
                    status,
                    p,
                )
            }) else {
                continue;
            };
            if FieldIdentity::folded(localized.segments.iter().copied()) == *identity {
                grammars.insert(grammar(
                    &kind,
                    localized.tier,
                    localized.kind,
                    localized.echoed.is_some(),
                ));
            }
        }
    }
    grammars
}

/// Every ranked row folds onto one field, and the corpus localizes that
/// field in each lane spelling (Messages on anthropic-api and Bedrock,
/// `reasoning.effort` on Responses) and each refusal grammar: the pydantic
/// list, `Supported levels`, the serde variant list, the bare `Extra inputs`
/// and the Responses value refusals. The fan-out across levels is key shape,
/// not a capture per level.
#[test]
fn the_ranked_effort_family_is_grounded_per_spelling_and_grammar() {
    let ranked: Vec<&FieldRepairRow> = grounded_table().iter().filter(|r| is_ranked(r)).collect();
    assert!(!ranked.is_empty(), "premise: the table ships ranked rows");
    let identity = FieldIdentity::of_row(ranked[0]);
    for row in &ranked {
        assert_eq!(FieldIdentity::of_row(row), identity, "{}", row.path);
    }
    let expected = BTreeSet::from([
        grammar(ANTHROPIC, SelfIdentifying, InvalidValue, false),
        grammar(ANTHROPIC, SelfIdentifying, InvalidValue, true),
        grammar(BEDROCK, SelfIdentifying, InvalidValue, false),
        grammar(BEDROCK, SelfIdentifying, InvalidValue, true),
        grammar(BEDROCK, SelfIdentifying, UnsupportedField, false),
        grammar(BEDROCK, Inferred, InvalidValue, true),
        grammar(OPENAI_RESPONSES, SelfIdentifying, InvalidValue, true),
    ]);

    assert_eq!(grammars_localizing(&identity), expected);
}

#[test]
fn near_miss_messages_resolve_to_no_row() {
    let forced: Value = serde_json::from_str(FORCED_TOOL_CHOICE_CAPTURE).unwrap();
    let bedrock: Value = serde_json::from_str(BEDROCK_CAPTURE).unwrap();
    let bodies = forced["near_miss_messages"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(name, message)| {
            let message = message.as_str().unwrap();
            [
                (
                    format!("forced/{name}/anthropic"),
                    ANTHROPIC,
                    anthropic_body(message),
                ),
                (
                    format!("forced/{name}/bedrock"),
                    BEDROCK,
                    bedrock_body(message),
                ),
            ]
        })
        .chain(
            bedrock["near_miss_messages"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, message)| {
                    let body = bedrock_body(message.as_str().unwrap());
                    (format!("bedrock/{name}"), BEDROCK, body)
                }),
        );

    let mut checked = 0;
    for (name, kind, body) in bodies {
        let parsed = UpstreamBody::new(body);
        assert!(
            parse_rejection(
                crate::router::FieldRepairTable::default(),
                kind,
                crate::router::field_repair::direct_egress(kind),
                400,
                parsed.parsed(),
                SentEffort::Unknown
            )
            .is_none(),
            "near miss {name} resolved to a row",
        );
        checked += 1;
    }

    assert!(checked > 20, "premise: both near-miss sets were read");
    let control = UpstreamBody::new(anthropic_body(DISPLAY_MESSAGE));
    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            control.parsed(),
            SentEffort::Unknown
        )
        .is_some(),
        "the same harness resolves a grounded message",
    );
}

#[test]
fn each_arm_assigns_its_tier() {
    let display = |tier| Outcome::Row(DISPLAY_PATH, tier, UnsupportedField);
    let cases = [
        (
            "grounded location prefix",
            ANTHROPIC,
            anthropic_body(DISPLAY_MESSAGE),
            Outcome::Row(DISPLAY_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "prose location prefix",
            ANTHROPIC,
            anthropic_body("thinking.enabled.display: is not available for this request"),
            Outcome::Row(DISPLAY_PATH, Inferred, InvalidValue),
        ),
        (
            "grounded quoted template",
            BEDROCK,
            bedrock_body(&format!(
                "{CONVERSE_WRAPPER}\"thinking.enabled.display\" is not supported for this \
                 model. Use \"thinking.type.adaptive\" instead."
            )),
            display(SelfIdentifying),
        ),
        (
            "prose quoted not-supported",
            ANTHROPIC,
            anthropic_body("\"thinking.enabled.display\" is not supported on this lane"),
            display(Inferred),
        ),
        (
            "thinking off-switch template",
            BEDROCK,
            bedrock_body(THINKING_SWITCH_MESSAGE),
            Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "structured param",
            OPENAI_COMPAT,
            openai_body("anything at all", Some(DISPLAY_PATH)),
            Outcome::Row(DISPLAY_PATH, SelfIdentifying, InvalidValue),
        ),
        (
            "unsupported-parameter template",
            OPENAI_COMPAT,
            openai_body(
                "Unsupported parameter: 'thinking.enabled.display' is not supported with this \
                 model.",
                None,
            ),
            display(SelfIdentifying),
        ),
    ];

    for (name, kind, body, expected) in cases {
        assert_eq!(outcome(kind, 400, &body), expected, "{name}");
        let body = UpstreamBody::new(body);
        if let Some(named) = parse_rejection(
            crate::router::FieldRepairTable::default(),
            kind,
            crate::router::field_repair::direct_egress(kind),
            400,
            body.parsed(),
            SentEffort::Unknown,
        ) {
            let rewrite =
                (named.row.path == THINKING_DISABLED_PATH).then_some("thinking.type.between_tools");
            assert_eq!(named.value, rewrite.map(RejectionValue::Shape), "{name}");
        }
    }
}

#[test]
fn each_classification_rule_assigns_its_kind() {
    let template =
        format!("Unsupported parameter: '{DISPLAY_PATH}' is not supported with this model.");
    let other_template =
        "Unsupported parameter: 'temperature' is not supported with this model.".to_string();
    let cases = [
        (
            "location prefix, Input should be (display fixture)",
            ANTHROPIC,
            anthropic_body(DISPLAY_MESSAGE),
            (DISPLAY_PATH, InvalidValue),
        ),
        (
            "location prefix, Extra inputs are not permitted",
            BEDROCK,
            bedrock_body(&format!("{DISPLAY_PATH}: Extra inputs are not permitted")),
            (DISPLAY_PATH, UnsupportedField),
        ),
        (
            "location prefix, any other reason",
            ANTHROPIC,
            anthropic_body(&format!(
                "{DISPLAY_PATH}: is not available for this request"
            )),
            (DISPLAY_PATH, InvalidValue),
        ),
        (
            "quoted is not supported, grounded continuation",
            BEDROCK,
            bedrock_body(&format!(
                "{CONVERSE_WRAPPER}\"{DISPLAY_PATH}\" is not supported for this model. Use \
                 \"thinking.type.adaptive\" instead."
            )),
            (DISPLAY_PATH, UnsupportedField),
        ),
        (
            "quoted is not supported, prose continuation",
            ANTHROPIC,
            anthropic_body(&format!("\"{DISPLAY_PATH}\" is not supported on this lane")),
            (DISPLAY_PATH, UnsupportedField),
        ),
        (
            "bare error.param",
            OPENAI_COMPAT,
            openai_body("anything at all", Some(DISPLAY_PATH)),
            (DISPLAY_PATH, InvalidValue),
        ),
        (
            "error.param with another code",
            OPENAI_COMPAT,
            openai_coded_body("anything at all", Some(DISPLAY_PATH), "invalid_value"),
            (DISPLAY_PATH, InvalidValue),
        ),
        (
            "error.param with code unsupported_parameter",
            OPENAI_COMPAT,
            openai_coded_body(
                "anything at all",
                Some(DISPLAY_PATH),
                "unsupported_parameter",
            ),
            (DISPLAY_PATH, UnsupportedField),
        ),
        (
            "exact singular template, no param",
            OPENAI_COMPAT,
            openai_body(&template, None),
            (DISPLAY_PATH, UnsupportedField),
        ),
        (
            "exact singular template naming error.param",
            OPENAI_COMPAT,
            openai_body(&template, Some(DISPLAY_PATH)),
            (DISPLAY_PATH, UnsupportedField),
        ),
        (
            "exact singular template naming another parameter",
            OPENAI_COMPAT,
            openai_body(&other_template, Some(DISPLAY_PATH)),
            (DISPLAY_PATH, InvalidValue),
        ),
        (
            "thinking off-switch template",
            BEDROCK,
            bedrock_body(THINKING_SWITCH_MESSAGE),
            (THINKING_DISABLED_PATH, UnsupportedField),
        ),
    ];

    for (name, provider_kind, body, (path, kind)) in cases {
        let reached = match outcome(provider_kind, 400, &body) {
            Outcome::Row(path, _, kind) => Some((path.to_string(), kind, true)),
            Outcome::Unresolved(path, _, kind) => Some((path, kind, false)),
            Outcome::NotLocalized => None,
        };
        let has_row = path == DISPLAY_PATH || path == THINKING_DISABLED_PATH;
        assert_eq!(reached, Some((path.to_string(), kind, has_row)), "{name}");
    }
}

#[test]
fn a_path_ending_in_an_index_names_no_row() {
    let message = |path: &str| anthropic_body(&format!("{path}: Extra inputs are not permitted"));
    let control = UpstreamBody::new(message("thinking.enabled.0.display"));
    assert_eq!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            control.parsed(),
            SentEffort::Unknown
        )
        .map(|n| n.row.path),
        Some(DISPLAY_PATH),
        "premise: an interior index still canonicalizes onto the row",
    );

    for path in [
        "thinking.enabled.display.0",
        "thinking.enabled.display[0]",
        "thinking.enabled.display[0][1]",
    ] {
        let body = UpstreamBody::new(message(path));

        assert!(
            parse_rejection(
                crate::router::FieldRepairTable::default(),
                ANTHROPIC,
                crate::router::field_repair::direct_egress(ANTHROPIC),
                400,
                body.parsed(),
                SentEffort::Unknown
            )
            .is_none(),
            "{path}",
        );
        assert_eq!(
            outcome(ANTHROPIC, 400, body.text()),
            unresolved(
                "thinking.enabled.display[]",
                SelfIdentifying,
                UnsupportedField
            ),
            "{path}: still reported as a localized path",
        );
    }
}

#[test]
fn the_plural_unsupported_parameters_wording_is_not_localized() {
    for message in [
        "Validation: Unsupported parameter(s): system",
        "Validation: Unsupported parameter(s): thinking.enabled.display",
    ] {
        let body = openai_body(message, None);

        assert_eq!(
            outcome(OPENAI_COMPAT, 400, &body),
            Outcome::NotLocalized,
            "{message}",
        );
    }
}

/// The Responses lane reads only the effort parameter: a structured
/// `error.param` naming any other field, which resolves a row on
/// openai-compat, localizes nothing there, by every reader, with or without
/// the unsupported-parameter template naming the same field.
///
/// Mutation check: drop the effort-param gate in `localize_responses` -> red.
#[test]
fn openai_responses_localizes_no_structured_param_but_the_effort_one() {
    let template =
        format!("Unsupported parameter: '{DISPLAY_PATH}' is not supported with this model.");
    for (name, body) in [
        (
            "structured param",
            openai_coded_body(
                "anything at all",
                Some(DISPLAY_PATH),
                "unsupported_parameter",
            ),
        ),
        ("template without a param", openai_body(&template, None)),
    ] {
        let body = UpstreamBody::new(body);
        let row = |kind| {
            parse_rejection(
                crate::router::FieldRepairTable::default(),
                kind,
                crate::router::field_repair::direct_egress(kind),
                400,
                body.parsed(),
                SentEffort::Unknown,
            )
            .map(|named| (named.row.path, named.tier, named.kind))
        };
        assert_eq!(
            row(OPENAI_COMPAT),
            Some((DISPLAY_PATH, SelfIdentifying, UnsupportedField)),
            "{name}: premise: the envelope resolves on openai-compat",
        );

        assert_eq!(row(OPENAI_RESPONSES), None, "{name}");
        assert_eq!(
            rejected_wire_path(
                OPENAI_RESPONSES,
                crate::router::field_repair::direct_egress(OPENAI_RESPONSES),
                400,
                body.parsed()
            ),
            None,
            "{name}"
        );
        assert_eq!(
            super::localized_field(
                OPENAI_RESPONSES,
                crate::router::field_repair::direct_egress(OPENAI_RESPONSES),
                400,
                body.parsed()
            ),
            None,
            "{name}"
        );
    }
}

/// The codex backend's refusal of a sampling parameter is a bare `detail`
/// string, not the OpenAI envelope, so it names no field.
#[test]
fn the_codex_detail_refusal_localizes_nothing() {
    let body = json!({"detail": "Unsupported parameter: temperature"}).to_string();

    assert_eq!(outcome(OPENAI_RESPONSES, 400, &body), Outcome::NotLocalized);
}

#[test]
fn the_unsupported_parameter_template_must_match_exactly() {
    for message in [
        "Unsupported parameter: 'thinking.enabled.display' is not supported with this model",
        "Unsupported parameters: 'thinking.enabled.display' is not supported with this model.",
        "Error. Unsupported parameter: 'thinking.enabled.display' is not supported with this \
         model.",
    ] {
        let body = UpstreamBody::new(openai_body(message, None));

        assert!(
            parse_rejection(
                crate::router::FieldRepairTable::default(),
                OPENAI_COMPAT,
                crate::router::field_repair::direct_egress(OPENAI_COMPAT),
                400,
                body.parsed(),
                SentEffort::Unknown
            )
            .is_none(),
            "{message}",
        );
    }
}

#[test]
fn indices_and_the_converse_field_bag_canonicalize_onto_the_row() {
    let cases = [
        (ANTHROPIC, "thinking.enabled.0.display"),
        (ANTHROPIC, "thinking.enabled[0].display"),
        (
            BEDROCK,
            "additionalModelRequestFields.thinking.enabled.display",
        ),
    ];

    for (kind, path) in cases {
        let message = format!("{path}: Input should be 'summarized', 'omitted'");
        let body = if kind == BEDROCK {
            bedrock_body(&message)
        } else {
            anthropic_body(&message)
        };
        let body = UpstreamBody::new(body);

        let named = parse_rejection(
            crate::router::FieldRepairTable::default(),
            kind,
            crate::router::field_repair::direct_egress(kind),
            400,
            body.parsed(),
            SentEffort::Unknown,
        );

        assert_eq!(
            named.map(|n| n.row.path),
            Some(DISPLAY_PATH),
            "{kind} {path}"
        );
    }
}

#[test]
fn the_converse_field_bag_is_only_removed_on_bedrock() {
    let message = format!(
        "additionalModelRequestFields.{DISPLAY_PATH}: Input should be 'summarized', 'omitted'"
    );
    let body = UpstreamBody::new(anthropic_body(&message));

    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            body.parsed(),
            SentEffort::Unknown
        )
        .is_none()
    );
}

#[test]
fn a_non_ascii_or_over_long_param_resolves_to_none() {
    let over_long = format!("thinking.enabled{}.display", ".0".repeat(30));
    assert!(over_long.len() > routectl_core::MAX_SAFE_TOKEN_LEN);
    let short_with_index = "thinking.enabled.0.display";

    for param in ["thinking.enabled.displ\u{e9}y", over_long.as_str()] {
        let body = UpstreamBody::new(openai_body("rejected", Some(param)));

        assert!(
            parse_rejection(
                crate::router::FieldRepairTable::default(),
                OPENAI_COMPAT,
                crate::router::field_repair::direct_egress(OPENAI_COMPAT),
                400,
                body.parsed(),
                SentEffort::Unknown
            )
            .is_none(),
            "{param:?}",
        );
    }
    let control = UpstreamBody::new(openai_body("rejected", Some(short_with_index)));
    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            OPENAI_COMPAT,
            crate::router::field_repair::direct_egress(OPENAI_COMPAT),
            400,
            control.parsed(),
            SentEffort::Unknown
        )
        .is_some(),
        "the same path, bounded, resolves",
    );
}

#[test]
fn the_named_row_is_a_table_entry_holding_no_body_bytes() {
    let body = UpstreamBody::new(anthropic_body(DISPLAY_MESSAGE));
    let body_bytes = body.text().as_bytes().as_ptr_range();

    let named = parse_rejection(
        crate::router::FieldRepairTable::default(),
        ANTHROPIC,
        crate::router::field_repair::direct_egress(ANTHROPIC),
        400,
        body.parsed(),
        SentEffort::Unknown,
    )
    .expect("display row");

    assert!(
        closed_table()
            .iter()
            .any(|row| std::ptr::eq(row, named.row)),
        "the named row is an entry of the closed table, not a copy",
    );
    assert!(
        !body_bytes.contains(&named.row.path.as_ptr()),
        "the row path points into the table, not into the upstream body",
    );
    drop(body);
    assert_eq!(
        named.row.path, DISPLAY_PATH,
        "the rejection outlives the body"
    );
}

#[test]
fn an_over_cap_or_absent_parse_resolves_to_none() {
    let filler = " ".repeat(MAX_ERROR_BODY_BYTES);
    let over_cap = UpstreamBody::new(format!("{}{filler}", anthropic_body(DISPLAY_MESSAGE)));
    assert!(over_cap.parsed().is_none(), "premise: over cap is unparsed");

    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            over_cap.parsed(),
            SentEffort::Unknown
        )
        .is_none()
    );
    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            None::<&ParsedErrorBody>,
            SentEffort::Unknown
        )
        .is_none()
    );
}

#[test]
fn a_kind_or_status_without_a_parser_resolves_to_none() {
    let anthropic = UpstreamBody::new(anthropic_body(DISPLAY_MESSAGE));
    let openai = UpstreamBody::new(openai_body("rejected", Some(DISPLAY_PATH)));
    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            422,
            anthropic.parsed(),
            SentEffort::Unknown
        )
        .is_some(),
        "premise: the body resolves on a parsed kind and rejection status",
    );

    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            "gemini",
            crate::router::field_repair::direct_egress("gemini"),
            400,
            anthropic.parsed(),
            SentEffort::Unknown
        )
        .is_none()
    );
    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            "gemini",
            crate::router::field_repair::direct_egress("gemini"),
            400,
            openai.parsed(),
            SentEffort::Unknown
        )
        .is_none()
    );
    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            500,
            anthropic.parsed(),
            SentEffort::Unknown
        )
        .is_none()
    );
    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            429,
            anthropic.parsed(),
            SentEffort::Unknown
        )
        .is_none()
    );
}

#[test]
fn an_anthropic_message_outside_an_invalid_request_error_resolves_to_none() {
    let body =
        json!({"type": "error", "error": {"type": "overloaded_error", "message": DISPLAY_MESSAGE}});
    let body = UpstreamBody::new(body.to_string());

    assert!(
        parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            body.parsed(),
            SentEffort::Unknown
        )
        .is_none()
    );
}

/// Mutation check: read candidates from every quoted token in the message
/// instead of the template's replacement position -> red (the echoed and the
/// mixed rows).
#[test]
fn the_accepted_value_fills_only_for_exactly_one_named_member() {
    use super::super::field_repair::{TEST_REWRITE_ACCEPTED, TEST_REWRITE_PATH};
    let [first, second] = TEST_REWRITE_ACCEPTED else {
        panic!("premise: the test rewrite row's closed set has two members");
    };
    let outside = "routectl-test-not-a-member";
    let listed = |reason: &str| format!("{TEST_REWRITE_PATH}: Input should be {reason}");
    let cases: [(&str, String, RejectionKind, Option<&str>); 16] = [
        (
            "one single-quoted member",
            listed(&format!("'{first}'")),
            InvalidValue,
            Some(first),
        ),
        (
            "one double-quoted member",
            listed(&format!("\"{second}\"")),
            InvalidValue,
            Some(second),
        ),
        (
            "one member named twice",
            listed(&format!("'{first}' or '{first}'")),
            InvalidValue,
            Some(first),
        ),
        (
            "a list naming one member among outside values",
            listed(&format!("'{outside}', '{first}', or '{outside}'")),
            InvalidValue,
            Some(first),
        ),
        (
            "one backtick-quoted member",
            listed(&format!("`{first}`")),
            InvalidValue,
            Some(first),
        ),
        (
            "a member after a comma-and separator",
            listed(&format!("'{outside}', and '{first}'")),
            InvalidValue,
            Some(first),
        ),
        (
            "two members",
            listed(&format!("'{first}', '{second}'")),
            InvalidValue,
            None,
        ),
        (
            "a value outside the set",
            listed(&format!("'{outside}'")),
            InvalidValue,
            None,
        ),
        ("an unquoted member", listed(first), InvalidValue, None),
        (
            "a member echoed after the list as the refused input",
            listed(&format!("'{outside}'. Received input: '{first}'")),
            InvalidValue,
            None,
        ),
        (
            "a list naming one member, the other echoed as the refused input",
            listed(&format!("'{second}'. Received input: '{first}'")),
            InvalidValue,
            Some(second),
        ),
        (
            "a truncated list ending in a separator",
            listed(&format!("'{first}' or ")),
            InvalidValue,
            None,
        ),
        (
            "a separator followed by an unquoted word",
            listed(&format!("'{first}', or something else")),
            InvalidValue,
            None,
        ),
        (
            "an escaped delimiter inside a member",
            listed(&format!("'{first}\\', '{second}'")),
            InvalidValue,
            None,
        ),
        (
            "a member echoed in prose with no list",
            format!("{TEST_REWRITE_PATH}: '{first}' is not a permitted value"),
            InvalidValue,
            None,
        ),
        (
            "a replacement clause naming one member after the refused one",
            format!(
                "\"{TEST_REWRITE_PATH}\" is not supported for this model. Use \"{second}\" \
                 instead of \"{first}\"."
            ),
            UnsupportedField,
            Some(second),
        ),
    ];

    for (name, message, kind, expected) in cases {
        let body = UpstreamBody::new(anthropic_body(&message));

        let named = parse_rejection(
            crate::router::FieldRepairTable::default(),
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            body.parsed(),
            SentEffort::Unknown,
        )
        .unwrap_or_else(|| panic!("{name}: resolves the rewrite row"));

        assert_eq!(named.row.path, TEST_REWRITE_PATH, "{name}");
        assert_eq!(named.kind, kind, "{name}");
        assert_eq!(named.value, expected.map(RejectionValue::Shape), "{name}");
    }
}

/// The location-prefix list reads backtick members and `, and ` like the
/// effort lists do, but on any field other than the effort one a list of
/// effort levels still names no level: the path, tier and kind are those of
/// the plain single-quoted list, and the level mask is empty.
#[test]
fn effort_tokens_in_a_widened_location_prefix_list_name_no_level_off_the_effort_field() {
    let read = |list: &str| {
        let body = UpstreamBody::new(anthropic_body(&format!(
            "{DISPLAY_PATH}: Input should be {list}"
        )));
        let localized = localize(
            ANTHROPIC,
            crate::router::field_repair::direct_egress(ANTHROPIC),
            400,
            body.parsed()?,
        )?;
        Some((
            localized.segments.join("."),
            localized.tier,
            localized.kind,
            localized.levels,
        ))
    };
    let plain = read("'low', 'high'");
    assert_eq!(
        plain,
        Some((DISPLAY_PATH.to_string(), SelfIdentifying, InvalidValue, 0)),
        "premise: the plain list localizes the display field",
    );

    for list in ["`low`, `high`", "'low', and 'high'", "`low`, and `max`"] {
        assert_eq!(read(list), plain, "{list}");
    }
}

#[test]
fn a_drop_row_never_carries_an_accepted_value() {
    let body = UpstreamBody::new(anthropic_body(DISPLAY_MESSAGE));

    let named = parse_rejection(
        crate::router::FieldRepairTable::default(),
        ANTHROPIC,
        crate::router::field_repair::direct_egress(ANTHROPIC),
        400,
        body.parsed(),
        SentEffort::Unknown,
    )
    .expect("display row");

    assert_eq!(
        named.value, None,
        "the display envelope quotes values, but its row drops rather than rewrites",
    );
}

/// Mutation check: drop the quoted arm's `Use "..."` replacement read -> red
/// (no accepted member, so the rewrite row repairs nothing).
#[test]
fn the_thinking_enabled_fixture_names_the_adaptive_rewrite() {
    let (status, body) = fixture(BEDROCK, "thinking-type-enabled-unsupported");
    let body = UpstreamBody::new(body);

    let named = parse_rejection(
        crate::router::FieldRepairTable::grounded_only(),
        BEDROCK,
        crate::router::field_repair::direct_egress(BEDROCK),
        status,
        body.parsed(),
        SentEffort::Unknown,
    )
    .expect("the captured envelope names the grounded row");

    assert_eq!(named.row.path, "thinking.type.enabled");
    assert_eq!(named.tier, SelfIdentifying);
    assert_eq!(named.kind, UnsupportedField);
    assert_eq!(
        named.value,
        Some(RejectionValue::Shape("thinking.type.adaptive"))
    );
}

/// Mutation check: remove either member from the disabled row's accepted set
/// -> red on that member's fixture (no accepted member, so nothing rewrites).
#[test]
fn each_thinking_disabled_fixture_names_its_rewrite_on_the_disabled_row() {
    let cases = [
        (ANTHROPIC, "thinking.type.adaptive"),
        (BEDROCK, "thinking.type.between_tools"),
    ];

    for (kind, accepted) in cases {
        let (status, body) = fixture(kind, "thinking-type-disabled-unsupported");
        let body = UpstreamBody::new(body);

        let named = parse_rejection(
            crate::router::FieldRepairTable::grounded_only(),
            kind,
            crate::router::field_repair::direct_egress(kind),
            status,
            body.parsed(),
            SentEffort::Unknown,
        )
        .unwrap_or_else(|| panic!("{kind}: the captured envelope names the grounded row"));

        assert_eq!(named.row.path, THINKING_DISABLED_PATH, "{kind}");
        assert_eq!(named.tier, SelfIdentifying, "{kind}");
        assert_eq!(named.kind, UnsupportedField, "{kind}");
        assert_eq!(named.value, Some(RejectionValue::Shape(accepted)), "{kind}");
    }
}

#[test]
fn each_thinking_disabled_fixture_names_its_one_replacement() {
    let cases = [
        (ANTHROPIC, "thinking.type.adaptive"),
        (BEDROCK, "thinking.type.between_tools"),
    ];

    for (kind, replacement) in cases {
        let (status, body) = fixture(kind, "thinking-type-disabled-unsupported");

        assert_eq!(
            replacements(kind, status, &body),
            Some(vec![replacement.to_string()]),
            "{kind}",
        );
    }
}

#[test]
fn the_thinking_off_switch_presupposes_the_refused_type_was_sent() {
    let (status, body) = fixture(BEDROCK, "thinking-type-disabled-unsupported");
    let body = UpstreamBody::new(body);

    let rejected = rejected_wire_path(
        BEDROCK,
        crate::router::field_repair::direct_egress(BEDROCK),
        status,
        body.parsed(),
    )
    .expect("localized");

    assert!(rejected.presupposes_presence);
    assert!(
        rejected
            .field
            .segments()
            .eq(THINKING_DISABLED_PATH.split('.'))
    );
}

#[test]
fn a_converse_wrapped_thinking_off_switch_localizes_like_the_bare_one() {
    let bare = bedrock_body(THINKING_SWITCH_MESSAGE);
    let wrapped = bedrock_body(&format!("{CONVERSE_WRAPPER}{THINKING_SWITCH_MESSAGE}"));
    let captured: Value =
        serde_json::from_str(&fixture(BEDROCK, "thinking-type-disabled-unsupported").1).unwrap();
    assert!(
        captured["message"]
            .as_str()
            .unwrap()
            .starts_with(THINKING_SWITCH_MESSAGE),
        "premise: the template constant is the committed capture's message",
    );
    assert_eq!(
        outcome(BEDROCK, 400, &bare),
        Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        "premise: the bare template localizes",
    );

    assert_eq!(
        outcome(BEDROCK, 400, &wrapped),
        outcome(BEDROCK, 400, &bare)
    );
    assert_eq!(
        replacements(BEDROCK, 400, &wrapped),
        replacements(BEDROCK, 400, &bare),
    );
}

#[test]
fn thinking_off_switch_near_misses_localize_nothing() {
    let exact = THINKING_SWITCH_MESSAGE;
    let swap = |from: &str, to: &str| {
        assert!(exact.contains(from), "premise: {from:?} is in the template");
        exact.replacen(from, to, 1)
    };
    let cases = [
        (
            "altered lead-in",
            BEDROCK,
            400,
            bedrock_body(&swap("turn thinking off", "turn thinking of")),
        ),
        (
            "lead-in not at the start",
            BEDROCK,
            400,
            bedrock_body(&format!("Error. {exact}")),
        ),
        (
            "accepted token outside the closed set",
            BEDROCK,
            400,
            bedrock_body(&swap("between_tools", "between_turns")),
        ),
        (
            "refused token outside the closed set",
            BEDROCK,
            400,
            bedrock_body(&swap("\"disabled\"}", "\"off\"}")),
        ),
        (
            "swapped closing brace and quote",
            BEDROCK,
            400,
            bedrock_body(&swap("\"disabled\"}.", "\"disabled}\".")),
        ),
        (
            "missing close",
            BEDROCK,
            400,
            bedrock_body(&swap("\"disabled\"}.", "\"disabled\"")),
        ),
        (
            "escaped quote inside a token",
            BEDROCK,
            400,
            bedrock_body(&swap("between_tools", "between_tools\\")),
        ),
        (
            "extra whitespace",
            BEDROCK,
            400,
            bedrock_body(&swap("{\"type\": \"between", "{\"type\":  \"between")),
        ),
        ("status 500", BEDROCK, 500, bedrock_body(exact)),
        (
            "openai-compat kind",
            OPENAI_COMPAT,
            400,
            openai_body(exact, None),
        ),
    ];
    assert_eq!(
        outcome(BEDROCK, 400, &bedrock_body(exact)),
        Outcome::Row(THINKING_DISABLED_PATH, SelfIdentifying, UnsupportedField),
        "premise: the same harness localizes the exact template",
    );

    for (name, kind, status, body) in cases {
        assert_eq!(
            outcome(kind, status, &body),
            Outcome::NotLocalized,
            "{name}"
        );
    }
}

#[test]
fn the_thinking_off_switch_returns_only_table_entries() {
    let body = UpstreamBody::new(bedrock_body(THINKING_SWITCH_MESSAGE));
    let body_bytes = body.text().as_bytes().as_ptr_range();
    let entry = |token: &str| {
        THINKING_TYPES
            .iter()
            .find(|known| known.token == token)
            .unwrap()
    };

    let localized = localize(
        BEDROCK,
        crate::router::field_repair::direct_egress(BEDROCK),
        400,
        body.parsed().unwrap(),
    )
    .expect("localized");

    assert!(std::ptr::eq(localized.raw, entry("disabled").path));
    let [replacement] = localized.replacements[..] else {
        panic!("one replacement");
    };
    assert!(std::ptr::eq(replacement, entry("between_tools").path));
    for returned in [localized.raw, replacement] {
        assert!(!body_bytes.contains(&returned.as_ptr()), "{returned}");
    }
}

/// The Bedrock temperature refusal exactly as the committed capture spells it.
const TEMPERATURE_MESSAGE: &str =
    "This model doesn't support the temperature field. Remove temperature and try again.";

#[test]
fn the_bedrock_temperature_template_names_the_row_flat_and_converse_wrapped() {
    let captured: Value =
        serde_json::from_str(&fixture(BEDROCK, "temperature-field-unsupported").1).unwrap();
    assert_eq!(
        captured["message"].as_str(),
        Some(TEMPERATURE_MESSAGE),
        "premise: the template constant is the committed capture's message",
    );
    let row = Outcome::Row(TEMPERATURE_PATH, SelfIdentifying, UnsupportedField);
    let cases = [
        ("flat", bedrock_body(TEMPERATURE_MESSAGE)),
        (
            "converse-wrapped",
            bedrock_body(&format!("{CONVERSE_WRAPPER}{TEMPERATURE_MESSAGE}")),
        ),
    ];

    for (name, body) in cases {
        assert_eq!(outcome(BEDROCK, 400, &body), row, "{name}");
        let parsed = UpstreamBody::new(body);
        let rejected = rejected_wire_path(
            BEDROCK,
            crate::router::field_repair::direct_egress(BEDROCK),
            400,
            parsed.parsed(),
        )
        .expect("localized");
        assert!(rejected.presupposes_presence, "{name}");
        assert!(rejected.field.segments().eq([TEMPERATURE_PATH]), "{name}");
        assert_eq!(
            replacements(BEDROCK, 400, parsed.text()),
            Some(Vec::new()),
            "{name}: a drop names no replacement",
        );
    }
}

/// The same sentence for the search result block, and for names no row repairs:
/// those stay unread, as any name but the temperature was before the block had
/// a row, whichever form the sentence takes.
#[test]
fn the_bedrock_field_sentence_is_read_for_the_names_that_have_a_row() {
    const CONVERSE: Option<routectl_core::wire_check::EgressKind> =
        Some(routectl_core::wire_check::EgressKind::BedrockConverse);
    let captured: Value =
        serde_json::from_str(&fixture(BEDROCK, "search-result-field-unsupported").1).unwrap();
    let captured = captured["message"].as_str().expect("a flat message");
    let sentence = |refused: &str, scope: &str, removed: &str| {
        format!(
            "This model doesn't support the {refused} field{scope}. Remove {removed} and try again."
        )
    };
    let users = " for user messages";
    assert_eq!(captured, sentence("searchResult", users, "searchResult"));
    let rows = [
        (captured.to_string(), Some("searchResult")),
        (
            format!("{CONVERSE_WRAPPER}{captured}"),
            Some("searchResult"),
        ),
        (
            sentence("searchResult", "", "searchResult"),
            Some("searchResult"),
        ),
        (
            sentence("temperature", users, "temperature"),
            Some("temperature"),
        ),
        (sentence("searchResult", users, "temperature"), None),
        (
            sentence("searchResult", " for system messages", "searchResult"),
            None,
        ),
        (format!("{captured} See the docs."), None),
        (sentence("topP", "", "topP"), None),
        (sentence("toolChoice", "", "toolChoice"), None),
        (sentence("system", "", "system"), None),
        (sentence("stopSequences", users, "stopSequences"), None),
    ];
    for (message, want) in rows {
        let body = UpstreamBody::new(bedrock_body(&message));
        let named = rejected_wire_path(BEDROCK, CONVERSE, 400, body.parsed())
            .map(|path| path.field.segments().collect::<Vec<_>>().join("."));
        assert_eq!(named.as_deref(), want, "{message}");
        let row = parse_rejection(
            crate::router::FieldRepairTable::grounded_only(),
            BEDROCK,
            CONVERSE,
            400,
            body.parsed(),
            SentEffort::Unknown,
        );
        assert_eq!(row.map(|named| named.row.path), want, "{message}");
    }
}

#[test]
fn bedrock_temperature_near_misses_localize_nothing() {
    let exact = TEMPERATURE_MESSAGE;
    let swap = |from: &str, to: &str| {
        assert!(exact.contains(from), "premise: {from:?} is in the template");
        exact.replace(from, to)
    };
    let cases = [
        (
            "another field name",
            BEDROCK,
            bedrock_body(&swap("temperature", "top_p")),
        ),
        (
            "missing tail sentence",
            BEDROCK,
            bedrock_body(&swap(" Remove temperature and try again.", "")),
        ),
        (
            "case change",
            BEDROCK,
            bedrock_body(&swap("This model", "this model")),
        ),
        (
            "extra prefix other than the Converse wrapper",
            BEDROCK,
            bedrock_body(&format!("Validation failed. {exact}")),
        ),
        (
            "trailing prose",
            BEDROCK,
            bedrock_body(&format!("{exact} See the docs.")),
        ),
        (
            "same message on anthropic-api",
            ANTHROPIC,
            anthropic_body(exact),
        ),
        (
            "same flat body on anthropic-api",
            ANTHROPIC,
            bedrock_body(exact),
        ),
        (
            "same message on openai-compat",
            OPENAI_COMPAT,
            openai_body(exact, None),
        ),
    ];
    assert_eq!(
        outcome(BEDROCK, 400, &bedrock_body(exact)),
        Outcome::Row(TEMPERATURE_PATH, SelfIdentifying, UnsupportedField),
        "premise: the same harness localizes the exact template",
    );

    for (name, kind, body) in cases {
        assert_eq!(outcome(kind, 400, &body), Outcome::NotLocalized, "{name}");
    }
}

#[test]
fn the_bedrock_temperature_arm_returns_no_body_bytes() {
    let body = UpstreamBody::new(bedrock_body(TEMPERATURE_MESSAGE));
    let body_bytes = body.text().as_bytes().as_ptr_range();

    let localized = localize(
        BEDROCK,
        crate::router::field_repair::direct_egress(BEDROCK),
        400,
        body.parsed().unwrap(),
    )
    .expect("localized");

    assert_eq!(localized.raw, TEMPERATURE_PATH);
    assert!(!body_bytes.contains(&localized.raw.as_ptr()));
}

/// The Bedrock output-limit refusal exactly as the committed capture spells it.
const CEILING_MESSAGE: &str = "The maximum tokens you requested exceeds the model limit of 8192. \
     Try again with a maximum tokens value that is lower than 8192.";

/// The row path and value `parse_rejection` names for `body` on `kind`, or
/// `None` when it names no row.
fn named_value(kind: &str, body: &str) -> Option<(&'static str, Option<RejectionValue>)> {
    let body = UpstreamBody::new(body);
    parse_rejection(
        crate::router::FieldRepairTable::default(),
        kind,
        crate::router::field_repair::direct_egress(kind),
        400,
        body.parsed(),
        SentEffort::Unknown,
    )
    .map(|named| (named.row.path, named.value))
}

/// Mutation check: drop the number capture from the Converse ceiling arm ->
/// red on the Converse fixture; drop the Messages ceiling arm -> red on the
/// Invoke and Messages fixtures (each resolves its row with no value).
#[test]
fn every_committed_max_tokens_fixture_carries_the_ceiling_its_template_names() {
    let cases = [
        (
            BEDROCK,
            "max-tokens-above-model-limit",
            Some(RejectionValue::Ceiling(8192)),
        ),
        (
            BEDROCK,
            "max-tokens-above-model-limit-invoke",
            Some(RejectionValue::Ceiling(64_000)),
        ),
        (
            ANTHROPIC,
            "max-tokens-above-model-limit-messages",
            Some(RejectionValue::Ceiling(128_000)),
        ),
    ];

    for (kind, case, expected) in cases {
        let (status, body) = fixture(kind, case);
        assert_eq!(status, 400, "{case}");

        assert_eq!(
            named_value(kind, &body),
            Some((MAX_TOKENS_PATH, expected)),
            "{kind}/{case}"
        );
    }
}

#[test]
fn the_bedrock_ceiling_template_names_the_row_flat_and_converse_wrapped() {
    let captured: Value =
        serde_json::from_str(&fixture(BEDROCK, "max-tokens-above-model-limit").1).unwrap();
    assert_eq!(
        captured["message"].as_str(),
        Some(CEILING_MESSAGE),
        "premise: the template constant is the committed capture's message",
    );
    let other_limit = CEILING_MESSAGE.replace("8192", "4096");
    let cases = [
        ("flat", bedrock_body(CEILING_MESSAGE), 8192),
        (
            "converse-wrapped",
            bedrock_body(&format!("{CONVERSE_WRAPPER}{CEILING_MESSAGE}")),
            8192,
        ),
        ("another limit", bedrock_body(&other_limit), 4096),
    ];

    for (name, body, limit) in cases {
        assert_eq!(
            outcome(BEDROCK, 400, &body),
            Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, InvalidValue),
            "{name}",
        );
        assert_eq!(
            named_value(BEDROCK, &body),
            Some((MAX_TOKENS_PATH, Some(RejectionValue::Ceiling(limit)))),
            "{name}",
        );
        let parsed = UpstreamBody::new(body);
        let rejected = rejected_wire_path(
            BEDROCK,
            crate::router::field_repair::direct_egress(BEDROCK),
            400,
            parsed.parsed(),
        )
        .expect("localized");
        assert!(rejected.presupposes_presence, "{name}");
        assert!(rejected.field.segments().eq([MAX_TOKENS_PATH]), "{name}");
    }
}

#[test]
fn bedrock_ceiling_near_misses_localize_nothing() {
    let exact = CEILING_MESSAGE;
    let second = |to: &str| exact.replacen("lower than 8192", &format!("lower than {to}"), 1);
    let both = |to: &str| exact.replace("8192", to);
    let cases = [
        ("mismatched limits", BEDROCK, bedrock_body(&second("8191"))),
        ("zero", BEDROCK, bedrock_body(&both("0"))),
        ("leading zero", BEDROCK, bedrock_body(&both("08192"))),
        ("plus sign", BEDROCK, bedrock_body(&both("+8192"))),
        ("minus sign", BEDROCK, bedrock_body(&both("-8192"))),
        ("overflow", BEDROCK, bedrock_body(&both("4294967296"))),
        ("non-digit", BEDROCK, bedrock_body(&both("8k"))),
        ("empty limit", BEDROCK, bedrock_body(&both(""))),
        ("grouped digits", BEDROCK, bedrock_body(&both("8,192"))),
        (
            "context-window message",
            BEDROCK,
            bedrock_body(&format!(
                "{CONVERSE_WRAPPER}Input is too long for requested model."
            )),
        ),
        (
            "wrong prose",
            BEDROCK,
            bedrock_body(&exact.replace("exceeds the model limit", "is above the model limit")),
        ),
        (
            "missing final period",
            BEDROCK,
            bedrock_body(exact.strip_suffix('.').unwrap()),
        ),
        (
            "trailing prose",
            BEDROCK,
            bedrock_body(&format!("{exact} See the docs.")),
        ),
        (
            "same message on anthropic-api",
            ANTHROPIC,
            anthropic_body(exact),
        ),
        (
            "same message on openai-compat",
            OPENAI_COMPAT,
            openai_body(exact, None),
        ),
    ];
    assert_eq!(
        outcome(BEDROCK, 400, &bedrock_body(exact)),
        Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, InvalidValue),
        "premise: the same harness localizes the exact template",
    );
    assert_eq!(
        u32::MAX.checked_add(1).map(|n| n.to_string()),
        None,
        "premise: the overflow row is one past u32",
    );

    for (name, kind, body) in cases {
        assert_eq!(outcome(kind, 400, &body), Outcome::NotLocalized, "{name}");
    }
}

/// The openai-compat structured refusal of `max_tokens` refuses the field
/// itself and names no number, so it resolves the row with no value.
#[test]
fn an_openai_compat_unsupported_max_tokens_resolves_the_row_with_no_value() {
    let body = openai_coded_body(
        "Unsupported parameter: 'max_tokens' is not supported with this model.",
        Some(MAX_TOKENS_PATH),
        "unsupported_parameter",
    );

    assert_eq!(
        outcome(OPENAI_COMPAT, 400, &body),
        Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, UnsupportedField),
    );
    assert_eq!(
        named_value(OPENAI_COMPAT, &body),
        Some((MAX_TOKENS_PATH, None))
    );
}

/// The Messages-body ceiling refusal exactly as the committed anthropic-api
/// capture spells it.
const MESSAGES_CEILING_MESSAGE: &str = "max_tokens: 1000000 > 128000, which is the maximum \
     allowed number of output tokens for claude-haiku-5-5";
/// The same template as the committed Bedrock Invoke capture spells it.
const INVOKE_CEILING_MESSAGE: &str = "max_tokens: 1000000 > 64000, which is the maximum \
     allowed number of output tokens for anthropic.claude-haiku-4-5-20251001-v1:0";

#[test]
fn the_messages_ceiling_template_names_the_row_on_anthropic_api_and_invoke() {
    let captured = |kind: &str, case: &str, pointer: &str| {
        let body: Value = serde_json::from_str(&fixture(kind, case).1).unwrap();
        body.pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    assert_eq!(
        captured(
            ANTHROPIC,
            "max-tokens-above-model-limit-messages",
            "/error/message"
        )
        .as_deref(),
        Some(MESSAGES_CEILING_MESSAGE),
        "premise: the Messages constant is the committed capture's message",
    );
    assert_eq!(
        captured(BEDROCK, "max-tokens-above-model-limit-invoke", "/message").as_deref(),
        Some(INVOKE_CEILING_MESSAGE),
        "premise: the Invoke constant is the committed capture's message",
    );
    let other_pair = MESSAGES_CEILING_MESSAGE
        .replace("1000000", "9000")
        .replace("128000", "8192");
    let cases = [
        (
            "messages",
            ANTHROPIC,
            anthropic_body(MESSAGES_CEILING_MESSAGE),
            128_000,
        ),
        (
            "messages, another pair",
            ANTHROPIC,
            anthropic_body(&other_pair),
            8192,
        ),
        (
            "invoke",
            BEDROCK,
            bedrock_body(INVOKE_CEILING_MESSAGE),
            64_000,
        ),
        (
            "invoke, another pair",
            BEDROCK,
            bedrock_body(&other_pair),
            8192,
        ),
        (
            "one below the value sent",
            ANTHROPIC,
            anthropic_body(&MESSAGES_CEILING_MESSAGE.replace("1000000", "128001")),
            128_000,
        ),
    ];

    for (name, kind, body, limit) in cases {
        assert_eq!(
            outcome(kind, 400, &body),
            Outcome::Row(MAX_TOKENS_PATH, SelfIdentifying, InvalidValue),
            "{name}",
        );
        assert_eq!(
            named_value(kind, &body),
            Some((MAX_TOKENS_PATH, Some(RejectionValue::Ceiling(limit)))),
            "{name}",
        );
        let parsed = UpstreamBody::new(body);
        let rejected = rejected_wire_path(
            kind,
            crate::router::field_repair::direct_egress(kind),
            400,
            parsed.parsed(),
        )
        .expect("localized");
        assert!(rejected.presupposes_presence, "{name}");
        assert!(rejected.field.segments().eq([MAX_TOKENS_PATH]), "{name}");
    }
}

/// A near-miss of the Messages ceiling template names no ceiling. Its
/// `max_tokens: ` lead-in still reads as the location prefix, an inferred
/// value refusal carrying no value, on which the ceiling row makes no edit.
#[test]
fn messages_ceiling_near_misses_name_no_ceiling() {
    let exact = MESSAGES_CEILING_MESSAGE;
    let sent = |to: &str| exact.replacen("1000000", to, 1);
    let limit = |to: &str| exact.replacen("128000", to, 1);
    let cases = [
        ("limit equal to the value sent", limit("1000000")),
        ("limit above the value sent", limit("2000000")),
        ("zero limit", limit("0")),
        ("leading zero in the limit", limit("0128000")),
        ("leading zero in the value sent", sent("01000000")),
        ("plus sign on the limit", limit("+128000")),
        ("minus sign on the value sent", sent("-1000000")),
        ("limit overflow", limit("4294967296")),
        ("value sent overflow", sent("4294967296")),
        ("non-digit limit", limit("128k")),
        ("empty limit", limit("")),
        ("empty value sent", sent("")),
        ("grouped digits", limit("128,000")),
        ("other comparison", exact.replace(" > ", " >= ")),
        (
            "wrong prose",
            exact.replace("maximum allowed number", "maximum number"),
        ),
        (
            "empty model",
            exact.strip_suffix("claude-haiku-5-5").unwrap().to_string(),
        ),
        ("trailing prose", format!("{exact}. See the docs.")),
    ];
    for kind in [ANTHROPIC, BEDROCK] {
        let wrap = |message: &str| {
            if kind == ANTHROPIC {
                anthropic_body(message)
            } else {
                bedrock_body(message)
            }
        };
        assert_eq!(
            named_value(kind, &wrap(exact)),
            Some((MAX_TOKENS_PATH, Some(RejectionValue::Ceiling(128_000)))),
            "premise: {kind} reads the ceiling from the exact template",
        );

        for (name, message) in &cases {
            let body = wrap(message);
            assert_eq!(
                outcome(kind, 400, &body),
                Outcome::Row(MAX_TOKENS_PATH, Inferred, InvalidValue),
                "{kind}: {name}",
            );
            assert_eq!(
                named_value(kind, &body),
                Some((MAX_TOKENS_PATH, None)),
                "{kind}: {name}",
            );
        }
    }
    assert_eq!(
        outcome(OPENAI_COMPAT, 400, &openai_body(exact, None)),
        Outcome::NotLocalized,
        "same message on openai-compat",
    );
}

/// The refusal of an output limit below the minimum, as public reports quote it.
const MINIMUM_MESSAGE: &str = "Invalid 'max_output_tokens': integer below minimum value. \
     Expected a value >= 16, but got 1 instead.";

/// What the parser reads from `message` on `kind` sending with `egress`: the
/// row it names, the accepted limit and the limit it says was sent.
fn limit_read(
    kind: &str,
    egress: EgressKind,
    message: &str,
) -> Option<(&'static str, Option<RejectionValue>, Option<EchoedLimit>)> {
    let body = UpstreamBody::new(if kind == BEDROCK {
        bedrock_body(message)
    } else {
        openai_body(message, None)
    });
    parse_rejection(
        crate::router::FieldRepairTable::default(),
        kind,
        Some(egress),
        400,
        body.parsed(),
        SentEffort::Unknown,
    )
    .map(|named| (named.row.path, named.value, named.echoed_limit))
}

/// The lanes the minimum form is read on, each with its provider kind.
const MINIMUM_LANES: [(&str, EgressKind); 3] = [
    (OPENAI_COMPAT, EgressKind::OpenaiCompat),
    (OPENAI_RESPONSES, EgressKind::OpenaiResponses),
    (BEDROCK, EgressKind::BedrockConverse),
];

/// Each number of the form is read as a plain decimal or not at all: a form
/// whose numbers are not usable still names the limit, but no minimum, and
/// reads as describing no body of ours.
#[test]
fn the_minimum_form_names_a_limit_only_from_two_plain_numbers_in_order() {
    use EchoedLimit::{Sent, Unusable};
    let raise = |limit| Some(RejectionValue::Minimum(limit));
    let rows = [
        ("as reported", "16", "1", raise(16), Sent(1)),
        ("zero sent", "1", "0", raise(1), Sent(0)),
        ("one apart", "16", "15", raise(16), Sent(15)),
        ("equal", "16", "16", None, Unusable),
        ("minimum below", "16", "32", None, Unusable),
        ("negative sent", "1", "-15335", None, Unusable),
        ("leading zero", "16", "01", None, Unusable),
        ("double zero", "16", "00", None, Unusable),
        ("padded minimum", "016", "1", None, Unusable),
        ("fraction", "16.0", "1", None, Unusable),
        ("signed minimum", "+16", "1", None, Unusable),
        ("past u32", "4294967296", "1", None, Unusable),
        ("no number", "", "1", None, Unusable),
        ("non-ascii digit", "16", "\u{0661}", None, Unusable),
    ];
    for (kind, egress) in MINIMUM_LANES {
        for (name, minimum, sent, value, echoed) in rows {
            let message = MINIMUM_MESSAGE
                .replace(">= 16", &format!(">= {minimum}"))
                .replace("got 1", &format!("got {sent}"));
            assert_eq!(
                limit_read(kind, egress, &message),
                Some((MAX_TOKENS_PATH, value, Some(echoed))),
                "{egress:?} {name}",
            );
        }
    }
}

/// Only the whole message, naming one of the limit's three names, is the form;
/// Converse's own prefix is the one thing allowed before it.
#[test]
fn minimum_form_near_misses_name_nothing() {
    let exact = MINIMUM_MESSAGE;
    let misses = [
        (
            "another field",
            exact.replace("max_output_tokens", "top_logprobs"),
        ),
        (
            "a nested name",
            exact.replace("max_output_tokens", "a.max_tokens"),
        ),
        ("text before", format!("Error: {exact}")),
        ("text after", format!("{exact} (tid: 1)")),
        ("no number sent", exact.replace(", but got 1 instead", "")),
        ("another case", exact.replace("Invalid", "invalid")),
        (
            "above a maximum",
            exact.replace("below minimum", "above maximum"),
        ),
    ];
    for (kind, egress) in MINIMUM_LANES {
        assert!(limit_read(kind, egress, exact).is_some(), "premise");
        for (name, message) in &misses {
            assert_eq!(limit_read(kind, egress, message), None, "{egress:?} {name}");
        }
    }
    let wrapped = format!("{CONVERSE_WRAPPER}{exact}");
    let read = |message: &str| limit_read(BEDROCK, EgressKind::BedrockConverse, message);
    assert_eq!(read(&wrapped), read(exact), "Converse's own prefix");
    assert_eq!(read(&format!("{CONVERSE_WRAPPER}{wrapped}")), None);
}

/// Numbers are the same whatever their JSON spelling. An integer and a float
/// compare only while a float tells neighboring integers apart; decimals that
/// read as one float are one number.
#[test]
fn numbers_compare_by_value_whatever_their_spelling() {
    let rows = [
        ("5", "5", true),
        ("5", "5.0", true),
        ("5.0", "5", true),
        ("-5", "-5.0", true),
        ("0.0", "0", true),
        ("5.5", "5.5", true),
        ("5.5", "5.50", true),
        ("-5", "-5", true),
        ("5", "5.5", false),
        ("5", "-5", false),
        ("9007199254740993", "9007199254740993", true),
        ("9007199254740993", "9007199254740992", false),
        ("9007199254740993", "9007199254740992.0", false),
        ("18446744073709551615", "18446744073709551614", false),
        ("18446744073709551616", "18446744073709551616", true),
        ("1e20", "1e20", true),
        ("1e20", "100000000000000000000", true),
        ("1e20", "2e20", false),
        ("18446744073709551617", "18446744073709551618", true),
    ];
    for (a, b, same) in rows {
        let number = |text: &str| serde_json::from_str(text).expect("a number");
        assert_eq!(super::same_number(&number(a), &number(b)), same, "{a} {b}");
    }
}

/// A temperature range refusal is located on the direct Chat lane alone. On
/// Bedrock Mantle it names no path, so it cannot prove an earlier repair there.
#[test]
fn a_temperature_range_refusal_is_located_on_the_direct_chat_lane_alone() {
    for message in [
        "Invalid temperature value, the valid range of temperature is [0, 2] (request_id: a-1)",
        "Expected temperature to be at most 2, received 5",
    ] {
        let body = UpstreamBody::new(openai_body(message, None));
        for (egress, is_located) in [
            (EgressKind::OpenaiCompat, true),
            (EgressKind::OpenaiCompatMantle, false),
        ] {
            let field = super::localized_field(OPENAI_COMPAT, Some(egress), 400, body.parsed());

            assert_eq!(field.is_some(), is_located, "{egress:?} {message}");
        }
    }
}

/// Every bound the parser admits is sent as the float its own decimal parses
/// to, so the body carries that decimal and no rounding.
#[test]
fn every_temperature_bound_serializes_as_a_short_decimal() {
    for thousandths in 0..=2000_u16 {
        let text = format!("{}.{:03}", thousandths / 1000, thousandths % 1000);
        let bound = super::TemperatureBound::parse(&text).expect("a bound");
        let parsed: f64 = text.parse().expect("a number");

        assert_eq!(bound.value().to_bits(), parsed.to_bits(), "{text}");
        assert!(json!(bound.value()).to_string().len() <= 5, "{text}");
    }
    assert_eq!(super::TemperatureBound::parse("2.001"), None);
}

include!("rejection_parser_effort_tests.rs");
include!("rejection_parser_ranked_tests.rs");

/// The committed Converse refusal of `adaptive` lists both thinking types the
/// model takes; the adaptive row's closed accepted set holds only `enabled`,
/// so that is the one value the rewrite may write.
///
/// Mutation check: remove `thinking.type.enabled` from the adaptive row's
/// accepted set -> red (no member fills); drop the thinking-type serde arm
/// from `localize_bedrock` -> red (the envelope localizes nothing).
#[test]
fn the_converse_adaptive_refusal_names_enabled_on_the_adaptive_row() {
    let (status, body) = fixture(BEDROCK, "thinking-type-adaptive-unknown-variant-converse");

    assert_eq!(
        replacements(BEDROCK, status, &body),
        Some(vec![
            "thinking.type.disabled".to_string(),
            "thinking.type.enabled".to_string(),
        ]),
        "both members the envelope lists, in its order",
    );
    let parsed = UpstreamBody::new(body);
    let named = parse_rejection(
        crate::router::FieldRepairTable::grounded_only(),
        BEDROCK,
        Some(EgressKind::BedrockConverse),
        status,
        parsed.parsed(),
        SentEffort::Unknown,
    )
    .expect("the captured envelope names the adaptive row");
    assert_eq!(named.row.path, THINKING_ADAPTIVE_PATH);
    assert_eq!(named.tier, SelfIdentifying);
    assert_eq!(named.kind, UnsupportedField);
    assert_eq!(
        named.value,
        Some(RejectionValue::Shape("thinking.type.enabled")),
    );
}

/// The thinking-type serde arm reads only its own template and only the
/// closed thinking-type vocabulary: a list with a member outside it, a refused
/// token outside it, or another field's serde refusal localizes nothing on
/// the thinking type.
#[test]
fn the_thinking_type_serde_arm_reads_only_known_thinking_types() {
    let lead = "Failed to deserialize the JSON body into the target type: Invalid 'thinking': \
                Invalid 'type': unknown variant ";
    let rows = [
        (
            "control: the captured shape",
            format!("{lead}`adaptive`, expected `disabled` or `enabled` at line 1 column 9"),
            Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField),
        ),
        (
            "a listed member outside the vocabulary",
            format!("{lead}`adaptive`, expected `disabled` or `turbo` at line 1 column 9"),
            Outcome::NotLocalized,
        ),
        (
            "a refused token outside the vocabulary",
            format!("{lead}`turbo`, expected `disabled` or `enabled` at line 1 column 9"),
            Outcome::NotLocalized,
        ),
        (
            "another field's serde refusal",
            "Failed to deserialize the JSON body into the target type: Invalid 'tool_choice': \
             Invalid 'type': unknown variant `adaptive`, expected `disabled` or `enabled`"
                .to_string(),
            Outcome::NotLocalized,
        ),
    ];
    for (name, message, expected) in rows {
        let body = bedrock_body(&format!("{CONVERSE_WRAPPER}{message}"));
        assert_eq!(outcome(BEDROCK, 400, &body), expected, "{name}");
    }
}

/// The bare adaptive refusal exactly as every committed capture spells it.
const BARE_ADAPTIVE_MESSAGE: &str = "adaptive thinking is not supported on this model";

/// Each committed capture of the bare adaptive refusal names the adaptive row
/// with `enabled`, the row's one accepted member, on the lane its directory
/// names.
///
/// Mutation check: delete the bare-adaptive arm from `localize_message` ->
/// red on every row.
#[test]
fn each_bare_adaptive_refusal_names_enabled_on_the_adaptive_row() {
    let cases = [
        (ANTHROPIC, "thinking-adaptive-unsupported-opus-4-5"),
        (ANTHROPIC, "thinking-type-adaptive-unsupported-mantle"),
        (
            ANTHROPIC,
            "thinking-type-adaptive-unsupported-haiku-4-5-mantle",
        ),
        (BEDROCK, "thinking-adaptive-unsupported-invoke-haiku-4-5"),
        (BEDROCK, "thinking-adaptive-unsupported-converse-haiku-4-5"),
    ];

    for (kind, case) in cases {
        let (status, body) = fixture(kind, case);
        let parsed = UpstreamBody::new(body);
        let rejected = rejected_wire_path(
            kind,
            crate::router::field_repair::direct_egress(kind),
            status,
            parsed.parsed(),
        )
        .unwrap_or_else(|| panic!("{case}: localized"));
        let named = parse_rejection(
            crate::router::FieldRepairTable::grounded_only(),
            kind,
            crate::router::field_repair::direct_egress(kind),
            status,
            parsed.parsed(),
            SentEffort::Unknown,
        )
        .unwrap_or_else(|| panic!("{case}: the captured envelope names the adaptive row"));

        assert!(rejected.presupposes_presence, "{case}");
        assert_eq!(named.row.path, THINKING_ADAPTIVE_PATH, "{case}");
        assert_eq!(named.tier, SelfIdentifying, "{case}");
        assert_eq!(named.kind, UnsupportedField, "{case}");
        assert_eq!(
            named.value,
            Some(RejectionValue::Shape("thinking.type.enabled")),
            "{case}",
        );
    }
}

/// Only the exact text localizes: a reworded, re-punctuated, recased or
/// extended message names nothing.
///
/// Mutation check: relax the arm to a prefix match -> red on the "extra
/// suffix" rows.
#[test]
fn bare_adaptive_near_misses_localize_nothing() {
    let exact = BARE_ADAPTIVE_MESSAGE;
    let (_, captured) = fixture(ANTHROPIC, "thinking-adaptive-unsupported-opus-4-5");
    let captured: Value = serde_json::from_str(&captured).unwrap();
    assert_eq!(
        captured["error"]["message"].as_str(),
        Some(exact),
        "premise: the constant is the committed capture's message",
    );
    let row = Outcome::Row(THINKING_ADAPTIVE_PATH, SelfIdentifying, UnsupportedField);
    assert_eq!(
        outcome(ANTHROPIC, 400, &anthropic_body(exact)),
        row,
        "premise: the same harness localizes the exact text",
    );
    assert_eq!(
        outcome(BEDROCK, 400, &bedrock_body(exact)),
        row,
        "premise: the same harness localizes the exact Bedrock text",
    );
    let for_this_model = "adaptive thinking is not supported for this model";
    let rows = [
        ("for this model", anthropic_body(for_this_model)),
        ("trailing period", anthropic_body(&format!("{exact}."))),
        (
            "capitalized",
            anthropic_body("Adaptive thinking is not supported on this model"),
        ),
        (
            "extra suffix",
            anthropic_body(&format!("{exact}. Use enabled thinking instead.")),
        ),
        (
            "extra suffix, bedrock",
            bedrock_body(&format!("{CONVERSE_WRAPPER}{exact} for now")),
        ),
        ("for this model, bedrock", bedrock_body(for_this_model)),
    ];

    let localized: Vec<(&str, Outcome)> = rows
        .into_iter()
        .filter_map(|(name, body)| {
            let kind = if name.ends_with("bedrock") {
                BEDROCK
            } else {
                ANTHROPIC
            };
            let read = outcome(kind, 400, &body);
            (read != Outcome::NotLocalized).then_some((name, read))
        })
        .collect();

    assert!(localized.is_empty(), "{localized:#?}");
}

const PARALLEL_PATH: &str = "parallel_tool_calls";
const FLAT_REFUSAL: &str = "feature 'parallel_tool_calls=false' is not currently supported";
const UNPROCESSABLE_REFUSAL: &str = "unprocessable entity: parallel_tool_calls is not supported";

/// What a direct openai-compat lane reads from `body` at `status`.
fn direct_chat(status: u16, body: &Value) -> Outcome {
    outcome(OPENAI_COMPAT, status, &body.to_string())
}

#[test]
fn a_named_refusal_of_parallel_tool_calls_reads_as_the_refused_field() {
    let row = Outcome::Row(PARALLEL_PATH, SelfIdentifying, UnsupportedField);
    let coded = json!({"error": {"message": "This host has no such option.",
        "param": PARALLEL_PATH, "code": "unsupported_parameter"}});
    for status in [400, 422] {
        assert_eq!(
            direct_chat(status, &coded),
            row,
            "the code and param, {status}"
        );
        for text in [FLAT_REFUSAL, UNPROCESSABLE_REFUSAL] {
            for body in [
                json!({ "message": text }),
                json!({"error": {"message": text}}),
                json!({"error": {"message": text, "param": PARALLEL_PATH}}),
            ] {
                assert_eq!(direct_chat(status, &body), row, "{status} {body}");
            }
        }
    }
}

#[test]
fn a_near_miss_of_the_parallel_tool_calls_texts_never_names_the_field() {
    let mut texts = vec![
        "parallel_tool_calls is not supported".to_string(),
        "feature 'parallel_tool_calls=true' is not currently supported".to_string(),
        "feature 'top_p=false' is not currently supported".to_string(),
        "unprocessable entity: top_p is not supported".to_string(),
        "tools is required when parallel_tool_calls is set".to_string(),
    ];
    for exact in [FLAT_REFUSAL, UNPROCESSABLE_REFUSAL] {
        texts.push(format!("{exact}."));
        texts.push(format!("Error: {exact}"));
        texts.push(exact.to_uppercase());
    }
    let row = Outcome::Row(PARALLEL_PATH, SelfIdentifying, UnsupportedField);
    for text in &texts {
        for body in [
            json!({ "message": text }),
            json!({"error": {"message": text}}),
        ] {
            assert_ne!(direct_chat(400, &body), row, "{body}");
        }
    }
    let exact = json!({ "message": FLAT_REFUSAL });
    for status in [401, 403, 404, 429, 500] {
        assert_eq!(
            direct_chat(status, &exact),
            Outcome::NotLocalized,
            "{status}"
        );
    }
    let other_param = json!({"error": {"message": FLAT_REFUSAL, "param": "tools"}});
    assert_eq!(
        direct_chat(400, &other_param),
        unresolved("tools", SelfIdentifying, InvalidValue),
    );
}

/// An error that only points at the setting stays located, for the wire
/// finding and the undo of an operator's value, but names no row to repair.
/// The row beside it still answers the same three errors.
#[test]
fn an_error_that_only_points_at_parallel_tool_calls_names_no_row() {
    for (name, message, code) in [
        ("bare param", "Invalid request.", None),
        ("another code", "Invalid request.", Some("invalid_value")),
        (
            "about the value",
            "parallel_tool_calls must be a boolean",
            None,
        ),
    ] {
        for status in [400, 422] {
            let pointing_at = |param: &str| {
                json!({"error": {"message": message, "type": "invalid_request_error",
                    "param": param, "code": code}})
            };
            assert_eq!(
                direct_chat(status, &pointing_at(PARALLEL_PATH)),
                unresolved(PARALLEL_PATH, SelfIdentifying, InvalidValue),
                "{name}, {status}",
            );
            assert_eq!(
                direct_chat(status, &pointing_at("top_p")),
                Outcome::Row("top_p", SelfIdentifying, InvalidValue),
                "{name}, {status}: another row keeps its repair",
            );
        }
    }
}

#[test]
fn the_exact_parallel_tool_calls_texts_are_read_on_the_direct_chat_egress_alone() {
    for text in [FLAT_REFUSAL, UNPROCESSABLE_REFUSAL] {
        for body in [
            json!({ "message": text }),
            json!({"error": {"message": text}}),
        ] {
            let body = UpstreamBody::new(body.to_string());
            for (kind, egress) in [
                (OPENAI_COMPAT, Some(EgressKind::OpenaiCompatMantle)),
                (OPENAI_COMPAT, None),
                (OPENAI_RESPONSES, Some(EgressKind::OpenaiResponses)),
                (OPENAI_RESPONSES, Some(EgressKind::OpenaiResponsesMantle)),
            ] {
                let read = rejected_wire_path(kind, egress, 400, body.parsed());
                assert_eq!(read, None, "{kind} {egress:?}: {text}");
            }
            for kind in [ANTHROPIC, BEDROCK] {
                let read = outcome(kind, 400, body.text());
                assert!(!matches!(read, Outcome::Row(PARALLEL_PATH, ..)), "{kind}");
            }
        }
    }
}

/// OpenAI's older wording refuses whatever parameter ends the message, with a
/// null `error.param` or one naming the same parameter. The wording comes from
/// public reports, not from a capture.
///
/// Mutation check: drop the prefix from `unsupported_parameter` -> red.
#[test]
fn the_older_openai_wording_refuses_the_parameter_it_ends_with() {
    let refused = |name: &str, param: Value| {
        json!({"error": {
            "message": format!("Unrecognized request argument supplied: {name}"),
            "type": "invalid_request_error", "param": param, "code": null}})
        .to_string()
    };
    let dropped = Outcome::Row("top_p", SelfIdentifying, UnsupportedField);
    for (name, body, expected) in [
        ("null param", refused("top_p", Value::Null), dropped.clone()),
        ("same param", refused("top_p", json!("top_p")), dropped),
        (
            "another param",
            refused("top_p", json!("temperature")),
            Outcome::Row("temperature", SelfIdentifying, InvalidValue),
        ),
        (
            "more after the name",
            refused("top_p and more", Value::Null),
            Outcome::NotLocalized,
        ),
    ] {
        assert_eq!(outcome(OPENAI_COMPAT, 400, &body), expected, "{name}");
    }
}
