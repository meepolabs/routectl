//! Tests for where the refusal text of a past turn is placed, and which
//! requests are left alone. What each upstream receives is covered through
//! the real handler in the CLI crate.

use std::borrow::Cow;

use routectl_core::{ChatRequest, RequestProvenance};
use serde_json::{Value, json};

use super::refusals_as_text;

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
