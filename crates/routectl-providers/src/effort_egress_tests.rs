//! [`crate::effort::egress_effort`] says before a body exists which effort it
//! will carry. Each row builds the real body of every egress a learned effort
//! refusal applies to and compares the level it holds with that answer.

use std::sync::Arc;

use routectl_core::wire_check::EgressKind;
use routectl_core::{
    AnthropicThinking, ChatRequest, Message, MessageContent, Provider, ReasoningConfig,
    RequestProvenance as From, Role, ThinkingObject,
};
use serde_json::{Value, json};

use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use crate::effort::egress_effort;
use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use crate::openai_responses::{AuthKind, OpenAiResponsesConfig};

const CLAUDE: &str = "anthropic.claude-sonnet-4-5";
const NON_CLAUDE: &str = "meta.llama4-maverick-17b-instruct-v1";

const EGRESSES: [EgressKind; 8] = [
    EgressKind::AnthropicApi,
    EgressKind::AnthropicApiMantle,
    EgressKind::BedrockInvoke,
    EgressKind::BedrockConverse,
    EgressKind::OpenaiResponses,
    EgressKind::OpenaiResponsesMantle,
    EgressKind::OpenaiCompat,
    EgressKind::OpenaiCompatMantle,
];

fn body(egress: EgressKind, model: &str, req: &ChatRequest) -> Value {
    let bedrock = |api_shape| BedrockConfig {
        id: "p".into(),
        region: "us-west-2".into(),
        model_id: model.into(),
        api_shape,
        creds: BedrockCreds::BearerKey { key: "k".into() },
        user_agent: None,
        header_extras: Vec::new(),
    };
    let responses = |auth_kind| {
        let mut cfg = OpenAiResponsesConfig::new("p", "k");
        cfg.auth_kind = auth_kind;
        provider_with_scratch_jar(cfg).normalize_request(req)
    };
    match egress {
        EgressKind::AnthropicApi | EgressKind::AnthropicApiMantle => {
            let mantle = egress == EgressKind::AnthropicApiMantle;
            crate::anthropic_api::request::normalize("p", req, false, None, false, true, mantle)
        }
        EgressKind::BedrockInvoke => {
            crate::bedrock::invoke::normalize_request(&bedrock(BedrockApiShape::Invoke), req)
        }
        EgressKind::BedrockConverse => {
            crate::bedrock::converse::normalize_request(&bedrock(BedrockApiShape::Converse), req)
        }
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => {
            use crate::openai_compat::{HistoryReasoning, ReasoningDialect};
            let dialect = req
                .routectl_internal
                .reasoning_dialect
                .map_or(ReasoningDialect::OpenAi, ReasoningDialect::from);
            let history = HistoryReasoning::Auto;
            crate::openai_compat::request::normalize("p", req, dialect, history, None)
        }
        EgressKind::OpenaiResponses => responses(AuthKind::ApiKey),
        EgressKind::OpenaiResponsesMantle => responses(AuthKind::BedrockMantle),
        other => panic!("no body for {}", other.label()),
    }
    .expect("the body assembles")
}

fn effort_in(egress: EgressKind, body: &Value) -> Option<&str> {
    let at = match egress {
        EgressKind::BedrockConverse => "/additionalModelRequestFields/output_config/effort",
        EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle => "/reasoning/effort",
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => "/reasoning_effort",
        _ => "/output_config/effort",
    };
    body.pointer(at).and_then(Value::as_str)
}

fn request(from: From, reasoning: ReasoningConfig, extras: Option<Value>) -> ChatRequest {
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
        max_tokens: Some(8192),
        reasoning: Some(reasoning),
        provider_extras: extras,
        ..Default::default()
    };
    req.routectl_internal.provenance = from;
    req
}

fn effort(level: &str) -> ReasoningConfig {
    ReasoningConfig {
        effort: Some(level.into()),
        ..Default::default()
    }
}

/// A Messages client's `output_config.effort`, beside `thinking` when given.
fn messages_client(level: &str, thinking: Option<&str>) -> ChatRequest {
    let extras = json!({"output_config": {"effort": level}});
    let mut req = request(From::AnthropicIngress, effort(level), Some(extras));
    req.routectl_internal.anthropic_thinking =
        thinking.map_or(AnthropicThinking::SentNone, |kind| {
            let object = json!({"type": kind});
            AnthropicThinking::Sent(ThinkingObject::from_client(object).expect("an object"))
        });
    req
}

/// `req` with the operator's `output_config` laid over the client's extras.
fn with_operator_config(mut req: ChatRequest, config: &Value) -> ChatRequest {
    let layer = json!({ "output_config": config });
    let extras = req.provider_extras.get_or_insert_with(|| json!({}));
    extras["output_config"] = config.clone();
    req.routectl_internal.operator_payload_extras = Some(Arc::new(layer));
    req
}

fn forced(mut req: ChatRequest) -> ChatRequest {
    let tool = json!({"name": "lookup", "input_schema": {"type": "object"}});
    req.tools = Some(vec![serde_json::from_value(tool).expect("a tool")]);
    req.tool_choice = Some(json!({"type": "any"}));
    req
}

fn zero_budget() -> ReasoningConfig {
    ReasoningConfig {
        max_tokens: Some(0),
        ..Default::default()
    }
}

fn requests() -> Vec<(&'static str, ChatRequest)> {
    let operator = json!({"effort": "high"});
    let chat = |reasoning| request(From::OpenaiIngress, reasoning, None);
    let budget = |enabled| ReasoningConfig {
        max_tokens: Some(4096),
        enabled,
        ..Default::default()
    };
    let foreign = json!({"output_config": {"effort": "max"}, "reasoning": {"effort": "max"}});
    let mut split = messages_client("xhigh", Some("adaptive"));
    split.provider_extras = Some(json!({"output_config": {"format": {"type": "json_object"}}}));
    let mut non_string = messages_client("xhigh", None);
    non_string.provider_extras = Some(json!({"output_config": {"effort": 3}}));
    let mut forced_search = request(From::ResponsesIngress, effort("high"), None);
    forced_search.tools = Some(vec![routectl_core::ToolDef::Other(
        json!({"type": "web_search"}),
    )]);
    forced_search.tool_choice = Some(json!({"type": "web_search"}));
    vec![
        ("a forced hosted search", forced_search),
        ("effort alone", messages_client("minimal", None)),
        ("effort none", messages_client("none", Some("adaptive"))),
        ("adaptive", messages_client("xhigh", Some("adaptive"))),
        ("disabled", messages_client("xhigh", Some("disabled"))),
        ("format alone beside adaptive", split),
        ("an effort that is no string", non_string),
        (
            "forced tool, the client's effort",
            forced(messages_client("xhigh", Some("adaptive"))),
        ),
        ("chat effort", chat(effort("minimal"))),
        ("chat effort none", chat(effort("none"))),
        ("chat budget", chat(budget(None))),
        ("chat budget turned off", chat(budget(Some(false)))),
        (
            "chat effort turned off",
            chat(ReasoningConfig {
                enabled: Some(false),
                ..effort("high")
            }),
        ),
        (
            "forced tool, a composed effort",
            forced(chat(effort("low"))),
        ),
        (
            "extras of another format",
            request(From::OpenaiIngress, effort("low"), Some(foreign)),
        ),
        (
            "operator effort over the client's",
            with_operator_config(messages_client("xhigh", Some("adaptive")), &operator),
        ),
        (
            "operator effort over a chat client's",
            with_operator_config(chat(effort("low")), &operator),
        ),
        ("chat budget of zero", chat(zero_budget())),
        ("messages thinking disabled", {
            let off = ReasoningConfig {
                enabled: Some(false),
                ..Default::default()
            };
            request(From::AnthropicIngress, off, None)
        }),
        ("operator Chat effort over a client's none", {
            let mut req = chat(effort("none"));
            let layer = json!({"reasoning_effort": "high"});
            req.provider_extras = Some(layer.clone());
            req.routectl_internal.operator_payload_extras = Some(Arc::new(layer));
            req
        }),
        (
            "a Chat effort another format's client left in its extras",
            request(
                From::AnthropicIngress,
                effort("none"),
                Some(json!({"reasoning_effort": "high"})),
            ),
        ),
        (
            "operator effort alone",
            with_operator_config(chat(ReasoningConfig::default()), &operator),
        ),
    ]
}

/// Mutation check: return the merged extras effort for any one egress arm of
/// `egress_effort` -> red on that egress's operator rows.
#[test]
fn the_effort_answer_is_the_level_each_body_carries() {
    let mut carried = std::collections::BTreeMap::<&str, usize>::new();
    for (name, req) in requests() {
        for egress in EGRESSES {
            for model in [CLAUDE, NON_CLAUDE] {
                // Act
                let body = body(egress, model, &req);
                let answer = egress_effort(egress, model, &req);

                // Assert
                let label = format!("{name} on {} for {model}", egress.label());
                assert_eq!(
                    answer.as_deref(),
                    effort_in(egress, &body),
                    "{label}: {body}"
                );
                *carried.entry(egress.label()).or_default() += usize::from(answer.is_some());
            }
        }
    }
    assert_eq!(carried.len(), EGRESSES.len());
    assert!(carried.values().all(|n| *n > 0), "premise: {carried:?}");
}

/// Turning thinking off reaches an OpenAI-format body as "none" and nothing
/// beside it, whichever way the client wrote it; a request that says nothing
/// about thinking carries nothing.
///
/// Mutation check: read `effort` alone in `openai_effort` -> red on the
/// disabled and zero-budget rows.
#[test]
fn thinking_turned_off_is_an_explicit_none_on_every_openai_format_body() {
    let off = |enabled, level: Option<&str>, max_tokens| ReasoningConfig {
        enabled,
        effort: level.map(str::to_string),
        max_tokens,
        ..Default::default()
    };
    let rows = [
        ("effort none", Some(off(None, Some("none"), None))),
        ("disabled", Some(off(Some(false), None, None))),
        (
            "disabled beside a level",
            Some(off(Some(false), Some("high"), None)),
        ),
        (
            "disabled beside a budget",
            Some(off(Some(false), None, Some(8192))),
        ),
        (
            "none beside a budget",
            Some(off(None, Some("none"), Some(8192))),
        ),
        ("a budget of zero", Some(zero_budget())),
        ("control: nothing said", None),
        ("control: an empty config", Some(ReasoningConfig::default())),
    ];
    let lanes = [
        (EgressKind::OpenaiCompat, "/reasoning_effort", json!("none")),
        (
            EgressKind::OpenaiCompatMantle,
            "/reasoning_effort",
            json!("none"),
        ),
        (
            EgressKind::OpenaiResponses,
            "/reasoning",
            json!({"effort": "none"}),
        ),
        (
            EgressKind::OpenaiResponsesMantle,
            "/reasoning",
            json!({"effort": "none"}),
        ),
    ];
    for from in [
        From::OpenaiIngress,
        From::AnthropicIngress,
        From::ResponsesIngress,
    ] {
        for (name, reasoning) in rows.clone() {
            for (egress, at, off) in &lanes {
                // Arrange
                let mut req = request(from, ReasoningConfig::default(), None);
                req.reasoning.clone_from(&reasoning);

                // Act
                let body = body(*egress, CLAUDE, &req);

                // Assert
                let want = (!name.starts_with("control")).then_some(off);
                let label = format!("{name} from {from:?} on {}", egress.label());
                assert_eq!(body.pointer(at), want, "{label}: {body}");
            }
        }
    }
}

/// A dialect with its own way to turn thinking off keeps it, and the effort
/// answer for it is no "none".
#[test]
fn a_dialect_with_its_own_off_form_sends_no_reasoning_effort() {
    use routectl_core::CoreReasoningDialect as D;
    for dialect in [
        D::Vllm,
        D::Deepseek,
        D::Openrouter,
        D::RawThinkTag,
        D::Passthrough,
    ] {
        // Arrange
        let mut req = request(From::OpenaiIngress, effort("none"), None);
        req.routectl_internal.reasoning_dialect = Some(dialect);

        // Act
        let body = body(EgressKind::OpenaiCompat, CLAUDE, &req);
        let answer = egress_effort(EgressKind::OpenaiCompat, CLAUDE, &req);

        // Assert
        assert!(
            body.get("reasoning_effort").is_none(),
            "{dialect:?}: {body}"
        );
        assert_eq!(answer, None, "{dialect:?}");
    }
}
