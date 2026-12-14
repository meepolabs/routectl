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
    ReasoningDetail, RequestProvenance,
};

/// One typed reasoning entry of a message, which may hold the same text as
/// its plain value.
#[derive(Clone, Copy)]
pub enum TypedReasoning<'a> {
    /// An entry of [`Message::reasoning_details`].
    Detail(&'a ReasoningDetail),
    /// A thinking content part. The openai-responses lane decides by the
    /// variant alone; every other lane reads its text.
    #[cfg_attr(
        not(any(feature = "anthropic-api", feature = "gemini")),
        allow(dead_code)
    )]
    Part(&'a ContentPart),
}

/// Declare the plain-text reasoning slot of every message in `req` removed,
/// and return true when any of it is lost: a non-empty value that the typed
/// entries of the message this lane sends do not carry. `sent_text` is the
/// lane's rule for the text its assembly sends for a typed entry of a
/// message, or `None` when it sends none. A null-equivalent empty value, or
/// one the sent text carries, is declared but is not a loss.
pub fn strip_plaintext_reasoning<'r>(
    req: &'r ChatRequest,
    sent_text: impl Fn(&'r Message, TypedReasoning<'r>) -> Option<&'r str>,
) -> bool {
    let tap = crate::wire_declare::tap(req);
    let keys = client_keys(req);
    let mut lost = false;
    for (index, msg) in req.messages.iter().enumerate() {
        let Some(text) = msg.reasoning.as_deref() else {
            continue;
        };
        lost |= !text.is_empty() && !sent_text_holds(msg, text, &sent_text);
        let (Some(tap), Some(client)) =
            (tap, crate::wire_declare::client_message_index(req, index))
        else {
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

/// True when the text this lane sends for the typed entries of `msg` holds
/// `text`: one entry's text, or all of them joined in order.
fn sent_text_holds<'r>(
    msg: &'r Message,
    text: &str,
    sent_text: &impl Fn(&'r Message, TypedReasoning<'r>) -> Option<&'r str>,
) -> bool {
    let details = msg
        .reasoning_details
        .iter()
        .filter_map(|d| sent_text(msg, TypedReasoning::Detail(d)));
    let parts = match &msg.content {
        MessageContent::Parts(parts) => parts.as_slice(),
        MessageContent::Text(_) | MessageContent::Null => &[],
    };
    let thinking = parts
        .iter()
        .filter_map(|p| sent_text(msg, TypedReasoning::Part(p)));
    let held: Vec<&str> = details.chain(thinking).collect();
    held.contains(&text) || (!held.is_empty() && held.concat() == text)
}

/// The text of a thinking content part, which every lane that replays the
/// part sends as is; `None` for any other part.
#[cfg_attr(
    not(any(feature = "anthropic-api", feature = "gemini")),
    allow(dead_code)
)]
pub fn thinking_text(part: &ContentPart) -> Option<&str> {
    match part {
        ContentPart::Known(KnownContentPart::Thinking { thinking, .. }) => Some(thinking),
        _ => None,
    }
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

    /// An assistant history whose one turn carries `PLAIN_THOUGHT` as plain
    /// reasoning and again in the first of `details`: under the member a
    /// row already placed it in, else as its text.
    pub fn plain_duplicated_by(model: &str, mut details: Vec<ReasoningDetail>) -> ChatRequest {
        if let Some(first) = details.first_mut()
            && !first.payload.to_string().contains(PLAIN_THOUGHT)
            && let Some(payload) = first.payload.as_object_mut()
        {
            payload.insert("text".into(), PLAIN_THOUGHT.into());
        }
        let assistant = Message {
            reasoning: Some(PLAIN_THOUGHT.into()),
            reasoning_details: details,
            ..turn(Role::Assistant, "answer")
        };
        ChatRequest {
            model: model.into(),
            messages: vec![turn(Role::User, "q0"), assistant, turn(Role::User, "q1")].into(),
            max_tokens: Some(64),
            ..Default::default()
        }
    }

    /// A reasoning detail of `kind` in `format` with `payload`.
    pub fn detail(
        kind: ReasoningDetailKind,
        format: &str,
        payload: serde_json::Value,
    ) -> ReasoningDetail {
        ReasoningDetail {
            kind,
            id: None,
            format: Some(format.into()),
            index: Some(0),
            payload,
        }
    }

    /// The signature-less text detail no lane sends: Anthropic-shaped
    /// lanes need a signature, the others another format.
    pub fn unsigned_anthropic_text() -> ReasoningDetail {
        detail(
            ReasoningDetailKind::Text,
            "anthropic-claude-v1",
            serde_json::json!({}),
        )
    }

    /// The signed text detail the Anthropic-shaped and Converse lanes send.
    #[cfg(feature = "anthropic-api")]
    pub fn signed_anthropic_text() -> ReasoningDetail {
        detail(
            ReasoningDetailKind::Text,
            "anthropic-claude-v1",
            serde_json::json!({"signature": "EhI0VniQ"}),
        )
    }

    /// `detail` with `PLAIN_THOUGHT` under its `summary` member, a member
    /// no lane sends for a detail it replays.
    pub fn summary_only(mut detail: ReasoningDetail) -> ReasoningDetail {
        if let Some(payload) = detail.payload.as_object_mut() {
            payload.insert("summary".into(), PLAIN_THOUGHT.into());
        }
        detail
    }

    /// One row: its name, the typed details beside the plain value, and
    /// whether the lane sends the duplicate.
    pub type DuplicateRow = (&'static str, Vec<ReasoningDetail>, bool);

    /// For each row, plain reasoning duplicated by the row's details: when
    /// the lane sends the duplicate its text is on the wire and nothing is
    /// counted; otherwise neither copy is on the wire and the request counts
    /// once on `lane`. The plain slot is declared removed either way.
    /// `wire` assembles the body.
    pub fn assert_duplicate_rows(
        lane: &str,
        model: &str,
        rows: Vec<DuplicateRow>,
        wire: impl Fn(&ChatRequest) -> serde_json::Value,
    ) {
        for (row, details, sent) in rows {
            let (req, tap) = tapped(&plain_duplicated_by(model, details));

            let before = drop_count(lane);
            let body = wire(&req);
            let counted = drop_count(lane) - before;

            assert_eq!(counted, u64::from(!sent), "{row}: drops counted");
            assert_eq!(
                body.to_string().contains(PLAIN_THOUGHT),
                sent,
                "{row}: the duplicate on the wire: {body}"
            );
            assert_eq!(
                reasoning_slot_strips(&tap),
                ["/messages/1/reasoning"],
                "{row}"
            );
        }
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
