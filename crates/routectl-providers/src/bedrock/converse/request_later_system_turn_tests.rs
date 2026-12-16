//! A system turn after the first conversation turn on Converse, which has no
//! in-message system role: the leading run of system turns is the `system`
//! array, and each later turn's text rides in the adjacent user message, so
//! the `system` prefix the upstream caches does not change when a later turn
//! does.
//!
//! Every assertion reads the body `normalize_request` ships.
//!
//! Imported via `#[path = "request_later_system_turn_tests.rs"] mod
//! tests_later_system_turn;` from `request.rs`.

use serde_json::{Value, json};

use routectl_core::SystemContent;
use routectl_core::cache_control::CacheControl;
use routectl_core::system_content::SystemBlock;
use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
use routectl_core::{ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, Role};

use super::super::normalize_request;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

const FINGERPRINT: &str = "x-anthropic-billing-header: cc_version=9.9.9; cch=f1ng3r";

fn cfg() -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test-converse".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-sonnet-4-5".into(),
        api_shape: BedrockApiShape::Converse,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn turn(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn text(role: Role, t: &str) -> Message {
    turn(role, MessageContent::Text(t.into()))
}

fn text_part(t: &str) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text: t.into(),
        citations: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })
}

fn user(t: &str) -> Message {
    text(Role::User, t)
}

fn assistant(t: &str) -> Message {
    text(Role::Assistant, t)
}

fn system(t: &str) -> Message {
    text(Role::System, t)
}

fn assistant_calling_calc() -> Message {
    turn(
        Role::Assistant,
        MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::ToolUse {
            id: "tu_1".into(),
            name: "calc".into(),
            input: json!({"expr": "2+2"}),
            cache_control: None,
            extras: serde_json::Map::new(),
        })]),
    )
}

/// The tool result as the Anthropic ingress carries it: a user turn whose
/// content is a `tool_result` part.
fn user_tool_result() -> Message {
    turn(
        Role::User,
        MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::ToolResult {
            tool_use_id: "tu_1".into(),
            content: json!("4"),
            is_error: None,
            cache_control: None,
            extras: serde_json::Map::new(),
        })]),
    )
}

/// The tool result as a Chat or Responses client carries it.
fn tool_turn() -> Message {
    Message {
        tool_call_id: Some("tu_1".into()),
        ..text(Role::Tool, "4")
    }
}

fn tool_use() -> Value {
    json!({"toolUse": {"toolUseId": "tu_1", "name": "calc", "input": {"expr": "2+2"}}})
}

fn tool_result() -> Value {
    json!({"toolResult": {"toolUseId": "tu_1", "content": [{"text": "4"}]}})
}

fn request(system: Option<&str>, messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: "anthropic.claude-sonnet-4-5".into(),
        system: system.map(|s| SystemContent::Text(s.into())),
        messages: messages.into(),
        max_tokens: Some(16),
        ..Default::default()
    }
}

fn body(req: &ChatRequest) -> Value {
    normalize_request(&cfg(), req).expect("the converse body assembles")
}

/// Each later system turn lands in the user message next to it; only the
/// top-level system and the leading run reach `system`.
#[test]
fn a_later_system_turn_rides_in_the_adjacent_user_message() {
    struct Row {
        name: &'static str,
        system: Option<&'static str>,
        messages: Vec<Message>,
        want_system: Value,
        want_messages: Value,
    }
    let rows = vec![
        Row {
            name: "after an assistant turn: prepended to the next user message",
            system: Some("rules"),
            messages: vec![
                user("hi"),
                assistant("hello"),
                system("note"),
                user("again"),
            ],
            want_system: json!([{"text": "rules"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "hi"}]},
                {"role": "assistant", "content": [{"text": "hello"}]},
                {"role": "user", "content": [{"text": "note"}, {"text": "again"}]},
            ]),
        },
        Row {
            name: "after a tool turn: appended to the tool-result user message",
            system: Some("rules"),
            messages: vec![
                user("calc"),
                assistant_calling_calc(),
                tool_turn(),
                system("note"),
            ],
            want_system: json!([{"text": "rules"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "calc"}]},
                {"role": "assistant", "content": [tool_use()]},
                {"role": "user", "content": [tool_result(), {"text": "note"}]},
            ]),
        },
        Row {
            name: "after a user turn: appended to it",
            system: Some("rules"),
            messages: vec![user("hi"), system("note"), assistant("hello")],
            want_system: json!([{"text": "rules"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "hi"}, {"text": "note"}]},
                {"role": "assistant", "content": [{"text": "hello"}]},
            ]),
        },
        Row {
            name: "last, after an assistant turn: a synthesized user message",
            system: Some("rules"),
            messages: vec![user("hi"), assistant("hello"), system("note")],
            want_system: json!([{"text": "rules"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "hi"}]},
                {"role": "assistant", "content": [{"text": "hello"}]},
                {"role": "user", "content": [{"text": "note"}]},
            ]),
        },
        Row {
            name: "between two assistant turns: a synthesized user message",
            system: Some("rules"),
            messages: vec![user("hi"), assistant("a"), system("note"), assistant("b")],
            want_system: json!([{"text": "rules"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "hi"}]},
                {"role": "assistant", "content": [{"text": "a"}]},
                {"role": "user", "content": [{"text": "note"}]},
                {"role": "assistant", "content": [{"text": "b"}]},
            ]),
        },
        Row {
            name: "before a tool-result user message: after its tool results",
            system: Some("rules"),
            messages: vec![
                user("calc"),
                assistant_calling_calc(),
                system("note"),
                user_tool_result(),
            ],
            want_system: json!([{"text": "rules"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "calc"}]},
                {"role": "assistant", "content": [tool_use()]},
                {"role": "user", "content": [tool_result(), {"text": "note"}]},
            ]),
        },
        Row {
            name: "leading turns lifted, a later one placed, no top-level system",
            system: None,
            messages: vec![
                system("lead one"),
                system("lead two"),
                user("hi"),
                assistant("hello"),
                system("note"),
                user("again"),
            ],
            want_system: json!([{"text": "lead one\nlead two"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "hi"}]},
                {"role": "assistant", "content": [{"text": "hello"}]},
                {"role": "user", "content": [{"text": "note"}, {"text": "again"}]},
            ]),
        },
        Row {
            name: "a multi-part later turn rides as one text block per part",
            system: Some("rules"),
            messages: vec![
                user("hi"),
                turn(
                    Role::System,
                    MessageContent::Parts(vec![text_part("first"), text_part("second")]),
                ),
            ],
            want_system: json!([{"text": "rules"}]),
            want_messages: json!([
                {"role": "user", "content": [{"text": "hi"}, {"text": "first"}, {"text": "second"}]},
            ]),
        },
    ];
    for row in rows {
        let body = body(&request(row.system, row.messages));

        assert_eq!(body["system"], row.want_system, "{}: {body}", row.name);
        assert_eq!(body["messages"], row.want_messages, "{}: {body}", row.name);
    }
}

/// A later system turn after an assistant turn that calls a tool, with no
/// tool result after it, cannot ride in a user message: a user message there
/// carries no `toolResult`, which the upstream refuses. Its text is lifted
/// into `system` instead, after the canonical system.
#[test]
fn a_later_system_turn_with_no_legal_user_neighbor_is_lifted() {
    let req = request(
        Some("rules"),
        vec![user("calc"), assistant_calling_calc(), system("note")],
    );

    let body = body(&req);

    assert_eq!(body["system"], json!([{"text": "rules"}, {"text": "note"}]));
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"text": "calc"}]},
            {"role": "assistant", "content": [tool_use()]},
        ])
    );
}

/// Claude Code's own shape, from a 2026-12-12 capture: a top-level system and
/// a system turn after the first user turn and after the last tool result.
/// Neither reaches `system`.
#[test]
fn claude_codes_mid_conversation_system_turns_stay_out_of_the_system_array() {
    let req = request(
        Some("you are claude code"),
        vec![
            user("fix the bug"),
            system("<system-reminder>a</system-reminder>"),
            assistant_calling_calc(),
            user_tool_result(),
            system("<system-reminder>b</system-reminder>"),
        ],
    );

    let body = body(&req);

    assert_eq!(body["system"], json!([{"text": "you are claude code"}]));
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [
                {"text": "fix the bug"},
                {"text": "<system-reminder>a</system-reminder>"},
            ]},
            {"role": "assistant", "content": [tool_use()]},
            {"role": "user", "content": [
                tool_result(),
                {"text": "<system-reminder>b</system-reminder>"},
            ]},
        ])
    );
}

fn cached_system() -> SystemContent {
    let block = |t: &str, cache_control| SystemBlock {
        kind: "text".into(),
        text: t.into(),
        cache_control,
        citations: None,
        extras: serde_json::Map::new(),
    };
    SystemContent::Blocks(vec![
        block("identity", None),
        block("instructions", Some(CacheControl::ephemeral_5m())),
    ])
}

/// Two requests that differ only in a later system turn ship byte-identical
/// `system` arrays, cache points included, so the cached prefix survives.
#[test]
fn a_changed_or_absent_later_system_turn_leaves_the_system_bytes_unchanged() {
    let with_turn = |later: Option<&str>| {
        let mut messages = vec![user("hi"), assistant("hello")];
        if let Some(later) = later {
            messages.push(system(later));
        }
        messages.push(user("again"));
        ChatRequest {
            system: Some(cached_system()),
            ..request(None, messages)
        }
    };
    let system_bytes = |req: &ChatRequest| {
        serde_json::to_vec(&body(req)["system"]).expect("the system array serializes")
    };

    let baseline = system_bytes(&with_turn(Some("reminder one")));
    let changed = system_bytes(&with_turn(Some("reminder two")));
    let absent = system_bytes(&with_turn(None));

    assert_eq!(
        body(&with_turn(Some("reminder one")))["system"],
        json!([
            {"text": "identity"},
            {"text": "instructions"},
            {"cachePoint": {"type": "default", "ttl": "5m"}},
        ])
    );
    assert_eq!(changed, baseline, "a changed later turn moved the prefix");
    assert_eq!(absent, baseline, "an added later turn moved the prefix");
}

/// The `(bedrock-converse, client_fingerprint_stripped)` policy-action counter.
fn fingerprint_strip_count() -> u64 {
    crate::translation_drop_metrics::translation_policy_action_snapshot()
        .into_iter()
        .find(|e| e.lane == "bedrock-converse" && e.policy_class == "client_fingerprint_stripped")
        .map_or(0, |e| e.action_count)
}

/// The billing/attribution block withheld from a later system turn's moved
/// text, the turn's other text kept, counted once for the request.
#[test]
fn a_fingerprint_only_in_a_later_system_turn_is_withheld_and_counted() {
    let req = request(
        Some("rules"),
        vec![
            user("hi"),
            turn(
                Role::System,
                MessageContent::Parts(vec![text_part("note"), text_part(FINGERPRINT)]),
            ),
        ],
    );

    let before = fingerprint_strip_count();
    let body = body(&req);
    let after = fingerprint_strip_count();

    assert_eq!(after - before, 1);
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [{"text": "hi"}, {"text": "note"}]}])
    );
    assert_eq!(body["system"], json!([{"text": "rules"}]));
}

/// The fingerprint on both a leading and a later system turn is still one
/// action for the request.
#[test]
fn a_fingerprint_on_a_leading_and_a_later_system_turn_counts_once() {
    let req = request(
        None,
        vec![
            system(FINGERPRINT),
            system("rules"),
            user("hi"),
            system(FINGERPRINT),
        ],
    );

    let before = fingerprint_strip_count();
    let body = body(&req);
    let after = fingerprint_strip_count();

    assert_eq!(after - before, 1);
    assert!(!body.to_string().contains("f1ng3r"), "{body}");
    assert_eq!(body["system"], json!([{"text": "rules"}]));
}

/// A later system turn's non-text part is counted lost exactly as a leading
/// one is; its text still rides in the user message.
#[test]
fn a_non_text_part_of_a_later_system_turn_is_counted_once() {
    let count = || {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == "bedrock-converse" && e.drop_class == "system_part_unrepresentable")
            .map_or(0, |e| e.drop_count)
    };
    let req = request(
        Some("rules"),
        vec![
            user("hi"),
            turn(
                Role::System,
                MessageContent::Parts(vec![
                    text_part("look"),
                    ContentPart::Known(KnownContentPart::ImageUrl {
                        image_url: json!({"url": "https://example.com/a.png"}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                ]),
            ),
        ],
    );

    let before = count();
    let body = body(&req);
    let after = count();

    assert_eq!(after - before, 1);
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [{"text": "hi"}, {"text": "look"}]}])
    );
}

fn lift_edits(req: &ChatRequest) -> Vec<(EditKind, String)> {
    let mut req = req.clone();
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());
    normalize_request(&cfg(), &req).expect("assembles");
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == EditSite::SystemMessageLift)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

/// Each moved later turn is declared removed at the client's own message
/// index; a leading turn and a lifted later turn are not.
#[test]
fn a_moved_later_system_turn_is_declared_at_the_client_index() {
    let moved = request(
        None,
        vec![
            system("lead"),
            user("hi"),
            system("note"),
            assistant("hello"),
            system("again"),
            user("more"),
        ],
    );
    let lifted = request(
        Some("rules"),
        vec![user("calc"), assistant_calling_calc(), system("note")],
    );

    assert_eq!(
        lift_edits(&moved),
        vec![
            (EditKind::Remove, "/messages/2".to_string()),
            (EditKind::Remove, "/messages/4".to_string()),
        ]
    );
    assert_eq!(lift_edits(&lifted), Vec::new());
}

/// A Chat client's message indices differ from the canonical ones once its
/// ingress lifted the leading system turn: the declaration names the
/// client's index from the ingress record.
#[test]
fn a_moved_later_system_turn_is_declared_at_the_recorded_chat_index() {
    let mut req = request(Some("lead"), vec![user("hi"), system("note")]);
    req.routectl_internal.chat_message_indices = vec![1, 2];

    assert_eq!(
        lift_edits(&req),
        vec![(EditKind::Remove, "/messages/2".to_string())]
    );
}
