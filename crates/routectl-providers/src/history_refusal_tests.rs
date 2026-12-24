//! Tests for where the refusal text of a past turn is placed, and which
//! requests are left alone. What each upstream receives is covered through
//! the real handler in the CLI crate.

use std::borrow::Cow;

use routectl_core::{ChatRequest, ContentPart, MessageContent, RequestProvenance};
use serde_json::{Value, json};

use super::{refusal_parts_as_text, refusals_as_text, refusals_as_text_for_responses};
use crate::openai_responses::AuthKind;

fn request(provenance: RequestProvenance, turn: &Value) -> ChatRequest {
    let mut req: ChatRequest =
        serde_json::from_value(json!({"model": "m", "messages": [turn]})).expect("request");
    req.routectl_internal.provenance = provenance;
    req
}

#[test]
fn refusal_text_follows_the_turns_text_and_precedes_its_first_call() {
    let text = |text: &str| json!({"type": "text", "text": text});
    let marked = json!({"type": "text", "text": "a", "cache_control": {"type": "ephemeral"}});
    let call = |id: &str| json!({"type": "tool_use", "id": id, "name": "look", "input": {}});
    let rows = [
        ("null content", Value::Null, json!("no")),
        ("empty text", json!(""), json!("no")),
        ("text", json!("a"), json!([text("a"), text("no")])),
        (
            "a marked part keeps its marker",
            json!([marked]),
            json!([marked, text("no")]),
        ),
        (
            "call parts",
            json!([text("a"), call("1"), call("2")]),
            json!([text("a"), text("no"), call("1"), call("2")]),
        ),
    ];
    for (row, content, want) in rows {
        let turn = json!({"role": "assistant", "content": content, "refusal": "no"});
        for provenance in [RequestProvenance::OpenaiIngress, RequestProvenance::Library] {
            // Act
            let req = request(provenance, &turn);
            let got = refusals_as_text(&req);

            // Assert
            assert_eq!(
                serde_json::to_value(&got.messages[0]).expect("message"),
                json!({"role": "assistant", "content": want}),
                "{row}, {provenance:?}"
            );
        }
    }
}

#[test]
fn a_request_with_no_refusal_to_send_is_borrowed_unchanged() {
    let turn =
        |role: &str, refusal: Value| json!({"role": role, "content": "a", "refusal": refusal});
    let chat = RequestProvenance::OpenaiIngress;
    let rows = [
        ("no refusal", chat, turn("assistant", Value::Null)),
        ("empty refusal", chat, turn("assistant", json!(""))),
        ("a user turn", chat, turn("user", json!("no"))),
        (
            "a Messages client",
            RequestProvenance::AnthropicIngress,
            turn("assistant", json!("no")),
        ),
    ];
    for (row, provenance, turn) in rows {
        let req = request(provenance, &turn);

        assert!(matches!(refusals_as_text(&req), Cow::Borrowed(_)), "{row}");
    }
}

#[test]
fn a_refusal_part_becomes_text_in_its_own_place() {
    let text = |text: &str| json!({"type": "text", "text": text});
    let no = json!({"type": "refusal", "refusal": "no"});
    let never = json!({"type": "refusal", "refusal": "never"});
    let empty = json!({"type": "refusal", "refusal": "", "note": 1});
    let object = json!({"type": "refusal", "refusal": {"text": "no"}});
    let bare = json!({"type": "refusal"});
    let other = json!({"type": "future_block", "refusal": "no"});
    let rows = [
        ("alone", json!([no]), json!([text("no")])),
        (
            "between texts",
            json!([text("a"), no, text("b")]),
            json!([text("a"), text("no"), text("b")]),
        ),
        (
            "two refusals",
            json!([no, never]),
            json!([text("no"), text("never")]),
        ),
        (
            "beside parts that hold no refusal text",
            json!([empty, object, bare, other, no]),
            json!([empty, object, bare, other, text("no")]),
        ),
    ];
    for (row, content, want) in rows {
        let turn = json!({"role": "assistant", "content": content});
        let req = request(RequestProvenance::ResponsesIngress, &turn);

        // Act
        let sent = [
            refusals_as_text(&req),
            refusal_parts_as_text(&req),
            refusals_as_text_for_responses(&req, AuthKind::BedrockMantle),
        ];

        // Assert
        for got in sent {
            assert_eq!(
                serde_json::to_value(&got.messages[0].content).expect("content"),
                want,
                "{row}"
            );
        }
    }
}

/// The cache marker and the members a client wrote beside the text stay on
/// the part, where each egress accounts for them as on any other text.
#[test]
fn a_converted_refusal_part_keeps_its_cache_marker_and_other_members() {
    let marker = json!({"type": "ephemeral", "ttl": "1h"});
    let turn = json!({"role": "assistant", "content": [
        {"type": "refusal", "refusal": "no", "cache_control": marker, "note": 1}]});
    let req = request(RequestProvenance::ResponsesIngress, &turn);

    // Act
    let sent = [
        ("every form", refusals_as_text(&req)),
        ("parts only", refusal_parts_as_text(&req)),
        (
            "Responses on Mantle",
            refusals_as_text_for_responses(&req, AuthKind::BedrockMantle),
        ),
    ];

    // Assert
    for (row, got) in sent {
        assert_eq!(
            serde_json::to_value(&got.messages[0].content).expect("content"),
            json!([{"type": "text", "text": "no", "cache_control": marker}]),
            "{row}"
        );
        let MessageContent::Parts(parts) = &got.messages[0].content else {
            panic!("{row}: parts");
        };
        let [ContentPart::Known(part)] = parts.as_slice() else {
            panic!("{row}: one text part: {parts:?}");
        };
        let members: Vec<_> = part.forwardable_extras().collect();
        assert_eq!(members, [(&"note".to_owned(), &json!(1))], "{row}");
    }
}

#[test]
fn a_refusal_part_not_to_be_converted_is_borrowed_unchanged() {
    let turn =
        |role: &str| json!({"role": role, "content": [{"type": "refusal", "refusal": "no"}]});
    for (row, provenance, turn) in [
        (
            "a user turn",
            RequestProvenance::ResponsesIngress,
            turn("user"),
        ),
        (
            "a Chat client",
            RequestProvenance::OpenaiIngress,
            turn("assistant"),
        ),
        (
            "a Messages client",
            RequestProvenance::AnthropicIngress,
            turn("assistant"),
        ),
        (
            "a library caller",
            RequestProvenance::Library,
            turn("assistant"),
        ),
    ] {
        let req = request(provenance, &turn);

        for got in [refusals_as_text(&req), refusal_parts_as_text(&req)] {
            assert!(matches!(got, Cow::Borrowed(_)), "{row}");
        }
    }
    let req = request(RequestProvenance::ResponsesIngress, &turn("assistant"));
    for native in [AuthKind::ApiKey, AuthKind::ChatgptOauth] {
        let got = refusals_as_text_for_responses(&req, native);
        assert!(matches!(got, Cow::Borrowed(_)), "{native:?}");
    }
}

#[test]
fn a_refusal_member_is_left_alone_for_a_chat_provider() {
    let turn = json!({"role": "assistant", "content": "a", "refusal": "no"});
    let req = request(RequestProvenance::OpenaiIngress, &turn);

    assert!(matches!(refusal_parts_as_text(&req), Cow::Borrowed(_)));
}
