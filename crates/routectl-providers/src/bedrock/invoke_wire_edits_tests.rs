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
];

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

/// A named row: the client `system`, the system turn's content, and the
/// lift edits expected.
type LiftRow = (
    &'static str,
    serde_json::Value,
    serde_json::Value,
    &'static [(EditKind, &'static str)],
);

#[test]
fn a_plain_system_turn_is_lifted_into_the_invoke_system_and_declared() {
    let rows: [LiftRow; 4] = [
        (
            "string turn after a system array",
            json!([{"type": "text", "text": "rules"}]),
            json!("note"),
            &[
                (EditKind::Remove, "/messages/1"),
                (EditKind::Add, "/system/1"),
            ],
        ),
        (
            "text parts after a system array",
            json!([{"type": "text", "text": "rules"}]),
            json!([{"type": "text", "text": "note"}, {"type": "text", "text": " "}]),
            &[
                (EditKind::Remove, "/messages/1"),
                (EditKind::Add, "/system/1"),
            ],
        ),
        (
            "string turn after a system string",
            json!("rules"),
            json!("note"),
            &[(EditKind::Remove, "/messages/1")],
        ),
        (
            "string turn with no system",
            serde_json::Value::Null,
            json!("note"),
            &[(EditKind::Remove, "/messages/1")],
        ),
    ];
    for (name, system, content, expected) in rows {
        let req = system_turn_request(system, around_system_turn(content, json!({})));

        let body = normalize_request(&cfg(), &req).expect("assembles");
        let lifts = site_edits(req, EditSite::SystemMessageLift);

        assert!(body.to_string().contains("note"), "{name}: {body}");
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(2), "{name}");
        assert_eq!(lifts, owned(expected), "{name}");
    }
}

#[test]
fn an_empty_or_blank_lifted_system_turn_is_declared_a_field_strip() {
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
fn an_output_config_member_keeps_its_declaration_and_count_beside_the_whole_turn_edit() {
    let rows: [(&str, serde_json::Value, EditSite); 2] = [
        ("text turn", json!("note"), EditSite::SystemMessageLift),
        ("empty turn", json!([]), EditSite::DialectFieldStrip),
    ];
    for (name, content, whole_turn_site) in rows {
        let req = system_turn_request(
            json!([{"type": "text", "text": "rules"}]),
            around_system_turn(content, json!({"output_config": {"effort": "medium"}})),
        );

        let before = system_part_drops();
        let whole_turn = site_edits(req.clone(), whole_turn_site);
        let counted = system_part_drops() - before;
        let strips = site_edits(req, EditSite::DialectFieldStrip);

        assert_eq!(counted, 1, "{name}");
        assert!(
            strips.contains(&(EditKind::Remove, "/messages/1/output_config".to_owned())),
            "{name}: {strips:?}"
        );
        assert!(
            whole_turn.contains(&(EditKind::Remove, "/messages/1".to_owned())),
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
            json!([{"type": "text", "text": "rules"}]),
            around_system_turn(content, json!({})),
        );

        let before = system_part_drops();
        let lifts = site_edits(req.clone(), EditSite::SystemMessageLift);
        let counted = system_part_drops() - before;
        let strips = site_edits(req, EditSite::DialectFieldStrip);

        assert_eq!(lifts, owned(&[(EditKind::Add, "/system/1")]), "{name}");
        assert!(
            !strips.contains(&(EditKind::Remove, "/messages/1".to_owned())),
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
            vec!["/messages/1"],
        ),
        ("pi turn with an image", pi_body(image), vec!["/messages/4"]),
    ];
    for (name, client, expected) in rows {
        assert_eq!(system_and_message_findings(&client), expected, "{name}");
    }
}
