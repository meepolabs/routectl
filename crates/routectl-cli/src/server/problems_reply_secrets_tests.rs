//! A marker planted at every place a provider writes, one place and one
//! request at a time, and looked for in everything the problem list adds.

use std::collections::BTreeSet;
use std::sync::Arc;

use parking_lot::Mutex;
use routectl_core::wire_check::outline_planting::{MARKERS, PLANTS, Plant, places, planted};
use routectl_testkit::with_capture;
use serde_json::{Value, json};

use super::problems_rig_tests::{
    Answer, Client, Rig, Target, Wire, chat_chunk, chunked, events, head,
};
use super::problems_secrets_tests::{assert_no_new_mark, assert_shown, listed_now, markers};

/// An event in the frame Bedrock streams it in.
pub(super) fn frame(event: &Value) -> Vec<u8> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.encode(event.to_string());
    frame_of("chunk", &json!({"bytes": bytes}).to_string())
}

/// A Bedrock frame of type `event_type` around `payload`.
pub(super) fn frame_of(event_type: &str, payload: &str) -> Vec<u8> {
    use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
    let text = |value: &str| HeaderValue::String(value.to_owned().into());
    let message = Message::new(payload.to_owned().into_bytes())
        .add_header(Header::new(":message-type", text("event")))
        .add_header(Header::new(":event-type", text(event_type)));
    let mut frame = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut frame).expect("a frame");
    frame
}

/// A healthy reply of some text and one tool call: the events of a stream, or
/// one body. A Responses provider is asked for a stream in both cases.
fn reply_with_a_call(wire: Wire, streamed: bool) -> Value {
    let chat = json!([{"index": 0, "id": "call_1", "type": "function",
        "function": {"name": "lookup", "arguments": "{\"q\":\"a\"}"}}]);
    let block = json!({"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}});
    if !streamed && wire != Wire::Responses {
        let mut reply: Value = serde_json::from_str(&wire.whole()).expect("JSON");
        if wire == Wire::Chat {
            reply["choices"][0]["message"]["tool_calls"] = chat;
        } else {
            reply["content"].as_array_mut().expect("blocks").push(block);
        }
        return reply;
    }
    let mut events = wire.opening();
    let mut ending = wire.ending();
    match wire {
        Wire::Chat => events.push(chat_chunk(&json!({"tool_calls": chat}), None)),
        Wire::Messages | Wire::Invoke => {
            events.push(ending.remove(0));
            events.extend([
                json!({"type": "content_block_start", "index": 1, "content_block": block}),
                json!({"type": "content_block_delta", "index": 1,
                       "delta": {"type": "input_json_delta", "partial_json": "{\"q\":\"a\"}"}}),
                json!({"type": "content_block_stop", "index": 1}),
            ]);
        }
        Wire::Responses => {
            let call = |status: &str, arguments: &str| {
                json!({"type": "function_call", "id": "fc_1", "call_id": "call_1",
                    "name": "lookup", "arguments": arguments, "status": status})
            };
            let done = call("completed", "{\"q\":\"a\"}");
            events.push(ending.remove(0));
            events.extend([
                json!({"type": "response.output_item.added", "output_index": 1,
                       "item": call("in_progress", "")}),
                json!({"type": "response.function_call_arguments.delta", "output_index": 1,
                       "item_id": "fc_1", "delta": "{\"q\":\"a\"}"}),
                json!({"type": "response.output_item.done", "output_index": 1, "item": done}),
            ]);
            let output = ending[0]["response"]["output"].as_array_mut();
            output.expect("items").push(done);
        }
    }
    events.extend(ending);
    json!(events)
}

/// The bytes of `reply`: read to its end, or broken right behind the planted
/// `place` with `marker` in the part that does not parse.
fn reply_bytes(wire: Wire, reply: &Value, place: &str, broken: Option<&str>) -> Vec<u8> {
    let Some(items) = reply.as_array() else {
        let mut text = reply.to_string();
        if broken.is_some() {
            text.pop();
        }
        return (head(200, "application/json", Some(text.len())) + &text).into_bytes();
    };
    let planted_at = place
        .split('/')
        .nth(1)
        .and_then(|at| at.parse::<usize>().ok());
    let items = match (broken, planted_at) {
        (Some(_), Some(at)) => &items[..=at],
        _ => &items[..],
    };
    if wire == Wire::Invoke {
        let mut body: Vec<u8> = items.iter().flat_map(frame).collect();
        if let Some(marker) = broken {
            // A byte of the payload changes, so the frame fails its checksum.
            let mut bad = frame(&json!({"type": marker}));
            let at = bad.len() - 6;
            bad[at] ^= 0xff;
            body.extend(bad);
        }
        let kind = "application/vnd.amazon.eventstream";
        return [head(200, kind, Some(body.len())).into_bytes(), body].concat();
    }
    let broken = broken.map_or(String::new(), |marker| format!("data: {{\"{marker}\n\n"));
    let body = events(items) + &broken;
    (head(200, "text/event-stream", None) + &chunked(&body) + "0\r\n\r\n").into_bytes()
}

type Shown = (
    &'static [Wire],
    bool,
    Plant,
    &'static str,
    &'static [&'static str],
);

const MESSAGES: &[Wire] = &[Wire::Messages, Wire::Invoke];

/// Where the plain name of a member a provider sent shows, as `NAME`, in the
/// path of a difference: the lanes, whether the client asked for a stream, how
/// it was planted, the path, and the places. A name shows because it is not
/// carried on to the client; nothing below it does.
const SHOWN: [Shown; 17] = [
    (
        &[Wire::Chat],
        true,
        Plant::Name,
        "/choices/*/message/NAME",
        &[
            "/0/choices/0/delta/content",
            "/0/choices/0/delta/role",
            "/1/choices/0/delta/tool_calls",
        ],
    ),
    (
        &[Wire::Chat],
        true,
        Plant::NewMember,
        "/choices/*/message/NAME",
        &[
            "/0/choices/0/delta",
            "/1/choices/0/delta",
            "/2/choices/0/delta",
        ],
    ),
    (
        MESSAGES,
        true,
        Plant::Name,
        "/NAME",
        &[
            "/0/message/id",
            "/0/message/model",
            "/7/delta",
            "/7/delta/stop_reason",
        ],
    ),
    (
        MESSAGES,
        true,
        Plant::Name,
        "/usage/NAME",
        &[
            "/0/message/usage/input_tokens",
            "/0/message/usage/output_tokens",
        ],
    ),
    (
        MESSAGES,
        true,
        Plant::NewMember,
        "/content/*/NAME",
        &["/2/delta"],
    ),
    // Asked for whole: the items of the stream, and the reply that ends it.
    (
        &[Wire::Responses],
        false,
        Plant::Name,
        "/output/*/content/*/NAME",
        &[
            "/4/item/content/0/annotations",
            "/4/item/content/0/text",
            "/4/item/content/0/type",
            "/8/response/output/0/content/0/annotations",
            "/8/response/output/0/content/0/text",
        ],
    ),
    (
        &[Wire::Responses],
        false,
        Plant::NewMember,
        "/output/*/content/*/NAME",
        &["/4/item/content/0", "/8/response/output/0/content/0"],
    ),
    (
        &[Wire::Responses],
        false,
        Plant::Name,
        "/output/*/NAME",
        &[
            "/4/item/content",
            "/4/item/id",
            "/4/item/role",
            "/4/item/status",
            "/4/item/type",
            "/7/item/arguments",
            "/7/item/call_id",
            "/7/item/id",
            "/7/item/name",
            "/7/item/status",
            "/7/item/type",
        ],
    ),
    (
        &[Wire::Responses],
        false,
        Plant::NewMember,
        "/output/*/NAME",
        &["/4/item", "/7/item"],
    ),
    (
        &[Wire::Responses],
        false,
        Plant::Name,
        "/output/*/NAME",
        &[
            "/8/response/output/0/id",
            "/8/response/output/0/role",
            "/8/response/output/0/status",
            "/8/response/output/0/type",
            "/8/response/output/1/arguments",
            "/8/response/output/1/call_id",
            "/8/response/output/1/id",
            "/8/response/output/1/name",
            "/8/response/output/1/status",
            "/8/response/output/1/type",
        ],
    ),
    (
        &[Wire::Responses],
        false,
        Plant::NewMember,
        "/output/*/NAME",
        &["/8/response/output/0", "/8/response/output/1"],
    ),
    (
        &[Wire::Responses],
        false,
        Plant::Wrapped,
        "/output/*/NAME",
        &["/8/response/output"],
    ),
    (
        &[Wire::Responses],
        true,
        Plant::Name,
        "/output/*/NAME",
        &[
            "/1/item/content",
            "/1/item/id",
            "/1/item/role",
            "/1/item/status",
            "/1/item/type",
            "/5/item/call_id",
            "/5/item/type",
        ],
    ),
    (
        &[Wire::Responses],
        true,
        Plant::NewMember,
        "/output/*/NAME",
        &["/1/item"],
    ),
    (
        &[Wire::Responses],
        true,
        Plant::Name,
        "/output/*/content/*/NAME",
        &["/4/item/content/0/type"],
    ),
    (
        &[Wire::Responses],
        true,
        Plant::Name,
        "/output/*/NAME",
        &["/4/item/type"],
    ),
    (
        &[Wire::Responses],
        true,
        Plant::Name,
        "/output/*/NAME",
        &["/7/item/call_id", "/7/item/type"],
    ),
];

fn shown_paths(
    wire: Wire,
    streamed: bool,
    place: &str,
    plant: Plant,
    marker: &str,
) -> BTreeSet<String> {
    if !MARKERS[..2].contains(&marker) {
        return BTreeSet::new();
    }
    SHOWN
        .iter()
        .filter(|(wires, asked, planted, _, places)| {
            wires.contains(&wire)
                && *asked == streamed
                && *planted == plant
                && places.contains(&place)
        })
        .map(|(_, _, _, path, _)| path.replace("NAME", marker))
        .collect()
}

/// The places where every planting leaves a reply routectl cannot use, so that
/// none is compared: numbers, lists it cannot do without, and the kind of the
/// event that ends a stream.
fn never_compared(wire: Wire, streamed: bool) -> BTreeSet<String> {
    let places: &[&str] = match (wire, streamed) {
        (Wire::Chat, false) => &["/choices"],
        (Wire::Chat, true) => &["", "/1/choices/0/delta/tool_calls/0/index", "/2/choices"],
        (Wire::Messages | Wire::Invoke, false) => {
            &["/content", "/usage/input_tokens", "/usage/output_tokens"]
        }
        // The root of a stream is this test's own list of events.
        _ => &["", "/8/type"],
    };
    places.iter().map(|place| (*place).to_owned()).collect()
}

/// Comparisons of a reply with what the client got, so far.
fn compared(rig: &Rig) -> u64 {
    let transit = rig.daemon.live_router().wire_transit_snapshot();
    transit.lanes.iter().map(|lane| lane.checked).sum()
}

/// Send `body` and read the answer, which a broken stream may cut short.
async fn exchange(rig: &Rig, client: Client, id: &str, body: &Value, case: &str) {
    rig.store.clear();
    let answer = rig.post(client, id, body).send().await.expect("an answer");
    drop(answer.bytes().await);
    listed_now(rig, case).await;
}

/// Every place of a reply on every lane whose reply is compared: a client and
/// a provider of the same format. Each is planted in a reply that is read to
/// its end and in one that breaks right behind the place. A request is listed
/// whatever its reply holds, because the check misses a member of it.
#[tokio::test]
async fn a_provider_shows_only_the_plain_name_of_a_member_the_client_did_not_get() {
    // How many plantings were sent, and compared when read to the end and when
    // broken. The others are not compared because the marker is no such value:
    // text for a number, a list for text, an event without its kind. The last
    // event of a Responses stream ends the reading of a reply asked for whole,
    // so nothing behind it breaks that one.
    let rows = [
        (Wire::Chat, Client::Chat, false, 146, 92, 0),
        (Wire::Chat, Client::Chat, true, 248, 148, 0),
        (Wire::Messages, Client::Messages, false, 114, 52, 0),
        (Wire::Messages, Client::Messages, true, 342, 300, 0),
        (Wire::Invoke, Client::Messages, false, 114, 52, 0),
        (Wire::Invoke, Client::Messages, true, 342, 300, 0),
        (Wire::Responses, Client::Responses, false, 648, 540, 108),
        (Wire::Responses, Client::Responses, true, 648, 542, 0),
    ];
    for (wire, client, streamed, plantings, when_read, when_broken) in rows {
        let answer = Arc::new(Mutex::new(Vec::new()));
        let target = Target::new(wire, Answer::Shared(Arc::clone(&answer)));
        let rig = Rig::tapped(&[target], Some("/temperature")).await;
        let mut body = client.body(streamed);
        body["temperature"] = json!(0.5);
        let reply = reply_with_a_call(wire, streamed);
        let mut counts = [0_u64; 3];
        let mut reached = BTreeSet::new();
        let (mut turn, mut last) = (0, String::new());
        let ((), lines) = with_capture(async {
            for place in places(&reply) {
                for plant in PLANTS {
                    turn += 1;
                    for marker in markers(turn) {
                        let Some(planted) = planted(&reply, &place, plant, marker) else {
                            continue;
                        };
                        counts[0] += 1;
                        for (at, broken) in [(1, None), (2, Some(marker))] {
                            *answer.lock() = reply_bytes(wire, &planted, &place, broken);
                            let before = compared(&rig);
                            last = format!("r-{turn}-{at}-{}", counts[0]);
                            let case = format!(
                                "{wire:?} streamed={streamed} {place} {plant:?} {marker} {broken:?}"
                            );

                            exchange(&rig, client, &last, &body, &case).await;

                            let is_compared = compared(&rig) - before;
                            counts[at] += is_compared;
                            if is_compared == 1 {
                                reached.insert(place.clone());
                            }
                            let expected = if is_compared == 1 {
                                shown_paths(wire, streamed, &place, plant, marker)
                            } else {
                                BTreeSet::new()
                            };
                            assert_shown(&rig, &expected, &case).await;
                        }
                    }
                }
            }
        })
        .await;

        let case = format!("{wire:?} streamed={streamed}");
        assert_eq!(counts, [plantings, when_read, when_broken], "{case}");
        let missed: BTreeSet<String> = places(&reply)
            .into_iter()
            .filter(|place| !reached.contains(place))
            .collect();
        let expected = never_compared(wire, streamed);
        assert_eq!(missed, expected, "{case}: never compared");
        assert_no_new_mark(&rig, &lines, &last, &case).await;
    }
    let shown: usize = SHOWN
        .iter()
        .map(|(wires, .., places)| wires.len() * places.len())
        .sum();
    assert!(shown > 50, "the table is not empty");
}

/// Clients of another format, whose reply is translated and never compared,
/// with a body that loses something, so that a refusal is listed too.
fn translated(wire: Wire) -> (Client, fn(bool) -> Value) {
    match wire {
        Wire::Chat => (Client::Messages, |s| Client::Messages.lossy_body(s)),
        Wire::Messages | Wire::Invoke => (Client::Chat, |s| Client::Chat.lossy_body(s)),
        Wire::Responses => (Client::Chat, |s| {
            let mut body = Client::Chat.body(s);
            body["response_format"] = json!({"type": "json_schema"});
            body
        }),
    }
}

const WIRES: [Wire; 4] = [Wire::Chat, Wire::Messages, Wire::Invoke, Wire::Responses];

#[tokio::test]
async fn nothing_of_a_translated_reply_or_of_a_refusal_reaches_the_list() {
    let refusal = json!({"type": "error", "request_id": "req_1",
        "error": {"type": "api_error", "message": "m", "code": "c", "param": "p"}});
    for wire in WIRES {
        let (client, body) = translated(wire);
        for streamed in [false, true] {
            let answer = Arc::new(Mutex::new(Vec::new()));
            let target = Target::new(wire, Answer::Shared(Arc::clone(&answer)));
            let rig = Rig::start(&[target]).await;
            let body = body(streamed);
            let reply = reply_with_a_call(wire, streamed);
            let (mut sent, mut last) = (0, String::new());
            let ((), lines) = with_capture(async {
                for (kind, base) in [("reply", &reply), ("refusal", &refusal)] {
                    for place in places(base) {
                        for (turn, plant) in PLANTS.into_iter().enumerate() {
                            let marker = MARKERS[(sent + turn) % MARKERS.len()];
                            let Some(planted) = planted(base, &place, plant, marker) else {
                                continue;
                            };
                            *answer.lock() = if kind == "reply" {
                                reply_bytes(wire, &planted, &place, None)
                            } else {
                                let text = planted.to_string();
                                let head = head(500, "application/json", Some(text.len()));
                                (head + &text).into_bytes()
                            };
                            sent += 1;
                            last = format!("t-{sent}");
                            let case = format!("{wire:?} {streamed} {kind} {place} {plant:?}");

                            exchange(&rig, client, &last, &body, &case).await;

                            assert_shown(&rig, &BTreeSet::new(), &case).await;
                        }
                    }
                }
            })
            .await;

            let case = format!("{wire:?} streamed={streamed}");
            assert_eq!(rig.calls(), [sent], "{case}: every reply was read");
            assert_eq!(
                compared(&rig),
                0,
                "{case}: a translated reply is not compared"
            );
            assert_no_new_mark(&rig, &lines, &last, &case).await;
        }
    }
}

/// Response headers routectl reads or logs, and one it does not know.
const REPLY_HEADERS: [&str; 17] = [
    "content-type",
    "x-request-id",
    "request-id",
    "x-oai-request-id",
    "cf-ray",
    "retry-after",
    "retry-after-ms",
    "x-amzn-errortype",
    "anthropic-ratelimit-unified-status",
    "anthropic-ratelimit-unified-reset",
    "anthropic-ratelimit-unified-representative-claim",
    "x-ratelimit-remaining-tokens",
    "x-codex-active-limit",
    "x-codex-plan-type",
    "x-codex-primary-used-percent",
    "set-cookie",
    "x-zq7x",
];

#[tokio::test]
async fn no_header_a_provider_sends_reaches_the_list() {
    for wire in WIRES {
        for streamed in [false, true] {
            let (client, body) = translated(wire);
            let body = body(streamed);
            let answer = Arc::new(Mutex::new(Vec::new()));
            let target = Target::new(wire, Answer::Shared(Arc::clone(&answer)));
            let rig = Rig::start(&[target]).await;
            let reply = reply_with_a_call(wire, streamed);
            let healthy = reply_bytes(wire, &reply, "", None);
            let refused = head(500, "application/json", Some(2)).into_bytes();
            let refused = [refused, b"{}".to_vec()].concat();
            let mut last = String::new();
            let ((), lines) = with_capture(async {
                for (n, name) in REPLY_HEADERS.into_iter().enumerate() {
                    for (kind, bytes) in [("reply", &healthy), ("refusal", &refused)] {
                        let line_end = bytes.iter().position(|b| *b == b'\n').expect("a line") + 1;
                        let (status, rest) = bytes.split_at(line_end);
                        let header = format!("{name}: {}\r\n", MARKERS[0]).into_bytes();
                        *answer.lock() = [status, &header, rest].concat();
                        last = format!("h-{n}-{kind}");
                        let case = format!("{wire:?} streamed={streamed} {kind} {name}");

                        exchange(&rig, client, &last, &body, &case).await;

                        assert_shown(&rig, &BTreeSet::new(), &case).await;
                    }
                }
            })
            .await;

            assert_eq!(rig.calls(), [2 * REPLY_HEADERS.len()]);
            assert_no_new_mark(&rig, &lines, &last, &format!("{wire:?} {streamed}")).await;
        }
    }
}
