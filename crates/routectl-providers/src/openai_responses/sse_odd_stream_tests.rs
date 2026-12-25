//! Streams that hold content the parser cannot place, or a done event of
//! another call: each is logged once per reply and noted once per request,
//! and the reply stays what it is without the note. A stream whose own
//! events do not prove such a case leaves no record.

use std::collections::BTreeSet;

use futures::StreamExt;
use routectl_core::Provider;
use routectl_testkit::{CapturedEvent, capture_events, with_capture};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::openai_responses::failed_event_tests::serve_raw;
use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use crate::openai_responses::{LANE, OpenAiResponsesConfig};

const LATE: &str = "late_content_never_opened";
const UNPLACED: &str = "text_delta_without_open_item";
const OTHER_CALL: &str = "done_event_names_other_call";

const ITEM_DONE: &str = "response.output_item.done";
const ARGS_DONE: &str = "response.function_call_arguments.done";
const TEXT_DELTA: &str = "response.output_text.delta";
const COMPLETED: &str = "response.completed";
const INCOMPLETE: &str = "response.incomplete";

/// Every text, argument, name and id of the fixtures holds this.
const PRIVATE: &str = "zq7";
const MODEL: &str = "requested-model";

const CLIENTS: [RequestProvenance; 4] = [
    RequestProvenance::Library,
    RequestProvenance::AnthropicIngress,
    RequestProvenance::OpenaiIngress,
    RequestProvenance::ResponsesIngress,
];

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn call(id: &str) -> Value {
    json!({"type": "function_call", "id": format!("fc-{PRIVATE}-{id}"),
           "call_id": format!("call-{PRIVATE}-{id}"), "name": format!("tool_{PRIVATE}"),
           "arguments": format!("{{\"q\":\"{PRIVATE}-{id}\"}}")})
}

fn message(id: &str, text: &str) -> Value {
    json!({"type": "message", "id": format!("msg-{PRIVATE}-{id}"), "role": "assistant",
           "content": [{"type": "output_text", "text": text}]})
}

fn said(id: &str) -> Value {
    message(id, &format!("text {PRIVATE} {id}"))
}

fn refusing(id: &str) -> Value {
    let mut item = said(id);
    item["content"] = json!([{"type": "refusal", "refusal": format!("no {PRIVATE}")}]);
    item
}

fn thought() -> Value {
    json!({"type": "reasoning", "id": format!("rs-{PRIVATE}"),
           "summary": [{"type": "summary_text", "text": format!("why {PRIVATE}")}]})
}

fn unmodeled() -> Value {
    json!({"type": "custom_tool_call", "id": format!("ctc-{PRIVATE}"),
           "call_id": format!("custom-{PRIVATE}"), "name": "exec",
           "input": format!("in {PRIVATE}")})
}

/// `item` with `key` set to `value`, or without it for a null.
fn with(mut item: Value, key: &str, value: Value) -> Value {
    if value.is_null() {
        item.as_object_mut().expect("object").remove(key);
    } else {
        item[key] = value;
    }
    item
}

fn added(index: u32, item: &Value) -> Value {
    let mut opened = item.clone();
    for (key, empty) in [
        ("arguments", json!("")),
        ("content", json!([])),
        ("summary", json!([])),
        ("input", json!("")),
    ] {
        if opened.get(key).is_some() {
            opened[key] = empty;
        }
    }
    json!({"type": "response.output_item.added", "output_index": index, "item": opened})
}

fn done(index: u32, item: &Value) -> Value {
    json!({"type": ITEM_DONE, "output_index": index, "item": item})
}

fn delta(index: u32, text: &str) -> Value {
    json!({"type": TEXT_DELTA, "output_index": index, "content_index": 0, "delta": text})
}

fn words(index: u32) -> Value {
    delta(index, &format!("text {PRIVATE}"))
}

fn args_done(index: u32, call_id: Option<&str>) -> Value {
    let event = json!({"type": ARGS_DONE, "output_index": index,
                       "item_id": format!("fc-{PRIVATE}-new"),
                       "arguments": format!("{{\"q\":\"{PRIVATE}\"}}")});
    match call_id {
        Some(id) => with(event, "call_id", json!(format!("call-{PRIVATE}-{id}"))),
        None => event,
    }
}

fn ending(kind: &str, output: &[Value]) -> Value {
    let status = kind.trim_start_matches("response.");
    json!({"type": kind, "response": {"id": "r", "model": "m", "status": status,
                                      "output": output}})
}

fn whole(output: &[Value]) -> Value {
    ending(COMPLETED, output)
}

/// A streamed message at `index`, whole.
fn streamed_message(index: u32) -> Vec<Value> {
    vec![
        added(index, &said("a")),
        words(index),
        done(index, &said("a")),
    ]
}

/// A streamed call at `index`, whole.
fn streamed_call(index: u32) -> Vec<Value> {
    vec![added(index, &call("a")), done(index, &call("a"))]
}

// ---------------------------------------------------------------------------
// What a stream leaves behind
// ---------------------------------------------------------------------------

/// One WARN of the three kinds: its event name and the upstream event type.
type Warned = (String, String);

#[derive(Debug, PartialEq, Eq)]
struct Record {
    warned: Vec<Warned>,
    lost: BTreeSet<(&'static str, &'static str)>,
    odd: BTreeSet<(&'static str, &'static str)>,
}

impl Record {
    fn of(kinds: &[(&'static str, &str)]) -> Self {
        let noted = |is_loss: bool| {
            kinds
                .iter()
                .filter(|(kind, _)| (*kind != OTHER_CALL) == is_loss)
                .map(|(kind, _)| (LANE, *kind))
                .collect()
        };
        Self {
            warned: kinds
                .iter()
                .map(|(kind, event)| ((*kind).to_owned(), (*event).to_owned()))
                .collect(),
            lost: noted(true),
            odd: noted(false),
        }
    }
}

fn odd_warns(logs: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    logs.iter()
        .filter(|log| {
            log.level == tracing::Level::WARN
                && [LATE, UNPLACED, OTHER_CALL].contains(&log.field("event").unwrap_or_default())
        })
        .collect()
}

fn warned(logs: &[CapturedEvent]) -> Vec<Warned> {
    let field = |log: &CapturedEvent, name| log.field(name).unwrap_or_default().to_owned();
    odd_warns(logs)
        .into_iter()
        .map(|log| (field(log, "event"), field(log, "event_type")))
        .collect()
}

/// The chunks of `events` up to the first error or the end of the stream,
/// what they left on `slot`, and every log line.
fn serve(
    provenance: RequestProvenance,
    slot: &RequestObservation,
    events: &[Value],
) -> (Vec<ChatChunk>, Record, Vec<CapturedEvent>) {
    let mut chunks = Vec::new();
    let logs = capture_events(|| {
        let mut state =
            ResponsesStreamState::new(AuthKind::ApiKey, provenance, Some(slot.clone()), &[], None);
        state.requested_model = MODEL.to_owned();
        for event in events {
            let event = parse_data_line("p", &event.to_string()).expect("event parse");
            match state.parse_event("p", event) {
                Ok(more) => chunks.extend(more),
                Err(_) => break,
            }
        }
        state.report_stream_end("p");
    });
    let snapshot = slot.snapshot();
    assert_eq!(
        snapshot.translation_drops,
        snapshot.translation_drop_kinds.len() as u64
    );
    // An unmodeled item a client cannot take has a record of its own.
    let mut lost = snapshot.translation_drop_kinds;
    lost.remove(&(LANE, "output_item_unrepresentable"));
    let record = Record {
        warned: warned(&logs),
        lost,
        odd: snapshot.odd_event_kinds,
    };
    (chunks, record, logs)
}

fn record(provenance: RequestProvenance, events: &[Value]) -> Record {
    serve(provenance, &RequestObservation::new(), events).1
}

fn joined(parts: &[&[Value]]) -> Vec<Value> {
    parts.concat()
}

// ---------------------------------------------------------------------------
// Each case is recorded, once
// ---------------------------------------------------------------------------

/// A stream with an odd event in it and what it leaves behind: `before`, the
/// odd events `times` over, `after`.
struct Odd {
    name: &'static str,
    before: Vec<Value>,
    odd: Vec<Value>,
    after: Vec<Value>,
    left: Vec<(&'static str, &'static str)>,
}

impl Odd {
    fn events(&self, times: usize) -> Vec<Value> {
        let odd = vec![self.odd.as_slice(); times].concat();
        joined(&[&self.before, &odd, &self.after])
    }
}

fn odd_streams() -> Vec<Odd> {
    let only_late = |name, odd, after, event| Odd {
        name,
        before: streamed_message(0),
        odd,
        after: vec![after],
        left: vec![(LATE, event)],
    };
    let unplaced = |name, before: Vec<Value>, odd| Odd {
        name,
        before,
        odd: vec![odd],
        after: vec![whole(&[])],
        left: vec![(UNPLACED, TEXT_DELTA)],
    };
    let other_call = |name, odd, event| Odd {
        name,
        before: vec![added(0, &call("a"))],
        odd: vec![odd],
        after: vec![whole(&[])],
        left: vec![(OTHER_CALL, event)],
    };
    vec![
        only_late(
            "a call only in its done event",
            vec![done(1, &call("b"))],
            whole(&[]),
            ITEM_DONE,
        ),
        only_late(
            "calls in their done events and the body",
            vec![done(1, &call("b")), done(2, &call("c"))],
            whole(&[said("a"), call("b"), call("c")]),
            ITEM_DONE,
        ),
        only_late(
            "a second message only in its done event",
            vec![done(1, &said("b"))],
            whole(&[]),
            ITEM_DONE,
        ),
        only_late(
            "calls only in the completed body",
            vec![],
            whole(&[said("a"), call("b"), call("c")]),
            COMPLETED,
        ),
        only_late(
            "a call only in the incomplete body",
            vec![],
            ending(INCOMPLETE, &[said("a"), call("b")]),
            INCOMPLETE,
        ),
        Odd {
            name: "a reply that is only a late text",
            before: vec![],
            odd: vec![],
            after: vec![whole(&[said("a")])],
            left: vec![(LATE, COMPLETED)],
        },
        unplaced("text at an unknown index", streamed_message(0), words(4)),
        unplaced(
            "text after its message closed",
            streamed_message(0),
            words(0),
        ),
        unplaced(
            "text at a call's index",
            vec![added(0, &call("a"))],
            words(0),
        ),
        unplaced(
            "text at a reasoning item's index",
            vec![added(0, &thought())],
            words(0),
        ),
        unplaced(
            "text without an index",
            vec![added(0, &said("a"))],
            with(words(0), "output_index", Value::Null),
        ),
        other_call(
            "an item done event of another call",
            done(0, &call("b")),
            ITEM_DONE,
        ),
        other_call(
            "an arguments done event of another call",
            args_done(0, Some("b")),
            ARGS_DONE,
        ),
    ]
}

#[test]
fn each_odd_event_is_recorded_once_however_often_it_occurs() {
    for row in odd_streams() {
        for times in [1, 3] {
            for client in CLIENTS {
                assert_eq!(
                    record(client, &row.events(times)),
                    Record::of(&row.left),
                    "{}, {times} times, {client:?}",
                    row.name
                );
            }
        }
    }
}

#[test]
fn the_kinds_of_one_reply_are_recorded_side_by_side() {
    // Arrange
    let events = [
        added(0, &call("a")),
        words(7),
        done(0, &call("b")),
        done(3, &call("c")),
        done(4, &call("d")),
        whole(&[]),
    ];

    // Act
    let got = record(RequestProvenance::OpenaiIngress, &events);

    // Assert
    let left = [
        (UNPLACED, TEXT_DELTA),
        (OTHER_CALL, ITEM_DONE),
        (LATE, ITEM_DONE),
    ];
    assert_eq!(got, Record::of(&left));
}

#[test]
fn a_later_reply_of_the_same_request_logs_again_and_counts_no_more() {
    for row in odd_streams() {
        // Arrange
        let slot = RequestObservation::new();
        let client = RequestProvenance::OpenaiIngress;
        serve(client, &slot, &row.events(1));

        // Act
        let (_, second, _) = serve(client, &slot, &row.events(1));

        // Assert
        assert_eq!(second, Record::of(&row.left), "{}", row.name);
    }
}

/// Text whose deltas were not placed is one loss, although the closing
/// events hold it too; a call beside it is another.
#[test]
fn unplaced_text_that_a_closing_event_repeats_is_one_kind() {
    let unplaced = (UNPLACED, TEXT_DELTA);
    let never_opened = |end| {
        let (one, two) = (said("a"), said("b"));
        vec![
            words(0),
            words(0),
            done(0, &one),
            words(1),
            done(1, &two),
            ending(end, &[one, two]),
        ]
    };
    let rows = [
        ("no item opens", never_opened(COMPLETED), vec![unplaced]),
        (
            "no item opens, incomplete",
            never_opened(INCOMPLETE),
            vec![unplaced],
        ),
        (
            "a call beside the text",
            vec![words(0), whole(&[said("a"), call("b")])],
            vec![unplaced, (LATE, COMPLETED)],
        ),
    ];
    for (name, events, left) in rows {
        for client in CLIENTS {
            assert_eq!(
                record(client, &events),
                Record::of(&left),
                "{name}, {client:?}"
            );
        }
    }
}

/// A recorded stream of five parallel calls, which its body lists again.
fn recorded_stream() -> Vec<Value> {
    include_str!("../../tests/fixtures/openai_responses/args_done_only_parallel_calls.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).expect("fixture line"))
        .collect()
}

#[test]
fn a_recorded_stream_leaves_no_record_until_its_body_lists_one_more_call() {
    let mut events = recorded_stream();
    let client = RequestProvenance::AnthropicIngress;

    let ordinary = record(client, &events);
    let output = &mut events.last_mut().expect("a terminal event")["response"]["output"];
    output.as_array_mut().expect("output").push(call("b"));
    let one_more = record(client, &events);

    assert_eq!(ordinary, Record::of(&[]));
    assert_eq!(one_more, Record::of(&[(LATE, COMPLETED)]));
}

// ---------------------------------------------------------------------------
// What stays silent, each beside the nearest stream that does not
// ---------------------------------------------------------------------------

struct Pair {
    name: &'static str,
    silent: Vec<Value>,
    control: Vec<Value>,
    left: (&'static str, &'static str),
}

/// The streams about the final body and the items it repeats.
fn body_pairs() -> Vec<Pair> {
    let both = joined(&[&streamed_message(0), &streamed_call(1)]);
    let renamed = |from: &str, to: &str| {
        let item = with(call(from), "call_id", json!(format!("call-{PRIVATE}-{to}")));
        with(item, "id", json!(format!("fc-{PRIVATE}-{to}")))
    };
    let nameless = |id| with(call(id), "call_id", Value::Null);
    let ends = |start: &[Value], output: &[Value]| joined(&[start, &[whole(output)]]);
    vec![
        Pair {
            name: "a final body that repeats streamed items",
            silent: ends(&both, &[said("a"), call("a")]),
            control: ends(&both, &[said("a"), call("a"), call("b")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "an empty final output",
            silent: ends(&both, &[]),
            control: joined(&[&both, &[done(2, &call("b")), whole(&[])]]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "every id changed in the body",
            silent: ends(&both, &[said("x"), renamed("a", "x")]),
            control: ends(&both, &[said("x"), renamed("a", "x"), renamed("b", "y")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "a message id changed in the body",
            silent: ends(&streamed_message(0), &[said("x")]),
            control: ends(&streamed_message(0), &[said("x"), said("y")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "a call id missing in the body",
            silent: ends(&streamed_call(0), &[call("a"), nameless("a")]),
            control: ends(&streamed_message(0), &[said("a"), nameless("a")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "a call id missing where the call opened",
            silent: ends(&[added(0, &nameless("a"))], &[call("a")]),
            control: ends(&[added(0, &nameless("a"))], &[call("a"), call("b")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "one call listed twice",
            silent: ends(&streamed_call(0), &[call("a"), call("a")]),
            control: ends(&streamed_call(0), &[call("a"), call("b")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "an item opened without its type",
            silent: ends(
                &[added(0, &with(call("a"), "type", Value::Null))],
                &[call("a")],
            ),
            control: ends(&[added(0, &unmodeled())], &[call("a")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "an item opened without an index",
            silent: ends(
                &[with(added(0, &call("a")), "output_index", Value::Null)],
                &[call("a")],
            ),
            control: ends(&[], &[call("a")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "an unmodeled item",
            silent: ends(
                &[added(0, &unmodeled()), done(0, &unmodeled())],
                &[unmodeled()],
            ),
            control: ends(
                &[added(0, &unmodeled()), done(0, &unmodeled())],
                &[unmodeled(), call("a")],
            ),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "a refusal only in the body",
            silent: ends(&[], &[refusing("a")]),
            control: ends(&[], &[said("a")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "an incomplete reply that repeats its items",
            silent: joined(&[&both, &[ending(INCOMPLETE, &[said("a"), call("a")])]]),
            control: joined(&[&both, &[ending(INCOMPLETE, &[said("a"), said("b")])]]),
            left: (LATE, INCOMPLETE),
        },
        Pair {
            name: "a message with only a refusal in its done event",
            silent: ends(&[done(0, &refusing("a"))], &[refusing("a")]),
            control: ends(&[done(0, &refusing("a")), done(1, &said("b"))], &[]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "a message with empty text",
            silent: ends(&[done(0, &message("a", ""))], &[message("a", "")]),
            control: ends(&[done(0, &message("a", " "))], &[message("a", " ")]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "a message without content",
            silent: ends(&[], &[with(said("a"), "content", Value::Null)]),
            control: ends(&[], &[with(said("a"), "id", Value::Null)]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "reasoning only at the end",
            silent: ends(&[done(0, &thought())], &[thought()]),
            control: ends(&[done(0, &thought())], &[thought(), said("a")]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "a call only in the body of a reply that failed",
            silent: vec![ending("response.failed", &[call("a")])],
            control: vec![done(0, &call("a")), ending("response.failed", &[])],
            left: (LATE, ITEM_DONE),
        },
    ]
}

/// The streams about done events and text deltas.
fn event_pairs() -> Vec<Pair> {
    let opened = added(0, &call("a"));
    let unindexed = with(done(0, &call("b")), "output_index", Value::Null);
    let ends = |events: &[Value]| joined(&[events, &[whole(&[])]]);
    vec![
        Pair {
            name: "a done event at another index than its item",
            silent: ends(&[opened.clone(), done(3, &call("a"))]),
            control: ends(&[opened.clone(), done(3, &call("a")), done(4, &call("b"))]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "one call finished twice, at two indexes",
            silent: ends(&[opened.clone(), done(0, &call("a")), done(3, &call("a"))]),
            control: ends(&[opened.clone(), done(0, &call("a")), done(3, &call("b"))]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "one call finished twice, first without its call id",
            silent: ends(&[
                opened.clone(),
                done(0, &with(call("a"), "call_id", Value::Null)),
                done(3, &call("a")),
            ]),
            control: ends(&[
                opened.clone(),
                done(0, &call("a")),
                done(3, &call("b")),
                done(4, &with(call("a"), "call_id", Value::Null)),
            ]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "more finished calls than are remembered",
            silent: one_more_finished_than(MAX_OUTPUT_BLOCKS),
            control: one_more_finished_than(MAX_OUTPUT_BLOCKS - 1),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "a done event before its item opens",
            silent: ends(&[done(0, &call("a")), opened.clone()]),
            control: ends(&[done(0, &call("a"))]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "a done event after its item closed",
            silent: ends(&joined(&[&streamed_call(0), &[done(0, &call("a"))]])),
            control: ends(&joined(&[&streamed_call(0), &[done(1, &call("b"))]])),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "another call id at an index already closed",
            silent: ends(&joined(&[&streamed_call(0), &[done(0, &call("b"))]])),
            control: ends(&[opened.clone(), done(0, &call("b"))]),
            left: (OTHER_CALL, ITEM_DONE),
        },
        Pair {
            name: "another call id on a done event without an index",
            silent: ends(&joined(&[
                &streamed_call(0),
                std::slice::from_ref(&unindexed),
            ])),
            control: ends(&[unindexed]),
            left: (LATE, ITEM_DONE),
        },
        Pair {
            name: "another item id and name on a done event",
            silent: ends(&[
                opened.clone(),
                done(
                    0,
                    &with(with(call("a"), "id", json!("x")), "name", json!("y")),
                ),
            ]),
            control: ends(&[
                opened.clone(),
                done(0, &with(call("a"), "call_id", json!("x"))),
            ]),
            left: (OTHER_CALL, ITEM_DONE),
        },
        Pair {
            name: "a done event without a call id",
            silent: ends(&[
                opened.clone(),
                done(0, &with(call("a"), "call_id", Value::Null)),
            ]),
            control: ends(&[opened.clone(), done(0, &call("b"))]),
            left: (OTHER_CALL, ITEM_DONE),
        },
        Pair {
            name: "a done event with an empty call id",
            silent: ends(&[
                opened.clone(),
                done(0, &with(call("a"), "call_id", json!(""))),
            ]),
            control: ends(&[opened.clone(), done(0, &call("b"))]),
            left: (OTHER_CALL, ITEM_DONE),
        },
        Pair {
            name: "a call that opened without a call id",
            silent: ends(&[
                added(0, &with(call("a"), "call_id", Value::Null)),
                done(0, &call("a")),
            ]),
            control: ends(&[opened.clone(), done(0, &call("b"))]),
            left: (OTHER_CALL, ITEM_DONE),
        },
        Pair {
            name: "an arguments done event with only another item id",
            silent: ends(&[opened.clone(), args_done(0, None)]),
            control: ends(&[opened.clone(), args_done(0, Some("b"))]),
            left: (OTHER_CALL, ARGS_DONE),
        },
        Pair {
            name: "an arguments done event with its own call id",
            silent: ends(&[opened.clone(), args_done(0, Some("a"))]),
            control: ends(&[opened, args_done(0, Some("b"))]),
            left: (OTHER_CALL, ARGS_DONE),
        },
        Pair {
            name: "an empty text delta",
            silent: ends(&[delta(4, "")]),
            control: ends(&[delta(4, " ")]),
            left: (UNPLACED, TEXT_DELTA),
        },
        Pair {
            name: "text of an unmodeled item",
            silent: ends(&[added(0, &unmodeled()), words(0), done(0, &unmodeled())]),
            control: ends(&[added(0, &thought()), words(0), done(0, &thought())]),
            left: (UNPLACED, TEXT_DELTA),
        },
        Pair {
            name: "a body that repeats an item past the cap",
            silent: past_the_cap(1),
            control: joined(&[&past_the_cap(1), &[whole(&[said("a"), said("b")])]]),
            left: (LATE, COMPLETED),
        },
        Pair {
            name: "an item past the cap",
            silent: past_the_cap(1),
            control: past_the_cap(0),
            left: (UNPLACED, TEXT_DELTA),
        },
    ]
}

/// `opened` whole calls, then the done event of one that never opened.
fn one_more_finished_than(opened: usize) -> Vec<Value> {
    let count = u32::try_from(opened).expect("count");
    let own = |index: u32| call(&index.to_string());
    let mut events: Vec<Value> = (0..count)
        .flat_map(|index| [added(index, &own(index)), done(index, &own(index))])
        .collect();
    events.extend([done(count, &own(count)), whole(&[])]);
    events
}

/// Calls up to the cap, then `more` messages past it, then the text and done
/// event a message past it would have.
fn past_the_cap(more: u32) -> Vec<Value> {
    let cap = u32::try_from(MAX_OUTPUT_BLOCKS).expect("cap");
    let mut events: Vec<Value> = (0..cap).map(|index| added(index, &call("a"))).collect();
    events.extend((0..more).map(|_| added(cap, &said("a"))));
    events.extend([words(cap), done(cap, &said("a")), whole(&[said("a")])]);
    events
}

#[test]
fn a_stream_that_does_not_prove_a_case_leaves_no_record() {
    for pair in body_pairs().into_iter().chain(event_pairs()) {
        for client in CLIENTS {
            let row = format!("{}, {client:?}", pair.name);
            assert_eq!(record(client, &pair.silent), Record::of(&[]), "{row}");
            assert_eq!(
                record(client, &pair.control),
                Record::of(&[pair.left]),
                "control of: {row}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The reply and the log line
// ---------------------------------------------------------------------------

/// The chunks are those of the stream without its odd events, except where
/// a done event settles the open call.
#[test]
fn unplaced_content_adds_nothing_to_the_reply() {
    let is_removable = |row: &Odd| !row.odd.is_empty() && row.left[0].0 != OTHER_CALL;
    let rows: Vec<Odd> = odd_streams().into_iter().filter(is_removable).collect();
    assert_eq!(rows.len(), 8);
    for row in rows {
        for client in CLIENTS {
            let slot = RequestObservation::new();

            let (with_odd, ..) = serve(client, &slot, &row.events(2));
            let (without, ..) = serve(client, &slot, &row.events(0));

            assert_eq!(
                format!("{with_odd:?}"),
                format!("{without:?}"),
                "{}, {client:?}",
                row.name
            );
        }
    }
}

#[test]
fn no_log_line_holds_content_arguments_names_or_ids() {
    for row in odd_streams() {
        let slot = RequestObservation::new();
        let (_, got, logs) = serve(RequestProvenance::OpenaiIngress, &slot, &row.events(2));

        assert_eq!(got.warned.len(), 1, "{}: it is logged", row.name);
        let shown = format!("{logs:?}");
        assert!(!shown.contains(PRIVATE), "{}: {shown}", row.name);
    }
}

fn provider(base_url: &str) -> crate::openai_responses::OpenAiResponsesProvider {
    let mut cfg = OpenAiResponsesConfig::new("odd-streams", "literal:test");
    cfg.base_url = base_url.to_string();
    cfg.auth_kind = AuthKind::ApiKey;
    provider_with_scratch_jar(cfg)
}

async fn upstream(events: &[Value]) -> MockServer {
    let wire: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(wire),
        )
        .mount(&server)
        .await;
    server
}

fn request(slot: &RequestObservation) -> routectl_core::ChatRequest {
    let mut req: routectl_core::ChatRequest = serde_json::from_value(json!({
        "model": "asked\nfor", "messages": [{"role": "user", "content": "q"}]
    }))
    .expect("request");
    req.routectl_internal.observation = Some(slot.clone());
    req
}

#[tokio::test]
async fn the_warning_names_the_event_provider_model_and_event_type_alone() {
    for row in odd_streams() {
        // Arrange
        let server = upstream(&row.events(1)).await;
        let slot = RequestObservation::new();

        // Act
        let ((), logs) = with_capture(async {
            let stream = provider(&server.uri()).stream(request(&slot)).await;
            stream.expect("stream opens").collect::<Vec<_>>().await;
        })
        .await;

        // Assert
        let warns = odd_warns(&logs);
        let [warn] = warns[..] else {
            panic!("{}: one warning: {warns:?}", row.name);
        };
        let fields: Vec<(&str, &str)> = warn
            .fields
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let (kind, event_type) = row.left[0];
        assert_eq!(
            fields,
            [
                ("event", kind),
                ("provider", "odd-streams"),
                ("model", "asked?for"),
                ("event_type", event_type),
            ],
            "{}",
            row.name
        );
        assert_eq!(warn.target, "routectl_providers::openai_responses::sse");
    }
}

/// A whole reply is read from the closing events alone, so late content is
/// delivered and no event can contradict an open item.
#[tokio::test]
async fn a_whole_reply_delivers_late_content_and_leaves_no_record() {
    let stream = [
        added(0, &call("a")),
        words(5),
        done(0, &call("b")),
        done(1, &said("a")),
        whole(&[]),
    ];
    // Arrange
    let server = upstream(&stream).await;
    let slot = RequestObservation::new();

    // Act
    let (reply, logs) = with_capture(provider(&server.uri()).complete(request(&slot))).await;

    // Assert
    let reply = serde_json::to_string(&reply.expect("a reply").choices).expect("json");
    assert!(reply.contains(&format!("text {PRIVATE} a")), "{reply}");
    assert!(reply.contains(&format!("call-{PRIVATE}-b")), "{reply}");
    assert_eq!(warned(&logs), []);
    let snapshot = slot.snapshot();
    assert_eq!(snapshot.translation_drops, 0);
    assert_eq!(snapshot.odd_event_kinds, BTreeSet::new());
}

// ---------------------------------------------------------------------------
// However the upstream's stream ends
// ---------------------------------------------------------------------------

/// How an upstream's stream ends: what it sends last, and whether the
/// connection then breaks instead of closing.
struct Ending {
    name: &'static str,
    last: String,
    breaks: bool,
}

fn endings() -> Vec<Ending> {
    let line = |event: &Value| format!("data: {event}\n\n");
    let closes = |name, last| Ending {
        name,
        last,
        breaks: false,
    };
    let error = line(&json!({"type": "error", "code": "server_error", "message": "stopped"}));
    let bad_json = "data: {not json\n\n";
    vec![
        closes("completed", line(&whole(&[]))),
        closes("incomplete", line(&ending(INCOMPLETE, &[]))),
        closes("failed", line(&ending("response.failed", &[]))),
        closes("cancelled", line(&ending("response.cancelled", &[]))),
        closes(
            "completed without a body",
            line(&json!({"type": COMPLETED})),
        ),
        closes("a plain end", String::new()),
        closes("[DONE]", "data: [DONE]\n\n".to_owned()),
        closes("bad JSON", bad_json.to_owned()),
        closes("an error event", error.clone()),
        closes(
            "an error event, then bad JSON",
            format!("{error}{bad_json}"),
        ),
        Ending {
            name: "a broken connection",
            last: String::new(),
            breaks: true,
        },
        Ending {
            name: "an error event, then a broken connection",
            last: error,
            breaks: true,
        },
    ]
}

/// The reply a provider gives for a stream of `events` that ends as `end`
/// says, read until `items` came or it ended, and what it left behind.
async fn read_until(
    events: &[Value],
    end: &Ending,
    items: usize,
) -> (Vec<Result<ChatChunk>>, Record) {
    let mut wire: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    wire.push_str(&end.last);
    let length = wire.len() + usize::from(end.breaks);
    let provider = provider(
        &serve_raw(format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
         content-length: {length}\r\nconnection: close\r\n\r\n{wire}"
        ))
        .await,
    );
    let slot = RequestObservation::new();
    let (reply, logs) = with_capture(async {
        let stream = provider.stream(request(&slot)).await.expect("stream opens");
        stream.take(items).collect::<Vec<_>>().await
    })
    .await;
    let snapshot = slot.snapshot();
    let record = Record {
        warned: warned(&logs),
        lost: snapshot.translation_drop_kinds,
        odd: snapshot.odd_event_kinds,
    };
    (reply, record)
}

#[tokio::test]
async fn a_late_item_in_a_done_event_is_recorded_however_the_stream_ends() {
    let ordinary = joined(&[&streamed_message(0), &streamed_call(1)]);
    let rows = [
        ("ordinary", vec![], vec![]),
        (
            "a late call",
            vec![done(2, &call("b"))],
            vec![(LATE, ITEM_DONE)],
        ),
        (
            "late text",
            vec![done(2, &said("b"))],
            vec![(LATE, ITEM_DONE)],
        ),
        (
            "late text beside an unplaced delta",
            vec![words(2), done(2, &said("b"))],
            vec![(UNPLACED, TEXT_DELTA)],
        ),
    ];
    for end in endings() {
        for (name, late, left) in &rows {
            // Act
            let events = joined(&[&ordinary, late]);
            let (reply, got) = read_until(&events, &end, usize::MAX).await;

            // Assert
            let row = format!("{name}, {}", end.name);
            assert_eq!(got, Record::of(left), "{row}");
            let is_success = ["completed", "incomplete"].contains(&end.name);
            let errors = reply.iter().filter(|item| item.is_err()).count();
            assert_eq!(errors, usize::from(!is_success), "{row}: {reply:?}");
            // A caller stops reading at the error or the finish.
            let (_, at_the_end) = read_until(&events, &end, reply.len()).await;
            assert_eq!(at_the_end, got, "{row}, read no further");
        }
    }
}

/// Whoever stops reading before the upstream ends gets no verdict on what
/// the rest might have opened.
#[tokio::test]
async fn a_reader_that_leaves_early_leaves_no_record() {
    let events = joined(&[&[done(2, &call("b"))], &streamed_message(0)]);
    let end = &endings()[0];

    let (one, left_early) = read_until(&events, end, 1).await;
    let (all, read_out) = read_until(&events, end, usize::MAX).await;

    assert_eq!(one.len(), 1);
    assert!(all.len() > 1, "{all:?}");
    assert_eq!(left_early, Record::of(&[]));
    assert_eq!(read_out, Record::of(&[(LATE, ITEM_DONE)]));
}

/// Every item of an ordinary stream opens before it finishes, so no cut of
/// one shows a late item.
#[test]
fn a_stream_cut_after_any_event_records_only_items_that_finished_unopened() {
    let late = (LATE, ITEM_DONE);
    let two_late = [
        added(0, &call("a")),
        done(0, &call("a")),
        done(1, &call("b")),
        done(2, &call("c")),
    ];
    // (row, stream, the first cut that shows a late item)
    let rows = [
        ("recorded", recorded_stream(), usize::MAX),
        (
            "ordinary",
            joined(&[&streamed_message(0), &streamed_call(1)]),
            usize::MAX,
        ),
        ("between done events", two_late.to_vec(), 3),
        (
            "a done event before its item opens",
            vec![done(0, &call("a")), added(0, &call("a"))],
            1,
        ),
    ];
    for (name, events, first_late) in rows {
        for cut in 0..=events.len() {
            let is_balanced = name.starts_with("a done event") && cut == 2;
            let left = if cut >= first_late && !is_balanced {
                vec![late]
            } else {
                vec![]
            };
            for client in CLIENTS {
                assert_eq!(
                    record(client, &events[..cut]),
                    Record::of(&left),
                    "{name}, cut after {cut}, {client:?}"
                );
            }
        }
    }
}
