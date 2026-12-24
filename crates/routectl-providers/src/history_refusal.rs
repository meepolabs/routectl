//! The refusals of earlier assistant turns, bound for an egress whose wire
//! has no place for the form they came in. A Chat client sends one as the
//! message's `refusal` member ([`Message::refusal`]), which only
//! openai-compat takes; a Responses client sends `refusal` content parts,
//! which only a native Responses provider gets as written.

use std::borrow::Cow;
use std::sync::Arc;

#[cfg(feature = "openai-responses")]
use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{
    ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, RequestProvenance, Role,
};
use serde_json::{Map, Value};

#[cfg(feature = "openai-responses")]
use crate::openai_responses::AuthKind;

const REFUSAL: &str = "refusal";

/// `req` with every refusal of an assistant turn as a text part of its own.
/// The `refusal` member goes after the turn's text and before its first tool
/// call; a Responses client's `refusal` part keeps its place. Borrowed when
/// no turn holds a refusal.
///
/// Each message keeps its index and each part its cache marker. A request
/// from the Messages ingress is returned as it came: `refusal` is no member
/// of that dialect, and a refusal reaches its client as text already.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini"
))]
pub fn refusals_as_text(req: &ChatRequest) -> Cow<'_, ChatRequest> {
    let takes_member = req.routectl_internal.provenance != RequestProvenance::AnthropicIngress;
    converted(req, takes_member)
}

/// [`refusals_as_text`] for openai-compat, which sends the `refusal` member
/// as it is: only a Responses client's parts are converted.
#[cfg(feature = "openai-compat")]
pub fn refusal_parts_as_text(req: &ChatRequest) -> Cow<'_, ChatRequest> {
    converted(req, false)
}

/// [`refusals_as_text`] for the Responses egress on `auth_kind`. A Responses
/// client's request to a native provider is returned as it came; on Bedrock
/// Mantle the conversion of its parts is declared, once per request and under
/// wildcards, since no map from a canonical message to its `input` item is
/// kept.
#[cfg(feature = "openai-responses")]
pub fn refusals_as_text_for_responses(
    req: &ChatRequest,
    auth_kind: AuthKind,
) -> Cow<'_, ChatRequest> {
    let from_responses = req.routectl_internal.provenance == RequestProvenance::ResponsesIngress;
    if from_responses && auth_kind != AuthKind::BedrockMantle {
        return Cow::Borrowed(req);
    }
    let sent = refusals_as_text(req);
    if from_responses
        && matches!(sent, Cow::Owned(_))
        && let Some(tap) = crate::wire_declare::tap(req)
    {
        for (path, kind) in [
            ("/input/*/content/*/type", EditKind::Rewrite),
            ("/input/*/content/*/refusal", EditKind::Remove),
            ("/input/*/content/*/text", EditKind::Add),
        ] {
            crate::wire_declare::declare(tap, EditSite::AuthSurfaceGate, path, kind);
        }
    }
    sent
}

/// `req` with its refusal parts converted when a Responses client sent it,
/// and its `refusal` members when `takes_member`.
fn converted(req: &ChatRequest, takes_member: bool) -> Cow<'_, ChatRequest> {
    let takes_parts = req.routectl_internal.provenance == RequestProvenance::ResponsesIngress;
    let is_converted = |msg: &Message| {
        matches!(msg.role, Role::Assistant)
            && (takes_member && holds_refusal_member(msg) || takes_parts && holds_refusal_part(msg))
    };
    if !req.messages.iter().any(is_converted) {
        return Cow::Borrowed(req);
    }
    let mut req = req.clone();
    for msg in Arc::make_mut(&mut req.messages) {
        if !is_converted(msg) {
            continue;
        }
        if takes_parts && let MessageContent::Parts(parts) = &mut msg.content {
            parts.iter_mut().for_each(convert_part);
        }
        if takes_member
            && holds_refusal_member(msg)
            && let Some(refusal) = msg.refusal.take()
        {
            let content = std::mem::replace(&mut msg.content, MessageContent::Null);
            msg.content = with_refusal(content, refusal);
        }
    }
    Cow::Owned(req)
}

fn holds_refusal_member(msg: &Message) -> bool {
    msg.refusal.as_ref().is_some_and(|text| !text.is_empty())
}

fn holds_refusal_part(msg: &Message) -> bool {
    matches!(&msg.content, MessageContent::Parts(parts)
        if parts.iter().any(|part| part_refusal(part).is_some()))
}

/// The text of a `refusal` part; `None` when it is empty or no string, and
/// for any other part.
fn part_refusal(part: &ContentPart) -> Option<&str> {
    match part {
        ContentPart::Other {
            type_tag, extras, ..
        } if type_tag == REFUSAL => extras
            .get(REFUSAL)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty()),
        _ => None,
    }
}

/// Make a refusal part a text part that keeps its other members and its
/// cache marker. Any other part is left as it is.
fn convert_part(part: &mut ContentPart) {
    let Some(text) = part_refusal(part).map(str::to_owned) else {
        return;
    };
    if let ContentPart::Other {
        cache_control,
        extras,
        ..
    } = part
    {
        let mut extras = std::mem::take(extras);
        extras.remove(REFUSAL);
        *part = ContentPart::Known(KnownContentPart::Text {
            text,
            citations: None,
            cache_control: cache_control.take(),
            extras,
        });
    }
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
        extras: Map::new(),
    })
}

#[cfg(all(test, feature = "openai-compat", feature = "openai-responses"))]
#[path = "history_refusal_tests.rs"]
mod tests;
