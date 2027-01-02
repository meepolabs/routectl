//! The order in which a stream first names parallel calls: by index for a
//! Chat client, whichever call's arguments come first, and as the arguments
//! arrive for every other client. Expectations are whole chunk lists.

use super::tool_args_tests::{
    EMPTY_PAGES, READER, WITHOUT_PAGES, args_delta, args_done, body_call, function_call_added,
    function_call_item_done, reader_schema, reader_tool, terminal_with,
};
use super::*;
use serde_json::json;

const PROVENANCES: [RequestProvenance; 4] = [
    RequestProvenance::Library,
    RequestProvenance::AnthropicIngress,
    RequestProvenance::OpenaiIngress,
    RequestProvenance::ResponsesIngress,
];

/// The ids of the calls a stream opens, by call index.
const IDS: [&str; 3] = ["call_a", "call_b", "call_c"];

/// A tool whose calls are never held back.
const NOW: &str = "now";

const ARGS_A: &str = r#"{"city":"Paris"}"#;
const ARGS_B: &str = r#"{"city":"Oslo"}"#;
const ARGS_C: &str = r#"{"city":"Rome"}"#;

/// One expected tool call chunk, by call index.
#[derive(Clone, Copy)]
enum Sent {
    /// Only for a Chat client: the call's identity before it has arguments.
    Named(usize),
    Args(usize, &'static str),
}
use Sent::{Args, Named};

#[derive(Default)]
struct Row {
    name: &'static str,
    /// `ChatgptOauth` holds back calls to [`READER`]; no other lane does.
    lane: AuthKind,
    /// The tool each call names, by call index.
    tools: [&'static str; 3],
    /// What the upstream sends before the reply ends.
    events: Vec<Value>,
    /// The terminal event's `output`.
    body: Vec<Value>,
    /// Each call chunk, after the position in `events` of the event that
    /// sends it.
    sent: Vec<(usize, Sent)>,
    /// Sent besides when the reply ends normally, before its finish chunk.
    settled: Vec<Sent>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ending {
    Completed,
    Incomplete,
    Failed,
    Cancelled,
    /// The connection closes with no terminal event.
    Cut,
}

impl Ending {
    const ALL: [Self; 5] = [
        Self::Completed,
        Self::Incomplete,
        Self::Failed,
        Self::Cancelled,
        Self::Cut,
    ];

    fn event(self, output: Vec<Value>) -> Option<Value> {
        let status = match self {
            Self::Completed => "completed",
            Self::Incomplete => "incomplete",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Cut => return None,
        };
        Some(terminal_with(&format!("response.{status}"), status, output))
    }

    /// The finish reason of a reply that ends normally.
    const fn finish(self) -> Option<&'static str> {
        match self {
            Self::Completed => Some("tool_calls"),
            Self::Incomplete => Some("incomplete"),
            Self::Failed | Self::Cancelled | Self::Cut => None,
        }
    }
}

fn created() -> Value {
    json!({"type": "response.created", "response": {"id": "r", "model": "m"}})
}

/// The chunks of `events` up to the first error, and whether one came.
fn served(
    lane: AuthKind,
    provenance: RequestProvenance,
    events: &[Value],
) -> (Vec<ChatChunk>, bool) {
    let tools = [reader_tool(reader_schema())];
    let mut state = ResponsesStreamState::new(lane, provenance, None, &tools, None);
    let mut chunks = Vec::new();
    for event in events {
        let event = parse_data_line("test", &event.to_string()).expect("event parse");
        match state.parse_event("test", event) {
            Ok(more) => chunks.extend(more),
            Err(_) => return (chunks, true),
        }
    }
    (chunks, false)
}

fn chunk(choice: Value) -> ChatChunk {
    let chunk = json!({"id": "r", "model": "m", "choices": [choice]});
    serde_json::from_value(chunk).expect("chunk")
}

/// The chunk of `sent` for `provenance`; `None` when only a Chat client gets
/// it.
fn call_chunk(row: &Row, sent: Sent, provenance: RequestProvenance) -> Option<ChatChunk> {
    let (index, arguments) = match sent {
        Named(_) if provenance != RequestProvenance::OpenaiIngress => return None,
        Named(index) => (index, ""),
        Args(index, arguments) => (index, arguments),
    };
    Some(chunk(json!({"index": 0, "delta": {"tool_calls": [
        {"index": index, "id": IDS[index], "type": "function",
         "function": {"name": row.tools[index], "arguments": arguments}}]}})))
}

/// The chunk that brings a Responses client what `event` says of its call
/// item beyond the call itself; `None` for an event without an item.
fn item_carrier(event: &Value) -> Option<ChatChunk> {
    let item = event.get("item")?;
    let call_id = item["call_id"].as_str().expect("call_id").to_owned();
    let mut carrier = chunk(json!({"index": 0, "delta": {}}));
    let mut envelope = ResponsesEnvelope::default();
    if event["type"] == "response.output_item.added" {
        let members = json!({"id": item["id"]});
        envelope.added_item_members.function_call = [(call_id, object(members))].into();
        let identity = json!({"item": {"type": item["type"], "id": item["id"],
                                       "call_id": item["call_id"]}});
        carrier.opaque_events = vec![OpaqueSseEvent::KnownEventExtras {
            event_type: "response.output_item.added".to_owned(),
            upstream_index: serde_json::from_value(event["output_index"].clone()).expect("index"),
            members: object(identity),
        }];
    } else {
        let members = json!({"id": item["id"], "status": item["status"]});
        envelope.item_members.function_call = [(call_id, object(members))].into();
    }
    carrier.upstream_meta = Some(
        UpstreamMeta::from_responses_envelope(envelope)
            .with_wire_dialect(IngressDialect::Responses),
    );
    Some(carrier)
}

fn object(value: Value) -> serde_json::Map<String, Value> {
    serde_json::from_value(value).expect("object")
}

/// Assert the whole stream of `row` for `provenance` at every ending, each
/// chunk with its carried events and metadata: the opening chunk, what each
/// event sends and, when the reply ends normally, the finish chunk. For a
/// Responses client an item event's carrier follows the event's call chunks.
fn assert_stream(row: &Row, provenance: RequestProvenance) {
    for ending in Ending::ALL {
        let context = format!("{}, {provenance:?}, {ending:?}", row.name);
        let mut events = vec![created()];
        events.extend(row.events.iter().cloned());
        events.extend(ending.event(row.body.clone()));

        let (chunks, failed) = served(row.lane, provenance, &events);

        let mut expected = vec![chunk(json!({"index": 0, "delta": {"role": "assistant"}}))];
        for (position, event) in row.events.iter().enumerate() {
            let sent = row.sent.iter().filter(|(at, _)| *at == position);
            expected.extend(sent.filter_map(|(_, sent)| call_chunk(row, *sent, provenance)));
            if provenance == RequestProvenance::ResponsesIngress {
                expected.extend(item_carrier(event));
            }
        }
        if let Some(reason) = ending.finish() {
            let settled = row.settled.iter();
            expected.extend(settled.filter_map(|sent| call_chunk(row, *sent, provenance)));
            expected.push(chunk(
                json!({"index": 0, "delta": {}, "finish_reason": reason}),
            ));
        }
        assert_eq!(
            format!("{chunks:#?}"),
            format!("{expected:#?}"),
            "{context}"
        );
        assert_eq!(
            failed,
            [Ending::Failed, Ending::Cancelled].contains(&ending),
            "{context}"
        );
    }
}

/// Streams that send a later call's first chunk while a lower call is open
/// and unsent.
fn later_call_first() -> Vec<Row> {
    let api = AuthKind::ApiKey;
    let codex = AuthKind::ChatgptOauth;
    let open = |output_index: u32, call: usize, tool: &str| {
        function_call_added(output_index, IDS[call], tool)
    };
    let done = |output_index: u32, call: usize, tool: &str, args: &str| {
        function_call_item_done(output_index, IDS[call], tool, args)
    };
    let body_of = |id: &str, args: &str| {
        let mut item = body_call(id, args);
        item["name"] = json!(NOW);
        item
    };
    vec![
        Row {
            name: "argument delta, two calls",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_delta(1, &ARGS_B[..8]),
                args_delta(0, &ARGS_A[..8]),
                args_delta(0, &ARGS_A[8..]),
                args_delta(1, &ARGS_B[8..]),
                done(0, 0, NOW, ARGS_A),
                done(1, 1, NOW, ARGS_B),
            ],
            sent: vec![
                (2, Named(0)),
                (2, Args(1, &ARGS_B[..8])),
                (3, Args(0, &ARGS_A[..8])),
                (4, Args(0, &ARGS_A[8..])),
                (5, Args(1, &ARGS_B[8..])),
            ],
            ..Row::default()
        },
        Row {
            name: "argument delta, last of three calls",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                open(2, 2, NOW),
                args_delta(2, ARGS_C),
                args_delta(1, ARGS_B),
                args_delta(0, ARGS_A),
            ],
            sent: vec![
                (3, Named(0)),
                (3, Named(1)),
                (3, Args(2, ARGS_C)),
                (4, Args(1, ARGS_B)),
                (5, Args(0, ARGS_A)),
            ],
            ..Row::default()
        },
        Row {
            name: "argument delta, the middle call then the last",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_delta(1, ARGS_B),
                open(2, 2, NOW),
                args_delta(2, ARGS_C),
                args_delta(0, ARGS_A),
            ],
            sent: vec![
                (2, Named(0)),
                (2, Args(1, ARGS_B)),
                (4, Args(2, ARGS_C)),
                (5, Args(0, ARGS_A)),
            ],
            ..Row::default()
        },
        Row {
            name: "empty argument delta",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_delta(1, ""),
                args_delta(1, ARGS_B),
                args_delta(0, ARGS_A),
            ],
            sent: vec![
                (2, Named(0)),
                (2, Args(1, "")),
                (3, Args(1, ARGS_B)),
                (4, Args(0, ARGS_A)),
            ],
            ..Row::default()
        },
        Row {
            name: "arguments done event",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_done(1, ARGS_B),
                args_done(0, ARGS_A),
            ],
            sent: vec![(2, Named(0)), (2, Args(1, ARGS_B)), (3, Args(0, ARGS_A))],
            ..Row::default()
        },
        Row {
            name: "item done event",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                done(1, 1, NOW, ARGS_B),
                done(0, 0, NOW, ARGS_A),
            ],
            sent: vec![(2, Named(0)), (2, Args(1, ARGS_B)), (3, Args(0, ARGS_A))],
            ..Row::default()
        },
        Row {
            name: "lower call left without arguments until its item done event",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_done(0, ""),
                args_delta(1, ARGS_B),
                done(0, 0, NOW, ""),
            ],
            sent: vec![(3, Named(0)), (3, Args(1, ARGS_B)), (4, Args(0, "{}"))],
            ..Row::default()
        },
        Row {
            name: "held back call settled above a streaming one",
            lane: codex,
            tools: [NOW, READER, NOW],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, READER),
                args_delta(1, EMPTY_PAGES),
                args_done(1, EMPTY_PAGES),
                args_delta(0, ARGS_A),
            ],
            sent: vec![
                (3, Named(0)),
                (3, Args(1, WITHOUT_PAGES)),
                (4, Args(0, ARGS_A)),
            ],
            ..Row::default()
        },
        Row {
            name: "streaming call above a held back one that has arguments",
            lane: codex,
            tools: [READER, NOW, NOW],
            events: vec![
                open(0, 0, READER),
                open(1, 1, NOW),
                args_delta(0, EMPTY_PAGES),
                args_delta(1, ARGS_B),
                done(0, 0, READER, EMPTY_PAGES),
            ],
            sent: vec![
                (3, Named(0)),
                (3, Args(1, ARGS_B)),
                (4, Args(0, WITHOUT_PAGES)),
            ],
            ..Row::default()
        },
        Row {
            name: "terminal body, output order against call order",
            lane: api,
            tools: [NOW; 3],
            events: vec![open(1, 0, NOW), open(0, 1, NOW)],
            body: vec![body_of(IDS[1], ARGS_B), body_of(IDS[0], ARGS_A)],
            settled: vec![Named(0), Args(1, ARGS_B), Args(0, ARGS_A)],
            ..Row::default()
        },
        Row {
            name: "held back calls at completion, output order against call order",
            lane: codex,
            tools: [READER; 3],
            events: vec![
                open(1, 0, READER),
                open(0, 1, READER),
                args_delta(1, EMPTY_PAGES),
                args_delta(0, r#"{"file_path":"/w/b"}"#),
            ],
            settled: vec![
                Named(0),
                Args(1, r#"{"file_path":"/w/b"}"#),
                Args(0, WITHOUT_PAGES),
            ],
            ..Row::default()
        },
        Row {
            name: "named call replaced at its output index",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_delta(1, ARGS_B),
                open(0, 2, NOW),
                args_delta(0, ARGS_C),
            ],
            sent: vec![(2, Named(0)), (2, Args(1, ARGS_B)), (4, Args(2, ARGS_C))],
            ..Row::default()
        },
        Row {
            name: "lower call never gets arguments",
            lane: api,
            tools: [NOW; 3],
            events: vec![open(0, 0, NOW), open(1, 1, NOW), args_delta(1, ARGS_B)],
            sent: vec![(2, Named(0)), (2, Args(1, ARGS_B))],
            ..Row::default()
        },
        Row {
            name: "lower call held back until the reply ends",
            lane: codex,
            tools: [READER, NOW, NOW],
            events: vec![
                open(0, 0, READER),
                open(1, 1, NOW),
                args_delta(0, EMPTY_PAGES),
                args_delta(1, ARGS_B),
            ],
            sent: vec![(3, Named(0)), (3, Args(1, ARGS_B))],
            settled: vec![Args(0, WITHOUT_PAGES)],
            ..Row::default()
        },
    ]
}

#[test]
fn a_chat_client_sees_every_lower_call_named_before_a_later_calls_first_chunk() {
    for row in later_call_first() {
        assert_stream(&row, RequestProvenance::OpenaiIngress);
    }
}

#[test]
fn other_clients_see_calls_as_their_arguments_arrive() {
    for row in later_call_first() {
        for provenance in PROVENANCES {
            if provenance != RequestProvenance::OpenaiIngress {
                assert_stream(&row, provenance);
            }
        }
    }
}

#[test]
fn a_stream_with_no_unsent_lower_call_gets_no_extra_chunk() {
    let api = AuthKind::ApiKey;
    let open = |output_index: u32, call: usize, tool: &str| {
        function_call_added(output_index, IDS[call], tool)
    };
    let rows = [
        Row {
            name: "calls in turn",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                args_delta(0, ARGS_A),
                function_call_item_done(0, IDS[0], NOW, ARGS_A),
                open(1, 1, NOW),
                args_done(1, ARGS_B),
                open(2, 2, NOW),
                function_call_item_done(2, IDS[2], NOW, ARGS_C),
            ],
            sent: vec![
                (1, Args(0, ARGS_A)),
                (4, Args(1, ARGS_B)),
                (6, Args(2, ARGS_C)),
            ],
            ..Row::default()
        },
        Row {
            name: "open at once, lower call first",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_delta(0, &ARGS_A[..8]),
                args_delta(1, &ARGS_B[..8]),
                args_delta(0, &ARGS_A[8..]),
                args_delta(1, &ARGS_B[8..]),
            ],
            sent: vec![
                (2, Args(0, &ARGS_A[..8])),
                (3, Args(1, &ARGS_B[..8])),
                (4, Args(0, &ARGS_A[8..])),
                (5, Args(1, &ARGS_B[8..])),
            ],
            ..Row::default()
        },
        Row {
            name: "first call resumed before the third starts",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                open(2, 2, NOW),
                args_delta(0, &ARGS_A[..8]),
                args_delta(1, ARGS_B),
                args_delta(0, &ARGS_A[8..]),
                args_delta(2, ARGS_C),
            ],
            sent: vec![
                (3, Args(0, &ARGS_A[..8])),
                (4, Args(1, ARGS_B)),
                (5, Args(0, &ARGS_A[8..])),
                (6, Args(2, ARGS_C)),
            ],
            ..Row::default()
        },
        Row {
            name: "lower call opened with an empty delta",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_delta(0, ""),
                args_delta(1, ARGS_B),
                args_delta(0, ARGS_A),
            ],
            sent: vec![(2, Args(0, "")), (3, Args(1, ARGS_B)), (4, Args(0, ARGS_A))],
            ..Row::default()
        },
        Row {
            name: "held back calls settled in order",
            lane: AuthKind::ChatgptOauth,
            tools: [READER; 3],
            events: vec![
                open(0, 0, READER),
                open(1, 1, READER),
                args_delta(1, EMPTY_PAGES),
                args_delta(0, EMPTY_PAGES),
            ],
            settled: vec![Args(0, WITHOUT_PAGES), Args(1, WITHOUT_PAGES)],
            ..Row::default()
        },
        Row {
            name: "calls whose done events carry no arguments",
            lane: api,
            tools: [NOW; 3],
            events: vec![
                open(0, 0, NOW),
                open(1, 1, NOW),
                args_done(0, ""),
                args_done(1, ""),
                function_call_item_done(0, IDS[0], NOW, ""),
                function_call_item_done(1, IDS[1], NOW, ""),
            ],
            sent: vec![(4, Args(0, "{}")), (5, Args(1, "{}"))],
            ..Row::default()
        },
        Row {
            name: "calls nothing settles",
            lane: api,
            tools: [NOW; 3],
            events: vec![open(0, 0, NOW), open(1, 1, NOW)],
            ..Row::default()
        },
        Row {
            name: "unsent lower call replaced at its output index",
            lane: api,
            tools: [NOW; 3],
            events: vec![open(0, 0, NOW), open(0, 1, NOW), args_delta(0, ARGS_B)],
            sent: vec![(2, Args(1, ARGS_B))],
            ..Row::default()
        },
        Row {
            name: "higher call never gets arguments",
            lane: api,
            tools: [NOW; 3],
            events: vec![open(0, 0, NOW), open(1, 1, NOW), args_delta(0, ARGS_A)],
            sent: vec![(2, Args(0, ARGS_A))],
            ..Row::default()
        },
        Row {
            name: "one call that never gets arguments",
            lane: api,
            tools: [NOW; 3],
            events: vec![open(0, 0, NOW)],
            ..Row::default()
        },
        Row {
            name: "higher held back call never gets arguments",
            lane: AuthKind::ChatgptOauth,
            tools: [NOW, READER, NOW],
            events: vec![open(0, 0, NOW), open(1, 1, READER), args_delta(0, ARGS_A)],
            sent: vec![(2, Args(0, ARGS_A))],
            ..Row::default()
        },
    ];
    for row in &rows {
        for provenance in PROVENANCES {
            assert_stream(row, provenance);
        }
    }
}
