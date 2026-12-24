//! The refusal of an earlier assistant turn ([`Message::refusal`]), bound for
//! an egress whose wire has no member for one: every egress but
//! openai-compat, which sends the member as it is.

use std::borrow::Cow;
use std::sync::Arc;

use routectl_core::{
    ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, RequestProvenance, Role,
};

/// `req` with the refusal of each assistant turn as a text part of its own,
/// after the turn's text and before its first tool call. Borrowed when no
/// turn holds a refusal.
///
/// Each message keeps its index and each part its cache marker. A request
/// from the Messages ingress is returned as it came: `refusal` is no member
/// of that dialect, and a refusal reaches its client as text already.
pub fn refusals_as_text(req: &ChatRequest) -> Cow<'_, ChatRequest> {
    if req.routectl_internal.provenance == RequestProvenance::AnthropicIngress
        || !req.messages.iter().any(holds_refusal)
    {
        return Cow::Borrowed(req);
    }
    let mut req = req.clone();
    for msg in Arc::make_mut(&mut req.messages) {
        if holds_refusal(msg)
            && let Some(refusal) = msg.refusal.take()
        {
            let content = std::mem::replace(&mut msg.content, MessageContent::Null);
            msg.content = with_refusal(content, refusal);
        }
    }
    Cow::Owned(req)
}

fn holds_refusal(msg: &Message) -> bool {
    matches!(msg.role, Role::Assistant) && msg.refusal.as_ref().is_some_and(|text| !text.is_empty())
}

fn with_refusal(content: MessageContent, refusal: String) -> MessageContent {
    let mut parts = match content {
        MessageContent::Null => return MessageContent::Text(refusal),
        MessageContent::Text(text) if text.is_empty() => return MessageContent::Text(refusal),
        MessageContent::Text(text) => vec![text_part(text)],
        MessageContent::Parts(parts) => parts,
    };
    let first_call = parts
        .iter()
        .position(|part| matches!(part, ContentPart::Known(KnownContentPart::ToolUse { .. })))
        .unwrap_or(parts.len());
    parts.insert(first_call, text_part(refusal));
    MessageContent::Parts(parts)
}

fn text_part(text: String) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text,
        citations: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })
}

#[cfg(test)]
#[path = "history_refusal_tests.rs"]
mod tests;
