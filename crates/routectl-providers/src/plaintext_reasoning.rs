//! Prior-turn reasoning a request carries as plain text
//! ([`Message::reasoning`]), bound for an egress whose wire replays reasoning
//! only as signed or encrypted blocks: anthropic-api, Bedrock Invoke, Bedrock
//! Converse, openai-responses and gemini. None of them has a slot for the
//! plain value, so it never reaches their body.
//!
//! [`strip_plaintext_reasoning`] declares each removed slot to the wire check
//! at the key and index the client wrote it under, and says whether the
//! request lost reasoning. Each lane counts that loss under its own lane.

use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{
    ChatReasoningKey, ChatRequest, ContentPart, KnownContentPart, Message, MessageContent,
    RequestProvenance,
};

/// Declare the plain-text reasoning slot of every message in `req` removed,
/// and return true when any of it is lost: a non-empty value that the
/// message's own reasoning details or thinking parts do not already hold.
/// A null-equivalent empty value, or one a typed detail carries, is
/// declared but is not a loss.
pub fn strip_plaintext_reasoning(req: &ChatRequest) -> bool {
    let tap = crate::wire_declare::tap(req);
    let keys = client_keys(req);
    let mut lost = false;
    for (index, msg) in req.messages.iter().enumerate() {
        let Some(text) = msg.reasoning.as_deref() else {
            continue;
        };
        lost |= !text.is_empty() && !typed_reasoning_holds(msg, text);
        let (Some(tap), Some(client)) = (tap, client_index(req, index)) else {
            continue;
        };
        for key in keys {
            crate::wire_declare::declare(
                tap,
                EditSite::HistoryReasoningStrip,
                format!("/messages/{client}/{key}"),
                EditKind::Remove,
            );
        }
    }
    lost
}

/// The key or keys the client body held the plain reasoning under. A Chat
/// client's spelling is the one its ingress recorded; with none recorded,
/// the Chat ingress folded a spelling it did not record, so no key can be
/// named. Every other body carries the value under canonical `reasoning`.
const fn client_keys(req: &ChatRequest) -> &'static [&'static str] {
    let internal = &req.routectl_internal;
    match (internal.chat_reasoning_key, internal.provenance) {
        (Some(ChatReasoningKey::Reasoning), _) => &["reasoning"],
        (Some(ChatReasoningKey::ReasoningContent), _) => &["reasoning_content"],
        (Some(ChatReasoningKey::Both), _) => &["reasoning", "reasoning_content"],
        (None, RequestProvenance::OpenaiIngress) | (Some(_), _) => &[],
        (None, _) => &["reasoning"],
    }
}

/// The client index of canonical message `index`: the Chat ingress's record
/// when it still describes `messages`, the canonical index when there is no
/// record, and `None` when the record no longer matches, so nothing is named.
fn client_index(req: &ChatRequest, index: usize) -> Option<usize> {
    let record = &req.routectl_internal.chat_message_indices;
    if record.is_empty() {
        Some(index)
    } else if record.len() == req.messages.len() {
        record.get(index).copied()
    } else {
        None
    }
}

/// True when `msg`'s reasoning details or thinking parts already hold
/// `text`: one entry's text, or all of them joined in order.
fn typed_reasoning_holds(msg: &Message, text: &str) -> bool {
    let details = msg.reasoning_details.iter().filter_map(|d| {
        d.payload
            .get("text")
            .or_else(|| d.payload.get("summary"))
            .and_then(serde_json::Value::as_str)
    });
    let parts = match &msg.content {
        MessageContent::Parts(parts) => parts.as_slice(),
        MessageContent::Text(_) | MessageContent::Null => &[],
    };
    let thinking = parts.iter().filter_map(|p| match p {
        ContentPart::Known(KnownContentPart::Thinking { thinking, .. }) => Some(thinking.as_str()),
        _ => None,
    });
    let held: Vec<&str> = details.chain(thinking).collect();
    held.contains(&text) || (!held.is_empty() && held.concat() == text)
}

/// Shared fixtures for each lane's plain-text reasoning rows, so the five
/// lanes judge one request shape.
#[cfg(test)]
pub mod test_support {
    use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
    use routectl_core::{
        ChatReasoningKey, ChatRequest, ContentPart, KnownContentPart, Message, MessageContent,
        ReasoningDetail, ReasoningDetailKind, RequestProvenance, Role, SystemContent,
    };

    /// The class each lane counts.
    pub const CLASS: &str = "reasoning_plaintext_unsupported";

    /// Text planted only in the plain reasoning slots, so a body that
    /// carried any of it is caught by a substring check.
    pub const PLAIN_THOUGHT: &str = "PLAIN_HISTORY_THOUGHT";

    fn turn(role: Role, text: &str) -> Message {
        Message {
            refusal: None,
            role,
            content: MessageContent::Text(text.into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// A Chat client's request after its ingress lifted a leading system
    /// turn: three assistant turns, each carrying plain reasoning, written
    /// by the client under both keys. Canonical index 1, 3 and 5 are client
    /// index 2, 4 and 6.
    pub fn chat_request_with_plain_reasoning(model: &str) -> ChatRequest {
        let mut messages = vec![turn(Role::User, "q0")];
        for i in 0..3 {
            messages.push(Message {
                reasoning: Some(format!("{PLAIN_THOUGHT} {i}")),
                ..turn(Role::Assistant, &format!("answer {i}"))
            });
            messages.push(turn(Role::User, &format!("q{}", i + 1)));
        }
        let mut req = ChatRequest {
            model: model.into(),
            system: Some(SystemContent::Text("be brief".into())),
            messages: messages.into(),
            max_tokens: Some(64),
            ..Default::default()
        };
        let internal = &mut req.routectl_internal;
        internal.provenance = RequestProvenance::OpenaiIngress;
        internal.chat_reasoning_key = Some(ChatReasoningKey::Both);
        internal.chat_message_indices = (1..=7).collect();
        req
    }

    /// The paths [`chat_request_with_plain_reasoning`] must be declared at.
    pub fn expected_strip_paths() -> Vec<String> {
        [2, 4, 6]
            .iter()
            .flat_map(|i| {
                [
                    format!("/messages/{i}/reasoning"),
                    format!("/messages/{i}/reasoning_content"),
                ]
            })
            .collect()
    }

    /// An assistant history whose reasoning is signed only: a signed
    /// thinking detail and a signed thinking part, no plain slot.
    pub fn signed_only_request(model: &str) -> ChatRequest {
        let signature = "EhI0VniQ";
        let assistant = Message {
            content: MessageContent::Parts(vec![
                ContentPart::Known(KnownContentPart::Thinking {
                    thinking: "signed part".into(),
                    signature: Some(signature.into()),
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Text {
                    text: "answer".into(),
                    citations: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
            ]),
            reasoning_details: vec![ReasoningDetail {
                kind: ReasoningDetailKind::Text,
                id: None,
                format: Some("anthropic-claude-v1".into()),
                index: Some(0),
                payload: serde_json::json!({"text": "signed detail", "signature": signature}),
            }],
            ..turn(Role::Assistant, "")
        };
        let mut req = ChatRequest {
            model: model.into(),
            messages: vec![turn(Role::User, "q0"), assistant, turn(Role::User, "q1")].into(),
            max_tokens: Some(64),
            ..Default::default()
        };
        req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
        req
    }

    /// `req` with a fresh tap riding it, and the tap.
    pub fn tapped(req: &ChatRequest) -> (ChatRequest, WireTap) {
        let mut req = req.clone();
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());
        (req, tap)
    }

    /// The reasoning-slot removals the tap holds, under any history
    /// reasoning site, sorted.
    pub fn reasoning_slot_strips(tap: &WireTap) -> Vec<String> {
        let mut paths: Vec<String> = tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .filter(|e| e.site() == EditSite::HistoryReasoningStrip && e.kind() == EditKind::Remove)
            .map(|e| e.path().to_string())
            .filter(|p| p.ends_with("/reasoning") || p.ends_with("/reasoning_content"))
            .collect();
        paths.sort();
        paths
    }

    /// The `(lane, CLASS)` drop counter.
    pub fn drop_count(lane: &str) -> u64 {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == lane && e.drop_class == CLASS)
            .map_or(0, |e| e.drop_count)
    }
}

#[cfg(test)]
#[path = "plaintext_reasoning_tests.rs"]
mod tests;
