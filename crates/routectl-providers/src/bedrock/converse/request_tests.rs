//! Tests for `super::request::translate` and the orchestrator-level
//! contracts: cross-module wiring (system + messages + tools +
//! extras), Role::Tool error propagation, breakpoint validation, and
//! end-to-end shape assertions.
//!
//! Lives in a sibling file so `request.rs` stays under the project's
//! 800-line ceiling. Imported via `#[path = "request_tests.rs"]
//! mod tests;` from `request.rs`.

use super::super::normalize_request;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use crate::sampling_drop_guard::test_support::{sampling_drops, sole_sampling_drop};
use routectl_core::cache_control::CacheControl;
use routectl_core::system_content::SystemBlock;
use routectl_core::{
    ChatRequest, ContentPart, CustomTool, KnownContentPart, Message, MessageContent,
    ReasoningConfig, Role, SystemContent, ToolDef,
};
use serde_json::json;

fn fake_cfg() -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test-converse".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-haiku-4-5".into(),
        api_shape: BedrockApiShape::Converse,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn user_msg(text: &str) -> Message {
    Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

#[test]
fn plain_user_message_round_trips_through_converse_request() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hello world")].into(),
        max_tokens: Some(1024),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    assert_eq!(
        body["messages"][0]["role"], "user",
        "expected user role in messages, got {body}"
    );
    assert_eq!(body["messages"][0]["content"][0]["text"], "hello world");
    assert_eq!(body["inferenceConfig"]["maxTokens"], 1024);
    // No system, no toolConfig, no additionalModelRequestFields.
    assert!(body.get("system").is_none(), "got: {body}");
    assert!(body.get("toolConfig").is_none(), "got: {body}");
    assert!(
        body.get("additionalModelRequestFields").is_none(),
        "got: {body}"
    );
}

#[test]
fn system_string_serializes_as_array_of_text_blocks() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        system: Some(SystemContent::Text("be helpful".into())),
        messages: vec![user_msg("hi")].into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let sys = body["system"].as_array().expect("system must be array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0], json!({"text": "be helpful"}));
}

/// Pin: a blank canonical system never reaches the Converse wire -- the
/// serialized body carries no `system` key for any blank shape.
#[test]
fn blank_canonical_system_serializes_no_system_key() {
    let blank = |text: &str| SystemBlock {
        kind: "text".into(),
        text: text.into(),
        cache_control: None,
        citations: None,
        extras: serde_json::Map::new(),
    };
    for system in [
        SystemContent::Text(String::new()),
        SystemContent::Text("   \n\t ".into()),
        SystemContent::Blocks(vec![blank(""), blank("  \n")]),
    ] {
        // Arrange
        let cfg = fake_cfg();
        let req = ChatRequest {
            model: "anthropic.claude-haiku-4-5".into(),
            system: Some(system),
            messages: vec![user_msg("hi")].into(),
            ..Default::default()
        };

        // Act
        let body = normalize_request(&cfg, &req).unwrap();

        // Assert
        assert!(
            body.get("system").is_none(),
            "a blank canonical system must emit no system key: {body}"
        );
    }
}

#[test]
fn system_blocks_with_cache_control_emit_cache_point_after_text() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        system: Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "context block".into(),
            cache_control: Some(CacheControl::ephemeral_1h()),
            citations: None,
            extras: serde_json::Map::new(),
        }])),
        messages: vec![user_msg("hi")].into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let sys = body["system"].as_array().expect("system must be array");
    assert_eq!(sys.len(), 2, "expected text + cachePoint, got {body}");
    assert_eq!(sys[0], json!({"text": "context block"}));
    assert_eq!(
        sys[1],
        json!({"cachePoint": {"type": "default", "ttl": "1h"}})
    );
}

#[test]
fn legacy_system_message_is_lifted_into_top_level_system() {
    // Arrange: a direct caller (no ingress) sends `[{role:"system",
    // ...}, {role:"user", ...}]` with no top-level `req.system`.
    // Without lifting, the Converse egress would silently drop the
    // system prompt because Role::System messages skip the
    // build_messages loop.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            Message {
                refusal: None,
                role: Role::System,
                content: MessageContent::Text("be helpful".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            user_msg("hi"),
        ]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let sys = body["system"].as_array().expect("system must be array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0], json!({"text": "be helpful"}));
    // The user message is still present; system isn't duplicated
    // into the messages array.
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["role"], "user");
}

#[test]
fn custom_tool_translates_to_converse_tool_def() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("weather?")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "get_weather".into(),
            description: Some("look up weather".into()),
            input_schema: json!({"type": "object", "properties": {"loc": {"type": "string"}}}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let tools = body["toolConfig"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    let spec = &tools[0]["toolSpec"];
    assert_eq!(spec["name"], "get_weather");
    assert_eq!(spec["description"], "look up weather");
    assert_eq!(spec["inputSchema"]["json"]["type"], "object");
}

#[test]
fn tool_with_cache_control_emits_sibling_cache_point_in_tools_array() {
    // Arrange: AWS toolConfig.tools is a union of {toolSpec} and
    // {cachePoint} entries. A cached tool must produce two adjacent
    // entries -- the spec, then the cache marker.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "calc".into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: Some(CacheControl::ephemeral_1h()),
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let tools = body["toolConfig"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2, "expected spec + cachePoint, got {body}");
    assert_eq!(tools[0]["toolSpec"]["name"], "calc");
    assert_eq!(
        tools[1]["cachePoint"],
        json!({"type": "default", "ttl": "1h"})
    );
}

#[test]
fn anthropic_builtin_tool_dropped_under_non_strict() {
    // Arrange: a builtin tool (web_search) arrives via ToolDef::Other
    // -- canonical considers it an Anthropic builtin, no Converse
    // equivalent, drop with warn.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("search?")].into(),
        tools: Some(vec![
            ToolDef::Other(json!({
                "type": "web_search_20250901",
                "name": "web_search",
            })),
            ToolDef::Custom(CustomTool {
                name: "ok_tool".into(),
                description: None,
                input_schema: json!({"type": "object"}),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            }),
        ]),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    // Assert: only the Custom tool survives.
    let tools = body["toolConfig"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "got: {body}");
    assert_eq!(tools[0]["toolSpec"]["name"], "ok_tool");
}

#[test]
fn tool_choice_string_auto_translates_to_aws_auto_object() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "calc".into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        tool_choice: Some(json!("auto")),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    assert_eq!(body["toolConfig"]["toolChoice"], json!({"auto": {}}));
}

#[test]
fn tool_choice_anthropic_object_translates_to_specific_tool() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "calc".into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        tool_choice: Some(json!({"type":"tool","name":"calc"})),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    assert_eq!(
        body["toolConfig"]["toolChoice"],
        json!({"tool": {"name": "calc"}})
    );
}

#[test]
fn tool_choice_with_empty_name_drops_field() {
    // Arrange: each name extraction site (Anthropic-shape `tool`,
    // OpenAI-shape `function`, Converse-shape `tool` passthrough)
    // must drop the field rather than emit `{tool:{name:""}}` --
    // AWS rejects the empty-name shape with a 400.
    for tc in [
        json!({"type":"tool","name":""}),
        json!({"type":"tool"}),
        json!({"type":"function","function":{"name":""}}),
        json!({"type":"function","function":{}}),
        json!({"tool":{"name":""}}),
        json!({"tool":{}}),
    ] {
        let cfg = fake_cfg();
        let req = ChatRequest {
            model: "anthropic.claude-haiku-4-5".into(),
            messages: vec![user_msg("hi")].into(),
            tools: Some(vec![ToolDef::Custom(CustomTool {
                name: "calc".into(),
                description: None,
                input_schema: json!({"type": "object"}),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            })]),
            tool_choice: Some(tc.clone()),
            ..Default::default()
        };
        let body = normalize_request(&cfg, &req).unwrap();
        assert!(
            body["toolConfig"].get("toolChoice").is_none(),
            "expected toolChoice dropped for {tc:?}, got {body}"
        );
    }
}

#[test]
fn thinking_config_lands_in_additional_model_request_fields() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        // Sized above Anthropic's legacy-thinking floor
        // (`max_tokens > 1024`); the gate in
        // `anthropic_api::request::build_thinking` would otherwise
        // drop thinking. Bedrock Converse shares the same helper,
        // so this constraint is identical on AWS.
        max_tokens: Some(2048),
        reasoning: Some(ReasoningConfig {
            effort: Some("high".into()),
            max_tokens: None,
            exclude: None,
            enabled: Some(true),
        }),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    // Assert: legacy thinking shape with budget_tokens.
    let bag = body
        .get("additionalModelRequestFields")
        .expect("expected additionalModelRequestFields, got {body}");
    let thinking = bag.get("thinking").expect("expected thinking in bag");
    assert_eq!(thinking["type"], "enabled");
    // table("high")=24576 clamped to window ceiling max_tokens-1 = 2047.
    assert_eq!(thinking["budget_tokens"], 2047);
}

/// Bedrock Converse routes through `anthropic_api::request::build_thinking`
/// for the `thinking` value placed into `additionalModelRequestFields`,
/// so the legacy-thinking floor introduced for the Anthropic egress
/// must drop the thinking key on AWS Converse too. Mirror of
/// `small_max_tokens_drops_legacy_thinking` in
/// `anthropic_api/request.rs::tests`. Without this pin, a future
/// refactor that wired Converse to a separate thinking builder
/// could silently re-introduce the upstream 400 on probe-sized
/// requests routed through Bedrock.
#[test]
fn small_max_tokens_drops_legacy_thinking_in_bedrock_converse() {
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        max_tokens: Some(64),
        reasoning: Some(ReasoningConfig {
            effort: Some("high".into()),
            max_tokens: None,
            exclude: None,
            enabled: Some(true),
        }),
        ..Default::default()
    };
    let body = normalize_request(&cfg, &req).unwrap();
    // The bag may be absent entirely when thinking is its only
    // contents (Converse skips serializing an empty bag) OR may be
    // present with `thinking` missing. Either form proves the drop.
    let thinking_present = body
        .get("additionalModelRequestFields")
        .and_then(|bag| bag.get("thinking"))
        .is_some();
    assert!(
        !thinking_present,
        "thinking must be absent on probe-sized requests via Bedrock Converse; got body: {body}"
    );
}

#[test]
fn tool_use_block_in_assistant_content_translates_to_aws_tool_use_block() {
    // Arrange: an assistant turn with a tool_use Parts block, as
    // would arrive on a multi-turn replay.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("calculate 2+2"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Text {
                        text: "computing".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::ToolUse {
                        id: "tu_abc".into(),
                        name: "calc".into(),
                        input: json!({"expr": "2+2"}),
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
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let assistant = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message present");
    let blocks = assistant["content"].as_array().unwrap();
    // First text, then toolUse
    assert_eq!(blocks[0]["text"], "computing");
    assert_eq!(blocks[1]["toolUse"]["toolUseId"], "tu_abc");
    assert_eq!(blocks[1]["toolUse"]["name"], "calc");
    assert_eq!(blocks[1]["toolUse"]["input"], json!({"expr": "2+2"}));
}

#[test]
fn assistant_text_after_tool_use_is_stripped() {
    // Arrange: claude 4 occasionally emits a transition text
    // block after `tool_use`. Bedrock + Anthropic both reject
    // that shape on echo with "tool_use ids were found without
    // tool_result blocks immediately after". Mirror the
    // anthropic_api egress's strip behavior here.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("calc 2+2"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Text {
                        text: "computing".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::ToolUse {
                        id: "tu_x".into(),
                        name: "calc".into(),
                        input: json!({"expr": "2+2"}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::Text {
                        text: "Sure! On it.".into(),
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
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    // Assert: the trailing transition text MUST be dropped.
    let assistant = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message present");
    let blocks = assistant["content"].as_array().unwrap();
    assert_eq!(
        blocks.len(),
        2,
        "expected text + toolUse, trailing text dropped; got {body}"
    );
    assert_eq!(blocks[0]["text"], "computing");
    assert!(blocks[1].get("toolUse").is_some(), "got: {body}");
}

#[test]
fn tool_message_with_id_emits_user_role_with_tool_result() {
    // Arrange: canonical Role::Tool message with a tool_call_id
    // produces a synthesized user-role message carrying a
    // toolResult block; the toolUseId on the wire matches the
    // canonical tool_call_id verbatim.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("calc 2+2"),
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Text("4".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("toolu_X".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let messages = body["messages"].as_array().unwrap();
    // Find the tool-result-bearing message (it lands as role: user).
    let tool_msg = messages
        .iter()
        .find(|m| {
            m["content"]
                .as_array()
                .is_some_and(|c| c.iter().any(|b| b.get("toolResult").is_some()))
        })
        .expect("expected synthesized tool_result message");
    assert_eq!(tool_msg["role"], "user");
    let tool_result = tool_msg["content"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|b| b.get("toolResult"))
        .expect("toolResult block");
    assert_eq!(tool_result["toolUseId"], "toolu_X");
    assert_eq!(tool_result["content"][0]["text"], "4");
}

/// A `Role::Tool` turn with no usable id forwards `toolUseId: ""`: no
/// routectl step after translation reads the id (coalescing, the dummy
/// toolConfig backfill and the cache point are id-blind), so only the
/// upstream can object to it.
#[test]
fn tool_message_without_id_forwards_an_empty_tool_use_id() {
    for (row, tool_call_id) in [("absent", None), ("empty", Some(String::new()))] {
        // Arrange
        let cfg = fake_cfg();
        let req = ChatRequest {
            model: "anthropic.claude-haiku-4-5".into(),
            messages: vec![
                user_msg("calc 2+2"),
                Message {
                    refusal: None,
                    role: Role::Tool,
                    content: MessageContent::Text("result".into()),
                    reasoning: None,
                    reasoning_details: vec![],
                    name: None,
                    tool_call_id,
                    tool_calls: None,
                    extras: serde_json::Map::new(),
                },
            ]
            .into(),
            ..Default::default()
        };

        // Act
        let body = normalize_request(&cfg, &req)
            .unwrap_or_else(|e| panic!("{row} tool_call_id must forward, got: {e}"));

        // Assert
        let tool_result = body["messages"][0]["content"]
            .as_array()
            .expect("content array")
            .iter()
            .find_map(|b| b.get("toolResult"))
            .unwrap_or_else(|| panic!("{row}: toolResult block in {body}"));
        assert_eq!(tool_result["toolUseId"], "", "{row} tool_call_id");
        assert_eq!(
            tool_result["content"][0]["text"], "result",
            "{row} tool_call_id"
        );
    }
}

#[test]
fn openai_shape_tool_history_without_tools_backfills_dummy_tool() {
    // Arrange: an OpenAI-shape transcript -- assistant `tool_calls` plus a
    // Role::Tool result -- carries tool blocks that only exist on the wire
    // after translation, NOT on any canonical `req.tools` (which is None).
    // Bedrock rejects such a request unless toolConfig offers a tool, so a
    // single reserved dummy toolSpec must be backfilled.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("calc 2+2"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Text(String::new()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "calc", "arguments": "{\"expr\":\"2+2\"}"}
                })]),
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Text("4".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("call_1".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        // No tools on the canonical request -- detection must read the
        // TRANSLATED Converse messages, not `req.tools`.
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let tools = body["toolConfig"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "expected one dummy toolSpec; got {body}");
    let spec = &tools[0]["toolSpec"];
    assert_eq!(spec["name"], "routectl__history_compat_noop");
    assert_eq!(
        spec["description"],
        "history compatibility only; do not call"
    );
    assert_eq!(
        spec["inputSchema"]["json"],
        json!({"type": "object", "properties": {}})
    );
    // The dummy must not force tool use.
    assert!(
        body["toolConfig"].get("toolChoice").is_none(),
        "dummy backfill must leave toolChoice auto/absent; got {body}"
    );
}

#[test]
fn no_tools_and_no_tool_history_emits_no_tool_config() {
    // Arrange: a plain transcript with no tools and no tool blocks must
    // NOT get a false-positive dummy backfill.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hello")].into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    assert!(
        body.get("toolConfig").is_none(),
        "no tools + no history must emit no toolConfig; got {body}"
    );
}

#[test]
fn document_content_block_translates_to_aws_document_block() {
    // Arrange: canonical Document part in a user turn produces an
    // AWS `{document: {format, name, source: {bytes}}}` block. AWS
    // also requires a companion {text} block in the same message;
    // when canonical doesn't supply one, the egress prepends a
    // non-empty placeholder Text so AWS accepts the shape (Converse
    // refuses an empty text block). Forward-compat over rejection.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Document {
                source: json!({
                    "type": "base64",
                    "media_type": "application/pdf",
                    "data": "JVBERi0xLjQK",
                }),
                title: Some("report.pdf".into()),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            })]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let blocks = body["messages"][0]["content"].as_array().unwrap();
    // 2 blocks: synthetic non-empty text sibling + document.
    assert_eq!(blocks.len(), 2, "got {body}");
    assert_eq!(blocks[0]["text"], ".", "got {body}");
    let doc = &blocks[1]["document"];
    assert_eq!(doc["format"], "pdf", "got {body}");
    // AWS's document.name prose allows alphanumerics, single whitespace,
    // hyphens, parentheses and square brackets -- not dots, and not
    // underscores. `report.pdf` therefore sanitizes to `report-pdf`.
    assert_eq!(doc["name"], "report-pdf", "got {body}");
    assert_eq!(doc["source"]["bytes"], "JVBERi0xLjQK", "got {body}");
}

#[test]
fn dropped_image_url_with_cache_control_does_not_emit_orphan_cache_point() {
    // Arrange: a non-data-URI image_url carries no inline bytes the JSON
    // Converse wire can carry, so the translator drops it. When such a
    // dropped block carries cache_control, the loop must NOT emit a stray
    // {cachePoint} entry -- AWS rejects a cachePoint without a preceding
    // content block.
    //
    // (ContentPart::Other no longer exercises this path: it now passes
    // through as a single-key union rather than dropping, so this guard
    // uses a surface that still drops.)
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![
                ContentPart::Known(KnownContentPart::ImageUrl {
                    image_url: json!({"url": "https://example.com/x.png"}),
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Text {
                    text: "anchor".into(),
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
        }]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    // Assert: the dropped image_url must not leave behind a cachePoint
    // sibling. Only the surviving Text block is emitted.
    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "expected only text, got {body}");
    assert_eq!(blocks[0]["text"], "anchor");
}

/// A canonical `ContentPart::Other` re-wraps as the AWS single-key union
/// on the Converse request so a block preserved on a prior response turn
/// replays instead of being dropped.
#[test]
fn other_content_part_passes_through_as_single_key_union() {
    use serde_json::Map;
    let cfg = fake_cfg();
    let mut extras = Map::new();
    extras.insert("format".into(), json!("mp4"));
    extras.insert("source".into(), json!({"bytes": "AAAA"}));
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![ContentPart::Other {
                type_tag: "video".into(),
                cache_control: None,
                extras,
            }]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "got {body}");
    assert_eq!(
        blocks[0],
        json!({"video": {"format": "mp4", "source": {"bytes": "AAAA"}}}),
        "got {body}"
    );
}

/// An `Other` with empty extras emits `{"<tag>": {}}` faithfully rather
/// than a bare tag or a dropped block.
#[test]
fn other_content_part_empty_extras_emits_empty_object() {
    use serde_json::Map;
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![ContentPart::Other {
                type_tag: "citationsContent".into(),
                cache_control: None,
                extras: Map::new(),
            }]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "got {body}");
    assert_eq!(blocks[0], json!({"citationsContent": {}}), "got {body}");
}

/// An `Other` carrying cache_control passes through AND is immediately
/// followed by its sibling `{cachePoint}` block -- the passthrough block
/// is now the "preceding content block" that makes the cachePoint legal.
#[test]
fn other_content_part_with_cache_control_emits_sibling_cache_point() {
    use serde_json::Map;
    let cfg = fake_cfg();
    let mut extras = Map::new();
    extras.insert("format".into(), json!("mp4"));
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![ContentPart::Other {
                type_tag: "video".into(),
                cache_control: Some(CacheControl::ephemeral_5m()),
                extras,
            }]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2, "expected [other, cachePoint], got {body}");
    assert_eq!(blocks[0], json!({"video": {"format": "mp4"}}), "got {body}");
    assert_eq!(blocks[1]["cachePoint"]["type"], "default", "got {body}");
}

/// A preserved `Other` must NOT fire the old drop WARN, and MUST log the
/// passthrough at debug level. Pins the log-level change so a future edit
/// that re-drops Other is caught.
#[test]
fn preserved_other_logs_passthrough_not_drop() {
    use serde_json::Map;
    let cfg = fake_cfg();
    let mut extras = Map::new();
    extras.insert("format".into(), json!("mp4"));
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![ContentPart::Other {
                type_tag: "video".into(),
                cache_control: None,
                extras,
            }]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let events = routectl_testkit::capture_events(|| {
        let _ = normalize_request(&cfg, &req).unwrap();
    });

    // The passthrough line is the capture-is-live control for the absence
    // check: the same translation emits it.
    let passthrough: Vec<_> = events
        .iter()
        .filter(|e| {
            e.message == "passing ContentPart::Other through Converse egress as single-key union"
        })
        .collect();
    assert_eq!(
        passthrough.len(),
        1,
        "a preserved Other must log the passthrough once; captured {events:?}"
    );
    assert_eq!(passthrough[0].level, tracing::Level::DEBUG);
    assert_eq!(passthrough[0].field("type_tag"), Some("video"));
    assert!(
        !events
            .iter()
            .any(|e| e.message.contains("dropping unknown ContentPart::Other")),
        "a preserved Other must not fire the drop WARN; captured {events:?}"
    );
}

#[test]
fn tool_result_image_content_uses_image_variant_not_json_wrap() {
    // Arrange: canonical tool_result with an Anthropic-shape image
    // block in its content array. AWS expects the multimodal
    // variant `{image: {format, source: {bytes}}}`, NOT a {json:
    // ...} wrap (Claude 3+ rejects the latter).
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![ContentPart::Known(
                KnownContentPart::ToolResult {
                    tool_use_id: "tu_img".into(),
                    content: json!([
                        {"type": "text", "text": "see attached"},
                        {
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/png",
                                "data": "AAAA"
                            }
                        }
                    ]),
                    is_error: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                },
            )]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let arr = body["messages"][0]["content"][0]["toolResult"]["content"]
        .as_array()
        .unwrap();
    assert_eq!(arr.len(), 2, "got {body}");
    assert_eq!(arr[0]["text"], "see attached", "got {body}");
    let img = &arr[1]["image"];
    assert_eq!(img["format"], "png", "got {body}");
    assert_eq!(img["source"]["bytes"], "AAAA", "got {body}");
}

#[test]
fn cache_control_breakpoint_validation_runs_in_converse_path() {
    // Arrange: 5 breakpoints exceeds the cap; the
    // cache_control::validate call must surface a clean
    // Validation error rather than letting the body ship upstream.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![
                ContentPart::Known(KnownContentPart::Text {
                    text: "a".into(),
                    citations: None,
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Text {
                    text: "b".into(),
                    citations: None,
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Text {
                    text: "c".into(),
                    citations: None,
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Text {
                    text: "d".into(),
                    citations: None,
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Text {
                    text: "e".into(),
                    citations: None,
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                }),
            ]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let err = normalize_request(&cfg, &req).unwrap_err();

    assert!(
        err.to_string().contains("breakpoints"),
        "expected breakpoint cap error; got: {err}"
    );
}

#[test]
fn additional_model_response_field_paths_opts_in_to_stop_sequence_lift() {
    // Arrange: routectl always asks AWS to surface
    // `additionalModelResponseFields["stop_sequence"]` so the canonical
    // `matched_stop_sequence` round-trips through Converse the same
    // way it does through Invoke. AWS silently ignores absent JSON
    // pointers, so the same opt-in is safe for non-Anthropic models.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let paths = body
        .get("additionalModelResponseFieldPaths")
        .expect("expected additionalModelResponseFieldPaths in body, got {body}")
        .as_array()
        .expect("expected array, got {body}");
    assert_eq!(paths.len(), 1, "got {body}");
    assert_eq!(paths[0], "/stop_sequence", "got {body}");
}

#[test]
fn additional_model_response_field_paths_emitted_for_non_anthropic_model() {
    // Arrange: a non-Anthropic Bedrock model id (e.g. Mistral on
    // Bedrock). The response-fields opt-in is wired unconditionally;
    // AWS docs guarantee absent JSON pointers are silently ignored so
    // a non-Anthropic upstream that doesn't populate `/stop_sequence`
    // simply omits the field on the response.
    let mut cfg = fake_cfg();
    cfg.model_id = "mistral.mistral-large-2407-v1:0".into();
    cfg.id = "bedrock:test-mistral-converse".into();
    let req = ChatRequest {
        model: "mistral.mistral-large-2407-v1:0".into(),
        messages: vec![user_msg("hi")].into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let paths = body
        .get("additionalModelResponseFieldPaths")
        .expect("expected additionalModelResponseFieldPaths in body, got {body}")
        .as_array()
        .expect("expected array, got {body}");
    assert_eq!(paths.len(), 1, "got {body}");
    assert_eq!(paths[0], "/stop_sequence", "got {body}");
}

/// Claude 4.x rejects a body carrying both sampling knobs. When the
/// caller sends both, temperature wins and topP is dropped.
#[test]
fn drops_top_p_when_temperature_also_set() {
    // Arrange
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        max_tokens: Some(256),
        temperature: Some(0.7),
        top_p: Some(0.9),
        ..Default::default()
    };

    // Act
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert
    assert_eq!(body["inferenceConfig"]["temperature"], 0.7, "got {body}");
    assert!(
        body["inferenceConfig"].get("topP").is_none(),
        "topP must be dropped when temperature is set, got {body}"
    );
}

/// With only top_p set the inference config carries topP and no temperature.
#[test]
fn keeps_top_p_when_temperature_unset() {
    // Arrange
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        max_tokens: Some(256),
        temperature: None,
        top_p: Some(0.9),
        ..Default::default()
    };

    // Act
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert
    assert_eq!(body["inferenceConfig"]["topP"], 0.9, "got {body}");
    assert!(
        body["inferenceConfig"].get("temperature").is_none(),
        "temperature must be absent when only top_p is set, got {body}"
    );
}

/// With only temperature set the inference config carries temperature
/// and no topP.
#[test]
fn keeps_temperature_when_top_p_unset() {
    // Arrange
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        max_tokens: Some(256),
        temperature: Some(0.3),
        top_p: None,
        ..Default::default()
    };

    // Act
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert
    assert_eq!(body["inferenceConfig"]["temperature"], 0.3, "got {body}");
    assert!(
        body["inferenceConfig"].get("topP").is_none(),
        "topP must be absent when only temperature is set, got {body}"
    );
}

/// A request carrying canonical sampling knobs the Converse envelope
/// cannot model emits one WARN naming them, and the body ships none of
/// them.
#[test]
fn sampling_fields_emit_one_debug_event_naming_dropped_fields() {
    // Arrange
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        max_tokens: Some(256),
        n: Some(3),
        seed: Some(42),
        logprobs: Some(true),
        top_logprobs: Some(5),
        logit_bias: Some(serde_json::json!({"1": -100})),
        presence_penalty: Some(0.5),
        frequency_penalty: Some(0.25),
        ..Default::default()
    };

    // Act
    let mut body = None;
    let events = routectl_testkit::capture_events(|| {
        body = Some(normalize_request(&cfg, &req).unwrap());
    });
    let body = body.expect("normalize ran inside the capture");

    // Assert
    assert!(body.get("n").is_none(), "got {body}");
    // This egress honors none of the seven, so the event names all of them --
    // unaffected by any other egress gaining a translation.
    let warn = sole_sampling_drop(&events, &cfg.id);
    assert_eq!(
        warn.field("dropped_fields"),
        Some(
            r#"["n", "seed", "logprobs", "top_logprobs", "logit_bias", "presence_penalty", "frequency_penalty"]"#
        )
    );
    assert_eq!(warn.field("dropped_count"), Some("7"));
}

/// The sampling drop event stays silent when the request carries none of the
/// seven knobs.
#[test]
fn no_sampling_warn_when_no_sampling_field_set() {
    // Arrange
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        max_tokens: Some(256),
        ..Default::default()
    };
    let control_cfg = BedrockConfig {
        id: "bedrock:sampling-control".into(),
        ..fake_cfg()
    };
    let control = ChatRequest {
        n: Some(3),
        ..req.clone()
    };

    // Act
    let events = routectl_testkit::capture_events(|| {
        let _ = normalize_request(&cfg, &req).unwrap();
        let _ = normalize_request(&control_cfg, &control).unwrap();
    });

    // Assert: the control's dropped `n` proves the capture saw the callsite.
    sole_sampling_drop(&events, &control_cfg.id);
    assert!(
        sampling_drops(&events, &cfg.id).is_empty(),
        "no sampling field must mean no sampling drop event; captured {events:?}"
    );
}
