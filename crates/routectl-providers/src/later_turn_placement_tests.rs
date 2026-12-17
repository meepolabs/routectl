use routectl_core::cache_control::CacheControl;
use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent, Role};
use serde_json::{Map, json};

use super::WholeMoveRule;

const CONVERSE: WholeMoveRule = WholeMoveRule {
    carries_cache_marker: true,
    citation_is_partial: true,
};

const GEMINI: WholeMoveRule = WholeMoveRule {
    carries_cache_marker: false,
    citation_is_partial: false,
};

fn turn(content: MessageContent) -> Message {
    Message {
        refusal: None,
        role: Role::System,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: Map::new(),
    }
}

fn text_part_with(
    text: &str,
    citations: Option<serde_json::Value>,
    cache_control: Option<CacheControl>,
) -> KnownContentPart {
    KnownContentPart::Text {
        text: text.into(),
        citations,
        cache_control,
        extras: Map::new(),
    }
}

fn text_part(text: &str) -> KnownContentPart {
    text_part_with(text, None, None)
}

fn parts(parts: Vec<KnownContentPart>) -> Message {
    turn(MessageContent::Parts(
        parts.into_iter().map(ContentPart::Known).collect(),
    ))
}

fn marked(text: &str) -> KnownContentPart {
    text_part_with(text, None, Some(CacheControl::ephemeral_5m()))
}

/// Each input class with the verdict each lane gives it: `(name, turn,
/// withheld, Converse moves whole, Gemini moves whole)`.
fn rows() -> Vec<(&'static str, Message, bool, bool, bool)> {
    let mut with_message_member = turn(MessageContent::Text("note".into()));
    with_message_member.extras.insert("id".into(), json!("m1"));
    let mut part_member = text_part("note");
    if let KnownContentPart::Text { extras, .. } = &mut part_member {
        extras.insert("x".into(), json!(1));
    }
    let cited = text_part_with("note", Some(json!([])), None);
    let image = KnownContentPart::Image {
        source: json!({"type": "url", "url": "https://example.com/a.png"}),
        cache_control: None,
        extras: Map::new(),
    };
    vec![
        (
            "string",
            turn(MessageContent::Text("note".into())),
            false,
            true,
            true,
        ),
        ("null", turn(MessageContent::Null), false, true, true),
        (
            "plain text parts",
            parts(vec![text_part("a"), text_part("b")]),
            false,
            true,
            true,
        ),
        (
            "billing withheld",
            turn(MessageContent::Text("note".into())),
            true,
            false,
            false,
        ),
        ("message member", with_message_member, false, false, false),
        (
            "text part member",
            parts(vec![part_member]),
            false,
            false,
            false,
        ),
        (
            "non-text part",
            parts(vec![text_part("a"), image]),
            false,
            false,
            false,
        ),
        (
            "marker on text",
            parts(vec![marked("note")]),
            false,
            true,
            false,
        ),
        (
            "marker on blank text",
            parts(vec![text_part("a"), marked(" ")]),
            false,
            false,
            false,
        ),
        ("citation on text", parts(vec![cited]), false, false, true),
    ]
}

#[test]
fn each_lane_moves_a_later_turn_whole_exactly_for_its_input_classes() {
    for (name, msg, withheld, converse, gemini) in rows() {
        assert_eq!(
            CONVERSE.moves_whole(&msg, withheld),
            converse,
            "Converse / {name}"
        );
        assert_eq!(
            GEMINI.moves_whole(&msg, withheld),
            gemini,
            "Gemini / {name}"
        );
    }
}
