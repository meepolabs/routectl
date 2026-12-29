//! DeepSeek: `reasoning_content` field on responses (lifted to
//! `reasoning_details[format=deepseek-v1]`); echoed assistant
//! `reasoning_content` in history triggers 400 (stripped on outgoing).
//! Reasoner variants drop sampling params (see `uses_modern_chat_shape`).
//!
//! Reasoning effort derivation:
//! When the canonical request has `reasoning.effort` set, it is forwarded
//! verbatim as `reasoning_effort`. When only `reasoning.max_tokens` is
//! present, an effort string is derived from the budget:
//!   max_tokens <= 8192 (`effort::level_from_budget` medium or below) -> "medium"
//!   max_tokens > 8192 (high, xhigh or max band) -> "high"
//! Operator-supplied effort always wins over the derived value.

use std::borrow::Cow;

use serde_json::Value;

use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{ChatRequest, Message, RequestProvenance, Result};

use super::super::dialect::ReasoningDialect;
use super::util::{
    derive_reasoning_effort, drop_sampling_params, insert_reasoning_effort,
    lift_delta_reasoning_content, lift_reasoning_content_field, preserve_history_reasoning_content,
};
use super::{Dialect, HistoryReplay, StreamedReasoning};
use crate::effort::wire_effort;
use crate::model_profile::uses_modern_chat_shape;

/// DeepSeek reasoning dialect (see module docs).
pub struct DeepSeekDialect;
/// Shared instance of [`DeepSeekDialect`].
pub static DEEPSEEK: DeepSeekDialect = DeepSeekDialect;

impl Dialect for DeepSeekDialect {
    fn format_tag(&self) -> &'static str {
        ReasoningDialect::DeepSeek.format_tag()
    }

    fn strip_history_reasoning(&self) -> bool {
        true
    }

    fn lifts_reasoning_content(&self) -> bool {
        true
    }

    fn emitted_effort<'r>(&self, req: &'r ChatRequest) -> Option<Cow<'r, str>> {
        let effort = derive_reasoning_effort(req)?;
        wire_effort(&effort).map(|level| Cow::Owned(level.to_string()))
    }

    fn apply_request(
        &self,
        _id: &str,
        obj: &mut serde_json::Map<String, Value>,
        req: &ChatRequest,
    ) -> Result<()> {
        let tap = crate::wire_declare::tap(req);
        // Baked seed verdict: no recorded DeepSeek refusal exists to ground a
        // learned repair or show the host's envelope parses, so there is no
        // evidence the rule could be relearned; it stays until there is.
        // SEED-VERDICT: acceptance-seed -- no recorded refusal from this host
        // exists to ground a learned repair, so the sampling drop stays baked.
        if uses_modern_chat_shape(&req.model) {
            drop_sampling_params(obj, tap);
        }
        insert_reasoning_effort(obj, self.emitted_effort(req).as_deref(), tap);
        // History-reasoning shaping (strip vs preserve) is owned by
        // the egress runtime in `request::normalize`, gated by the
        // provider's `history_reasoning` knob. Do NOT call
        // strip/preserve helpers here -- if we did, the runtime's
        // preserve-mode rewrite would be undone.
        Ok(())
    }

    /// Preserve outgoing assistant reasoning as `reasoning_content`
    /// on the wire. Required by DeepSeek v4+ which 400s with
    /// `"reasoning_content in the thinking mode must be passed back
    /// to the API"` if echo-back is missing.
    fn preserve_history_reasoning(
        &self,
        id: &str,
        obj: &mut serde_json::Map<String, Value>,
        replay: &HistoryReplay<'_>,
    ) -> Result<()> {
        preserve_history_reasoning_content(id, obj, replay)?;
        insert_empty_reasoning_content_on_tool_call_turns(obj, replay);
        Ok(())
    }

    fn apply_response(
        &self,
        _id: &str,
        msg: &mut Message,
        _client: RequestProvenance,
    ) -> Result<()> {
        lift_reasoning_content_field(msg, self.format_tag());
        Ok(())
    }

    fn apply_chunk(
        &self,
        id: &str,
        val: &mut Value,
        reasoning: &mut StreamedReasoning,
    ) -> Result<()> {
        lift_delta_reasoning_content(id, val, self.format_tag(), reasoning)
    }
}

/// Give every reasoning-less assistant `tool_calls` turn an empty
/// `reasoning_content`. DeepSeek's thinking mode rejects a tool-call turn
/// whose `reasoning_content` key is ABSENT but accepts an explicit empty
/// value; a plain-text assistant turn stays without the key.
/// SEED-VERDICT: acceptance-seed -- learned repair can only remove or rewrite
/// a field, never add one, so the empty value is inserted before send.
fn insert_empty_reasoning_content_on_tool_call_turns(
    obj: &mut serde_json::Map<String, Value>,
    replay: &HistoryReplay<'_>,
) {
    let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for (index, m) in messages
        .iter_mut()
        .enumerate()
        .filter_map(|(index, m)| m.as_object_mut().map(|m| (index, m)))
    {
        let is_assistant = m.get("role").and_then(Value::as_str) == Some("assistant");
        if is_assistant && !m.contains_key("reasoning_content") && carries_tool_calls(m) {
            m.insert("reasoning_content".into(), Value::String(String::new()));
            replay.declare(
                EditSite::RequiredFieldDefault,
                index,
                "reasoning_content",
                EditKind::Add,
            );
        }
    }
}

/// True when the message carries a non-empty `tool_calls` array.
fn carries_tool_calls(m: &serde_json::Map<String, Value>) -> bool {
    m.get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty())
}

#[cfg(test)]
mod tests {
    use routectl_core::{ChatRequest, Message, MessageContent, ReasoningConfig, Role};

    use super::super::super::HistoryReasoning;
    use super::super::super::dialect::ReasoningDialect;
    use super::super::super::request::normalize;

    fn user_req(model: &str) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hello".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        }
    }

    // Explicit effort passthrough: operator-supplied effort travels verbatim.
    #[test]
    fn explicit_effort_passes_through() {
        // Arrange
        let mut req = user_req("deepseek-reasoner");
        req.reasoning = Some(ReasoningConfig {
            effort: Some("low".into()),
            max_tokens: None,
            enabled: Some(true),
            exclude: None,
        });

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert: explicit effort "low" must reach the wire verbatim.
        assert_eq!(body["reasoning_effort"], "low");
    }

    // Operator-supplied effort wins when both effort and max_tokens are set.
    #[test]
    fn explicit_effort_wins_over_derived_from_max_tokens() {
        // Arrange: effort="low" + budget_tokens=16000 (would derive "high").
        let mut req = user_req("deepseek-reasoner");
        req.reasoning = Some(ReasoningConfig {
            effort: Some("low".into()),
            max_tokens: Some(16000),
            enabled: Some(true),
            exclude: None,
        });

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert: "low" wins; budget_tokens alone would have produced "high".
        assert_eq!(
            body["reasoning_effort"], "low",
            "explicit effort must take precedence over derived value"
        );
    }

    // max_tokens below threshold derives "medium".
    #[test]
    fn max_tokens_below_threshold_derives_medium() {
        // Arrange: no effort, budget 4096 < 8192.
        let mut req = user_req("deepseek-chat");
        req.reasoning = Some(ReasoningConfig {
            effort: None,
            max_tokens: Some(4096),
            enabled: Some(true),
            exclude: None,
        });

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert
        assert_eq!(body["reasoning_effort"], "medium");
    }

    // max_tokens at the top of the medium band derives "medium".
    #[test]
    fn max_tokens_at_medium_band_top_derives_medium() {
        // Arrange: no effort, budget 8192 (highest medium budget).
        let mut req = user_req("deepseek-chat");
        req.reasoning = Some(ReasoningConfig {
            effort: None,
            max_tokens: Some(8192),
            enabled: Some(true),
            exclude: None,
        });

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert
        assert_eq!(body["reasoning_effort"], "medium");
    }

    // max_tokens above threshold derives "high".
    #[test]
    fn max_tokens_above_threshold_derives_high() {
        // Arrange: no effort, budget 16000 (high band).
        let mut req = user_req("deepseek-chat");
        req.reasoning = Some(ReasoningConfig {
            effort: None,
            max_tokens: Some(16000),
            enabled: Some(true),
            exclude: None,
        });

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert
        assert_eq!(body["reasoning_effort"], "high");
    }

    // No reasoning -> no reasoning_effort emitted.
    #[test]
    fn no_reasoning_emits_no_effort() {
        // Arrange: reasoning field absent entirely.
        let req = user_req("deepseek-chat");

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert
        assert!(
            body.get("reasoning_effort").is_none(),
            "no reasoning config must not emit reasoning_effort: {body}"
        );
    }

    // Reasoning explicitly disabled must NOT emit reasoning_effort,
    // even when an effort value is set (e.g. a model output_config default).
    #[test]
    fn disabled_reasoning_emits_no_effort() {
        // Arrange: enabled=false but an effort is still present.
        let mut req = user_req("deepseek-chat");
        req.reasoning = Some(ReasoningConfig {
            effort: Some("high".into()),
            max_tokens: None,
            enabled: Some(false),
            exclude: None,
        });

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert: disabled reasoning suppresses the effort entirely.
        assert!(
            body.get("reasoning_effort").is_none(),
            "disabled reasoning must not emit reasoning_effort: {body}"
        );
    }

    // effort:"none" is reasoning-OFF: no reasoning_effort may reach the wire,
    // and it must NOT be replaced by a positive level.
    #[test]
    fn none_effort_omits_reasoning_effort() {
        // Arrange: effort "none", nothing else set.
        let mut req = user_req("deepseek-reasoner");
        req.reasoning = Some(ReasoningConfig {
            effort: Some("none".into()),
            max_tokens: None,
            enabled: None,
            exclude: None,
        });

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::DeepSeek,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        // Assert
        assert!(
            body.get("reasoning_effort").is_none(),
            "effort:none must omit reasoning_effort, not emit a positive level: {body}"
        );
    }

    // ----- history_reasoning on an assistant tool_calls turn -----

    /// A conversation whose assistant turn called a tool and carried no
    /// reasoning, followed by the tool result.
    fn reasoningless_tool_call_req() -> ChatRequest {
        let mut req = user_req("deepseek-v4-flash");
        let mut msgs = req.messages.to_vec();
        msgs.push(Message {
            refusal: None,
            role: Role::Assistant,
            content: MessageContent::Text(String::new()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![serde_json::json!({
                "id": "call_1",
                "type": "function",
                "function": {"name": "lookup", "arguments": "{}"},
            })]),
            extras: serde_json::Map::new(),
        });
        msgs.push(Message {
            refusal: None,
            role: Role::Tool,
            content: MessageContent::Text("42".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: Some("call_1".into()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        });
        req.messages = msgs.into();
        req
    }

    fn wire_messages(req: &ChatRequest, mode: HistoryReasoning) -> Vec<serde_json::Value> {
        let body = normalize("test", req, ReasoningDialect::DeepSeek, mode, None).unwrap();
        body["messages"].as_array().expect("messages array").clone()
    }

    fn assistant_turn(messages: &[serde_json::Value]) -> &serde_json::Value {
        messages
            .iter()
            .find(|m| m["role"] == "assistant")
            .expect("assistant turn on the wire")
    }

    #[test]
    fn preserve_emits_empty_reasoning_content_on_a_reasoningless_tool_call_turn() {
        let messages = wire_messages(&reasoningless_tool_call_req(), HistoryReasoning::Preserve);

        let assistant = assistant_turn(&messages);
        assert_eq!(assistant["reasoning_content"], "", "got {assistant}");
        let tool = messages.iter().find(|m| m["role"] == "tool").unwrap();
        assert!(tool.get("reasoning_content").is_none(), "got {tool}");
    }

    #[test]
    fn preserve_keeps_real_reasoning_on_a_tool_call_turn() {
        let mut req = reasoningless_tool_call_req();
        let mut msgs = req.messages.to_vec();
        msgs[1].reasoning = Some("look it up".into());
        req.messages = msgs.into();

        let messages = wire_messages(&req, HistoryReasoning::Preserve);

        assert_eq!(assistant_turn(&messages)["reasoning_content"], "look it up");
    }

    #[test]
    fn preserve_leaves_a_plain_reasoningless_assistant_turn_without_the_key() {
        let mut req = reasoningless_tool_call_req();
        let mut msgs = req.messages.to_vec();
        msgs[1].tool_calls = None;
        msgs[1].content = MessageContent::Text("done".into());
        msgs.truncate(2);
        req.messages = msgs.into();

        let messages = wire_messages(&req, HistoryReasoning::Preserve);

        let assistant = assistant_turn(&messages);
        assert!(
            assistant.get("reasoning_content").is_none(),
            "got {assistant}"
        );
    }

    #[test]
    fn auto_and_strip_emit_no_reasoning_content_on_a_tool_call_turn() {
        let req = reasoningless_tool_call_req();
        for mode in [HistoryReasoning::Auto, HistoryReasoning::Strip] {
            let messages = wire_messages(&req, mode);

            let assistant = assistant_turn(&messages);
            assert!(
                assistant.get("reasoning_content").is_none(),
                "{mode:?} must not gain the key; got {assistant}"
            );
            assert!(assistant.get("tool_calls").is_some());
        }
    }
}
