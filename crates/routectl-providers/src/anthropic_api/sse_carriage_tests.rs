//! Event-by-event carriage of unmodeled members and unknown events.

use serde_json::{Value, json};

use super::*;
use crate::anthropic_api::sse_carriage::oversize_event_total;

const PROVIDER: &str = "test-anthropic";

fn carrying() -> SseState {
    SseState::default().with_unmodeled_carriage()
}

fn feed(state: &mut SseState, event: &Value) -> Option<ChatChunk> {
    state
        .parse_event(PROVIDER, &event.to_string())
        .expect("event parses")
}

fn message_start() -> Value {
    json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
        "content": [], "stop_reason": null, "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 0},
        "container": {"id": "cntr_1"}, "context_management": {"applied_edits": []}}})
}

/// A whole stream carrying every kind of unmodeled member and event, one
/// event per line in upstream order.
fn carrying_stream() -> Vec<Value> {
    vec![
        message_start(),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "tool_use", "id": "toolu_1", "name": "lookup",
                                 "input": {}, "caller": {"type": "direct"}}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "input_json_delta", "partial_json": "{}"}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "future_delta", "x": "é"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "future_event", "payload": {"n": 1}}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "tool_use", "stop_sequence": null,
                         "stop_details": {"type": "x"}, "container": {"id": "cntr_1"}},
               "context_management": {"applied_edits": []}, "server_note": {"n": 2},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
}

/// Each chunk's carried events, with the chunk's position in the stream.
fn carried_by_chunk(state: &mut SseState, events: &[Value]) -> Vec<(usize, Vec<OpaqueSseEvent>)> {
    events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| feed(state, e).map(|chunk| (i, chunk.opaque_events)))
        .collect()
}

#[test]
fn each_unmodeled_member_and_event_rides_the_chunk_of_its_own_event() {
    // Arrange
    let mut state = carrying();

    // Act
    let chunks = carried_by_chunk(&mut state, &carrying_stream());

    // Assert
    let at = |event: usize| -> &Vec<OpaqueSseEvent> {
        &chunks
            .iter()
            .find(|(i, _)| *i == event)
            .unwrap_or_else(|| panic!("event {event} produced no chunk: {chunks:?}"))
            .1
    };
    match at(0).as_slice() {
        [
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                upstream_index: None,
                members,
            },
        ] => {
            assert_eq!(event_type, "message_start");
            assert_eq!(
                members.keys().collect::<Vec<_>>(),
                ["container", "context_management"]
            );
        }
        other => panic!("message_start carriage: {other:?}"),
    }
    match at(1).as_slice() {
        [
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                upstream_index: Some(0),
                members,
            },
        ] => {
            assert_eq!(event_type, "content_block_start");
            assert_eq!(members.keys().collect::<Vec<_>>(), ["caller", "type"]);
            assert_eq!(members["type"], "tool_use");
        }
        other => panic!("tool_use start carriage: {other:?}"),
    }
    assert!(at(2).is_empty(), "a typed delta carries nothing");
    match at(3).as_slice() {
        [
            OpaqueSseEvent::UnknownBlockDelta {
                upstream_index: 0,
                delta,
            },
        ] => {
            assert_eq!(delta["x"], "é");
        }
        other => panic!("unknown delta carriage: {other:?}"),
    }
    match at(5).as_slice() {
        [OpaqueSseEvent::UnknownEvent { event_type, event }] => {
            assert_eq!(event_type, "future_event");
            assert_eq!(event["payload"]["n"], 1);
        }
        other => panic!("unknown event carriage: {other:?}"),
    }
    match at(6).as_slice() {
        [
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                members,
                ..
            },
        ] => {
            assert_eq!(event_type, "message_delta");
            assert_eq!(
                Value::Object(members.clone()),
                json!({"context_management": {"applied_edits": []}, "server_note": {"n": 2},
                       "delta": {"container": {"id": "cntr_1"}, "stop_details": {"type": "x"}}})
            );
        }
        other => panic!("message_delta carriage: {other:?}"),
    }
}

#[test]
fn a_client_of_another_dialect_gets_no_carriage_and_no_extra_chunks() {
    // Arrange
    let mut carrying_state = carrying();
    let mut plain_state = SseState::default();

    // Act
    let carried = carried_by_chunk(&mut carrying_state, &carrying_stream());
    let plain = carried_by_chunk(&mut plain_state, &carrying_stream());

    // Assert
    assert!(
        plain.iter().all(|(_, opaque)| opaque.is_empty()),
        "nothing carried for a foreign client: {plain:?}"
    );
    let positions = |chunks: &[(usize, Vec<OpaqueSseEvent>)]| -> Vec<usize> {
        chunks.iter().map(|(i, _)| *i).collect()
    };
    assert_eq!(
        positions(&plain),
        [0, 1, 2, 6],
        "foreign client chunk shape unchanged"
    );
    assert_eq!(
        positions(&carried),
        [0, 1, 2, 3, 4, 5, 6],
        "carrier chunks at their own events"
    );
}

#[test]
fn a_known_block_start_without_members_still_marks_its_index() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());

    // Act
    let chunk = feed(
        &mut state,
        &json!({"type": "content_block_start", "index": 2,
                "content_block": {"type": "text", "text": ""}}),
    )
    .expect("the block start rides its own chunk");

    // Assert
    match chunk.opaque_events.as_slice() {
        [
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                upstream_index: Some(2),
                members,
            },
        ] => {
            assert_eq!(event_type, "content_block_start");
            assert_eq!(Value::Object(members.clone()), json!({"type": "text"}));
        }
        other => panic!("{other:?}"),
    }
    assert!(
        chunk.choices.is_empty(),
        "no canonical content on the marker"
    );
}

#[test]
fn a_malformed_event_of_a_modeled_type_is_not_carried_as_a_new_event() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());

    // Act
    let chunk = feed(
        &mut state,
        &json!({"type": "content_block_delta", "index": "zero", "delta": {}}),
    );

    // Assert
    assert!(
        chunk.is_none(),
        "malformed modeled event sink-drains: {chunk:?}"
    );
}

#[test]
fn an_error_event_stays_an_error_with_carriage_on() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());

    // Act
    let result = state.parse_event(
        PROVIDER,
        r#"{"type":"error","error":{"type":"overloaded_error","message":"slow"}}"#,
    );

    // Assert
    assert!(
        matches!(result, Err(Error::Upstream { status: 529, .. })),
        "{result:?}"
    );
}

#[test]
fn a_carried_event_over_the_cap_ends_the_stream_and_counts_once() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());
    let before = oversize_event_total();
    let blob = "x".repeat(super::super::sse_opaque::MAX_OPAQUE_BYTES_PER_BLOCK + 1);
    let event = json!({"type": "future_event", "blob": blob});

    // Act
    let result = state.parse_event(PROVIDER, &event.to_string());

    // Assert
    assert!(matches!(result, Err(Error::Streaming(_))), "{result:?}");
    assert_eq!(oversize_event_total(), before + 1);
}

#[test]
fn message_start_members_over_the_cap_end_the_stream_rather_than_wait() {
    // Arrange
    let mut state = carrying();
    let before = oversize_event_total();
    let mut start = message_start();
    start["message"]["container"] =
        json!("x".repeat(super::super::sse_opaque::MAX_OPAQUE_BYTES_PER_BLOCK + 1));

    // Act
    let result = state.parse_event(PROVIDER, &start.to_string());

    // Assert
    assert!(matches!(result, Err(Error::Streaming(_))), "{result:?}");
    assert_eq!(oversize_event_total(), before + 1);
}

#[test]
fn a_foreign_client_never_trips_the_carriage_cap() {
    // Arrange
    let mut state = SseState::default();
    feed(&mut state, &message_start());
    let before = oversize_event_total();
    let blob = "x".repeat(super::super::sse_opaque::MAX_OPAQUE_BYTES_PER_BLOCK + 1);

    // Act
    let result = state.parse_event(
        PROVIDER,
        &json!({"type": "future_event", "blob": blob}).to_string(),
    );

    // Assert
    assert!(matches!(result, Ok(None)), "{result:?}");
    assert_eq!(oversize_event_total(), before);
}

/// A thinking block streamed in `thinking_delta` frames, each frame's
/// `delta` carrying `members` beside its empty text, then the block's stop.
fn thinking_block_with_delta_members(members: &[Value]) -> Vec<Value> {
    let mut events = vec![json!({"type": "content_block_start", "index": 0,
                                 "content_block": {"type": "thinking", "thinking": ""}})];
    events.extend(members.iter().map(|extra| {
        let mut delta = json!({"type": "thinking_delta", "thinking": ""});
        for (key, value) in extra.as_object().expect("members fixture is an object") {
            delta[key] = value.clone();
        }
        json!({"type": "content_block_delta", "index": 0, "delta": delta})
    }));
    events.push(json!({"type": "content_block_stop", "index": 0}));
    events
}

/// The `content_block_delta` members carried on the stream, with the event
/// position whose chunk carried them.
fn carried_delta_members(
    state: &mut SseState,
    events: &[Value],
) -> Vec<(usize, Option<u32>, Value)> {
    carried_by_chunk(state, events)
        .into_iter()
        .flat_map(|(i, carried)| {
            carried.into_iter().filter_map(move |event| match event {
                OpaqueSseEvent::KnownEventExtras {
                    event_type,
                    upstream_index,
                    members,
                } if event_type == "content_block_delta" => {
                    Some((i, upstream_index, Value::Object(members)))
                }
                _ => None,
            })
        })
        .collect()
}

#[test]
fn thinking_delta_members_ride_the_block_stop_once_with_estimated_tokens_summed() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());
    let events = thinking_block_with_delta_members(&[
        json!({"estimated_tokens": 4, "display": "omitted"}),
        json!({"estimated_tokens": 4, "display": null}),
        json!({"estimated_tokens": null, "display": "summarized"}),
    ]);

    // Act
    let carried = carried_delta_members(&mut state, &events);

    // Assert
    let stop = events.len() - 1;
    assert_eq!(
        carried,
        [(
            stop,
            Some(0),
            json!({"estimated_tokens": 8, "display": "summarized"})
        )]
    );
}

#[test]
fn a_second_thinking_block_folds_its_own_delta_members() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());
    let first = thinking_block_with_delta_members(&[json!({"estimated_tokens": 4})]);
    let mut second = thinking_block_with_delta_members(&[json!({"estimated_tokens": 2})]);
    for event in &mut second {
        event["index"] = json!(1);
    }
    let events: Vec<Value> = first.into_iter().chain(second).collect();

    // Act
    let carried = carried_delta_members(&mut state, &events);

    // Assert
    assert_eq!(
        carried
            .into_iter()
            .map(|(_, index, members)| (index, members))
            .collect::<Vec<_>>(),
        [
            (Some(0), json!({"estimated_tokens": 4})),
            (Some(1), json!({"estimated_tokens": 2})),
        ]
    );
}

#[test]
fn without_carriage_no_thinking_delta_member_is_folded_or_carried() {
    // Arrange
    let mut state = SseState::default();
    feed(&mut state, &message_start());
    let events = thinking_block_with_delta_members(&[
        json!({"estimated_tokens": 4}),
        json!({"estimated_tokens": 4}),
    ]);
    let (deltas, stop) = events.split_at(events.len() - 1);

    // Act
    let mut carried = Vec::new();
    for event in deltas {
        carried.extend(
            feed(&mut state, event)
                .map(|c| c.opaque_events)
                .unwrap_or_default(),
        );
    }
    // Turned on only for the stop: anything folded so far would ride it.
    state.carries_unmodeled = true;
    let at_stop = carried_delta_members(&mut state, stop);

    // Assert
    assert!(carried.is_empty(), "{carried:?}");
    assert!(at_stop.is_empty(), "nothing was folded: {at_stop:?}");
}

#[test]
fn the_typed_thinking_delta_names_are_never_carried() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());
    let events = thinking_block_with_delta_members(&[json!({"estimated_tokens": 1})]);

    // Act
    let carried = carried_delta_members(&mut state, &events);

    // Assert
    let [(_, _, members)] = carried.as_slice() else {
        panic!("one carried delta: {carried:?}");
    };
    assert_eq!(members, &json!({"estimated_tokens": 1}));
}

#[test]
fn folded_thinking_delta_members_over_the_cap_end_the_stream_and_count_once() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());
    let half = "x".repeat(super::super::sse_opaque::MAX_OPAQUE_BYTES_PER_BLOCK / 2);
    let events =
        thinking_block_with_delta_members(&[json!({"note_a": half}), json!({"note_b": half})]);
    let before = oversize_event_total();

    // Act: the stream ends at the first error, as the reader does.
    let mut results = Vec::new();
    for event in &events {
        let result = state.parse_event(PROVIDER, &event.to_string());
        let ended = result.is_err();
        results.push(result);
        if ended {
            break;
        }
    }

    // Assert
    assert_eq!(results.len(), 3, "the second half ends the stream");
    assert!(results[1].is_ok(), "one half fits: {:?}", results[1]);
    assert!(
        matches!(results[2], Err(Error::Streaming(_))),
        "{:?}",
        results[2]
    );
    assert_eq!(oversize_event_total(), before + 1);
}

#[test]
fn a_thinking_block_whose_stop_never_matched_leaks_no_member_into_the_next() {
    // Arrange
    let mut state = carrying();
    feed(&mut state, &message_start());
    let mut orphaned = thinking_block_with_delta_members(&[json!({"estimated_tokens": 4})]);
    if let Some(stop) = orphaned.last_mut() {
        stop["index"] = json!(9);
    }
    let mut next = thinking_block_with_delta_members(&[json!({"estimated_tokens": 2})]);
    for event in &mut next {
        event["index"] = json!(1);
    }
    let events: Vec<Value> = orphaned.into_iter().chain(next).collect();

    // Act
    let carried = carried_delta_members(&mut state, &events);

    // Assert
    assert_eq!(
        carried
            .into_iter()
            .map(|(_, index, members)| (index, members))
            .collect::<Vec<_>>(),
        [(Some(1), json!({"estimated_tokens": 2}))]
    );
}
