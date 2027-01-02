//! Capture of the Chat chunk and choice members canonical does not model,
//! on the stateless parse and the think-tag path, and of complete choice
//! members.

use std::collections::BTreeMap;

use routectl_core::schema::{Choice, ChunkChoice, ChunkDelta};
use routectl_core::wire_check::IngressDialect;
use routectl_core::{ChatChunk, OpenAiChatEnvelope};
use serde_json::{Map, Value, json};

use super::*;

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

/// `raw` parsed on both stream paths with capture set to `captures`.
fn parsed(raw: &str, captures: bool) -> [(&'static str, ChatChunk); 2] {
    [
        (
            "parse_event",
            parse_event_capturing(
                "p",
                raw,
                ReasoningDialect::OpenAi,
                &mut StreamedReasoning::default(),
                captures,
            )
            .expect("parses")
            .expect("chunk"),
        ),
        (
            "process",
            ThinkTagAccumulator::new()
                .capturing(captures)
                .process("p", raw)
                .expect("parses")
                .expect("chunk"),
        ),
    ]
}

fn envelope(chunk: &ChatChunk) -> OpenAiChatEnvelope {
    chunk
        .upstream_meta
        .as_ref()
        .and_then(|meta| meta.openai_chat.clone())
        .unwrap_or_default()
}

/// A chunk as OpenRouter and Mantle stream it: vendor members at the top
/// level, a vendor finish reason on each of two choices, and usage members.
fn vendor_chunk() -> String {
    json!({"id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m",
           "system_fingerprint": "fp_x",
           "provider": "OpenAI", "service_tier": "default", "obfuscation": "a1b2",
           "choices": [
               {"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop",
                "native_finish_reason": "completed"},
               {"index": 1, "delta": {"content": "fine"}, "finish_reason": "length",
                "native_finish_reason": "max_output_tokens"}],
           "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4,
                     "cost": 0.5}})
    .to_string()
}

#[test]
fn a_capturing_stream_keeps_the_chunk_and_choice_members_stamped_as_chat() {
    for (path, chunk) in parsed(&vendor_chunk(), true) {
        // Act
        let carried = envelope(&chunk);

        // Assert
        assert_eq!(
            Value::Object(carried.members.into_iter().collect()),
            json!({"provider": "OpenAI", "service_tier": "default", "obfuscation": "a1b2"}),
            "{path}"
        );
        let want: BTreeMap<u32, Map<String, Value>> = BTreeMap::from([
            (0, object(json!({"native_finish_reason": "completed"}))),
            (
                1,
                object(json!({"native_finish_reason": "max_output_tokens"})),
            ),
        ]);
        assert_eq!(carried.choice_members, want, "{path}");
        let meta = chunk.upstream_meta.as_ref().expect("meta");
        assert_eq!(meta.wire_dialect, Some(IngressDialect::Chat), "{path}");
        assert_eq!(meta.system_fingerprint(), Some("fp_x"), "{path}");
        assert_eq!(
            chunk.usage.as_ref().expect("usage").extras["cost"],
            0.5,
            "{path}"
        );
    }
}

/// A stream for a client of another dialect captures no member: no chunk,
/// choice or usage member, and no Chat stamp.
#[test]
fn a_stream_that_does_not_capture_keeps_no_member() {
    for (path, chunk) in parsed(&vendor_chunk(), false) {
        // Act
        let carried = envelope(&chunk);

        // Assert
        assert!(carried.members.is_empty(), "{path}: {carried:?}");
        assert!(carried.choice_members.is_empty(), "{path}: {carried:?}");
        assert!(
            chunk.usage.as_ref().expect("usage").extras.is_empty(),
            "{path}"
        );
        let meta = chunk.upstream_meta.as_ref().expect("meta");
        assert_eq!(meta.wire_dialect, None, "{path}");
        assert_eq!(meta.system_fingerprint(), Some("fp_x"), "{path}");
    }
}

/// A member named like a key the chunk, the choice or the Chat render owns
/// is never captured, so it can never replace a typed or stamped value.
#[test]
fn a_typed_or_stamped_name_is_never_captured() {
    // Arrange
    let raw = json!({"id": "c", "object": "chat.completion.chunk", "created": 1,
        "model": "m", "system_fingerprint": null, "error": null,
        "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": null,
                     "matched_stop_sequence": null, "logprobs": null}]})
    .to_string();

    for (path, chunk) in parsed(&raw, true) {
        // Act
        let carried = envelope(&chunk);

        // Assert
        assert!(carried.members.is_empty(), "{path}: {carried:?}");
        assert_eq!(
            carried.choice_members,
            BTreeMap::from([(0, object(json!({"logprobs": null})))]),
            "{path}: a choice member the chunk does not type is captured"
        );
    }
}

/// Repeating the fingerprint drops it from a later chunk's meta, never the
/// members that chunk carries.
#[test]
fn the_fingerprint_dedup_keeps_the_carried_members() {
    // Arrange
    let mut dedup = StreamedFingerprint::default();
    let mut first = parse_event_capturing(
        "p",
        &vendor_chunk(),
        ReasoningDialect::OpenAi,
        &mut StreamedReasoning::default(),
        true,
    )
    .unwrap()
    .unwrap();
    let mut second = parse_event_capturing(
        "p",
        &vendor_chunk(),
        ReasoningDialect::OpenAi,
        &mut StreamedReasoning::default(),
        true,
    )
    .unwrap()
    .unwrap();

    // Act
    dedup.dedup(&mut first);
    dedup.dedup(&mut second);

    // Assert
    let meta = second
        .upstream_meta
        .as_ref()
        .expect("members keep the meta");
    assert_eq!(meta.system_fingerprint(), None);
    assert_eq!(envelope(&second).members["provider"], "OpenAI");
    assert_eq!(envelope(&first).members["provider"], "OpenAI");
}

/// The reserved chunk and choice keys are exactly what the canonical types
/// serialize, so a typed field added later is never captured as a member.
#[test]
fn the_reserved_keys_are_the_serialized_chunk_and_choice_keys() {
    // Arrange
    let choice = ChunkChoice {
        index: 0,
        delta: ChunkDelta::default(),
        finish_reason: Some("stop".into()),
        matched_stop_sequence: Some("x".into()),
    };
    let chunk = ChatChunk {
        choices: vec![choice.clone()],
        usage: Some(routectl_core::schema::UsageDelta::default()),
        ..ChatChunk::default()
    };
    let complete_choice = Choice {
        index: 0,
        message: serde_json::from_value(json!({"role": "assistant", "content": "ok"}))
            .expect("message"),
        finish_reason: Some("stop".into()),
        matched_stop_sequence: Some("x".into()),
        logprobs: Some(json!({})),
    };
    let keys = |value: Value| -> Vec<String> {
        let mut keys: Vec<String> = object(value).keys().cloned().collect();
        keys.sort();
        keys
    };
    let sorted = |list: &[&str]| -> Vec<String> {
        let mut list: Vec<String> = list.iter().map(|k| (*k).to_owned()).collect();
        list.sort();
        list
    };

    // Act + Assert
    assert_eq!(
        keys(serde_json::to_value(&chunk).unwrap()),
        sorted(&CHAT_CHUNK_KEYS)
    );
    assert_eq!(
        keys(serde_json::to_value(&choice).unwrap()),
        sorted(&CHUNK_CHOICE_KEYS)
    );
    assert_eq!(
        keys(serde_json::to_value(&complete_choice).unwrap()),
        sorted(&super::super::response::COMPLETE_CHOICE_KEYS)
    );
}

/// A complete answer's choice members are captured, keyed by choice index,
/// whatever the client speaks.
#[test]
fn a_complete_answer_carries_its_choice_members() {
    // Arrange
    let raw = json!({"id": "c", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [
            {"index": 0, "finish_reason": "stop", "native_finish_reason": "completed",
             "message": {"role": "assistant", "content": "ok"}},
            {"index": 1, "finish_reason": "stop", "logprobs": null,
             "message": {"role": "assistant", "content": "fine"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}});

    // Act
    let resp =
        super::super::response::normalize("p", raw, ReasoningDialect::OpenAi).expect("normalizes");

    // Assert
    let meta = resp.upstream_meta.expect("meta");
    assert_eq!(meta.wire_dialect, Some(IngressDialect::Chat));
    let carried = meta.openai_chat.expect("chat envelope");
    assert_eq!(
        carried.choice_members,
        BTreeMap::from([(0, object(json!({"native_finish_reason": "completed"})))])
    );
    assert!(carried.members.is_empty(), "{:?}", carried.members);
}
