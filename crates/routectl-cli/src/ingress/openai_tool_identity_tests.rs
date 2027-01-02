//! The once-per-slot identity rule over canonical chunks, ahead of
//! serialization.

use routectl_core::{ChatChunk, ChunkChoice, ChunkDelta, Error};
use serde_json::{Value, json};

use super::{MAX_IDENTITY_SLOTS, MAX_TOOL_CALL_INDEX, ToolCallIdentity};

fn chunk(choices: Vec<(u32, Vec<Value>)>) -> ChatChunk {
    ChatChunk {
        id: "c".into(),
        model: "m".into(),
        choices: choices
            .into_iter()
            .map(|(index, calls)| ChunkChoice {
                index,
                delta: ChunkDelta {
                    tool_calls: Some(calls),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            })
            .collect(),
        usage: None,
        opaque_events: Vec::new(),
        upstream_meta: None,
    }
}

fn full(index: u64, id: &str, name: &str, args: &str) -> Value {
    json!({"index": index, "id": id, "type": "function",
           "function": {"name": name, "arguments": args}})
}

/// The tool calls of the choice whose `index` is `choice`.
fn calls(chunk: &ChatChunk, choice: u32) -> Vec<Value> {
    chunk
        .choices
        .iter()
        .find(|c| c.index == choice)
        .and_then(|c| c.delta.tool_calls.clone())
        .expect("choice present")
}

/// Run `emit_once` over each chunk in order; return every chunk's calls
/// (choice 0) or the first error.
fn run(chunks: Vec<ChatChunk>) -> Result<Vec<Vec<Value>>, Error> {
    let mut identity = ToolCallIdentity::default();
    chunks
        .into_iter()
        .map(|mut c| identity.emit_once(&mut c).map(|()| calls(&c, 0)))
        .collect()
}

fn streaming_error(result: Result<Vec<Vec<Value>>, Error>) -> String {
    match result {
        Err(Error::Streaming(message)) => message.to_string(),
        other => panic!("expected a streaming error, got {other:?}"),
    }
}

#[test]
fn repeated_identity_is_kept_on_the_first_delta_and_removed_after() {
    // Arrange
    let chunks = vec![
        chunk(vec![(0, vec![full(0, "c1", "f", "")])]),
        chunk(vec![(0, vec![full(0, "c1", "f", "{\"a\":")])]),
        chunk(vec![(0, vec![full(0, "c1", "f", "1}")])]),
    ];

    // Act
    let out = run(chunks).unwrap();

    // Assert
    assert_eq!(out[0], vec![full(0, "c1", "f", "")]);
    let later = json!({"index": 0, "function": {"arguments": "{\"a\":"}});
    assert_eq!(out[1], vec![later]);
    assert_eq!(
        out[2],
        vec![json!({"index": 0, "function": {"arguments": "1}"}})]
    );
}

#[test]
fn identity_arriving_late_or_empty_first_is_sent_on_its_first_non_empty_sighting() {
    let rows: [(&str, Vec<Value>); 2] = [
        (
            "arguments before identity",
            vec![
                json!({"index": 0, "function": {"arguments": "{"}}),
                full(0, "c1", "f", "}"),
                full(0, "c1", "f", ""),
            ],
        ),
        (
            "empty identity before non-empty",
            vec![
                json!({"index": 0, "id": "", "type": "function",
                       "function": {"name": "", "arguments": "{"}}),
                full(0, "c1", "f", "}"),
                full(0, "c1", "f", ""),
            ],
        ),
    ];
    for (name, deltas) in rows {
        // Arrange
        let chunks = deltas
            .into_iter()
            .map(|d| chunk(vec![(0, vec![d])]))
            .collect();

        // Act
        let out = run(chunks).unwrap();

        // Assert
        assert_eq!(out[1][0]["id"], "c1", "{name}: {out:?}");
        assert_eq!(out[1][0]["function"]["name"], "f", "{name}: {out:?}");
        assert!(out[2][0].get("id").is_none(), "{name}: {out:?}");
        assert!(
            out[2][0]["function"].get("name").is_none(),
            "{name}: {out:?}"
        );
        assert!(out[2][0].get("type").is_none(), "{name}: {out:?}");
    }
}

#[test]
fn an_empty_repeat_after_identity_passes_through_unchanged() {
    // Arrange: an empty string is not a sighting, so it is neither stored
    // nor compared; the equal `type` is still removed.
    let chunks = vec![
        chunk(vec![(0, vec![full(0, "c1", "f", "")])]),
        chunk(vec![(0, vec![full(0, "", "", "{}")])]),
    ];

    // Act
    let out = run(chunks).unwrap();

    // Assert
    assert_eq!(
        out[1],
        vec![json!({"index": 0, "id": "", "function": {"name": "", "arguments": "{}"}})]
    );
}

#[test]
fn a_changed_identity_field_ends_the_stream() {
    let rows = [
        ("id", full(0, "c2", "f", "")),
        (
            "type",
            json!({"index": 0, "type": "custom", "function": {"arguments": ""}}),
        ),
        ("function.name", full(0, "c1", "g", "")),
    ];
    for (field, changed) in rows {
        // Arrange
        let chunks = vec![
            chunk(vec![(0, vec![full(0, "c1", "f", "")])]),
            chunk(vec![(0, vec![changed])]),
        ];

        // Act
        let message = streaming_error(run(chunks));

        // Assert
        assert!(message.contains(field), "{field}: {message}");
    }
}

#[test]
fn slots_key_on_choice_and_tool_index_not_position() {
    // Arrange: choices 0 and 1 both use tool index 0, and choice 0 carries
    // tool indices 1 and 0 in one delta, out of order.
    let mut identity = ToolCallIdentity::default();
    let mut first = chunk(vec![
        (0, vec![full(1, "b", "g", ""), full(0, "a", "f", "")]),
        (1, vec![full(0, "x", "f", "")]),
    ]);
    let mut second = chunk(vec![
        (1, vec![full(0, "x", "f", "{}")]),
        (0, vec![full(0, "a", "f", "{}"), full(1, "b", "g", "{}")]),
    ]);

    // Act
    identity.emit_once(&mut first).unwrap();
    identity.emit_once(&mut second).unwrap();

    // Assert
    assert_eq!(calls(&first, 0)[0]["id"], "b");
    assert_eq!(calls(&first, 0)[1]["id"], "a");
    assert_eq!(calls(&first, 1)[0]["id"], "x");
    for (choice, call) in [(0, 0), (0, 1), (1, 0)] {
        let later = &calls(&second, choice)[call];
        assert!(later.get("id").is_none(), "choice {choice}: {later}");
        assert_eq!(later["function"]["arguments"], "{}");
    }
}

#[test]
fn tool_index_cap_admits_the_last_index_and_refuses_the_next() {
    // Arrange
    let last = MAX_TOOL_CALL_INDEX - 1;

    // Act
    let admitted = run(vec![chunk(vec![(0, vec![full(last, "c", "f", "")])])]);
    let refused = run(vec![chunk(vec![(
        0,
        vec![full(MAX_TOOL_CALL_INDEX, "c", "f", "")],
    )])]);

    // Assert
    assert!(admitted.is_ok(), "{admitted:?}");
    streaming_error(refused);
}

#[test]
fn an_identity_bearing_entry_without_a_usable_index_ends_the_stream() {
    let rows = [
        ("missing", json!({"id": "c", "function": {"name": "f"}})),
        ("negative", json!({"index": -1, "id": "c"})),
        ("fractional", json!({"index": 0.5, "id": "c"})),
        ("string", json!({"index": "0", "id": "c"})),
        (
            "past u32",
            json!({"index": u64::from(u32::MAX) + 1, "id": "c"}),
        ),
    ];
    for (name, entry) in rows {
        // Arrange
        let chunks = vec![chunk(vec![(0, vec![entry])])];

        // Act
        let result = run(chunks);

        // Assert
        assert!(
            matches!(result, Err(Error::Streaming(_))),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn an_argument_only_entry_needs_no_index() {
    // Arrange: nothing to deduplicate, so nothing to key.
    let entry = json!({"function": {"arguments": "{}"}});

    // Act
    let out = run(vec![chunk(vec![(0, vec![entry.clone()])])]).unwrap();

    // Assert
    assert_eq!(out[0], vec![entry]);
}

#[test]
fn slot_cap_admits_the_last_slot_and_refuses_the_next_new_one() {
    // Arrange: fill every slot across choices 0 and 1 (choice 1 holds the
    // overflow past one choice's tool indices).
    let mut identity = ToolCallIdentity::default();
    let per_choice = MAX_TOOL_CALL_INDEX as usize;
    for slot in 0..MAX_IDENTITY_SLOTS {
        let choice = u32::try_from(slot / per_choice).unwrap();
        let index = (slot % per_choice) as u64;
        let mut c = chunk(vec![(choice, vec![full(index, "c", "f", "")])]);
        identity.emit_once(&mut c).expect("slot within the cap");
    }
    let mut repeat = chunk(vec![(0, vec![full(0, "c", "f", "{}")])]);
    let mut overflow = chunk(vec![(9, vec![full(0, "c", "f", "")])]);

    // Act
    let repeated = identity.emit_once(&mut repeat);
    let refused = identity.emit_once(&mut overflow);

    // Assert
    assert!(
        repeated.is_ok(),
        "an existing slot stays usable: {repeated:?}"
    );
    assert!(matches!(refused, Err(Error::Streaming(_))), "{refused:?}");
    assert_eq!(identity.slots.len(), MAX_IDENTITY_SLOTS);
}
