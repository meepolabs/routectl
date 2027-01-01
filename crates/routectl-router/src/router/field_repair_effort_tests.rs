//! The effort rows: welded to the effort rank, read and rewritten through
//! their two carriers, scoped off the kinds with no grounded effort refusal,
//! and absent while the target clamps the effort itself; the replacement a
//! refusal's level list picks, and the thinking shapes that may learn it.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use routectl_core::capability::SignalTier;
use routectl_core::wire_check::EgressKind;
use routectl_core::{ChatRequest, ReasoningConfig};
use routectl_providers::effort::VALID_EFFORT_TOKENS;
use serde_json::json;

use super::super::class_observe::DispatchSurface;
use super::super::learn_engine::{EffortRank, SentEffort, ThinkingShape};
use super::super::probe_test_support::{OkProvider, remote_router_without_negative};
use super::super::rejection_parser::{NamedRejection, RejectionKind, RejectionValue};
use super::super::{DispatchTarget, Router};
use super::effort::{ranked_replacement, ranked_step_mints};
use super::{
    FIELD_REPAIRS, FieldEdit, FieldRepairTable, FieldSettlementMode, FieldSurface, FieldTransform,
    TransformClass, grounded_field_feature_keys, parse_rejection, present_rows,
};
use crate::field_verdict_value::ValueSlot;

const EFFORT_FIELD: &str = "output_config.effort";

/// The grounded rows whose transform is a ranked rewrite, in table order.
fn ranked_rows() -> Vec<&'static super::FieldRepairRow> {
    FIELD_REPAIRS
        .iter()
        .filter(|row| matches!(row.transform, FieldTransform::RankedRewrite { .. }))
        .collect()
}

/// One row per member of the effort rank, in rank order, then the one of
/// "none", each spelled from its level. A level's row decodes against the rank
/// itself; the row of "none" also against the value of a setting left out.
///
/// Mutation checks: delete one `effort_row!` invocation, or swap two members
/// of `VALID_EFFORT_TOKENS` -> red.
#[test]
fn the_effort_rows_follow_the_effort_rank_member_for_member() {
    let rows = ranked_rows();

    let levels: Vec<&str> = rows
        .iter()
        .map(|row| match row.surface {
            FieldSurface::Effort(level) => level,
            other => panic!("{}: a ranked row on {other:?}", row.path),
        })
        .collect();

    let expected: Vec<&str> = VALID_EFFORT_TOKENS
        .iter()
        .copied()
        .chain(["none"])
        .collect();
    assert_eq!(levels, expected, "one row per level, in rank order");
    for row in rows {
        let FieldSurface::Effort(level) = row.surface else {
            unreachable!("checked above");
        };
        assert_eq!(row.path, format!("{EFFORT_FIELD}.{level}"));
        let mut answers = VALID_EFFORT_TOKENS.to_vec();
        if level == "none" {
            answers.push("omit");
        }
        let FieldTransform::RankedRewrite { rank } = row.transform else {
            unreachable!("ranked rows only");
        };
        assert_eq!(rank, answers, "{}", row.path);
        assert_eq!(row.class, TransformClass::Envelope, "{}", row.path);
        assert!(!row.count_tokens_validates, "{}", row.path);
    }
}

/// Every effort key's persisted value decodes against the rank, so no level
/// ever learned is stranded by a key lookup.
#[test]
fn every_effort_key_reads_its_value_against_the_rank() {
    for level in VALID_EFFORT_TOKENS {
        let key = crate::field_capability::field_capability_key(&format!("{EFFORT_FIELD}.{level}"))
            .expect("a qualified path");

        let slot = super::value_slot_for_capability_key(FieldRepairTable::grounded_only(), &key);

        assert_eq!(slot, Some(ValueSlot::Shape(&VALID_EFFORT_TOKENS)), "{key}");
    }
}

fn base_req() -> ChatRequest {
    ChatRequest {
        model: "default".into(),
        messages: vec![routectl_core::Message {
            role: routectl_core::Role::User,
            content: routectl_core::MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

fn canonical_effort(effort: &str) -> Option<ReasoningConfig> {
    Some(ReasoningConfig {
        effort: Some(effort.into()),
        ..Default::default()
    })
}

/// An Anthropic client's effort-only request as the ingress parses it: the
/// `output_config` carried in the extras and its effort lifted onto the
/// canonical effort.
fn effort_only(level: &str) -> ChatRequest {
    let mut req = base_req();
    req.provider_extras = Some(json!({"output_config": {"effort": level}}));
    req.reasoning = canonical_effort(level);
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::SentNone;
    req
}

/// The paths of the effort rows `req` carries.
fn present_effort_paths(table: FieldRepairTable, req: &ChatRequest) -> Vec<&'static str> {
    present_rows(table, req)
        .filter(|row| matches!(row.surface, FieldSurface::Effort(_)))
        .map(|row| row.path)
        .collect()
}

/// The emitted effort is the client's `output_config.effort` when sent and the
/// canonical effort otherwise, and exactly one row reads present for it.
#[test]
fn the_row_of_the_emitted_level_alone_reads_present() {
    let mut client_wins = effort_only("xhigh");
    client_wins.reasoning = canonical_effort("low");
    let mut canonical_only = base_req();
    canonical_only.reasoning = canonical_effort("high");
    let mut non_string = base_req();
    non_string.provider_extras = Some(json!({"output_config": {"effort": 3}}));
    non_string.reasoning = canonical_effort("high");
    let mut off = base_req();
    off.reasoning = canonical_effort("none");
    let cases: [(&str, ChatRequest, Vec<&str>); 5] = [
        (
            "the client's effort",
            effort_only("max"),
            vec!["output_config.effort.max"],
        ),
        (
            "the client's effort over the canonical one",
            client_wins,
            vec!["output_config.effort.xhigh"],
        ),
        (
            "the canonical effort",
            canonical_only,
            vec!["output_config.effort.high"],
        ),
        (
            "a non-string client effort emits no level",
            non_string,
            vec![],
        ),
        ("an effort outside the rank", off, vec![]),
    ];

    for (name, req, expected) in cases {
        assert_eq!(
            present_effort_paths(FieldRepairTable::grounded_only(), &req),
            expected,
            "{name}"
        );
    }
}

/// A Chat or Responses client's canonical `effort` on an attempt to `egress`,
/// marked as the router marks the attempt.
fn canonical_on(
    egress: EgressKind,
    provenance: routectl_core::RequestProvenance,
    effort: &str,
) -> ChatRequest {
    let mut req = base_req();
    req.reasoning = canonical_effort(effort);
    req.routectl_internal.provenance = provenance;
    req.routectl_internal.egress = Some(egress);
    req.model = "anthropic.claude-sonnet-4-5".into();
    req
}

/// The egresses that ship a canonical `minimal`, and the level each ships it
/// as: `low` on every Anthropic-shape body, `minimal` on the Responses
/// bodies, which take it.
const MINIMAL_ON_THE_WIRE: &[(EgressKind, &str)] = &[
    (EgressKind::AnthropicApi, "low"),
    (EgressKind::AnthropicApiMantle, "low"),
    (EgressKind::BedrockInvoke, "low"),
    #[cfg(feature = "bedrock")]
    (EgressKind::BedrockConverse, "low"),
    #[cfg(feature = "openai-responses")]
    (EgressKind::OpenaiResponses, "minimal"),
    #[cfg(feature = "openai-responses")]
    (EgressKind::OpenaiResponsesMantle, "minimal"),
];

/// A canonical `minimal` reads as the level the attempt's egress ships: the
/// `low` row alone is present on an Anthropic-shape egress, the `minimal` row
/// alone on a Responses egress, for a Chat and a Responses client alike.
///
/// Mutation check: make the reader return the canonical effort unmapped ->
/// red on every Anthropic-shape row.
#[test]
fn a_canonical_minimal_reads_as_the_level_its_egress_ships() {
    let clients = [
        routectl_core::RequestProvenance::OpenaiIngress,
        routectl_core::RequestProvenance::ResponsesIngress,
    ];
    for &(egress, wire) in MINIMAL_ON_THE_WIRE {
        for provenance in clients {
            // Arrange
            let req = canonical_on(egress, provenance, "minimal");
            let row = format!("{} / {provenance:?}", egress.label());

            // Act
            let present = present_effort_paths(FieldRepairTable::grounded_only(), &req);

            // Assert
            assert_eq!(present, vec![format!("{EFFORT_FIELD}.{wire}")], "{row}");
            assert_eq!(
                FieldSurface::Effort("minimal").present_in(&req),
                wire == "minimal",
                "{row}"
            );
        }
    }
}

/// An `output_config.effort` the client sent is read as sent on an
/// Anthropic-shape egress: its `minimal` is the `minimal` row, never `low`.
#[test]
fn a_client_sent_minimal_reads_as_sent_on_an_anthropic_shape_egress() {
    // Arrange
    let mut req = effort_only("minimal");
    req.routectl_internal.egress = Some(EgressKind::AnthropicApi);

    // Act
    let present = present_effort_paths(FieldRepairTable::grounded_only(), &req);

    // Assert
    assert_eq!(present, vec!["output_config.effort.minimal"]);
}

/// A ranked rewrite of the `low` row takes on a canonical `minimal` that an
/// Anthropic-shape egress ships as `low`: the canonical carrier moves to the
/// replacement and reads it back.
///
/// Mutation check: match the canonical carrier on its own value in
/// `write_effort` -> red (the rewrite does not take).
#[test]
fn a_ranked_rewrite_of_low_moves_a_canonical_minimal_shipped_as_low() {
    // Arrange
    let mut req = canonical_on(
        EgressKind::AnthropicApi,
        routectl_core::RequestProvenance::ResponsesIngress,
        "minimal",
    );

    // Act
    let took = FieldSurface::Effort("low").rewrite_in(&mut req, "medium");

    // Assert
    assert!(took);
    assert_eq!(
        req.reasoning.and_then(|r| r.effort).as_deref(),
        Some("medium")
    );
    assert!(req.provider_extras.is_none(), "no output_config is created");
}

/// A Chat client's effort beside reasoning turned off is not sent until the
/// repair turns thinking adaptive, and is then the one sent: the companion
/// level never replaces it.
///
/// Mutation check: read the effort in `write_thinking_type` before the new
/// type stands -> red (`low` goes out).
#[test]
fn an_adaptive_rewrite_keeps_an_effort_only_adaptive_thinking_sends() {
    const EGRESSES: &[EgressKind] = &[
        EgressKind::AnthropicApi,
        #[cfg(feature = "bedrock")]
        EgressKind::BedrockConverse,
    ];
    for &egress in EGRESSES {
        // Arrange
        let mut req = canonical_on(
            egress,
            routectl_core::RequestProvenance::OpenaiIngress,
            "high",
        );
        req.reasoning.as_mut().expect("a reasoning").enabled = Some(false);
        assert_eq!(super::effort::emitted_effort(&req), None, "premise");

        // Act
        let took = FieldSurface::AnthropicThinkingType("disabled")
            .rewrite_in(&mut req, "thinking.type.adaptive");

        // Assert
        assert!(took, "{}", egress.label());
        assert_eq!(
            super::effort::emitted_effort(&req).as_deref(),
            Some("high"),
            "{}",
            egress.label()
        );
    }
}

/// A rewrite moves every carrier holding the refused level and nothing else:
/// a request carrying only the client's `output_config.effort` gains no
/// `reasoning`, and one carrying only the canonical effort gains no
/// `output_config`. Thinking is never touched.
///
/// Mutation check: create `reasoning` in `write_effort` (`get_or_insert_with`)
/// -> red on the extras-only case.
#[test]
fn an_effort_rewrite_moves_only_the_carriers_holding_the_refused_level() {
    let surface = FieldSurface::Effort("xhigh");
    let mut extras_only = base_req();
    extras_only.provider_extras =
        Some(json!({"output_config": {"effort": "xhigh", "format": {"type": "json"}}}));
    let mut canonical_only = base_req();
    canonical_only.reasoning = canonical_effort("xhigh");
    let mut both = effort_only("xhigh");
    both.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(
        routectl_core::ThinkingObject::from_client(json!({"type": "adaptive"})).expect("object"),
    );
    let thinking_before = format!("{:?}", both.routectl_internal.anthropic_thinking);

    assert!(surface.rewrite_in(&mut extras_only, "high"));
    assert!(surface.rewrite_in(&mut canonical_only, "high"));
    assert!(surface.rewrite_in(&mut both, "high"));

    assert_eq!(
        extras_only.provider_extras,
        Some(json!({"output_config": {"effort": "high", "format": {"type": "json"}}})),
    );
    assert!(extras_only.reasoning.is_none(), "no reasoning is created");
    assert_eq!(
        canonical_only.reasoning.and_then(|r| r.effort).as_deref(),
        Some("high")
    );
    assert!(
        canonical_only.provider_extras.is_none(),
        "no output_config is created"
    );
    assert_eq!(
        both.provider_extras,
        Some(json!({"output_config": {"effort": "high"}}))
    );
    assert_eq!(
        both.reasoning.and_then(|r| r.effort).as_deref(),
        Some("high")
    );
    assert_eq!(
        format!("{:?}", both.routectl_internal.anthropic_thinking),
        thinking_before,
        "the thinking carrier is untouched",
    );
}

/// A carrier holding another level than the refused one is left as sent, and
/// a rewrite to the level already emitted changes nothing.
#[test]
fn an_effort_rewrite_leaves_a_carrier_holding_another_level() {
    let surface = FieldSurface::Effort("xhigh");
    let mut split = effort_only("xhigh");
    split.reasoning = canonical_effort("low");
    let mut already = effort_only("high");

    assert!(surface.rewrite_in(&mut split, "high"));
    assert!(!surface.rewrite_in(&mut already, "high"));

    assert_eq!(
        split.provider_extras,
        Some(json!({"output_config": {"effort": "high"}}))
    );
    assert_eq!(
        split.reasoning.and_then(|r| r.effort).as_deref(),
        Some("low")
    );
    assert_eq!(
        already.provider_extras,
        Some(json!({"output_config": {"effort": "high"}}))
    );
}

/// An effort row is never dropped: no repair removes a client's effort.
#[test]
fn an_effort_row_drops_nothing() {
    let mut req = effort_only("xhigh");
    let before = req.clone();

    assert!(!FieldSurface::Effort("xhigh").drop_from(&mut req));

    assert_eq!(req.provider_extras, before.provider_extras);
    assert_eq!(
        req.reasoning.and_then(|r| r.effort),
        before.reasoning.and_then(|r| r.effort)
    );
}

fn router() -> Router {
    remote_router_without_negative(Arc::new(OkProvider {
        count_calls: AtomicUsize::new(0),
    }))
}

fn target(router: &Router, req: &ChatRequest) -> DispatchTarget {
    router
        .dispatch_chain_for_request(req, DispatchSurface::Complete)
        .expect("the fixture chain resolves")
        .0
        .into_iter()
        .next()
        .expect("one target")
}

/// Every level in the effort vocabulary carries its own row and keys the
/// request, so a refusal of any level can be learned.
///
/// Mutation check: make `effort_present` return `false` -> red.
#[test]
fn every_effort_level_carries_its_row_and_feature_key() {
    for level in VALID_EFFORT_TOKENS {
        let req = effort_only(level);
        let path = format!("{EFFORT_FIELD}.{level}");
        let key = crate::field_capability::field_capability_key(&path).expect("a qualified path");

        assert_eq!(
            present_effort_paths(FieldRepairTable::grounded_only(), &req),
            vec![path.as_str()],
            "{level} carries its row",
        );
        assert!(
            grounded_field_feature_keys(FieldRepairTable::grounded_only(), &req).contains(&key),
            "{level} keys the request",
        );
    }
}

/// The same effort-only request admits a reactive candidate on an
/// anthropic-api lane: the positive control for the clamp and the
/// openai-compat scope.
#[test]
fn an_effort_only_request_admits_its_row_on_anthropic_api() {
    let router = router();
    let req = effort_only("xhigh");
    let target = target(&router, &req);

    let plan = router.plan_field_carry(
        &target,
        &req,
        FieldSettlementMode::Settling,
        Instant::now(),
        &[],
    );

    assert!(plan.is_some(), "the effort row admits a candidate");
}

/// The openai-compat view carries no row of an effort level, only that of
/// "none", so a request carrying a level there admits no effort candidate, plans
/// no pre-flight on one and resolves no rejection to one; every other row stays
/// in the view.
///
/// Mutation check: make `RowScope::of_lane` answer `All` for openai-compat ->
/// red.
#[test]
fn the_openai_compat_view_carries_no_row_of_an_effort_level() {
    let compat = FieldRepairTable::grounded_only().for_lane(
        "openai-compat",
        crate::router::field_repair::direct_egress("openai-compat"),
    );
    let anthropic = FieldRepairTable::grounded_only().for_lane(
        "anthropic-api",
        crate::router::field_repair::direct_egress("anthropic-api"),
    );
    let mut req = base_req();
    req.reasoning = canonical_effort("high");
    req.temperature = Some(0.5);

    let compat_paths: Vec<&str> = present_rows(compat, &req).map(|row| row.path).collect();
    let anthropic_paths: Vec<&str> = present_rows(anthropic, &req).map(|row| row.path).collect();

    assert!(compat_paths.contains(&"temperature"), "{compat_paths:?}");
    assert!(
        !compat_paths
            .iter()
            .any(|path| path.starts_with(EFFORT_FIELD)),
        "{compat_paths:?}"
    );
    assert!(
        anthropic_paths.contains(&"output_config.effort.high"),
        "control: {anthropic_paths:?}"
    );
    let unranked = FIELD_REPAIRS.len() - ranked_rows().len();
    assert_eq!(
        compat.lane_rows().count(),
        unranked - 1 + 1,
        "without the one of Converse's block, and with that of `none`"
    );
    assert_eq!(
        compat.rows().len(),
        FIELD_REPAIRS.len(),
        "a key lookup still sees every row"
    );
}

/// An openai-compat router, one seat on a non-loopback base URL.
fn compat_router() -> Router {
    let mut config: crate::config::Config = toml::from_str(
        "[providers.p0]\nformat = \"openai-chat\"\nbase_url = \"https://compat.example.test/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n",
    )
    .expect("valid test toml");
    config.aliases.insert(
        "default".to_string(),
        crate::config::AliasValue::Single("m0".to_string()),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(std::collections::BTreeMap::from([(
        "m0".to_string(),
        Arc::new(crate::resolved::ResolvedModel::new(
            "m0",
            "p0",
            Arc::new(OkProvider {
                count_calls: AtomicUsize::new(0),
            }) as Arc<dyn routectl_core::Provider>,
            "acme-chat-1",
        )),
    )]));
    router.with_capability_writes_assumed_durable_for_tests()
}

/// On an openai-compat lane a request carrying `reasoning.effort` admits no
/// effort candidate, while the same lane still admits a row its view carries.
#[test]
fn an_openai_compat_lane_admits_no_effort_candidate() {
    let router = compat_router();
    let mut effort = base_req();
    effort.reasoning = canonical_effort("high");
    let mut sampled = effort.clone();
    sampled.temperature = Some(0.5);
    let plan = |req: &ChatRequest| {
        router.plan_field_carry(
            &target(&router, req),
            req,
            FieldSettlementMode::Settling,
            Instant::now(),
            &[],
        )
    };

    let candidates = |req: &ChatRequest| -> Vec<&'static str> {
        plan(req).map_or_else(Vec::new, |plan| plan.candidate_paths())
    };

    assert!(
        !candidates(&effort)
            .iter()
            .any(|path| path.starts_with(EFFORT_FIELD)),
        "no effort candidate: {:?}",
        candidates(&effort),
    );
    assert!(
        candidates(&sampled).contains(&"temperature"),
        "control: the lane admits temperature"
    );
}

/// The openai-responses view carries the effort rows and the output limit: a
/// request carrying `temperature` and a limit beside a canonical effort presents
/// only the limit and the effort row, and a codex or Mantle Responses refusal naming `temperature` resolves
/// to no row. The parser does not localize that param either, so the view is
/// asserted on its own through `present_rows`.
///
/// Mutation check: make `RowScope::of_lane` answer `All` for openai-responses
/// -> red on the present rows and the row count.
#[test]
fn the_openai_responses_view_carries_only_the_effort_rows_and_the_output_limit() {
    let responses = FieldRepairTable::grounded_only().for_lane(
        "openai-responses",
        crate::router::field_repair::direct_egress("openai-responses"),
    );
    let mut req = base_req();
    req.reasoning = canonical_effort("high");
    req.temperature = Some(0.5);
    req.max_tokens = Some(64);

    let paths: Vec<&str> = present_rows(responses, &req).map(|row| row.path).collect();

    assert_eq!(paths, vec!["max_tokens", "output_config.effort.high"]);
    assert_eq!(responses.lane_rows().count(), ranked_rows().len() + 1);
    assert_eq!(
        responses.rows().len(),
        FIELD_REPAIRS.len(),
        "a key lookup still sees every row"
    );
    let temperature_refusals = [
        (
            "codex unsupported parameter",
            json!({"error": {
                "message": "Unsupported parameter: 'temperature' is not supported with this model.",
                "type": "invalid_request_error",
                "param": "temperature",
                "code": "unsupported_parameter",
            }}),
        ),
        (
            "mantle responses invalid value",
            json!({"error": {
                "code": "invalid_value",
                "message": "Invalid value: 'hot'. Supported values are: 'cold'.",
                "param": "temperature",
                "type": "invalid_request_error",
            }}),
        ),
    ];
    for (name, body) in temperature_refusals {
        let body = routectl_core::UpstreamBody::new(body.to_string());

        let named = parse_rejection(
            responses,
            "openai-responses",
            crate::router::field_repair::direct_egress("openai-responses"),
            400,
            body.parsed(),
            SentEffort::Rank(rank("high")),
        );

        assert!(named.is_none(), "{name}");
    }
}

/// An openai-responses router, one api-key seat on its default base URL.
#[cfg(feature = "openai-responses")]
fn responses_router() -> Router {
    let mut config: crate::config::Config = toml::from_str(
        "[providers.p0]\nformat = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n",
    )
    .expect("valid test toml");
    config.aliases.insert(
        "default".to_string(),
        crate::config::AliasValue::Single("m0".to_string()),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(std::collections::BTreeMap::from([(
        "m0".to_string(),
        Arc::new(crate::resolved::ResolvedModel::new(
            "m0",
            "p0",
            Arc::new(OkProvider {
                count_calls: AtomicUsize::new(0),
            }) as Arc<dyn routectl_core::Provider>,
            "gpt-5.6-terra",
        )),
    )]));
    router.with_capability_writes_assumed_durable_for_tests()
}

/// On an openai-responses lane a request carrying `temperature` beside an
/// effort admits the effort candidate alone.
#[cfg(feature = "openai-responses")]
#[test]
fn an_openai_responses_lane_admits_only_the_effort_candidate() {
    let router = responses_router();
    let mut req = base_req();
    req.reasoning = canonical_effort("high");
    req.temperature = Some(0.5);

    let plan = router.plan_field_carry(
        &target(&router, &req),
        &req,
        FieldSettlementMode::Settling,
        Instant::now(),
        &[],
    );

    assert_eq!(
        plan.map_or_else(Vec::new, |plan| plan.candidate_paths()),
        vec!["output_config.effort.high"],
    );
}

/// The rank bitmask of `levels`.
fn mask(levels: &[&str]) -> u8 {
    levels
        .iter()
        .map(|level| EffortRank::of_token(level).expect("a rank member").bit())
        .fold(0, |mask, bit| mask | bit)
}

fn rank(level: &str) -> EffortRank {
    EffortRank::of_token(level).expect("a rank member")
}

/// `(name, refused, listed, excluded, picked)`.
type PickCase = (
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    Option<&'static str>,
);

/// The replacement is the nearest listed level below the refused one, else
/// the nearest above it, never the refused level or an excluded one, and none
/// when nothing listed is left.
///
/// Mutation checks: prefer the higher branch first in `ranked_replacement`
/// -> red on "lower over higher"; take the first lower level instead of the
/// last -> red on "nearest lower"; drop `!excluded` -> red on "excluded".
#[test]
fn the_replacement_is_the_nearest_lower_listed_level_else_the_nearest_higher() {
    let cases: [PickCase; 8] = [
        (
            "nearest lower",
            "xhigh",
            &["high", "low", "medium"],
            &[],
            Some("high"),
        ),
        (
            "lower over higher",
            "xhigh",
            &["high", "low", "max", "medium"],
            &[],
            Some("high"),
        ),
        (
            "only higher: nearest higher",
            "minimal",
            &["high", "low", "medium"],
            &[],
            Some("low"),
        ),
        (
            "only higher, a gap",
            "low",
            &["max", "xhigh"],
            &[],
            Some("xhigh"),
        ),
        ("empty list", "max", &[], &[], None),
        ("only the refused level", "high", &["high"], &[], None),
        (
            "excluded levels are skipped",
            "xhigh",
            &["high", "medium"],
            &["high"],
            Some("medium"),
        ),
        (
            "every listed level excluded",
            "xhigh",
            &["high"],
            &["high"],
            None,
        ),
    ];

    for (name, refused, listed, excluded, expected) in cases {
        let refused = rank(refused);
        let excluded = mask(excluded) | refused.bit();

        let picked = ranked_replacement(refused, mask(listed), excluded).map(EffortRank::token);

        assert_eq!(picked, expected, "{name}");
    }
}

/// Over every refused level, listed set and excluded set, the pick is a
/// listed rank member that is neither refused nor excluded, below the refused
/// level whenever such a member is open, and the nearest one on its side.
#[test]
fn every_pick_is_an_open_listed_level_nearest_on_its_side() {
    let members: Vec<EffortRank> = VALID_EFFORT_TOKENS
        .iter()
        .map(|level| rank(level))
        .collect();
    let masks = 0..=u8::MAX >> (u8::BITS as usize - VALID_EFFORT_TOKENS.len());
    for &refused in &members {
        for listed in masks.clone() {
            for excluded in masks.clone() {
                let open = |level: EffortRank| {
                    level != refused && listed & level.bit() != 0 && excluded & level.bit() == 0
                };
                let at = |level: EffortRank| members.iter().position(|m| *m == level);
                let lower = members
                    .iter()
                    .copied()
                    .rev()
                    .find(|&level| open(level) && at(level) < at(refused));
                let higher = members
                    .iter()
                    .copied()
                    .find(|&level| open(level) && at(level) > at(refused));

                let picked = ranked_replacement(refused, listed, excluded);

                assert_eq!(
                    picked,
                    lower.or(higher),
                    "refused {} listed {listed:#08b} excluded {excluded:#08b}",
                    refused.token(),
                );
                assert!(picked.is_none_or(open), "an open listed level");
            }
        }
    }
}

/// Only an adaptive or enabled thinking beside the effort, or an egress with
/// no thinking object at all, lets a ranked repair be learned whatever the
/// refusal said.
///
/// Mutation check: make `Disabled` mintable in `ranked_step_mints` -> red.
#[test]
fn a_ranked_repair_is_learnable_only_beside_a_shape_it_cannot_depend_on() {
    let cases = [
        (ThinkingShape::Adaptive, true),
        (ThinkingShape::Enabled, true),
        (ThinkingShape::NoThinkingObject, true),
        (ThinkingShape::Disabled, false),
        (ThinkingShape::BetweenTools, false),
        (ThinkingShape::Absent, false),
        (ThinkingShape::Unknown, false),
    ];

    for (shape, mints) in cases {
        assert_eq!(ranked_step_mints(shape), mints, "{shape:?}");
    }
}

/// The ranked row an effort refusal named, with the levels it listed.
fn ranked_named(level: &str, value: Option<RejectionValue>) -> NamedRejection {
    let row = FieldRepairTable::grounded_only()
        .row_for_path(&format!("{EFFORT_FIELD}.{level}"))
        .expect("a ranked row");
    NamedRejection {
        row,
        tier: SignalTier::SelfIdentifying,
        kind: if value.is_some() {
            RejectionKind::InvalidValue
        } else {
            RejectionKind::UnsupportedField
        },
        value,
        echoed_limit: None,
    }
}

/// A ranked row rewrites the refused level to the picked one; a refused
/// effort field, which lists no level, makes no edit.
#[test]
fn a_ranked_row_rewrites_to_the_picked_level_and_a_refused_field_makes_no_edit() {
    let listed = ranked_named(
        "xhigh",
        Some(RejectionValue::Levels(mask(&["high", "low"]))),
    );
    let higher = ranked_named("minimal", Some(RejectionValue::Levels(mask(&["medium"]))));
    let field = ranked_named("xhigh", None);
    let edit = |named: &NamedRejection| FieldEdit::for_rejection(named.row.transform, named, 0);

    assert_eq!(edit(&listed), Some(FieldEdit::Rewrite("high")));
    assert_eq!(edit(&higher), Some(FieldEdit::Rewrite("medium")));
    assert_eq!(edit(&field), None);
}

/// A refusal of the effort FIELD on each lane that sends one resolves to the
/// sent level's row and makes no edit, so nothing is repaired or learned: the
/// Bedrock bare `Extra inputs`, and a structured Responses
/// `unsupported_parameter` naming `reasoning.effort`.
#[test]
fn a_refused_effort_field_resolves_to_its_row_and_makes_no_edit() {
    let cases = [
        (
            "bedrock bare extra inputs",
            "bedrock",
            json!({"message": "output_config.effort: Extra inputs are not permitted"}),
        ),
        (
            "responses unsupported parameter",
            "openai-responses",
            json!({"error": {
                "message": "Unsupported parameter: 'reasoning.effort' is not supported with this model.",
                "type": "invalid_request_error",
                "param": "reasoning.effort",
                "code": "unsupported_parameter",
            }}),
        ),
    ];

    for (name, kind, body) in cases {
        let body = routectl_core::UpstreamBody::new(body.to_string());
        let named = parse_rejection(
            FieldRepairTable::grounded_only()
                .for_lane(kind, crate::router::field_repair::direct_egress(kind)),
            kind,
            crate::router::field_repair::direct_egress(kind),
            400,
            body.parsed(),
            SentEffort::Rank(rank("high")),
        )
        .unwrap_or_else(|| panic!("{name}: premise: the refusal names the sent level's row"));

        assert_eq!(named.row.path, "output_config.effort.high", "{name}");
        assert_eq!(named.kind, RejectionKind::UnsupportedField, "{name}");
        assert_eq!(named.value, None, "{name}");
        assert_eq!(
            FieldEdit::for_rejection(named.row.transform, &named, 0),
            None,
            "{name}"
        );
    }
}
