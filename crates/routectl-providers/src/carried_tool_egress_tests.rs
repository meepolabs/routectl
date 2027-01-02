//! [`crate::egress_carries_tool`] says before a body exists whether a tool
//! will be in it. Each row builds the real body for every egress kind and
//! compares which tools it holds with that answer.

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

/// The real egresses of a kind, one per login its rule could differ by. Empty
/// for the kind that sends nothing.
pub fn providers_of(egress: EgressKind, model_id: &str) -> Vec<Box<dyn Provider>> {
    vec![match egress {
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
        EgressKind::OpenaiResponses => {
            return vec![
                responses(AuthKind::ApiKey),
                responses(AuthKind::ChatgptOauth),
            ];
        }
        EgressKind::OpenaiResponsesMantle => responses(AuthKind::BedrockMantle),
        EgressKind::Gemini => Box::new(GeminiProvider::new(GeminiConfig::new("gemini:test", "k"))),
        EgressKind::Local => return Vec::new(),
    }]
}

/// The Claude or Chat provider of `egress` on Bedrock's managed endpoint, with
/// `origin` in that endpoint's place.
pub fn mantle_provider_at(egress: EgressKind, origin: &str) -> Box<dyn Provider> {
    if egress == EgressKind::AnthropicApiMantle {
        let mut cfg = AnthropicApiConfig::new("anthropic:test", "k");
        cfg.base_url = origin.into();
        cfg.mantle = Some(mantle());
        return Box::new(AnthropicApiProvider::new(cfg));
    }
    let mut cfg = OpenAiCompatConfig::new("compat:test", origin, "k");
    cfg.mantle = Some(mantle());
    Box::new(OpenAiCompatProvider::new(cfg))
}

/// What tells a tool apart on any wire that carries it: its name, else its
/// type.
fn identity(tool: &Value) -> String {
    [
        "/name",
        "/function/name",
        "/custom/name",
        "/toolSpec/name",
        "/type",
    ]
    .iter()
    .find_map(|at| tool.pointer(at).and_then(Value::as_str))
    .expect("a tool has a name or a type")
    .to_string()
}

fn identity_of(td: &ToolDef) -> String {
    match td {
        ToolDef::Custom(c) => c.name.clone(),
        ToolDef::Other(v) => identity(v),
    }
}

/// The [`identity`] `td` has on the wire of `egress`. A Messages client's
/// dated search tool goes to OpenAI as OpenAI's own, which has no name, and a
/// Responses client's goes to Claude as Claude's own, always `web_search`.
fn sent_identity(egress: EgressKind, from: RequestProvenance, td: &ToolDef) -> String {
    let is_converted = egress == EgressKind::OpenaiResponses
        && from == RequestProvenance::AnthropicIngress
        && matches!(td, ToolDef::Other(v) if ["web_search_20250305", "web_search_20260209"]
            .iter()
            .any(|dated| v["type"] == *dated));
    let is_converted_for_claude = egress == EgressKind::AnthropicApi
        && from == RequestProvenance::ResponsesIngress
        && matches!(td, ToolDef::Other(v)
            if routectl_core::tool_def::RESPONSES_HOSTED_WEB_SEARCH_TYPES
                .iter()
                .any(|hosted| v["type"] == *hosted));
    if is_converted || is_converted_for_claude {
        "web_search".into()
    } else {
        identity_of(td)
    }
}

/// The identity of each tool `body` holds, sorted, over every slot a wire
/// keeps tools in.
fn tools_on_wire(body: &Value) -> Vec<String> {
    let gemini = body.pointer("/tools/0/functionDeclarations");
    let top_level = body.get("tools").filter(|_| gemini.is_none());
    let mut held: Vec<String> = [
        top_level,
        gemini,
        body.pointer("/toolConfig/tools"),
        body.pointer("/additionalModelRequestFields/tools"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_array)
    .flatten()
    .map(identity)
    .collect();
    held.sort_unstable();
    held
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

/// A Chat client's freeform tool.
fn freeform_tool() -> ToolDef {
    ToolDef::Other(json!({"type": "custom", "custom": {"name": "free"}}))
}

/// A Responses client's freeform tool.
fn flat_freeform_tool() -> ToolDef {
    ToolDef::Other(json!({"type": "custom", "name": "flat", "description": "d",
        "format": {"type": "grammar", "syntax": "lark", "definition": "start: /a/"}}))
}

/// A `custom` object beside a top-level name, which is not a freeform tool.
fn named_custom_object_tool() -> ToolDef {
    serde_json::from_value(json!({
        "type": "custom", "name": "outer", "custom": {"name": "inner_marker"}
    }))
    .expect("a custom tool")
}

/// Each candidate's [`identity`] is its own.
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
            other(json!({"type": "web_search", "name": "named_search"})),
        ),
        (
            "dated",
            other(json!({"type": "web_search_20250305", "name": "dated_search"})),
        ),
        (
            "later dated",
            other(json!({"type": "web_search_20260209", "name": "later_dated_search"})),
        ),
        ("function", function_tool("lookup")),
        ("freeform", freeform_tool()),
        ("flat freeform", flat_freeform_tool()),
        (
            "flat freeform with a schema",
            other(json!({"type": "custom", "name": "schemed", "input_schema": {"type": "object"}})),
        ),
        ("name beside a custom object", named_custom_object_tool()),
        ("local shell", other(json!({"type": "local_shell"}))),
        (
            "file search",
            other(json!({"type": "file_search", "vector_store_ids": ["v"]})),
        ),
        ("Anthropic-typed", bash_tool()),
    ]
}

/// A tool Anthropic defines, which a client of any format can write.
fn bash_tool() -> ToolDef {
    ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}))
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
    let clients = [
        RequestProvenance::Library,
        RequestProvenance::AnthropicIngress,
        RequestProvenance::OpenaiIngress,
        RequestProvenance::ResponsesIngress,
    ];
    let mut built = 0;
    for egress in EgressKind::ALL {
        for model_id in [CLAUDE, NON_CLAUDE] {
            let providers = providers_of(egress, model_id);
            assert_eq!(providers.is_empty(), egress == EgressKind::Local);
            for (login, provider) in providers.iter().enumerate() {
                for from in clients {
                    for choice in &choices {
                        for (name, tool) in candidates() {
                            // Arrange
                            let tools = vec![function_tool("before"), tool, function_tool("after")];
                            let req = request(tools.clone(), choice.clone(), from);

                            // Act
                            let body = provider.normalize_request(&req).expect("body assembles");
                            let mut carried: Vec<String> = tools
                                .iter()
                                .filter(|td| egress_carries_tool(egress, model_id, &req, td))
                                .map(|td| sent_identity(egress, from, td))
                                .collect();
                            carried.sort_unstable();

                            // Assert
                            assert_eq!(
                                carried,
                                tools_on_wire(&body),
                                "{} login {login} {model_id} {from:?} {choice:?} {name}: {body}",
                                egress.label()
                            );
                            built += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(built, 10 * 2 * 4 * 6 * 15, "every row ran");
}

#[test]
fn a_freeform_tool_reaches_only_a_wire_that_speaks_its_clients_dialect() {
    const CHAT: &[&str] = &["openai-compat", "openai-compat-mantle"];
    const RESPONSES: &[&str] = &["openai-responses"];
    for (from, freeform, want) in [
        (RequestProvenance::OpenaiIngress, freeform_tool(), CHAT),
        (RequestProvenance::Library, freeform_tool(), CHAT),
        (
            RequestProvenance::ResponsesIngress,
            freeform_tool(),
            RESPONSES,
        ),
        (RequestProvenance::AnthropicIngress, freeform_tool(), &[]),
        (
            RequestProvenance::ResponsesIngress,
            flat_freeform_tool(),
            RESPONSES,
        ),
        (RequestProvenance::Library, flat_freeform_tool(), RESPONSES),
    ] {
        let req = request(vec![freeform.clone()], None, from);

        let carrying: Vec<&str> = EgressKind::ALL
            .into_iter()
            .filter(|egress| *egress != EgressKind::Local)
            .filter(|egress| egress_carries_tool(*egress, CLAUDE, &req, &freeform))
            .map(EgressKind::label)
            .collect();

        assert_eq!(carrying, want, "{from:?}, {freeform:?}");
    }
}

#[test]
fn a_chat_body_sends_a_named_tool_without_the_custom_object_beside_the_name() {
    for egress in [EgressKind::OpenaiCompat, EgressKind::OpenaiCompatMantle] {
        let req = request(
            vec![named_custom_object_tool()],
            None,
            RequestProvenance::OpenaiIngress,
        );

        let body = providers_of(egress, CLAUDE)[0]
            .normalize_request(&req)
            .expect("body assembles");

        assert_eq!(body["tools"][0]["type"], "function", "{body}");
        assert_eq!(body["tools"][0]["function"]["name"], "outer", "{body}");
        assert!(!body.to_string().contains("inner_marker"), "{body}");
    }
}

#[test]
fn a_responses_clients_search_reaches_only_the_direct_openai_and_claude_bodies() {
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

    assert_eq!(carrying, ["anthropic-api", "openai-responses"]);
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

/// The body's own choice, in whichever slot its wire keeps one.
fn choice_names(body: &Value, name: &str) -> bool {
    [
        "/tool_choice",
        "/toolConfig/toolChoice",
        "/toolConfig/functionCallingConfig",
    ]
    .iter()
    .filter_map(|at| body.pointer(at))
    .any(|choice| choice.to_string().contains(name))
}

/// Every forced choice either reaches the body by name or is one the rule
/// says the egress withholds.
#[test]
fn the_withheld_choice_rule_matches_the_body_every_egress_builds() {
    let spelled = |name: &str| {
        [
            json!({"type": "function", "function": {"name": name}}),
            json!({"type": "tool", "name": name}),
        ]
    };
    let mut withheld_rows = 0;
    for egress in EgressKind::ALL {
        for provider in providers_of(egress, CLAUDE) {
            for from in [
                RequestProvenance::Library,
                RequestProvenance::AnthropicIngress,
                RequestProvenance::OpenaiIngress,
                RequestProvenance::ResponsesIngress,
            ] {
                for (tool, name) in [
                    (freeform_tool(), "free"),
                    (flat_freeform_tool(), "flat"),
                    (bash_tool(), "bash"),
                ] {
                    for choice in spelled(name).into_iter().chain(spelled("before")) {
                        // Gemini has no form for the Anthropic spelling.
                        if egress == EgressKind::Gemini && choice["type"] == "tool" {
                            continue;
                        }
                        let tools = vec![function_tool("before"), tool.clone()];
                        let req = request(tools, Some(choice.clone()), from);

                        let withheld = crate::egress_withholds_choice(egress, CLAUDE, &req);
                        let body = provider.normalize_request(&req).expect("body assembles");

                        let is_named = choice_names(&body, name) || choice_names(&body, "before");
                        assert_eq!(
                            withheld,
                            !is_named,
                            "{} {from:?} {choice}: {body}",
                            egress.label()
                        );
                        withheld_rows += usize::from(withheld);
                    }
                }
            }
        }
    }
    assert!(withheld_rows > 0, "some row withholds");
}

/// Whether the body forces some tool call.
fn forces_any(body: &Value) -> bool {
    [
        "/tool_choice",
        "/tool_choice/type",
        "/toolConfig/functionCallingConfig/mode",
    ]
    .iter()
    .filter_map(|at| body.pointer(at).and_then(Value::as_str))
    .any(|mode| matches!(mode, "required" | "any" | "ANY"))
        || body.pointer("/toolConfig/toolChoice/any").is_some()
}

/// A demand for some tool call is sent unless the rule says it is withheld,
/// whatever tools the request leaves the body with.
#[test]
fn the_withheld_choice_rule_matches_a_general_force_on_every_body() {
    let other = |value: Value| ToolDef::Other(value);
    let lists = [
        vec![],
        vec![function_tool("before")],
        vec![freeform_tool()],
        vec![flat_freeform_tool()],
        vec![other(json!({"type": "web_search"}))],
        vec![bash_tool()],
        vec![other(json!({"type": "local_shell"}))],
        vec![bash_tool(), function_tool("before")],
        vec![flat_freeform_tool(), freeform_tool()],
        vec![flat_freeform_tool(), function_tool("before")],
    ];
    let (mut withheld_rows, mut sent_rows) = (0, 0);
    for egress in EgressKind::ALL {
        for model_id in [CLAUDE, NON_CLAUDE] {
            for provider in providers_of(egress, model_id) {
                for from in [
                    RequestProvenance::Library,
                    RequestProvenance::AnthropicIngress,
                    RequestProvenance::OpenaiIngress,
                    RequestProvenance::ResponsesIngress,
                ] {
                    for tools in &lists {
                        for choice in [json!("required"), json!({"type": "any"})] {
                            // Gemini has no form for the Anthropic spelling.
                            if egress == EgressKind::Gemini && choice.is_object() {
                                continue;
                            }
                            let req = request(tools.clone(), Some(choice.clone()), from);

                            let withheld = crate::egress_withholds_choice(egress, model_id, &req);
                            let body = provider.normalize_request(&req).expect("body assembles");

                            assert_eq!(
                                withheld,
                                !forces_any(&body),
                                "{} {model_id} {from:?} {choice} {tools:?}: {body}",
                                egress.label()
                            );
                            let converse_form =
                                request(tools.clone(), Some(json!({"any": {}})), from);
                            assert_eq!(
                                crate::egress_withholds_choice(egress, model_id, &converse_form),
                                withheld,
                                "{} {model_id} {from:?} {tools:?}: one reading of a demand",
                                egress.label()
                            );
                            withheld_rows += usize::from(withheld);
                            sent_rows += usize::from(!withheld);
                        }
                    }
                }
            }
        }
    }
    assert!(withheld_rows > 0 && sent_rows > 0, "both answers occur");
}
