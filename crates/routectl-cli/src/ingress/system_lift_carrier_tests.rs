//! A system turn carrying unmodeled members, on the message or on a text
//! part, is not lifted into `req.system`: the system holds text blocks only,
//! so the turn stays at its index with what it carries.

use routectl_core::{ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, Role};
use serde_json::{Map, Value, json};

use crate::ingress::lift_system_messages;

fn members(key: &str, value: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(key.into(), value);
    map
}

fn turn(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: Map::new(),
    }
}

fn user(text: &str) -> Message {
    turn(Role::User, MessageContent::Text(text.into()))
}

fn text_part(text: &str, extras: Map<String, Value>) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text: text.into(),
        citations: None,
        cache_control: None,
        extras,
    })
}

fn system_with_message_members(text: &str) -> Message {
    Message {
        extras: members("id", json!("msg_kept")),
        ..turn(Role::System, MessageContent::Text(text.into()))
    }
}

fn system_with_part_members(text: &str) -> Message {
    turn(
        Role::System,
        MessageContent::Parts(vec![text_part(text, members("annotations", json!([])))]),
    )
}

fn request(messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        messages: messages.into(),
        ..Default::default()
    }
}

/// Each row is a leading system turn that must stay at index 0, beside a
/// liftable text-only leading system turn at index 1 that is the positive
/// control: the lift ran, and it moved only the control.
#[test]
fn a_system_turn_with_carried_members_stays_at_its_index() {
    let rows = [
        (
            "message members only",
            system_with_message_members("keep me"),
        ),
        (
            "text part members only",
            system_with_part_members("keep me"),
        ),
    ];
    for (name, kept) in rows {
        let mut req = request(vec![
            kept,
            turn(Role::System, MessageContent::Text("lift me".into())),
            user("hi"),
        ]);

        let lifted = lift_system_messages(&mut req);

        assert_eq!(lifted.indices, vec![1], "{name}");
        assert_eq!(
            serde_json::to_value(&req.system).expect("serializes"),
            json!("lift me"),
            "{name}: only the control reached the system"
        );
        assert_eq!(req.messages.len(), 2, "{name}");
        assert!(matches!(req.messages[0].role, Role::System), "{name}");
        assert!(req.messages[0].stays_in_place(), "{name}: carriers kept");
    }
}

/// The carrier-free form of the same turns lifts exactly as before when it
/// leads the conversation.
#[test]
fn a_carrier_free_system_turn_still_lifts() {
    let rows = [
        (
            "flat text",
            turn(Role::System, MessageContent::Text("a".into())),
        ),
        (
            "text part",
            turn(
                Role::System,
                MessageContent::Parts(vec![text_part("a", Map::new())]),
            ),
        ),
    ];
    for (name, system) in rows {
        let mut req = request(vec![system, user("hi")]);

        let lifted = lift_system_messages(&mut req);

        assert_eq!(lifted.indices, vec![0], "{name}");
        assert_eq!(req.messages.len(), 1, "{name}");
    }
}

fn system_text(text: &str) -> Message {
    turn(Role::System, MessageContent::Text(text.into()))
}

/// One row: its name, the messages, the lifted indices expected, and the
/// post-lift indices of the system turns expected to stay.
type RunRow = (&'static str, Vec<Message>, Vec<usize>, Vec<usize>);

/// Only the leading run is the system prompt. A text-only system turn after
/// the first non-system turn stays at its index; the run ends at any other
/// role, so a system turn after a tool or assistant turn stays too.
#[test]
fn a_system_turn_after_the_leading_run_stays_at_its_index() {
    let assistant = turn(Role::Assistant, MessageContent::Text("ok".into()));
    let rows: [RunRow; 4] = [
        (
            "later system after a user turn",
            vec![system_text("a"), user("hi"), system_text("b")],
            vec![0],
            vec![1],
        ),
        (
            "two leading, later after an assistant turn",
            vec![
                system_text("a"),
                system_text("b"),
                user("hi"),
                assistant,
                system_text("c"),
            ],
            vec![0, 1],
            vec![2],
        ),
        (
            "no leading run",
            vec![user("hi"), system_text("a"), system_text("b")],
            vec![],
            vec![1, 2],
        ),
        (
            "every turn is a system turn",
            vec![system_text("a"), system_text("b")],
            vec![0, 1],
            vec![],
        ),
    ];
    for (name, messages, want_lifted, want_kept_system) in rows {
        let mut req = request(messages);

        let lifted = lift_system_messages(&mut req);

        assert_eq!(lifted.indices, want_lifted, "{name}");
        let kept_system: Vec<usize> = req
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(m.role, Role::System))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(kept_system, want_kept_system, "{name}");
    }
}
