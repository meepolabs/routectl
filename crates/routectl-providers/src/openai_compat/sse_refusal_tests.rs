//! A Chat stream delta carrying a refusal marks its chunk refused on the
//! chunk's transport carrier, through the stateless parser and the
//! `<think>`-tag accumulator alike, beside the members and fingerprint that
//! carrier already holds, without the mark or the refusal text reaching the
//! serialized chunk.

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

#[test]
fn a_delta_refusal_with_text_marks_its_choice_on_both_paths() {
    // (name, delta, refused)
    let rows = [
        ("refusal text", json!({"refusal": "I can't help."}), true),
        (
            "refusal beside content",
            json!({"content": "x", "refusal": "no"}),
            true,
        ),
        (
            "null refusal",
            json!({"content": "x", "refusal": null}),
            false,
        ),
        (
            "empty refusal",
            json!({"content": "x", "refusal": ""}),
            false,
        ),
        (
            "numeric refusal",
            json!({"content": "x", "refusal": 7}),
            false,
        ),
        (
            "object refusal",
            json!({"content": "x", "refusal": {"text": "can't help"}}),
            false,
        ),
        ("no refusal member", json!({"content": "x"}), false),
        ("role only", json!({"role": "assistant"}), false),
    ];
    for (name, delta, refused) in rows {
        for (path, chunk) in parsed(&frame(&delta)) {
            // Assert
            assert_eq!(marked(&chunk), refused, "{name} / {path}");
            let serialized = serde_json::to_string(&chunk).expect("serializes");
            assert!(
                !serialized.contains("refus") && !serialized.contains("can't help"),
                "{name} / {path}: {serialized}"
            );
        }
    }
}

/// A refusal riding an empty `reasoning_content` survives the dialect step
/// to a canonical chunk that is both an empty reasoning delta and refused.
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
