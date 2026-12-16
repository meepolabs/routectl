//! The Bedrock Invoke seam declares its own body edits on the attempt's wire
//! tap: the `stream` strip, the `model` field moving into the URL, the
//! top-level cache marker lowered onto a content block, and the body
//! `anthropic_version` Bedrock requires.

use routectl_core::ChatRequest;
use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
use serde_json::json;

use super::normalize_request;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

fn cfg() -> BedrockConfig {
    BedrockConfig {
        id: "invoke-wire-edits".into(),
        region: "us-east-1".into(),
        model_id: "us.anthropic.claude-opus-5-5".into(),
        api_shape: BedrockApiShape::Invoke,
        creds: BedrockCreds::BearerKey { key: "k".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn request(extra: serde_json::Value) -> ChatRequest {
    let mut body = json!({
        "model": "claude-x",
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
    });
    if let (Some(obj), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        obj.extend(extra.clone());
    }
    serde_json::from_value(body).expect("fixture is a canonical request")
}

fn site_edits(req: ChatRequest, site: EditSite) -> Vec<(EditKind, String)> {
    let mut req = req;
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());
    normalize_request(&cfg(), &req).expect("assembles");
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == site)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

fn owned(rows: &[(EditKind, &str)]) -> Vec<(EditKind, String)> {
    rows.iter()
        .map(|(kind, path)| (*kind, (*path).to_string()))
        .collect()
}

struct Row {
    name: &'static str,
    site: EditSite,
    firing: fn() -> ChatRequest,
    idle: fn() -> ChatRequest,
    expected: &'static [(EditKind, &'static str)],
}

const ROWS: &[Row] = &[
    Row {
        name: "client stream flag stripped",
        site: EditSite::StreamStrip,
        firing: || request(json!({"stream": true})),
        idle: || request(json!({})),
        expected: &[(EditKind::Remove, "/stream")],
    },
    Row {
        name: "top-level cache marker lowered onto the last block",
        site: EditSite::CacheMarkerLowering,
        firing: || request(json!({"cache_control": {"type": "ephemeral"}})),
        idle: || request(json!({})),
        expected: &[
            (EditKind::Remove, "/cache_control"),
            (EditKind::Add, "/messages/0/content/0/cache_control"),
        ],
    },
    Row {
        name: "top-level cache marker on a string turn rewrites that turn",
        site: EditSite::CacheMarkerLowering,
        firing: || {
            let mut req = request(json!({"cache_control": {"type": "ephemeral"}}));
            req.messages = vec![routectl_core::test_utils::user_msg("hi")].into();
            req
        },
        idle: || {
            let mut req = request(json!({}));
            req.messages = vec![routectl_core::test_utils::user_msg("hi")].into();
            req
        },
        expected: &[
            (EditKind::Remove, "/cache_control"),
            (EditKind::Rewrite, "/messages/0/content"),
        ],
    },
    Row {
        name: "client anthropic_version replaced with the Bedrock value",
        site: EditSite::RequiredFieldDefault,
        firing: || request(json!({"provider_extras": {"anthropic_version": "2023-06-01"}})),
        idle: || request(json!({"provider_extras": {"anthropic_version": "bedrock-2023-05-31"}})),
        expected: &[(EditKind::Rewrite, "/anthropic_version")],
    },
    Row {
        name: "bool parallel_tool_calls projected onto the tool choice",
        site: EditSite::ParallelToolCallsProjection,
        firing: || with_tool(json!({"parallel_tool_calls": false})),
        idle: || with_tool(json!({"parallel_tool_calls": 0})),
        expected: &[(EditKind::Remove, "/parallel_tool_calls")],
    },
];

/// One function tool and `extras` as the client's swept members.
fn with_tool(extras: serde_json::Value) -> ChatRequest {
    let mut req = request(json!({"tools": [{"type": "function", "function": {
        "name": "lookup", "parameters": {"type": "object"}}}]}));
    req.provider_extras = Some(extras);
    req
}

#[test]
fn each_invoke_site_declares_its_edit_only_when_it_fires() {
    for row in ROWS {
        let fired = site_edits((row.firing)(), row.site);
        let quiet = site_edits((row.idle)(), row.site);

        assert_eq!(fired, owned(row.expected), "{}: firing", row.name);
        assert!(quiet.is_empty(), "{}: idle {quiet:?}", row.name);
    }
}

#[test]
fn the_model_field_is_declared_moved_into_the_url() {
    let edits = site_edits(request(json!({})), EditSite::UrlFieldRelocate);

    assert_eq!(edits, owned(&[(EditKind::Remove, "/model")]));
}

#[test]
fn an_absent_anthropic_version_is_declared_added() {
    let edits = site_edits(request(json!({})), EditSite::RequiredFieldDefault);

    assert_eq!(edits, owned(&[(EditKind::Add, "/anthropic_version")]));
}

#[test]
fn an_untapped_invoke_body_matches_a_tapped_one() {
    let req = request(json!({"stream": true, "cache_control": {"type": "ephemeral"}}));
    let mut tapped_req = req.clone();
    tapped_req.routectl_internal.wire_tap = Some(WireTap::default());

    let untapped = normalize_request(&cfg(), &req).expect("assembles");
    let tapped = normalize_request(&cfg(), &tapped_req).expect("assembles");

    assert_eq!(untapped, tapped);
}

#[test]
fn a_lowering_refused_for_a_breakpoint_rule_declares_no_lowering_edit() {
    let mut req = request(json!({
        "cache_control": {"type": "ephemeral", "ttl": "5m"},
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hi"},
            {"type": "some_future_block", "cache_control": {"type": "ephemeral", "ttl": "1h"}}
        ]}],
    }));
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());

    let result = normalize_request(&cfg(), &req);

    let err = result.expect_err("the lowered arrangement breaks the ttl order");
    assert_eq!(
        err.refusal_reason(),
        Some(routectl_core::RefusalReason::CacheTtlOrder)
    );
    let lowering: Vec<_> = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == EditSite::CacheMarkerLowering)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect();
    assert!(lowering.is_empty(), "refused request declared {lowering:?}");
}

const SCOPE_BETA: &str = "prompt-caching-scope-2026-01-05";

/// An Anthropic-ingress request whose content block marker carries `scope`
/// and an unrelated member, with `withheld` as the router's withheld betas.
fn scoped_request(withheld: &[&str]) -> ChatRequest {
    let mut req = request(json!({
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi",
            "cache_control": {"type": "ephemeral", "scope": "global", "x_future": 1}}]}],
    }));
    req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
    req.routectl_internal.withheld_betas = withheld.iter().map(|f| (*f).to_string()).collect();
    req.anthropic_beta = withheld.iter().map(|f| (*f).to_string()).collect();
    req
}

fn member_drop_count() -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == super::LANE && e.drop_class == "cache_control_members_dropped")
        .map_or(0, |e| e.drop_count)
}

#[test]
fn scope_reaches_the_invoke_wire_when_its_beta_is_not_withheld() {
    let req = scoped_request(&[]);

    let before = member_drop_count();
    let body = normalize_request(&cfg(), &req).expect("assembles");

    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type": "ephemeral", "scope": "global", "x_future": 1})
    );
    assert_eq!(member_drop_count() - before, 0);
    assert!(site_edits(req, EditSite::CacheMarkerMemberStrip).is_empty());
}

#[test]
fn a_withheld_scope_beta_drops_scope_on_invoke_and_keeps_an_unrelated_member() {
    let req = scoped_request(&[SCOPE_BETA]);

    let before = member_drop_count();
    let body = normalize_request(&cfg(), &req).expect("assembles");

    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type": "ephemeral", "x_future": 1})
    );
    assert!(
        body.get("anthropic_beta").is_none(),
        "the beta itself is withheld: {body}"
    );
    assert_eq!(member_drop_count() - before, 1);
    assert_eq!(
        site_edits(req, EditSite::CacheMarkerMemberStrip),
        owned(&[(
            EditKind::Remove,
            "/messages/0/content/0/cache_control/scope"
        )])
    );
}

#[test]
fn an_operator_pinned_scope_beta_keeps_scope_on_invoke() {
    let mut req = scoped_request(&[SCOPE_BETA]);
    req.routectl_internal.operator_betas = vec![SCOPE_BETA.into()];

    let body = normalize_request(&cfg(), &req).expect("assembles");

    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"]["scope"],
        "global"
    );
    assert_eq!(body["anthropic_beta"], json!([SCOPE_BETA]));
}

/// `body` parsed the way the Anthropic ingress parses it: each message's
/// unmodeled members split out first and kept in its `extras`.
fn anthropic_ingress_request(body: &serde_json::Value) -> ChatRequest {
    let mut body = body.clone();
    let extras = body
        .get_mut("messages")
        .and_then(serde_json::Value::as_array_mut)
        .map(|messages| routectl_core::split_message_extras(messages))
        .unwrap_or_default();
    let mut req: ChatRequest =
        serde_json::from_value(body).expect("fixture is a canonical request");
    let mut messages = req.messages.to_vec();
    for (message, extras) in messages.iter_mut().zip(extras) {
        message.extras = extras;
    }
    req.messages = messages.into();
    req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
    req
}

/// An Anthropic-ingress request with `system` (none when null) and
/// `messages` as sent.
fn system_turn_request(system: serde_json::Value, messages: serde_json::Value) -> ChatRequest {
    let mut body = json!({"model": "claude-x", "max_tokens": 1024, "messages": messages});
    if !system.is_null()
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("system".into(), system);
    }
    anthropic_ingress_request(&body)
}

fn system_part_drops() -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == super::LANE && e.drop_class == "system_part_unrepresentable")
        .map_or(0, |e| e.drop_count)
}

/// A system turn with `content` and the `members` beside it, leading a user
/// then an assistant turn: the system prompt run the lift takes.
fn leading_system_turn(
    content: serde_json::Value,
    members: serde_json::Value,
) -> serde_json::Value {
    let mut turn = json!({"role": "system", "content": content});
    if let (Some(turn), Some(members)) = (turn.as_object_mut(), members.as_object()) {
        turn.extend(members.clone());
    }
    json!([
        turn,
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "ok"},
    ])
}

/// user, a system turn with `content` and the `members` beside it, then an
/// assistant turn.
fn around_system_turn(content: serde_json::Value, members: serde_json::Value) -> serde_json::Value {
    let mut turn = json!({"role": "system", "content": content});
    if let (Some(turn), Some(members)) = (turn.as_object_mut(), members.as_object()) {
        turn.extend(members.clone());
    }
    json!([
        {"role": "user", "content": "hi"},
        turn,
        {"role": "assistant", "content": "ok"},
    ])
}

#[test]
fn a_plain_system_turn_beside_a_top_level_system_rides_in_place_undeclared() {
    let rows: [(&str, serde_json::Value, serde_json::Value); 3] = [
        (
            "string turn after a system array",
            json!([{"type": "text", "text": "rules"}]),
            json!("note"),
        ),
        (
            "text parts after a system array",
            json!([{"type": "text", "text": "rules"}]),
            json!([{"type": "text", "text": "note"}]),
        ),
        (
            "string turn after a system string",
            json!("rules"),
            json!("note"),
        ),
    ];
    for (name, system, content) in rows {
        let req = system_turn_request(
            system.clone(),
            around_system_turn(content.clone(), json!({})),
        );

        let body = normalize_request(&cfg(), &req).expect("assembles");
        let lifts = site_edits(req, EditSite::SystemMessageLift);

        assert_eq!(body["system"], system, "{name}");
        assert_eq!(
            body["messages"][1],
            json!({"role": "system", "content": content}),
            "{name}"
        );
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(3), "{name}");
        assert!(lifts.is_empty(), "{name}: {lifts:?}");
    }
}

#[test]
fn a_plain_leading_system_turn_with_no_top_level_system_is_lifted_and_declared() {
    let req = system_turn_request(
        serde_json::Value::Null,
        leading_system_turn(json!("note"), json!({})),
    );

    let body = normalize_request(&cfg(), &req).expect("assembles");
    let lifts = site_edits(req, EditSite::SystemMessageLift);

    assert_eq!(body["system"], json!("note"));
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(2));
    assert_eq!(lifts, owned(&[(EditKind::Remove, "/messages/0")]));
}

#[test]
fn a_later_system_turn_with_no_top_level_system_rides_in_place_undeclared() {
    let req = system_turn_request(
        serde_json::Value::Null,
        around_system_turn(json!("note"), json!({})),
    );

    let body = normalize_request(&cfg(), &req).expect("assembles");
    let lifts = site_edits(req.clone(), EditSite::SystemMessageLift);
    let strips = site_edits(req, EditSite::DialectFieldStrip);

    assert!(body.get("system").is_none(), "{body}");
    assert_eq!(
        body["messages"][1],
        json!({"role": "system", "content": "note"})
    );
    assert!(lifts.is_empty(), "{lifts:?}");
    assert!(strips.is_empty(), "{strips:?}");
}

#[test]
fn an_empty_or_blank_system_turn_is_declared_a_field_strip() {
    let rows: [(&str, serde_json::Value); 3] = [
        ("empty parts", json!([])),
        ("blank string", json!("  ")),
        ("blank text part", json!([{"type": "text", "text": "\n"}])),
    ];
    for (name, content) in rows {
        let req = system_turn_request(
            json!([{"type": "text", "text": "rules"}]),
            around_system_turn(content, json!({})),
        );

        let body = normalize_request(&cfg(), &req).expect("assembles");
        let strips = site_edits(req.clone(), EditSite::DialectFieldStrip);
        let lifts = site_edits(req, EditSite::SystemMessageLift);

        assert_eq!(
            body["system"],
            json!([{"type": "text", "text": "rules"}]),
            "{name}"
        );
        assert_eq!(
            strips,
            owned(&[(EditKind::Remove, "/messages/1")]),
            "{name}"
        );
        assert!(lifts.is_empty(), "{name}: {lifts:?}");
    }
}

#[test]
fn a_lifted_turns_output_config_keeps_its_declaration_and_count_beside_the_whole_turn_edit() {
    let rows: [(&str, serde_json::Value, EditSite); 2] = [
        ("text turn", json!("note"), EditSite::SystemMessageLift),
        ("empty turn", json!([]), EditSite::DialectFieldStrip),
    ];
    for (name, content, whole_turn_site) in rows {
        let req = system_turn_request(
            serde_json::Value::Null,
            leading_system_turn(content, json!({"output_config": {"effort": "medium"}})),
        );

        let before = system_part_drops();
        let whole_turn = site_edits(req.clone(), whole_turn_site);
        let counted = system_part_drops() - before;
        let strips = site_edits(req, EditSite::DialectFieldStrip);

        assert_eq!(counted, 1, "{name}");
        assert!(
            strips.contains(&(EditKind::Remove, "/messages/0/output_config".to_owned())),
            "{name}: {strips:?}"
        );
        assert!(
            whole_turn.contains(&(EditKind::Remove, "/messages/0".to_owned())),
            "{name}: {whole_turn:?}"
        );
    }
}

#[test]
fn a_system_turn_the_lift_cannot_wholly_carry_gets_no_whole_turn_edit() {
    let image = json!({"type": "image", "source": {"type": "base64",
        "media_type": "image/png", "data": "iVBORw0KGgo="}});
    let rows: [(&str, serde_json::Value, u64); 3] = [
        (
            "non-text part",
            json!([{"type": "text", "text": "match this"}, image]),
            1,
        ),
        (
            "cache marker on a text part",
            json!([{"type": "text", "text": "note", "cache_control": {"type": "ephemeral"}}]),
            0,
        ),
        (
            "billing block",
            json!([{"type": "text", "text": "x-anthropic-billing-header: v=1; fp=abc"},
                   {"type": "text", "text": "note"}]),
            0,
        ),
    ];
    for (name, content, expected_count) in rows {
        let req = system_turn_request(
            serde_json::Value::Null,
            leading_system_turn(content, json!({})),
        );

        let before = system_part_drops();
        let lifts = site_edits(req.clone(), EditSite::SystemMessageLift);
        let counted = system_part_drops() - before;
        let strips = site_edits(req, EditSite::DialectFieldStrip);

        assert!(lifts.is_empty(), "{name}: {lifts:?}");
        assert!(
            !strips.contains(&(EditKind::Remove, "/messages/0".to_owned())),
            "{name}: {strips:?}"
        );
        assert_eq!(counted, expected_count, "{name}");
    }
}

const CLAUDE_CODE_BILLING: &str = "x-anthropic-billing-header: cc_version=2.0.0; cc_entrypoint=cli";

/// Claude Code's shape: a billing block leading the system array, and a
/// string system turn carrying `output_config` after the user turn.
fn claude_code_body(turn_content: serde_json::Value) -> serde_json::Value {
    json!({
        "model": "claude-x",
        "max_tokens": 1024,
        "system": [
            {"type": "text", "text": CLAUDE_CODE_BILLING},
            {"type": "text", "text": "You are a coding agent."},
            {"type": "text", "text": "\nWork in the repository."},
        ],
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "context"},
                {"type": "text", "text": "fix the test"},
            ]},
            {"role": "system", "content": turn_content, "output_config": {"effort": "medium"}},
        ],
    })
}

/// pi's shape: empty system turns carrying `output_config` at messages 1
/// and 4.
fn pi_body(last_turn_content: serde_json::Value) -> serde_json::Value {
    let config = json!({"effort": "high"});
    json!({
        "model": "claude-x",
        "max_tokens": 1024,
        "system": [{"type": "text", "text": "You are pi."}],
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "list files"}]},
            {"role": "system", "content": [], "output_config": config},
            {"role": "assistant", "content": [{"type": "text", "text": "done"}]},
            {"role": "user", "content": [{"type": "text", "text": "thanks"}]},
            {"role": "system", "content": last_turn_content, "output_config": config},
        ],
    })
}

/// The Fidelity findings under `/messages` and `/system` of `client` sent
/// over the Invoke lane from the Anthropic ingress.
fn system_and_message_findings(client: &serde_json::Value) -> Vec<String> {
    use routectl_core::wire_check::{LaneClass, diff};

    let mut req = anthropic_ingress_request(client);
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let body = normalize_request(&cfg(), &req).expect("assembles");
    let edits = tap.take_request().edits(Leg::Request).to_vec();
    diff(client, &body, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .map(|finding| finding.path.as_str().to_string())
        .filter(|path| path.starts_with("/messages") || path.starts_with("/system"))
        .collect()
}

#[test]
fn the_claude_code_and_pi_system_turn_shapes_leave_no_system_or_message_findings() {
    let image = json!([{"type": "image", "source": {"type": "base64",
        "media_type": "image/png", "data": "iVBORw0KGgo="}}]);
    let rows: [(&str, serde_json::Value, Vec<&str>); 4] = [
        (
            "claude code",
            claude_code_body(json!("# Environment\nYou run in a sandbox.")),
            vec![],
        ),
        ("pi", pi_body(json!([])), vec![]),
        (
            "claude code turn with an image",
            claude_code_body(image.clone()),
            vec![],
        ),
        ("pi turn with an image", pi_body(image), vec![]),
    ];
    for (name, client, expected) in rows {
        assert_eq!(system_and_message_findings(&client), expected, "{name}");
    }
}

/// A string client `system` beside the system turn `turn_content`.
fn string_system_client(turn_content: serde_json::Value) -> serde_json::Value {
    json!({
        "model": "claude-x",
        "max_tokens": 1024,
        "system": "You are a coding agent.",
        "messages": around_system_turn(turn_content, json!({})),
    })
}

#[test]
fn a_system_turn_beside_a_string_system_rides_in_place_with_no_findings() {
    let image = json!({"type": "image", "source": {"type": "base64",
        "media_type": "image/png", "data": "iVBORw0KGgo="}});
    let rows: [(&str, serde_json::Value); 3] = [
        ("plain text turn", json!("Run the tests.")),
        (
            "text parts",
            json!([{"type": "text", "text": "Run the tests."}]),
        ),
        (
            "a non-text part",
            json!([{"type": "text", "text": "Run the tests."}, image]),
        ),
    ];
    for (name, turn) in rows {
        let client = string_system_client(turn.clone());

        let (body, edits) = fidelity_attempt(&client, |_| {});
        let system_and_messages: Vec<String> = findings(&client, &body, &edits)
            .into_iter()
            .filter(|path| path.starts_with("/messages") || path.starts_with("/system"))
            .collect();

        assert_eq!(body["system"], "You are a coding agent.", "{name}");
        assert_eq!(
            body["messages"][1],
            json!({"role": "system", "content": turn}),
            "{name}"
        );
        assert!(
            of_site(&edits, EditSite::SystemMessageLift).is_empty(),
            "{name}"
        );
        assert!(
            system_and_messages.is_empty(),
            "{name}: {system_and_messages:?}"
        );
    }
}

#[test]
fn a_forwarded_system_turn_the_body_lost_is_reported() {
    let client = string_system_client(json!("Run the tests."));
    let (mut body, edits) = fidelity_attempt(&client, |_| {});

    if let Some(messages) = body["messages"].as_array_mut() {
        messages.remove(1);
    }

    assert!(
        findings(&client, &body, &edits)
            .iter()
            .any(|path| path.starts_with("/messages")),
        "{body}"
    );
}

/// `client` sent from the Anthropic ingress over the Invoke lane on an
/// admitted tap, with `adjust` applied to the parsed request the way the
/// router adjusts it: the body that ships and every edit the seam declared.
fn fidelity_attempt(
    client: &serde_json::Value,
    adjust: impl FnOnce(&mut ChatRequest),
) -> (
    serde_json::Value,
    Vec<routectl_core::wire_check::DeclaredEdit>,
) {
    let mut req = anthropic_ingress_request(client);
    req.routectl_internal.ingress_wire = Some(routectl_core::wire_check::IngressWire {
        dialect: routectl_core::wire_check::IngressDialect::Anthropic,
        client_version: None,
        bytes: bytes::Bytes::from(serde_json::to_vec(client).expect("client body serializes")),
    });
    adjust(&mut req);
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let body = normalize_request(&cfg(), &req).expect("assembles");
    let edits = tap.take_request().edits(Leg::Request).to_vec();
    (body, edits)
}

/// The Fidelity findings of `client` against `body` under `edits`.
fn findings(
    client: &serde_json::Value,
    body: &serde_json::Value,
    edits: &[routectl_core::wire_check::DeclaredEdit],
) -> Vec<String> {
    use routectl_core::wire_check::{LaneClass, diff};

    diff(client, body, LaneClass::Fidelity, edits)
        .findings
        .iter()
        .map(|finding| finding.path.as_str().to_string())
        .collect()
}

fn of_site(
    edits: &[routectl_core::wire_check::DeclaredEdit],
    site: EditSite,
) -> Vec<(EditKind, String)> {
    edits
        .iter()
        .filter(|edit| edit.site() == site)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

/// A client body carrying `body_betas` as its `anthropic_beta` field, absent
/// when `None`.
fn beta_client(body_betas: Option<&[&str]>) -> serde_json::Value {
    let mut client = json!({
        "model": "claude-x",
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
    });
    if let (Some(betas), Some(obj)) = (body_betas, client.as_object_mut()) {
        obj.insert("anthropic_beta".into(), json!(betas));
    }
    client
}

/// A named row: the client body's betas, the canonical beta list the
/// ingress and router composed, the operator pins, whether the body carries
/// a structured-output format, the betas expected on the wire and the
/// declarations expected.
struct BetaRow {
    name: &'static str,
    body: Option<&'static [&'static str]>,
    composed: &'static [&'static str],
    operator: &'static [&'static str],
    with_format: bool,
    wire: Option<&'static [&'static str]>,
    declared: &'static [(EditKind, &'static str)],
}

const BETA_ROWS: &[BetaRow] = &[
    BetaRow {
        name: "header flags fill a body that had no field",
        body: None,
        composed: &["flag-a", "flag-b"],
        operator: &[],
        with_format: false,
        wire: Some(&["flag-a", "flag-b"]),
        declared: &[
            (EditKind::Add, "/anthropic_beta"),
            (EditKind::Add, "/anthropic_beta/0"),
            (EditKind::Add, "/anthropic_beta/1"),
        ],
    },
    BetaRow {
        name: "an operator pin appended after the client's body flag",
        body: Some(&["flag-a"]),
        composed: &["flag-a", "pinned"],
        operator: &["pinned"],
        with_format: false,
        wire: Some(&["flag-a", "pinned"]),
        declared: &[(EditKind::Add, "/anthropic_beta/1")],
    },
    BetaRow {
        name: "a structured-output body adds no flag after the client's body flag",
        body: Some(&["flag-a"]),
        composed: &["flag-a"],
        operator: &[],
        with_format: true,
        wire: Some(&["flag-a"]),
        declared: &[],
    },
    BetaRow {
        name: "idle: the client's body flags ship unchanged",
        body: Some(&["flag-a", "flag-b"]),
        composed: &["flag-a", "flag-b"],
        operator: &[],
        with_format: false,
        wire: Some(&["flag-a", "flag-b"]),
        declared: &[],
    },
    BetaRow {
        name: "idle: no betas anywhere",
        body: None,
        composed: &[],
        operator: &[],
        with_format: false,
        wire: None,
        declared: &[],
    },
];

#[test]
fn the_invoke_body_betas_are_declared_beyond_the_clients_own_field() {
    for row in BETA_ROWS {
        let client = beta_client(row.body);

        let (body, edits) = fidelity_attempt(&client, |req| {
            req.anthropic_beta = row.composed.iter().map(|f| (*f).to_string()).collect();
            req.routectl_internal.operator_betas =
                row.operator.iter().map(|f| (*f).to_string()).collect();
            if row.with_format {
                req.provider_extras = Some(json!({"output_config": {"format": {
                    "type": "json_schema",
                    "schema": {"type": "object", "properties": {},
                        "additionalProperties": false},
                }}}));
            }
        });

        assert_eq!(
            body.get("anthropic_beta"),
            row.wire.map(|w| json!(w)).as_ref(),
            "{}: premise: the wire betas",
            row.name
        );
        assert_eq!(
            of_site(&edits, EditSite::BetaBodyAssembly),
            owned(row.declared),
            "{}",
            row.name
        );
        let beta_findings: Vec<String> = findings(&client, &body, &edits)
            .into_iter()
            .filter(|path| path.starts_with("/anthropic_beta"))
            .collect();
        assert!(beta_findings.is_empty(), "{}: {beta_findings:?}", row.name);
    }
}

#[test]
fn a_client_body_beta_the_withhold_removes_still_reports_missing() {
    let client = beta_client(Some(&["flag-a", "withheld"]));

    let (body, edits) = fidelity_attempt(&client, |req| {
        req.anthropic_beta = vec!["flag-a".into(), "withheld".into()];
        req.routectl_internal.withheld_betas = vec!["withheld".to_string()].into();
    });

    assert_eq!(body["anthropic_beta"], json!(["flag-a"]));
    assert!(of_site(&edits, EditSite::BetaBodyAssembly).is_empty());
    let beta_findings: Vec<String> = findings(&client, &body, &edits)
        .into_iter()
        .filter(|path| path.starts_with("/anthropic_beta"))
        .collect();
    assert_eq!(beta_findings, ["/anthropic_beta/1"]);
}

/// The router's terminal marker, which Invoke lowers onto a block.
fn terminal_marker(req: &mut ChatRequest) {
    req.cache_control = Some(routectl_core::cache_control::CacheControl::ephemeral_5m());
}

fn lowering_edits(client: &serde_json::Value) -> Vec<(EditKind, String)> {
    let (_, edits) = fidelity_attempt(client, terminal_marker);
    of_site(&edits, EditSite::CacheMarkerLowering)
}

/// A named row: the client body and the lowering edits expected.
type LoweringRow = (
    &'static str,
    serde_json::Value,
    &'static [(EditKind, &'static str)],
);

#[test]
fn the_lowered_marker_is_declared_at_the_clients_message_index() {
    let rows: [LoweringRow; 3] = [
        (
            "a lifted system turn shifts the wire index",
            json!({"model": "claude-x", "max_tokens": 1024,
            "system": [{"type": "text", "text": "rules"}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "system", "content": "note"},
                {"role": "user", "content": [{"type": "text", "text": "go"}]},
            ]}),
            &[
                (EditKind::Remove, "/cache_control"),
                (EditKind::Add, "/messages/2/content/0/cache_control"),
            ],
        ),
        (
            "a turn emptied by the replay strip shifts the wire index",
            json!({"model": "claude-x", "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [{"type": "thinking", "thinking": "hm"}]},
                {"role": "user", "content": [{"type": "text", "text": "go"}]},
            ]}),
            &[
                (EditKind::Remove, "/cache_control"),
                (EditKind::Add, "/messages/2/content/0/cache_control"),
            ],
        ),
        (
            "a string turn after a lifted system turn",
            json!({"model": "claude-x", "max_tokens": 1024,
            "messages": [
                {"role": "system", "content": "rules"},
                {"role": "user", "content": "go"},
            ]}),
            &[
                (EditKind::Remove, "/cache_control"),
                (EditKind::Rewrite, "/messages/1/content"),
            ],
        ),
    ];
    for (name, client, expected) in rows {
        assert_eq!(lowering_edits(&client), owned(expected), "{name}");
    }
}

#[test]
fn a_marker_on_a_message_joined_from_several_turns_is_left_undeclared() {
    let client = json!({"model": "claude-x", "max_tokens": 1024,
    "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": null, "tool_calls": [
            {"id": "t1", "type": "function", "function": {"name": "f", "arguments": "{}"}},
            {"id": "t2", "type": "function", "function": {"name": "f", "arguments": "{}"}},
        ]},
        {"role": "tool", "tool_call_id": "t1", "content": "r1"},
        {"role": "tool", "tool_call_id": "t2", "content": "r2"},
    ]});

    let (body, edits) = fidelity_attempt(&client, terminal_marker);

    assert!(
        body["messages"][2]["content"][1]["cache_control"].is_object(),
        "premise: the marker lands on the folded run: {body}"
    );
    assert_eq!(
        of_site(&edits, EditSite::CacheMarkerLowering),
        owned(&[(EditKind::Remove, "/cache_control")])
    );
}

/// The committed Claude Code tools-multiturn capture's client body.
fn claude_code_tools_multiturn() -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../routectl-cli/tests/fixtures/driver/anthropic-api/\
         tools-multiturn-01__claude-code-print__anthropic-api/ingress_request.json",
    );
    let text = std::fs::read_to_string(&path).expect("driver fixture must read");
    serde_json::from_str(&text).expect("driver fixture must parse")
}

/// The capture with a plain system turn inserted before its last turn.
fn with_system_turn_before_last(client: &serde_json::Value) -> serde_json::Value {
    let mut client = client.clone();
    let messages = client["messages"].as_array_mut().expect("messages array");
    let last = messages.len() - 1;
    messages.insert(last, json!({"role": "system", "content": "note"}));
    client
}

fn is_block_marker(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    matches!(
        segments.as_slice(),
        ["", "messages", _, "content", _, "cache_control"]
    )
}

/// The router declares the terminal marker it adds; the seam lowers it.
fn router_terminal_marker() -> routectl_core::wire_check::DeclaredEdit {
    routectl_core::wire_check::DeclaredEdit::new(
        EditSite::CachePlacement,
        "/cache_control",
        EditKind::Add,
    )
    .expect("a concrete pattern")
}

#[test]
fn the_claude_code_tools_multiturn_shape_leaves_no_block_marker_finding() {
    let capture = claude_code_tools_multiturn();
    let rows = [
        ("as captured", capture.clone()),
        (
            "with a lifted system turn",
            with_system_turn_before_last(&capture),
        ),
    ];
    for (name, client) in rows {
        let (body, mut edits) = fidelity_attempt(&client, terminal_marker);
        edits.push(router_terminal_marker());

        let marker_findings: Vec<String> = findings(&client, &body, &edits)
            .into_iter()
            .filter(|path| is_block_marker(path) || path == "/cache_control")
            .collect();

        assert!(
            body.to_string().contains("cache_control"),
            "{name}: premise: the marker ships"
        );
        assert!(marker_findings.is_empty(), "{name}: {marker_findings:?}");
    }
}

#[test]
fn a_second_marker_planted_on_the_wire_is_reported() {
    let client = with_system_turn_before_last(&claude_code_tools_multiturn());
    let (mut body, mut edits) = fidelity_attempt(&client, terminal_marker);
    edits.push(router_terminal_marker());

    body["messages"][0]["content"][0]["cache_control"] = json!({"type": "ephemeral"});
    let marker_findings: Vec<String> = findings(&client, &body, &edits)
        .into_iter()
        .filter(|path| is_block_marker(path))
        .collect();

    assert_eq!(marker_findings, ["/messages/0/content/0/cache_control"]);
}

/// A Responses client's tool and reasoning controls, diffed the way the
/// router diffs a Translation lane, beside an adjacent key the register
/// cannot name.
#[test]
fn the_responses_controls_leave_only_the_undeclared_extra_unconsumed_on_invoke() {
    use routectl_core::wire_check::{LaneClass, diff};

    // Arrange
    let mut req = crate::responses_reasoning::test_support::responses_request(
        "claude-x",
        &json!({"effort": "high", "summary": "auto", "context": "all_turns"}),
        &json!({"parallel_tool_calls": false, "zz unknown": 1}),
    );
    req.tools = with_tool(json!({})).tools;
    let input = req.provider_extras.clone().expect("extras");
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());

    // Act
    let body = normalize_request(&cfg(), &req).expect("assembles");
    let edits = tap.take_request().edits(Leg::Request).to_vec();
    let findings: Vec<String> = diff(&input, &body, LaneClass::Translation, &edits)
        .findings
        .iter()
        .map(|f| f.path.as_str().to_string())
        .collect();

    // Assert -- only the undeclared key remains; effort and the toggle landed.
    assert_eq!(findings, vec!["/*"], "{body}");
    assert_eq!(
        body["tool_choice"]["disable_parallel_tool_use"], true,
        "{body}"
    );
    assert_eq!(body["thinking"]["display"], "summarized", "{body}");
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert_eq!(body["output_config"]["effort"], "high", "{body}");
}

/// Claude Code's trailing system turn keeps the lowered marker off itself:
/// the marker lands on the last block of the user turn before it, the
/// system turn ships as the client wrote it, and every change is declared.
#[test]
fn the_lowered_marker_skips_a_trailing_system_turn() {
    // Arrange
    let client = claude_code_body(json!("# Environment\nYou run in a sandbox."));

    // Act
    let (body, mut edits) = fidelity_attempt(&client, terminal_marker);
    edits.push(router_terminal_marker());

    // Assert
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [
                {"type": "text", "text": "context"},
                {"type": "text", "text": "fix the test",
                 "cache_control": {"type": "ephemeral", "ttl": "5m"}},
            ]},
            client["messages"][1].clone(),
        ]),
        "{body}"
    );
    assert_eq!(
        of_site(&edits, EditSite::CacheMarkerLowering),
        owned(&[
            (EditKind::Remove, "/cache_control"),
            (EditKind::Add, "/messages/0/content/1/cache_control"),
        ])
    );
    assert_eq!(findings(&client, &body, &edits), Vec::<String>::new());
}

/// With only system turns to host it, the lowered marker has no target: it
/// is dropped, declared removed, and the system turn ships unchanged.
#[test]
fn a_marker_with_only_a_system_turn_to_host_it_is_dropped_and_declared() {
    // Arrange
    let client = json!({"model": "claude-x", "max_tokens": 1024,
    "messages": [
        {"role": "assistant", "content": [{"type": "thinking", "thinking": "hm",
                                           "signature": "sig"}]},
        {"role": "system", "content": "note"},
    ]});

    // Act
    let (body, edits) = fidelity_attempt(&client, terminal_marker);

    // Assert
    assert!(!body.to_string().contains("cache_control"), "{body}");
    assert_eq!(
        body["messages"].as_array().and_then(|m| m.last()),
        Some(&json!({"role": "system", "content": "note"})),
        "{body}"
    );
    assert_eq!(
        of_site(&edits, EditSite::CacheMarkerLowering),
        owned(&[(EditKind::Remove, "/cache_control")])
    );
}
