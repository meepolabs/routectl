//! Cross-lane guard for the OpenAI Responses hosted web search tool
//! (`{"type":"web_search", ...}` and its preview and dated forms).
//!
//! The Anthropic Messages API types its own server tool with a date
//! (`web_search_20250305`), and rejects the whole request when a tool carries
//! the undated Responses tag. An Anthropic-shaped body (anthropic-api,
//! Bedrock Invoke) therefore withholds the Responses tool and sends the turn
//! without it, while Anthropic's own dated tool, and a function tool that
//! merely has the name `web_search`, still reach the wire unchanged.

use serde_json::{Value, json};

use routectl_core::wire_check::{EditKind, EditSite, LaneClass, Leg, WireTap, diff};
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, RequestProvenance, Role, ToolDef,
    TranslationKey, TranslationReason, TranslationReport,
};

use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

const DROP_CLASS: &str = "hosted_web_search_unrepresentable";

/// The Responses hosted web search tool as a Codex client sends it.
fn codex_web_search() -> Value {
    json!({"type": "web_search", "external_web_access": true})
}

fn function_tool(name: &str) -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: name.into(),
        description: Some(format!("{name} tool")),
        input_schema: json!({"type": "object", "properties": {"arg": {"type": "string"}}}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    })
}

fn request_with_tools(tools: Vec<ToolDef>) -> ChatRequest {
    ChatRequest {
        model: "claude-sonnet-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("look it up".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(64),
        tools: Some(tools),
        ..Default::default()
    }
}

/// Codex's shape: function tools first, the hosted web search tool last.
fn codex_request() -> ChatRequest {
    request_with_tools(vec![
        function_tool("shell"),
        function_tool("apply_patch"),
        ToolDef::Other(codex_web_search()),
    ])
}

fn with_tool_choice(mut req: ChatRequest, tool_choice: Value) -> ChatRequest {
    req.tool_choice = Some(tool_choice);
    req
}

fn bedrock_invoke_cfg() -> BedrockConfig {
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

fn anthropic_api_body(req: &ChatRequest) -> Value {
    crate::anthropic_api::request::normalize("test", req, false, None, false, true, false)
        .expect("anthropic-api body assembles")
}

fn bedrock_invoke_body(req: &ChatRequest) -> Value {
    crate::bedrock::invoke::normalize_request(&bedrock_invoke_cfg(), req)
        .expect("bedrock-invoke body assembles")
}

fn anthropic_shaped_bodies(req: &ChatRequest) -> [(&'static str, Value); 2] {
    [
        ("anthropic-api", anthropic_api_body(req)),
        ("bedrock-invoke", bedrock_invoke_body(req)),
    ]
}

fn wire_tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect()
}

const RESPONSES_WEB_SEARCH_TYPES: [&str; 4] = [
    "web_search",
    "web_search_2025_08_26",
    "web_search_preview",
    "web_search_preview_2025_03_11",
];

/// Assert the body's serialized `tools` array has exactly `expected_len`
/// entries and none of them is typed as a Responses hosted web search tool.
/// Reads every entry, named or not: the hosted tool carries no `name`.
fn assert_no_hosted_web_search_on_wire(lane: &str, body: &Value, expected_len: usize) {
    let tools = body["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), expected_len, "{lane}: {body}");
    for tool in tools {
        let tool_type = tool.get("type").and_then(Value::as_str);
        assert!(
            !tool_type.is_some_and(|t| RESPONSES_WEB_SEARCH_TYPES.contains(&t)),
            "{lane}: a hosted web search tool reached the wire: {body}"
        );
    }
}

fn drop_count(lane: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == lane && e.drop_class == DROP_CLASS)
        .map_or(0, |e| e.drop_count)
}

fn withheld(tool_type: &str) -> TranslationReason {
    TranslationReason::HostedToolWithheld(
        TranslationKey::from_tool_type(tool_type).expect("token-shaped tool type"),
    )
}

type ToolRow = (&'static str, fn() -> Value);

/// Every Responses hosted web search `type` the Responses API reference lists:
/// `WebSearch` (`web_search`, `web_search_2025_08_26`) and `WebSearchPreview`
/// (`web_search_preview`, `web_search_preview_2025_03_11`).
const RESPONSES_WEB_SEARCH_TOOLS: &[ToolRow] = &[
    ("codex web_search", codex_web_search),
    ("web_search with filters", || {
        json!({
            "type": "web_search",
            "filters": {"allowed_domains": ["example.com"]},
            "search_context_size": "low",
            "user_location": {"type": "approximate", "country": "US"}
        })
    }),
    (
        "web_search_2025_08_26",
        || json!({"type": "web_search_2025_08_26"}),
    ),
    (
        "web_search_preview",
        || json!({"type": "web_search_preview", "search_context_size": "medium"}),
    ),
    (
        "web_search_preview_2025_03_11",
        || json!({"type": "web_search_preview_2025_03_11"}),
    ),
];

/// Tools an Anthropic-shaped body must still carry unchanged: Anthropic's own
/// dated server tool in realistic shapes, and user tools whose NAME (not
/// type) is `web_search`.
const KEPT_TOOLS: &[ToolRow] = &[
    (
        "anthropic web_search_20250305 minimal",
        || json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 8}),
    ),
    ("anthropic web_search_20250305 full", || {
        json!({
            "type": "web_search_20250305",
            "name": "web_search",
            "max_uses": 5,
            "allowed_domains": ["docs.rs", "crates.io"],
            "user_location": {
                "type": "approximate",
                "city": "San Francisco",
                "region": "California",
                "country": "US",
                "timezone": "America/Los_Angeles"
            },
            "cache_control": {"type": "ephemeral"}
        })
    }),
    ("anthropic web_search_20260209 blocked_domains", || {
        json!({
            "type": "web_search_20260209",
            "name": "web_search",
            "blocked_domains": ["example.invalid"]
        })
    }),
    ("legacy function tool named web_search", || {
        json!({
            "type": "function",
            "function": {
                "name": "web_search",
                "description": "search",
                "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
            }
        })
    }),
];

#[test]
fn only_the_responses_hosted_web_search_tool_is_withheld_from_an_anthropic_shaped_body() {
    let rows = RESPONSES_WEB_SEARCH_TOOLS
        .iter()
        .map(|(name, tool)| (*name, tool(), true))
        .chain(KEPT_TOOLS.iter().map(|(name, tool)| (*name, tool(), false)));
    for (name, tool, is_withheld) in rows {
        // Arrange -- the candidate sits between two function tools, so a
        // withhold that shifted or dropped a neighbour would show.
        let req = request_with_tools(vec![
            function_tool("before"),
            ToolDef::Other(tool.clone()),
            function_tool("after"),
        ]);

        // Act
        let bodies = anthropic_shaped_bodies(&req);

        // Assert
        for (lane, body) in &bodies {
            let tools = body["tools"].as_array().expect("tools array");
            assert_eq!(tools.first().map(|t| &t["name"]), Some(&json!("before")));
            assert_eq!(tools.last().map(|t| &t["name"]), Some(&json!("after")));
            if is_withheld {
                assert_eq!(tools.len(), 2, "{name} on {lane}: {body}");
            } else {
                assert_eq!(tools.len(), 3, "{name} on {lane}: {body}");
                if tool["type"] != "function" {
                    assert_eq!(
                        serde_json::to_string(&tools[1]).expect("serializes"),
                        serde_json::to_string(&tool).expect("serializes"),
                        "{name} on {lane}: the tool reaches the wire byte for byte"
                    );
                }
            }
        }
    }
}

#[test]
fn a_user_function_tool_named_web_search_keeps_its_place() {
    // Arrange
    let req = request_with_tools(vec![
        function_tool("web_search"),
        ToolDef::Other(codex_web_search()),
    ]);

    // Act
    let bodies = anthropic_shaped_bodies(&req);

    // Assert
    for (lane, body) in &bodies {
        assert_eq!(wire_tool_names(body), ["web_search"], "{lane}: {body}");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    }
}

#[test]
fn a_codex_request_ships_every_function_tool_and_no_web_search_tool() {
    // Arrange
    let req = codex_request();

    // Act
    let bodies = anthropic_shaped_bodies(&req);

    // Assert
    for (lane, body) in &bodies {
        assert_no_hosted_web_search_on_wire(lane, body, 2);
        assert_eq!(
            wire_tool_names(body),
            ["shell", "apply_patch"],
            "{lane}: {body}"
        );
        assert!(
            !body.to_string().contains("external_web_access"),
            "{lane}: {body}"
        );
    }
}

#[test]
fn a_request_whose_only_tool_is_a_withheld_hosted_tool_sends_an_empty_tools_list_and_no_tool_choice()
 {
    let mcp = || json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"});
    for (name, tool, choice) in [
        ("web search, no choice", codex_web_search(), None),
        ("web search, auto", codex_web_search(), Some(json!("auto"))),
        (
            "web search, forced",
            codex_web_search(),
            Some(json!({"type": "web_search"})),
        ),
        ("mcp, no choice", mcp(), None),
        ("mcp, auto", mcp(), Some(json!("auto"))),
        (
            "mcp, forced",
            mcp(),
            Some(json!({"type": "mcp", "server_label": "s"})),
        ),
    ] {
        // Arrange -- `parallel_tool_calls: false` would synthesize an `auto`
        // carrier if anything still read the emptied list as tools.
        let mut req = request_with_tools(vec![ToolDef::Other(tool)]);
        req.tool_choice = choice;
        req.provider_extras = Some(json!({"parallel_tool_calls": false}));

        // Act
        let bodies = anthropic_shaped_bodies(&req);

        // Assert
        for (lane, body) in &bodies {
            assert_eq!(body["tools"], json!([]), "{name} on {lane}: {body}");
            assert!(
                body.get("tool_choice").is_none(),
                "{name} on {lane}: {body}"
            );
        }
    }
}

#[test]
fn a_client_empty_tools_list_is_still_forwarded_as_sent() {
    // Arrange -- positive control: an empty list nothing was withheld from.
    let req = request_with_tools(Vec::new());

    // Act
    let bodies = anthropic_shaped_bodies(&req);

    // Assert
    for (lane, body) in &bodies {
        assert_eq!(body["tools"], json!([]), "{lane}: {body}");
    }
}

#[test]
fn a_hosted_web_search_tool_choice_with_no_tool_left_on_the_wire_is_omitted() {
    // Arrange
    let req = with_tool_choice(
        request_with_tools(vec![ToolDef::Other(codex_web_search())]),
        json!({"type": "web_search_preview"}),
    );

    // Act
    let bodies = anthropic_shaped_bodies(&req);

    // Assert
    for (lane, body) in &bodies {
        assert!(body.get("tool_choice").is_none(), "{lane}: {body}");
    }
}

#[test]
fn a_hosted_web_search_tool_choice_becomes_auto_when_other_tools_ship() {
    for choice in [
        json!({"type": "web_search"}),
        json!({"type": "web_search_preview"}),
        json!({"type": "web_search_preview_2025_03_11"}),
    ] {
        // Arrange
        let req = with_tool_choice(codex_request(), choice.clone());

        // Act
        let bodies = anthropic_shaped_bodies(&req);

        // Assert
        for (lane, body) in &bodies {
            assert_eq!(
                body["tool_choice"],
                json!({"type": "auto"}),
                "{lane} {choice}: {body}"
            );
        }
    }
}

#[test]
fn tool_choices_that_do_not_name_the_hosted_web_search_are_unchanged() {
    for (choice, expected) in [
        (json!("auto"), json!({"type": "auto"})),
        (json!("required"), json!({"type": "any"})),
        (
            json!({"type": "function", "function": {"name": "shell"}}),
            json!({"type": "tool", "name": "shell"}),
        ),
        (
            json!({"type": "tool", "name": "web_search"}),
            json!({"type": "tool", "name": "web_search"}),
        ),
    ] {
        // Arrange -- the hosted tool is still withheld beside these choices.
        let req = with_tool_choice(codex_request(), choice.clone());

        // Act
        let bodies = anthropic_shaped_bodies(&req);

        // Assert
        for (lane, body) in &bodies {
            assert_eq!(body["tool_choice"], expected, "{lane} {choice}: {body}");
        }
    }
}

#[test]
fn the_withhold_is_declared_at_the_tool_index_and_the_tool_choice() {
    // Arrange
    let tap = WireTap::admitted();
    let mut req = with_tool_choice(codex_request(), json!({"type": "web_search"}));
    req.routectl_internal.wire_tap = Some(tap.clone());

    // Act
    let _ = anthropic_api_body(&req);

    // Assert
    let edits: Vec<(EditKind, String)> = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| e.site() == EditSite::HostedToolWithhold)
        .map(|e| (e.kind(), e.path().to_string()))
        .collect();
    assert_eq!(
        edits,
        [
            (EditKind::Remove, "/tools/2".to_string()),
            (EditKind::Rewrite, "/tool_choice".to_string()),
        ]
    );
}

#[test]
fn an_anthropic_request_carrying_the_hosted_web_search_counts_one_drop() {
    // Arrange -- two hosted search tools and a choice naming one are still
    // one withholding request.
    let req = with_tool_choice(
        request_with_tools(vec![
            ToolDef::Other(codex_web_search()),
            ToolDef::Other(json!({"type": "web_search_preview"})),
            function_tool("shell"),
        ]),
        json!({"type": "web_search"}),
    );

    // Act
    let before = drop_count(crate::anthropic_api::LANE);
    let _ = anthropic_api_body(&req);
    let after = drop_count(crate::anthropic_api::LANE);

    // Assert
    assert_eq!(after - before, 1);
}

#[test]
fn a_request_with_only_anthropic_web_search_counts_and_reports_nothing() {
    // Arrange -- positive control for the count and the report.
    let report = TranslationReport::default();
    let mut req = request_with_tools(vec![
        ToolDef::Other(json!({"type": "web_search_20250305", "name": "web_search"})),
        function_tool("shell"),
    ]);
    req.routectl_internal.translation_report = Some(report.clone());

    // Act
    let before = drop_count(crate::anthropic_api::LANE);
    let _ = anthropic_api_body(&req);
    let after = drop_count(crate::anthropic_api::LANE);

    // Assert
    assert_eq!(after, before);
    assert!(report.take().is_empty());
}

#[test]
fn a_bedrock_invoke_withhold_counts_once_on_its_own_lane() {
    // Arrange
    let req = codex_request();

    // Act
    let anthropic_before = drop_count(crate::anthropic_api::LANE);
    let invoke_before = drop_count(crate::bedrock::invoke::LANE);
    let body = bedrock_invoke_body(&req);
    let anthropic_after = drop_count(crate::anthropic_api::LANE);
    let invoke_after = drop_count(crate::bedrock::invoke::LANE);

    // Assert
    assert_no_hosted_web_search_on_wire("bedrock-invoke", &body, 2);
    assert_eq!(invoke_after - invoke_before, 1);
    assert_eq!(anthropic_after, anthropic_before);
}

#[test]
fn the_hosted_web_search_withhold_is_reported_under_the_withheld_type_key() {
    for (req, key) in [
        (codex_request(), "web_search"),
        (
            with_tool_choice(
                request_with_tools(vec![function_tool("shell")]),
                json!({"type": "web_search_preview"}),
            ),
            "web_search_preview",
        ),
    ] {
        for lane in ["anthropic-api", "bedrock-invoke"] {
            // Arrange -- the tool withhold and the choice-only withhold.
            let report = TranslationReport::default();
            let mut req = req.clone();
            req.routectl_internal.translation_report = Some(report.clone());

            // Act
            let _ = match lane {
                "anthropic-api" => anthropic_api_body(&req),
                _ => bedrock_invoke_body(&req),
            };

            // Assert -- the key the router derives from the same tool type.
            assert_eq!(report.take(), vec![withheld(key)], "{lane}");
        }
    }
}

#[test]
fn a_request_withholding_both_hosted_tools_reports_each_key_once() {
    // Arrange
    let report = TranslationReport::default();
    let mut req = request_with_tools(vec![
        ToolDef::Other(
            json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"}),
        ),
        ToolDef::Other(codex_web_search()),
        function_tool("shell"),
    ]);
    req.routectl_internal.translation_report = Some(report.clone());

    // Act
    let body = anthropic_api_body(&req);

    // Assert
    assert_no_hosted_web_search_on_wire("anthropic-api", &body, 1);
    assert_eq!(wire_tool_names(&body), ["shell"]);
    assert_eq!(report.take(), vec![withheld("mcp"), withheld("web_search")]);
}

#[test]
fn a_background_probe_carrying_the_hosted_web_search_counts_and_reports_nothing() {
    // Arrange
    let report = TranslationReport::default();
    let mut probe = codex_request();
    probe.routectl_internal.background_probe = true;
    probe.routectl_internal.translation_report = Some(report.clone());

    // Act
    let anthropic_before = drop_count(crate::anthropic_api::LANE);
    let invoke_before = drop_count(crate::bedrock::invoke::LANE);
    let bodies = anthropic_shaped_bodies(&probe);
    let anthropic_after = drop_count(crate::anthropic_api::LANE);
    let invoke_after = drop_count(crate::bedrock::invoke::LANE);

    // Assert -- withheld from the wire all the same.
    for (lane, body) in &bodies {
        assert_no_hosted_web_search_on_wire(lane, body, 2);
        assert_eq!(wire_tool_names(body), ["shell", "apply_patch"], "{lane}");
    }
    assert_eq!(anthropic_after, anthropic_before);
    assert_eq!(invoke_after, invoke_before);
    assert!(report.take().is_empty());
}

#[test]
fn the_withhold_warns_once_per_request_with_counts_only() {
    // Arrange
    let req = with_tool_choice(
        request_with_tools(vec![
            ToolDef::Other(
                json!({"type": "web_search", "filters": {"allowed_domains": ["sentinel-domain.example"]}}),
            ),
            ToolDef::Other(json!({"type": "web_search_preview"})),
            function_tool("shell"),
        ]),
        json!({"type": "web_search"}),
    );

    // Act
    let events = routectl_testkit::capture_events(|| {
        let _ = anthropic_api_body(&req);
    });

    // Assert
    let warns: Vec<_> = events
        .iter()
        .filter(|e| {
            e.level == tracing::Level::WARN && e.message.contains("hosted web search tool withheld")
        })
        .collect();
    assert_eq!(warns.len(), 1, "one WARN per request; got: {events:?}");
    assert_eq!(warns[0].field("count"), Some("2"));
    assert_eq!(warns[0].field("tool_choice_withheld"), Some("true"));
    assert!(!format!("{events:?}").contains("sentinel-domain"));
}

/// Assembles one Anthropic-shaped wire body from a request.
type Seam = fn(&ChatRequest) -> Value;

/// The body an Anthropic client sent, the request the ingress makes of it,
/// and that request assembled on each Anthropic-shaped seam with its declared
/// request edits.
fn fidelity_lane_findings(client: &Value) -> Vec<(&'static str, Vec<String>)> {
    let seams: [(&'static str, Seam); 3] = [
        ("anthropic-api", |req| {
            crate::anthropic_api::request::normalize("test", req, false, None, false, true, false)
                .expect("anthropic-api body assembles")
        }),
        ("anthropic-api mantle", |req| {
            crate::anthropic_api::request::normalize("test", req, false, None, false, true, true)
                .expect("mantle body assembles")
        }),
        ("bedrock-invoke", bedrock_invoke_body),
    ];
    seams
        .into_iter()
        .map(|(lane, assemble)| {
            let tap = WireTap::admitted();
            let mut req: ChatRequest =
                serde_json::from_value(client.clone()).expect("fixture is a canonical request");
            req.routectl_internal.provenance = RequestProvenance::AnthropicIngress;
            req.routectl_internal.wire_tap = Some(tap.clone());
            let sent = assemble(&req);
            let contents = tap.take_request();
            let outcome = diff(
                client,
                &sent,
                LaneClass::Fidelity,
                contents.edits(Leg::Request),
            );
            let tool_findings = outcome
                .findings
                .iter()
                .map(|f| f.path.as_str().to_string())
                .filter(|path| path.starts_with("/tools") || path.starts_with("/tool_choice"))
                .collect();
            (lane, tool_findings)
        })
        .collect()
}

#[test]
fn a_fidelity_lane_withhold_leaves_no_undeclared_tools_difference() {
    let function = json!({
        "name": "shell",
        "description": "run",
        "input_schema": {"type": "object", "properties": {"cmd": {"type": "string"}}}
    });
    let mcp = json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"});
    for (name, tools, tool_choice) in [
        (
            "only the hosted web search",
            json!([codex_web_search()]),
            None,
        ),
        ("only the hosted mcp tool", json!([mcp]), None),
        (
            "only the hosted web search, auto",
            json!([codex_web_search()]),
            Some(json!({"type": "auto"})),
        ),
        (
            "function tools then the hosted web search",
            json!([function, codex_web_search()]),
            Some(json!({"type": "auto"})),
        ),
    ] {
        // Arrange -- the body an Anthropic client sent.
        let mut client = json!({
            "model": "claude-x",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "hi"}],
            "tools": tools,
        });
        if let Some(choice) = tool_choice {
            client["tool_choice"] = choice;
        }

        // Act
        let findings = fidelity_lane_findings(&client);

        // Assert -- every difference under the tools is a declared edit.
        for (lane, paths) in findings {
            assert!(paths.is_empty(), "{name} on {lane}: undeclared {paths:?}");
        }
    }
}
