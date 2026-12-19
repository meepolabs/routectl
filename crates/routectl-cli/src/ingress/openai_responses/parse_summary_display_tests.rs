//! A Responses client's reasoning summary request reaches every egress that
//! can carry it: as `thinking.display = "summarized"` on the Anthropic-shaped
//! and Converse wires, which read the display carrier this ingress sets, and
//! as the client's own `reasoning.summary` on the Responses wire. The other
//! egresses ship the same body as without the carrier.

use axum::http::HeaderMap;
use routectl_core::{ChatRequest, Provider};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_providers::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use routectl_providers::gemini::{GeminiConfig, GeminiProvider};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_providers::openai_responses::{OpenAiResponsesConfig, OpenAiResponsesProvider};
use serde_json::{Value, json};

use super::ResponsesIngress;
use crate::ingress::IngressAdapter;

fn parse(reasoning: Value) -> ChatRequest {
    let body = json!({
        "model": "claude-x",
        "input": "hi",
        "max_output_tokens": 4096,
        "reasoning": reasoning,
    });
    ResponsesIngress
        .parse_request_value(&HeaderMap::new(), body)
        .expect("request should parse")
}

fn bedrock_cfg(api_shape: BedrockApiShape) -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-opus-4-7".into(),
        api_shape,
        creds: BedrockCreds::BearerKey { key: "k".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

/// `(lane, the wire thinking)` for each Anthropic-shaped egress.
fn wire_thinking_per_lane(req: &ChatRequest) -> Vec<(&'static str, Value)> {
    let anthropic = AnthropicApiProvider::new(AnthropicApiConfig::new("anthropic:test", "k"))
        .normalize_request(req)
        .expect("anthropic-api body");
    let invoke = routectl_providers::bedrock::invoke::normalize_request(
        &bedrock_cfg(BedrockApiShape::Invoke),
        req,
    )
    .expect("invoke body");
    let converse = routectl_providers::bedrock::converse::normalize_request(
        &bedrock_cfg(BedrockApiShape::Converse),
        req,
    )
    .expect("converse body");
    vec![
        ("anthropic-api", anthropic["thinking"].clone()),
        ("bedrock-invoke", invoke["thinking"].clone()),
        (
            "bedrock-converse",
            converse["additionalModelRequestFields"]["thinking"].clone(),
        ),
    ]
}

#[test]
fn a_requested_summary_is_carried_as_the_summarized_display() {
    for (reasoning, expected) in [
        (
            json!({"effort": "high", "summary": "auto"}),
            Some("summarized"),
        ),
        (
            json!({"effort": "high", "summary": "concise"}),
            Some("summarized"),
        ),
        (
            json!({"effort": "high", "summary": "detailed"}),
            Some("summarized"),
        ),
        (
            json!({"effort": "high", "generate_summary": "auto"}),
            Some("summarized"),
        ),
        (json!({"effort": "high", "summary": "none"}), None),
        (json!({"effort": "high", "summary": null}), None),
        (json!({"effort": "high", "context": "all_turns"}), None),
        (json!({"effort": "high"}), None),
    ] {
        // Act
        let req = parse(reasoning.clone());

        // Assert
        assert_eq!(
            req.routectl_internal.anthropic_thinking_display.as_deref(),
            expected,
            "{reasoning}"
        );
    }
}

#[test]
fn a_requested_summary_ships_as_a_summarized_display_on_every_anthropic_shaped_lane() {
    // Arrange
    let req = parse(json!({"effort": "high", "summary": "auto"}));

    // Act
    let lanes = wire_thinking_per_lane(&req);

    // Assert -- display on the adaptive thinking the effort composes.
    for (lane, thinking) in lanes {
        assert_eq!(thinking["display"], "summarized", "{lane}: {thinking}");
        assert_eq!(thinking["type"], "adaptive", "{lane}: {thinking}");
        assert!(
            thinking.get("budget_tokens").is_none(),
            "{lane}: {thinking}"
        );
    }
}

#[test]
fn no_display_ships_without_a_requested_summary() {
    // Arrange
    let req = parse(json!({"effort": "high", "context": "all_turns"}));

    // Act
    let lanes = wire_thinking_per_lane(&req);

    // Assert
    for (lane, thinking) in lanes {
        assert!(thinking.get("display").is_none(), "{lane}: {thinking}");
        assert_eq!(thinking["type"], "adaptive", "{lane}: {thinking}");
    }
}

fn openai_compat_body(req: &ChatRequest) -> Value {
    OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        "openai-compat:test",
        "https://example.invalid/v1",
        "test-key",
    ))
    .normalize_request(req)
    .expect("openai-compat body")
}

fn openai_responses_body(req: &ChatRequest) -> Value {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses:test", "literal:test");
    cfg.persist_cookie_jar = false;
    let scratch = tempfile::tempdir().expect("cookie scratch");
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(
        cfg,
        scratch.path().join("chatgpt.json"),
    )
    .normalize_request(req)
    .expect("openai-responses body")
}

fn gemini_body(req: &ChatRequest) -> Value {
    GeminiProvider::new(GeminiConfig::new("gemini:test", "test-key"))
        .normalize_request(req)
        .expect("gemini body")
}

#[test]
fn the_display_carrier_leaves_every_other_egress_body_as_before() {
    // Arrange -- the same request without the carrier is the body each of
    // these egresses shipped before the ingress set it.
    let req = parse(json!({"effort": "high", "summary": "auto"}));
    assert!(req.routectl_internal.anthropic_thinking_display.is_some());
    let mut without = req.clone();
    without.routectl_internal.anthropic_thinking_display = None;

    for (egress, body) in [
        (
            "openai-compat",
            openai_compat_body as fn(&ChatRequest) -> Value,
        ),
        ("openai-responses", openai_responses_body),
        ("gemini", gemini_body),
    ] {
        // Act
        let carried = body(&req);
        let before = body(&without);

        // Assert
        assert_eq!(carried, before, "{egress}");
        assert!(
            !carried.to_string().contains("summarized"),
            "{egress}: {carried}"
        );
    }
}

#[test]
fn the_responses_egress_reemits_the_requested_summary_unchanged() {
    for summary in ["auto", "concise", "detailed"] {
        // Arrange
        let req = parse(json!({"effort": "high", "summary": summary}));

        // Act
        let body = openai_responses_body(&req);

        // Assert
        assert_eq!(
            body["reasoning"],
            json!({"effort": "high", "summary": summary}),
            "{summary}"
        );
    }
}
