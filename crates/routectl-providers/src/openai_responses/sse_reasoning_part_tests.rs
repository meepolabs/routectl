//! Every streamed delta of one reasoning summary part, or one reasoning text
//! part, carries that part's detail index; two parts never share one. The
//! signature keeps the item-level index.

use routectl_core::RequestProvenance;
use serde_json::{Value, json};

use super::*;

fn state(auth_kind: AuthKind) -> ResponsesStreamState {
    ResponsesStreamState::new(auth_kind, RequestProvenance::Library, None, &[], None)
}

fn drive(state: &mut ResponsesStreamState, event: Value) -> Vec<ChatChunk> {
    state
        .parse_event("test", serde_json::from_value(event).expect("event parses"))
        .expect("event processing")
}

/// The reasoning item `rs_1` streamed as `deltas`, each `(event type,
/// part index key, part index, text)`, then closed with a signature.
fn reasoning_stream(deltas: &[(&str, &str, u32, &str)]) -> Vec<Value> {
    let mut events = vec![
        json!({"type": "response.output_item.added", "output_index": 0,
        "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
    ];
    for (event_type, key, index, text) in deltas {
        events.push(json!({"type": event_type, "output_index": 0, *key: index,
                           "item_id": "rs_1", "delta": text}));
    }
    events.push(
        json!({"type": "response.output_item.done", "output_index": 0,
        "item": {"type": "reasoning", "id": "rs_1", "summary": [],
                 "encrypted_content": "sig"}}),
    );
    events
}

/// The `(kind, index, text)` of every reasoning detail the stream emitted.
fn details(auth_kind: AuthKind, events: &[Value]) -> Vec<(String, u32, String)> {
    let mut state = state(auth_kind);
    events
        .iter()
        .flat_map(|event| drive(&mut state, event.clone()))
        .flat_map(|chunk| chunk.choices.into_iter())
        .flat_map(|choice| choice.delta.reasoning_details.into_iter())
        .map(|d| {
            let kind = match d.kind {
                ReasoningDetailKind::Summary => "summary",
                ReasoningDetailKind::Text => "text",
                ReasoningDetailKind::Encrypted => "encrypted",
                ReasoningDetailKind::Other(_) => "other",
            };
            let text = d.payload["text"].as_str().unwrap_or_default().to_owned();
            (kind.to_owned(), d.index.expect("index"), text)
        })
        .collect()
}

const SUMMARY: (&str, &str) = ("response.reasoning_summary_text.delta", "summary_index");
const TEXT: (&str, &str) = ("response.reasoning_text.delta", "content_index");

fn row(
    kind: (&'static str, &'static str),
    index: u32,
    text: &'static str,
) -> (&'static str, &'static str, u32, &'static str) {
    (kind.0, kind.1, index, text)
}

fn owned(rows: &[(&str, u32, &str)]) -> Vec<(String, u32, String)> {
    rows.iter()
        .map(|(k, i, t)| ((*k).to_owned(), *i, (*t).to_owned()))
        .collect()
}

#[test]
fn every_delta_of_one_part_shares_its_index_and_parts_never_share_one() {
    // (row, deltas, details expected; the item index 0 stays the signature's)
    let rows = [
        (
            "three summary deltas of one part",
            vec![
                row(SUMMARY, 0, "a"),
                row(SUMMARY, 0, "b"),
                row(SUMMARY, 0, "c"),
            ],
            owned(&[
                ("summary", 1, "a"),
                ("summary", 1, "b"),
                ("summary", 1, "c"),
                ("encrypted", 0, ""),
            ]),
        ),
        (
            "two summary parts",
            vec![
                row(SUMMARY, 0, "a"),
                row(SUMMARY, 0, "b"),
                row(SUMMARY, 1, "c"),
            ],
            owned(&[
                ("summary", 1, "a"),
                ("summary", 1, "b"),
                ("summary", 2, "c"),
                ("encrypted", 0, ""),
            ]),
        ),
        (
            "three reasoning text deltas of one part",
            vec![row(TEXT, 0, "a"), row(TEXT, 0, "b"), row(TEXT, 0, "c")],
            owned(&[
                ("text", 1, "a"),
                ("text", 1, "b"),
                ("text", 1, "c"),
                ("encrypted", 0, ""),
            ]),
        ),
        (
            "two reasoning text parts",
            vec![row(TEXT, 0, "a"), row(TEXT, 1, "b")],
            owned(&[("text", 1, "a"), ("text", 2, "b"), ("encrypted", 0, "")]),
        ),
        (
            "a summary part and a text part at the same vendor index",
            vec![row(SUMMARY, 0, "a"), row(TEXT, 0, "b")],
            owned(&[("summary", 1, "a"), ("text", 2, "b"), ("encrypted", 0, "")]),
        ),
    ];
    for auth_kind in [AuthKind::ApiKey, AuthKind::BedrockMantle] {
        for (name, deltas, expected) in &rows {
            // Act
            let got = details(auth_kind, &reasoning_stream(deltas));

            // Assert
            assert_eq!(&got, expected, "{auth_kind:?}: {name}");
        }
    }
}

/// Two reasoning items never share a part index.
#[test]
fn a_second_reasoning_item_takes_fresh_part_indices() {
    // Arrange
    let mut events = reasoning_stream(&[row(SUMMARY, 0, "a")]);
    let mut second = reasoning_stream(&[row(SUMMARY, 0, "b")]);
    for event in &mut second {
        event["output_index"] = json!(1);
        if let Some(item) = event.get_mut("item") {
            item["id"] = json!("rs_2");
        }
    }
    events.extend(second);

    // Act
    let got = details(AuthKind::ApiKey, &events);

    // Assert
    assert_eq!(
        got,
        owned(&[
            ("summary", 1, "a"),
            ("encrypted", 0, ""),
            ("summary", 3, "b"),
            ("encrypted", 2, ""),
        ])
    );
}

#[test]
fn a_reasoning_item_emits_one_signature_whichever_item_event_carries_it() {
    // (row, signature on item.done, signature expected); item.added always
    // carries one.
    let rows = [
        ("only on item.added", None, "sig-added"),
        ("item.done wins", Some("sig-done"), "sig-done"),
    ];
    for auth_kind in [
        AuthKind::ApiKey,
        AuthKind::ChatgptOauth,
        AuthKind::BedrockMantle,
    ] {
        for (name, on_done, expected) in rows {
            // Arrange
            let mut events = reasoning_stream(&[row(SUMMARY, 0, "a")]);
            events[0]["item"]["encrypted_content"] = json!("sig-added");
            let done = events.last_mut().expect("item.done");
            done["item"]["encrypted_content"] = json!(on_done);
            let mut state = state(auth_kind);

            // Act
            let signatures: Vec<(Option<String>, Value)> = events
                .into_iter()
                .flat_map(|event| drive(&mut state, event))
                .flat_map(|chunk| chunk.choices)
                .flat_map(|choice| choice.delta.reasoning_details)
                .filter(|d| matches!(d.kind, ReasoningDetailKind::Encrypted))
                .map(|d| (d.id, d.payload["encrypted_content"].clone()))
                .collect();

            // Assert
            assert_eq!(
                signatures,
                vec![(Some("rs_1".to_owned()), json!(expected))],
                "{auth_kind:?}: {name}"
            );
        }
    }
}
