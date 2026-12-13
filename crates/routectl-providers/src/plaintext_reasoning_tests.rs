use routectl_core::{
    ChatReasoningKey, ChatRequest, Message, MessageContent, ReasoningDetail, ReasoningDetailKind,
    RequestProvenance, Role,
};

use super::strip_plaintext_reasoning;
use super::test_support::{reasoning_slot_strips, tapped};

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

/// The strip result and the reasoning-slot removals declared for `req`.
fn strip(req: &ChatRequest) -> (bool, Vec<String>) {
    let (req, tap) = tapped(req);
    let lost = strip_plaintext_reasoning(&req);
    (lost, reasoning_slot_strips(&tap))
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
        req.routectl_internal.chat_reasoning_key = Some(key);
        req.routectl_internal.chat_message_indices = vec![2, 3];

        let (lost, paths) = strip(&req);

        assert!(lost, "{row}");
        assert_eq!(paths, want, "{row}");
    }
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
    req.routectl_internal.chat_reasoning_key = Some(ChatReasoningKey::Reasoning);
    req.routectl_internal.chat_message_indices = vec![0, 1, 2];

    let (lost, paths) = strip(&req);

    assert!(lost);
    assert!(paths.is_empty(), "{paths:?}");
}

#[test]
fn an_empty_or_typed_duplicate_slot_is_declared_but_not_lost() {
    let mut duplicate = assistant(Some("signed text"));
    duplicate.reasoning_details = vec![ReasoningDetail {
        kind: ReasoningDetailKind::Text,
        id: None,
        format: Some("anthropic-claude-v1".into()),
        index: Some(0),
        payload: serde_json::json!({"text": "signed text", "signature": "sig"}),
    }];
    let rows = [
        ("empty", assistant(Some(""))),
        ("typed duplicate", duplicate),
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
