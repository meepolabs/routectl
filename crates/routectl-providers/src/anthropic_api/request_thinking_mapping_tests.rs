//! Canonical reasoning from a Chat or Responses client, as each Claude lane
//! ships it: reasoning off is disabled thinking, an explicit budget is
//! enabled thinking with that budget (and no effort), an effort is adaptive
//! thinking with `output_config.effort` beside it, and a bare reasoning
//! switch is adaptive thinking with no effort, whatever the `max_tokens`.
//! One table, asserted on the anthropic-api, Mantle, Bedrock Invoke and
//! Bedrock Converse (Claude id) bodies.

use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, ReasoningConfig, Role, ToolDef,
};
use serde_json::{Value, json};

/// `(row, request, expected thinking, expected output_config.effort)`.
type MappingRow = (
    &'static str,
    ChatRequest,
    Option<Value>,
    Option<&'static str>,
);

fn request(max_tokens: u32, reasoning: ReasoningConfig) -> ChatRequest {
    ChatRequest {
        model: "claude-test".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(max_tokens),
        reasoning: Some(reasoning),
        ..Default::default()
    }
}

fn effort(level: &str) -> ReasoningConfig {
    ReasoningConfig {
        effort: Some(level.into()),
        ..Default::default()
    }
}

fn switched_on() -> ReasoningConfig {
    ReasoningConfig {
        enabled: Some(true),
        ..Default::default()
    }
}

fn budget(tokens: u32) -> ReasoningConfig {
    ReasoningConfig {
        max_tokens: Some(tokens),
        ..Default::default()
    }
}

fn forcing_a_tool(mut req: ChatRequest) -> ChatRequest {
    req.tools = Some(vec![ToolDef::Custom(CustomTool {
        name: "lookup".into(),
        description: None,
        input_schema: json!({"type": "object"}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    })]);
    req.tool_choice = Some(json!("required"));
    req
}

fn rows() -> Vec<MappingRow> {
    vec![
        (
            "absent reasoning is no thinking, no effort",
            {
                let mut req = request(32_000, ReasoningConfig::default());
                req.reasoning = None;
                req
            },
            None,
            None,
        ),
        (
            "enabled false beside effort high is disabled, no effort",
            request(
                32_000,
                ReasoningConfig {
                    enabled: Some(false),
                    effort: Some("high".into()),
                    ..Default::default()
                },
            ),
            Some(json!({"type": "disabled"})),
            None,
        ),
        (
            "effort none is disabled, no effort",
            request(32_000, effort("none")),
            Some(json!({"type": "disabled"})),
            None,
        ),
        (
            "budget 5000 is enabled 5000",
            request(32_000, budget(5000)),
            Some(json!({"type": "enabled", "budget_tokens": 5000})),
            None,
        ),
        (
            "budget 5000 beside effort high is enabled 5000, no effort",
            request(
                32_000,
                ReasoningConfig {
                    max_tokens: Some(5000),
                    effort: Some("high".into()),
                    ..Default::default()
                },
            ),
            Some(json!({"type": "enabled", "budget_tokens": 5000})),
            None,
        ),
        (
            "effort high is adaptive beside high",
            request(32_000, effort("high")),
            Some(json!({"type": "adaptive"})),
            Some("high"),
        ),
        (
            "effort minimal is adaptive beside low",
            request(32_000, effort("minimal")),
            Some(json!({"type": "adaptive"})),
            Some("low"),
        ),
        (
            "max_tokens 512 with effort high is adaptive beside high",
            request(512, effort("high")),
            Some(json!({"type": "adaptive"})),
            Some("high"),
        ),
        (
            "a Responses summary is adaptive with the summarized display",
            {
                let mut req = request(32_000, effort("high"));
                req.routectl_internal.anthropic_thinking_display = Some("summarized".into());
                req
            },
            Some(json!({"type": "adaptive", "display": "summarized"})),
            Some("high"),
        ),
        (
            "enabled alone at max_tokens 64 is adaptive, no effort",
            request(64, switched_on()),
            Some(json!({"type": "adaptive"})),
            None,
        ),
        (
            "enabled alone at max_tokens 32000 is adaptive, no effort",
            request(32_000, switched_on()),
            Some(json!({"type": "adaptive"})),
            None,
        ),
        (
            "enabled alone with a display carrier is adaptive with that display",
            {
                let mut req = request(32_000, switched_on());
                req.routectl_internal.anthropic_thinking_display = Some("summarized".into());
                req
            },
            Some(json!({"type": "adaptive", "display": "summarized"})),
            None,
        ),
        (
            "a forced tool_choice ships no thinking and no effort",
            forcing_a_tool(request(32_000, effort("high"))),
            None,
            None,
        ),
    ]
}

/// `(lane, thinking, output_config.effort)` read off each Claude body.
fn lanes(req: &ChatRequest) -> Vec<(&'static str, Option<Value>, Option<String>)> {
    let top = |body: &Value| {
        (
            body.get("thinking").cloned(),
            body.pointer("/output_config/effort")
                .and_then(Value::as_str)
                .map(str::to_string),
        )
    };
    let mut out = Vec::new();
    for (lane, mantle_lane) in [("anthropic-api", false), ("mantle", true)] {
        let body =
            super::normalize("p", req, false, None, false, true, mantle_lane).expect("normalize");
        let (thinking, effort) = top(&body);
        out.push((lane, thinking, effort));
    }
    #[cfg(feature = "bedrock")]
    {
        let invoke = crate::bedrock::invoke::normalize_request(&bedrock_cfg(false), req)
            .expect("invoke body");
        let (thinking, effort) = top(&invoke);
        out.push(("bedrock-invoke", thinking, effort));

        let converse = crate::bedrock::converse::normalize_request(&bedrock_cfg(true), req)
            .expect("converse body");
        let (thinking, effort) = top(&converse["additionalModelRequestFields"]);
        out.push(("bedrock-converse", thinking, effort));
    }
    out
}

#[cfg(feature = "bedrock")]
fn bedrock_cfg(converse: bool) -> crate::bedrock::BedrockConfig {
    use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
    BedrockConfig {
        id: "bedrock:test".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-test".into(),
        api_shape: if converse {
            BedrockApiShape::Converse
        } else {
            BedrockApiShape::Invoke
        },
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

#[test]
fn canonical_reasoning_ships_the_same_thinking_on_every_claude_lane() {
    let expected_lanes = if cfg!(feature = "bedrock") { 4 } else { 2 };
    for (row, req, thinking, effort) in rows() {
        // Act
        let shipped = lanes(&req);

        // Assert
        assert_eq!(shipped.len(), expected_lanes, "{row}");
        for (lane, sent_thinking, sent_effort) in shipped {
            assert_eq!(sent_thinking, thinking, "{lane} {row}");
            assert_eq!(sent_effort.as_deref(), effort, "{lane} {row}");
        }
    }
}

#[test]
fn a_bare_switch_still_derives_half_the_ceiling_for_the_enabled_retry() {
    // Arrange
    let req = request(32_000, switched_on());

    // Act
    let budget = crate::anthropic_api::legacy_thinking_budget(&req);

    // Assert
    assert_eq!(budget, Some(16_000));
}
