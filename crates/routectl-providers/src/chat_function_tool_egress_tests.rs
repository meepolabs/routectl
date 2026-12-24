//! Cross-lane guard for a Chat client's function and freeform tools.
//!
//! The Chat ingress parses `{type: "function", function: {...}}` into the
//! canonical custom tool, so every egress builds its own native function
//! shape from it. Only the openai-compat egress, the Chat dialect's own wire,
//! sends the client's unmodeled members back; no Anthropic-shaped, Converse,
//! Responses or Gemini body carries them, whoever built the request.
//!
//! A freeform tool (`{type: "custom", custom: {name, ...}}`) stays opaque.
//! Only the openai-compat egress sends it; every other egress leaves it out
//! and counts the loss on its own lane.

use serde_json::{Value, json};

use routectl_core::wire_check::{EditSite, LaneClass, Leg, WireTap, diff};
use routectl_core::{ChatRequest, RequestProvenance, ToolDef};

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

const FREEFORM_NAME: &str = "freeform_marker";

fn freeform_tool() -> Value {
    json!({"type": "custom", "custom": {"name": FREEFORM_NAME, "format": {"type": "text"}}})
}

/// The Chat client's body with a freeform tool ahead of its function tool,
/// and a `tool_choice` naming the freeform one.
fn freeform_client_body() -> Value {
    let mut body = chat_client_body();
    let function = body["tools"][0].take();
    body["tools"] = json!([freeform_tool(), function]);
    body["tool_choice"] = json!({"type": "custom", "custom": {"name": FREEFORM_NAME}});
    body
}

fn lane_drops(lane: &str, class: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == lane && e.drop_class == class)
        .map_or(0, |e| e.drop_count)
}

#[test]
fn the_chat_to_compat_lane_sends_a_freeform_tool_with_no_undeclared_tools_difference() {
    // Arrange
    let client = freeform_client_body();
    let tap = WireTap::admitted();
    let mut req = canonical(&client, RequestProvenance::OpenaiIngress);
    req.routectl_internal.wire_tap = Some(tap.clone());

    // Act
    let sent = compat_body(&req);

    // Assert
    assert_eq!(sent["tools"], client["tools"]);
    let contents = tap.take_request();
    let edits = contents.edits(Leg::Request);
    let findings = diff(&client, &sent, LaneClass::Fidelity, edits).findings;
    assert!(
        !findings
            .iter()
            .any(|f| f.path.as_str().starts_with("/tools")),
        "{findings:?}"
    );
}

#[test]
fn no_translating_body_carries_a_chat_freeform_tool_or_a_choice_naming_it() {
    for provenance in [
        RequestProvenance::OpenaiIngress,
        RequestProvenance::Library,
        RequestProvenance::AnthropicIngress,
    ] {
        // Arrange
        let req = canonical(&freeform_client_body(), provenance);

        // Act + Assert
        for (egress, build, pointer) in translating_builders() {
            let body = build(&req);
            assert_eq!(
                body.pointer(pointer),
                Some(&expected_native_tool(egress)),
                "{egress} ({provenance:?}): the function tool still ships: {body}"
            );
            assert!(
                !body.to_string().contains(FREEFORM_NAME),
                "{egress} ({provenance:?}): {body}"
            );
        }
    }
}

/// Every builder that withholds a Chat client's freeform tool, with the
/// pointer of the choice its body holds.
fn choice_naming_builders() -> [(&'static str, Builder, &'static str); 7] {
    [
        ("gemini", gemini_body, "/toolConfig/functionCallingConfig"),
        ("anthropic-api", anthropic_api_body, "/tool_choice"),
        ("bedrock-invoke", invoke_body, "/tool_choice"),
        ("bedrock-converse", converse_body, "/toolConfig/toolChoice"),
        (
            "responses api-key",
            |req| responses_body(req, AuthKind::ApiKey),
            "/tool_choice",
        ),
        (
            "responses chatgpt-oauth",
            |req| responses_body(req, AuthKind::ChatgptOauth),
            "/tool_choice",
        ),
        (
            "responses mantle",
            |req| responses_body(req, AuthKind::BedrockMantle),
            "/tool_choice",
        ),
    ]
}

/// The whole body matches the one the freeform spelling gets, so the
/// thinking a forced choice would remove stays too.
#[test]
fn a_choice_naming_a_withheld_freeform_tool_is_not_sent_however_it_is_spelled() {
    let spellings = [
        json!(FREEFORM_NAME),
        json!({"type": "function", "function": {"name": FREEFORM_NAME}}),
        json!({"type": "function", "name": FREEFORM_NAME}),
        json!({"type": "tool", "name": FREEFORM_NAME}),
        json!({"type": "custom", "name": FREEFORM_NAME}),
        json!({"tool": {"name": FREEFORM_NAME}}),
        json!({"type": "future", "name": FREEFORM_NAME}),
        json!({"type": "future", "tool": {"name": FREEFORM_NAME}}),
        json!({"type": "function", "function": {"name": "absent"}, "name": FREEFORM_NAME}),
    ];
    let mut failures = Vec::new();
    for alone in [false, true] {
        let mut client = freeform_client_body();
        client["max_tokens"] = json!(4096);
        client["reasoning"] = json!({"effort": "high"});
        if alone {
            client["tools"] = json!([freeform_tool()]);
        }
        for (egress, build, pointer) in choice_naming_builders() {
            let as_freeform = build(&canonical(&client, RequestProvenance::OpenaiIngress));
            let is_anthropic = matches!(egress, "anthropic-api" | "bedrock-invoke");
            let expected = match egress {
                _ if alone => None,
                "anthropic-api" | "bedrock-invoke" => Some(json!({"type": "auto"})),
                "gemini" => Some(json!({"mode": "AUTO"})),
                _ => None,
            };
            assert_eq!(
                as_freeform.pointer(pointer),
                expected.as_ref(),
                "{egress}, alone={alone}"
            );
            if is_anthropic {
                assert!(
                    as_freeform.get("thinking").is_some(),
                    "control: {as_freeform}"
                );
            }

            for spelling in &spellings {
                let mut body = client.clone();
                body["tool_choice"] = spelling.clone();

                let mut sent = Value::Null;
                let events = routectl_testkit::capture_events(|| {
                    sent = build(&canonical(&body, RequestProvenance::OpenaiIngress));
                });

                if sent != as_freeform || format!("{events:?}").contains(FREEFORM_NAME) {
                    failures.push(format!("{egress}, alone={alone}, {spelling}"));
                }
            }
        }
    }
    assert_eq!(failures, Vec::<String>::new());
}

/// A choice that names a function the body holds selects it, whatever other
/// name it carries.
#[test]
fn a_choice_naming_a_declared_function_is_sent() {
    let shared = json!({"type": "function", "function": {"name": FREEFORM_NAME}});
    let both = json!({"type": "function", "function": {"name": "get_weather"},
                      "name": FREEFORM_NAME});
    for (name, choice) in [(FREEFORM_NAME, shared), ("get_weather", both)] {
        let mut client = freeform_client_body();
        client["tools"][1]["function"]["name"] = json!(name);
        client["tool_choice"] = choice;
        for (egress, build, pointer) in choice_naming_builders() {
            let sent = build(&canonical(&client, RequestProvenance::OpenaiIngress));

            let expected = match egress {
                "anthropic-api" | "bedrock-invoke" => json!({"type": "tool", "name": name}),
                "bedrock-converse" => json!({"tool": {"name": name}}),
                "gemini" => json!({"mode": "ANY", "allowedFunctionNames": [name]}),
                _ => json!({"type": "function", "name": name}),
            };
            assert_eq!(sent.pointer(pointer), Some(&expected), "{egress}: {sent}");
        }
    }
}

/// openai-compat leaves out an Anthropic client's nested freeform tool, and
/// with it a choice naming the tool; a Chat client's reaches it with both.
#[test]
fn openai_compat_sends_a_choice_naming_a_freeform_tool_only_with_the_tool() {
    for (provenance, is_sent) in [
        (RequestProvenance::AnthropicIngress, false),
        (RequestProvenance::ResponsesIngress, false),
        (RequestProvenance::OpenaiIngress, true),
    ] {
        for choice in [
            json!({"type": "function", "function": {"name": FREEFORM_NAME}}),
            json!({"type": "tool", "name": FREEFORM_NAME}),
        ] {
            let mut client = freeform_client_body();
            client["tool_choice"] = choice.clone();

            let sent = compat_body(&canonical(&client, provenance));

            let named = json!({"type": "function", "function": {"name": FREEFORM_NAME}});
            let expected = is_sent.then_some(&named);
            assert_eq!(
                sent.get("tool_choice"),
                expected,
                "{provenance:?}, {choice}"
            );
        }
    }
}

#[test]
fn a_responses_lane_withholds_and_counts_a_choice_with_its_freeform_tool() {
    let flat = json!({"type": "custom", "name": "flat", "format": {"type": "text"}});
    let nested = freeform_tool();
    for (provenance, auth_kind, tool, choice) in [
        (
            RequestProvenance::ResponsesIngress,
            AuthKind::BedrockMantle,
            Some(&flat),
            json!({"type": "custom", "name": "flat"}),
        ),
        (
            RequestProvenance::OpenaiIngress,
            AuthKind::ApiKey,
            Some(&nested),
            json!({"type": "function", "function": {"name": FREEFORM_NAME}}),
        ),
        (
            RequestProvenance::OpenaiIngress,
            AuthKind::ApiKey,
            None,
            json!({"type": "custom", "custom": {"name": FREEFORM_NAME}}),
        ),
    ] {
        // Arrange
        let mut req = canonical(&chat_client_body(), provenance);
        req.tools
            .as_mut()
            .expect("tools")
            .extend(tool.cloned().map(ToolDef::Other));
        req.tool_choice = Some(choice);
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());
        let lane = crate::openai_responses::LANE;
        let before = lane_drops(lane, "unknown_member_withheld");

        // Act
        let mut sent = Value::Null;
        let events = routectl_testkit::capture_events(|| sent = responses_body(&req, auth_kind));

        // Assert
        assert!(sent.get("tool_choice").is_none(), "{auth_kind:?}: {sent}");
        assert_eq!(lane_drops(lane, "unknown_member_withheld") - before, 1);
        let warned = events
            .iter()
            .any(|e| e.level == tracing::Level::WARN && e.message.contains("tool_choice"));
        assert!(warned, "{auth_kind:?}: {events:?}");
        let declared = tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .any(|e| e.path() == "/tool_choice");
        assert!(declared, "{auth_kind:?}");
    }
}

#[test]
fn an_anthropic_shaped_freeform_withhold_counts_once_on_its_own_lane() {
    let rows: [(&str, Builder); 2] = [
        (crate::anthropic_api::LANE, anthropic_api_body),
        (crate::bedrock::invoke::LANE, invoke_body),
    ];
    for (lane, build) in rows {
        // Arrange
        let mut body = freeform_client_body();
        body["tools"]
            .as_array_mut()
            .expect("tools")
            .push(freeform_tool());
        let mut req = canonical(&body, RequestProvenance::OpenaiIngress);
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());

        // Act
        let before = lane_drops(lane, "freeform_tool_unrepresentable");
        let sent = build(&req);
        let after = lane_drops(lane, "freeform_tool_unrepresentable");

        // Assert
        assert_eq!(after - before, 1, "{lane}");
        assert_eq!(sent["tool_choice"], json!({"type": "auto"}), "{lane}");
        let withheld: Vec<String> = tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .filter(|e| e.site() == EditSite::HostedToolWithhold)
            .map(|e| e.path().to_string())
            .collect();
        assert_eq!(withheld, ["/tools/0", "/tools/2", "/tool_choice"], "{lane}");
    }
}

/// A probe is routectl's own traffic, so a loss in one is no client's.
#[test]
fn a_background_probe_withholds_a_freeform_tool_without_a_sign() {
    const FREEFORM: &str = "freeform_tool_unrepresentable";
    const MEMBER: &str = "unknown_member_withheld";
    let responses = crate::openai_responses::LANE;
    let rows: [(&str, &str, Builder); 8] = [
        ("openai-compat", FREEFORM, compat_body),
        (crate::anthropic_api::LANE, FREEFORM, anthropic_api_body),
        (crate::bedrock::invoke::LANE, FREEFORM, invoke_body),
        (crate::bedrock::converse::LANE, FREEFORM, converse_body),
        ("gemini", FREEFORM, gemini_body),
        (responses, MEMBER, |req| {
            responses_body(req, AuthKind::ApiKey)
        }),
        (responses, MEMBER, |req| {
            responses_body(req, AuthKind::ChatgptOauth)
        }),
        (responses, MEMBER, |req| {
            responses_body(req, AuthKind::BedrockMantle)
        }),
    ];
    for (row, (lane, class, build)) in rows.into_iter().enumerate() {
        for is_probe in [true, false] {
            // Arrange
            let mut req = canonical(&freeform_client_body(), RequestProvenance::AnthropicIngress);
            req.routectl_internal.background_probe = is_probe;

            // Act
            let before = lane_drops(lane, class);
            let mut sent = String::new();
            let events = routectl_testkit::capture_events(|| sent = build(&req).to_string());

            // Assert
            assert!(!sent.contains(FREEFORM_NAME), "{lane} {row}: {sent}");
            let counted = lane_drops(lane, class) - before;
            assert_eq!(counted, u64::from(!is_probe), "{lane} {row}");
            let warned = events
                .iter()
                .any(|e| e.level == tracing::Level::WARN && e.message.contains("freeform"));
            assert_eq!(warned, !is_probe, "{lane} {row}: {events:?}");
        }
    }
}

/// The Messages format has no choice typed `custom`, whichever tool one names.
#[test]
fn an_anthropic_shaped_body_never_holds_a_choice_typed_custom() {
    for choice in [
        json!({"type": "custom", "custom": {"name": "get_weather"}}),
        json!({"type": "custom", "name": "get_weather"}),
        json!({"type": "custom"}),
    ] {
        for body in [chat_client_body(), freeform_client_body()] {
            for (lane, build) in [
                ("anthropic-api", anthropic_api_body as Builder),
                ("bedrock-invoke", invoke_body),
            ] {
                let mut client = body.clone();
                client["tool_choice"] = choice.clone();

                let sent = build(&canonical(&client, RequestProvenance::OpenaiIngress));

                assert_eq!(
                    sent["tool_choice"],
                    json!({"type": "auto"}),
                    "{lane}, {choice}"
                );
            }
        }
    }
}

/// Thinking goes only for a forced choice that is sent.
#[test]
fn a_demand_for_a_call_removes_thinking_only_where_a_tool_is_left_to_call() {
    let function = chat_client_body()["tools"][0].clone();
    for (tools, is_kept) in [
        (json!([freeform_tool()]), true),
        (json!([freeform_tool(), function]), false),
    ] {
        for build in [anthropic_api_body as Builder, invoke_body] {
            let mut client = freeform_client_body();
            client["max_tokens"] = json!(4096);
            client["reasoning"] = json!({"effort": "high"});
            client["tool_choice"] = json!("required");
            client["tools"] = tools.clone();

            let sent = build(&canonical(&client, RequestProvenance::OpenaiIngress));

            assert_eq!(sent.get("thinking").is_some(), is_kept, "{sent}");
            assert_eq!(sent.get("tool_choice").is_none(), is_kept, "{sent}");
        }
    }
}

#[test]
fn a_converse_freeform_withhold_counts_once() {
    for provenance in [RequestProvenance::Library, RequestProvenance::OpenaiIngress] {
        // Arrange
        let req = canonical(&freeform_client_body(), provenance);
        let count = |class| lane_drops(crate::bedrock::converse::LANE, class);

        // Act
        let before = count("freeform_tool_unrepresentable");
        let before_builtin = count("builtin_tool_unrepresentable");
        let _ = converse_body(&req);

        // Assert
        assert_eq!(
            count("freeform_tool_unrepresentable") - before,
            1,
            "{provenance:?}"
        );
        assert_eq!(count("builtin_tool_unrepresentable"), before_builtin);
    }
}

#[test]
fn a_gemini_freeform_withhold_counts_once() {
    let req = canonical(&freeform_client_body(), RequestProvenance::OpenaiIngress);
    let before = lane_drops("gemini", "freeform_tool_unrepresentable");
    let before_unnamed = lane_drops("gemini", "tool_def_unnamed");

    let _ = gemini_body(&req);

    assert_eq!(
        lane_drops("gemini", "freeform_tool_unrepresentable") - before,
        1
    );
    assert_eq!(lane_drops("gemini", "tool_def_unnamed"), before_unnamed);
}

#[test]
fn the_responses_egress_withholds_counts_and_declares_a_chat_freeform_tool() {
    for auth_kind in [
        AuthKind::ApiKey,
        AuthKind::ChatgptOauth,
        AuthKind::BedrockMantle,
    ] {
        // Arrange
        let mut req = canonical(&freeform_client_body(), RequestProvenance::OpenaiIngress);
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());

        // Act
        let lane = crate::openai_responses::LANE;
        let before = lane_drops(lane, "unknown_member_withheld");
        let sent = responses_body(&req, auth_kind);
        let after = lane_drops(lane, "unknown_member_withheld");

        // Assert
        assert_eq!(sent["tools"].as_array().map(Vec::len), Some(1));
        assert_eq!(after - before, 1, "{auth_kind:?}");
        let declared = tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .any(|e| e.path() == "/tools/0");
        assert!(declared, "{auth_kind:?}");
    }
}

#[test]
fn a_responses_clients_custom_tools_still_reach_the_responses_upstream_verbatim() {
    // Arrange
    let flat = json!({"type": "custom", "name": "flat", "format": {"type": "text"}});
    let mut req = canonical(&chat_client_body(), RequestProvenance::ResponsesIngress);
    req.tools = Some(vec![
        ToolDef::Other(flat.clone()),
        ToolDef::Other(freeform_tool()),
    ]);

    // Act
    let sent = responses_body(&req, AuthKind::ApiKey);

    // Assert
    assert_eq!(sent["tools"], json!([flat, freeform_tool()]));
}

#[test]
fn a_flat_custom_tool_still_reaches_an_anthropic_shaped_body() {
    // Arrange
    let flat = json!({"type": "custom", "name": "flat", "input_schema": {"type": "object"}});
    let mut req = canonical(&chat_client_body(), RequestProvenance::AnthropicIngress);
    req.tools = Some(vec![ToolDef::Other(flat.clone())]);

    // Act + Assert
    assert_eq!(anthropic_api_body(&req)["tools"], json!([flat]));
}
