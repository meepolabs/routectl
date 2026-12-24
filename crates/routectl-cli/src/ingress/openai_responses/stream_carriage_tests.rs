//! Re-emission of carried Responses upstream events and members, through
//! the real stream render, against chunks shaped as the openai-responses
//! egress builds them.

use routectl_core::wire_check::{EditKind, EditSite, IngressDialect};
use routectl_core::{
    ChatChunk, ChunkChoice, ChunkDelta, MessageItemKey, OpaqueSseEvent, ReasoningDetail,
    ReasoningDetailKind, ResponsesEnvelope, UpstreamMeta,
};
use serde_json::{Map, Value, json};
use serial_test::serial;

use crate::ingress::{ResponseEdits, SseEvent};

use super::super::ResponsesStreamState;
use super::super::stream::{render_chunk_declared, render_eos_declared};

fn members(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn stamped() -> Option<UpstreamMeta> {
    Some(UpstreamMeta::default().with_wire_dialect(IngressDialect::Responses))
}

fn chunk(delta: ChunkDelta, opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    ChatChunk {
        id: "resp_1".into(),
        model: "m".into(),
        choices: vec![ChunkChoice {
            index: 0,
            delta,
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        usage: None,
        opaque_events: opaque,
        upstream_meta: stamped(),
    }
}

fn carrier(opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    chunk(ChunkDelta::default(), opaque)
}

fn text(text: &str, opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    chunk(
        ChunkDelta {
            content: Some(text.into()),
            ..Default::default()
        },
        opaque,
    )
}

fn message_item_id(mut chunk: ChatChunk, id: &str) -> ChatChunk {
    chunk.upstream_meta = Some(
        UpstreamMeta::from_responses_envelope(ResponsesEnvelope::of_message_item_id(id.into()))
            .with_wire_dialect(IngressDialect::Responses),
    );
    chunk
}

fn finish() -> ChatChunk {
    let mut chunk = carrier(Vec::new());
    chunk.choices[0].finish_reason = Some("stop".into());
    chunk
}

fn added(index: u32, item: Value) -> OpaqueSseEvent {
    OpaqueSseEvent::KnownEventExtras {
        event_type: "response.output_item.added".into(),
        upstream_index: Some(index),
        members: members(json!({"item": item})),
    }
}

fn extras(event_type: &str, index: Option<u32>, value: Value) -> OpaqueSseEvent {
    OpaqueSseEvent::KnownEventExtras {
        event_type: event_type.into(),
        upstream_index: index,
        members: members(value),
    }
}

fn unknown(event: Value) -> OpaqueSseEvent {
    OpaqueSseEvent::UnknownEvent {
        event_type: event["type"].as_str().expect("type").into(),
        event,
    }
}

fn render(chunks: Vec<ChatChunk>) -> (Vec<SseEvent>, ResponseEdits) {
    let mut state = ResponsesStreamState::default();
    let mut edits = ResponseEdits::recording();
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(render_chunk_declared(chunk, &mut state, &mut edits).expect("renders"));
    }
    events.extend(render_eos_declared(&mut state, &mut edits));
    (events, edits)
}

fn payloads(events: &[SseEvent], name: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|e| e.event.as_deref() == Some(name))
        .map(|e| serde_json::from_str(&e.data).expect("json"))
        .collect()
}

fn names(events: &[SseEvent]) -> Vec<&str> {
    events.iter().filter_map(|e| e.event.as_deref()).collect()
}

fn sequence(events: &[SseEvent]) -> Vec<u64> {
    events
        .iter()
        .map(|e| {
            serde_json::from_str::<Value>(&e.data).expect("json")["sequence_number"]
                .as_u64()
                .expect("sequence_number")
        })
        .collect()
}

/// The paths the carriage declared withheld.
fn removed_paths(edits: &ResponseEdits) -> Vec<String> {
    edits
        .as_slice()
        .iter()
        .filter(|e| e.kind() == EditKind::Remove && e.site() == EditSite::StreamEnvelopeStamp)
        .map(|e| e.path().to_owned())
        .collect()
}

fn withheld_count() -> u64 {
    routectl_providers::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == "openai-responses" && e.drop_class == "unknown_member_withheld")
        .map_or(0, |e| e.drop_count)
}

const NOTE: &str = "response.audit.note";

/// A message item the upstream streamed at `output_index` 3, whose text the
/// render emits as its own item 0.
fn message_at_three(opaque_after_open: Vec<OpaqueSseEvent>) -> Vec<ChatChunk> {
    vec![
        carrier(vec![added(3, json!({"type": "message", "id": "msg_1"}))]),
        message_item_id(text("ok", Vec::new()), "msg_1"),
        carrier(opaque_after_open),
        finish(),
    ]
}

#[test]
fn an_unknown_event_for_an_open_item_is_restamped_to_the_renders_own_item() {
    // Arrange
    let event = json!({"type": NOTE, "sequence_number": 41, "output_index": 3,
                       "item_id": "msg_1", "note": "caf\u{e9}"});

    // Act
    let (events, _) = render(message_at_three(vec![unknown(event)]));

    // Assert
    let notes = payloads(&events, NOTE);
    assert_eq!(notes.len(), 1, "{:?}", names(&events));
    assert_eq!(notes[0]["output_index"], 0);
    assert_eq!(notes[0]["item_id"], "msg_1");
    assert_eq!(notes[0]["note"], "caf\u{e9}");
    let position = names(&events)
        .iter()
        .position(|n| *n == NOTE)
        .expect("note");
    let delta = names(&events)
        .iter()
        .position(|n| *n == "response.output_text.delta")
        .expect("delta");
    assert!(delta < position, "{:?}", names(&events));
}

#[test]
fn sequence_numbers_stay_dense_across_carried_events() {
    // Arrange
    let event = json!({"type": NOTE, "sequence_number": 41, "output_index": 3,
                       "item_id": "msg_1"});
    let stream_event = json!({"type": "response.rate_note", "sequence_number": 7});

    // Act
    let (events, _) = render(message_at_three(vec![
        unknown(event),
        unknown(stream_event),
    ]));

    // Assert
    let expected: Vec<u64> = (0..events.len() as u64).collect();
    assert_eq!(sequence(&events), expected);
}

#[test]
fn an_unknown_event_naming_no_item_is_emitted_in_place() {
    // Arrange
    let event = json!({"type": "response.rate_note", "sequence_number": 7, "remaining": 3});

    // Act
    let (events, edits) = render(vec![carrier(vec![unknown(event)]), text("ok", Vec::new())]);

    // Assert
    let notes = payloads(&events, "response.rate_note");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["remaining"], 3);
    assert!(removed_paths(&edits).is_empty(), "{:?}", edits.as_slice());
}

#[test]
fn an_unknown_event_for_an_item_not_opened_yet_follows_the_items_opening() {
    // Arrange: the upstream sends the event between the item's added and
    // its first text; the render opens its item only at that text.
    let event = json!({"type": NOTE, "output_index": 3, "item_id": "msg_1"});
    let chunks = vec![
        carrier(vec![added(3, json!({"type": "message", "id": "msg_1"}))]),
        carrier(vec![unknown(event)]),
        message_item_id(text("ok", Vec::new()), "msg_1"),
    ];

    // Act
    let (events, _) = render(chunks);

    // Assert
    let names = names(&events);
    let note = names.iter().position(|n| *n == NOTE).expect("note");
    let part = names
        .iter()
        .position(|n| *n == "response.content_part.added")
        .expect("part");
    let delta = names
        .iter()
        .position(|n| *n == "response.output_text.delta")
        .expect("delta");
    assert!(part < note && note < delta, "{names:?}");
    assert_eq!(payloads(&events, NOTE)[0]["output_index"], 0);
}

#[test]
#[serial(responses_unknown_member_withheld)]
fn an_event_whose_index_cannot_be_mapped_is_withheld_declared_and_counted_once() {
    // Arrange: two events naming an upstream index no item was added at.
    let before = withheld_count();
    let first = json!({"type": NOTE, "output_index": 9, "note": "a"});
    let second = json!({"type": NOTE, "output_index": 9, "other": "b"});

    // Act
    let (events, edits) = render(vec![
        carrier(vec![unknown(first)]),
        carrier(vec![unknown(second)]),
        text("ok", Vec::new()),
    ]);

    // Assert
    assert!(payloads(&events, NOTE).is_empty(), "{:?}", names(&events));
    let removed = removed_paths(&edits);
    assert!(
        removed.contains(&"/output/9/note".to_owned()),
        "{removed:?}"
    );
    assert!(
        removed.contains(&"/output/9/other".to_owned()),
        "{removed:?}"
    );
    assert_eq!(withheld_count(), before + 1);
}

#[test]
#[serial(responses_unknown_member_withheld)]
fn an_event_held_for_an_item_the_render_never_opens_is_withheld_at_the_end() {
    // Arrange: a reasoning item the render never opens (no detail follows).
    let before = withheld_count();
    let chunks = vec![
        carrier(vec![added(0, json!({"type": "reasoning", "id": "rs_1"}))]),
        carrier(vec![unknown(
            json!({"type": NOTE, "output_index": 0, "note": "a"}),
        )]),
        text("ok", Vec::new()),
    ];

    // Act
    let (events, edits) = render(chunks);

    // Assert
    assert!(payloads(&events, NOTE).is_empty());
    assert_eq!(removed_paths(&edits), ["/output/0/note"]);
    assert_eq!(withheld_count(), before + 1);
}

#[test]
#[serial(responses_unknown_member_withheld)]
fn a_placed_event_counts_nothing() {
    // Arrange
    let before = withheld_count();
    let event = json!({"type": NOTE, "output_index": 3, "item_id": "msg_1"});

    // Act
    let (_, edits) = render(message_at_three(vec![unknown(event)]));

    // Assert
    assert!(removed_paths(&edits).is_empty(), "{:?}", edits.as_slice());
    assert_eq!(withheld_count(), before);
}

#[test]
fn members_of_a_known_event_merge_into_the_renders_event_with_render_members_winning() {
    // Arrange: the delta's own chunk carries its members, one of which
    // collides with a member the render writes.
    let chunks = vec![
        carrier(vec![added(3, json!({"type": "message", "id": "msg_1"}))]),
        message_item_id(
            text(
                "ok",
                vec![extras(
                    "response.output_text.delta",
                    Some(3),
                    json!({"logprobs": [], "content_index": 7}),
                )],
            ),
            "msg_1",
        ),
    ];

    // Act
    let (events, _) = render(chunks);

    // Assert
    let deltas = payloads(&events, "response.output_text.delta");
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0]["logprobs"], json!([]));
    assert_eq!(deltas[0]["content_index"], 0);
    assert_eq!(deltas[0]["output_index"], 0);
}

/// A summary part detail of the reasoning item the upstream streamed at
/// `output_index` 2, with `opaque` carried on its chunk.
fn summary_part(text: &str, index: u32, opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    chunk(
        ChunkDelta {
            reasoning_details: vec![ReasoningDetail {
                kind: ReasoningDetailKind::Summary,
                id: Some("rs_1".into()),
                format: Some(routectl_core::OPENAI_RESPONSES_V1.into()),
                index: Some(index),
                payload: json!({"text": text}),
            }],
            ..Default::default()
        },
        opaque,
    )
}

#[test]
#[serial(responses_unknown_member_withheld)]
fn members_of_a_reasoning_part_event_merge_into_the_renders_part_event() {
    // Arrange: the upstream closes part 0 as incomplete before part 1.
    let part_done = extras(
        "response.reasoning_summary_part.done",
        Some(2),
        json!({"status": "incomplete", "summary_index": 9}),
    );
    let before = withheld_count();
    let chunks = vec![
        carrier(vec![added(2, json!({"type": "reasoning", "id": "rs_1"}))]),
        summary_part("a", 0, Vec::new()),
        carrier(vec![part_done]),
        summary_part("b", 1, Vec::new()),
        text("ok", Vec::new()),
    ];

    // Act
    let (events, edits) = render(chunks);

    // Assert
    let done = payloads(&events, "response.reasoning_summary_part.done");
    assert_eq!(done.len(), 2);
    assert_eq!(done[0]["status"], "incomplete");
    assert_eq!(done[0]["summary_index"], 0);
    assert_eq!(done[0]["output_index"], 0);
    assert!(done[1].get("status").is_none(), "{}", done[1]);
    assert!(
        removed_paths(&edits).is_empty(),
        "{:?}",
        removed_paths(&edits)
    );
    assert_eq!(withheld_count(), before);
}

#[test]
fn carried_events_on_a_chunk_from_another_dialect_are_not_rendered() {
    // Arrange
    let mut foreign = carrier(vec![unknown(json!({"type": "response.rate_note"}))]);
    foreign.upstream_meta = None;

    // Act
    let (events, edits) = render(vec![foreign, text("ok", Vec::new())]);

    // Assert
    assert!(payloads(&events, "response.rate_note").is_empty());
    assert!(removed_paths(&edits).is_empty());
}

#[test]
fn the_completed_body_carries_the_upstream_top_level_members_render_keys_winning() {
    // Arrange
    let mut closing = finish();
    let mut envelope = ResponsesEnvelope::default();
    envelope.extras = members(json!({"service_tier": "default", "status": "bogus"}));
    closing.upstream_meta = Some(
        UpstreamMeta::from_responses_envelope(envelope)
            .with_wire_dialect(IngressDialect::Responses),
    );

    // Act
    let (events, _) = render(vec![text("ok", Vec::new()), closing]);

    // Assert
    let completed = payloads(&events, "response.completed");
    assert_eq!(completed[0]["response"]["service_tier"], "default");
    assert_eq!(completed[0]["response"]["status"], "completed");
    assert!(
        payloads(&events, "response.created")[0]["response"]
            .get("service_tier")
            .is_none()
    );
}

#[test]
fn reasoning_item_members_reach_the_items_own_events_and_the_completed_body() {
    // Arrange
    let mut added_members = routectl_core::ResponsesItemMembers::default();
    added_members
        .reasoning
        .insert("rs_1".into(), members(json!({"status": "in_progress"})));
    let mut done_members = routectl_core::ResponsesItemMembers::default();
    done_members.reasoning.insert(
        "rs_1".into(),
        members(json!({"status": "completed", "metadata": {"t": "caf\u{e9}"}})),
    );
    let with = |added: bool| {
        let mut envelope = ResponsesEnvelope::default();
        if added {
            envelope.added_item_members = added_members.clone();
        } else {
            envelope.item_members = done_members.clone();
        }
        let mut chunk = carrier(Vec::new());
        chunk.upstream_meta = Some(
            UpstreamMeta::from_responses_envelope(envelope)
                .with_wire_dialect(IngressDialect::Responses),
        );
        chunk
    };
    let detail = chunk(
        ChunkDelta {
            reasoning_details: vec![ReasoningDetail {
                kind: ReasoningDetailKind::Summary,
                id: Some("rs_1".into()),
                format: Some(routectl_core::OPENAI_RESPONSES_V1.into()),
                index: Some(0),
                payload: json!({"text": "think"}),
            }],
            ..Default::default()
        },
        Vec::new(),
    );

    // Act
    let (events, _) = render(vec![
        with(true),
        detail,
        with(false),
        text("ok", Vec::new()),
    ]);

    // Assert
    let added = payloads(&events, "response.output_item.added");
    assert_eq!(added[0]["item"]["status"], "in_progress");
    let done = payloads(&events, "response.output_item.done");
    assert_eq!(done[0]["item"]["metadata"]["t"], "caf\u{e9}");
    let completed = &payloads(&events, "response.completed")[0]["response"]["output"][0];
    assert_eq!(completed["type"], "reasoning");
    assert_eq!(completed["status"], "completed");
}

#[test]
fn an_empty_reasoning_content_array_reaches_every_event_that_carries_the_item() {
    // Arrange
    let mut item_members = routectl_core::ResponsesItemMembers::default();
    item_members
        .reasoning
        .insert("rs_1".into(), members(json!({"content": []})));
    let with = |added: bool| {
        let mut envelope = ResponsesEnvelope::default();
        if added {
            envelope.added_item_members = item_members.clone();
        } else {
            envelope.item_members = item_members.clone();
        }
        let mut chunk = carrier(Vec::new());
        chunk.upstream_meta = Some(
            UpstreamMeta::from_responses_envelope(envelope)
                .with_wire_dialect(IngressDialect::Responses),
        );
        chunk
    };
    let detail = chunk(
        ChunkDelta {
            reasoning_details: vec![ReasoningDetail {
                kind: ReasoningDetailKind::Summary,
                id: Some("rs_1".into()),
                format: Some(routectl_core::OPENAI_RESPONSES_V1.into()),
                index: Some(0),
                payload: json!({"text": "think"}),
            }],
            ..Default::default()
        },
        Vec::new(),
    );

    // Act
    let (events, _) = render(vec![
        with(true),
        detail,
        with(false),
        text("ok", Vec::new()),
    ]);

    // Assert
    let added = payloads(&events, "response.output_item.added");
    assert_eq!(added[0]["item"]["content"], json!([]), "{:?}", added[0]);
    let done = payloads(&events, "response.output_item.done");
    assert_eq!(done[0]["item"]["content"], json!([]), "{:?}", done[0]);
    let completed = &payloads(&events, "response.completed")[0]["response"]["output"][0];
    assert_eq!(completed["content"], json!([]), "{completed}");
}

/// Every event the real render writes, across a text and refusal item, a reasoning
/// summary and text item, a function call, and both terminal events.
fn every_rendered_event() -> Vec<SseEvent> {
    let reasoning = |kind: ReasoningDetailKind| {
        chunk(
            ChunkDelta {
                reasoning_details: vec![ReasoningDetail {
                    kind,
                    id: Some("rs_1".into()),
                    format: Some(routectl_core::OPENAI_RESPONSES_V1.into()),
                    index: Some(0),
                    payload: json!({"text": "think"}),
                }],
                ..Default::default()
            },
            Vec::new(),
        )
    };
    let call = chunk(
        ChunkDelta {
            tool_calls: Some(vec![json!({"index": 0, "id": "call_1", "type": "function",
                                         "function": {"name": "f", "arguments": "{}"}})]),
            ..Default::default()
        },
        Vec::new(),
    );
    let mut closing = finish();
    closing.choices[0].finish_reason = Some("tool_calls".into());
    let (mut events, _) = render(vec![
        reasoning(ReasoningDetailKind::Summary),
        reasoning(ReasoningDetailKind::Text),
        text("ok", Vec::new()),
        chunk(
            ChunkDelta {
                refusal: Some("no".into()),
                ..Default::default()
            },
            Vec::new(),
        ),
        call,
        closing,
    ]);
    let mut state = ResponsesStreamState::default();
    let _ = render_chunk_declared(
        text("partial", Vec::new()),
        &mut state,
        &mut ResponseEdits::default(),
    );
    let class = crate::ingress::StreamErrorClass::from_error(&routectl_core::Error::upstream(
        "p", 503, "x",
    ));
    events.extend(super::super::stream::render_error_eos_internal(
        &mut state, &"boom", &class,
    ));
    events
}

/// The provider strips from each known event exactly the members the
/// render writes on that event type, beyond the identity it re-stamps on
/// every event. A name the render writes on one event type alone is never
/// stripped from another, so an upstream member of that name on another
/// event still reaches the client.
#[test]
fn each_events_managed_members_are_what_the_render_writes_on_that_event() {
    use routectl_providers::openai_responses::{EVENT_IDENTITY_MEMBERS, MANAGED_EVENT_MEMBERS};
    use std::collections::{BTreeMap, BTreeSet};
    // Arrange
    let mut written: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for event in every_rendered_event() {
        let name = event.event.clone().expect("named event");
        let payload: Value = serde_json::from_str(&event.data).expect("json");
        let keys = payload.as_object().expect("object").keys().cloned();
        written.entry(name).or_default().extend(keys);
    }

    // Act + Assert
    assert!(
        written.len() >= 16,
        "the drive reaches every rendered event: {written:?}"
    );
    for (event_type, keys) in &written {
        let managed = MANAGED_EVENT_MEMBERS
            .iter()
            .find(|(known, _)| known == event_type)
            .unwrap_or_else(|| panic!("{event_type} is rendered but not known to the carriage"))
            .1;
        let own: BTreeSet<&str> = keys
            .iter()
            .map(String::as_str)
            .filter(|key| !EVENT_IDENTITY_MEMBERS.contains(key))
            .collect();
        let expected: BTreeSet<&str> = managed.iter().copied().collect();
        assert_eq!(own, expected, "{event_type}");
    }
}

// ---------------------------------------------------------------------------
// What a stream keeps for items that reopen
// ---------------------------------------------------------------------------

/// `chunk` belonging to the first part of the message item keyed `key`,
/// named by `id` when it has one.
fn of_message(mut chunk: ChatChunk, id: Option<&str>, key: MessageItemKey) -> ChatChunk {
    let mut envelope = ResponsesEnvelope::default();
    envelope.message_item_id = id.map(str::to_owned);
    envelope.message_part = Some((key, 0));
    chunk.upstream_meta = Some(
        UpstreamMeta::from_responses_envelope(envelope)
            .with_wire_dialect(IngressDialect::Responses),
    );
    chunk
}

fn text_of(id: &str) -> ChatChunk {
    let key = MessageItemKey::Id(id.to_owned());
    of_message(text("a", Vec::new()), Some(id), key)
}

/// Refusal text that names no message item, as the egress marks it.
fn unplaced_refusal() -> ChatChunk {
    let delta = ChunkDelta {
        refusal: Some("b".into()),
        ..Default::default()
    };
    let key = MessageItemKey::Ordinal(u32::MAX);
    of_message(chunk(delta, Vec::new()), None, key)
}

fn reasoning_of(id: &str) -> ChatChunk {
    let detail = ReasoningDetail {
        kind: ReasoningDetailKind::Summary,
        id: Some(id.to_owned()),
        format: Some("openai-responses-v1".into()),
        index: Some(0),
        payload: json!({"text": "c"}),
    };
    let delta = ChunkDelta {
        reasoning_details: vec![detail],
        ..Default::default()
    };
    chunk(delta, Vec::new())
}

/// The printed size of a stream's state after `rounds` of the two `chunks`,
/// each reopening its item. The state prints every id it keeps.
fn kept_after(rounds: usize, chunks: [&ChatChunk; 2]) -> usize {
    let mut state = ResponsesStreamState::default();
    for chunk in std::iter::repeat_n(chunks, rounds).flatten() {
        let _ = render_chunk_declared(chunk.clone(), &mut state, &mut ResponseEdits::default())
            .expect("render_chunk");
    }
    format!("{state:?}").len()
}

#[test]
fn an_item_that_reopens_does_not_keep_its_id_again() {
    const ID_BYTES: usize = 10_000;
    let first = text_of(&"m".repeat(ID_BYTES));
    let second = text_of(&"n".repeat(ID_BYTES));
    let thought = reasoning_of(&"r".repeat(ID_BYTES));
    let other_thought = reasoning_of(&"s".repeat(ID_BYTES));
    let rows = [
        ("two message items", [&first, &second]),
        (
            "a message item and refusal text of none",
            [&first, &unplaced_refusal()],
        ),
        ("a reasoning item and a message item", [&thought, &first]),
        ("two reasoning items", [&thought, &other_thought]),
    ];
    for (row, chunks) in rows {
        // Act
        let opened_once = kept_after(1, chunks);
        let reopened = kept_after(20, chunks);

        // Assert
        assert!(opened_once > ID_BYTES, "{row}: the id is kept");
        let grown = reopened - opened_once;
        assert!(grown < ID_BYTES, "{row}: grew by {grown} bytes");
    }
}

#[test]
fn an_event_for_a_reopened_item_names_the_index_it_first_opened_at() {
    // Arrange
    let identity = json!({"type": "message", "id": "msg_1"});
    let event = json!({"type": NOTE, "output_index": 3, "item_id": "msg_1"});

    // Act
    let (events, _) = render(vec![
        carrier(vec![added(3, identity)]),
        text_of("msg_1"),
        text_of("msg_2"),
        text_of("msg_1"),
        carrier(vec![unknown(event)]),
    ]);

    // Assert
    let notes = payloads(&events, NOTE);
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["output_index"], 0);
}
