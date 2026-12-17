use routectl_core::{
    ChatReasoningKey, ChatRequest, Message, MessageContent, ReasoningDetail, ReasoningDetailKind,
    RequestProvenance, Role,
};

use super::test_support::{reasoning_slot_strips, tapped};
use super::{TypedReasoning, strip_plaintext_reasoning, thinking_text};

fn assistant(reasoning: Option<&str>) -> Message {
    Message {
        refusal: None,
        role: Role::Assistant,
        content: MessageContent::Text("answer".into()),
        reasoning: reasoning.map(str::to_string),
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn request(messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        messages: messages.into(),
        ..Default::default()
    }
}

/// A lane that sends every typed entry: a detail as its `payload.text`, a
/// thinking part as its text.
fn sends_every_entry(typed: TypedReasoning<'_>) -> Option<&str> {
    match typed {
        TypedReasoning::Detail(detail) => detail.payload.get("text").and_then(|v| v.as_str()),
        TypedReasoning::Part(part) => thinking_text(part),
    }
}

/// The strip result and the reasoning-slot removals declared for `req` on
/// a lane that sends every typed entry.
fn strip(req: &ChatRequest) -> (bool, Vec<String>) {
    let (req, tap) = tapped(req);
    let lost = strip_plaintext_reasoning(&req, |_, typed| sends_every_entry(typed));
    (lost, reasoning_slot_strips(&tap))
}

fn signed_duplicate(text: &str) -> Message {
    let mut msg = assistant(Some(text));
    msg.reasoning_details = vec![ReasoningDetail {
        kind: ReasoningDetailKind::Text,
        id: None,
        format: Some("anthropic-claude-v1".into()),
        index: Some(0),
        payload: serde_json::json!({"text": text, "signature": "sig"}),
    }];
    msg
}

#[test]
fn declares_each_recorded_chat_key_at_the_client_index() {
    let rows: [(&str, ChatReasoningKey, &[&str]); 3] = [
        (
            "reasoning",
            ChatReasoningKey::Reasoning,
            &["/messages/3/reasoning"],
        ),
        (
            "reasoning_content",
            ChatReasoningKey::ReasoningContent,
            &["/messages/3/reasoning_content"],
        ),
        (
            "both",
            ChatReasoningKey::Both,
            &["/messages/3/reasoning", "/messages/3/reasoning_content"],
        ),
    ];
    for (row, key, want) in rows {
        let mut req = request(vec![assistant(None), assistant(Some("thought"))]);
        req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
        req.routectl_internal.chat_reasoning_keys = vec![None, None, None, Some(key)];
        req.routectl_internal.chat_message_indices = vec![2, 3];

        let (lost, paths) = strip(&req);

        assert!(lost, "{row}");
        assert_eq!(paths, want, "{row}");
    }
}

/// A client that wrote both keys on earlier turns and one key on a later
/// pad turn is declared under each turn's own keys, not the last turn's.
#[test]
fn declares_each_message_under_the_keys_its_client_wrote_on_that_message() {
    use ChatReasoningKey::{Both, ReasoningContent};
    let mut req = request(vec![
        assistant(Some("one")),
        assistant(Some("two")),
        assistant(Some(" ")),
    ]);
    req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
    req.routectl_internal.chat_reasoning_keys =
        vec![None, Some(Both), Some(Both), Some(ReasoningContent)];
    req.routectl_internal.chat_message_indices = vec![1, 2, 3];

    let (lost, paths) = strip(&req);

    assert!(lost);
    assert_eq!(
        paths,
        [
            "/messages/1/reasoning",
            "/messages/1/reasoning_content",
            "/messages/2/reasoning",
            "/messages/2/reasoning_content",
            "/messages/3/reasoning_content",
        ]
    );
}

#[test]
fn a_library_request_declares_canonical_reasoning_at_the_canonical_index() {
    let req = request(vec![assistant(None), assistant(Some("thought"))]);

    let (lost, paths) = strip(&req);

    assert!(lost);
    assert_eq!(paths, ["/messages/1/reasoning"]);
}

/// A Chat body whose key the ingress did not record holds no path this
/// module can name: counted, never declared, so a finding stays visible.
#[test]
fn a_chat_request_with_no_recorded_key_counts_and_declares_nothing() {
    let mut req = request(vec![assistant(Some("thought"))]);
    req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;

    let (lost, paths) = strip(&req);

    assert!(lost);
    assert!(paths.is_empty(), "{paths:?}");
}

#[test]
fn an_index_record_that_no_longer_matches_declares_nothing_but_still_loses() {
    let mut req = request(vec![assistant(Some("thought"))]);
    req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
    req.routectl_internal.chat_reasoning_keys = vec![Some(ChatReasoningKey::Reasoning)];
    req.routectl_internal.chat_message_indices = vec![0, 1, 2];

    let (lost, paths) = strip(&req);

    assert!(lost);
    assert!(paths.is_empty(), "{paths:?}");
}

#[test]
fn an_empty_or_typed_duplicate_slot_is_declared_but_not_lost() {
    let rows = [
        ("empty", assistant(Some(""))),
        ("typed duplicate", signed_duplicate("signed text")),
    ];
    for (row, msg) in rows {
        let req = request(vec![msg]);

        let (lost, paths) = strip(&req);

        assert!(!lost, "{row}");
        assert_eq!(paths, ["/messages/0/reasoning"], "{row}");
    }
}

/// Positive control for the row above: typed text that differs from the
/// plain value does not hold it.
#[test]
fn typed_reasoning_with_other_text_does_not_hold_the_plain_value() {
    let mut msg = assistant(Some("plain"));
    msg.reasoning_details = vec![ReasoningDetail {
        kind: ReasoningDetailKind::Text,
        id: None,
        format: None,
        index: Some(0),
        payload: serde_json::json!({"text": "other"}),
    }];

    let (lost, _) = strip(&request(vec![msg]));

    assert!(lost);
}

#[test]
fn a_request_with_no_plain_reasoning_loses_and_declares_nothing() {
    let (lost, paths) = strip(&request(vec![assistant(None)]));

    assert!(!lost);
    assert!(paths.is_empty());
}

/// A lane's rule for the text it sends for a typed entry.
type LaneRule = fn(TypedReasoning<'_>) -> Option<&str>;

/// A typed duplicate holds the plain value only when the lane sends it,
/// and only as the text the lane sends for it: one the lane's rule refuses,
/// or whose sent text is another member than the one holding the value,
/// leaves the value lost, still declared.
#[test]
fn a_typed_duplicate_the_lane_does_not_send_does_not_hold_the_plain_value() {
    let summary_only = {
        let mut msg = signed_duplicate("thought");
        msg.reasoning_details[0].payload =
            serde_json::json!({"summary": "thought", "signature": "sig"});
        msg
    };
    let rows: [(&str, Message, LaneRule, bool); 4] = [
        (
            "lane sends it",
            signed_duplicate("thought"),
            sends_every_entry,
            false,
        ),
        (
            "lane drops every entry",
            signed_duplicate("thought"),
            |_| None,
            true,
        ),
        (
            "lane sends only parts",
            signed_duplicate("thought"),
            |typed| match typed {
                TypedReasoning::Part(part) => thinking_text(part),
                TypedReasoning::Detail(_) => None,
            },
            true,
        ),
        (
            "lane sends its text, the value is its summary",
            summary_only,
            sends_every_entry,
            true,
        ),
    ];
    for (row, msg, sent_text, want_lost) in rows {
        let (req, tap) = tapped(&request(vec![msg]));

        let lost = strip_plaintext_reasoning(&req, |_, typed| sent_text(typed));

        assert_eq!(lost, want_lost, "{row}");
        assert_eq!(
            reasoning_slot_strips(&tap),
            ["/messages/0/reasoning"],
            "{row}"
        );
    }
}
