//! Prior-turn reasoning on the openai-compat wire: the key each assistant
//! turn's reasoning goes out under, the edit declared for each rename,
//! default and strip, and the once-per-request strip count.

use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, Leg, WireTap};
use routectl_core::{
    ChatReasoningKey, ChatRequest, Message, MessageContent, RequestObservation, Role,
};
use serde_json::{Value, json};

use super::HistoryReasoning;
use super::dialect::ReasoningDialect;
use super::request::normalize;

const LANE: &str = super::LANE;

fn turn(role: Role, body: &str) -> Message {
    Message {
        refusal: None,
        role,
        content: MessageContent::Text(body.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn tool_call() -> Value {
    json!({"id": "call_1", "type": "function",
           "function": {"name": "lookup", "arguments": "{\"q\":\"x\"}"}})
}

/// A multi-turn tool conversation: an assistant turn carrying reasoning
/// and a tool call, its tool result, and the next user turn. `key` is the
/// spelling a Chat client wrote the assistant turn under; `None` makes a
/// library request, which records none.
fn tool_conversation(key: Option<ChatReasoningKey>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "m".into(),
        messages: vec![
            turn(Role::User, "look it up"),
            Message {
                reasoning: Some("I should call lookup".into()),
                tool_calls: Some(vec![tool_call()]),
                ..turn(Role::Assistant, "")
            },
            Message {
                tool_call_id: Some("call_1".into()),
                ..turn(Role::Tool, "found it")
            },
            turn(Role::User, "thanks"),
        ]
        .into(),
        ..Default::default()
    };
    if key.is_some() {
        req.routectl_internal.chat_reasoning_keys = vec![None, key, None, None];
    }
    req
}

/// The body and the request edits one normalize declared.
fn run(
    req: &ChatRequest,
    dialect: ReasoningDialect,
    history: HistoryReasoning,
) -> (Value, Vec<(EditSite, String, EditKind)>) {
    let mut req = req.clone();
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let body = normalize("test", &req, dialect, history, None).expect("normalize");
    let edits = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .map(|e: &DeclaredEdit| (e.site(), e.path().to_string(), e.kind()))
        .collect();
    (body, edits)
}

/// The reasoning-shaped members of message `index`, sorted by key.
fn reasoning_members(body: &Value, index: usize) -> Vec<(String, Value)> {
    let mut members: Vec<(String, Value)> = body["messages"][index]
        .as_object()
        .expect("message object")
        .iter()
        .filter(|(k, _)| k.starts_with("reasoning"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    members.sort_by(|a, b| a.0.cmp(&b.0));
    members
}

fn reasoning_edits(edits: &[(EditSite, String, EditKind)]) -> Vec<(EditSite, String, EditKind)> {
    edits
        .iter()
        .filter(|(_, path, _)| path.contains("/reasoning"))
        .cloned()
        .collect()
}

fn rename(path: &str, kind: EditKind) -> (EditSite, String, EditKind) {
    (EditSite::HistoryReasoningRename, path.to_string(), kind)
}

fn strip_count() -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == LANE && e.drop_class == "history_reasoning_stripped")
        .map_or(0, |e| e.drop_count)
}

/// One row: its name, the recorded key, and the reasoning edits expected.
type RenameRow = (&'static str, Option<ChatReasoningKey>, Vec<Edit>);

type Edit = (EditSite, String, EditKind);

const THOUGHT: &str = "I should call lookup";

#[test]
fn generic_dialects_send_the_reasoning_under_one_key_the_client_wrote() {
    use ChatReasoningKey::{Both, Reasoning, ReasoningContent};

    let generic = [
        ReasoningDialect::OpenAi,
        ReasoningDialect::Passthrough,
        ReasoningDialect::RawThinkTag,
    ];
    let rows: [(&str, Option<ChatReasoningKey>, &[&str]); 4] = [
        ("reasoning", Some(Reasoning), &["reasoning"]),
        (
            "reasoning_content",
            Some(ReasoningContent),
            &["reasoning_content"],
        ),
        ("both", Some(Both), &["reasoning_content"]),
        ("library request", None, &["reasoning"]),
    ];
    for dialect in generic {
        for history in [HistoryReasoning::Auto, HistoryReasoning::Preserve] {
            for (row, key, keys) in rows {
                // Arrange
                let req = tool_conversation(key);

                // Act
                let (body, edits) = run(&req, dialect, history);

                // Assert
                let want: Vec<(String, Value)> = keys
                    .iter()
                    .map(|k| ((*k).to_string(), json!(THOUGHT)))
                    .collect();
                let name = format!("{dialect:?} {history:?} {row}");
                assert_eq!(reasoning_members(&body, 1), want, "{name}");
                assert_eq!(
                    body["messages"][1]["tool_calls"][0]["id"], "call_1",
                    "{name}"
                );
                let want_edits = if key == Some(Both) {
                    vec![rename("/messages/1/reasoning", EditKind::Remove)]
                } else {
                    vec![]
                };
                assert_eq!(reasoning_edits(&edits), want_edits, "{name}");
            }
        }
    }
}

#[test]
fn openrouter_auto_replays_reasoning_as_a_typed_details_entry_and_declares_the_rename() {
    use ChatReasoningKey::{Both, Reasoning, ReasoningContent};
    use EditKind::{Add, Remove};

    let rows: [RenameRow; 4] = [
        (
            "reasoning",
            Some(Reasoning),
            vec![
                rename("/messages/1/reasoning", Remove),
                rename("/messages/1/reasoning_details", Add),
            ],
        ),
        (
            "reasoning_content",
            Some(ReasoningContent),
            vec![
                rename("/messages/1/reasoning_content", Remove),
                rename("/messages/1/reasoning_details", Add),
            ],
        ),
        (
            "both",
            Some(Both),
            vec![
                rename("/messages/1/reasoning", Remove),
                rename("/messages/1/reasoning_content", Remove),
                rename("/messages/1/reasoning_details", Add),
            ],
        ),
        (
            "library request",
            None,
            vec![
                rename("/messages/1/reasoning", Remove),
                rename("/messages/1/reasoning_details", Add),
            ],
        ),
    ];
    for (row, key, want_edits) in rows {
        // Arrange
        let req = tool_conversation(key);

        // Act
        let (body, edits) = run(&req, ReasoningDialect::OpenRouter, HistoryReasoning::Auto);

        // Assert
        let members = reasoning_members(&body, 1);
        assert_eq!(members.len(), 1, "{row}: {members:?}");
        assert_eq!(members[0].0, "reasoning_details", "{row}");
        assert_eq!(members[0].1[0]["type"], "reasoning.text", "{row}");
        assert_eq!(members[0].1[0]["text"], THOUGHT, "{row}");
        assert_eq!(reasoning_edits(&edits), want_edits, "{row}");
    }
}

#[test]
fn openrouter_keeps_an_existing_details_array_and_declares_the_text_slot_it_replaces() {
    // Arrange: a turn routectl served earlier, echoed with both surfaces.
    let mut req = tool_conversation(Some(ChatReasoningKey::Reasoning));
    let mut messages = req.messages.to_vec();
    messages[1].reasoning_details = vec![routectl_core::ReasoningDetail {
        kind: routectl_core::ReasoningDetailKind::Text,
        id: None,
        format: None,
        index: Some(0),
        payload: json!({"text": THOUGHT}),
    }];
    req.messages = messages.into();
    let before = strip_count();

    // Act
    let (body, edits) = run(&req, ReasoningDialect::OpenRouter, HistoryReasoning::Auto);

    // Assert
    let members = reasoning_members(&body, 1);
    assert_eq!(members.len(), 1, "{members:?}");
    assert_eq!(members[0].1[0]["text"], THOUGHT);
    assert_eq!(
        reasoning_edits(&edits),
        vec![rename("/messages/1/reasoning", EditKind::Remove)]
    );
    assert_eq!(strip_count() - before, 0);
}

#[test]
fn openrouter_counts_reasoning_text_its_details_array_does_not_hold() {
    // Arrange
    let mut req = tool_conversation(Some(ChatReasoningKey::Reasoning));
    let mut messages = req.messages.to_vec();
    messages[1].reasoning_details = vec![routectl_core::ReasoningDetail {
        kind: routectl_core::ReasoningDetailKind::Other("reasoning.encrypted".into()),
        id: None,
        format: None,
        index: Some(0),
        payload: json!({"data": "opaque"}),
    }];
    req.messages = messages.into();
    let before = strip_count();

    // Act
    let (body, edits) = run(&req, ReasoningDialect::OpenRouter, HistoryReasoning::Auto);

    // Assert
    assert!(body["messages"][1].get("reasoning").is_none());
    assert!(reasoning_edits(&edits).contains(&(
        EditSite::HistoryReasoningStrip,
        "/messages/1/reasoning".to_string(),
        EditKind::Remove
    )));
    assert_eq!(strip_count() - before, 1);
}

#[test]
fn deepseek_and_vllm_preserve_send_reasoning_content_and_declare_each_rename() {
    use ChatReasoningKey::{Both, Reasoning, ReasoningContent};
    use EditKind::{Add, Remove};

    let rows: [RenameRow; 4] = [
        (
            "reasoning",
            Some(Reasoning),
            vec![
                rename("/messages/1/reasoning", Remove),
                rename("/messages/1/reasoning_content", Add),
            ],
        ),
        ("reasoning_content", Some(ReasoningContent), vec![]),
        (
            "both",
            Some(Both),
            vec![rename("/messages/1/reasoning", Remove)],
        ),
        (
            "library request",
            None,
            vec![
                rename("/messages/1/reasoning", Remove),
                rename("/messages/1/reasoning_content", Add),
            ],
        ),
    ];
    for dialect in [ReasoningDialect::DeepSeek, ReasoningDialect::Vllm] {
        for (row, key, want_edits) in &rows {
            // Arrange
            let req = tool_conversation(*key);

            // Act
            let (body, edits) = run(&req, dialect, HistoryReasoning::Preserve);

            // Assert
            let name = format!("{dialect:?} {row}");
            assert_eq!(
                reasoning_members(&body, 1),
                vec![("reasoning_content".to_string(), json!(THOUGHT))],
                "{name}"
            );
            assert_eq!(&reasoning_edits(&edits), want_edits, "{name}");
        }
    }
}

#[test]
fn deepseek_declares_the_empty_reasoning_content_of_a_reasoningless_tool_call_turn() {
    // Arrange
    let mut req = tool_conversation(None);
    let mut messages = req.messages.to_vec();
    messages[1].reasoning = None;
    req.messages = messages.into();

    // Act
    let (body, edits) = run(&req, ReasoningDialect::DeepSeek, HistoryReasoning::Preserve);

    // Assert
    assert_eq!(body["messages"][1]["reasoning_content"], "");
    assert_eq!(
        reasoning_edits(&edits),
        vec![(
            EditSite::RequiredFieldDefault,
            "/messages/1/reasoning_content".to_string(),
            EditKind::Add
        )]
    );
}

#[test]
fn every_strip_declares_each_reasoning_slot_removed() {
    let rows = [
        (ReasoningDialect::DeepSeek, HistoryReasoning::Auto),
        (ReasoningDialect::Vllm, HistoryReasoning::Auto),
        (ReasoningDialect::OpenAi, HistoryReasoning::Strip),
        (ReasoningDialect::OpenRouter, HistoryReasoning::Strip),
    ];
    for (dialect, history) in rows {
        // Arrange
        let req = tool_conversation(Some(ChatReasoningKey::ReasoningContent));

        // Act
        let (body, edits) = run(&req, dialect, history);

        // Assert
        let name = format!("{dialect:?} {history:?}");
        assert!(reasoning_members(&body, 1).is_empty(), "{name}");
        let want: Vec<_> = ["reasoning_content", "reasoning_details", "reasoning"]
            .into_iter()
            .map(|key| {
                (
                    EditSite::HistoryReasoningStrip,
                    format!("/messages/1/{key}"),
                    EditKind::Remove,
                )
            })
            .collect();
        assert_eq!(reasoning_edits(&edits), want, "{name}");
    }
}

#[test]
fn a_history_reasoning_strip_counts_once_per_request() {
    let rows = [
        (ReasoningDialect::DeepSeek, HistoryReasoning::Auto),
        (ReasoningDialect::OpenAi, HistoryReasoning::Strip),
    ];
    for (dialect, history) in rows {
        // Arrange: two reasoning turns, normalized twice under one slot.
        let mut req = tool_conversation(Some(ChatReasoningKey::Reasoning));
        let mut messages = req.messages.to_vec();
        messages.push(Message {
            reasoning: Some("second thought".into()),
            ..turn(Role::Assistant, "done")
        });
        req.messages = messages.into();
        req.routectl_internal.observation = Some(RequestObservation::new());
        let before = strip_count();

        // Act
        run(&req, dialect, history);
        let first = strip_count() - before;
        run(&req, dialect, history);
        let second = strip_count() - before - first;

        // Assert
        let name = format!("{dialect:?} {history:?}");
        assert_eq!(first, 1, "{name}");
        assert_eq!(second, 0, "{name}: a second attempt of the same request");
    }
}

#[test]
fn a_replay_that_keeps_every_reasoning_value_counts_no_strip() {
    let rows = [
        (ReasoningDialect::OpenAi, HistoryReasoning::Auto),
        (ReasoningDialect::OpenRouter, HistoryReasoning::Auto),
        (ReasoningDialect::DeepSeek, HistoryReasoning::Preserve),
    ];
    for (dialect, history) in rows {
        // Arrange
        let req = tool_conversation(Some(ChatReasoningKey::Both));

        // Act + Assert
        let name = format!("{dialect:?} {history:?}");
        crate::translation_drop_metrics::assert_lane_ran_uncounted(
            LANE,
            "history_reasoning_stripped",
            || {
                let (body, _) = run(&req, dialect, history);
                assert!(!reasoning_members(&body, 1).is_empty(), "{name}");
            },
        );
    }
}

#[test]
fn a_message_index_record_that_does_not_match_the_body_declares_no_reasoning_edit() {
    // Arrange: the record names three messages, the request holds four.
    let mut req = tool_conversation(Some(ChatReasoningKey::Reasoning));
    req.routectl_internal.chat_message_indices = vec![0, 1, 2];

    // Act
    let (_, edits) = run(&req, ReasoningDialect::OpenRouter, HistoryReasoning::Auto);

    // Assert
    assert!(reasoning_edits(&edits).is_empty(), "{edits:?}");
}

#[test]
fn reasoning_edits_name_the_client_index_behind_a_lowered_system() {
    // Arrange: the client sent system, user, system, assistant(reasoning),
    // tool, user; the ingress lifted both system turns.
    let mut req = tool_conversation(Some(ChatReasoningKey::Reasoning));
    req.system = Some(routectl_core::SystemContent::Text(
        "be brief\nstay brief".into(),
    ));
    req.routectl_internal.chat_message_indices = vec![1, 3, 4, 5];
    req.routectl_internal.chat_reasoning_keys = vec![
        None,
        None,
        None,
        Some(ChatReasoningKey::Reasoning),
        None,
        None,
    ];

    // Act
    let (body, edits) = run(&req, ReasoningDialect::OpenRouter, HistoryReasoning::Auto);

    // Assert: wire message 2 is the client's message 3.
    assert_eq!(body["messages"][0]["role"], "system");
    assert!(body["messages"][2].get("reasoning_details").is_some());
    assert_eq!(
        reasoning_edits(&edits),
        vec![
            rename("/messages/3/reasoning", EditKind::Remove),
            rename("/messages/3/reasoning_details", EditKind::Add),
        ]
    );
}
