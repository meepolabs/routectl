//! A refused Responses stream emits its text for every client and marks its
//! terminal chunk refused, on the lane that carries unknown events to the
//! client and on the lane that drops them, and whether the refusal reaches the parser as events or only in the
//! terminal body. The mark rides the chunk's transport carrier, beside the
//! metadata already there, and is never serialized.

use routectl_core::{
    ChatChunk, MessageItemKey, RequestObservation, RequestProvenance, UpstreamMeta,
};
use serde_json::{Value, json};

use super::carriage::{MAX_LOOKS, MAX_REMEMBERED_WHOLES, WORK};
use super::{MAX_OUTPUT_BLOCKS, ResponsesStreamState};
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

/// Every client gets the refusal text once, whichever events carry it.
#[test]
fn refusal_text_is_emitted_once_for_every_client_from_each_source() {
    let part = json!([{"type": "refusal", "refusal": "no"}]);
    let message = json!({"type": "message", "id": "msg_1", "role": "assistant", "content": part});
    let done = json!({"type": "response.refusal.done", "output_index": 0,
                      "content_index": 0, "refusal": "no"});
    let item_done =
        json!({"type": "response.output_item.done", "output_index": 0, "item": message});
    let empty_body = json!({"type": "response.completed", "response": {
        "id": "resp_1", "status": "completed", "model": "m", "output": []}});
    let body = completed(part.as_array().expect("parts"));
    // (name, events after the item opened)
    let rows = [
        ("delta", vec![refusal_delta(0, "no"), empty_body.clone()]),
        ("done event", vec![done, empty_body.clone()]),
        ("finished item", vec![item_done, empty_body]),
        ("terminal body", vec![body.clone()]),
        (
            "delta, then the body again",
            vec![refusal_delta(0, "no"), body],
        ),
    ];
    for (name, events) in rows {
        for provenance in [
            RequestProvenance::ResponsesIngress,
            RequestProvenance::OpenaiIngress,
            RequestProvenance::AnthropicIngress,
        ] {
            // Arrange
            let mut state = state(provenance);
            let events = [vec![message_added("msg_1")], events.clone()].concat();

            // Act
            let chunks = drive(&mut state, &events);

            // Assert
            assert_eq!(refusal_deltas(&chunks), ["no"], "{name}, {provenance:?}");
        }
    }
}

fn refusal_deltas(chunks: &[ChatChunk]) -> Vec<&str> {
    chunks
        .iter()
        .flat_map(|chunk| &chunk.choices)
        .filter_map(|choice| choice.delta.refusal.as_deref())
        .collect()
}

fn message_added(id: &str) -> Value {
    json!({"type": "response.output_item.added", "output_index": 0,
           "item": {"type": "message", "id": id, "role": "assistant", "content": []}})
}

fn refusal_delta(part: usize, text: &str) -> Value {
    json!({"type": "response.refusal.delta", "output_index": 0,
           "content_index": part, "delta": text})
}

fn refusals(count: usize) -> Vec<Value> {
    (0..count)
        .map(|part| json!({"type": "refusal", "refusal": format!("no {part}")}))
        .collect()
}

/// However many refusal parts an item has, its chunks hold one copy of its
/// id and a short key each, and the chunks of one event hold one copy of the
/// response's id and model.
#[test]
fn refusal_parts_do_not_copy_their_items_id() {
    const PARTS: usize = 50;
    let id = "m".repeat(1000);
    let item = json!({"type": "message", "id": id, "content": refusals(PARTS)});
    let body = json!({"type": "response.completed", "response": {
        "id": "resp_1", "status": "completed", "model": "m", "output": [item.clone()]}});
    let deltas = (0..PARTS).map(|part| refusal_delta(part, "no"));
    let item_done = json!({"type": "response.output_item.done", "output_index": 0, "item": item});
    // (name, events, chunks naming the response)
    let rows = [
        (
            "deltas",
            std::iter::once(message_added(&id)).chain(deltas).collect(),
            PARTS,
        ),
        ("finished item", vec![message_added(&id), item_done], 1),
        (
            "terminal body of an opened item",
            vec![message_added(&id), body.clone()],
            1,
        ),
        ("terminal body alone", vec![body], 1),
    ];
    for (name, events, named) in rows {
        // Arrange
        let mut state = state(RequestProvenance::ResponsesIngress);
        state.response_id = "resp_1".into();
        state.model = "m".into();

        // Act
        let chunks = drive(&mut state, &events);

        // Assert
        let refusals: Vec<_> = chunks
            .iter()
            .filter(|chunk| !refusal_deltas(std::slice::from_ref(chunk)).is_empty())
            .collect();
        assert_eq!(refusals.len(), PARTS, "{name}");
        let ids = refusals.iter().filter(|chunk| !chunk.id.is_empty());
        assert_eq!(ids.count(), named, "{name}: response id");
        let models = refusals.iter().filter(|chunk| !chunk.model.is_empty());
        assert_eq!(models.count(), named, "{name}: model");
        let holding = refusals
            .iter()
            .filter(|chunk| format!("{chunk:?}").contains(&id));
        assert_eq!(holding.count(), 1, "{name}: item id");
        let keys: Vec<_> = refusals
            .iter()
            .filter_map(|chunk| chunk.upstream_meta.as_ref()?.responses_message_part())
            .collect();
        let expected: Vec<_> = (0..PARTS as u32)
            .map(|part| (MessageItemKey::Ordinal(0), part))
            .collect();
        assert_eq!(keys, expected.iter().collect::<Vec<_>>(), "{name}");
    }
}

/// A stream carries at most `MAX_OUTPUT_BLOCKS` refusal parts. Later parts
/// are left out, counted as one loss, with one log line that holds none of
/// their text, and a part already open still takes its own text.
#[test]
fn refusal_parts_past_the_cap_are_left_out_counted_and_logged_once() {
    let cap = MAX_OUTPUT_BLOCKS;
    let body = |count: usize| {
        vec![json!({"type": "response.completed", "response": {
            "id": "resp_1", "status": "completed", "model": "m",
            "output": [{"type": "message", "id": "msg_1", "content": refusals(count)}]}})]
    };
    let deltas = |count: usize| {
        let mut events = vec![message_added("msg_1")];
        events.extend((0..count).map(|part| refusal_delta(part, "no")));
        events.push(refusal_delta(0, " way"));
        events
    };
    let unopened = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|at| json!({"type": "response.refusal.delta", "content_index": at, "delta": "no"}))
            .collect()
    };
    let unnamed_parts: Vec<Value> = (0..cap)
        .map(|at| {
            json!({"type": "response.refusal.delta", "content_index": at,
                   "delta": format!("no {at}")})
        })
        .collect();
    let rows = [
        ("body at the cap", body(cap), cap, 0),
        ("body past the cap", body(cap + 3), cap, 1),
        ("deltas at the cap", deltas(cap), cap + 1, 0),
        ("deltas past the cap", deltas(cap + 3), cap + 1, 1),
        ("parts of no open item at the cap", unopened(cap), cap, 0),
        (
            "parts of no open item at the cap, repeated by the body",
            [unnamed_parts, body(cap)].concat(),
            cap,
            0,
        ),
        (
            "parts of no open item past the cap",
            unopened(cap + 3),
            cap,
            1,
        ),
    ];
    for (name, events, sent, logged) in rows {
        // Arrange
        let slot = RequestObservation::new();
        let mut state = ResponsesStreamState::new(
            AuthKind::ApiKey,
            RequestProvenance::ResponsesIngress,
            Some(slot.clone()),
            &[],
            None,
        );
        let mut chunks = Vec::new();

        // Act
        let log = routectl_testkit::capture_events(|| chunks = drive(&mut state, &events));

        // Assert
        assert_eq!(refusal_deltas(&chunks).len(), sent, "{name}");
        let warned: Vec<_> = log
            .iter()
            .filter(|event| event.level == tracing::Level::WARN)
            .collect();
        assert_eq!(warned.len(), logged, "{name}: {warned:?}");
        let counted = slot.snapshot().translation_drops;
        assert_eq!(usize::try_from(counted), Ok(logged), "{name}: counted");
        for event in warned {
            assert!(
                event.message.contains("refusal part beyond cap"),
                "{name}: {event:?}"
            );
            assert_eq!(
                event.fields,
                [("cap".to_owned(), cap.to_string())],
                "{name}"
            );
        }
    }
}

/// However many texts contradict each other on one part, each is emitted. The
/// part remembers a bounded number of them, so a copy of a later one may be
/// emitted again and is never lost.
#[test]
fn every_contradicting_text_is_emitted_and_the_first_ones_are_remembered() {
    // Arrange
    let done = |at: usize| {
        json!({"type": "response.refusal.done", "output_index": 0,
               "content_index": 0, "refusal": format!("no {at}.")})
    };
    let mut state = state(RequestProvenance::ResponsesIngress);
    let distinct = 2 * MAX_REMEMBERED_WHOLES;
    let mut events = vec![message_added("msg_1")];
    events.extend((0..distinct).chain(0..distinct).map(done));

    // Act
    let chunks = drive(&mut state, &events);

    // Assert
    let expected: Vec<_> = (0..distinct)
        .chain(MAX_REMEMBERED_WHOLES..distinct)
        .map(|at| format!("no {at}."))
        .collect();
    assert_eq!(refusal_deltas(&chunks), expected);
}

/// A whole text that repeats the deltas after an earlier whole text makes no
/// refusal chunk, not even an empty one.
#[test]
fn a_repeat_of_the_deltas_after_a_done_event_emits_nothing() {
    // Arrange
    let done = |text: &str| {
        json!({"type": "response.refusal.done", "output_index": 0,
               "content_index": 0, "refusal": text})
    };
    let mut state = state(RequestProvenance::ResponsesIngress);
    let events = [
        message_added("msg_1"),
        done("no"),
        refusal_delta(0, "ne"),
        refusal_delta(0, "ver"),
        done("never"),
    ];

    // Act
    let chunks = drive(&mut state, &events);

    // Assert
    assert_eq!(refusal_deltas(&chunks), ["no", "ne", "ver"]);
}

fn at(index: usize, mut event: Value) -> Value {
    event["output_index"] = json!(index);
    event
}

/// `event` without the indexes and the id that place it.
fn unplaced(mut event: Value) -> Value {
    for member in ["output_index", "content_index", "item_id"] {
        event.as_object_mut().expect("an event").remove(member);
    }
    event
}

fn refusal_done(part: usize, text: &str) -> Value {
    json!({"type": "response.refusal.done", "output_index": 0,
           "content_index": part, "refusal": text})
}

/// A finished item that names no message, whose parts are `texts`.
fn unplaced_item_done(texts: &[&str]) -> Value {
    let item = json!({"type": "message", "content": refusal_content(texts)});
    json!({"type": "response.output_item.done", "item": item})
}

fn refusal_content(texts: &[&str]) -> Vec<Value> {
    texts
        .iter()
        .map(|text| json!({"type": "refusal", "refusal": text}))
        .collect()
}

/// A terminal event whose messages are `(id, refusal texts)`.
fn body_of(messages: &[(&str, &[&str])]) -> Value {
    let output: Vec<_> = messages
        .iter()
        .map(|(id, texts)| json!({"type": "message", "id": id, "content": refusal_content(texts)}))
        .collect();
    json!({"type": "response.completed", "response": {"output": output}})
}

fn work_of(events: &[Value]) -> usize {
    let mut state = state(RequestProvenance::OpenaiIngress);
    let before = WORK.get();
    drive(&mut state, events);
    WORK.get() - before
}

/// The work of settling refusals grows with what the upstream sends, not with
/// that times what it sent before: a stream twice as long, in the events it
/// repeats and in what they are compared with, costs about twice as much.
#[test]
fn work_grows_with_the_stream_and_not_with_what_is_remembered() {
    let times = |count: usize, event: &Value| vec![event.clone(); count];
    let opened = |count: usize, place: fn(usize) -> usize| -> Vec<Value> {
        (0..count)
            .map(|message| at(place(message), message_added(&format!("msg_{message}"))))
            .collect()
    };
    let unopened = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|item| at(item, refusal_done(0, &format!("no {item}"))))
            .collect()
    };
    let last = |count: usize| format!("no {}", count - 1);
    let texts = |count: usize| -> Vec<String> {
        (0..count).rev().map(|item| format!("no {item}")).collect()
    };
    let small_body = body_of(&[("msg_other", &["no"])]);
    let empty_body = body_of(&[]);
    let long = |count: usize| "m".repeat(256 * count);
    type Stream<'a> = Box<dyn Fn(usize) -> Vec<Value> + 'a>;
    let rows: Vec<(&str, Stream<'_>)> = vec![
        (
            "a finished item's parts against parts of no message",
            Box::new(|n| {
                let part = last(n);
                [unopened(n), vec![unplaced_item_done(&vec![&*part; n])]].concat()
            }),
        ),
        (
            "done events against parts of no message",
            Box::new(|n| {
                let done = unplaced(refusal_done(0, &last(n)));
                [unopened(n), times(n, &done)].concat()
            }),
        ),
        (
            "a message's parts that each repeat a part of no message",
            Box::new(|n| {
                let texts = texts(n);
                let texts: Vec<_> = texts.iter().map(String::as_str).collect();
                [unopened(n), vec![body_of(&[("msg_1", &texts)])]].concat()
            }),
        ),
        (
            "done events against same-text parts at another place",
            Box::new(|n| {
                let same = (0..n).map(|item| at(item, refusal_done(0, "no")));
                let mut events: Vec<_> = same.collect();
                events.push(at(n, refusal_done(1, "no")));
                let mut done = refusal_done(1, "no");
                done.as_object_mut()
                    .expect("an event")
                    .remove("output_index");
                events.extend(times(n, &done));
                events
            }),
        ),
        (
            "empty terminal bodies against messages at one reused index",
            Box::new(|n| [opened(n, |_| 0), times(n, &empty_body)].concat()),
        ),
        (
            "small terminal bodies against messages at one reused index",
            Box::new(|n| [opened(n, |_| 0), times(n, &small_body)].concat()),
        ),
        (
            "small terminal bodies against messages at their own index",
            Box::new(|n| [opened(n, |message| message), times(n, &small_body)].concat()),
        ),
        (
            "a body's messages against messages with the same text",
            Box::new(|n| {
                let mut events = opened(n, |message| message);
                events.extend((0..n).map(|message| at(message, refusal_delta(0, "no"))));
                events.push(body_of(&vec![("", &["no"][..]); n + 1]));
                events
            }),
        ),
        (
            "empty terminal bodies against a long text begun before its message",
            Box::new(|n| {
                let mut events = vec![refusal_delta(0, "no"), message_added("msg_1")];
                events.push(refusal_delta(0, &long(n)));
                events.extend(times(n, &empty_body));
                events
            }),
        ),
        (
            "small terminal bodies against messages whose texts began before them",
            Box::new(|n| {
                let begun = (0..n).flat_map(|message| {
                    [
                        refusal_delta(0, "no "),
                        message_added(&format!("msg_{message}")),
                        refusal_delta(0, "way"),
                    ]
                    .map(|event| at(message, event))
                });
                begun.chain(times(n, &small_body)).collect()
            }),
        ),
        (
            "deltas of an open message with a long id",
            Box::new(|n| {
                let delta = refusal_delta(0, "no");
                [vec![message_added(&long(n))], times(n, &delta)].concat()
            }),
        ),
        (
            "deltas that alternate between two messages with long ids",
            Box::new(|n| {
                let two = [
                    message_added(&long(n)),
                    at(1, message_added(&format!("{}b", long(n)))),
                ];
                let deltas = (0..n).map(|event| at(event % 2, refusal_delta(0, "no")));
                two.into_iter().chain(deltas).collect()
            }),
        ),
        (
            "repeats of a closed message with a long id",
            Box::new(|n| {
                let closed = json!({"type": "response.output_item.done", "output_index": 0});
                let done = times(n, &refusal_done(0, "no"));
                [vec![message_added(&long(n)), closed], done].concat()
            }),
        ),
    ];
    let mut failures = Vec::new();
    for (name, stream) in rows {
        // Act
        let [work, doubled] = [256, 512].map(|size| work_of(&stream(size)));

        // Assert
        assert!(work > 0, "{name}: the work is counted");
        if doubled >= 3 * work {
            failures.push(format!("{name}: {work}, then {doubled}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Two texts with one FNV-1a digest.
const SAME_DIGEST: [&str; 2] = ["8yn0iYCKYHlIj4-BwPqk", "GReLUrM4wMqfg9yzV3KQ"];

/// Ids and texts are the same only when they are equal, not when their digests
/// are.
#[test]
fn ids_and_texts_that_share_a_digest_stay_apart() {
    let [one, other] = SAME_DIGEST;
    let by_id = |id: &str, text: &str| {
        let mut event = unplaced(refusal_done(0, text));
        event["item_id"] = json!(id);
        event
    };
    // (name, events, refusal deltas)
    let rows = [
        (
            "a repeat by id, beside a message whose id shares its digest",
            vec![
                message_added(one),
                at(1, message_added(other)),
                refusal_done(0, "no"),
                by_id(one, "no"),
            ],
            vec!["no"],
        ),
        (
            "a message by id, whose id shares the digest of one that said the same",
            vec![
                message_added(one),
                at(1, message_added(other)),
                refusal_done(0, "no"),
                by_id(other, "no"),
            ],
            vec!["no", "no"],
        ),
        (
            "an unknown id that shares the digest of a message with the same text",
            vec![
                message_added(one),
                refusal_done(0, "no"),
                by_id(other, "no"),
            ],
            vec!["no", "no"],
        ),
        (
            "a body whose first text shares the digest of the one its second repeats",
            vec![
                message_added("msg_1"),
                refusal_done(0, one),
                body_of(&[("msg_a", &[other]), ("msg_b", &[one])]),
            ],
            vec![one, other],
        ),
        (
            "a text of no message that shares the digest of an earlier one",
            vec![
                at(0, refusal_done(0, one)),
                unplaced(refusal_done(0, other)),
            ],
            vec![one, other],
        ),
    ];
    let mut failures = Vec::new();
    for (name, events, expected) in rows {
        // Arrange
        let mut state = state(RequestProvenance::ResponsesIngress);

        // Act
        let chunks = drive(&mut state, &events);

        // Assert
        let shown = refusal_deltas(&chunks);
        if shown != expected {
            failures.push(format!("{name}: {shown:?}, want {expected:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Once a stream has compared as much as it may, a repeat that has to be
/// searched for is shown again and new text is shown as before. A repeat its
/// message names is still left out.
#[test]
fn text_past_the_comparison_bound_is_shown() {
    // Arrange: every done event is compared with each part of the same text.
    const SAME: usize = 64;
    let mut state = state(RequestProvenance::ResponsesIngress);
    let mut events = vec![at(SAME, message_added("msg_1"))];
    events.extend((0..SAME).map(|item| at(item, refusal_done(0, "no"))));
    events.extend([
        at(SAME + 1, refusal_done(1, "no")),
        at(SAME, refusal_done(0, "never")),
    ]);
    drive(&mut state, &events);
    let mut searched = refusal_done(1, "no");
    searched
        .as_object_mut()
        .expect("an event")
        .remove("output_index");
    let premise = drive(&mut state, std::slice::from_ref(&searched));
    assert_eq!(refusal_deltas(&premise), [""; 0], "premise: found in time");

    // Act
    let searches = vec![searched; MAX_LOOKS / SAME + 1];
    let repeated = drive(&mut state, &searches);
    let after = drive(
        &mut state,
        &[
            unplaced(refusal_done(0, "new")),
            at(SAME, refusal_done(0, "never")),
            body_of(&[("msg_x", &["no"]), ("msg_y", &["newer"])]),
        ],
    );

    // Assert
    assert_eq!(refusal_deltas(&repeated), ["no"], "shown again once");
    assert_eq!(refusal_deltas(&after), ["new", "no", "newer"]);
}

/// Texts that differ are told apart without a comparison of each with each: a
/// stream of many never reaches the bound, so every repeat is still found.
#[test]
fn a_repeat_is_found_among_many_different_texts() {
    // Arrange
    const TEXTS: usize = 512;
    let place = |item: usize| at(item, refusal_done(0, &format!("no {item}")));
    let repeat = |item: usize| unplaced(refusal_done(0, &format!("no {item}")));
    let mut state = state(RequestProvenance::ResponsesIngress);

    // Act
    let first = drive(&mut state, &(0..TEXTS).map(place).collect::<Vec<_>>());
    let again = drive(&mut state, &(0..TEXTS).map(repeat).collect::<Vec<_>>());

    // Assert
    assert_eq!(refusal_deltas(&first).len(), TEXTS);
    assert_eq!(refusal_deltas(&again), [""; 0]);
}

/// A stream that switches between messages with very long ids names each id
/// until it has copied as much as it may, and shows all of its text.
#[test]
fn a_switch_past_the_copy_bound_keeps_its_text_and_leaves_out_a_long_id() {
    // Arrange
    const SWITCHES: usize = 300;
    let long = |letter: &str| letter.repeat(1 << 16);
    let mut state = state(RequestProvenance::ResponsesIngress);
    let added = [message_added(&long("a")), at(1, message_added(&long("b")))];
    drive(&mut state, &added);
    let texts: Vec<_> = (0..SWITCHES).map(|event| format!("no {event}")).collect();
    let deltas: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(event, text)| at(event % 2, refusal_delta(0, text)))
        .collect();

    // Act
    let chunks = drive(&mut state, &deltas);

    // Assert
    assert_eq!(refusal_deltas(&chunks), texts);
    let named = |chunk: &ChatChunk| {
        let meta = chunk.upstream_meta.as_ref();
        meta.is_some_and(|meta| meta.responses_message_item_id().is_some())
    };
    assert!(named(&chunks[0]), "the first switch names its item");
    assert!(!named(&chunks[SWITCHES - 1]), "the last one does not");
}
