//! Mid-conversation tool changes on each egress.
//!
//! A client announces a tool added or removed mid-conversation as a
//! `tool_addition` / `tool_removal` block inside an in-band `role: "system"`
//! turn. The canonical model has no type for it: the block deserializes as
//! `ContentPart::Other` and rides inside a `Role::System` message. Every lane
//! below receives the same request (a top-level system plus that turn).
//!
//! - anthropic-api forwards the turn in place, block and text verbatim, and
//!   leaves the upstream to accept or refuse the block.
//! - Bedrock Invoke never ships an in-band system turn: it lifts every system
//!   turn, plain or not, and appends its text to the top-level system, which
//!   carries text only. The `tool_addition` block is LOST from the Invoke body
//!   and counted as a translation drop on that lane. Nothing refuses locally.
//! - From the Anthropic ingress, openai-compat keeps the system turn in place
//!   with its text and drops the block, counted once; the Responses and
//!   Gemini egresses deliver the text without the block.

#![cfg(any(
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]

use routectl_core::{
    ChatRequest, Message, MessageContent, Provider, Role, content_part::ContentPart,
    system_content::SystemContent,
};
use serde_json::{Value, json};

const TOP_LEVEL_SYSTEM: &str = "you are a coding assistant";
const TOOL_CHANGE_TEXT: &str = "the lookup_weather tool is now available";
const ADDED_TOOL_NAME: &str = "lookup_weather";

fn message(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// The tool-change turn's content, decoded from client wire JSON through
/// `ContentPart`'s own deserializer so the block takes the shape ingress
/// gives it.
fn tool_change_parts() -> Vec<ContentPart> {
    let parts: Vec<ContentPart> = serde_json::from_value(json!([
        {"type": "tool_addition", "tools": [{"name": ADDED_TOOL_NAME}]},
        {"type": "text", "text": TOOL_CHANGE_TEXT},
    ]))
    .expect("client blocks decode");
    assert!(
        matches!(&parts[0], ContentPart::Other { type_tag, .. } if type_tag == "tool_addition"),
        "the tool-change block must decode as the forward-compat catchall: {parts:?}"
    );
    parts
}

/// A top-level system plus a tool-change system turn at `messages[1]`.
fn request_with_tool_change_turn() -> ChatRequest {
    ChatRequest {
        model: "claude-opus-4-8".into(),
        system: Some(SystemContent::Text(TOP_LEVEL_SYSTEM.into())),
        messages: vec![
            message(Role::User, MessageContent::Text("first".into())),
            message(Role::System, MessageContent::Parts(tool_change_parts())),
            message(Role::Assistant, MessageContent::Text("noted".into())),
            message(Role::User, MessageContent::Text("second".into())),
        ]
        .into(),
        max_tokens: Some(2048),
        ..Default::default()
    }
}

#[cfg(any(feature = "bedrock", feature = "openai-compat"))]
fn wire_roles(body: &Value) -> Vec<&str> {
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .map(|m| m["role"].as_str().expect("role string"))
        .collect()
}

#[cfg(feature = "bedrock")]
mod anthropic_shape_lanes {
    use super::*;
    use routectl_providers::anthropic_api::{
        AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
    };
    use routectl_providers::bedrock::{
        BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth::ResolvedCreds,
    };

    fn anthropic_api_provider() -> AnthropicApiProvider {
        AnthropicApiProvider::new(AnthropicApiConfig {
            id: "tool-change-anthropic".into(),
            auth: std::sync::Arc::new(routectl_core::StaticToken::new("test-key")),
            base_url: "https://api.anthropic.com".into(),
            anthropic_version: "2023-06-01".into(),
            auth_kind: AuthKind::ApiKey,
            header_extras: Vec::new(),
            user_agent: None,
            forward_client_headers: Vec::new(),
            context_management: false,
            session_id: None,
            cloak: CloakConfig::default(),
            use_forwarded_bearer: false,
            client_identity: false,
            mantle: None,
        })
    }

    fn bedrock_invoke_provider() -> BedrockProvider {
        let cfg = BedrockConfig {
            id: "tool-change-invoke".into(),
            region: "us-east-1".into(),
            model_id: "anthropic.claude-3-opus-20240229-v1:0".into(),
            api_shape: BedrockApiShape::Invoke,
            creds: BedrockCreds::BearerKey {
                key: "test-key".into(),
            },
            user_agent: None,
            header_extras: Vec::new(),
        };
        let resolved = ResolvedCreds::Bearer {
            key: "test-key".into(),
        };
        BedrockProvider::new(cfg, resolved).expect("canonical region")
    }

    /// anthropic-api carries the tool change: the system turn stays at its
    /// original position with the `tool_addition` block and the text, in order
    /// and verbatim. Also the positive control for the Invoke loss below: the
    /// same request does put both on a wire body.
    #[test]
    fn anthropic_api_carries_the_tool_change_turn_in_place() {
        // Arrange
        let req = request_with_tool_change_turn();

        // Act
        let body = anthropic_api_provider()
            .normalize_request(&req)
            .expect("anthropic-api normalize");

        // Assert
        assert_eq!(body["system"], TOP_LEVEL_SYSTEM);
        assert_eq!(
            wire_roles(&body),
            ["user", "system", "assistant", "user"],
            "got: {body}"
        );
        assert_eq!(
            body["messages"][1]["content"],
            json!([
                {"type": "tool_addition", "tools": [{"name": ADDED_TOOL_NAME}]},
                {"type": "text", "text": TOOL_CHANGE_TEXT},
            ])
        );
    }

    /// The `(bedrock-invoke, system_part_unrepresentable)` drop counter. No other
    /// test in this binary reaches the key.
    fn invoke_system_part_drops() -> u64 {
        routectl_providers::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == "bedrock-invoke" && e.drop_class == "system_part_unrepresentable")
            .map_or(0, |e| e.drop_count)
    }

    /// Counted LOSS on Bedrock Invoke: the tool-change turn's text is appended to
    /// the top-level system, the `tool_addition` block has no home there and is
    /// dropped, and the drop is counted once. The rest of the history keeps its
    /// order, with no in-band system turn.
    #[test]
    #[serial_test::serial(translation_drop_globals)]
    fn the_tool_change_turn_is_a_loss_on_bedrock_invoke() {
        // Arrange
        let req = request_with_tool_change_turn();

        // Act
        let before = invoke_system_part_drops();
        let body = bedrock_invoke_provider()
            .normalize_request(&req)
            .expect("bedrock invoke normalize");
        let after = invoke_system_part_drops();

        // Assert
        assert_eq!(
            body["system"],
            json!([
                {"type": "text", "text": TOP_LEVEL_SYSTEM},
                {"type": "text", "text": TOOL_CHANGE_TEXT},
            ])
        );
        assert_eq!(after - before, 1);
        assert_eq!(
            wire_roles(&body),
            ["user", "assistant", "user"],
            "got: {body}"
        );
        let wire = body.to_string();
        for lost in ["tool_addition", "\"tools\""] {
            assert!(
                !wire.contains(lost),
                "the Invoke body unexpectedly carries {lost:?}: {body}"
            );
        }
    }
}

/// The same request as it reaches a translation lane from the Anthropic
/// ingress, which is where a Claude Code session switched to another model
/// sends it.
#[cfg(any(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
fn anthropic_ingress_request_with_tool_change_turn() -> ChatRequest {
    let mut req = request_with_tool_change_turn();
    req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
    req
}

#[cfg(any(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
fn assert_no_tool_change_block(body: &Value) {
    let wire = body.to_string();
    for lost in ["tool_addition", "\"tools\""] {
        assert!(
            !wire.contains(lost),
            "the body unexpectedly carries {lost:?}: {body}"
        );
    }
}

#[cfg(feature = "openai-compat")]
mod openai_compat_lane {
    use super::*;
    use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};

    /// The `(lane, unknown_content_block_unrepresentable)` drop counter.
    fn unknown_block_drops(lane: &str) -> u64 {
        routectl_providers::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == lane && e.drop_class == "unknown_content_block_unrepresentable")
            .map_or(0, |e| e.drop_count)
    }

    fn provider() -> OpenAiCompatProvider {
        OpenAiCompatProvider::new(OpenAiCompatConfig::new(
            "tool-change-openai-compat",
            "https://api.openai.com/v1",
            "test-key",
        ))
    }

    /// Counted LOSS on openai-compat from the Anthropic ingress: the
    /// `tool_addition` block has no Chat Completions content type and is
    /// dropped once; the in-band system turn keeps its position and its text.
    #[test]
    #[serial_test::serial(translation_drop_globals)]
    fn the_tool_change_block_is_a_counted_loss_on_openai_compat() {
        // Arrange
        let req = anthropic_ingress_request_with_tool_change_turn();

        // Act
        let before = unknown_block_drops("openai-compat");
        let body = provider()
            .normalize_request(&req)
            .expect("openai-compat normalize");
        let after = unknown_block_drops("openai-compat");

        // Assert
        assert_no_tool_change_block(&body);
        assert_eq!(
            wire_roles(&body),
            ["system", "user", "system", "assistant", "user"],
            "got: {body}"
        );
        assert_eq!(body["messages"][0]["content"], TOP_LEVEL_SYSTEM);
        assert_eq!(
            body["messages"][2]["content"],
            json!([{"type": "text", "text": TOOL_CHANGE_TEXT}])
        );
        assert_eq!(after - before, 1);
    }
}

/// Whether `text` appears as a string anywhere in `body`.
#[cfg(any(feature = "openai-responses", feature = "gemini"))]
fn delivers_text(body: &Value, text: &str) -> bool {
    match body {
        Value::String(s) => s == text,
        Value::Array(items) => items.iter().any(|v| delivers_text(v, text)),
        Value::Object(members) => members.values().any(|v| delivers_text(v, text)),
        _ => false,
    }
}

#[cfg(feature = "openai-responses")]
mod openai_responses_lane {
    use super::*;
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };

    /// The Responses egress drops the `tool_addition` block from the
    /// Anthropic ingress and still delivers the turn's text.
    #[test]
    fn the_tool_change_block_never_reaches_openai_responses() {
        // Arrange
        let mut cfg = OpenAiResponsesConfig::new("tool-change-responses", "test-key");
        cfg.auth_kind = AuthKind::ApiKey;
        let req = anthropic_ingress_request_with_tool_change_turn();

        // Act
        let body = OpenAiResponsesProvider::new(cfg)
            .normalize_request(&req)
            .expect("openai-responses normalize");

        // Assert
        assert_no_tool_change_block(&body);
        assert!(delivers_text(&body, TOOL_CHANGE_TEXT), "got: {body}");
    }
}

#[cfg(feature = "gemini")]
mod gemini_lane {
    use super::*;
    use routectl_providers::gemini::{GeminiConfig, GeminiProvider};

    /// The Gemini egress drops the `tool_addition` block from the Anthropic
    /// ingress and still delivers the turn's text.
    #[test]
    fn the_tool_change_block_never_reaches_gemini() {
        // Arrange
        let req = anthropic_ingress_request_with_tool_change_turn();

        // Act
        let body = GeminiProvider::new(GeminiConfig::new("tool-change-gemini", "test-key"))
            .normalize_request(&req)
            .expect("gemini normalize");

        // Assert
        assert_no_tool_change_block(&body);
        assert!(delivers_text(&body, TOOL_CHANGE_TEXT), "got: {body}");
    }
}
