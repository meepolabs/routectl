//! What an egress tells the router about the request controls its finished
//! body went out without.
//!
//! Capability evidence reads a reply against what the request asked for. When
//! the body an upstream received carries no thinking, structured-output or
//! forced-choice control the request asked for, the reply cannot show whether
//! the upstream supports that capability, so the egress records the
//! capability's key on the attempt's [`routectl_core::TranslationReport`] and
//! the router reads nothing about it from that reply. Each egress calls this
//! once, after the last pass that can remove the control, with what its own
//! body carries: it is the only place that knows.
//!
//! The request-side predicates are the ones the router's detectors read
//! ([`ReasoningConfig::requests_reasoning`],
//! [`routectl_core::capability::requests_structured_output`]), so the two
//! sides agree on what "asked for" means. A forced choice needs no predicate:
//! it is recorded for any `tool_choice` whose body forces no call, and the
//! router reads the key only for a choice it takes as forcing. A background
//! probe records nothing.

use routectl_core::capability::{
    FORCED_TOOL_CHOICE, STRUCTURED_OUTPUT, THINKING, requests_structured_output,
};
#[cfg(any(
    feature = "anthropic-api",
    feature = "gemini",
    feature = "openai-compat"
))]
use routectl_core::tool_def::FreeformLoss;
use routectl_core::wire_check::EgressKind;
use routectl_core::{ChatRequest, ReasoningConfig, ToolDef, TranslationKey};
use serde_json::Value;

/// Whether the body `egress` builds for `req` on the wire model `upstream`
/// carries the tool `td`, for a caller that must know before the body exists.
/// Each arm asks the rule that egress's own serializer applies.
///
/// `true` for an egress this build does not include and for
/// [`EgressKind::Local`]: with no serializer to ask, nothing shows the tool is
/// left out.
#[must_use]
#[cfg_attr(not(feature = "bedrock"), allow(unused_variables))]
pub fn egress_carries_tool(
    egress: EgressKind,
    upstream: &str,
    req: &ChatRequest,
    td: &ToolDef,
) -> bool {
    match egress {
        #[cfg(feature = "anthropic-api")]
        EgressKind::AnthropicApi
            if matches!(td, ToolDef::Other(v) if is_responses_search(v))
                && crate::hosted_search::sends_claude_search(req) =>
        {
            true
        }
        #[cfg(feature = "anthropic-api")]
        EgressKind::AnthropicApi | EgressKind::AnthropicApiMantle | EgressKind::BedrockInvoke => {
            crate::anthropic_api::request::carries_tool(req, td)
        }
        #[cfg(feature = "bedrock")]
        EgressKind::BedrockConverse => {
            crate::bedrock::converse::tools::carries_tool(upstream, req, td)
        }
        #[cfg(feature = "openai-compat")]
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => {
            crate::openai_compat::wire_lift::tools::carries_tool(req, td)
        }
        #[cfg(feature = "openai-responses")]
        EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle => {
            crate::openai_responses::tools::carries_tool(
                req,
                td,
                matches!(egress, EgressKind::OpenaiResponsesMantle),
            )
        }
        #[cfg(feature = "gemini")]
        EgressKind::Gemini => crate::gemini::request::carries_tool(td),
        _ => true,
    }
}

/// Whether the format of `egress` can state that no tool may be called.
#[must_use]
pub const fn egress_can_forbid_calls(egress: EgressKind) -> bool {
    !matches!(egress, EgressKind::BedrockConverse)
}

/// Whether the tool `v` is one of the Responses hosted web search tools.
#[cfg(feature = "anthropic-api")]
fn is_responses_search(v: &Value) -> bool {
    v.get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| routectl_core::tool_def::RESPONSES_HOSTED_WEB_SEARCH_TYPES.contains(&t))
}

/// Whether the body `egress` builds for `req` on the wire model `upstream`
/// leaves out `req.tool_choice` because it names a freeform tool that is not
/// sent (on an Anthropic-shaped body, any tool that is no function), demands a
/// call of a body without tools, or is a list that demands a call and allows no
/// tool that is sent. Each arm asks the rule that egress's own serializer
/// applies; `false` where there is none to ask.
#[must_use]
#[cfg_attr(not(feature = "bedrock"), allow(unused_variables))]
pub fn egress_withholds_choice(egress: EgressKind, upstream: &str, req: &ChatRequest) -> bool {
    let listed = crate::allowed_tools::convert_list(egress, upstream, req);
    if listed.as_ref().is_some_and(|listed| listed.withholds_call) {
        return true;
    }
    let req = listed.as_ref().map_or(req, |listed| &listed.request);
    match egress {
        #[cfg(feature = "anthropic-api")]
        EgressKind::AnthropicApi => {
            let converted = crate::hosted_search::convert_for_claude(req);
            let req = converted.as_ref().map_or(req, |(converted, _)| converted);
            crate::anthropic_api::request::withholds_choice(req)
        }
        #[cfg(feature = "anthropic-api")]
        EgressKind::AnthropicApiMantle => crate::anthropic_api::request::withholds_choice(req),
        #[cfg(feature = "bedrock")]
        EgressKind::BedrockInvoke => crate::bedrock::invoke::withholds_choice(req),
        #[cfg(feature = "bedrock")]
        EgressKind::BedrockConverse => {
            crate::bedrock::converse::tools::withholds_choice(upstream, req)
        }
        #[cfg(feature = "openai-compat")]
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => {
            crate::openai_compat::wire_lift::tools::withholds_choice(req)
        }
        #[cfg(feature = "openai-responses")]
        EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle => {
            let mantle = matches!(egress, EgressKind::OpenaiResponsesMantle);
            crate::openai_responses::tools::withholds_choice(req, mantle)
        }
        #[cfg(feature = "gemini")]
        EgressKind::Gemini => crate::gemini::request::withholds_choice(req),
        _ => false,
    }
}

/// Whether the body `egress` builds for `req` states one tool call per reply
/// and offers a tool the model may call: with none there is nothing to limit.
/// Each arm asks the rule that egress's own body follows; `false` where no
/// body carries `parallel_tool_calls`.
#[must_use]
#[cfg_attr(
    not(any(feature = "openai-compat", feature = "openai-responses")),
    allow(unused_variables, clippy::missing_const_for_fn)
)]
pub fn egress_states_one_call(egress: EgressKind, req: &ChatRequest) -> bool {
    match egress {
        #[cfg(feature = "openai-compat")]
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => {
            crate::parallel_tools::chat_states_one_call(req)
        }
        #[cfg(feature = "openai-responses")]
        EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle => {
            let mantle = matches!(egress, EgressKind::OpenaiResponsesMantle);
            let req = &*crate::without_allowed_list(egress, "", req);
            crate::openai_responses::tools::states_one_call(req, mantle)
        }
        _ => false,
    }
}

/// Log, once per body built, what of the client's freeform tools an egress
/// without a form for them left out. Says which kinds of thing were lost,
/// never a name, definition, input or result.
#[cfg(any(
    feature = "anthropic-api",
    feature = "gemini",
    feature = "openai-compat"
))]
pub fn warn_freeform_loss(provider_id: &str, loss: FreeformLoss) {
    if loss.any() {
        tracing::warn!(
            provider = provider_id,
            tools = loss.tools,
            tool_choice = loss.tool_choice,
            past_items = loss.past_items,
            "freeform tool, choice or past call left out: this provider's format has no form for \
             it, and the turn runs without it",
        );
    }
}

/// Which request controls a finished body carries.
#[derive(Debug, Clone, Copy, Default)]
pub struct ShippedControls {
    /// The body asks the upstream to reason (an active thinking config, a
    /// reasoning effort, or the lane's own enable flag).
    pub reasoning: bool,
    /// The body asks the upstream for constrained output (a response format,
    /// an output schema, or a strict tool).
    pub structured_output: bool,
    /// The body carries a tool choice in a form its own format defines as
    /// forcing a call. Any other value, another format's spelling included,
    /// is not one: a refusal then stays learned, which is the safe side.
    pub forced_choice: bool,
}

/// Record on `req`'s translation report each capability `req` asks for that
/// `shipped` says the body went out without.
pub fn report_withheld(req: &ChatRequest, shipped: ShippedControls) {
    if req.routectl_internal.background_probe {
        return;
    }
    let Some(report) = req.routectl_internal.translation_report.as_ref() else {
        return;
    };
    let asked_reasoning = req
        .reasoning
        .as_ref()
        .is_some_and(ReasoningConfig::requests_reasoning);
    let asked_structured = requests_structured_output(
        req.tools.as_deref().unwrap_or(&[]),
        req.provider_extras.as_ref(),
        req.response_format.as_ref(),
    );
    for (asked, carried, key) in [
        (asked_reasoning, shipped.reasoning, THINKING),
        (
            asked_structured,
            shipped.structured_output,
            STRUCTURED_OUTPUT,
        ),
        (
            req.tool_choice.is_some(),
            shipped.forced_choice,
            FORCED_TOOL_CHOICE,
        ),
    ] {
        if asked
            && !carried
            && let Some(key) = TranslationKey::from_capability_key(key)
        {
            report.record_withheld_capability(key);
        }
    }
}

/// Record on `req`'s translation report that its body carries no choice for
/// the one the client sent.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-compat",
    feature = "openai-responses"
))]
pub fn report_choice_withheld(req: &ChatRequest) {
    if req.routectl_internal.background_probe {
        return;
    }
    if let Some(report) = req.routectl_internal.translation_report.as_ref()
        && let Some(key) = TranslationKey::from_capability_key(FORCED_TOOL_CHOICE)
    {
        report.record_withheld_capability(key);
    }
}

impl ShippedControls {
    /// The controls an Anthropic-shaped object carries: the Messages body
    /// (anthropic-api, Bedrock Invoke, Bedrock Mantle) or the Converse field
    /// bag, which never holds a `tool_choice`. Reasoning is an active
    /// `thinking.type`; structured output is a non-null `output_config.format`
    /// or a strict entry in `tools`.
    #[cfg(feature = "anthropic-api")]
    pub fn anthropic_shape(body: &Value) -> Self {
        let reasoning = body
            .pointer("/thinking/type")
            .and_then(Value::as_str)
            .is_some_and(crate::anthropic_api::is_active_thinking_type);
        let format = body
            .pointer("/output_config/format")
            .is_some_and(|format| !format.is_null());
        Self {
            reasoning,
            structured_output: format || carries_strict_tool(body.get("tools"), "/strict"),
            forced_choice: body
                .get("tool_choice")
                .is_some_and(|choice| crate::anthropic_api::forcing_type(choice).is_some()),
        }
    }
}

impl ShippedControls {
    /// The controls a Chat Completions body carries. Reasoning is a
    /// `reasoning_effort`, a `reasoning` object (OpenRouter's own shape), or
    /// `chat_template_kwargs.enable_thinking: true`; a dialect that sends none
    /// of them has not established that reasoning was asked of the upstream.
    /// Structured output is a JSON `response_format` or a strict function.
    #[cfg(feature = "openai-compat")]
    pub fn chat_completions(body: &Value) -> Self {
        let reasoning = body.get("reasoning_effort").is_some()
            || body.get("reasoning").is_some_and(Value::is_object)
            || body.pointer("/chat_template_kwargs/enable_thinking") == Some(&Value::Bool(true));
        let format = body
            .pointer("/response_format/type")
            .and_then(Value::as_str)
            .is_some_and(|t| matches!(t, "json_schema" | "json_object"));
        Self {
            reasoning,
            structured_output: format || carries_strict_tool(body.get("tools"), "/function/strict"),
            forced_choice: crate::openai_compat::wire_lift::tool_choice_is_forcing(
                body.get("tool_choice"),
            ),
        }
    }
}

impl ShippedControls {
    /// The controls a Responses body carries: a `reasoning` object, and a
    /// JSON `text.format` or a strict function tool.
    #[cfg(feature = "openai-responses")]
    pub fn responses(body: &Value) -> Self {
        let format = body
            .pointer("/text/format/type")
            .and_then(Value::as_str)
            .is_some_and(|t| matches!(t, "json_schema" | "json_object"));
        Self {
            reasoning: body.get("reasoning").is_some_and(Value::is_object),
            structured_output: format || carries_strict_tool(body.get("tools"), "/strict"),
            forced_choice: body
                .get("tool_choice")
                .is_some_and(crate::openai_responses::tools::is_forcing),
        }
    }

    /// The controls a Gemini `generateContent` body carries: a
    /// `thinkingConfig` that does not turn thinking off (a zero budget does),
    /// a JSON `responseMimeType`, and function calling mode `ANY`. Function
    /// declarations have no strict member, so a strict tool alone asks for
    /// nothing this body carries.
    #[cfg(feature = "gemini")]
    pub fn gemini(body: &Value) -> Self {
        let reasoning = body
            .pointer("/generationConfig/thinkingConfig")
            .is_some_and(|config| config.get("thinkingBudget") != Some(&Value::from(0)));
        let structured_output = body
            .pointer("/generationConfig/responseMimeType")
            .and_then(Value::as_str)
            == Some("application/json");
        let mode = body.pointer("/toolConfig/functionCallingConfig/mode");
        Self {
            reasoning,
            structured_output,
            forced_choice: mode.and_then(Value::as_str) == Some("ANY"),
        }
    }
}

/// Whether a wire `tools` array holds an entry whose `pointer` reads `true`.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-compat",
    feature = "openai-responses"
))]
fn carries_strict_tool(tools: Option<&Value>, pointer: &str) -> bool {
    tools.and_then(Value::as_array).is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool.pointer(pointer).and_then(Value::as_bool) == Some(true))
    })
}

#[cfg(test)]
mod tests {
    use routectl_core::{ChatRequest, ReasoningConfig, TranslationReport};
    use serde_json::json;

    use super::{ShippedControls, report_withheld};

    fn asking_all() -> (ChatRequest, TranslationReport) {
        let report = TranslationReport::default();
        let mut req = ChatRequest {
            reasoning: Some(ReasoningConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            response_format: Some(json!({"type": "json_object"})),
            tool_choice: Some(json!("required")),
            ..Default::default()
        };
        req.routectl_internal.translation_report = Some(report.clone());
        (req, report)
    }

    fn withheld(report: &TranslationReport) -> Vec<String> {
        report
            .take_withheld_capabilities()
            .iter()
            .map(|key| key.as_str().to_string())
            .collect()
    }

    #[test]
    fn each_asked_control_the_body_lacks_is_reported_and_no_other() {
        let rows = [
            ("all shipped", [true, true, true], vec![]),
            ("reasoning withheld", [false, true, true], vec!["thinking"]),
            (
                "format withheld",
                [true, false, true],
                vec!["structured_output"],
            ),
            (
                "choice withheld",
                [true, true, false],
                vec!["forced_tool_choice"],
            ),
            (
                "all withheld",
                [false, false, false],
                vec!["thinking", "structured_output", "forced_tool_choice"],
            ),
        ];
        for (name, [reasoning, structured_output, forced_choice], want) in rows {
            let (req, report) = asking_all();

            report_withheld(
                &req,
                ShippedControls {
                    reasoning,
                    structured_output,
                    forced_choice,
                },
            );

            assert_eq!(withheld(&report), want, "{name}");
        }
    }

    #[test]
    fn a_control_the_request_never_asked_for_is_not_reported() {
        let report = TranslationReport::default();
        let mut req = ChatRequest {
            reasoning: Some(ReasoningConfig {
                enabled: Some(false),
                effort: Some("high".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        req.routectl_internal.translation_report = Some(report.clone());

        report_withheld(&req, ShippedControls::default());

        assert!(withheld(&report).is_empty());
    }

    #[test]
    fn a_background_probe_reports_nothing() {
        let (mut req, report) = asking_all();
        req.routectl_internal.background_probe = true;

        report_withheld(&req, ShippedControls::default());

        assert!(withheld(&report).is_empty());
    }

    /// Forms no serializer emits today are read all the same, so the table
    /// feeds each reader a body rather than a request.
    #[cfg(all(
        feature = "anthropic-api",
        feature = "openai-compat",
        feature = "openai-responses"
    ))]
    #[test]
    fn a_choice_forces_a_call_only_in_a_form_its_own_format_defines() {
        let nested = |mode: &str| json!({"type": "allowed_tools", "allowed_tools": {"mode": mode}});
        let flat = |mode: &str| json!({"type": "allowed_tools", "mode": mode});
        // Per choice: whether it forces on Messages, Chat and Responses.
        let rows = [
            (json!("required"), [false, true, true]),
            (json!({"type": "any"}), [true, false, false]),
            (json!({"type": "tool", "name": "f"}), [true, false, false]),
            (
                json!({"type": "function", "function": {"name": "f"}}),
                [false, true, true],
            ),
            (json!({"type": "custom", "name": "f"}), [false, true, true]),
            (
                json!({"type": "mcp", "server_label": "s"}),
                [false, false, true],
            ),
            (nested("required"), [false, false, false]),
            (nested("auto"), [false, false, false]),
            (flat("required"), [false, false, true]),
            (flat("auto"), [false, false, false]),
            (json!({"type": "allowed_tools"}), [false, false, false]),
            (json!({"type": "required"}), [false, false, false]),
            (json!({"any": {}}), [false, false, false]),
            (json!({"tool": {"name": "f"}}), [false, false, false]),
            (json!({"type": "web_search"}), [false, false, true]),
            (
                json!({"type": "future", "name": "f"}),
                [false, false, false],
            ),
            (json!({"name": "f"}), [false, false, false]),
            (json!({"type": "auto"}), [false, false, false]),
            (json!("auto"), [false, false, false]),
            (json!("none"), [false, false, false]),
            (json!("any"), [false, false, false]),
            (json!("f"), [false, false, false]),
            (json!(""), [false, false, false]),
            (json!(7), [false, false, false]),
            (json!(null), [false, false, false]),
        ];
        for (choice, forces) in rows {
            let body = json!({"tool_choice": choice});

            let read = [
                ShippedControls::anthropic_shape(&body),
                ShippedControls::chat_completions(&body),
                ShippedControls::responses(&body),
            ]
            .map(|shipped| shipped.forced_choice);

            assert_eq!(read, forces, "{choice}");
        }
    }
}
