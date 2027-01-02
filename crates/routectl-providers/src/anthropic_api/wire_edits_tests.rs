//! Each body edit the anthropic-api assembly and cloak make is declared on
//! the attempt's wire tap at the site that makes it, with the pointer the
//! edit shows at in the sent body. One row per site: with the transform
//! firing the tap holds that site's declaration; with it idle, none of that
//! site's.

use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, Leg, WireTap};
use routectl_core::{
    AnthropicThinking, ChatRequest, ContentPart, KnownContentPart, Message, ThinkingObject,
};
use serde_json::{Value, json};

use super::super::cloak::{ClaudeCodeIdentity, CloakConfig, cloak_oauth_egress};
use super::super::request;

fn tapped(mut req: ChatRequest) -> (ChatRequest, WireTap) {
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

fn request_from(body: Value) -> ChatRequest {
    serde_json::from_value(body).expect("fixture is a canonical request")
}

/// [`request_from`] as the Anthropic ingress leaves it: its system turns
/// ride where the client put them.
fn anthropic_ingress_from(body: Value) -> ChatRequest {
    let mut req = request_from(body);
    req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
    req
}

fn user_turn() -> Value {
    json!({"role": "user", "content": "hi"})
}

fn base(extra: Value) -> ChatRequest {
    let mut body = json!({"model": "claude-x", "max_tokens": 4096, "messages": [user_turn()]});
    if let (Some(obj), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        obj.extend(extra.clone());
    }
    request_from(body)
}

/// Assemble the Anthropic body through the shared normalizer with a tap.
fn assemble(req: ChatRequest) -> (Value, Vec<DeclaredEdit>) {
    assemble_on_lane(req, true)
}

/// [`assemble`] with the lane's `forward_system_turns` stated.
fn assemble_on_lane(req: ChatRequest, forward_system_turns: bool) -> (Value, Vec<DeclaredEdit>) {
    let (req, tap) = tapped(req);
    let body = request::normalize(
        "wire-edits-test",
        &req,
        false,
        None,
        true,
        forward_system_turns,
        false,
    )
    .expect("fixture assembles");
    (body, tap.take_request().edits(Leg::Request).to_vec())
}

fn edits_of(edits: &[DeclaredEdit], site: EditSite) -> Vec<(EditKind, String)> {
    edits
        .iter()
        .filter(|edit| edit.site() == site)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

fn adaptive(effort: &str) -> Value {
    json!({"reasoning": {"effort": effort}})
}

fn thinking_part(signature: Option<&str>) -> Value {
    let mut part = json!({"type": "thinking", "thinking": "mull"});
    if let Some(sig) = signature
        && let Some(obj) = part.as_object_mut()
    {
        obj.insert("signature".into(), json!(sig));
    }
    part
}

fn with_assistant_parts(parts: Value) -> ChatRequest {
    let mut req = base(json!({}));
    let assistant: Message = serde_json::from_value(json!({
        "role": "assistant",
        "content": parts,
    }))
    .expect("assistant turn");
    let mut messages: Vec<Message> = req.messages.to_vec();
    messages.push(assistant);
    messages.push(serde_json::from_value(user_turn()).expect("user turn"));
    req.messages = messages.into();
    req
}

/// An assistant turn carrying a text block then one `tool_use` block per
/// id, answered by one `tool_result` block per id.
/// A `redacted_thinking` block carrying a routectl envelope around an
/// artifact another lane minted.
fn foreign_envelope_part() -> Value {
    let data = routectl_core::reasoning_envelope::wrap(
        routectl_core::CODEX_OAUTH,
        Some("rs_1"),
        "rsn_artifact",
    );
    json!({"type": "redacted_thinking", "data": data})
}

fn tool_use_exchange(ids: &[&str]) -> ChatRequest {
    let uses: Vec<Value> = ids
        .iter()
        .map(|id| json!({"type": "tool_use", "id": id, "name": "f", "input": {}}))
        .collect();
    let results: Vec<Value> = ids
        .iter()
        .map(|id| json!({"type": "tool_result", "tool_use_id": id, "content": "ok"}))
        .collect();
    let mut parts = vec![json!({"type": "text", "text": "calling"})];
    parts.extend(uses);
    let mut req = with_assistant_parts(Value::Array(parts));
    let mut messages: Vec<Message> = req.messages.to_vec();
    if let Some(last) = messages.last_mut() {
        *last = serde_json::from_value(json!({"role": "user", "content": results}))
            .expect("tool result turn");
    }
    req.messages = messages.into();
    req
}

struct AssemblyRow {
    name: &'static str,
    site: EditSite,
    firing: fn() -> ChatRequest,
    idle: fn() -> ChatRequest,
    expected: &'static [(EditKind, &'static str)],
}

const ASSEMBLY_ROWS: &[AssemblyRow] = &[
    AssemblyRow {
        name: "thinking strip when tool_choice forces tool use",
        site: EditSite::ThinkingStripForcedToolUse,
        firing: || {
            base(json!({
                "reasoning": {"effort": "high"},
                "tools": [{"name": "f", "input_schema": {"type": "object"}}],
                "tool_choice": {"type": "tool", "name": "f"},
            }))
        },
        idle: || {
            base(json!({
                "reasoning": {"effort": "high"},
                "tools": [{"name": "f", "input_schema": {"type": "object"}}],
                "tool_choice": {"type": "auto"},
            }))
        },
        expected: &[(EditKind::Remove, "/thinking")],
    },
    AssemblyRow {
        name: "thinking clamp pins temperature",
        site: EditSite::ThinkingSamplingClamp,
        firing: || base(json!({"temperature": 0.3, "reasoning": {"effort": "high"}})),
        idle: || base(json!({"temperature": 0.3})),
        expected: &[(EditKind::Rewrite, "/temperature")],
    },
    AssemblyRow {
        name: "thinking clamp drops top_p and adds no temperature",
        site: EditSite::ThinkingSamplingClamp,
        firing: || base(json!({"top_p": 0.9, "reasoning": {"effort": "high"}})),
        idle: || base(json!({"top_p": 0.9})),
        expected: &[(EditKind::Remove, "/top_p")],
    },
    AssemblyRow {
        name: "effort injected beside adaptive thinking",
        site: EditSite::EffortInjection,
        firing: || {
            let mut req = base(adaptive("high"));
            req.routectl_internal.anthropic_thinking = AnthropicThinking::Sent(
                ThinkingObject::from_client(json!({"type": "adaptive"})).expect("object"),
            );
            req
        },
        idle: || base(json!({})),
        expected: &[(EditKind::Add, "/output_config")],
    },
    AssemblyRow {
        name: "tool-use and tool-result ids rewritten to the wire charset",
        site: EditSite::ToolIdSanitize,
        firing: || tool_use_exchange(&["call_a1", "call.a:1"]),
        idle: || tool_use_exchange(&["call_a1", "call_b2"]),
        expected: &[
            (EditKind::Rewrite, "/messages/1/content/2/id"),
            (EditKind::Rewrite, "/messages/2/content/1/tool_use_id"),
        ],
    },
    AssemblyRow {
        name: "unsigned thinking block stripped",
        site: EditSite::SignatureStrip,
        firing: || {
            with_assistant_parts(json!([thinking_part(None), {"type": "text", "text": "a"}]))
        },
        idle: || with_assistant_parts(json!([{"type": "text", "text": "a"}])),
        expected: &[(EditKind::Remove, "/messages/1/content/0")],
    },
    AssemblyRow {
        name: "foreign reasoning envelope omitted beside text",
        site: EditSite::HistoryReasoningStrip,
        firing: || {
            with_assistant_parts(json!([foreign_envelope_part(), {"type": "text", "text": "a"}]))
        },
        idle: || with_assistant_parts(json!([{"type": "text", "text": "a"}])),
        expected: &[(EditKind::Remove, "/messages/1/content/0")],
    },
    AssemblyRow {
        name: "assistant turn emptied by an omitted envelope dropped",
        site: EditSite::HistoryReasoningStrip,
        firing: || with_assistant_parts(json!([foreign_envelope_part()])),
        idle: || with_assistant_parts(json!([{"type": "text", "text": "a"}])),
        expected: &[
            (EditKind::Remove, "/messages/1/content/0"),
            (EditKind::Remove, "/messages/1"),
        ],
    },
    AssemblyRow {
        name: "hosted tool withheld at its concrete index",
        site: EditSite::HostedToolWithhold,
        firing: || {
            base(json!({"tools": [
                {"name": "f", "input_schema": {"type": "object"}},
                {"type": "mcp", "server_label": "s", "server_url": "https://example.com"},
            ]}))
        },
        idle: || base(json!({"tools": [{"name": "f", "input_schema": {"type": "object"}}]})),
        expected: &[(EditKind::Remove, "/tools/1")],
    },
    AssemblyRow {
        name: "client billing block withheld from system",
        site: EditSite::ClientFingerprintStrip,
        firing: || {
            base(json!({"system": [
                {"type": "text", "text": "x-anthropic-billing-header: cc_version=1; cch=abcde;"},
                {"type": "text", "text": "rules"},
            ]}))
        },
        idle: || base(json!({"system": [{"type": "text", "text": "rules"}]})),
        expected: &[(EditKind::Remove, "/system/0")],
    },
    AssemblyRow {
        name: "empty forwarded system turn dropped",
        site: EditSite::DialectFieldStrip,
        firing: || {
            request_from(json!({"model": "claude-x", "max_tokens": 16,
                "system": "rules",
                "messages": [user_turn(), {"role": "system", "content": ""},
                             {"role": "assistant", "content": "ok"}, user_turn()]}))
        },
        idle: || {
            request_from(json!({"model": "claude-x", "max_tokens": 16,
                "system": "rules",
                "messages": [user_turn(), {"role": "assistant", "content": "ok"}, user_turn()]}))
        },
        expected: &[(EditKind::Remove, "/messages/1")],
    },
    AssemblyRow {
        name: "same-role turns joined across a dropped system turn",
        site: EditSite::DialectFieldStrip,
        firing: || {
            anthropic_ingress_from(json!({"model": "claude-x", "max_tokens": 16,
                "system": "rules",
                "messages": [user_turn(), {"role": "system", "content": ""}, user_turn()]}))
        },
        idle: || {
            anthropic_ingress_from(json!({"model": "claude-x", "max_tokens": 16,
                "system": "rules",
                "messages": [user_turn(), {"role": "system", "content": "keep"}, user_turn()]}))
        },
        expected: &[
            (EditKind::Remove, "/messages/1"),
            (EditKind::Rewrite, "/messages/0/content"),
            (EditKind::Remove, "/messages/2"),
        ],
    },
    AssemblyRow {
        name: "billing-only forwarded system turn dropped",
        site: EditSite::ClientFingerprintStrip,
        firing: || {
            request_from(json!({"model": "claude-x", "max_tokens": 16,
                "system": "rules",
                "messages": [user_turn(),
                    {"role": "system",
                     "content": "x-anthropic-billing-header: cc_version=1; cch=abcde;"},
                    {"role": "assistant", "content": "ok"}, user_turn()]}))
        },
        idle: || {
            request_from(json!({"model": "claude-x", "max_tokens": 16,
                "system": "rules",
                "messages": [user_turn(), {"role": "system", "content": "keep"},
                             {"role": "assistant", "content": "ok"}, user_turn()]}))
        },
        expected: &[(EditKind::Remove, "/messages/1")],
    },
    AssemblyRow {
        name: "output schema additionalProperties injected at each object's depth",
        site: EditSite::RequiredFieldDefault,
        firing: || {
            base(json!({"provider_extras": {"output_config": {"format": {
                "type": "json_schema", "schema": {
                "type": "object",
                "properties": {"inner": {"type": "object", "properties": {}}}}}}}}))
        },
        idle: || {
            base(json!({"provider_extras": {"output_config": {"format": {
                "type": "json_schema", "schema": {
                "type": "object", "additionalProperties": false,
                "properties": {"inner": {"type": "object", "properties": {},
                                         "additionalProperties": false}}}}}}}))
        },
        expected: &[
            (
                EditKind::Add,
                "/output_config/format/schema/additionalProperties",
            ),
            (
                EditKind::Add,
                "/output_config/format/schema/properties/*/additionalProperties",
            ),
        ],
    },
    AssemblyRow {
        name: "omitted max_tokens filled with the default ceiling",
        site: EditSite::RequiredFieldDefault,
        firing: || request_from(json!({"model": "claude-x", "messages": [user_turn()]})),
        idle: || base(json!({})),
        expected: &[(EditKind::Add, "/max_tokens")],
    },
    AssemblyRow {
        name: "bool parallel_tool_calls projected onto the tool choice",
        site: EditSite::ParallelToolCallsProjection,
        firing: || with_tool(json!({"parallel_tool_calls": false})),
        idle: || with_tool(json!({"parallel_tool_calls": "no"})),
        expected: &[(EditKind::Remove, "/parallel_tool_calls")],
    },
    AssemblyRow {
        name: "bool parallel_tool_calls true is Anthropic's default",
        site: EditSite::ParallelToolCallsProjection,
        firing: || with_tool(json!({"parallel_tool_calls": true})),
        idle: || with_tool(json!({})),
        expected: &[(EditKind::Remove, "/parallel_tool_calls")],
    },
];

/// One function tool and `extras` as the client's swept members.
fn with_tool(extras: Value) -> ChatRequest {
    let mut req = base(json!({"tools": [{"type": "function", "function": {
        "name": "lookup", "parameters": {"type": "object"}}}]}));
    req.provider_extras = Some(extras);
    req
}

#[test]
fn each_assembly_site_declares_its_edit_only_when_it_fires() {
    for row in ASSEMBLY_ROWS {
        let (_, fired) = assemble((row.firing)());
        let (_, idle) = assemble((row.idle)());

        let want: Vec<(EditKind, String)> = row
            .expected
            .iter()
            .map(|(kind, path)| (*kind, (*path).to_string()))
            .collect();
        assert_eq!(edits_of(&fired, row.site), want, "{}: firing", row.name);
        assert!(edits_of(&idle, row.site).is_empty(), "{}: idle", row.name);
    }
}

#[test]
fn the_hosted_tool_withhold_never_declares_the_tools_container() {
    let req = base(json!({"tools": [
        {"type": "mcp", "server_label": "a", "server_url": "https://example.com"},
        {"name": "f", "input_schema": {"type": "object"}},
        {"type": "mcp", "server_label": "b", "server_url": "https://example.com"},
    ]}));

    let (_, edits) = assemble(req);

    assert_eq!(
        edits_of(&edits, EditSite::HostedToolWithhold),
        [
            (EditKind::Remove, "/tools/0".to_string()),
            (EditKind::Remove, "/tools/2".to_string()),
        ]
    );
}

#[test]
fn an_untapped_assembly_produces_the_same_body() {
    let req = base(json!({
        "temperature": 0.3,
        "reasoning": {"effort": "high"},
        "tools": [{"name": "f", "input_schema": {"type": "object"}}],
        "tool_choice": {"type": "any"},
    }));

    let untapped = request::normalize("wire-edits-test", &req, false, None, true, true, false)
        .expect("assembles");
    let (tapped_body, _) = assemble(req);

    assert_eq!(untapped, tapped_body);
}

fn identity() -> ClaudeCodeIdentity {
    ClaudeCodeIdentity {
        session_id: "sess".into(),
        device_id: "d".repeat(64),
        account_uuid: "11111111-2222-3333-4444-555555555555".into(),
    }
}

fn cloak(body: &mut Value, req: &ChatRequest, is_non_cc: bool, config: &CloakConfig) {
    cloak_oauth_egress(body, req, &identity(), is_non_cc, config, None).expect("cloak applies");
}

fn cloak_edits(mut body: Value, is_non_cc: bool, config: &CloakConfig) -> Vec<(EditKind, String)> {
    let (req, tap) = tapped(ChatRequest::default());
    cloak(&mut body, &req, is_non_cc, config);
    edits_of(tap.take_request().edits(Leg::Request), EditSite::Cloak)
}

/// A `system` block holding an identity line, so a genuine client's body
/// gets none added.
fn line_block() -> Value {
    json!({"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude."})
}

fn owned(rows: &[(EditKind, &str)]) -> Vec<(EditKind, String)> {
    rows.iter()
        .map(|(kind, path)| (*kind, (*path).to_string()))
        .collect()
}

#[test]
fn the_cloak_billing_strip_declares_the_concrete_block() {
    let firing = json!({
        "system": [{"type": "text", "text": "x-anthropic-billing-header: v=1;"}, line_block()],
        "messages": [user_turn()],
    });
    let idle = json!({"system": [line_block()], "messages": [user_turn()]});

    let fired = cloak_edits(firing, false, &CloakConfig::default());
    let quiet = cloak_edits(idle, false, &CloakConfig::default());

    assert_eq!(fired, owned(&[(EditKind::Remove, "/system/0")]));
    assert!(quiet.is_empty(), "{quiet:?}");
}

#[test]
fn the_cloak_relocation_declares_the_system_swap_and_the_landing() {
    let body = json!({
        "system": [{"type": "text", "text": "rules"}],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
    });

    let edits = cloak_edits(body, true, &CloakConfig::default());

    assert_eq!(
        edits,
        owned(&[
            (EditKind::Remove, "/system/0"),
            (EditKind::Add, "/system/0"),
            (EditKind::Add, "/messages/0/content/0"),
            (EditKind::Add, "/metadata"),
        ])
    );
}

#[test]
fn the_cloak_relocation_is_silent_for_a_genuine_client() {
    let body = json!({
        "system": [line_block(), {"type": "text", "text": "rules"}],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
    });

    assert!(cloak_edits(body, false, &CloakConfig::default()).is_empty());
}

#[test]
fn the_cloak_user_id_mint_declares_only_a_minted_value() {
    let fresh = json!({"metadata": {}, "messages": [user_turn()]});
    let set = json!({"metadata": {"user_id": "caller"}, "messages": [user_turn()]});
    let line = (EditKind::Add, "/system/0");

    assert_eq!(
        cloak_edits(fresh, true, &CloakConfig::default()),
        owned(&[line, (EditKind::Add, "/metadata/*")])
    );
    assert_eq!(
        cloak_edits(set, true, &CloakConfig::default()),
        owned(&[line])
    );
}

#[test]
fn the_cloak_tool_rename_declares_each_renamed_name() {
    let firing = json!({
        "tools": [{"name": "mcp__kept"}, {"name": "renamed"}, {"name": "mcp_renamed"}],
        "tool_choice": {"type": "tool", "name": "renamed"},
        "system": [line_block()],
        "messages": [user_turn()],
    });
    let idle = json!({
        "tools": [{"name": "mcp__kept"}],
        "system": [line_block()],
        "messages": [user_turn()],
    });

    let fired = cloak_edits(firing, false, &CloakConfig::default());
    let quiet = cloak_edits(idle, false, &CloakConfig::default());

    assert_eq!(
        fired,
        owned(&[
            (EditKind::Rewrite, "/tools/1/name"),
            (EditKind::Rewrite, "/tools/2/name"),
            (EditKind::Rewrite, "/tool_choice/name"),
            (EditKind::Rewrite, "/messages/*/content/*/name"),
            (EditKind::Rewrite, "/messages/*/content/*/tool_name"),
            (
                EditKind::Rewrite,
                "/messages/*/content/*/content/*/tool_name"
            ),
        ])
    );
    assert!(quiet.is_empty(), "{quiet:?}");
}

#[test]
fn the_cloak_tool_sort_declares_each_moved_position() {
    let firing = json!({
        "tools": [{"name": "mcp__b"}, {"name": "mcp__a"}, {"name": "mcp__c"}],
        "messages": [user_turn()],
    });
    let idle = json!({
        "tools": [{"name": "mcp__a"}, {"name": "mcp__b"}],
        "messages": [user_turn()],
    });

    let fired = cloak_edits(firing, true, &CloakConfig::default());
    let quiet = cloak_edits(idle, true, &CloakConfig::default());

    let relocations: Vec<_> = fired
        .into_iter()
        .filter(|(kind, _)| *kind == EditKind::Relocate)
        .collect();
    assert_eq!(
        relocations,
        owned(&[
            (EditKind::Relocate, "/tools/0"),
            (EditKind::Relocate, "/tools/1")
        ])
    );
    assert!(
        !quiet.iter().any(|(kind, _)| *kind == EditKind::Relocate),
        "{quiet:?}"
    );
}

#[test]
fn an_untapped_cloak_declares_nothing_and_changes_nothing_extra() {
    let body = json!({
        "system": [{"type": "text", "text": "rules"}],
        "tools": [{"name": "b"}, {"name": "a"}],
        "messages": [{"role": "user", "content": "hi"}],
    });
    let mut untapped = body.clone();
    let mut with_tap = body;
    let (tapped_req, _tap) = tapped(ChatRequest::default());

    cloak(
        &mut untapped,
        &ChatRequest::default(),
        true,
        &CloakConfig::default(),
    );
    cloak(&mut with_tap, &tapped_req, true, &CloakConfig::default());

    let strip_user_id = |mut v: Value| {
        if let Some(metadata) = v.get_mut("metadata").and_then(Value::as_object_mut) {
            metadata.remove("user_id");
        }
        v
    };
    assert_eq!(strip_user_id(untapped), strip_user_id(with_tap));
}

#[test]
fn a_refused_pattern_is_dropped_without_failing() {
    let tap = WireTap::default();

    super::declare(Some(&tap), EditSite::Cloak, "/tools", EditKind::Remove);

    assert!(tap.take_request().edits(Leg::Request).is_empty());
}

#[test]
fn the_part_predicate_marks_only_unsigned_thinking() {
    let unsigned = ContentPart::Known(KnownContentPart::Thinking {
        thinking: "t".into(),
        signature: None,
        extras: serde_json::Map::new(),
    });
    let tap = WireTap::default();

    super::declare_unsigned_thinking_strip(Some(&tap), 3, &[unsigned], |_| true);

    assert_eq!(
        edits_of(
            tap.take_request().edits(Leg::Request),
            EditSite::SignatureStrip
        ),
        owned(&[(EditKind::Remove, "/messages/3/content/0")])
    );
}

/// A key planted into the sent schema: the pointer of its parent object
/// and the key.
type Planted = Option<(&'static str, &'static str)>;

/// The client's `output_config` beside the one the assembly sent, with the
/// `extra` key planted in the sent copy, diffed under the assembly's
/// declarations.
fn schema_findings(extra: Planted) -> Vec<String> {
    use routectl_core::wire_check::{LaneClass, diff};

    let client = json!({"format": {"type": "json_schema", "schema": {
        "type": "object",
        "properties": {"inner": {"type": "object", "properties": {}}}}}});
    let (body, edits) = assemble(base(json!({"provider_extras": {"output_config": client}})));
    let mut sent = json!({"output_config": body["output_config"].clone()});
    if let Some((parent, key)) = extra
        && let Some(obj) = sent.pointer_mut(parent).and_then(Value::as_object_mut)
    {
        obj.insert(key.to_string(), json!(true));
    }
    let input = json!({"output_config": client});

    diff(&input, &sent, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .map(|finding| finding.path.as_str().to_string())
        .collect()
}

#[test]
fn only_the_injected_schema_keys_are_explained() {
    let schema = "/output_config/format/schema";
    let inner = "/output_config/format/schema/properties/inner";
    let rows: [(&str, Planted, Vec<&str>); 5] = [
        ("injections alone", None, vec![]),
        (
            "unknown key beside the root injection",
            Some((schema, "x_vendor")),
            vec!["/output_config/format/schema/*"],
        ),
        (
            "keyword beside the root injection",
            Some((schema, "minProperties")),
            vec!["/output_config/format/schema/minProperties"],
        ),
        (
            "keyword beside a nested injection",
            Some((inner, "unevaluatedProperties")),
            vec!["/output_config/format/schema/properties/*/unevaluatedProperties"],
        ),
        (
            "property literally named additionalProperties",
            Some((
                "/output_config/format/schema/properties/inner/properties",
                "additionalProperties",
            )),
            vec!["/output_config/format/schema/properties/*/properties/*"],
        ),
    ];

    for (name, extra, expected) in rows {
        assert_eq!(schema_findings(extra), expected, "row {name}");
    }
}

/// `call.1` in its wire-charset form.
const SANITIZED_CALL_1: &str = "esc_call_2e1";

#[test]
fn tool_use_id_sanitized_and_declared_off_assistant_turns() {
    let req = request_from(json!({"model": "claude-x", "max_tokens": 16, "messages": [
        {"role": "user", "content": [
            {"type": "text", "text": "replayed"},
            {"type": "tool_use", "id": "call.1", "name": "f", "input": {}},
        ]},
    ]}));

    let (body, edits) = assemble(req);

    assert_eq!(body["messages"][0]["content"][1]["type"], "tool_use");
    assert_eq!(body["messages"][0]["content"][1]["id"], SANITIZED_CALL_1);
    assert_eq!(
        edits_of(&edits, EditSite::ToolIdSanitize),
        owned(&[(EditKind::Rewrite, "/messages/0/content/1/id")])
    );
}

/// A system turn carrying a `tool_result` part, between two user turns,
/// under a canonical `system` so the lane decides whether it rides in place.
fn system_turn_with_tool_result() -> ChatRequest {
    request_from(
        json!({"model": "claude-x", "max_tokens": 16, "system": "rules",
        "messages": [
            user_turn(),
            {"role": "system", "content": [
                {"type": "text", "text": "note"},
                {"type": "tool_result", "tool_use_id": "call.1", "content": "ok"},
            ]},
            {"role": "assistant", "content": "ok"},
            user_turn(),
        ]}),
    )
}

/// A later turn carrying a `tool_result` part before a user turn fits no
/// user message slot and is lifted, so none of its ids reaches the wire and
/// no id rewrite is declared for it.
#[test]
fn a_later_turn_lifted_before_a_user_turn_declares_no_tool_id_rewrite() {
    let client = json!({"model": "claude-x", "max_tokens": 16, "messages": [
        user_turn(),
        {"role": "assistant", "content": "ok"},
        {"role": "system", "content": [
            {"type": "text", "text": "note"},
            {"type": "tool_result", "tool_use_id": "call.1", "content": "ok"},
        ]},
        user_turn(),
    ]});

    let (body, edits) = assemble(request_from(client));

    assert_eq!(body["system"], json!("note"), "{body}");
    assert!(!body.to_string().contains("call"), "{body}");
    assert!(edits_of(&edits, EditSite::ToolIdSanitize).is_empty());
}

#[test]
fn forwarded_system_turn_tool_result_id_rewrite_is_declared() {
    let (forwarded, forward_edits) = assemble_on_lane(system_turn_with_tool_result(), true);
    let (lifted, lift_edits) = assemble_on_lane(system_turn_with_tool_result(), false);

    assert_eq!(forwarded["messages"][1]["role"], "system");
    assert_eq!(
        forwarded["messages"][1]["content"][1]["tool_use_id"],
        SANITIZED_CALL_1
    );
    assert_eq!(
        edits_of(&forward_edits, EditSite::ToolIdSanitize),
        owned(&[(EditKind::Rewrite, "/messages/1/content/1/tool_use_id")])
    );
    assert!(
        lifted["messages"]
            .as_array()
            .is_some_and(|turns| turns.iter().all(|turn| turn["role"] != "system")),
        "the lift keeps system turns off the wire: {lifted}"
    );
    assert!(edits_of(&lift_edits, EditSite::ToolIdSanitize).is_empty());
}

// ---------------------------------------------------------------------------
// The Responses tool and reasoning controls under the Translation diff
// ---------------------------------------------------------------------------

/// The two sites this lane declares a Responses client's controls under.
fn is_control_declaration(edit: &DeclaredEdit) -> bool {
    matches!(
        (edit.site(), edit.path()),
        (
            EditSite::ParallelToolCallsProjection,
            "/parallel_tool_calls"
        ) | (EditSite::ManagedExtrasStrip, "/reasoning")
    )
}

/// A Responses client's request carrying `reasoning` effort, summary and context beside
/// `extras`, the diff the router runs over its extras (with the control
/// declarations, or without them when `keep_controls` is false), and the body.
fn translation_findings(extras: Value, keep_controls: bool) -> (Vec<String>, Value) {
    use routectl_core::wire_check::{LaneClass, diff};

    let mut req = crate::responses_reasoning::test_support::responses_request(
        "claude-x",
        &json!({"effort": "high", "summary": "auto", "context": "all_turns"}),
        &extras,
    );
    req.tools = with_tool(json!({})).tools;
    let input = req.provider_extras.clone().expect("extras");
    let (body, mut edits) = assemble(req);
    if !keep_controls {
        edits.retain(|edit| !is_control_declaration(edit));
    }
    let findings = diff(&input, &body, LaneClass::Translation, &edits)
        .findings
        .iter()
        .map(|finding| finding.path.as_str().to_string())
        .collect();
    (findings, body)
}

#[test]
fn the_responses_tool_and_reasoning_controls_leave_no_unconsumed_extra() {
    // Arrange / Act
    let (findings, body) = translation_findings(json!({"parallel_tool_calls": false}), true);
    let (undeclared, _) = translation_findings(json!({"parallel_tool_calls": false}), false);

    // Assert -- nothing unconsumed, the toggle projected, effort translated;
    // without the two declarations the same body reports both keys.
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(undeclared, vec!["/parallel_tool_calls", "/reasoning"]);
    assert_eq!(
        body["tool_choice"]["disable_parallel_tool_use"], true,
        "{body}"
    );
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert_eq!(body["output_config"]["effort"], "high", "{body}");
    assert_eq!(body["thinking"]["display"], "summarized", "{body}");
}

#[test]
fn an_adjacent_undeclared_extra_and_a_non_bool_toggle_are_still_reported() {
    // Arrange / Act -- a key the register cannot name, and a toggle that
    // drives nothing.
    let (findings, body) =
        translation_findings(json!({"parallel_tool_calls": "no", "zz unknown": 1}), true);

    // Assert
    assert_eq!(findings, vec!["/parallel_tool_calls", "/*"], "{body}");
    assert!(
        body["tool_choice"]
            .get("disable_parallel_tool_use")
            .is_none(),
        "{body}"
    );
}

// ---------------------------------------------------------------------------
// The cloak's relocation of a string system under the Fidelity diff
// ---------------------------------------------------------------------------

/// `client` cloaked on a tap: the sent body and every declared edit.
fn cloaked(client: &Value, is_non_cc: bool, config: &CloakConfig) -> (Value, Vec<DeclaredEdit>) {
    let (req, tap) = tapped(ChatRequest::default());
    let mut body = client.clone();
    cloak(&mut body, &req, is_non_cc, config);
    (body, tap.take_request().edits(Leg::Request).to_vec())
}

fn fidelity_findings(client: &Value, body: &Value, edits: &[DeclaredEdit]) -> Vec<String> {
    use routectl_core::wire_check::{LaneClass, diff};

    diff(client, body, LaneClass::Fidelity, edits)
        .findings
        .iter()
        .map(|finding| finding.path.as_str().to_string())
        .collect()
}

fn scalar_only(edits: &[DeclaredEdit]) -> Vec<(EditSite, String)> {
    edits
        .iter()
        .filter(|edit| edit.is_scalar_only())
        .map(|edit| (edit.site(), edit.path().to_string()))
        .collect()
}

const CLIENT_RULES: &str = "Answer in French.";

fn string_system_client(messages: Value) -> Value {
    json!({"system": CLIENT_RULES, "messages": messages})
}

#[test]
fn a_relocated_string_system_is_declared_and_cleared_by_the_fidelity_diff() {
    let rows: [(&str, Value); 3] = [
        ("string user turn", json!([user_turn()])),
        (
            "block user turn",
            json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}]),
        ),
        (
            "beside a system turn",
            json!([{"role": "system", "content": "be terse"}, user_turn()]),
        ),
    ];
    for (name, messages) in rows {
        let client = string_system_client(messages);

        let (body, edits) = cloaked(&client, true, &CloakConfig::default());
        let without: Vec<DeclaredEdit> = edits
            .iter()
            .filter(|edit| !edit.is_scalar_only())
            .cloned()
            .collect();

        assert_eq!(
            scalar_only(&edits),
            [(EditSite::Cloak, "/system".to_string())],
            "{name}"
        );
        assert!(
            fidelity_findings(&client, &body, &edits).is_empty(),
            "{name}: {body}"
        );
        assert_eq!(
            fidelity_findings(&client, &body, &without),
            vec!["/system"],
            "{name}: the positive control"
        );
    }
}

#[test]
fn the_relocated_string_lands_exactly_once_in_the_reminder() {
    let client = string_system_client(json!([user_turn()]));

    let (body, _) = cloaked(&client, true, &CloakConfig::default());

    let wire = serde_json::to_string(&body).expect("serializes");
    assert_eq!(wire.matches(CLIENT_RULES).count(), 1, "{wire}");
    let reminder = body["messages"][0]["content"][0]["text"]
        .as_str()
        .expect("the landing leads the first user turn");
    assert_eq!(reminder.matches(CLIENT_RULES).count(), 1, "{reminder}");
    assert!(reminder.starts_with("<system-reminder>\n"), "{reminder}");
    assert_eq!(body["messages"][0]["content"][1]["text"], "hi");
}

#[test]
fn a_string_system_that_does_not_land_verbatim_gets_no_scalar_rewrite() {
    let altered = format!("keep {} this", "</system-reminder>");
    let rows: [(&str, Value, bool, CloakConfig); 3] = [
        (
            "framing altered the text",
            json!({"system": altered, "messages": [user_turn()]}),
            true,
            CloakConfig::default(),
        ),
        (
            "strict mode drops the string",
            string_system_client(json!([user_turn()])),
            true,
            CloakConfig {
                strict_mode: true,
                ..CloakConfig::default()
            },
        ),
        (
            "a genuine client's string with a line stays",
            json!({"system": line_block()["text"], "messages": [user_turn()]}),
            false,
            CloakConfig::default(),
        ),
    ];
    for (name, client, is_non_cc, config) in rows {
        let (body, edits) = cloaked(&client, is_non_cc, &config);

        assert!(scalar_only(&edits).is_empty(), "{name}: {edits:?}");
        if is_non_cc {
            assert_eq!(
                fidelity_findings(&client, &body, &edits),
                vec!["/system"],
                "{name}: {body}"
            );
        }
    }
}

/// The string's replacement is declared for the line and the client's own
/// text alone, whatever the sent `system` holds beside them.
#[test]
fn the_added_line_declares_a_client_string_only_in_the_exact_array() {
    let client = request_from(json!({
        "model": "claude-x", "system": CLIENT_RULES, "messages": [user_turn()],
    }));
    let text = |text: &str| json!({"type": "text", "text": text});
    let rows: [(&str, Value, bool); 6] = [
        ("exact", json!([line_block(), text(CLIENT_RULES)]), true),
        ("shortened", json!([line_block(), text("Answer")]), false),
        ("lost", json!([line_block()]), false),
        (
            "an extra block",
            json!([line_block(), text(CLIENT_RULES), text("x")]),
            false,
        ),
        (
            "another first block",
            json!([text("x"), text(CLIENT_RULES)]),
            false,
        ),
        (
            "a member beside the text",
            json!([line_block(), {"type": "text", "text": CLIENT_RULES, "x": 1}]),
            false,
        ),
    ];
    for (name, system, is_declared) in rows {
        let tap = WireTap::default();

        super::declare_cloak_identity_line(Some(&tap), &client, &json!({"system": system}));

        let edits = tap.take_request().edits(Leg::Request).to_vec();
        let expected = is_declared.then(|| (EditSite::Cloak, "/system".to_string()));
        assert_eq!(scalar_only(&edits), Vec::from_iter(expected), "{name}");
    }
}

#[test]
fn an_undeclared_string_rewrite_outside_the_cloak_still_reports() {
    let client = json!({"system": line_block()["text"], "messages": [user_turn()]});
    let (mut body, edits) = cloaked(&client, false, &CloakConfig::default());

    body["system"] = json!(format!("prefix {CLIENT_RULES}"));

    assert_eq!(fidelity_findings(&client, &body, &edits), vec!["/system"]);
}

#[test]
fn an_array_client_system_with_a_nested_change_still_reports() {
    let client = json!({
        "system": [{"type": "text", "text": CLIENT_RULES}],
        "messages": [user_turn()],
    });
    let (_, array_edits) = cloaked(&client, true, &CloakConfig::default());
    let (_, string_edits) = cloaked(
        &string_system_client(json!([user_turn()])),
        true,
        &CloakConfig::default(),
    );
    let sent = json!({
        "system": [{"type": "text", "text": "Answer in German."}],
        "messages": [user_turn()],
    });

    assert!(scalar_only(&array_edits).is_empty(), "{array_edits:?}");
    let scalar: Vec<DeclaredEdit> = string_edits
        .into_iter()
        .filter(DeclaredEdit::is_scalar_only)
        .collect();
    assert_eq!(
        fidelity_findings(&client, &sent, &scalar),
        vec!["/system/0/text"]
    );
}

// ---------------------------------------------------------------------------
// Leading system turns lifted, later ones placed
// ---------------------------------------------------------------------------

/// The system-turn edits a request's assembly declares, by site.
fn system_turn_edits(client: Value) -> Vec<(EditSite, EditKind, String)> {
    let (_, edits) = assemble(request_from(client));
    edits
        .iter()
        .filter(|edit| {
            matches!(
                edit.site(),
                EditSite::SystemMessageLift | EditSite::DialectFieldStrip
            )
        })
        .map(|edit| (edit.site(), edit.kind(), edit.path().to_string()))
        .collect()
}

#[test]
fn the_lift_declares_only_the_leading_turns_and_a_later_turn_in_place_is_undeclared() {
    let client = json!({"model": "claude-x", "max_tokens": 16, "messages": [
        {"role": "system", "content": "rules"},
        {"role": "system", "content": "more rules"},
        user_turn(),
        {"role": "system", "content": "note"},
        {"role": "assistant", "content": "ok"},
    ]});

    let (body, _) = assemble(request_from(client.clone()));

    assert_eq!(
        body["messages"][1],
        json!({"role": "system", "content": "note"})
    );
    assert_eq!(
        system_turn_edits(client),
        vec![
            (
                EditSite::SystemMessageLift,
                EditKind::Remove,
                "/messages/0".to_owned()
            ),
            (
                EditSite::SystemMessageLift,
                EditKind::Remove,
                "/messages/1".to_owned()
            ),
        ]
    );
}

type ExpectedEdit = (EditKind, &'static str);

/// A carried turn is a moved system turn, declared under the same site as
/// the lift of the leading run: the turn removed, and the message its text
/// landed in changed. Nothing is declared as a dialect strip.
#[test]
fn a_later_turn_carried_into_a_user_message_is_declared_at_both_ends() {
    let rows: [(&str, Value, Vec<ExpectedEdit>); 2] = [
        (
            "prepended to a string user turn",
            json!([{"role": "system", "content": "rules"},
                   {"role": "assistant", "content": "ok"},
                   {"role": "system", "content": "note"},
                   user_turn()]),
            vec![
                (EditKind::Remove, "/messages/2"),
                (EditKind::Rewrite, "/messages/3/content"),
                (EditKind::Remove, "/messages/0"),
            ],
        ),
        (
            "appended to a block user turn",
            json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]},
                   {"role": "system", "content": "note"},
                   user_turn()]),
            vec![
                (EditKind::Remove, "/messages/1"),
                (EditKind::Add, "/messages/0/content/1"),
            ],
        ),
    ];
    for (name, messages, expected) in rows {
        let client = json!({"model": "claude-x", "max_tokens": 16, "messages": messages});

        let edits = system_turn_edits(client);

        let of_site = |wanted: EditSite| -> Vec<(EditKind, String)> {
            edits
                .iter()
                .filter(|(site, _, _)| *site == wanted)
                .map(|(_, kind, path)| (*kind, path.clone()))
                .collect()
        };
        assert_eq!(
            of_site(EditSite::SystemMessageLift),
            owned(&expected),
            "{name}: {edits:?}"
        );
        assert!(
            of_site(EditSite::DialectFieldStrip).is_empty(),
            "{name}: {edits:?}"
        );
    }
}

/// A later turn before a user turn that is not shipped in place is declared
/// where it went: carried into the user message with its image, or, when its
/// member rides this wire and a user message has no slot for it, lifted into
/// `system` with the member declared removed.
#[test]
fn a_later_turn_no_user_message_can_take_whole_is_declared_as_lifted() {
    let image = json!({"role": "system", "content": [
        {"type": "text", "text": "note"},
        {"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}},
    ]});
    let rows: [LaterTurnRow; 2] = [
        (
            "image carried",
            image,
            None,
            Value::Null,
            vec![
                (EditSite::SystemMessageLift, EditKind::Remove, "/messages/2"),
                (
                    EditSite::SystemMessageLift,
                    EditKind::Rewrite,
                    "/messages/3/content",
                ),
            ],
        ),
        (
            "member lifted",
            json!({"role": "system", "content": "note"}),
            Some("m5"),
            json!("note"),
            vec![
                (
                    EditSite::DialectFieldStrip,
                    EditKind::Remove,
                    "/messages/2/id",
                ),
                (EditSite::SystemMessageLift, EditKind::Remove, "/messages/2"),
            ],
        ),
    ];
    for (name, later, id, system, expected) in rows {
        let mut req = request_from(json!({"model": "claude-x", "max_tokens": 16, "messages": [
            user_turn(),
            {"role": "assistant", "content": "ok"},
            later,
            user_turn(),
        ]}));
        if let Some(id) = id {
            let mut messages = req.messages.to_vec();
            messages[2].extras.insert("id".into(), json!(id));
            req.messages = messages.into();
        }

        let (body, edits) = assemble(req);

        assert_eq!(body["system"], system, "{name}: {body}");
        assert!(
            body["messages"]
                .as_array()
                .is_some_and(|turns| turns.iter().all(|turn| turn["role"] != "system")),
            "{name}: {body}"
        );
        let declared: Vec<(EditSite, EditKind, String)> = edits
            .iter()
            .filter(|edit| {
                matches!(
                    edit.site(),
                    EditSite::SystemMessageLift | EditSite::DialectFieldStrip
                )
            })
            .map(|edit| (edit.site(), edit.kind(), edit.path().to_string()))
            .collect();
        let expected: Vec<(EditSite, EditKind, String)> = expected
            .into_iter()
            .map(|(site, kind, path)| (site, kind, path.to_owned()))
            .collect();
        assert_eq!(declared, expected, "{name}");
    }
}

type SystemTurnEdit = (EditSite, EditKind, &'static str);

/// A later turn, the `id` member set on it, the expected wire `system`, and
/// the system-turn edits declared.
type LaterTurnRow = (
    &'static str,
    Value,
    Option<&'static str>,
    Value,
    Vec<SystemTurnEdit>,
);

/// An assistant turn whose only content is unsigned thinking, which the
/// replay pass drops before the message walk.
fn unsigned_thinking_only(role: &str) -> Value {
    json!({"role": role, "content": [thinking_part(None)]})
}

/// Every edit the walk declares after the replay pass dropped an earlier
/// turn names the client's own message index, not the index the turn held
/// among the messages the pass kept. One row per walk-time declaration.
#[test]
fn walk_declarations_after_a_replay_dropped_turn_name_client_indices() {
    let rows: [(&str, Value, EditSite, Vec<ExpectedEdit>); 3] = [
        (
            "a later turn carried into the preceding user turn",
            json!([unsigned_thinking_only("assistant"),
                   user_turn(),
                   {"role": "system", "content": "note"},
                   user_turn()]),
            EditSite::SystemMessageLift,
            vec![
                (EditKind::Remove, "/messages/2"),
                (EditKind::Rewrite, "/messages/1/content"),
            ],
        ),
        (
            "an empty later turn dropped between two user turns",
            json!([unsigned_thinking_only("assistant"),
                   user_turn(),
                   {"role": "system", "content": ""},
                   user_turn()]),
            EditSite::DialectFieldStrip,
            vec![
                (EditKind::Remove, "/messages/2"),
                (EditKind::Rewrite, "/messages/1/content"),
                (EditKind::Remove, "/messages/3"),
            ],
        ),
        (
            "a billing-only later turn dropped",
            json!([unsigned_thinking_only("assistant"),
                   user_turn(),
                   {"role": "assistant", "content": "ok"},
                   {"role": "system", "content": "x-anthropic-billing-header: v=1; fp=abc"},
                   {"role": "assistant", "content": "more"}]),
            EditSite::ClientFingerprintStrip,
            vec![(EditKind::Remove, "/messages/3")],
        ),
    ];
    for (name, messages, site, expected) in rows {
        let client = json!({"model": "claude-x", "max_tokens": 16, "messages": messages});

        let (_, edits) = assemble(request_from(client));

        assert!(
            edits_of(&edits, EditSite::SignatureStrip)
                .contains(&(EditKind::Remove, "/messages/0".to_owned())),
            "{name}: the replay pass must drop the leading turn: {edits:?}"
        );
        assert_eq!(
            edits_of(&edits, site),
            owned(&expected),
            "{name}: {edits:?}"
        );
    }
}

/// A user turn the replay pass emptied after a later system turn on a
/// position-checked request is dropped: the system turn's placement adapts
/// to what follows it, so nothing is stranded. The note, now last, rides in
/// place, and no message ships with empty content. A note that carries an
/// image or a member is placed the same way, so the drop happens for it too.
#[test]
fn an_emptied_user_turn_after_a_position_checked_system_turn_is_dropped() {
    let image =
        json!({"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}});
    let text = json!({"type": "text", "text": "note"});
    let rows: [(&str, Value, Option<&str>, Value); 3] = [
        (
            "plain text",
            json!({"role": "system", "content": "note"}),
            None,
            json!({"role": "system", "content": "note"}),
        ),
        (
            "image",
            json!({"role": "system", "content": [text, image]}),
            None,
            json!({"role": "system", "content": [text, image]}),
        ),
        (
            "member",
            json!({"role": "system", "content": "note"}),
            Some("m5"),
            json!({"role": "system", "content": "note", "id": "m5"}),
        ),
    ];
    for (name, note, id, shipped) in rows {
        let mut req = request_from(json!({"model": "claude-x", "max_tokens": 16, "messages": [
            {"role": "user", "content": "before"},
            note,
            unsigned_thinking_only("user"),
        ]}));
        if let Some(id) = id {
            let mut messages = req.messages.to_vec();
            messages[1].extras.insert("id".into(), json!(id));
            req.messages = messages.into();
        }

        let (body, edits) = assemble(req);

        assert_eq!(
            body["messages"],
            json!([{"role": "user", "content": "before"}, shipped]),
            "{name}"
        );
        assert_eq!(
            edits_of(&edits, EditSite::SignatureStrip),
            owned(&[
                (EditKind::Remove, "/messages/2/content/0"),
                (EditKind::Remove, "/messages/2"),
            ]),
            "{name}"
        );
        assert!(
            edits_of(&edits, EditSite::SystemMessageLift).is_empty(),
            "{name}: nothing was carried: {edits:?}"
        );
    }
}

/// The Anthropic ingress keeps its system turns as sent, so the emptied user
/// turn after one is kept rather than dropped, as before.
#[test]
fn an_emptied_user_turn_after_an_as_sent_system_turn_is_kept() {
    let client = json!({"model": "claude-x", "max_tokens": 16,
    "system": "rules",
    "messages": [
        {"role": "user", "content": "before"},
        {"role": "system", "content": "note"},
        unsigned_thinking_only("user"),
    ]});

    let (body, edits) = assemble(anthropic_ingress_from(client));

    let roles: Vec<&str> = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["role"].as_str())
        .collect();
    assert_eq!(roles, vec!["user", "system", "user"], "{body}");
    assert_eq!(
        edits_of(&edits, EditSite::SignatureStrip),
        owned(&[(EditKind::Remove, "/messages/2/content/0")])
    );
}

/// A later system turn the cloak moves beside its user neighbor is declared
/// where it lands: the turn removed and each block added to that message, so
/// the fidelity diff is clean. Without the landing's edits the added blocks
/// surface at the message they landed in.
#[test]
fn the_cloak_declares_a_later_turn_landing_beside_its_user_neighbor() {
    let rows: [(&str, Value, Vec<&str>); 2] = [
        (
            "appended to the preceding user message",
            json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]},
                   {"role": "system", "content": "note"},
                   {"role": "assistant", "content": "ok"}]),
            vec!["/messages/0/content/2"],
        ),
        (
            "prepended to the next user message",
            json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]},
                   {"role": "assistant", "content": "ok"},
                   {"role": "system", "content": "note"},
                   {"role": "user", "content": [{"type": "text", "text": "next"}]}]),
            vec!["/messages/3/content/0"],
        ),
    ];
    for (name, messages, landing) in rows {
        let client =
            json!({"system": [{"type": "text", "text": CLIENT_RULES}], "messages": messages});

        let (body, edits) = cloaked(&client, true, &CloakConfig::default());
        let without_landing: Vec<DeclaredEdit> = edits
            .iter()
            .filter(|edit| !landing.contains(&edit.path()))
            .cloned()
            .collect();

        assert!(
            !serde_json::to_string(&body["messages"])
                .expect("serializes")
                .contains("\"role\":\"system\""),
            "{name}: {body}"
        );
        assert!(
            fidelity_findings(&client, &body, &edits).is_empty(),
            "{name}: {body} {edits:?}"
        );
        assert_eq!(
            fidelity_findings(&client, &body, &without_landing),
            landing,
            "{name}: the positive control"
        );
    }
}

/// A leading turn kept beside a canonical system, before a user turn, is
/// declared where it went at the client's index, as a later turn is: carried
/// into the user message with its image, or lifted after the canonical
/// system with the member it cannot carry declared removed.
#[test]
fn a_kept_leading_turn_before_a_user_turn_is_declared_where_it_went() {
    let image = json!({"role": "system", "content": [
        {"type": "text", "text": "note"},
        {"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}},
    ]});
    let rows: [LaterTurnRow; 2] = [
        (
            "image carried",
            image,
            None,
            json!("rules"),
            vec![
                (EditSite::SystemMessageLift, EditKind::Remove, "/messages/0"),
                (
                    EditSite::SystemMessageLift,
                    EditKind::Rewrite,
                    "/messages/1/content",
                ),
            ],
        ),
        (
            "member lifted",
            json!({"role": "system", "content": "note"}),
            Some("m0"),
            json!([{"type": "text", "text": "rules"}, {"type": "text", "text": "note"}]),
            vec![
                (
                    EditSite::DialectFieldStrip,
                    EditKind::Remove,
                    "/messages/0/id",
                ),
                (EditSite::SystemMessageLift, EditKind::Remove, "/messages/0"),
                (EditSite::SystemMessageLift, EditKind::Rewrite, "/system"),
            ],
        ),
    ];
    for (name, leading, id, system, expected) in rows {
        let mut req = request_from(json!({"model": "claude-x", "max_tokens": 16,
            "system": "rules", "messages": [leading, user_turn()]}));
        if let Some(id) = id {
            let mut messages = req.messages.to_vec();
            messages[0].extras.insert("id".into(), json!(id));
            req.messages = messages.into();
        }

        let (body, edits) = assemble(req);

        assert_eq!(body["system"], system, "{name}: {body}");
        assert!(
            body["messages"]
                .as_array()
                .is_some_and(|turns| turns.iter().all(|turn| turn["role"] != "system")),
            "{name}: {body}"
        );
        let declared: Vec<(EditSite, EditKind, String)> = edits
            .iter()
            .filter(|edit| {
                matches!(
                    edit.site(),
                    EditSite::SystemMessageLift | EditSite::DialectFieldStrip
                )
            })
            .map(|edit| (edit.site(), edit.kind(), edit.path().to_string()))
            .collect();
        let expected: Vec<(EditSite, EditKind, String)> = expected
            .into_iter()
            .map(|(site, kind, path)| (site, kind, path.to_owned()))
            .collect();
        assert_eq!(declared, expected, "{name}");
    }
}

/// A kept leading turn beside a canonical system is placed by what follows
/// it, so a user turn the replay pass emptied after it is dropped, and the
/// turn lands in the next user message, every edit named at the client's
/// index.
#[test]
fn an_emptied_user_turn_after_a_kept_leading_turn_is_dropped() {
    let mut req = request_from(json!({"model": "claude-x", "max_tokens": 16,
    "system": "rules",
    "messages": [
        {"role": "system", "content": "note"},
        unsigned_thinking_only("user"),
        {"role": "user", "content": "after"},
    ]}));
    let mut messages = req.messages.to_vec();
    messages[0].extras.insert("id".into(), json!("m0"));
    req.messages = messages.into();
    req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;

    let (body, edits) = assemble(req);

    assert_eq!(body["system"], json!("rules"), "{body}");
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [
            {"type": "text", "text": "note"},
            {"type": "text", "text": "after"},
        ]}]),
        "{body}"
    );
    assert_eq!(
        edits_of(&edits, EditSite::SignatureStrip),
        owned(&[
            (EditKind::Remove, "/messages/1/content/0"),
            (EditKind::Remove, "/messages/1"),
        ])
    );
    assert_eq!(
        edits_of(&edits, EditSite::SystemMessageLift),
        owned(&[
            (EditKind::Remove, "/messages/0"),
            (EditKind::Rewrite, "/messages/2/content"),
        ])
    );
}
