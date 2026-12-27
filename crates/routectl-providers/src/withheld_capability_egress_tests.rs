//! Every egress reports, on the attempt's translation report, the thinking,
//! structured-output and forced-choice controls a request asked for that its
//! finished body went out without, and reports nothing for a control the body carries.
//!
//! Each row builds the body through the lane's real assembly and reads the
//! premise off that body, so a row whose control did ship cannot pass as a
//! withhold, and the paired control row shows the report stays empty when the
//! body carries what the request asked for.

#[cfg(any(feature = "openai-responses", feature = "gemini"))]
use routectl_core::Provider;
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, ReasoningConfig, Role, ToolDef,
    TranslationReport,
};
use serde_json::{Value, json};

use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

const THINKING: &str = "thinking";

/// A lane's body builder.
type BodyOf<'a> = &'a dyn Fn(&ChatRequest) -> Value;

/// `(lane, body builder, where the Anthropic fields sit in the body)`.
type AnthropicLane<'a> = (&'static str, BodyOf<'a>, fn(&Value) -> &Value);
const STRUCTURED: &str = "structured_output";
const FORCED: &str = "forced_tool_choice";

fn base_req(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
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
        max_tokens: Some(4096),
        ..Default::default()
    }
}

/// Canonical reasoning asking for thinking with no budget (adaptive on an
/// Anthropic shape).
fn thinking(mut req: ChatRequest) -> ChatRequest {
    req.reasoning = Some(ReasoningConfig {
        enabled: Some(true),
        effort: Some("high".into()),
        ..Default::default()
    });
    req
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
    req.tool_choice = Some(json!({"type": "any"}));
    req
}

fn json_schema_format(mut req: ChatRequest) -> ChatRequest {
    req.response_format = Some(json!({
        "type": "json_schema",
        "json_schema": {"name": "r", "schema": {"type": "object", "properties": {}}},
    }));
    req
}

/// A `json_schema` directive with no schema: no Anthropic-shape or Responses
/// body can carry it, so those egresses send the turn without a format.
fn malformed_json_schema_format(mut req: ChatRequest) -> ChatRequest {
    req.response_format = Some(json!({"type": "json_schema", "json_schema": {"name": "r"}}));
    req
}

/// The Anthropic client's own `output_config.format`, riding the extras.
fn anthropic_output_format(mut req: ChatRequest) -> ChatRequest {
    req.provider_extras = Some(json!({"output_config": {"format": {
        "type": "json_schema",
        "schema": {"type": "object", "properties": {}},
    }}}));
    req
}

/// Run `body_of` on `req` with a fresh report installed; return the body and
/// the capability keys the egress reported withheld.
fn assembled(
    req: &ChatRequest,
    body_of: impl FnOnce(&ChatRequest) -> Value,
) -> (Value, Vec<String>) {
    let report = TranslationReport::default();
    let mut req = req.clone();
    req.routectl_internal.translation_report = Some(report.clone());
    let body = body_of(&req);
    let withheld = report
        .take_withheld_capabilities()
        .iter()
        .map(|key| key.as_str().to_string())
        .collect();
    (body, withheld)
}

fn anthropic_api(req: &ChatRequest) -> Value {
    crate::anthropic_api::request::normalize("test", req, false, None, false, true, false)
        .expect("anthropic-api body assembles")
}

fn bedrock_cfg(shape: BedrockApiShape, model_id: &str) -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test".into(),
        region: "us-west-2".into(),
        model_id: model_id.into(),
        api_shape: shape,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

const CLAUDE: &str = "anthropic.claude-sonnet-4-5";
const NON_CLAUDE: &str = "meta.llama4-maverick-17b-instruct-v1";

fn bedrock_invoke(req: &ChatRequest) -> Value {
    crate::bedrock::invoke::normalize_request(&bedrock_cfg(BedrockApiShape::Invoke, CLAUDE), req)
        .expect("bedrock-invoke body assembles")
}

fn converse_on(model_id: &str) -> impl Fn(&ChatRequest) -> Value + '_ {
    move |req| {
        crate::bedrock::converse::normalize_request(
            &bedrock_cfg(BedrockApiShape::Converse, model_id),
            req,
        )
        .expect("bedrock-converse body assembles")
    }
}

/// The Converse field bag, where thinking and the output format ride.
fn bag(body: &Value) -> &Value {
    &body["additionalModelRequestFields"]
}

#[cfg(feature = "openai-compat")]
fn chat_completions(
    dialect: crate::openai_compat::ReasoningDialect,
) -> impl Fn(&ChatRequest) -> Value {
    move |req| {
        crate::openai_compat::request::normalize(
            "compat:test",
            req,
            dialect,
            crate::openai_compat::HistoryReasoning::default(),
            None,
        )
        .expect("openai-compat body assembles")
    }
}

#[cfg(feature = "openai-responses")]
fn responses(req: &ChatRequest) -> Value {
    let mut cfg =
        crate::openai_responses::OpenAiResponsesConfig::new("responses:test", "literal:test");
    cfg.auth_kind = crate::openai_responses::AuthKind::ApiKey;
    crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar(cfg)
        .normalize_request(req)
        .expect("openai-responses body assembles")
}

#[cfg(feature = "gemini")]
fn gemini(req: &ChatRequest) -> Value {
    crate::gemini::GeminiProvider::new(crate::gemini::GeminiConfig::new("gemini:test", "k"))
        .normalize_request(req)
        .expect("gemini body assembles")
}

// ---------------------------------------------------------------------------
// Thinking
// ---------------------------------------------------------------------------

/// Active thinking beside a forcing `tool_choice` is stripped on every
/// Anthropic-shaped body and reported; the same request without the force
/// ships thinking and reports nothing.
#[test]
fn a_forced_tool_strip_reports_thinking_withheld_on_each_anthropic_shape() {
    let lanes: [AnthropicLane<'_>; 3] = [
        ("anthropic-api", &anthropic_api, |b| b),
        ("bedrock-invoke", &bedrock_invoke, |b| b),
        ("bedrock-converse", &converse_on(CLAUDE), bag),
    ];
    for (lane, body_of, fields) in lanes {
        let (forced, withheld) = assembled(&forcing_a_tool(thinking(base_req(CLAUDE))), body_of);
        let (sent, control) = assembled(&thinking(base_req(CLAUDE)), body_of);

        assert!(
            fields(&forced).get("thinking").is_none(),
            "{lane}: premise: the force strips thinking"
        );
        assert_eq!(withheld, [THINKING], "{lane}");
        assert_eq!(
            fields(&sent)["thinking"]["type"],
            "adaptive",
            "{lane}: premise: thinking ships"
        );
        assert!(control.is_empty(), "{lane}: {control:?}");
    }
}

/// A forwarded inactive carrier (the client's own `between_tools`) ships no
/// active thinking, so canonical reasoning that asks for thinking beside it is
/// reported withheld: the reply cannot show the requested thinking.
#[test]
fn an_inactive_shipped_thinking_type_reports_thinking_withheld() {
    let mut req = thinking(base_req(CLAUDE));
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(
        routectl_core::ThinkingObject::from_client(json!({"type": "between_tools"}))
            .expect("an object builds a carrier"),
    );

    let (body, withheld) = assembled(&req, anthropic_api);

    assert_eq!(body["thinking"]["type"], "between_tools", "premise");
    assert_eq!(withheld, [THINKING]);
}

/// The non-Claude Converse projection drops the whole Anthropic bag, thinking
/// and output format alike.
#[test]
fn the_non_claude_converse_projection_reports_both_controls_withheld() {
    let req = anthropic_output_format(thinking(base_req(NON_CLAUDE)));

    let (body, withheld) = assembled(&req, converse_on(NON_CLAUDE));

    assert!(
        bag(&body).get("thinking").is_none() && bag(&body).get("output_config").is_none(),
        "bedrock-converse: premise: the projection withheld both; thinking present={}, \
         output_config present={}",
        bag(&body).get("thinking").is_some(),
        bag(&body).get("output_config").is_some(),
    );
    assert_eq!(withheld, [THINKING, STRUCTURED]);
}

/// A Chat Completions dialect with no reasoning control (passthrough) sends no
/// reasoning; one with a control (OpenAI's `reasoning_effort`, vLLM's
/// `enable_thinking`) ships it and reports nothing.
#[cfg(feature = "openai-compat")]
#[test]
fn a_chat_completions_dialect_without_a_reasoning_control_reports_thinking_withheld() {
    use crate::openai_compat::ReasoningDialect;
    for (dialect, ships) in [
        (ReasoningDialect::Passthrough, false),
        (ReasoningDialect::OpenAi, true),
        (ReasoningDialect::Vllm, true),
        (ReasoningDialect::OpenRouter, true),
    ] {
        let (_, withheld) = assembled(&thinking(base_req("m")), chat_completions(dialect));

        let want: &[&str] = if ships { &[] } else { &[THINKING] };
        assert_eq!(withheld, want, "{dialect:?}");
    }
}

/// Responses and Gemini express every reasoning request the detectors read, so
/// they report nothing; reasoning that asks for nothing is not reported either.
#[cfg(all(feature = "openai-responses", feature = "gemini"))]
#[test]
fn responses_and_gemini_ship_requested_reasoning_and_report_nothing() {
    let lanes: [(&str, BodyOf<'_>, &str); 2] = [
        ("openai-responses", &responses, "/reasoning"),
        ("gemini", &gemini, "/generationConfig/thinkingConfig"),
    ];
    for (lane, body_of, pointer) in lanes {
        let (body, withheld) = assembled(&thinking(base_req("gemini-2.5-pro")), body_of);

        assert!(
            body.pointer(pointer).is_some(),
            "{lane}: premise: {pointer} is present"
        );
        assert!(withheld.is_empty(), "{lane}: {withheld:?}");
    }
}

/// A zero canonical budget asks for reasoning, and Gemini sends it as
/// `thinkingBudget: 0`, which turns thinking off: reported withheld.
#[cfg(feature = "gemini")]
#[test]
fn a_zero_gemini_thinking_budget_reports_thinking_withheld() {
    let mut req = base_req("gemini-2.5-pro");
    req.reasoning = Some(ReasoningConfig {
        max_tokens: Some(0),
        ..Default::default()
    });

    let (body, withheld) = assembled(&req, gemini);

    assert_eq!(
        body["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0,
        "gemini: premise: /generationConfig/thinkingConfig/thinkingBudget is 0"
    );
    assert_eq!(withheld, [THINKING]);
}

// ---------------------------------------------------------------------------
// Structured output
// ---------------------------------------------------------------------------

/// A `json_schema` directive with no schema reaches no Anthropic-shaped body
/// and is reported; a well-formed one ships as `output_config.format` and is
/// not.
#[test]
fn a_dropped_response_format_reports_structured_output_withheld_on_each_anthropic_shape() {
    let lanes: [AnthropicLane<'_>; 3] = [
        ("anthropic-api", &anthropic_api, |b| b),
        ("bedrock-invoke", &bedrock_invoke, |b| b),
        ("bedrock-converse", &converse_on(CLAUDE), bag),
    ];
    for (lane, body_of, fields) in lanes {
        let (dropped, withheld) =
            assembled(&malformed_json_schema_format(base_req(CLAUDE)), body_of);
        let (sent, control) = assembled(&json_schema_format(base_req(CLAUDE)), body_of);

        assert!(
            fields(&dropped).pointer("/output_config/format").is_none(),
            "{lane}: premise: /output_config/format is absent"
        );
        assert_eq!(withheld, [STRUCTURED], "{lane}");
        assert!(
            fields(&sent).pointer("/output_config/format").is_some(),
            "{lane}: premise: /output_config/format is present"
        );
        assert!(control.is_empty(), "{lane}: {control:?}");
    }
}

/// The Chat Completions lift drops an `output_config.format` with no schema
/// and reports it; a well-formed one lifts to `response_format`.
#[cfg(feature = "openai-compat")]
#[test]
fn a_chat_completions_format_lift_drop_reports_structured_output_withheld() {
    use crate::openai_compat::ReasoningDialect;
    let body_of = chat_completions(ReasoningDialect::Passthrough);
    let mut missing_schema = base_req("m");
    missing_schema.provider_extras =
        Some(json!({"output_config": {"format": {"type": "json_schema"}}}));

    let (dropped, withheld) = assembled(&missing_schema, &body_of);
    let (sent, control) = assembled(&anthropic_output_format(base_req("m")), &body_of);

    assert!(dropped.get("response_format").is_none(), "premise");
    assert_eq!(withheld, [STRUCTURED]);
    assert_eq!(sent["response_format"]["type"], "json_schema", "premise");
    assert!(control.is_empty(), "{control:?}");
}

/// Responses drops a schema-less `json_schema` directive and reports it; a
/// well-formed one ships as `text.format`.
#[cfg(feature = "openai-responses")]
#[test]
fn a_responses_format_drop_reports_structured_output_withheld() {
    let (dropped, withheld) =
        assembled(&malformed_json_schema_format(base_req("gpt-5")), responses);
    let (sent, control) = assembled(&json_schema_format(base_req("gpt-5")), responses);

    assert!(dropped.pointer("/text/format").is_none(), "premise");
    assert_eq!(withheld, [STRUCTURED]);
    assert_eq!(sent["text"]["format"]["type"], "json_schema", "premise");
    assert!(control.is_empty(), "{control:?}");
}

/// Gemini reads only the canonical `response_format`: an Anthropic client's
/// `output_config.format` never reaches `generationConfig` and is reported,
/// while a canonical directive ships as `responseMimeType`.
#[cfg(feature = "gemini")]
#[test]
fn a_gemini_body_without_the_requested_format_reports_structured_output_withheld() {
    let (dropped, withheld) =
        assembled(&anthropic_output_format(base_req("gemini-2.5-pro")), gemini);
    let (sent, control) = assembled(&json_schema_format(base_req("gemini-2.5-pro")), gemini);

    assert!(
        dropped
            .pointer("/generationConfig/responseMimeType")
            .is_none(),
        "gemini: premise: /generationConfig/responseMimeType is absent"
    );
    assert_eq!(withheld, [STRUCTURED]);
    assert_eq!(
        sent["generationConfig"]["responseMimeType"], "application/json",
        "premise"
    );
    assert!(control.is_empty(), "{control:?}");
}

/// A strict tool rides the Anthropic-shape and Chat Completions tool entries,
/// so it alone is no withhold there.
#[test]
fn a_strict_tool_that_ships_strict_reports_nothing() {
    let mut req = base_req(CLAUDE);
    req.tools = Some(vec![ToolDef::Custom(CustomTool {
        name: "lookup".into(),
        description: None,
        input_schema: json!({"type": "object"}),
        cache_control: None,
        defer_loading: None,
        strict: Some(true),
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    })]);

    let (body, withheld) = assembled(&req, anthropic_api);

    assert_eq!(body["tools"][0]["strict"], true, "premise");
    assert!(withheld.is_empty(), "{withheld:?}");
}

/// A background probe is routectl's own traffic: it ships the same body and
/// reports nothing.
#[test]
fn a_background_probe_reports_no_withheld_control() {
    let mut req = forcing_a_tool(thinking(base_req(CLAUDE)));
    req.routectl_internal.background_probe = true;

    let (body, withheld) = assembled(&req, anthropic_api);

    assert!(body.get("thinking").is_none(), "premise");
    assert!(withheld.is_empty(), "{withheld:?}");
}

// ---------------------------------------------------------------------------
// Forced tool choice
// ---------------------------------------------------------------------------

/// A lane's name, body builder, choice slot, and rows of a client choice, the
/// choice in the body, and whether that forces a call.
#[cfg(all(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
type ChoiceLane<'a> = (
    &'static str,
    BodyOf<'a>,
    &'static str,
    Vec<(Value, Value, bool)>,
);

/// Each lane reads the choice off its own slot of the finished body. Only a
/// form that lane's format defines as forcing a call reports nothing; every
/// other one, another format's spelling sent as written included, reports the
/// forced choice withheld.
#[cfg(all(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
#[test]
fn a_body_that_forces_no_call_reports_the_forced_choice_withheld() {
    use crate::openai_compat::ReasoningDialect;
    let native_responses = |req: &ChatRequest| {
        let mut req = req.clone();
        req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;
        responses(&req)
    };
    let left_out = |choice: Value| (choice, Value::Null, false);
    let as_written = |choice: Value| (choice.clone(), choice, false);
    let sent_forcing = |choice: Value| (choice.clone(), choice, true);
    let any = || json!({"type": "any"});
    let named = || json!({"type": "function", "function": {"name": "lookup"}});
    let tool = || json!({"type": "tool", "name": "lookup"});
    let allowed = |mode: &str| json!({"type": "allowed_tools", "mode": mode, "tools": []});
    let chat_allowed =
        |mode: &str| json!({"type": "allowed_tools", "allowed_tools": {"mode": mode, "tools": []}});
    let hosted = || json!({"type": "web_search"});
    let unknown = || json!({"type": "future", "name": "lookup"});
    let messages = || {
        vec![
            (any(), any(), true),
            (json!("required"), any(), true),
            (tool(), tool(), true),
            (named(), tool(), true),
            (json!("auto"), json!({"type": "auto"}), false),
            as_written(json!({"type": "none"})),
            left_out(json!("none")),
            as_written(json!({"type": "required"})),
            as_written(json!({"any": {}})),
            as_written(json!({"tool": {"name": "lookup"}})),
            as_written(allowed("auto")),
            as_written(allowed("required")),
            (hosted(), json!({"type": "auto"}), false),
            as_written(json!({"name": "lookup"})),
            as_written(unknown()),
        ]
    };
    let gemini_named = json!({"mode": "ANY", "allowedFunctionNames": ["lookup"]});
    let auto_mode = || json!({"mode": "AUTO"});
    let lanes: [ChoiceLane<'_>; 7] = [
        ("anthropic-api", &anthropic_api, "/tool_choice", messages()),
        (
            "bedrock-invoke",
            &bedrock_invoke,
            "/tool_choice",
            messages(),
        ),
        (
            "bedrock-converse",
            &converse_on(CLAUDE),
            "/toolConfig/toolChoice",
            vec![
                (any(), json!({"any": {}}), true),
                (named(), json!({"tool": {"name": "lookup"}}), true),
                (json!("auto"), json!({"auto": {}}), false),
                left_out(json!("any")),
                left_out(allowed("required")),
                left_out(json!("")),
                left_out(unknown()),
            ],
        ),
        (
            "openai-compat",
            &chat_completions(ReasoningDialect::Passthrough),
            "/tool_choice",
            vec![
                (any(), json!("required"), true),
                (named(), named(), true),
                as_written(json!("auto")),
                as_written(json!("none")),
                as_written(json!("any")),
                as_written(json!("")),
                left_out(json!({"type": "required"})),
                left_out(json!({"any": {}})),
                left_out(chat_allowed("auto")),
                left_out(chat_allowed("required")),
                left_out(hosted()),
                left_out(json!({"name": "lookup"})),
                left_out(unknown()),
            ],
        ),
        (
            "openai-responses",
            &responses,
            "/tool_choice",
            vec![
                (any(), json!("required"), true),
                (json!({"type": "required"}), json!("required"), true),
                (named(), json!({"type": "function", "name": "lookup"}), true),
                as_written(json!("auto")),
                as_written(json!("none")),
                left_out(json!("any")),
                left_out(json!("")),
                left_out(json!({"any": {}})),
                left_out(allowed("auto")),
                left_out(allowed("required")),
                left_out(hosted()),
            ],
        ),
        (
            "openai-responses, own client",
            &native_responses,
            "/tool_choice",
            vec![
                sent_forcing(json!({"type": "custom", "name": "lookup"})),
                sent_forcing(json!({"type": "mcp", "server_label": "s", "name": "find"})),
                sent_forcing(json!({"type": "mcp", "server_label": "s"})),
                sent_forcing(json!({"type": "web_search"})),
                sent_forcing(json!({"type": "web_search_2025_08_26"})),
                sent_forcing(json!({"type": "web_search_preview"})),
                sent_forcing(json!({"type": "web_search_preview_2025_03_11"})),
                sent_forcing(allowed("required")),
                as_written(allowed("auto")),
                as_written(chat_allowed("required")),
                as_written(json!({"type": "web_search_20250305"})),
                as_written(unknown()),
            ],
        ),
        (
            "gemini",
            &gemini,
            "/toolConfig/functionCallingConfig",
            vec![
                (json!("required"), json!({"mode": "ANY"}), true),
                (named(), gemini_named, true),
                (any(), auto_mode(), false),
                (allowed("required"), auto_mode(), false),
                (json!("none"), json!({"mode": "NONE"}), false),
                left_out(json!({"type": "function", "function": {"name": "absent"}})),
            ],
        ),
    ];
    for (lane, body_of, slot, rows) in lanes {
        for (choice, wire, forces) in rows {
            let mut req = forcing_a_tool(base_req(CLAUDE));
            req.tool_choice = Some(choice.clone());

            let (body, withheld) = assembled(&req, body_of);

            let row = format!("{lane} {choice}");
            let sent = body.pointer(slot).unwrap_or(&Value::Null);
            assert_eq!(sent, &wire, "{row}: premise");
            let want: &[&str] = if forces { &[] } else { &[FORCED] };
            assert_eq!(withheld, want, "{row}");
        }
    }
}

/// Invoke removes a choice with no tool to call after the shared assembly, so
/// it reports from its own finished body; anthropic-api sends that choice.
#[test]
fn a_choice_invoke_removes_after_the_shared_assembly_is_reported_there_alone() {
    let mut req = base_req(CLAUDE);
    req.tool_choice = Some(json!({"type": "tool", "name": "lookup"}));

    let (removed, withheld) = assembled(&req, bedrock_invoke);
    let (sent, control) = assembled(&req, anthropic_api);

    assert!(removed.get("tool_choice").is_none(), "premise");
    assert_eq!(withheld, [FORCED]);
    assert_eq!(sent["tool_choice"]["type"], "tool", "premise");
    assert!(control.is_empty(), "{control:?}");
}
