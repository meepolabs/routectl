//! [`crate::egress_carries_tool`] says before a body exists whether a tool
//! will be in it. Each row builds the real body for every egress kind and
//! compares the tools it holds with that answer.

use routectl_core::wire_check::EgressKind;
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, Provider, RequestProvenance, Role, ToolDef,
};
use serde_json::{Value, json};

use crate::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use crate::bedrock::auth::ResolvedCreds;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider};
use crate::egress_carries_tool;
use crate::gemini::{GeminiConfig, GeminiProvider};
use crate::mantle::MantleAuth;
use crate::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use crate::openai_responses::{AuthKind, OpenAiResponsesConfig};

const REGION: &str = "us-west-2";
const CLAUDE: &str = "anthropic.claude-sonnet-4-5";
const NON_CLAUDE: &str = "meta.llama4-maverick-17b-instruct-v1";

fn creds() -> ResolvedCreds {
    ResolvedCreds::Bearer { key: "k".into() }
}

fn mantle() -> MantleAuth {
    MantleAuth {
        region: REGION.into(),
        creds: creds(),
    }
}

fn bedrock(shape: BedrockApiShape, model_id: &str) -> Box<dyn Provider> {
    let cfg = BedrockConfig {
        id: "bedrock:test".into(),
        region: REGION.into(),
        model_id: model_id.into(),
        api_shape: shape,
        creds: BedrockCreds::BearerKey { key: "k".into() },
        user_agent: None,
        header_extras: Vec::new(),
    };
    Box::new(BedrockProvider::new(cfg, creds()).expect("canonical region"))
}

fn responses(auth_kind: AuthKind) -> Box<dyn Provider> {
    let mut cfg = OpenAiResponsesConfig::new("responses:test", "k");
    cfg.auth_kind = auth_kind;
    Box::new(provider_with_scratch_jar(cfg))
}

/// The real egress of each kind, or `None` for the kind that sends nothing.
fn provider_of(egress: EgressKind, model_id: &str) -> Option<Box<dyn Provider>> {
    Some(match egress {
        EgressKind::AnthropicApi | EgressKind::AnthropicApiMantle => {
            let mut cfg = AnthropicApiConfig::new("anthropic:test", "k");
            cfg.mantle = (egress == EgressKind::AnthropicApiMantle).then(mantle);
            Box::new(AnthropicApiProvider::new(cfg))
        }
        EgressKind::BedrockInvoke => bedrock(BedrockApiShape::Invoke, model_id),
        EgressKind::BedrockConverse => bedrock(BedrockApiShape::Converse, model_id),
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => {
            let mut cfg = OpenAiCompatConfig::new("compat:test", "https://example.test/v1", "k");
            cfg.mantle = (egress == EgressKind::OpenaiCompatMantle).then(mantle);
            Box::new(OpenAiCompatProvider::new(cfg))
        }
        EgressKind::OpenaiResponses => responses(AuthKind::ApiKey),
        EgressKind::OpenaiResponsesMantle => responses(AuthKind::BedrockMantle),
        EgressKind::Gemini => Box::new(GeminiProvider::new(GeminiConfig::new("gemini:test", "k"))),
        EgressKind::Local => return None,
    })
}

/// How many tools `body` holds, over every slot a wire keeps tools in.
fn tools_on_wire(body: &Value) -> usize {
    let gemini = body.pointer("/tools/0/functionDeclarations");
    let top_level = body.get("tools").filter(|_| gemini.is_none());
    [
        top_level,
        gemini,
        body.pointer("/toolConfig/tools"),
        body.pointer("/additionalModelRequestFields/tools"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_array)
    .map(Vec::len)
    .sum()
}

fn function_tool(name: &str) -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: name.into(),
        description: None,
        input_schema: json!({"type": "object", "properties": {}}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    })
}

fn request(tools: Vec<ToolDef>, choice: Option<Value>, from: RequestProvenance) -> ChatRequest {
    let mut req = ChatRequest {
        model: CLAUDE.into(),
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
        max_tokens: Some(64),
        tools: Some(tools),
        tool_choice: choice,
        ..Default::default()
    };
    req.routectl_internal.provenance = from;
    req
}

fn candidates() -> Vec<(&'static str, ToolDef)> {
    let other = |value: Value| ToolDef::Other(value);
    vec![
        (
            "web_search",
            other(json!({"type": "web_search", "external_web_access": true})),
        ),
        (
            "web_search_2025_08_26",
            other(json!({"type": "web_search_2025_08_26"})),
        ),
        (
            "web_search_preview",
            other(json!({"type": "web_search_preview"})),
        ),
        (
            "web_search_preview_2025_03_11",
            other(json!({"type": "web_search_preview_2025_03_11"})),
        ),
        (
            "named web_search",
            other(json!({"type": "web_search", "name": "web_search"})),
        ),
        (
            "dated",
            other(json!({"type": "web_search_20250305", "name": "web_search"})),
        ),
        (
            "later dated",
            other(json!({"type": "web_search_20260209", "name": "web_search"})),
        ),
        ("function", function_tool("lookup")),
    ]
}

#[test]
fn the_carried_tool_rule_matches_the_body_every_egress_builds() {
    let choices = [
        None,
        Some(json!("auto")),
        Some(json!("none")),
        Some(json!({"type": "none"})),
        Some(json!("required")),
        Some(json!({"type": "web_search"})),
    ];
    let mut built = 0;
    for egress in EgressKind::ALL {
        for model_id in [CLAUDE, NON_CLAUDE] {
            let Some(provider) = provider_of(egress, model_id) else {
                assert_eq!(egress, EgressKind::Local, "only Local sends nothing");
                continue;
            };
            for from in [
                RequestProvenance::Library,
                RequestProvenance::AnthropicIngress,
                RequestProvenance::OpenaiIngress,
                RequestProvenance::ResponsesIngress,
            ] {
                for choice in &choices {
                    for (name, tool) in candidates() {
                        // Arrange
                        let tools = vec![function_tool("before"), tool, function_tool("after")];
                        let req = request(tools.clone(), choice.clone(), from);

                        // Act
                        let body = provider.normalize_request(&req).expect("body assembles");
                        let carried = tools
                            .iter()
                            .filter(|td| egress_carries_tool(egress, model_id, &req, td))
                            .count();

                        // Assert
                        assert_eq!(
                            carried,
                            tools_on_wire(&body),
                            "{} {model_id} {from:?} {choice:?} {name}: {body}",
                            egress.label()
                        );
                        built += 1;
                    }
                }
            }
        }
    }
    assert_eq!(built, 9 * 2 * 4 * 6 * 8, "every row ran");
}

#[test]
fn an_optional_hosted_search_reaches_only_the_first_party_responses_body() {
    let hosted = &candidates()[0].1;
    let req = request(
        vec![hosted.clone()],
        None,
        RequestProvenance::ResponsesIngress,
    );

    let carrying: Vec<&str> = EgressKind::ALL
        .into_iter()
        .filter(|egress| *egress != EgressKind::Local)
        .filter(|egress| egress_carries_tool(*egress, CLAUDE, &req, hosted))
        .map(EgressKind::label)
        .collect();

    assert_eq!(carrying, ["openai-responses"]);
}

#[test]
fn every_hosted_search_type_is_recognized_and_nothing_near_one_is() {
    for (tool_type, want) in [
        ("web_search", true),
        ("web_search_2025_08_26", true),
        ("web_search_preview", true),
        ("web_search_preview_2025_03_11", true),
        ("web_search_20250305", true),
        ("web_search_20260209", true),
        ("web_search_2025030", false),
        ("web_search_202503055", false),
        ("web_search_2025030x", false),
        ("web_fetch_20250910", false),
        ("mcp", false),
        ("", false),
    ] {
        assert_eq!(
            crate::anthropic_api::is_hosted_search_type(tool_type),
            want,
            "{tool_type}"
        );
    }
}
