//! Tests for the Claude thinking <-> Responses reasoning item mapping.

use serde_json::{Value, json};

use routectl_core::{
    OPENAI_RESPONSES_V1, ReasoningDetail, ReasoningDetailKind, reasoning_envelope,
};

use super::{item, renders, restore};

const SIGNATURE: &str = "EqQBCkYIBxgCKkDsignature";

fn claude(kind: ReasoningDetailKind, payload: Value) -> ReasoningDetail {
    ReasoningDetail {
        kind,
        id: Some("th_1".into()),
        format: Some("anthropic-claude-v1".into()),
        index: Some(0),
        payload,
    }
}

fn thinking(text: &str, signature: &str) -> ReasoningDetail {
    claude(
        ReasoningDetailKind::Text,
        json!({"text": text, "signature": signature}),
    )
}

#[test]
fn signed_thinking_renders_its_text_as_summary_and_its_signature_enveloped() {
    // Act
    let rendered = item(&thinking("weigh both options", SIGNATURE));

    // Assert
    let envelope = reasoning_envelope::wrap("anthropic-claude-v1", None, SIGNATURE);
    assert_eq!(
        rendered,
        Some(json!({
            "type": "reasoning",
            "id": "th_1",
            "summary": [{"type": "summary_text", "text": "weigh both options"}],
            "encrypted_content": envelope,
        }))
    );
}

#[test]
fn signed_thinking_with_no_text_renders_an_empty_summary() {
    // Act
    let rendered = item(&thinking("", SIGNATURE)).expect("signed thinking renders");

    // Assert
    assert_eq!(rendered["summary"], json!([]));
}

#[test]
fn details_that_cannot_round_trip_render_no_item() {
    let rows = [
        ("unsigned thinking", thinking("t", "")),
        (
            "redacted thinking",
            claude(ReasoningDetailKind::Encrypted, json!({"data": "opaque"})),
        ),
        (
            "Responses-family text",
            ReasoningDetail {
                format: Some(OPENAI_RESPONSES_V1.into()),
                ..thinking("t", SIGNATURE)
            },
        ),
    ];
    for (row, detail) in rows {
        assert_eq!(item(&detail), None, "{row}");
    }
}

#[test]
fn a_reply_renders_its_claude_items_only_without_redacted_thinking() {
    // Arrange
    let signed = thinking("t", SIGNATURE);
    let redacted = claude(ReasoningDetailKind::Encrypted, json!({"data": "opaque"}));

    // Act + Assert
    assert!(renders(std::slice::from_ref(&signed)));
    assert!(!renders(&[signed, redacted]));
}

#[test]
fn a_rendered_item_restores_to_the_thinking_detail_it_came_from() {
    // Arrange
    let rendered = item(&thinking("weigh both options", SIGNATURE)).expect("renders");

    // Act
    let restored = restore(&rendered, Some("th_1".into())).expect("restores");

    // Assert
    assert!(matches!(restored.kind, ReasoningDetailKind::Text));
    assert_eq!(restored.id.as_deref(), Some("th_1"));
    assert_eq!(restored.format.as_deref(), Some("anthropic-claude-v1"));
    assert_eq!(
        restored.payload,
        json!({"text": "weigh both options", "signature": SIGNATURE})
    );
}

#[test]
fn an_item_not_enveloped_for_the_anthropic_scheme_is_not_restored() {
    let rows = [
        ("native signature", json!("gAAAAABnative")),
        (
            "Responses-family envelope",
            json!(reasoning_envelope::wrap(OPENAI_RESPONSES_V1, None, "rsn_x")),
        ),
        ("no encrypted_content", Value::Null),
    ];
    for (row, encrypted) in rows {
        // Arrange
        let mut echoed = json!({"type": "reasoning", "summary": []});
        if !encrypted.is_null() {
            echoed["encrypted_content"] = encrypted;
        }

        // Act + Assert
        assert!(restore(&echoed, None).is_none(), "{row}");
    }
}
