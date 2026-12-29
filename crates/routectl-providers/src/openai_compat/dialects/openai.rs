//! The default dialect: `reasoning.effort` -> top-level `reasoning_effort`,
//! "none" for a client that turned reasoning off, and ids served the modern
//! chat shape drop sampling params and send `max_tokens` as
//! `max_completion_tokens` (see `uses_modern_chat_shape`).
//!
//! OpenAI itself sends no reasoning text, but other hosts left on this
//! dialect do, under `reasoning_content` or `reasoning`. It is lifted into
//! `reasoning_details` for a Messages or Responses client, the only place
//! their formats show it from; a Chat client gets the host's own members (see
//! `ReasoningDialect::for_reply`). What such a client sends back of it stays
//! here unless `history_reasoning = "preserve"` (see
//! `ReasoningDialect::keeps_back_plain_reasoning`).

use std::borrow::Cow;

use serde_json::Value;

use routectl_core::wire_check::{EditKind, EditSite, WireTap};
use routectl_core::{ChatRequest, Message, RequestProvenance, Result};

use super::super::dialect::ReasoningDialect;
use super::util::{
    drop_sampling_params, insert_reasoning_effort, lift_reasoning_runs, lift_unshown_reasoning,
};
use super::{Dialect, StreamedReasoning};
use crate::effort::openai_effort;
use crate::model_profile::uses_modern_chat_shape;

/// The default reasoning dialect (see module docs).
pub struct OpenAiDialect;
/// Shared instance of [`OpenAiDialect`].
pub static OPENAI: OpenAiDialect = OpenAiDialect;

impl Dialect for OpenAiDialect {
    fn format_tag(&self) -> &'static str {
        ReasoningDialect::OpenAi.format_tag()
    }

    fn lifts_reasoning_content(&self) -> bool {
        true
    }

    fn apply_response(
        &self,
        _id: &str,
        msg: &mut Message,
        client: RequestProvenance,
    ) -> Result<()> {
        lift_unshown_reasoning(msg, self.format_tag(), client);
        Ok(())
    }

    fn apply_chunk(
        &self,
        id: &str,
        val: &mut Value,
        reasoning: &mut StreamedReasoning,
    ) -> Result<()> {
        lift_reasoning_runs(id, val, self.format_tag(), reasoning)
    }

    fn apply_request(
        &self,
        _id: &str,
        obj: &mut serde_json::Map<String, Value>,
        req: &ChatRequest,
    ) -> Result<()> {
        let tap = crate::wire_declare::tap(req);
        insert_reasoning_effort(obj, self.emitted_effort(req).as_deref(), tap);
        if uses_modern_chat_shape(&req.model) {
            drop_sampling_params(obj, tap);
            // The OpenAI ingress renames the inbound `max_completion_tokens`
            // to canonical `max_tokens`; the modern shape restores it.
            if let Some(v) = obj.remove("max_tokens") {
                obj.insert("max_completion_tokens".into(), v);
                declare_max_tokens_rename(tap);
            }
        }
        Ok(())
    }

    fn emitted_effort<'r>(&self, req: &'r ChatRequest) -> Option<Cow<'r, str>> {
        openai_effort(req.reasoning.as_ref()?).map(Cow::Borrowed)
    }
}

/// A client that sent `max_tokens` sees it leave as
/// `max_completion_tokens`.
fn declare_max_tokens_rename(tap: Option<&WireTap>) {
    let Some(tap) = tap else {
        return;
    };
    let site = EditSite::MaxTokensRename;
    crate::wire_declare::declare(tap, site, "/max_tokens", EditKind::Remove);
    crate::wire_declare::declare(tap, site, "/max_completion_tokens", EditKind::Add);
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

    // Explicit effort passthrough: a positive level reaches the wire verbatim.
    #[test]
    fn explicit_effort_passes_through() {
        let mut req = user_req("gpt-5");
        req.reasoning = Some(ReasoningConfig {
            effort: Some("low".into()),
            max_tokens: None,
            enabled: None,
            exclude: None,
        });

        let body = normalize(
            "test",
            &req,
            ReasoningDialect::OpenAi,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        assert_eq!(body["reasoning_effort"], "low");
    }

    // effort:"none" is reasoning-OFF: a reasoning model with no setting thinks
    // at its default level, so the token itself goes out.
    #[test]
    fn none_effort_is_sent_as_none() {
        let mut req = user_req("gpt-5");
        req.reasoning = Some(ReasoningConfig {
            effort: Some("none".into()),
            max_tokens: None,
            enabled: None,
            exclude: None,
        });

        let body = normalize(
            "test",
            &req,
            ReasoningDialect::OpenAi,
            HistoryReasoning::Auto,
            None,
        )
        .unwrap();

        assert_eq!(body["reasoning_effort"], "none", "{body}");
    }
}
