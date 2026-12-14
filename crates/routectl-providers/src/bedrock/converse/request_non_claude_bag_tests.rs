//! The Converse bag for a model whose id proves it is not Claude: every
//! member a client contributed is withheld, each declared removed at its own
//! pointer, and the request counts once as `anthropic_format_unrepresentable`.
//! Only what the operator set ships. A Claude id and an inference-profile ARN
//! keep every member.
//!
//! Every assertion reads the body `normalize_request` ships.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Value, json};

use routectl_core::cache_control::CacheControl;
use routectl_core::identity::anthropic::STRUCTURED_OUTPUTS_BETA;
use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
use routectl_core::{BetaAssemblyReport, ChatRequest, ReasoningConfig, RequestProvenance};

use super::super::normalize_request;
use crate::anthropic_api::request::thinking_carrier_tests::ingress_request;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

const LANE: &str = "bedrock-converse";
const CLASS: &str = "anthropic_format_unrepresentable";
const FORMAT_KEYS_LOST: &str = "response_format_keys_unrepresentable";

/// Upstream ids whose live Converse turns refused Anthropic bag keys: Nova,
/// GPT and Llama, region-prefixed and bare.
const NON_CLAUDE_IDS: [&str; 4] = [
    "us.amazon.nova-2-lite-v1:0",
    "us.openai.gpt-6-sol",
    "us.meta.llama4-maverick-17b-instruct-v1:0",
    "meta.llama3-1-70b-instruct-v1:0",
];

const NOVA_ID: &str = "us.amazon.nova-2-lite-v1:0";
const CLAUDE_ID: &str = "us.anthropic.claude-sonnet-4-6";
const PROFILE_ARN: &str =
    "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abcd1234";

const CLIENT_BETA: &str = "client-only-flag-2026-01-01";
const OPERATOR_BETA: &str = "operator-pin-flag-2026-01-01";
const UNKNOWN_MEMBER: &str = "zz_future_member";
const UNKNOWN_VALUE: &str = "unknown-member-value-marker";
const NON_TOKEN_MEMBER: &str = "not a token";
const CALLER_TEMPERATURE: f64 = 0.3;
const CLIENT_MAX_TOKENS: u32 = 2048;
const CACHE_WARN: &str = "top-level cache_control on Converse path does not produce caching";
const PROJECTION_DEBUG: &str = "dropped Anthropic-format members";

fn cfg_for(model_id: &str) -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test-converse".into(),
        region: "us-west-2".into(),
        model_id: model_id.into(),
        api_shape: BedrockApiShape::Converse,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

/// The three client dialects whose requests reach the Converse bag.
#[derive(Clone, Copy, Debug)]
enum Client {
    Anthropic,
    ChatReasoningEffort,
    ResponsesReasoningEffort,
}

const CLIENTS: [Client; 3] = [
    Client::Anthropic,
    Client::ChatReasoningEffort,
    Client::ResponsesReasoningEffort,
];

/// A plain request from `client`, carrying no bag member yet. A Chat or
/// Responses client's reasoning is added by [`with_member`] for the
/// `thinking` row only.
fn base_request(client: Client) -> ChatRequest {
    match client {
        Client::Anthropic => ingress_request(None, None, CLIENT_MAX_TOKENS),
        Client::ChatReasoningEffort | Client::ResponsesReasoningEffort => {
            let mut req = ChatRequest {
                model: "client-model".into(),
                messages: vec![routectl_core::test_utils::user_msg("hi")].into(),
                max_tokens: Some(CLIENT_MAX_TOKENS),
                ..Default::default()
            };
            req.routectl_internal.provenance = match client {
                Client::ChatReasoningEffort => RequestProvenance::OpenaiIngress,
                _ => RequestProvenance::ResponsesIngress,
            };
            req
        }
    }
}

/// One bag member, contributed by the client the way its dialect sends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Member {
    Thinking,
    OutputConfig,
    AnthropicBeta,
    CacheControl,
    ContextManagement,
    Unknown,
}

const MEMBERS: [Member; 6] = [
    Member::Thinking,
    Member::OutputConfig,
    Member::AnthropicBeta,
    Member::CacheControl,
    Member::ContextManagement,
    Member::Unknown,
];

impl Member {
    const fn key(self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::OutputConfig => "output_config",
            Self::AnthropicBeta => "anthropic_beta",
            Self::CacheControl => "cache_control",
            Self::ContextManagement => "context_management",
            Self::Unknown => UNKNOWN_MEMBER,
        }
    }

    /// Whether `client` can put this member in the bag at all. A member a
    /// client forwards only through its extras reaches the bag from an
    /// Anthropic client alone; another dialect's extras are withheld before
    /// the bag as foreign, under their own class.
    const fn reaches_the_bag_from(self, client: Client) -> bool {
        match self {
            Self::ContextManagement | Self::Unknown => matches!(client, Client::Anthropic),
            _ => true,
        }
    }
}

fn add_client_extra(req: &mut ChatRequest, key: &str, value: Value) {
    let extras = req.provider_extras.get_or_insert_with(|| json!({}));
    if let Some(obj) = extras.as_object_mut() {
        obj.insert(key.to_string(), value);
    }
}

fn with_member(mut req: ChatRequest, client: Client, member: Member) -> ChatRequest {
    match (member, client) {
        (Member::Thinking, Client::Anthropic) => {
            req = ingress_request(
                Some(json!({"type": "enabled", "budget_tokens": 1500})),
                None,
                CLIENT_MAX_TOKENS,
            );
        }
        (Member::Thinking, _) => {
            req.reasoning = Some(ReasoningConfig {
                effort: Some("high".into()),
                ..Default::default()
            });
        }
        (Member::OutputConfig, Client::Anthropic) => {
            add_client_extra(
                &mut req,
                "output_config",
                json!({"format": {"type": "json_object"}}),
            );
        }
        (Member::OutputConfig, _) => {
            req.response_format = Some(json!({"type": "json_object"}));
        }
        (Member::AnthropicBeta, _) => req.anthropic_beta = vec![CLIENT_BETA.into()],
        (Member::CacheControl, _) => req.cache_control = Some(CacheControl::ephemeral_5m()),
        (Member::ContextManagement, _) => add_client_extra(
            &mut req,
            "context_management",
            json!({"edits": [{"type": "clear_tool_uses_20250919"}]}),
        ),
        (Member::Unknown, _) => add_client_extra(&mut req, UNKNOWN_MEMBER, json!(UNKNOWN_VALUE)),
    }
    req
}

/// Every (member, client) cell whose member reaches the bag, named.
fn cells() -> Vec<(String, Member, ChatRequest)> {
    let mut out = Vec::new();
    for member in MEMBERS {
        for client in CLIENTS {
            if member.reaches_the_bag_from(client) {
                let req = with_member(base_request(client), client, member);
                out.push((format!("{member:?} / {client:?}"), member, req));
            }
        }
    }
    out
}

/// An Anthropic client's request carrying every member at once.
fn every_member_request() -> ChatRequest {
    MEMBERS.into_iter().fold(
        with_member(
            base_request(Client::Anthropic),
            Client::Anthropic,
            Member::Thinking,
        ),
        |req, member| match member {
            Member::Thinking => req,
            _ => with_member(req, Client::Anthropic, member),
        },
    )
}

fn tapped(mut req: ChatRequest) -> (ChatRequest, WireTap) {
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

fn shipped_body(model_id: &str, req: &ChatRequest) -> Value {
    normalize_request(&cfg_for(model_id), req).expect("translate")
}

fn shipped_bag(model_id: &str, req: &ChatRequest) -> Value {
    shipped_body(model_id, req)["additionalModelRequestFields"].clone()
}

fn bag_keys(bag: &Value) -> BTreeSet<String> {
    bag.as_object()
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default()
}

fn drop_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == LANE && e.drop_class == class)
        .map_or(0, |e| e.drop_count)
}

/// The tap's dialect-field-strip declarations, as `(path, kind)`.
fn strip_declarations(tap: &WireTap) -> BTreeSet<(String, &'static str)> {
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == EditSite::DialectFieldStrip)
        .map(|edit| (edit.path().to_string(), edit.kind().label()))
        .collect()
}

fn removals(keys: &BTreeSet<String>) -> BTreeSet<(String, &'static str)> {
    keys.iter()
        .map(|key| (format!("/{key}"), EditKind::Remove.label()))
        .collect()
}

/// The members `req` contributes to a Claude bag: its keys, less an
/// `anthropic_beta` that holds only betas the final bag implied, which the
/// egress adds after the projection and so never withholds.
fn contributed_keys(req: &ChatRequest) -> BTreeSet<String> {
    let mut keys = bag_keys(&shipped_bag(CLAUDE_ID, req));
    if req.anthropic_beta.is_empty() {
        keys.remove("anthropic_beta");
    }
    keys
}

/// Each cell's member ships to Claude, and on every non-Claude id it is
/// absent, every member the Claude bag carried is declared removed at its own
/// pointer, and the request counts once. Members that ride beside the one
/// under test (an effort beside thinking) are judged the same way, so the
/// row reads the Claude bag rather than a hand-kept list.
#[test]
fn a_non_claude_converse_bag_withholds_every_anthropic_member_and_counts_once() {
    for (row, member, req) in cells() {
        let claude_keys = contributed_keys(&req);
        assert!(
            claude_keys.contains(member.key()),
            "row {row}: the fixture must put the member in a Claude bag: {claude_keys:?}"
        );
        for id in NON_CLAUDE_IDS {
            // Arrange
            let (req, tap) = tapped(req.clone());
            let before = drop_count(CLASS);

            // Act
            let bag = shipped_bag(id, &req);
            let after = drop_count(CLASS);

            // Assert
            let row = format!("{id} / {row}");
            assert_eq!(bag, Value::Null, "row {row}: nothing the client sent ships");
            assert_eq!(
                strip_declarations(&tap),
                removals(&claude_keys),
                "row {row}"
            );
            assert_eq!(after - before, 1, "row {row}: one count per request");
        }
    }
}

/// Every member at once is still one count for the request, with one
/// declaration per member.
#[test]
fn a_non_claude_bag_losing_every_member_counts_once() {
    // Arrange
    let req = every_member_request();
    let claude_keys = contributed_keys(&req);
    for member in MEMBERS {
        assert!(claude_keys.contains(member.key()), "{claude_keys:?}");
    }
    let (req, tap) = tapped(req);
    let before = drop_count(CLASS);

    // Act
    let bag = shipped_bag(NOVA_ID, &req);
    let after = drop_count(CLASS);

    // Assert
    assert_eq!(bag, Value::Null);
    assert_eq!(strip_declarations(&tap), removals(&claude_keys));
    assert_eq!(after - before, 1);
}

/// Positive control per cell: a Claude id and an inference-profile ARN that
/// proves no vendor ship every member, declare no strip, and count nothing.
#[test]
fn claude_and_profile_arn_bags_forward_every_member_uncounted() {
    let mut rows = cells();
    rows.push((
        "every member".to_string(),
        Member::Unknown,
        every_member_request(),
    ));
    for (row, member, req) in rows {
        for id in [CLAUDE_ID, PROFILE_ARN] {
            // Arrange
            let (req, tap) = tapped(req.clone());

            // Act
            let bag =
                crate::translation_drop_metrics::assert_lane_ran_uncounted(LANE, CLASS, || {
                    shipped_bag(id, &req)
                });

            // Assert
            let row = format!("{id} / {row}");
            assert!(bag.get(member.key()).is_some(), "row {row}: {bag}");
            assert!(strip_declarations(&tap).is_empty(), "row {row}");
        }
    }
}

/// The ARN row of the request carrying every member: the whole bag a Claude
/// id ships, byte for byte.
#[test]
fn a_profile_arn_bag_equals_the_claude_bag() {
    // Arrange
    let req = every_member_request();

    // Act
    let arn = shipped_bag(PROFILE_ARN, &req);
    let claude = shipped_bag(CLAUDE_ID, &req);

    // Assert
    assert_eq!(arn, claude);
    assert!(arn.get("thinking").is_some(), "{arn}");
}

/// An Anthropic client's request carrying a member of its own and an
/// operator-configured value under `key`, merged as dispatch merges them.
fn with_operator_extras(mut req: ChatRequest, operator: Value) -> ChatRequest {
    let mut merged = req.provider_extras.take().unwrap_or_else(|| json!({}));
    deep_merge(&mut merged, &operator);
    req.provider_extras = Some(merged);
    req.routectl_internal.operator_payload_extras = Some(Arc::new(operator));
    req
}

fn deep_merge(dst: &mut Value, src: &Value) {
    match (dst, src) {
        (Value::Object(dst), Value::Object(src)) => {
            for (k, v) in src {
                deep_merge(dst.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (dst, src) => *dst = src.clone(),
    }
}

/// On Nova the operator's own `payload_extras` keys ship with the operator's
/// value; a client value merged under an operator key ships as the
/// operator's, declared a rewrite; the client's own members are withheld.
#[test]
fn a_non_claude_bag_ships_the_operator_payload_extras_with_the_operator_value() {
    // Arrange
    let mut client = with_member(
        base_request(Client::Anthropic),
        Client::Anthropic,
        Member::Thinking,
    );
    add_client_extra(&mut client, "model_knob", json!({"client_part": 1}));
    let req = with_operator_extras(
        client,
        json!({"top_k": 40, "model_knob": {"operator_part": 2}}),
    );
    let (req, tap) = tapped(req);
    let before = drop_count(CLASS);

    // Act
    let bag = shipped_bag(NOVA_ID, &req);
    let after = drop_count(CLASS);

    // Assert
    assert_eq!(
        bag,
        json!({"top_k": 40, "model_knob": {"operator_part": 2}}),
        "only operator values ship"
    );
    assert_eq!(
        strip_declarations(&tap),
        BTreeSet::from([
            ("/model_knob".to_string(), EditKind::Rewrite.label()),
            ("/thinking".to_string(), EditKind::Remove.label()),
        ])
    );
    assert_eq!(after - before, 1);
}

/// Operator `payload_extras` alone on Nova ship as configured, with nothing
/// declared and nothing counted.
#[test]
fn a_non_claude_bag_of_operator_extras_alone_ships_uncounted() {
    // Arrange
    let req = with_operator_extras(
        base_request(Client::Anthropic),
        json!({"top_k": 40, "model_knob": {"operator_part": 2}}),
    );
    let (req, tap) = tapped(req);

    // Act
    let bag = crate::translation_drop_metrics::assert_lane_ran_uncounted(LANE, CLASS, || {
        shipped_bag(NOVA_ID, &req)
    });

    // Assert
    assert_eq!(
        bag,
        json!({"top_k": 40, "model_knob": {"operator_part": 2}})
    );
    assert!(strip_declarations(&tap).is_empty());
}

/// A request whose shipped bag would imply both Converse betas: a
/// structured-output format and `display: updates` thinking.
fn implying_request() -> ChatRequest {
    let mut req = ingress_request(
        Some(json!({"type": "enabled", "budget_tokens": 1500, "display": "updates"})),
        None,
        CLIENT_MAX_TOKENS,
    );
    req.response_format = Some(json!({"type": "json_object"}));
    req
}

fn with_beta_assembly(mut req: ChatRequest) -> (ChatRequest, BetaAssemblyReport) {
    let slot = BetaAssemblyReport::default();
    req.routectl_internal.beta_assembly = Some(slot.clone());
    (req, slot)
}

/// On Nova the operator's header beta pin ships alone: a client-only flag is
/// cut, and no beta the withheld members would have implied is added or
/// recorded. On Claude the same request implies the structured-outputs beta.
#[test]
fn a_non_claude_bag_ships_the_operator_beta_pin_and_implies_no_beta() {
    // Arrange
    let mut req = implying_request();
    req.anthropic_beta = vec![OPERATOR_BETA.into(), CLIENT_BETA.into()];
    req.routectl_internal.operator_betas = vec![OPERATOR_BETA.into()];
    let (nova_req, nova_slot) = with_beta_assembly(req.clone());
    let (claude_req, claude_slot) = with_beta_assembly(req);

    // Act
    let nova = shipped_bag(NOVA_ID, &nova_req);
    let claude = shipped_bag(CLAUDE_ID, &claude_req);

    // Assert
    assert_eq!(nova, json!({"anthropic_beta": [OPERATOR_BETA]}));
    let nova_assembly = nova_slot.take().expect("the egress records its assembly");
    assert!(
        nova_assembly.body_implied().is_empty(),
        "{:?}",
        nova_assembly.body_implied()
    );
    assert_eq!(nova_assembly.floor(), [OPERATOR_BETA.to_string()]);
    let claude_assembly = claude_slot.take().expect("the egress records its assembly");
    assert!(
        claude_assembly
            .body_implied()
            .iter()
            .any(|flag| flag == STRUCTURED_OUTPUTS_BETA),
        "control: the same request implies the beta on Claude: {claude}"
    );
}

fn count_events(events: &[routectl_testkit::CapturedEvent], needle: &str) -> usize {
    events.iter().filter(|e| e.message.contains(needle)).count()
}

fn format_key_events(events: &[routectl_testkit::CapturedEvent]) -> usize {
    events
        .iter()
        .filter(|e| {
            e.field("event") == Some(crate::anthropic_api::request::OUTPUT_FORMAT_KEY_DROP_EVENT)
        })
        .count()
}

/// On Nova a withheld `cache_control` draws no inert-cache WARN, and a
/// withheld `output_config` draws no format-key DEBUG and no format-key count.
/// The same request on Claude draws both lines and the count.
#[test]
fn a_non_claude_bag_logs_nothing_for_a_withheld_cache_marker_or_format() {
    // Arrange
    let mut req = base_request(Client::ChatReasoningEffort);
    req.cache_control = Some(CacheControl::ephemeral_5m());
    req.response_format = Some(
        crate::anthropic_api::request_drop_counter_tests::json_schema_response_format(
            json!({"name": "widget", "strict": true}),
        ),
    );
    let run = |id: &str| {
        let before = drop_count(FORMAT_KEYS_LOST);
        let events = routectl_testkit::capture_events(|| {
            let _ = shipped_bag(id, &req);
        });
        (events, drop_count(FORMAT_KEYS_LOST) - before)
    };

    // Act
    let (nova, nova_lost) = run(NOVA_ID);
    let (claude, claude_lost) = run(CLAUDE_ID);

    // Assert
    assert_eq!(count_events(&nova, CACHE_WARN), 0, "{nova:?}");
    assert_eq!(format_key_events(&nova), 0, "{nova:?}");
    assert_eq!(nova_lost, 0);
    assert_eq!(count_events(&claude, CACHE_WARN), 1, "{claude:?}");
    assert_eq!(format_key_events(&claude), 1, "{claude:?}");
    assert_eq!(claude_lost, 1);
}

/// With thinking withheld on Nova, `inferenceConfig` keeps the caller's
/// temperature and gains no `maxTokens` default. Claude clamps the same
/// request's temperature for its active thinking.
#[test]
fn a_non_claude_inference_config_is_not_shaped_for_withheld_thinking() {
    // Arrange
    let mut req = with_member(
        base_request(Client::ChatReasoningEffort),
        Client::ChatReasoningEffort,
        Member::Thinking,
    );
    req.max_tokens = None;
    req.temperature = Some(CALLER_TEMPERATURE);

    // Act
    let nova = shipped_body(NOVA_ID, &req);
    let claude = shipped_body(CLAUDE_ID, &req);

    // Assert
    assert_eq!(
        nova["inferenceConfig"],
        json!({"temperature": CALLER_TEMPERATURE}),
        "{nova}"
    );
    assert!(
        claude["additionalModelRequestFields"]
            .get("thinking")
            .is_some(),
        "control: Claude ships the thinking: {claude}"
    );
    assert_eq!(claude["inferenceConfig"]["temperature"], 1.0, "{claude}");
}

/// The projection's DEBUG line names the withheld member keys, never a value.
#[test]
fn the_non_claude_projection_debug_names_member_keys_only() {
    // Arrange
    let mut req = with_member(
        base_request(Client::Anthropic),
        Client::Anthropic,
        Member::Unknown,
    );
    req.cache_control = Some(CacheControl::ephemeral_5m());

    // Act
    let events = routectl_testkit::capture_events(|| {
        let _ = shipped_bag(NOVA_ID, &req);
    });

    // Assert
    let lines: Vec<_> = events
        .iter()
        .filter(|e| e.message.contains(PROJECTION_DEBUG))
        .collect();
    assert_eq!(lines.len(), 1, "{events:?}");
    assert_eq!(
        lines[0].field("members"),
        Some(format!("cache_control,{UNKNOWN_MEMBER}").as_str())
    );
    let rendered = format!("{events:?}");
    assert!(!rendered.contains(UNKNOWN_VALUE), "{rendered}");
}

/// A member whose key is not token-shaped is withheld and counted, but left
/// undeclared, so the wire check still reports it.
#[test]
fn a_non_token_member_is_withheld_and_counted_but_undeclared() {
    // Arrange
    let mut req = base_request(Client::Anthropic);
    add_client_extra(&mut req, NON_TOKEN_MEMBER, json!(1));
    assert!(
        shipped_bag(CLAUDE_ID, &req).get(NON_TOKEN_MEMBER).is_some(),
        "control: the member reaches a Claude bag"
    );
    let (req, tap) = tapped(req);
    let before = drop_count(CLASS);

    // Act
    let bag = shipped_bag(NOVA_ID, &req);
    let after = drop_count(CLASS);

    // Assert
    assert_eq!(bag, Value::Null);
    assert!(strip_declarations(&tap).is_empty());
    assert_eq!(after - before, 1);
}

const BETA_REJECTED: &str = "anthropic_beta_rejected_by_bedrock";
const OTHER_CLIENT_BETA: &str = "other-client-flag-2026-01-01";

/// A request carrying `operator` pins beside `client` flags, with `withheld`
/// marked withheld for the lane as the router marks them.
fn routed_beta_request(operator: &[&str], client: &[&str], withheld: &[&str]) -> ChatRequest {
    let to_vec = |flags: &[&str]| -> Vec<String> { flags.iter().map(|f| f.to_string()).collect() };
    let mut req = base_request(Client::Anthropic);
    req.anthropic_beta = to_vec(&[operator, client].concat());
    req.routectl_internal.operator_betas = to_vec(operator);
    req.routectl_internal.withheld_betas = to_vec(withheld).into();
    req
}

/// On a non-Claude model the router marks every client flag withheld; the
/// projection still owns that loss. A client flag alone is declared removed;
/// beside the operator's pin, the member is declared rewritten to the pin,
/// which ships. Either way the request counts once as
/// `anthropic_format_unrepresentable`, and the beta-withhold class does not
/// count it as well.
#[test]
fn a_routed_non_claude_bag_counts_its_withheld_client_beta_as_unrepresentable() {
    let rows: [(&str, &[&str], Value, EditKind); 2] = [
        ("client flag alone", &[], Value::Null, EditKind::Remove),
        (
            "client flag beside the operator pin",
            &[OPERATOR_BETA],
            json!({"anthropic_beta": [OPERATOR_BETA]}),
            EditKind::Rewrite,
        ),
    ];
    for (row, operator, expected_bag, kind) in rows {
        // Arrange
        let (req, tap) = tapped(routed_beta_request(
            operator,
            &[CLIENT_BETA],
            &[CLIENT_BETA],
        ));
        let (before, rejected_before) = (drop_count(CLASS), drop_count(BETA_REJECTED));

        // Act
        let bag = shipped_bag(NOVA_ID, &req);

        // Assert
        assert_eq!(bag, expected_bag, "{row}");
        assert_eq!(
            strip_declarations(&tap),
            BTreeSet::from([("/anthropic_beta".to_string(), kind.label())]),
            "{row}"
        );
        assert_eq!(drop_count(CLASS) - before, 1, "{row}");
        assert_eq!(drop_count(BETA_REJECTED) - rejected_before, 0, "{row}");
    }
}

/// Control: the same withheld flag on a Claude id is the beta withhold's
/// alone. Only the withheld flag is dropped, counted under its own class,
/// and nothing counts as unrepresentable.
#[test]
fn a_claude_bag_drops_only_the_withheld_beta_under_its_own_class() {
    // Arrange
    let req = routed_beta_request(
        &[OPERATOR_BETA],
        &[CLIENT_BETA, OTHER_CLIENT_BETA],
        &[CLIENT_BETA],
    );
    let (before, rejected_before) = (drop_count(CLASS), drop_count(BETA_REJECTED));

    // Act
    let bag = shipped_bag(CLAUDE_ID, &req);

    // Assert
    assert_eq!(
        bag["anthropic_beta"],
        json!([OPERATOR_BETA, OTHER_CLIENT_BETA])
    );
    assert_eq!(drop_count(CLASS) - before, 0);
    assert_eq!(drop_count(BETA_REJECTED) - rejected_before, 1);
}
