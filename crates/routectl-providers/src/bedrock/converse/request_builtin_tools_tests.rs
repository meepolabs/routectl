//! Anthropic-defined tools (`bash`, `memory`, the text editor, server tools)
//! on Converse: an Anthropic-dialect or library request carries them in
//! `additionalModelRequestFields.tools`, exactly as the Anthropic egress
//! writes them, while custom tools stay in `toolConfig.tools`. The model's
//! call to one comes back as an ordinary `toolUse`, and the next turn's
//! result reaches Converse as a `toolResult`.
//!
//! Every assertion reads the body `normalize_request` ships.
//!
//! Imported via `#[path = "request_builtin_tools_tests.rs"] mod
//! tests_builtin_tools;` from `request.rs`.

use serde_json::{Value, json};

use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, RequestProvenance, Role, ToolDef,
    TranslationKey, TranslationReason, TranslationReport,
};

use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};

use super::super::{normalize_request, normalize_response};
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

const LANE: &str = "bedrock-converse";
const CONTEXT_MANAGEMENT_BETA: &str = "context-management-2025-06-27";

fn cfg() -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test-converse".into(),
        region: "us-west-2".into(),
        model_id: "us.anthropic.claude-sonnet-5-5".into(),
        api_shape: BedrockApiShape::Converse,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn msg(role: Role, text: &str) -> Message {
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

fn bash() -> Value {
    json!({"type": "bash_20250124", "name": "bash"})
}

fn memory() -> Value {
    json!({"type": "memory_20250818", "name": "memory"})
}

fn convert_length() -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: "convert_length".into(),
        description: Some("convert meters to feet".into()),
        input_schema: json!({"type": "object", "properties": {"meters": {"type": "number"}}}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    })
}

fn request(provenance: RequestProvenance, tools: Vec<ToolDef>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "claude-sonnet-5-5".into(),
        messages: vec![msg(Role::User, "run echo hi")].into(),
        max_tokens: Some(64),
        tools: Some(tools),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

fn drop_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == LANE && e.drop_class == class)
        .map_or(0, |e| e.drop_count)
}

fn policy_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_policy_action_snapshot()
        .into_iter()
        .find(|e| e.lane == LANE && e.policy_class == class)
        .map_or(0, |e| e.action_count)
}

/// The body shape a 2026-11-10 capture measured accepted: the custom tool in
/// `toolConfig`, the builtin in the bag.
#[test]
fn a_mixed_request_ships_the_custom_tool_in_tool_config_and_the_builtin_in_the_bag() {
    // Arrange
    let req = request(
        RequestProvenance::AnthropicIngress,
        vec![convert_length(), ToolDef::Other(bash())],
    );
    let before = drop_count("builtin_tool_unrepresentable");

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert_eq!(
        body["toolConfig"],
        json!({"tools": [{"toolSpec": {
            "name": "convert_length",
            "description": "convert meters to feet",
            "inputSchema": {"json": {"type": "object", "properties": {"meters": {"type": "number"}}}}
        }}]})
    );
    assert_eq!(
        body["additionalModelRequestFields"],
        json!({"tools": [bash()]})
    );
    assert_eq!(drop_count("builtin_tool_unrepresentable"), before);
}

/// A builtin-only request ships no `toolConfig` at all, the shape the
/// 2026-10-02 and 2026-11-10 captures sent.
#[test]
fn a_builtin_only_request_ships_no_tool_config() {
    for (row, provenance) in [
        ("anthropic ingress", RequestProvenance::AnthropicIngress),
        ("library", RequestProvenance::Library),
    ] {
        // Arrange
        let req = request(provenance, vec![ToolDef::Other(bash())]);

        // Act
        let body = normalize_request(&cfg(), &req).expect("translate");

        // Assert
        assert_eq!(
            body,
            json!({
                "messages": [{"role": "user", "content": [{"text": "run echo hi"}]}],
                "inferenceConfig": {"maxTokens": 64},
                "additionalModelRequestFields": {"tools": [bash()]},
                "additionalModelResponseFieldPaths": ["/stop_sequence"]
            }),
            "{row}"
        );
    }
}

/// The bag entry is the Anthropic egress's own serialization of the tool:
/// every member the client wrote, in its order, including ones routectl does
/// not model.
#[test]
fn a_builtin_rides_the_bag_byte_for_byte_as_the_anthropic_egress_writes_it() {
    // Arrange
    let editor = json!({
        "type": "text_editor_20250728",
        "name": "str_replace_based_edit_tool",
        "max_characters": 10000,
        "cache_control": {"type": "ephemeral"}
    });
    let req = request(
        RequestProvenance::AnthropicIngress,
        vec![ToolDef::Other(editor.clone()), ToolDef::Other(memory())],
    );
    let anthropic =
        crate::anthropic_api::request::normalize("test", &req, false, None, false, true, false)
            .expect("anthropic body");

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert_eq!(
        serde_json::to_string(&body["additionalModelRequestFields"]["tools"]).expect("json"),
        serde_json::to_string(&anthropic["tools"]).expect("json"),
    );
    assert_eq!(
        body["additionalModelRequestFields"]["tools"],
        json!([editor, memory()])
    );
}

/// The bag carries only Anthropic's own tool kinds: a Responses client's
/// freeform and shell tools keep today's counted drop and reach neither
/// carrier, while its function tool still ships.
#[test]
fn a_responses_request_keeps_the_counted_drop_for_its_non_function_tools() {
    // Arrange
    let freeform = json!({"type": "custom", "name": "sentinel_freeform"});
    let shell = json!({"type": "local_shell"});
    let req = request(
        RequestProvenance::ResponsesIngress,
        vec![
            ToolDef::Other(freeform),
            ToolDef::Other(shell),
            convert_length(),
        ],
    );
    let before = drop_count("builtin_tool_unrepresentable");
    let before_freeform = drop_count("freeform_tool_unrepresentable");

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert!(
        body.get("additionalModelRequestFields").is_none(),
        "nothing rides the bag: {body}"
    );
    assert_eq!(
        body["toolConfig"]["tools"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    assert_eq!(
        body["toolConfig"]["tools"][0]["toolSpec"]["name"],
        "convert_length"
    );
    let rendered = body.to_string();
    assert!(!rendered.contains("sentinel_freeform"), "{rendered}");
    assert!(!rendered.contains("local_shell"), "{rendered}");
    assert_eq!(drop_count("builtin_tool_unrepresentable") - before, 1);
    assert_eq!(
        drop_count("freeform_tool_unrepresentable") - before_freeform,
        1
    );
}

/// A Chat client's builtin is another dialect's request too: dropped and
/// counted, never carried.
#[test]
fn a_chat_request_keeps_the_counted_drop_for_an_anthropic_builtin() {
    // Arrange
    let req = request(
        RequestProvenance::OpenaiIngress,
        vec![ToolDef::Other(bash())],
    );
    let before = drop_count("builtin_tool_unrepresentable");

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert!(body.get("additionalModelRequestFields").is_none(), "{body}");
    assert_eq!(drop_count("builtin_tool_unrepresentable") - before, 1);
}

/// A `"none"` tool_choice forbids tools, so the bag carries none either.
#[test]
fn a_none_tool_choice_ships_no_builtin() {
    for choice in [json!("none"), json!({"type": "none"})] {
        // Arrange
        let mut req = request(
            RequestProvenance::AnthropicIngress,
            vec![ToolDef::Other(bash())],
        );
        req.tool_choice = Some(choice.clone());

        // Act
        let body = normalize_request(&cfg(), &req).expect("translate");

        // Assert
        assert!(
            body.get("additionalModelRequestFields").is_none(),
            "{choice}: {body}"
        );
        assert!(body.get("toolConfig").is_none(), "{choice}: {body}");
    }
}

/// The memory tool's beta reaches the bag only because the client sent it:
/// nothing implies one from the tool, as the beta path implies none today.
#[test]
fn a_builtin_forwards_the_client_beta_and_invents_none() {
    for (row, client_betas, expected) in [
        (
            "client sent the context-management beta",
            vec![CONTEXT_MANAGEMENT_BETA.to_string()],
            json!({"tools": [memory()], "anthropic_beta": [CONTEXT_MANAGEMENT_BETA]}),
        ),
        ("client sent no beta", vec![], json!({"tools": [memory()]})),
    ] {
        // Arrange
        let mut req = request(
            RequestProvenance::AnthropicIngress,
            vec![ToolDef::Other(memory())],
        );
        req.anthropic_beta = client_betas;

        // Act
        let body = normalize_request(&cfg(), &req).expect("translate");

        // Assert
        assert_eq!(body["additionalModelRequestFields"], expected, "{row}");
    }
}

/// A 2026-11-10 capture: Converse returns the builtin's call as a `toolUse`
/// naming it, like a custom tool. It reaches the client as that tool's call.
#[test]
fn a_tool_use_naming_a_builtin_maps_back_as_that_tools_call() {
    // Arrange
    let raw = json!({
        "output": {"message": {"role": "assistant", "content": [
            {"toolUse": {"toolUseId": "tooluse_b1", "name": "bash", "input": {"command": "echo hi"}}}
        ]}},
        "stopReason": "tool_use",
        "usage": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}
    });

    // Act
    let resp = normalize_response("bedrock:test-converse", raw).expect("translate");

    // Assert
    let choice = &resp.choices[0];
    assert_eq!(choice.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(
        choice.message.tool_calls,
        Some(vec![json!({
            "id": "tooluse_b1",
            "type": "function",
            "function": {"name": "bash", "arguments": "{\"command\":\"echo hi\"}"}
        })])
    );
}

fn bash_call_turn() -> Message {
    Message {
        tool_calls: Some(vec![json!({
            "id": "tooluse_b1",
            "type": "function",
            "function": {"name": "bash", "arguments": "{\"command\":\"echo hi\"}"}
        })]),
        ..msg(Role::Assistant, "")
    }
}

fn bash_result_turn() -> Message {
    Message {
        tool_call_id: Some("tooluse_b1".into()),
        ..msg(Role::Tool, "hi")
    }
}

/// The next turn: the builtin's call replays as a `toolUse` and its result
/// reaches Converse as a `toolResult`, with the builtin still in the bag. A
/// transcript carrying a `toolResult` makes Converse demand a `toolConfig`
/// whatever the bag holds, so a builtin-only request gets the reserved
/// placeholder tool there, as any request with no custom tool does.
#[test]
fn the_next_turn_carries_the_builtin_call_and_its_result_to_converse() {
    // Arrange
    let mut req = request(
        RequestProvenance::AnthropicIngress,
        vec![ToolDef::Other(bash())],
    );
    req.messages = vec![
        msg(Role::User, "run echo hi"),
        bash_call_turn(),
        bash_result_turn(),
    ]
    .into();

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"text": "run echo hi"}]},
            {"role": "assistant", "content": [{"toolUse": {
                "toolUseId": "tooluse_b1", "name": "bash", "input": {"command": "echo hi"}
            }}]},
            {"role": "user", "content": [{"toolResult": {
                "toolUseId": "tooluse_b1", "content": [{"text": "hi"}]
            }}]}
        ])
    );
    assert_eq!(
        body["additionalModelRequestFields"],
        json!({"tools": [bash()]})
    );
    assert_eq!(
        body["toolConfig"]["tools"][0]["toolSpec"]["name"],
        super::super::tools::HISTORY_COMPAT_TOOL_NAME,
        "{body}"
    );
}

/// No capture covers a `tool_choice` naming a builtin, so the egress keeps
/// what it did before the bag carried builtins: the choice translates onto
/// `toolConfig.toolChoice` when a custom tool ships a `toolConfig`, and has
/// no carrier when none does. A forcing choice left without a carrier is a
/// counted loss, declared at `/tool_choice` and warned.
#[test]
fn a_tool_choice_naming_a_builtin_keeps_its_prior_translation() {
    let choice = json!({"type": "tool", "name": "bash"});
    // (row, tools, expected toolConfig.toolChoice, expected drop count)
    let rows = [
        (
            "beside a custom tool",
            vec![convert_length(), ToolDef::Other(bash())],
            json!({"tool": {"name": "bash"}}),
            0,
        ),
        ("builtin only", vec![ToolDef::Other(bash())], Value::Null, 1),
    ];
    for (row, tools, expected, dropped) in rows {
        // Arrange
        let (req, tap) = tapped(request(RequestProvenance::AnthropicIngress, tools));
        let req = ChatRequest {
            tool_choice: Some(choice.clone()),
            ..req
        };
        let before = drop_count(FORCING_DROP);

        // Act
        let (body, events) = translated_with_events(&req);

        // Assert
        assert_eq!(body["toolConfig"]["toolChoice"], expected, "{row}: {body}");
        assert_eq!(
            body["additionalModelRequestFields"]["tools"],
            json!([bash()]),
            "{row}"
        );
        assert_eq!(drop_count(FORCING_DROP) - before, dropped, "{row}");
        let declared = usize::try_from(dropped).expect("small");
        assert_eq!(
            tool_choice_removals(&tap),
            vec!["/tool_choice".to_string(); declared],
            "{row}"
        );
        assert_eq!(forcing_drop_warns(&events), declared, "{row}: {events:?}");
    }
}

/// Every forcing spelling is lost the same way when only bag tools ship,
/// including on the turn whose `toolResult` backfills the placeholder tool;
/// a choice that forces nothing is no loss and records nothing.
#[test]
fn a_forcing_tool_choice_beside_bag_tools_only_counts_declares_and_warns() {
    // (row, tool_choice, transcript carries a toolResult, counted)
    let rows = [
        ("any", json!({"type": "any"}), false, true),
        ("required", json!("required"), false, true),
        (
            "converse tool",
            json!({"tool": {"name": "bash"}}),
            false,
            true,
        ),
        (
            "tool, next turn",
            json!({"type": "tool", "name": "bash"}),
            true,
            true,
        ),
        ("auto", json!({"type": "auto"}), false, false),
        ("absent", Value::Null, false, false),
    ];
    for (row, choice, next_turn, counted) in rows {
        // Arrange
        let (mut req, tap) = tapped(request(
            RequestProvenance::AnthropicIngress,
            vec![ToolDef::Other(bash())],
        ));
        req.tool_choice = (!choice.is_null()).then(|| choice.clone());
        if next_turn {
            req.messages = vec![
                msg(Role::User, "run echo hi"),
                bash_call_turn(),
                bash_result_turn(),
            ]
            .into();
        }
        let before = drop_count(FORCING_DROP);

        // Act
        let (body, events) = translated_with_events(&req);

        // Assert
        assert!(
            body.pointer("/toolConfig/toolChoice").is_none(),
            "{row}: {body}"
        );
        assert_eq!(
            body["additionalModelRequestFields"]["tools"],
            json!([bash()]),
            "{row}"
        );
        let expected = usize::from(counted);
        assert_eq!(
            drop_count(FORCING_DROP) - before,
            u64::from(counted),
            "{row}"
        );
        assert_eq!(
            tool_choice_removals(&tap),
            vec!["/tool_choice".to_string(); expected],
            "{row}"
        );
        assert_eq!(forcing_drop_warns(&events), expected, "{row}: {events:?}");
    }
}

/// A Chat client's builtin drops rather than riding the bag, which is
/// counted at the tool; its forcing choice is not counted a second time here.
#[test]
fn a_forcing_tool_choice_with_no_bag_tools_records_no_bag_loss() {
    // Arrange
    let mut req = request(
        RequestProvenance::OpenaiIngress,
        vec![ToolDef::Other(bash())],
    );
    req.tool_choice = Some(json!("required"));
    let before = drop_count(FORCING_DROP);

    // Act
    let (body, events) = translated_with_events(&req);

    // Assert
    assert!(body.get("toolConfig").is_none(), "{body}");
    assert_eq!(drop_count(FORCING_DROP), before);
    assert_eq!(forcing_drop_warns(&events), 0, "{events:?}");
}

const FORCING_DROP: &str = "forcing_tool_choice_without_tools";

fn tapped(mut req: ChatRequest) -> (ChatRequest, WireTap) {
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

fn translated_with_events(req: &ChatRequest) -> (Value, Vec<routectl_testkit::CapturedEvent>) {
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| {
        body = normalize_request(&cfg(), req).expect("translate");
    });
    (body, events)
}

fn tool_choice_removals(tap: &WireTap) -> Vec<String> {
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.path() == "/tool_choice")
        .inspect(|edit| {
            assert_eq!(edit.site(), EditSite::DialectFieldStrip);
            assert_eq!(edit.kind(), EditKind::Remove);
        })
        .map(|edit| edit.path().to_string())
        .collect()
}

fn forcing_drop_warns(events: &[routectl_testkit::CapturedEvent]) -> usize {
    events
        .iter()
        .filter(|e| {
            e.level == tracing::Level::WARN && e.message.contains("dropping a forcing tool_choice")
        })
        .count()
}

fn listening(mut req: ChatRequest) -> (ChatRequest, TranslationReport) {
    let report = TranslationReport::default();
    req.routectl_internal.translation_report = Some(report.clone());
    (req, report)
}

fn withheld(tool_type: &str) -> TranslationReason {
    TranslationReason::HostedToolWithheld(
        TranslationKey::from_tool_type(tool_type).expect("token-shaped tool type"),
    )
}

/// The Responses hosted web search tool stays off the bag, as off every
/// Anthropic-shaped body, and counts once on this lane.
#[test]
fn a_converse_hosted_web_search_withhold_counts_once_on_its_own_lane() {
    // Arrange
    let (req, report) = listening(request(
        RequestProvenance::Library,
        vec![
            ToolDef::Other(json!({"type": "web_search_preview"})),
            ToolDef::Other(json!({"type": "web_search"})),
            ToolDef::Other(bash()),
        ],
    ));
    let before = drop_count("hosted_web_search_unrepresentable");

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert_eq!(
        body["additionalModelRequestFields"],
        json!({"tools": [bash()]})
    );
    assert_eq!(drop_count("hosted_web_search_unrepresentable") - before, 1);
    assert_eq!(
        report.take(),
        vec![withheld("web_search_preview"), withheld("web_search")]
    );
}

/// The Responses hosted-MCP tool, which carries the caller's remote-server
/// credentials, stays off the bag and counts one policy action.
#[test]
fn a_converse_hosted_mcp_withhold_counts_one_policy_action() {
    // Arrange
    let mcp = json!({
        "type": "mcp", "server_label": "sentinel-label",
        "authorization": "sentinel-authorization"
    });
    let (req, report) = listening(request(
        RequestProvenance::Library,
        vec![
            ToolDef::Other(mcp.clone()),
            ToolDef::Other(mcp),
            ToolDef::Other(bash()),
        ],
    ));
    let before = policy_count("hosted_mcp_tool_withheld");

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert_eq!(
        body["additionalModelRequestFields"],
        json!({"tools": [bash()]})
    );
    assert!(!body.to_string().contains("sentinel"), "{body}");
    assert_eq!(policy_count("hosted_mcp_tool_withheld") - before, 1);
    assert_eq!(report.take(), vec![withheld("mcp")]);
}

/// A background probe withholds the hosted tools the same way, but counts
/// and reports nothing.
#[test]
fn a_background_probe_withholds_hosted_tools_without_counting() {
    // Arrange
    let (mut req, report) = listening(request(
        RequestProvenance::Library,
        vec![
            ToolDef::Other(json!({"type": "mcp", "server_label": "sentinel-label"})),
            ToolDef::Other(json!({"type": "web_search"})),
        ],
    ));
    req.routectl_internal.background_probe = true;
    let drops = drop_count("hosted_web_search_unrepresentable");
    let actions = policy_count("hosted_mcp_tool_withheld");

    // Act
    let body = normalize_request(&cfg(), &req).expect("translate");

    // Assert
    assert!(body.get("additionalModelRequestFields").is_none(), "{body}");
    assert_eq!(drop_count("hosted_web_search_unrepresentable"), drops);
    assert_eq!(policy_count("hosted_mcp_tool_withheld"), actions);
    assert!(report.take().is_empty());
}
