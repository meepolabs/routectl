//! A refused Responses stream marks its terminal chunk refused, on the lane
//! that carries unknown events to the client and on the lane that drops
//! them, and whether the refusal reaches the parser as events or only in the
//! terminal body. The mark rides the chunk's transport carrier, beside the
//! metadata already there, and is never serialized.

use routectl_core::{ChatChunk, OpaqueSseEvent, RequestProvenance, UpstreamMeta};
use serde_json::{Value, json};

use super::ResponsesStreamState;
use crate::openai_responses::AuthKind;

fn state(provenance: RequestProvenance) -> ResponsesStreamState {
    ResponsesStreamState::new(AuthKind::ApiKey, provenance, None, &[], None)
}

fn drive(state: &mut ResponsesStreamState, events: &[Value]) -> Vec<ChatChunk> {
    events
        .iter()
        .flat_map(|event| {
            let parsed = super::parse_data_line("test", &event.to_string()).expect("event parses");
            state.parse_event("test", parsed).expect("event processing")
        })
        .collect()
}

fn completed(content: &[Value]) -> Value {
    json!({"type": "response.completed", "response": {
        "id": "resp_1", "status": "completed", "model": "m",
        "output": [{"type": "message", "id": "msg_1", "role": "assistant",
                    "status": "completed", "content": content}],
        "usage": {"input_tokens": 4, "output_tokens": 1, "total_tokens": 5}}})
}

fn events(refusal_events: bool, body_refusal: bool) -> Vec<Value> {
    let mut events = vec![
        json!({"type": "response.created", "response": {"id": "resp_1", "model": "m"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0,
               "content_index": 0, "delta": "Here is"}),
    ];
    if refusal_events {
        events.extend([
            json!({"type": "response.refusal.delta", "output_index": 0,
                   "content_index": 1, "delta": "no"}),
            json!({"type": "response.refusal.done", "output_index": 0,
                   "content_index": 1, "refusal": "no"}),
        ]);
    }
    let mut content = vec![json!({"type": "output_text", "text": "Here is", "annotations": []})];
    if body_refusal {
        content.push(json!({"type": "refusal", "refusal": "no"}));
    }
    events.push(completed(&content));
    events
}

fn refused(chunk: &ChatChunk) -> bool {
    chunk
        .upstream_meta
        .as_ref()
        .is_some_and(UpstreamMeta::refused)
}

fn finishes(chunk: &ChatChunk) -> bool {
    chunk
        .choices
        .iter()
        .any(|choice| choice.finish_reason.is_some())
}

/// The refusal mark of every chunk that carries a finish.
fn terminal_marks(chunks: &[ChatChunk]) -> Vec<bool> {
    chunks.iter().filter(|c| finishes(c)).map(refused).collect()
}

#[test]
fn a_refused_responses_stream_marks_its_terminal_chunk_on_every_lane() {
    // (name, provenance, refusal events, refusal part in the terminal body, refused)
    let rows = [
        (
            "clean, carried lane",
            RequestProvenance::ResponsesIngress,
            false,
            false,
            false,
        ),
        (
            "clean, dropping lane",
            RequestProvenance::OpenaiIngress,
            false,
            false,
            false,
        ),
        (
            "events and body, carried lane",
            RequestProvenance::ResponsesIngress,
            true,
            true,
            true,
        ),
        (
            "events and body, dropping lane",
            RequestProvenance::OpenaiIngress,
            true,
            true,
            true,
        ),
        (
            "events only, carried lane",
            RequestProvenance::ResponsesIngress,
            true,
            false,
            true,
        ),
        (
            "events only, dropping lane",
            RequestProvenance::OpenaiIngress,
            true,
            false,
            true,
        ),
        (
            "body only, carried lane",
            RequestProvenance::ResponsesIngress,
            false,
            true,
            true,
        ),
        (
            "body only, dropping lane",
            RequestProvenance::OpenaiIngress,
            false,
            true,
            true,
        ),
    ];
    for (name, provenance, refusal_events, body_refusal, refused_expected) in rows {
        // Arrange
        let mut state = state(provenance);

        // Act
        let chunks = drive(&mut state, &events(refusal_events, body_refusal));

        // Assert
        assert_eq!(terminal_marks(&chunks), vec![refused_expected], "{name}");
        assert!(
            chunks.iter().filter(|c| !finishes(c)).all(|c| !refused(c)),
            "{name}: only the terminal chunk is marked"
        );
        if refused_expected {
            let terminal = chunks.iter().find(|c| finishes(c)).expect("terminal");
            let meta = terminal.upstream_meta.clone().expect("a carrier");
            assert_eq!(
                meta.without_refusal().usage_input_source,
                Some(routectl_core::UsageInputSource::ExplicitFinal),
                "{name}: the terminal carrier keeps its usage provenance"
            );
        }
    }
}

#[test]
fn the_refusal_mark_is_never_serialized() {
    // Arrange
    let mut state = state(RequestProvenance::OpenaiIngress);

    // Act
    let chunks = drive(&mut state, &events(true, true));

    // Assert
    assert_eq!(terminal_marks(&chunks), vec![true], "premise: marked");
    let serialized = serde_json::to_string(&chunks).expect("chunks serialize");
    assert!(!serialized.contains("refused"), "{serialized}");
}

/// Text that returns to an earlier message item after a refusal in another
/// one names its own item again, so a render never joins it to the refused
/// item.
#[test]
fn text_after_a_refusal_in_another_item_names_its_own_item() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);
    let added = |index: u32, id: &str| {
        json!({"type": "response.output_item.added", "output_index": index,
               "item": {"type": "message", "id": id, "role": "assistant", "content": []}})
    };
    let delta = |kind: &str, index: u32, text: &str| {
        json!({"type": format!("response.{kind}.delta"), "output_index": index,
               "content_index": 0, "delta": text})
    };

    // Act
    let chunks = drive(
        &mut state,
        &[
            added(0, "msg_1"),
            added(1, "msg_2"),
            delta("output_text", 0, "a"),
            delta("refusal", 1, "no"),
            delta("output_text", 0, "b"),
        ],
    );

    // Assert
    let named: Vec<_> = chunks
        .iter()
        .filter_map(|chunk| chunk.upstream_meta.as_ref()?.responses_message_item_id())
        .collect();
    assert_eq!(named, ["msg_1", "msg_2", "msg_1"]);
}

/// Only a client that can receive the text gets a refusal chunk.
#[test]
fn a_refusal_delta_is_emitted_only_for_a_responses_client() {
    for (provenance, expected) in [
        (RequestProvenance::ResponsesIngress, vec!["no"]),
        (RequestProvenance::OpenaiIngress, vec![]),
        (RequestProvenance::AnthropicIngress, vec![]),
    ] {
        // Arrange
        let mut state = state(provenance);

        // Act
        let chunks = drive(&mut state, &events(true, true));

        // Assert
        let sent: Vec<_> = chunks
            .iter()
            .flat_map(|chunk| &chunk.opaque_events)
            .filter_map(|event| match event {
                OpaqueSseEvent::RefusalDelta { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(sent, expected, "{provenance:?}");
    }
}
