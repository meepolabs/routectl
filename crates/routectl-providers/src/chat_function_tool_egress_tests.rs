//! Cross-lane guard for a Chat client's function tool.
//!
//! The Chat ingress parses `{type: "function", function: {...}}` into the
//! canonical custom tool, so every egress builds its own native function
//! shape from it. Only the openai-compat egress, the Chat dialect's own wire,
//! sends the client's unmodeled members back; no Anthropic-shaped, Converse,
//! Responses or Gemini body carries them, whoever built the request.

use serde_json::{Value, json};

use routectl_core::wire_check::{LaneClass, Leg, WireTap, diff};
use routectl_core::{ChatRequest, RequestProvenance};

use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use crate::openai_compat::{HistoryReasoning, ReasoningDialect};
use crate::openai_responses::{AuthKind, OpenAiResponsesConfig};

/// Member names planted on the client's tool and nowhere else in the body.
const INNER_MEMBER: &str = "x_inner_marker";
const OUTER_MEMBER: &str = "x_outer_marker";

/// The body a Chat client sends: a strict function tool carrying an
/// unmodeled member at each level, and a `tool_choice` naming it.
fn chat_client_body() -> Value {
    json!({
        "model": "m",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "weather in Paris?"}],
        "tools": [{
            "type": "function",
            OUTER_MEMBER: {"note": "outer"},
            "function": {
                "name": "get_weather",
                "description": "Get the weather",
                "parameters": {
                    "type": "object",
                    "properties": {"city": {"type": "string"}},
                    "required": ["city"]
                },
                "strict": true,
                INNER_MEMBER: [1, 2]
            }
        }],
        "tool_choice": {"type": "function", "function": {"name": "get_weather"}}
    })
}

/// `body` parsed as canonical, as the Chat ingress parses its tools.
fn canonical(body: &Value, provenance: RequestProvenance) -> ChatRequest {
    let mut req: ChatRequest =
        serde_json::from_value(body.clone()).expect("the client body is a canonical request");
    req.routectl_internal.provenance = provenance;
    req
}

fn bedrock_cfg(api_shape: BedrockApiShape) -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-haiku-4-5".into(),
        api_shape,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn responses_cfg(auth_kind: AuthKind) -> OpenAiResponsesConfig {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses:test", "test");
    cfg.auth_kind = auth_kind;
    cfg
}

fn compat_body(req: &ChatRequest) -> Value {
    crate::openai_compat::request::normalize(
        "openai-compat:test",
        req,
        ReasoningDialect::OpenAi,
        HistoryReasoning::Auto,
        None,
    )
    .expect("openai-compat body assembles")
}

fn responses_body(req: &ChatRequest, auth_kind: AuthKind) -> Value {
    let body = crate::openai_responses::request::translate(&responses_cfg(auth_kind), req)
        .expect("responses body assembles");
    serde_json::to_value(body).expect("responses body serializes")
}

fn anthropic_api_body(req: &ChatRequest) -> Value {
    crate::anthropic_api::request::normalize("test", req, false, None, false, true, false)
        .expect("anthropic-api body assembles")
}

fn invoke_body(req: &ChatRequest) -> Value {
    crate::bedrock::invoke::normalize_request(&bedrock_cfg(BedrockApiShape::Invoke), req)
        .expect("bedrock-invoke body assembles")
}

fn converse_body(req: &ChatRequest) -> Value {
    crate::bedrock::converse::normalize_request(&bedrock_cfg(BedrockApiShape::Converse), req)
        .expect("bedrock-converse body assembles")
}

fn gemini_body(req: &ChatRequest) -> Value {
    let provider =
        crate::gemini::GeminiProvider::new(crate::gemini::GeminiConfig::new("gemini:test", "k"));
    routectl_core::Provider::normalize_request(&provider, req).expect("gemini body assembles")
}

type Builder = fn(&ChatRequest) -> Value;

/// Every egress builder other than openai-compat, with the pointer of the
/// one function tool its body declares.
fn translating_builders() -> [(&'static str, Builder, &'static str); 6] {
    [
        (
            "responses api-key",
            |req| responses_body(req, AuthKind::ApiKey),
            "/tools/0",
        ),
        (
            "mantle responses",
            |req| responses_body(req, AuthKind::BedrockMantle),
            "/tools/0",
        ),
        ("anthropic-api", anthropic_api_body, "/tools/0"),
        ("bedrock-invoke", invoke_body, "/tools/0"),
        (
            "bedrock-converse",
            converse_body,
            "/toolConfig/tools/0/toolSpec",
        ),
        ("gemini", gemini_body, "/tools/0/functionDeclarations/0"),
    ]
}

fn schema() -> Value {
    chat_client_body()["tools"][0]["function"]["parameters"].clone()
}

/// The native function shape each egress must emit for the client's tool,
/// keyed by the builder's name. Gemini's schema passes its cleaner, which
/// uppercases each `type`.
fn expected_native_tool(egress: &str) -> Value {
    match egress {
        "responses api-key" | "mantle responses" => json!({
            "type": "function",
            "name": "get_weather",
            "description": "Get the weather",
            "parameters": schema(),
            "strict": true
        }),
        "anthropic-api" | "bedrock-invoke" => json!({
            "name": "get_weather",
            "description": "Get the weather",
            "input_schema": schema(),
            "strict": true
        }),
        "bedrock-converse" => json!({
            "name": "get_weather",
            "description": "Get the weather",
            "inputSchema": {"json": schema()}
        }),
        "gemini" => json!({
            "name": "get_weather",
            "description": "Get the weather",
            "parameters": {
                "type": "OBJECT",
                "properties": {"city": {"type": "STRING"}},
                "required": ["city"]
            }
        }),
        other => panic!("no expected shape for {other}"),
    }
}

#[test]
fn the_compat_egress_sends_the_chat_clients_tool_value_back() {
    // Arrange
    let req = canonical(&chat_client_body(), RequestProvenance::OpenaiIngress);

    // Act
    let compat = compat_body(&req);

    // Assert
    assert_eq!(compat["tools"], chat_client_body()["tools"], "{compat}");
    assert_eq!(
        compat["tool_choice"],
        chat_client_body()["tool_choice"],
        "{compat}"
    );
}

/// The tool `egress` declares for the client's Chat tool, against the native
/// shape that egress must emit; one row per egress, so each is seen on its
/// own.
fn assert_native_tool_shape(egress: &str) {
    // Arrange
    let req = canonical(&chat_client_body(), RequestProvenance::OpenaiIngress);
    let (_, build, pointer) = translating_builders()
        .into_iter()
        .find(|(name, _, _)| *name == egress)
        .unwrap_or_else(|| panic!("no builder named {egress}"));

    // Act
    let body = build(&req);

    // Assert
    assert_eq!(
        body.pointer(pointer),
        Some(&expected_native_tool(egress)),
        "{egress}: {body}"
    );
}

#[test]
fn the_responses_api_key_egress_declares_the_chat_tool_flat() {
    assert_native_tool_shape("responses api-key");
}

#[test]
fn the_mantle_responses_egress_declares_the_chat_tool_flat() {
    assert_native_tool_shape("mantle responses");
}

#[test]
fn the_anthropic_api_egress_declares_the_chat_tool_as_a_custom_tool() {
    assert_native_tool_shape("anthropic-api");
}

#[test]
fn the_bedrock_invoke_egress_declares_the_chat_tool_as_a_custom_tool() {
    assert_native_tool_shape("bedrock-invoke");
}

#[test]
fn the_bedrock_converse_egress_declares_the_chat_tool_as_a_tool_spec() {
    assert_native_tool_shape("bedrock-converse");
}

#[test]
fn the_gemini_egress_declares_the_chat_tool_as_a_function_declaration() {
    assert_native_tool_shape("gemini");
}

#[test]
fn a_named_chat_tool_choice_reaches_each_egress_in_its_own_shape() {
    // Arrange
    let req = canonical(&chat_client_body(), RequestProvenance::OpenaiIngress);

    // Act + Assert
    for (egress, pointer, expected) in [
        (
            "responses api-key",
            "/tool_choice",
            json!({"type": "function", "name": "get_weather"}),
        ),
        (
            "anthropic-api",
            "/tool_choice",
            json!({"type": "tool", "name": "get_weather"}),
        ),
    ] {
        let body = match egress {
            "responses api-key" => responses_body(&req, AuthKind::ApiKey),
            _ => anthropic_api_body(&req),
        };
        assert_eq!(body.pointer(pointer), Some(&expected), "{egress}: {body}");
    }
}

#[test]
fn no_translating_body_carries_a_lifted_chat_tools_members_on_any_provenance() {
    for provenance in [
        RequestProvenance::OpenaiIngress,
        RequestProvenance::Library,
        RequestProvenance::AnthropicIngress,
        RequestProvenance::ResponsesIngress,
    ] {
        // Arrange
        let req = canonical(&chat_client_body(), provenance);

        // Act + Assert
        for (egress, build, _) in translating_builders() {
            let wire = build(&req).to_string();
            assert!(
                wire.contains("get_weather"),
                "{egress} ({provenance:?}): the tool itself must ship: {wire}"
            );
            for member in [INNER_MEMBER, OUTER_MEMBER] {
                assert!(
                    !wire.contains(member),
                    "{egress} ({provenance:?}) carried `{member}`: {wire}"
                );
            }
        }
    }
}

/// The client body's undeclared `/tools` findings on the chat->compat lane,
/// after `tamper` edits the assembled body.
fn chat_compat_tool_findings(tamper: impl FnOnce(&mut Value)) -> Vec<String> {
    let client = chat_client_body();
    let tap = WireTap::admitted();
    let mut req = canonical(&client, RequestProvenance::OpenaiIngress);
    req.routectl_internal.wire_tap = Some(tap.clone());
    let mut sent = compat_body(&req);
    tamper(&mut sent);
    let contents = tap.take_request();
    diff(
        &client,
        &sent,
        LaneClass::Fidelity,
        contents.edits(Leg::Request),
    )
    .findings
    .iter()
    .map(|f| f.path.as_str().to_string())
    .filter(|path| path.starts_with("/tools"))
    .collect()
}

#[test]
fn the_chat_to_compat_lane_leaves_no_undeclared_tools_difference() {
    // Act
    let findings = chat_compat_tool_findings(|_| {});

    // Assert
    assert!(findings.is_empty(), "undeclared: {findings:?}");
}

#[test]
fn a_member_planted_on_the_compat_wire_tool_is_reported() {
    // Act -- positive control for the row above.
    let findings = chat_compat_tool_findings(|sent| {
        sent["tools"][0]["function"]["planted"] = json!(true);
    });

    // Assert
    assert_eq!(findings, ["/tools/0/function/planted"]);
}

fn foreign_extra_count(lane: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == lane && e.drop_class == "foreign_dialect_extra")
        .map_or(0, |e| e.drop_count)
}

/// The request-leg removals `build` declared at the client tool's members.
fn declared_member_removals(req: &ChatRequest, build: Builder) -> Vec<String> {
    let tap = WireTap::admitted();
    let mut req = req.clone();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let _ = build(&req);
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| e.site() == routectl_core::wire_check::EditSite::ManagedExtrasStrip)
        .filter(|e| e.kind() == routectl_core::wire_check::EditKind::Remove)
        .map(|e| e.path().to_string())
        .filter(|path| path.starts_with("/tools"))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The client patterns of the two planted members, sorted.
fn withheld_member_patterns() -> Vec<String> {
    let mut patterns = vec![
        format!("/tools/*/function/{INNER_MEMBER}"),
        format!("/tools/*/{OUTER_MEMBER}"),
    ];
    patterns.sort();
    patterns
}

#[test]
fn another_dialects_egress_declares_and_counts_the_withheld_tool_members_once() {
    let lanes = [
        ("responses api-key", crate::openai_responses::LANE),
        ("mantle responses", crate::openai_responses::LANE),
        ("anthropic-api", crate::anthropic_api::LANE),
        ("bedrock-invoke", crate::bedrock::invoke::LANE),
        ("bedrock-converse", crate::bedrock::converse::LANE),
        ("gemini", crate::gemini::PROVIDER_KIND),
    ];
    let req = canonical(&chat_client_body(), RequestProvenance::OpenaiIngress);
    for ((egress, build, _), (named, lane)) in translating_builders().into_iter().zip(lanes) {
        assert_eq!(egress, named);

        // Act
        let before = foreign_extra_count(lane);
        let declared = declared_member_removals(&req, build);
        let after = foreign_extra_count(lane);

        // Assert
        assert_eq!(declared, withheld_member_patterns(), "{egress}");
        assert_eq!(after - before, 1, "{egress}: counted once per request");
    }
}

#[test]
fn a_chat_tool_without_unmodeled_members_is_withheld_from_nothing() {
    // Arrange -- positive control for the count above.
    let mut body = chat_client_body();
    body["tools"] = json!([{"type": "function", "function": {"name": "get_weather"}}]);
    let req = canonical(&body, RequestProvenance::OpenaiIngress);

    for (egress, build, _) in translating_builders() {
        // Act
        let declared = declared_member_removals(&req, build);

        // Assert
        assert!(declared.is_empty(), "{egress}: {declared:?}");
    }
}

#[test]
fn the_compat_egress_withholds_a_chat_tools_members_from_another_dialects_request() {
    // Arrange
    let req = canonical(&chat_client_body(), RequestProvenance::AnthropicIngress);

    // Act
    let before = foreign_extra_count(crate::openai_compat::LANE);
    let declared = declared_member_removals(&req, compat_body);
    let wire = compat_body(&req).to_string();
    let after = foreign_extra_count(crate::openai_compat::LANE);

    // Assert
    assert_eq!(declared, withheld_member_patterns());
    assert!(
        !wire.contains(INNER_MEMBER) && !wire.contains(OUTER_MEMBER),
        "{wire}"
    );
    assert_eq!(after - before, 2, "one count per normalized request");
}

#[test]
fn a_chat_tool_without_parameters_declares_none_on_gemini() {
    // Arrange
    let mut body = chat_client_body();
    body["tools"] = json!([{"type": "function", "function": {"name": "get_weather"}}]);
    let req = canonical(&body, RequestProvenance::OpenaiIngress);

    // Act
    let gemini = gemini_body(&req);

    // Assert
    assert_eq!(
        gemini.pointer("/tools/0/functionDeclarations/0"),
        Some(&json!({"name": "get_weather"})),
        "{gemini}"
    );
}
