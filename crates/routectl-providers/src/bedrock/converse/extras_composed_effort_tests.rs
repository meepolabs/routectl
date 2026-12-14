//! The Converse bag's `output_config.effort` beside a thinking carrier.
//!
//! A carrier can stand on a request whose canonical effort did not come from
//! the client's `output_config` (a repair wrote the carrier, or the effort
//! came from another dialect's reasoning switch). Routectl composes an
//! effort from it only beside adaptive thinking, in Anthropic's range, and
//! "none" composes nothing. An effort the client sent in its own
//! `output_config` rides as sent beside any type.
//!
//! Each request names its carrier explicitly, so the rows do not depend on
//! what the canonical thinking translation would build.

use serde_json::{Value, json};

use routectl_core::{AnthropicThinking, ChatRequest, ReasoningConfig, ThinkingObject};

use super::super::normalize_request;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

fn cfg() -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test-converse".into(),
        region: "us-west-2".into(),
        model_id: "us.anthropic.claude-haiku-4-5-20251001-v1:0".into(),
        api_shape: BedrockApiShape::Converse,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

/// How the effort reaches the request.
#[derive(Clone, Copy)]
enum Effort {
    /// The canonical effort only, with no client `output_config`.
    Canonical(&'static str),
    /// The client's own `output_config.effort`, mirrored into the canonical
    /// effort as the Anthropic ingress does.
    ClientSent(&'static str),
}

fn carrier_request(thinking: &Value, effort: Effort) -> ChatRequest {
    let mut req = ChatRequest {
        model: "claude-test".into(),
        max_tokens: Some(64_000),
        ..Default::default()
    };
    req.routectl_internal.anthropic_thinking = AnthropicThinking::Sent(
        ThinkingObject::from_client(thinking.clone()).expect("thinking is an object"),
    );
    let level = match effort {
        Effort::Canonical(level) => level,
        Effort::ClientSent(level) => {
            req.provider_extras = Some(json!({"output_config": {"effort": level}}));
            level
        }
    };
    req.reasoning = Some(ReasoningConfig {
        effort: Some(level.to_string()),
        ..Default::default()
    });
    req
}

fn enabled() -> Value {
    json!({"type": "enabled", "budget_tokens": 4096})
}

fn disabled() -> Value {
    json!({"type": "disabled"})
}

fn between_tools() -> Value {
    json!({"type": "between_tools"})
}

fn adaptive() -> Value {
    json!({"type": "adaptive"})
}

struct Row {
    name: &'static str,
    thinking: Value,
    effort: Effort,
    expected: Option<&'static str>,
}

fn row(name: &'static str, thinking: Value, effort: Effort, expected: Option<&'static str>) -> Row {
    Row {
        name,
        thinking,
        effort,
        expected,
    }
}

#[test]
fn a_composed_effort_ships_only_beside_adaptive_thinking() {
    use Effort::{Canonical, ClientSent};
    let rows = [
        row("enabled, none", enabled(), Canonical("none"), None),
        row("enabled, minimal", enabled(), Canonical("minimal"), None),
        row("enabled, high", enabled(), Canonical("high"), None),
        row("disabled, none", disabled(), Canonical("none"), None),
        row("disabled, minimal", disabled(), Canonical("minimal"), None),
        row("disabled, high", disabled(), Canonical("high"), None),
        row(
            "between_tools, none",
            between_tools(),
            Canonical("none"),
            None,
        ),
        row(
            "between_tools, minimal",
            between_tools(),
            Canonical("minimal"),
            None,
        ),
        row(
            "between_tools, high",
            between_tools(),
            Canonical("high"),
            None,
        ),
        row("adaptive, none", adaptive(), Canonical("none"), None),
        row(
            "adaptive, minimal",
            adaptive(),
            Canonical("minimal"),
            Some("low"),
        ),
        row(
            "adaptive, high",
            adaptive(),
            Canonical("high"),
            Some("high"),
        ),
        row(
            "client high beside enabled",
            enabled(),
            ClientSent("high"),
            Some("high"),
        ),
        row(
            "client high beside disabled",
            disabled(),
            ClientSent("high"),
            Some("high"),
        ),
        row(
            "client none beside between_tools",
            between_tools(),
            ClientSent("none"),
            Some("none"),
        ),
        row(
            "client minimal beside adaptive",
            adaptive(),
            ClientSent("minimal"),
            Some("minimal"),
        ),
    ];
    for Row {
        name,
        thinking,
        effort,
        expected,
    } in rows
    {
        // Arrange
        let req = carrier_request(&thinking, effort);

        // Act
        let body = normalize_request(&cfg(), &req).expect("translate");

        // Assert
        let bag = &body["additionalModelRequestFields"];
        assert_eq!(bag.get("thinking"), Some(&thinking), "{name}: {body}");
        let expected_config = expected.map(|effort| json!({"effort": effort}));
        assert_eq!(
            bag.get("output_config"),
            expected_config.as_ref(),
            "{name}: {body}"
        );
    }
}
