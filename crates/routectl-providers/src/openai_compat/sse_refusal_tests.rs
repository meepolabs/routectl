//! A Chat stream delta carrying a refusal marks its chunk refused on the
//! chunk's transport carrier, through the stateless parser and the
//! `<think>`-tag accumulator alike, beside the members and fingerprint that
//! carrier already holds, and keeps the refusal text on its own choice. The
//! mark never reaches the serialized chunk.

use serde_json::{Value, json};

use super::*;

fn frame(delta: &Value) -> String {
    json!({
        "id": "c", "object": "chat.completion.chunk", "model": "m",
        "choices": [{"index": 0, "delta": delta, "finish_reason": null}]
    })
    .to_string()
}

/// The chunk each parser path emits for `raw`.
fn parsed(raw: &str) -> [(&'static str, ChatChunk); 2] {
    let mut reasoning_index = 0;
    let stateless = parse_event("p", raw, ReasoningDialect::OpenAi, &mut reasoning_index)
        .expect("parses")
        .expect("a chunk");
    let think = ThinkTagAccumulator::new()
        .process("p", raw)
        .expect("parses")
        .expect("a chunk");
    [("stateless", stateless), ("think tag", think)]
}

/// Non-empty refusal text stays on its delta and marks the chunk. Any other
/// `refusal` member is removed, so none can fail the stream.
#[test]
fn only_refusal_text_stays_on_the_delta_and_marks_its_chunk() {
    // (name, delta, the refusal text the parsed delta holds)
    let rows = [
        (
            "refusal text",
            json!({"refusal": "I can't help."}),
            Some("I can't help."),
        ),
        (
            "refusal beside content",
            json!({"content": "x", "refusal": "no"}),
            Some("no"),
        ),
        (
            "null refusal",
            json!({"content": "x", "refusal": null}),
            None,
        ),
        (
            "empty refusal",
            json!({"content": "x", "refusal": ""}),
            None,
        ),
        (
            "numeric refusal",
            json!({"content": "x", "refusal": 7}),
            None,
        ),
        (
            "object refusal",
            json!({"content": "x", "refusal": {"text": "can't help"}}),
            None,
        ),
        ("no refusal member", json!({"content": "x"}), None),
        ("role only", json!({"role": "assistant"}), None),
    ];
    for (name, delta, text) in rows {
        for (path, chunk) in parsed(&frame(&delta)) {
            // Assert
            assert_eq!(marked(&chunk), text.is_some(), "{name} / {path}");
            let parsed = serde_json::to_value(&chunk.choices[0].delta).expect("serializes");
            assert_eq!(
                parsed.get("refusal"),
                text.map(Value::from).as_ref(),
                "{name} / {path}"
            );
            assert_eq!(
                parsed.get("content"),
                delta.get("content"),
                "{name} / {path}"
            );
            let serialized = serde_json::to_string(&chunk).expect("serializes");
            assert!(!serialized.contains("refused"), "{name} / {path}: the mark");
        }
    }
}

/// Each choice of a chunk keeps its own refusal text and no other's.
#[test]
fn refusal_text_stays_on_its_own_choice() {
    // Arrange
    let raw = json!({
        "id": "c", "object": "chat.completion.chunk", "model": "m",
        "choices": [{"index": 0, "delta": {"content": "x"}, "finish_reason": null},
                    {"index": 1, "delta": {"refusal": "no"}, "finish_reason": null},
                    {"index": 2, "delta": {"refusal": 7}, "finish_reason": null}]
    })
    .to_string();

    for (path, chunk) in parsed(&raw) {
        // Act
        let texts: Vec<_> = chunk
            .choices
            .iter()
            .map(|choice| (choice.index, choice.delta.refusal.as_deref()))
            .collect();

        // Assert
        assert_eq!(texts, [(0, None), (1, Some("no")), (2, None)], "{path}");
        assert!(marked(&chunk), "{path}");
    }
}

/// A refusal riding an empty `reasoning_content` survives the dialect step
/// beside the empty reasoning, text and mark.
#[test]
fn a_refusal_on_an_empty_reasoning_delta_keeps_both() {
    // Arrange
    let raw = frame(&json!({"reasoning_content": "", "refusal": "no"}));

    // Act
    let mut reasoning_index = 0;
    let chunk = parse_event("p", &raw, ReasoningDialect::OpenAi, &mut reasoning_index)
        .expect("parses")
        .expect("a chunk");

    // Assert
    let delta = &chunk.choices[0].delta;
    assert_eq!(delta.reasoning.as_deref(), Some(""));
    assert!(delta.reasoning_details.is_empty());
    assert_eq!(delta.refusal.as_deref(), Some("no"));
    assert!(marked(&chunk));
}

fn marked(chunk: &ChatChunk) -> bool {
    chunk
        .upstream_meta
        .as_ref()
        .is_some_and(UpstreamMeta::refused)
}

fn indexed(index: &Value) -> String {
    json!({
        "id": "c", "object": "chat.completion.chunk", "model": "m",
        "choices": [{"index": index, "delta": {"content": "x", "refusal": "no"},
                     "finish_reason": null}]
    })
    .to_string()
}

/// The mark is per chunk, so the choice index plays no part: a refused
/// choice at a nonzero index marks its chunk on both paths, and one past
/// `u32`, which only the `<think>`-tag accumulator accepts, marks it there.
#[test]
fn a_refusal_marks_its_chunk_whatever_the_choice_index() {
    // Arrange
    let past_u32 = indexed(&json!(u64::from(u32::MAX) + 2));

    // Act
    let nonzero = parsed(&indexed(&json!(3)));
    let think = ThinkTagAccumulator::new()
        .process("p", &past_u32)
        .expect("parses")
        .expect("a chunk");
    let mut reasoning_index = 0;
    let stateless = parse_event(
        "p",
        &past_u32,
        ReasoningDialect::OpenAi,
        &mut reasoning_index,
    );

    // Assert
    for (path, chunk) in nonzero {
        assert!(marked(&chunk), "nonzero / {path}");
    }
    assert!(marked(&think), "past u32 / think tag");
    assert!(
        stateless.is_err(),
        "premise: the stateless parser fails a stream on an index past u32"
    );
}

/// The mark merges into the carrier the chunk already has: the Chat chunk
/// and choice members and the fingerprint stay as they were.
#[test]
fn the_mark_joins_the_chunk_members_and_fingerprint() {
    // Arrange
    let raw = json!({
        "id": "c", "object": "chat.completion.chunk", "model": "m",
        "system_fingerprint": "fp_1", "provider": "p",
        "choices": [{"index": 0, "delta": {"content": "x", "refusal": "no"},
                     "finish_reason": null, "logprobs": null}]
    })
    .to_string();
    let plain = raw.replace(r#","refusal":"no""#, "");

    for ((path, refused), (_, clean)) in parsed(&raw).into_iter().zip(parsed(&plain)) {
        // Act
        let meta = refused.upstream_meta.clone().expect("a carrier");

        // Assert
        assert!(meta.refused(), "{path}");
        assert_eq!(Some(meta.without_refusal()), clean.upstream_meta, "{path}");
    }
}
