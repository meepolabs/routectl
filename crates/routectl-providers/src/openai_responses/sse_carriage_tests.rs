//! Carriage of the stream events and event members the canonical chunk has
//! no slot for: a Responses client gets each on the chunk of the event that
//! carried it; any other client gets nothing.

use routectl_core::wire_check::IngressDialect;
use routectl_core::{ChatChunk, MessageItemKey, OpaqueSseEvent, RequestProvenance};
use serde_json::{Map, Value, json};

use super::ResponsesStreamState;
use super::carriage::{EVENT_IDENTITY_MEMBERS, MAX_PIECE_MEMBERS, is_known_event_type};
use crate::openai_responses::AuthKind;

fn state(provenance: RequestProvenance) -> ResponsesStreamState {
    ResponsesStreamState::new(AuthKind::ApiKey, provenance, None, &[], None)
}

/// Each event through the real data-line parser, one chunk list per event.
fn drive(state: &mut ResponsesStreamState, events: &[Value]) -> Vec<Vec<ChatChunk>> {
    events
        .iter()
        .map(|event| {
            let parsed = super::parse_data_line("test", &event.to_string()).expect("event parses");
            state.parse_event("test", parsed).expect("event processing")
        })
        .collect()
}

fn carried(chunks: &[ChatChunk]) -> Vec<&OpaqueSseEvent> {
    chunks
        .iter()
        .flat_map(|chunk| &chunk.opaque_events)
        .filter(|event| {
            matches!(
                event,
                OpaqueSseEvent::UnknownEvent { .. } | OpaqueSseEvent::KnownEventExtras { .. }
            )
        })
        .collect()
}

fn members(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn created() -> Value {
    json!({"type": "response.created", "sequence_number": 0,
           "response": {"id": "resp_1", "model": "m", "created_at": 1}})
}

fn message_added() -> Value {
    json!({"type": "response.output_item.added", "sequence_number": 1, "output_index": 0,
           "item": {"type": "message", "id": "msg_1", "role": "assistant", "content": []}})
}

fn unknown_event() -> Value {
    json!({"type": "response.audit.note", "sequence_number": 2, "output_index": 0,
           "item_id": "msg_1", "note": "caf\u{e9}"})
}

fn text_delta() -> Value {
    json!({"type": "response.output_text.delta", "sequence_number": 3, "output_index": 0,
           "content_index": 0, "delta": "ok", "logprobs": [], "obfuscation": "x1"})
}

#[test]
fn an_unknown_event_rides_whole_on_its_own_chunk_in_upstream_order() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);

    // Act
    let per_event = drive(
        &mut state,
        &[created(), message_added(), unknown_event(), text_delta()],
    );

    // Assert: the unknown event is the only payload of the one chunk its
    // event produced, between the item it names and the next text.
    let chunks = &per_event[2];
    assert_eq!(chunks.len(), 1, "{chunks:?}");
    assert!(chunks[0].choices[0].delta.content.is_none());
    match carried(chunks).as_slice() {
        [OpaqueSseEvent::UnknownEvent { event_type, event }] => {
            assert_eq!(event_type, "response.audit.note");
            assert_eq!(event, &unknown_event());
        }
        other => panic!("expected the unknown event, got {other:?}"),
    }
    let meta = chunks[0].upstream_meta.as_ref().expect("stamped");
    assert_eq!(meta.wire_dialect, Some(IngressDialect::Responses));
    assert_eq!(
        per_event[3][0].choices[0].delta.content.as_deref(),
        Some("ok")
    );
}

#[test]
fn members_of_a_known_event_ride_on_that_events_own_chunk_without_managed_ones() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);

    // Act
    let per_event = drive(&mut state, &[created(), message_added(), text_delta()]);

    // Assert: the text chunk itself carries the delta's unmodeled members,
    // and none of the members the ingress writes itself.
    let chunks = &per_event[2];
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].choices[0].delta.content.as_deref(), Some("ok"));
    match carried(chunks).as_slice() {
        [
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                upstream_index,
                members: carried,
            },
        ] => {
            assert_eq!(event_type, "response.output_text.delta");
            assert_eq!(*upstream_index, Some(0));
            assert_eq!(
                carried,
                &members(json!({"logprobs": [], "obfuscation": "x1"}))
            );
        }
        other => panic!("expected the delta's members, got {other:?}"),
    }
}

#[test]
fn an_item_added_is_carried_with_its_identity_even_without_members() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);

    // Act
    let per_event = drive(&mut state, &[created(), message_added()]);

    // Assert
    match carried(&per_event[1]).as_slice() {
        [
            OpaqueSseEvent::KnownEventExtras {
                members: carried,
                upstream_index,
                ..
            },
        ] => {
            assert_eq!(*upstream_index, Some(0));
            assert_eq!(
                carried,
                &members(json!({"item": {"type": "message", "id": "msg_1"}}))
            );
        }
        other => panic!("expected the item identity, got {other:?}"),
    }
}

#[test]
fn only_a_responses_client_gets_carried_events_and_members() {
    // (row, provenance, carried events expected)
    let rows = [
        ("responses", RequestProvenance::ResponsesIngress, 3),
        ("anthropic", RequestProvenance::AnthropicIngress, 0),
        ("chat", RequestProvenance::OpenaiIngress, 0),
        ("library", RequestProvenance::Library, 0),
    ];
    for (row, provenance, expected) in rows {
        // Arrange
        let mut state = state(provenance);

        // Act
        let chunks: Vec<ChatChunk> = drive(
            &mut state,
            &[created(), message_added(), unknown_event(), text_delta()],
        )
        .into_iter()
        .flatten()
        .collect();

        // Assert: the item identity, the unknown event and the delta's
        // members; `response.created` has no member to carry.
        assert_eq!(carried(&chunks).len(), expected, "{row}");
        let text = chunks
            .iter()
            .filter(|c| c.choices[0].delta.content.is_some())
            .count();
        assert_eq!(text, 1, "{row}: the text still streams");
        assert_eq!(chunks.len(), if expected > 0 { 4 } else { 2 }, "{row}");
    }
}

#[test]
fn an_error_event_is_never_carried() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);

    // Act
    let per_event = drive(
        &mut state,
        &[
            created(),
            json!({"type": "error", "code": "x", "message": "m"}),
        ],
    );

    // Assert
    assert!(per_event[1].is_empty(), "{:?}", per_event[1]);
}

#[test]
fn the_completed_body_top_level_members_ride_on_the_terminal_chunk() {
    // (row, provenance, members expected)
    let rows = [
        ("responses", RequestProvenance::ResponsesIngress, true),
        ("anthropic", RequestProvenance::AnthropicIngress, false),
    ];
    for (row, provenance, expected) in rows {
        // Arrange
        let mut state = state(provenance);
        let completed = json!({"type": "response.completed", "response": {
            "id": "resp_1", "model": "m", "status": "completed", "output": [],
            "service_tier": "default", "store": false}});

        // Act
        let per_event = drive(&mut state, &[created(), completed]);

        // Assert
        let terminal = per_event[1].last().expect("terminal chunk");
        let extras = terminal
            .upstream_meta
            .as_ref()
            .and_then(|meta| meta.openai_responses.as_ref())
            .map(|envelope| envelope.extras.clone())
            .unwrap_or_default();
        if expected {
            assert_eq!(
                extras,
                members(json!({"service_tier": "default", "store": false})),
                "{row}"
            );
            assert_eq!(
                terminal.upstream_meta.as_ref().and_then(|m| m.wire_dialect),
                Some(IngressDialect::Responses)
            );
        } else {
            assert!(extras.is_empty(), "{row}: {extras:?}");
        }
    }
}

#[test]
fn reasoning_item_members_ride_on_their_item_events() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);
    let item = |status: &str| {
        json!({"type": "reasoning", "id": "rs_1", "summary": [], "status": status,
               "metadata": {"turn": "t1"},
               "internal_chat_message_metadata_passthrough": {"k": "caf\u{e9}"}})
    };

    // Act
    let per_event = drive(
        &mut state,
        &[
            created(),
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": item("in_progress")}),
            json!({"type": "response.output_item.done", "output_index": 0,
                   "item": item("completed")}),
        ],
    );

    // Assert
    let item_members = |chunks: &[ChatChunk], done: bool| {
        chunks
            .iter()
            .filter_map(|c| c.upstream_meta.as_ref()?.openai_responses.as_ref())
            .map(|envelope| {
                if done {
                    envelope.item_members.reasoning.clone()
                } else {
                    envelope.added_item_members.reasoning.clone()
                }
            })
            .find(|members| !members.is_empty())
            .expect("reasoning members carried")
    };
    assert_eq!(
        item_members(&per_event[1], false)["rs_1"],
        members(json!({"status": "in_progress", "metadata": {"turn": "t1"},
                       "internal_chat_message_metadata_passthrough": {"k": "caf\u{e9}"}}))
    );
    assert_eq!(
        item_members(&per_event[2], true)["rs_1"]["status"],
        "completed"
    );
}

/// Every event type the Responses ingress renders is one the carriage
/// treats as known, so it never also arrives whole as an unknown event.
#[test]
fn every_event_type_the_ingress_emits_is_known_to_the_carriage() {
    for emitted in [
        "response.created",
        "response.in_progress",
        "response.output_item.added",
        "response.output_item.done",
        "response.content_part.added",
        "response.content_part.done",
        "response.output_text.delta",
        "response.output_text.done",
        "response.refusal.delta",
        "response.refusal.done",
        "response.reasoning_summary_text.delta",
        "response.reasoning_text.delta",
        "response.function_call_arguments.delta",
        "response.function_call_arguments.done",
        "response.completed",
        "response.failed",
    ] {
        assert!(is_known_event_type(emitted), "{emitted}");
    }
    assert!(EVENT_IDENTITY_MEMBERS.contains(&"sequence_number"));
}

/// A name the render owns on one event type is an upstream member on
/// another: `delta` rides an `output_item.added` that carries one, while
/// the same event's `item` stays managed.
#[test]
fn a_member_managed_on_another_event_type_is_carried_on_this_one() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);
    let mut added = message_added();
    added["delta"] = json!("caf\u{e9}");

    // Act
    let per_event = drive(&mut state, &[created(), added]);

    // Assert
    let carried = carried(&per_event[1]);
    let Some(OpaqueSseEvent::KnownEventExtras { members, .. }) = carried.first() else {
        panic!("members carried: {carried:?}");
    };
    assert_eq!(
        members.get("delta"),
        Some(&json!("caf\u{e9}")),
        "{members:?}"
    );
    assert!(members.get("output_index").is_none(), "{members:?}");
    assert!(members.get("sequence_number").is_none(), "{members:?}");
}

/// On every Responses surface, a stream captures exactly when the client
/// is a Responses client, whatever the request's provenance.
#[test]
fn every_responses_surface_captures_only_for_a_responses_client() {
    let provenances = [
        RequestProvenance::Library,
        RequestProvenance::AnthropicIngress,
        RequestProvenance::OpenaiIngress,
        RequestProvenance::ResponsesIngress,
    ];
    let surfaces = [
        AuthKind::ApiKey,
        AuthKind::ChatgptOauth,
        AuthKind::BedrockMantle,
    ];
    for auth_kind in surfaces {
        for provenance in provenances {
            // Arrange
            let state = ResponsesStreamState::new(auth_kind, provenance, None, &[], None);

            // Act + Assert
            assert_eq!(
                state.carries_unmodeled(),
                provenance == RequestProvenance::ResponsesIngress,
                "{auth_kind:?} {provenance:?}"
            );
        }
    }
}

/// A library caller's stream carries neither events nor output item
/// members, even for an item that has members to carry.
#[test]
fn a_library_stream_carries_no_item_members_and_no_events() {
    // Arrange
    let item = json!({"type": "message", "id": "msg_1", "role": "assistant", "content": [],
                      "status": "completed", "zz_item_note": {"k": "caf\u{e9}"}});
    let events = [
        created(),
        message_added(),
        unknown_event(),
        text_delta(),
        json!({"type": "response.output_item.done", "sequence_number": 4, "output_index": 0,
               "item": item}),
    ];
    for (row, provenance, expected) in [
        ("library", RequestProvenance::Library, false),
        ("responses", RequestProvenance::ResponsesIngress, true),
    ] {
        let mut state = state(provenance);

        // Act
        let chunks: Vec<ChatChunk> = drive(&mut state, &events).into_iter().flatten().collect();

        // Assert
        let item_members = chunks
            .iter()
            .filter_map(|c| c.upstream_meta.as_ref()?.openai_responses.as_ref())
            .any(|e| !e.item_members.is_empty() || !e.added_item_members.is_empty());
        assert_eq!(item_members, expected, "{row}: item members");
        assert_eq!(
            !carried(&chunks).is_empty(),
            expected,
            "{row}: carried events"
        );
    }
}

fn message_item_events(output_index: u32, id: Option<&str>, logprobs: i64) -> [Value; 2] {
    let mut item = json!({"type": "message", "role": "assistant", "content": []});
    if let Some(id) = id {
        item["id"] = json!(id);
    }
    let added = json!({"type": "response.output_item.added", "output_index": output_index,
                       "item": item.clone()});
    item["status"] = json!("completed");
    item["content"] = json!([{"type": "output_text", "text": "a", "annotations": [],
                              "logprobs": [{"token": "a", "logprob": logprobs}]}]);
    let done = json!({"type": "response.output_item.done", "output_index": output_index,
                      "item": item});
    [added, done]
}

/// The part members the stream carried, by item key and part index.
fn streamed_part_members(chunks: &[Vec<ChatChunk>]) -> Vec<((MessageItemKey, u32), Value)> {
    chunks
        .iter()
        .flatten()
        .filter_map(|c| c.upstream_meta.as_ref()?.openai_responses.as_ref())
        .flat_map(|envelope| envelope.item_members.message_parts.clone())
        .map(|(key, members)| (key, Value::Object(members)))
        .collect()
}

/// Each streamed message item's `output_text` logprobs ride its done event
/// under that item's own key: its id, else its position among the message
/// items when the id is missing or an earlier item used it.
#[test]
fn output_text_part_members_ride_the_item_done_under_each_items_own_key() {
    let logprobs = |value: i64| json!({"logprobs": [{"token": "a", "logprob": value}]});
    let rows = [
        (
            "two items",
            [Some("msg_1"), Some("msg_2")],
            [
                MessageItemKey::Id("msg_1".into()),
                MessageItemKey::Id("msg_2".into()),
            ],
        ),
        (
            "missing id",
            [Some("msg_1"), None],
            [
                MessageItemKey::Id("msg_1".into()),
                MessageItemKey::Ordinal(1),
            ],
        ),
        (
            "duplicate id",
            [Some("msg_1"), Some("msg_1")],
            [
                MessageItemKey::Id("msg_1".into()),
                MessageItemKey::Ordinal(1),
            ],
        ),
    ];
    for (row, ids, keys) in rows {
        // Arrange
        let mut state = state(RequestProvenance::ResponsesIngress);
        let [first_added, first_done] = message_item_events(0, ids[0], -1);
        let [second_added, second_done] = message_item_events(1, ids[1], -2);

        // Act
        let per_event = drive(
            &mut state,
            &[
                created(),
                first_added,
                second_added,
                first_done,
                second_done,
            ],
        );

        // Assert
        let [first, second] = keys;
        assert_eq!(
            streamed_part_members(&per_event),
            [((first, 0), logprobs(-1)), ((second, 0), logprobs(-2))],
            "{row}"
        );
    }
}

#[test]
fn only_a_responses_client_gets_output_text_part_members() {
    for (provenance, expected) in [
        (RequestProvenance::ResponsesIngress, 1),
        (RequestProvenance::OpenaiIngress, 0),
        (RequestProvenance::AnthropicIngress, 0),
        (RequestProvenance::Library, 0),
    ] {
        // Arrange
        let mut state = state(provenance);
        let [added, done] = message_item_events(0, Some("msg_1"), -1);

        // Act
        let per_event = drive(&mut state, &[created(), added, done]);

        // Assert
        assert_eq!(
            streamed_part_members(&per_event).len(),
            expected,
            "{provenance:?}"
        );
    }
}

fn part_text_delta(output_index: u32, content_index: u32, delta: &str) -> Value {
    json!({"type": "response.output_text.delta", "output_index": output_index,
           "content_index": content_index, "delta": delta})
}

/// The part each text chunk names, in stream order (`None` for a chunk
/// naming none).
fn named_parts(chunks: &[Vec<ChatChunk>]) -> Vec<Option<(MessageItemKey, u32)>> {
    chunks
        .iter()
        .flatten()
        .filter(|c| {
            c.choices
                .iter()
                .any(|choice| choice.delta.content.is_some())
        })
        .map(|c| c.upstream_meta.as_ref()?.responses_message_part().cloned())
        .collect()
}

/// The first text chunk of each `output_text` part names the part by its
/// item's key, the one its members are carried under, whatever the item's
/// id; a later chunk of the same part names none.
#[test]
fn each_streamed_text_part_is_named_by_its_items_own_key() {
    let rows = [
        (
            "distinct ids",
            [Some("msg_1"), Some("msg_2")],
            [
                MessageItemKey::Id("msg_1".into()),
                MessageItemKey::Id("msg_2".into()),
            ],
        ),
        (
            "no ids",
            [None, None],
            [MessageItemKey::Ordinal(0), MessageItemKey::Ordinal(1)],
        ),
        (
            "duplicate id",
            [Some("msg_1"), Some("msg_1")],
            [
                MessageItemKey::Id("msg_1".into()),
                MessageItemKey::Ordinal(1),
            ],
        ),
        (
            "empty ids",
            [Some(""), Some("")],
            [MessageItemKey::Ordinal(0), MessageItemKey::Ordinal(1)],
        ),
    ];
    for (row, ids, [first, second]) in rows {
        // Arrange
        let mut state = state(RequestProvenance::ResponsesIngress);
        let [first_added, _] = message_item_events(0, ids[0], -1);
        let [second_added, _] = message_item_events(1, ids[1], -2);

        // Act
        let per_event = drive(
            &mut state,
            &[
                created(),
                first_added,
                part_text_delta(0, 0, "a"),
                part_text_delta(0, 0, "a"),
                part_text_delta(0, 1, "c"),
                second_added,
                part_text_delta(1, 0, "b"),
            ],
        );

        // Assert
        assert_eq!(
            named_parts(&per_event),
            [
                Some((first.clone(), 0)),
                None,
                Some((first, 1)),
                Some((second, 0)),
            ],
            "{row}"
        );
    }
}

/// A client of another dialect, which never gets part members, gets no
/// part name on its text either.
#[test]
fn only_a_responses_client_gets_text_part_names() {
    for (provenance, expected) in [
        (RequestProvenance::ResponsesIngress, true),
        (RequestProvenance::OpenaiIngress, false),
        (RequestProvenance::AnthropicIngress, false),
        (RequestProvenance::Library, false),
    ] {
        // Arrange
        let mut state = state(provenance);
        let [added, _] = message_item_events(0, None, -1);

        // Act
        let per_event = drive(&mut state, &[created(), added, part_text_delta(0, 0, "a")]);

        // Assert
        assert_eq!(
            named_parts(&per_event) == [Some((MessageItemKey::Ordinal(0), 0))],
            expected,
            "{provenance:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Pieces that produce no chunk of their own
// ---------------------------------------------------------------------------

const CUSTOM_PIECE: &str = "response.custom_tool_call_input.delta";
const ARGUMENTS_PIECE: &str = "response.function_call_arguments.delta";

fn call_added(index: u32, item_type: &str) -> Value {
    json!({"type": "response.output_item.added", "output_index": index,
           "item": {"type": item_type, "id": format!("i_{index}"),
                    "call_id": format!("c_{index}"), "name": "run"}})
}

fn call_piece(kind: &str, index: u32, extras: &Value) -> Value {
    let mut event = json!({"type": kind, "output_index": index, "delta": "x"});
    event
        .as_object_mut()
        .expect("object")
        .extend(members(extras.clone()));
    event
}

/// The state of the ChatGPT lane for a request declaring `run` with an
/// optional argument, whose calls it holds back until they are done.
fn holding_state() -> ResponsesStreamState {
    let tool = serde_json::from_value(json!({
        "name": "run",
        "input_schema": {"type": "object", "properties": {"note": {"type": "string"}}},
    }))
    .expect("a tool");
    ResponsesStreamState::new(
        AuthKind::ChatgptOauth,
        RequestProvenance::ResponsesIngress,
        None,
        &[tool],
        None,
    )
}

/// The members carried for `kind`, event by event.
fn members_of(kind: &str, chunks: &[ChatChunk]) -> Vec<Value> {
    carried(chunks)
        .into_iter()
        .filter_map(|event| match event {
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                members,
                ..
            } if event_type == kind => Some(Value::Object(members.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn pieces_that_produce_no_chunk_carry_each_member_once_an_item() {
    // (row, the item's type, its pieces' event type)
    let rows = [
        ("freeform call", "custom_tool_call", CUSTOM_PIECE),
        ("held-back function call", "function_call", ARGUMENTS_PIECE),
        ("arguments of no call", "reasoning", ARGUMENTS_PIECE),
    ];
    for (row, item_type, kind) in rows {
        // Arrange
        let mut state = holding_state();
        let mut events = vec![created(), call_added(0, item_type)];
        events.extend((0..300).map(|n| call_piece(kind, 0, &json!({"pad": n}))));
        events.push(call_piece(kind, 0, &json!({"pad": 300, "late": true})));
        events.push(call_added(1, item_type));
        events.extend((0..300).map(|n| call_piece(kind, 1, &json!({"pad": n + 1000}))));
        // Another item at an index used before.
        events.push(call_added(1, item_type));
        events.push(call_piece(kind, 1, &json!({"pad": 2000})));

        // Act
        let chunks = drive(&mut state, &events).concat();

        // Assert
        assert_eq!(
            members_of(kind, &chunks),
            [
                json!({"pad": 0}),
                json!({"late": true}),
                json!({"pad": 1000}),
                json!({"pad": 2000}),
            ],
            "{row}"
        );
        // The role, three opened items and the four above.
        assert_eq!(chunks.len(), 8, "{row}");
    }
}

/// A piece that reaches the client starts over: the client's event for it
/// takes the members held so far, and the next one has room for its own.
#[test]
fn a_piece_that_produces_a_chunk_keeps_its_members_and_starts_over() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);
    let piece = |delta: Value, pad: u32| {
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
               "delta": delta, "pad": pad})
    };
    let events = [
        created(),
        message_added(),
        piece(Value::Null, 1),
        piece(Value::Null, 2),
        piece(json!("a"), 3),
        piece(json!("b"), 4),
        piece(Value::Null, 5),
    ];

    // Act
    let chunks = drive(&mut state, &events).concat();

    // Assert
    assert_eq!(
        members_of("response.output_text.delta", &chunks),
        [1, 3, 4, 5].map(|pad| json!({"pad": pad}))
    );
}

#[test]
fn the_members_remembered_for_pieces_are_capped_and_none_past_the_cap_is_lost() {
    // Arrange
    let mut state = state(RequestProvenance::ResponsesIngress);
    let count = MAX_PIECE_MEMBERS + 50;
    let events: Vec<Value> = (0..count)
        .map(|n| call_piece(CUSTOM_PIECE, 0, &json!({format!("pad{n}"): n})))
        .collect();

    // Act
    let chunks = drive(&mut state, &events).concat();

    // Assert
    assert_eq!(members_of(CUSTOM_PIECE, &chunks).len(), count);
    assert_eq!(state.piece_members.len(), MAX_PIECE_MEMBERS);
}
