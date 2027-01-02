//! Prior-turn reasoning on the openai-compat wire: the key each assistant
//! turn's reasoning goes out under, the edit declared for each rename,
//! default and strip, and the once-per-request strip count.

use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, Leg, WireTap};
use routectl_core::{
    ChatReasoningKey, ChatRequest, Message, MessageContent, RequestObservation, RequestProvenance,
    Role,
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

const STRIPPED_KEYS: [&str; 3] = ["reasoning_content", "reasoning_details", "reasoning"];

/// A conversation of a client of `provenance` whose assistant turn holds
/// `details` beside its text.
fn detailed(provenance: RequestProvenance, details: &Value) -> ChatRequest {
    let mut req = ChatRequest {
        model: "m".into(),
        messages: vec![
            turn(Role::User, "a"),
            Message {
                reasoning_details: serde_json::from_value(details.clone()).expect("details"),
                ..turn(Role::Assistant, "b")
            },
            turn(Role::User, "c"),
        ]
        .into(),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

/// On the default dialect a typed client's turn loses reasoning only when all
/// of it is plain unsigned text; one entry of another kind keeps the turn as
/// it was. The loss is counted once and declared.
#[test]
fn the_default_dialect_keeps_back_only_plain_unsigned_reasoning() {
    let plain =
        json!({"type": "reasoning.text", "id": "r", "format": "f", "index": 0, "text": "T"});
    let with = |key: &str, value: Value| {
        let mut entry = plain.clone();
        entry[key] = value;
        entry
    };
    let signed = with("signature", json!("sig"));
    let rows = [
        ("plain", json!([plain]), true),
        ("two plain", json!([plain, plain]), true),
        (
            "null signature",
            json!([with("signature", Value::Null)]),
            true,
        ),
        (
            "empty signature",
            json!([with("signature", json!(""))]),
            true,
        ),
        ("signed", json!([signed]), false),
        ("signed beside plain", json!([plain, signed]), false),
        (
            "encrypted",
            json!([{"type": "reasoning.encrypted", "data": "x"}]),
            false,
        ),
        (
            "summary",
            json!([{"type": "reasoning.summary", "text": "T"}]),
            false,
        ),
        (
            "unknown kind",
            json!([{"type": "reasoning.new", "text": "T"}]),
            false,
        ),
        ("unknown member", json!([with("proof", json!("p"))]), false),
    ];
    for provenance in [
        RequestProvenance::AnthropicIngress,
        RequestProvenance::ResponsesIngress,
    ] {
        for (row, details, kept_back) in &rows {
            // Arrange
            let req = detailed(provenance, details);
            let before = strip_count();

            // Act
            let (body, edits) = run(&req, ReasoningDialect::OpenAi, HistoryReasoning::Auto);
            let counted = strip_count() - before;
            let (preserved, _) = run(&req, ReasoningDialect::OpenAi, HistoryReasoning::Preserve);

            // Assert
            let name = format!("{provenance:?} {row}");
            let sent = json!({"reasoning_details": preserved["messages"][1]["reasoning_details"]});
            assert_eq!(
                sent["reasoning_details"].as_array().map(Vec::len),
                details.as_array().map(Vec::len),
                "{name}"
            );
            let members = reasoning_members(&body, 1);
            assert_eq!(body["messages"][1]["content"], "b", "{name}");
            if *kept_back {
                assert!(members.is_empty(), "{name}: {members:?}");
                assert_eq!(counted, 1, "{name}");
                let declared = STRIPPED_KEYS.map(|key| {
                    let path = format!("/messages/1/{key}");
                    (EditSite::HistoryReasoningStrip, path, EditKind::Remove)
                });
                assert_eq!(reasoning_edits(&edits), declared, "{name}");
            } else {
                assert_eq!(body, preserved, "{name}");
                assert_eq!(counted, 0, "{name}");
                assert!(reasoning_edits(&edits).is_empty(), "{name}: {edits:?}");
            }
        }
    }
}

/// No other caller and no other dialect loses that reasoning under `auto`:
/// each sends what it sends under `preserve`, or strips it all as before.
#[test]
fn plain_reasoning_is_kept_back_on_the_default_dialect_for_typed_clients_alone() {
    use RequestProvenance::{AnthropicIngress, Library, OpenaiIngress, ResponsesIngress};
    let details = json!([{"type": "reasoning.text", "index": 0, "text": "T"}]);
    let rows = [
        (ReasoningDialect::OpenAi, Library),
        (ReasoningDialect::OpenAi, OpenaiIngress),
        (ReasoningDialect::Passthrough, AnthropicIngress),
        (ReasoningDialect::RawThinkTag, AnthropicIngress),
        (ReasoningDialect::OpenRouter, ResponsesIngress),
    ];
    for (dialect, provenance) in rows {
        // Act
        let req = detailed(provenance, &details);
        let (body, _) = run(&req, dialect, HistoryReasoning::Auto);

        // Assert
        let sent = reasoning_members(&body, 1);
        assert_eq!(
            sent,
            [("reasoning_details".to_owned(), details.clone())],
            "{dialect:?} {provenance:?}"
        );
    }
}

/// A plain reasoning entry as a Responses client's history holds it.
fn entry(text: &str) -> routectl_core::ReasoningDetail {
    routectl_core::ReasoningDetail {
        kind: routectl_core::ReasoningDetailKind::Text,
        id: None,
        format: Some("openai-responses-v1".into()),
        index: None,
        payload: json!({"text": text}),
    }
}

/// An assistant turn that holds nothing but `texts` as reasoning.
fn reasoned(texts: &[&str]) -> Message {
    Message {
        content: MessageContent::Null,
        reasoning_details: texts.iter().map(|text| entry(text)).collect(),
        ..turn(Role::Assistant, "")
    }
}

/// Each message sent, as its role, its content and its reasoning.
fn outline(body: &Value) -> Vec<Value> {
    let messages = body["messages"].as_array().expect("messages");
    messages
        .iter()
        .map(|m| json!([m["role"], m["content"], m["reasoning_content"]]))
        .collect()
}

/// Reasoning a Responses client sends back as a turn of its own joins the
/// assistant turn right after it, when that one has none; any other turn goes
/// out as it stands, and so does the history of every other client.
#[test]
fn preserve_joins_a_reasoning_turn_onto_the_answer_after_it() {
    let user = || turn(Role::User, "q");
    let answer = || turn(Role::Assistant, "a");
    let own = |text: &str| Message {
        reasoning_details: vec![entry(text)],
        ..answer()
    };
    let refused = Message {
        refusal: Some("no".into()),
        ..reasoned(&["r"])
    };
    let blank = Message {
        content: MessageContent::Text(String::new()),
        ..reasoned(&["r"])
    };
    let (q, a) = (json!(["user", "q", null]), json!(["assistant", "a", null]));
    let alone = |text: &str| json!(["assistant", null, text]);
    let rows = [
        (
            "an answer follows",
            vec![reasoned(&["r1", " r2"]), answer(), user()],
            vec![json!(["assistant", "a", "r1 r2"]), q.clone()],
        ),
        (
            "several reasoning turns",
            vec![reasoned(&["one "]), reasoned(&["two"]), answer(), answer()],
            vec![json!(["assistant", "a", "one two"]), a.clone()],
        ),
        (
            "a user turn follows",
            vec![reasoned(&["r"]), user(), answer()],
            vec![alone("r"), q, a.clone()],
        ),
        ("the end follows", vec![reasoned(&["r"])], vec![alone("r")]),
        (
            "the answer has its own",
            vec![reasoned(&["r"]), own("mine")],
            vec![alone("r"), json!(["assistant", "a", "mine"])],
        ),
        (
            "the turn holds a refusal",
            vec![refused, answer()],
            vec![alone("r"), a.clone()],
        ),
        (
            "the turn holds blank text",
            vec![blank, answer()],
            vec![json!(["assistant", "", "r"]), a.clone()],
        ),
    ];
    for dialect in [ReasoningDialect::DeepSeek, ReasoningDialect::Vllm] {
        for (name, messages, want) in &rows {
            for provenance in [
                RequestProvenance::ResponsesIngress,
                RequestProvenance::AnthropicIngress,
            ] {
                // Arrange
                let mut req = tool_conversation(None);
                req.messages = messages.clone().into();
                req.routectl_internal.provenance = provenance;

                // Act
                let (body, _) = run(&req, dialect, HistoryReasoning::Preserve);

                // Assert
                let name = format!("{dialect:?} {provenance:?} {name}");
                if provenance == RequestProvenance::ResponsesIngress {
                    assert_eq!(&outline(&body), want, "{name}");
                } else {
                    assert_eq!(outline(&body).len(), messages.len(), "{name}");
                }
            }
        }
    }
}

/// The joined turn is declared removed at its own index, and the reasoning
/// added where it went, so neither reads as a change in transit.
#[test]
fn a_joined_reasoning_turn_is_declared() {
    // Arrange
    let mut req = tool_conversation(None);
    req.messages = vec![
        turn(Role::User, "q"),
        reasoned(&["r"]),
        turn(Role::Assistant, "a"),
    ]
    .into();
    req.routectl_internal.provenance = RequestProvenance::ResponsesIngress;

    // Act
    let (_, edits) = run(&req, ReasoningDialect::DeepSeek, HistoryReasoning::Preserve);

    // Assert
    for want in [
        (
            EditSite::DialectFieldStrip,
            "/messages/1".to_owned(),
            EditKind::Remove,
        ),
        rename("/messages/2/reasoning_content", EditKind::Add),
    ] {
        assert!(edits.contains(&want), "{want:?} in {edits:?}");
    }
}

/// Stripped of its reasoning, a turn that held nothing else is left out; one
/// that holds anything else stays.
#[test]
fn a_strip_leaves_out_a_turn_that_held_only_reasoning() {
    let refused = Message {
        refusal: Some("no".into()),
        ..reasoned(&["r"])
    };
    let called = Message {
        tool_calls: Some(vec![tool_call()]),
        ..reasoned(&["r"])
    };
    let spoken = Message {
        content: MessageContent::Text("said".into()),
        ..reasoned(&["r"])
    };
    let rows = [
        ("reasoning alone", reasoned(&["r"]), 0),
        ("a refusal too", refused, 1),
        ("a call too", called, 1),
        ("text too", spoken, 1),
    ];
    for dialect in [ReasoningDialect::DeepSeek, ReasoningDialect::Vllm] {
        for (name, message, kept) in &rows {
            // Arrange
            let mut req = tool_conversation(None);
            req.messages = vec![message.clone(), turn(Role::User, "q")].into();
            req.routectl_internal.provenance = RequestProvenance::ResponsesIngress;

            // Act
            let (body, _) = run(&req, dialect, HistoryReasoning::Auto);

            // Assert
            assert_eq!(outline(&body).len(), kept + 1, "{dialect:?} {name}: {body}");
            assert!(
                !body.to_string().contains("reasoning"),
                "{dialect:?} {name}"
            );
        }
    }
}
