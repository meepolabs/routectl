//! What a client receives when a Responses upstream refuses: each of the
//! three real ingresses, streamed and whole, over the real openai-responses
//! egress reading synthetic SSE from a loopback mock, with the outcome the
//! ledger records once the reply has ended.

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use routectl_router::{AliasValue, ModelEntry, ProviderEntry};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, open};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::stream_refusal_settle_tests::{
    CLEAN, Lane, NICKNAME, REASONING_THEN_REFUSAL, REFUSAL, REFUSAL_ONLY, Reply, TEXT_THEN_REFUSAL,
    build_router, config, data_lines, headers, responses_body, responses_wire,
};
use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Client {
    Chat,
    Messages,
    Responses,
}

/// What one request left behind: the client's body and the ledger's
/// `(outcome, error_class)`.
struct Exchange {
    status: u16,
    body: String,
    recorded: (String, Option<String>),
}

fn request_body(client: Client, stream: bool) -> Bytes {
    let body = match client {
        Client::Responses => json!({"model": NICKNAME, "stream": stream, "input": "q"}),
        Client::Chat | Client::Messages => json!({
            "model": NICKNAME, "stream": stream, "max_tokens": 16,
            "messages": [{"role": "user", "content": "q"}]
        }),
    };
    Bytes::from(serde_json::to_vec(&body).expect("request body"))
}

/// One request from `client`, answered by an upstream that sends `wire`.
async fn exchange(client: Client, stream: bool, wire: String) -> Exchange {
    let tmp = TempDir::new().expect("tempdir");
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(wire),
        )
        .mount(&upstream)
        .await;
    let lane = Lane::ResponsesOverResponses;
    let router = build_router(config(lane, &upstream.uri()), tmp.path()).await;
    let ledger = tmp.path().join("usage.db");
    let (handle, writer) = start_writer(ledger.clone(), CHANNEL_CAPACITY, 0);
    let state =
        AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle.clone());
    let body = Ok(request_body(client, stream));
    let resp = match client {
        Client::Chat => ingress_handle(state, headers(), None, body, OpenAiIngress).await,
        Client::Messages => ingress_handle(state, headers(), None, body, AnthropicIngress).await,
        Client::Responses => ingress_handle(state, headers(), None, body, ResponsesIngress).await,
    };
    let status = resp.status().as_u16();
    let body = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("client body");
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let recorded = open(&ledger)
        .expect("open ledger")
        .conn()
        .query_row("SELECT outcome, error_class FROM requests", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .expect("one request row");
    Exchange {
        status,
        body: String::from_utf8(body.to_vec()).expect("utf-8 body"),
        recorded,
    }
}

// --- reading the client's stream --------------------------------------------

/// The payloads of a Responses client's stream, after checking that its
/// `sequence_number`s are dense from zero.
fn responses_events(body: &str) -> Vec<Value> {
    let events: Vec<Value> = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).expect("event json"))
        .collect();
    for (at, event) in events.iter().enumerate() {
        assert_eq!(event["sequence_number"], json!(at), "{event}");
    }
    events
}

/// One line per event after the opening envelope: its type, output index,
/// content index and text, `-` for one the event does not carry.
fn outline(events: &[Value]) -> Vec<String> {
    let cell = |value: Option<&Value>| value.map_or_else(|| "-".to_owned(), Value::to_string);
    events
        .iter()
        .filter(|event| event.get("response").is_none())
        .map(|event| {
            let kind = event["type"].as_str().expect("type");
            let part = event.get("part");
            let text = ["delta", "text", "refusal"]
                .iter()
                .find_map(|key| event.get(*key).or_else(|| part?.get(*key)));
            format!(
                "{} {} {} {}",
                kind.trim_start_matches("response."),
                cell(event.get("output_index")),
                cell(event.get("content_index")),
                cell(text)
            )
        })
        .collect()
}

/// The output of the stream's one `response.completed`.
fn completed_output(events: &[Value]) -> Value {
    let last = events.last().expect("events");
    assert_eq!(last["type"], "response.completed", "{last}");
    last["response"]["output"].clone()
}

fn whole_output(body: &str) -> Value {
    serde_json::from_str::<Value>(body).expect("whole body")["output"].clone()
}

fn recorded_ok() -> (String, Option<String>) {
    ("ok".to_owned(), None)
}

// --- a Responses client -----------------------------------------------------

const TEXT_PART: [&str; 5] = [
    r#"content_part.added 0 0 """#,
    r#"output_text.delta 0 0 "Here is""#,
    r#"output_text.done 0 0 "Here is""#,
    r#"content_part.done 0 0 "Here is""#,
    "output_item.done 0 - -",
];

const REASONING_ITEM: [&str; 6] = [
    "output_item.added 0 - -",
    r#"reasoning_summary_part.added 0 - """#,
    r#"reasoning_summary_text.delta 0 - "thinking""#,
    r#"reasoning_summary_text.done 0 - "thinking""#,
    r#"reasoning_summary_part.done 0 - "thinking""#,
    "output_item.done 0 - -",
];

/// The events of a refusal part at `content` of the item at `output`.
fn refusal_part(output: u32, content: u32, deltas: &[&str]) -> Vec<String> {
    let whole = deltas.concat();
    let mut lines = vec![format!(r#"content_part.added {output} {content} """#)];
    lines.extend(
        deltas
            .iter()
            .map(|delta| format!(r#"refusal.delta {output} {content} "{delta}""#)),
    );
    lines.push(format!(r#"refusal.done {output} {content} "{whole}""#));
    lines.push(format!(r#"content_part.done {output} {content} "{whole}""#));
    lines
}

fn strings(lines: &[&str]) -> Vec<String> {
    lines.iter().map(ToString::to_string).collect()
}

/// A streamed refusal reaches a Responses client as a `refusal` part of its
/// message item, in the protocol's event order, whichever way the upstream
/// carried it, and the completed body equals the whole reply's.
#[tokio::test]
async fn a_streamed_refusal_reaches_a_responses_client_as_a_native_part() {
    let added = "output_item.added 0 - -".to_owned();
    let done = "output_item.done 0 - -".to_owned();
    let rows = [
        (
            "text alone (control)",
            CLEAN,
            [vec![added.clone()], strings(&TEXT_PART)].concat(),
        ),
        (
            "refusal alone",
            REFUSAL_ONLY,
            [
                vec![added.clone()],
                refusal_part(0, 0, &[REFUSAL]),
                vec![done.clone()],
            ]
            .concat(),
        ),
        (
            "reasoning then refusal",
            REASONING_THEN_REFUSAL,
            [
                strings(&REASONING_ITEM),
                vec!["output_item.added 1 - -".to_owned()],
                refusal_part(1, 0, &[REFUSAL]),
                vec!["output_item.done 1 - -".to_owned()],
            ]
            .concat(),
        ),
        (
            "text then refusal",
            TEXT_THEN_REFUSAL,
            [
                vec![added],
                strings(&TEXT_PART[..4]),
                refusal_part(0, 1, &[REFUSAL]),
                vec![done],
            ]
            .concat(),
        ),
    ];
    let mut failures = Vec::new();
    for (name, reply, expected) in rows {
        for refusal_events in [true, false] {
            // Arrange
            let name = format!("{name}, refusal events {refusal_events}");
            let reply = Reply {
                refusal_events,
                ..reply
            };

            // Act
            let streamed = Box::pin(exchange(Client::Responses, true, responses_wire(reply))).await;
            let whole = Box::pin(exchange(Client::Responses, false, responses_wire(reply))).await;

            // Assert
            assert_eq!(whole.recorded, recorded_ok(), "{name}: whole");
            if streamed.status != 200 {
                failures.push(format!("{name}: status {}", streamed.status));
                continue;
            }
            assert_eq!(streamed.recorded, recorded_ok(), "{name}: streamed");
            let events = responses_events(&streamed.body);
            let got = outline(&events);
            if got != expected {
                failures.push(format!("{name}: events {got:#?}"));
            }
            let (output, want) = (completed_output(&events), whole_output(&whole.body));
            if output != want {
                failures.push(format!("{name}: completed {output}, whole {want}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn message(content: Value) -> Value {
    json!({"type": "message", "id": "msg_1", "role": "assistant",
           "status": "completed", "content": content})
}

fn refusal(text: &str) -> Value {
    json!({"type": "refusal", "refusal": text})
}

fn output_text(text: &str) -> Value {
    json!({"type": "output_text", "text": text, "annotations": []})
}

fn delta(kind: &str, content_index: u32, text: &str) -> Value {
    json!({"type": format!("response.{kind}.delta"), "output_index": 0,
           "item_id": "msg_1", "content_index": content_index, "delta": text})
}

fn refusal_done(content_index: u32, text: &str) -> Value {
    json!({"type": "response.refusal.done", "output_index": 0,
           "item_id": "msg_1", "content_index": content_index, "refusal": text})
}

fn item_added() -> Value {
    json!({"type": "response.output_item.added", "output_index": 0,
           "item": {"type": "message", "id": "msg_1", "role": "assistant",
                    "status": "in_progress", "content": []}})
}

fn item_done(content: Value) -> Value {
    json!({"type": "response.output_item.done", "output_index": 0, "item": message(content)})
}

/// The item a client gets for refusal text that named no open message item.
fn unnamed_message(content: Value) -> Value {
    let mut item = message(content);
    item.as_object_mut().expect("an item").remove("id");
    item
}

/// `event` without its `members`.
fn without(mut event: Value, members: &[&str]) -> Value {
    for member in members {
        event.as_object_mut().expect("an event").remove(*member);
    }
    event
}

/// `event` with `member` set to `value`.
fn with(mut event: Value, member: &str, value: Value) -> Value {
    event[member] = value;
    event
}

/// `events` between the response's opening event and a completed body
/// whose output is `output`.
fn wire(events: Vec<Value>, output: Value) -> String {
    wire_ending("completed", events, output)
}

/// [`wire`] whose terminal event and body status are `status`.
fn wire_ending(status: &str, events: Vec<Value>, output: Value) -> String {
    let mut completed = responses_body(CLEAN, status);
    completed["output"] = output;
    if status == "incomplete" {
        completed["incomplete_details"] = json!({"reason": "max_output_tokens"});
    }
    let mut all = vec![json!({"type": "response.created",
                              "response": responses_body(CLEAN, "in_progress")})];
    all.extend(events);
    all.push(json!({"type": format!("response.{status}"), "response": completed}));
    data_lines(&all)
}

/// However the upstream spreads a refusal over its events, the client gets
/// its text once, and the parts keep the upstream's order. Text that names no
/// open message item gets an item of its own, never another item's place.
#[tokio::test]
async fn a_refusal_is_delivered_once_however_the_upstream_spreads_it() {
    let no = json!([refusal("no way")]);
    let full = json!([message(no.clone())]);
    let long_id = "m".repeat(1000);
    let long_message = |letter: &str, text: &str| {
        with(
            message(json!([refusal(text)])),
            "id",
            json!(letter.repeat(257)),
        )
    };
    let long_added = |index: u32, letter: &str| {
        let mut event = with(item_added(), "output_index", json!(index));
        event["item"]["id"] = json!(letter.repeat(257));
        event
    };
    let second = |mut event: Value| {
        event["output_index"] = json!(1);
        event["item"]["id"] = json!("msg_2");
        event
    };
    let apart = json!([
        unnamed_message(json!([refusal("no ")])),
        message(json!([refusal("way")]))
    ]);
    let alone = json!([unnamed_message(no.clone())]);
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1",
                      "name": "look", "arguments": "{}", "status": "completed"});
    let split = [
        item_added(),
        delta("refusal", 0, "no "),
        delta("refusal", 0, "way"),
    ];
    // (name, wire, the finished items the client is owed, refusal deltas)
    let rows = [
        (
            "split deltas, done, item and body",
            wire(
                [
                    split.to_vec(),
                    vec![refusal_done(0, "no way"), item_done(no.clone())],
                ]
                .concat(),
                full.clone(),
            ),
            full.clone(),
            vec!["no ", "way"],
        ),
        (
            "deltas with nothing after them",
            wire(split.to_vec(), json!([])),
            full.clone(),
            vec!["no ", "way"],
        ),
        (
            "done event alone",
            wire(vec![item_added(), refusal_done(0, "no way")], json!([])),
            full.clone(),
            vec!["no way"],
        ),
        (
            "finished item alone",
            wire(vec![item_added(), item_done(no.clone())], json!([])),
            full.clone(),
            vec!["no way"],
        ),
        (
            "completed body alone, item closed without it",
            wire(vec![item_added(), item_done(json!([]))], full.clone()),
            full.clone(),
            vec!["no way"],
        ),
        (
            "completed body alone, no item events",
            wire(Vec::new(), full.clone()),
            full.clone(),
            vec!["no way"],
        ),
        (
            "completed body naming another item id",
            wire(split.to_vec(), {
                let mut item = message(no.clone());
                item["id"] = json!("msg_other");
                json!([item])
            }),
            full.clone(),
            vec!["no ", "way"],
        ),
        (
            "deltas cut short of the done event",
            wire(
                vec![
                    item_added(),
                    delta("refusal", 0, "no "),
                    refusal_done(0, "no way"),
                ],
                full.clone(),
            ),
            full.clone(),
            vec!["no ", "way"],
        ),
        (
            "a delta after the done event",
            wire(
                vec![
                    item_added(),
                    refusal_done(0, "no way"),
                    delta("refusal", 0, "way"),
                ],
                full.clone(),
            ),
            json!([message(json!([refusal("no wayway")]))]),
            vec!["no way", "way"],
        ),
        (
            "refusal then text",
            wire(
                vec![
                    item_added(),
                    delta("refusal", 0, "no way"),
                    refusal_done(0, "no way"),
                    delta("output_text", 1, "but"),
                    item_done(json!([refusal("no way"), output_text("but")])),
                ],
                json!([message(json!([refusal("no way"), output_text("but")]))]),
            ),
            json!([message(json!([refusal("no way"), output_text("but")]))]),
            vec!["no way"],
        ),
        (
            "two refusal parts, non-ASCII",
            wire(
                vec![
                    item_added(),
                    delta("refusal", 0, "d\u{e9}sol\u{e9}"),
                    delta("refusal", 1, "no way"),
                ],
                json!([message(json!([
                    refusal("d\u{e9}sol\u{e9}"),
                    refusal("no way")
                ]))]),
            ),
            json!([message(json!([
                refusal("d\u{e9}sol\u{e9}"),
                refusal("no way")
            ]))]),
            vec!["d\u{e9}sol\u{e9}", "no way"],
        ),
        (
            "done, item and body that contradict the deltas",
            wire(
                [
                    split.to_vec(),
                    vec![
                        refusal_done(0, "never"),
                        item_done(json!([refusal("never")])),
                    ],
                ]
                .concat(),
                json!([message(json!([refusal("never")]))]),
            ),
            json!([message(json!([refusal("no waynever")]))]),
            vec!["no ", "way", "never"],
        ),
        (
            "done event after the item closed",
            wire(
                [
                    split.to_vec(),
                    vec![item_done(no.clone()), refusal_done(0, "no way")],
                ]
                .concat(),
                full.clone(),
            ),
            full.clone(),
            vec!["no ", "way"],
        ),
        (
            "done event after the item closed, with a refusal it never had",
            wire(
                vec![
                    item_added(),
                    delta("output_text", 0, "but"),
                    item_done(json!([output_text("but")])),
                    refusal_done(1, "no way"),
                ],
                json!([message(json!([output_text("but"), refusal("no way")]))]),
            ),
            json!([message(json!([output_text("but"), refusal("no way")]))]),
            vec!["no way"],
        ),
        (
            "refusal at a closed message's index, now an open reasoning item",
            wire(
                vec![
                    item_added(),
                    delta("refusal", 0, "no way"),
                    item_done(no.clone()),
                    json!({"type": "response.output_item.added", "output_index": 0,
                           "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
                    with(delta("refusal", 0, "nope"), "item_id", json!("rs_1")),
                ],
                full.clone(),
            ),
            json!([
                message(no.clone()),
                unnamed_message(json!([refusal("nope")]))
            ]),
            vec!["no way", "nope"],
        ),
        (
            "done event after the item closed, naming no item",
            wire(
                [
                    split.to_vec(),
                    vec![
                        item_done(no.clone()),
                        without(refusal_done(0, "no way"), &["output_index", "item_id"]),
                    ],
                ]
                .concat(),
                full.clone(),
            ),
            json!([message(no.clone()), unnamed_message(no.clone())]),
            vec!["no ", "way", "no way"],
        ),
        (
            "more of an open item's refusal, naming it by id only",
            wire(
                vec![
                    item_added(),
                    delta("refusal", 0, "no "),
                    without(delta("refusal", 0, "way"), &["output_index"]),
                ],
                json!([]),
            ),
            full.clone(),
            vec!["no ", "way"],
        ),
        (
            "no open item, item opens later and carries it",
            wire(
                vec![
                    delta("refusal", 0, "no "),
                    delta("refusal", 0, "way"),
                    refusal_done(0, "no way"),
                    item_added(),
                    item_done(no.clone()),
                ],
                full.clone(),
            ),
            alone.clone(),
            vec!["no ", "way"],
        ),
        (
            "no open item, item opens later and continues it",
            wire(
                vec![
                    delta("refusal", 0, "no "),
                    item_added(),
                    delta("refusal", 0, "way"),
                    refusal_done(0, "no way"),
                    item_done(no.clone()),
                ],
                full.clone(),
            ),
            apart.clone(),
            vec!["no ", "way"],
        ),
        (
            "no open item, item opens later with the whole text",
            wire(
                vec![
                    delta("refusal", 0, "no "),
                    item_added(),
                    refusal_done(0, "no way"),
                ],
                full.clone(),
            ),
            json!([
                unnamed_message(json!([refusal("no ")])),
                message(no.clone())
            ]),
            vec!["no ", "no way"],
        ),
        (
            "no open item, body repeats it with the same id",
            wire(vec![delta("refusal", 0, "no way")], full.clone()),
            alone.clone(),
            vec!["no way"],
        ),
        (
            "no open item, body repeats it with another id",
            wire(
                vec![delta("refusal", 0, "no way")],
                json!([with(message(no.clone()), "id", json!("msg_other"))]),
            ),
            alone.clone(),
            vec!["no way"],
        ),
        (
            "no open item, body repeats it with no id",
            wire(
                vec![delta("refusal", 0, "no way")],
                json!([unnamed_message(no.clone())]),
            ),
            alone.clone(),
            vec!["no way"],
        ),
        (
            "no open item, done event alone",
            wire(vec![refusal_done(0, "no way")], full.clone()),
            alone.clone(),
            vec!["no way"],
        ),
        (
            "finished item that never opened",
            wire(vec![item_done(no.clone())], full.clone()),
            alone.clone(),
            vec!["no way"],
        ),
        (
            "finished item with no output index",
            wire(
                vec![without(item_done(no.clone()), &["output_index"])],
                full.clone(),
            ),
            alone.clone(),
            vec!["no way"],
        ),
        (
            "naming no item while another message is open",
            wire(
                vec![
                    item_added(),
                    delta("output_text", 0, "but"),
                    without(delta("refusal", 1, "no way"), &["output_index", "item_id"]),
                    item_done(json!([output_text("but"), refusal("no way")])),
                ],
                json!([message(json!([output_text("but"), refusal("no way")]))]),
            ),
            json!([
                message(json!([output_text("but")])),
                unnamed_message(no.clone())
            ]),
            vec!["no way"],
        ),
        (
            "two refusals naming different unopened items, body repeats both",
            wire(
                vec![
                    delta("refusal", 0, "no way"),
                    with(
                        with(delta("refusal", 0, "nope"), "output_index", json!(1)),
                        "item_id",
                        json!("msg_2"),
                    ),
                ],
                json!([
                    message(no.clone()),
                    with(message(json!([refusal("nope")])), "id", json!("msg_2"))
                ]),
            ),
            json!([unnamed_message(json!([refusal("no way"), refusal("nope")]))]),
            vec!["no way", "nope"],
        ),
        (
            "no open item, body goes on with more",
            wire(vec![delta("refusal", 0, "no ")], full.clone()),
            json!([
                unnamed_message(json!([refusal("no ")])),
                message(no.clone())
            ]),
            vec!["no ", "no way"],
        ),
        (
            "no open item, item opens later with a longer refusal",
            wire(
                vec![
                    delta("refusal", 0, "no"),
                    item_added(),
                    item_done(no.clone()),
                ],
                full.clone(),
            ),
            json!([unnamed_message(json!([refusal("no")])), message(no.clone())]),
            vec!["no", "no way"],
        ),
        (
            "no open item, item opens later with another refusal",
            wire(
                vec![
                    delta("refusal", 0, "nope"),
                    item_added(),
                    item_done(no.clone()),
                ],
                full.clone(),
            ),
            json!([
                unnamed_message(json!([refusal("nope")])),
                message(no.clone())
            ]),
            vec!["nope", "no way"],
        ),
        (
            "no open item, two parts interleaved, body repeats both",
            wire(
                vec![
                    delta("refusal", 0, "no "),
                    refusal_done(1, "nope"),
                    delta("refusal", 0, "way"),
                    refusal_done(0, "no way"),
                ],
                json!([message(json!([refusal("no way"), refusal("nope")]))]),
            ),
            json!([unnamed_message(json!([
                refusal("no "),
                refusal("nope"),
                refusal("way")
            ]))]),
            vec!["no ", "nope", "way"],
        ),
        (
            "body starts with a message that never opened",
            wire(
                split.to_vec(),
                json!([
                    with(message(json!([refusal("nope")])), "id", json!("msg_0")),
                    message(no.clone())
                ]),
            ),
            json!([
                message(no.clone()),
                with(message(json!([refusal("nope")])), "id", json!("msg_0"))
            ]),
            vec!["no ", "way", "nope"],
        ),
        (
            "an id too long for a key, body repeats it",
            wire(
                vec![
                    with(
                        item_added(),
                        "item",
                        with(message(json!([])), "id", json!(long_id.clone())),
                    ),
                    delta("refusal", 0, "no way"),
                ],
                json!([with(message(no.clone()), "id", json!(long_id.clone()))]),
            ),
            json!([with(message(no.clone()), "id", json!(long_id))]),
            vec!["no way"],
        ),
        (
            "no open item, two items open later with the same refusal",
            wire(
                vec![
                    delta("refusal", 0, "no"),
                    item_added(),
                    item_done(json!([refusal("no")])),
                    second(item_added()),
                    second(item_done(json!([refusal("no")]))),
                ],
                json!([
                    message(json!([refusal("no")])),
                    with(message(json!([refusal("no")])), "id", json!("msg_2"))
                ]),
            ),
            json!([
                unnamed_message(json!([refusal("no")])),
                with(message(json!([refusal("no")])), "id", json!("msg_2"))
            ]),
            vec!["no", "no"],
        ),
        (
            "no open item, same refusal at two indices, body repeats both",
            wire(
                vec![
                    refusal_done(0, "no"),
                    with(refusal_done(0, "no"), "output_index", json!(1)),
                ],
                json!([
                    message(json!([refusal("no")])),
                    with(message(json!([refusal("no")])), "id", json!("msg_2"))
                ]),
            ),
            json!([unnamed_message(json!([refusal("no"), refusal("no")]))]),
            vec!["no", "no"],
        ),
        (
            "no open item, done event repeats it without an index",
            wire(
                vec![
                    delta("refusal", 0, "no way"),
                    without(refusal_done(0, "no way"), &["output_index", "item_id"]),
                ],
                full.clone(),
            ),
            alone.clone(),
            vec!["no way"],
        ),
        (
            "no open item, an item with its own deltas ends in the same text",
            wire(
                vec![
                    delta("refusal", 0, "no way"),
                    item_added(),
                    delta("refusal", 0, "no "),
                    refusal_done(0, "no way"),
                ],
                full.clone(),
            ),
            json!([unnamed_message(no.clone()), message(no.clone())]),
            vec!["no way", "no ", "way"],
        ),
        (
            "ids too long for a key, body leaves out the first message",
            wire(
                vec![
                    long_added(0, "a"),
                    delta("refusal", 0, "no way"),
                    long_added(1, "b"),
                ],
                json!([long_message("b", "nope")]),
            ),
            json!([long_message("a", "no way"), long_message("b", "nope")]),
            vec!["no way", "nope"],
        ),
        (
            "two messages sharing an id too long for a key",
            wire(
                vec![
                    long_added(0, "a"),
                    delta("refusal", 0, "no way"),
                    long_added(1, "a"),
                ],
                json!([long_message("a", "no way"), long_message("a", "nope")]),
            ),
            json!([long_message("a", "no way"), long_message("a", "nope")]),
            vec!["no way", "nope"],
        ),
        (
            "naming an open reasoning item",
            wire(
                vec![
                    json!({"type": "response.output_item.added", "output_index": 0,
                           "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
                    with(delta("refusal", 0, "no "), "item_id", json!("rs_1")),
                    with(delta("refusal", 0, "way"), "item_id", json!("rs_1")),
                    with(item_added(), "output_index", json!(1)),
                    with(item_done(no.clone()), "output_index", json!(1)),
                ],
                json!([{"type": "reasoning", "id": "rs_1", "summary": []}, message(no.clone())]),
            ),
            alone.clone(),
            vec!["no ", "way"],
        ),
        (
            "naming an open tool call",
            wire(
                vec![
                    json!({"type": "response.output_item.added", "output_index": 0,
                           "item": call.clone()}),
                    with(delta("refusal", 0, "no way"), "item_id", json!("fc_1")),
                    json!({"type": "response.output_item.done", "output_index": 0,
                           "item": call.clone()}),
                ],
                json!([call.clone(), message(no.clone())]),
            ),
            json!([unnamed_message(no), call]),
            vec!["no way"],
        ),
    ];
    assert_delivered(rows).await;
}

/// Check what a Responses client gets for each row of `(name, wire, the
/// finished items the client is owed, refusal deltas)`, live and in the
/// completed body.
async fn assert_delivered(
    rows: impl IntoIterator<Item = (&'static str, String, Value, Vec<&'static str>)>,
) {
    let mut failures = Vec::new();
    for (name, wire, want, deltas) in rows {
        // Act
        let out = Box::pin(exchange(Client::Responses, true, wire)).await;

        // Assert
        if out.status != 200 {
            failures.push(format!("{name}: status {}", out.status));
            continue;
        }
        let events = responses_events(&out.body);
        let of =
            |kind: &str| -> Vec<&Value> { events.iter().filter(|e| e["type"] == kind).collect() };
        let sent: Vec<_> = of("response.refusal.delta")
            .iter()
            .map(|e| e["delta"].as_str().unwrap_or_default().to_owned())
            .collect();
        let parts: Vec<_> = of("response.content_part.done")
            .iter()
            .map(|e| e["part"].clone())
            .collect();
        let items: Vec<_> = of("response.output_item.done")
            .iter()
            .map(|e| e["item"].clone())
            .collect();
        let opened: Vec<_> = of("response.output_item.added")
            .iter()
            .map(|e| e["output_index"].clone())
            .collect();
        let owed = want.as_array().expect("items");
        let content: Vec<_> = owed
            .iter()
            .filter_map(|item| item["content"].as_array())
            .flatten()
            .cloned()
            .collect();
        let indices: Vec<_> = (0..owed.len()).collect();
        for (what, got, want) in [
            ("deltas", json!(sent), json!(deltas)),
            ("opened items", json!(opened), json!(indices)),
            ("finished parts", json!(parts), json!(content)),
            ("finished items", json!(items), want.clone()),
            ("completed output", completed_output(&events), want),
        ] {
            if got != want {
                failures.push(format!("{name}: {what} {got}, want {want}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Refusal text that disagrees with what its part already said is shown after
/// it. A whole text the part has shown before is not shown again.
#[tokio::test]
async fn contradicting_refusal_text_is_shown_and_an_exact_repeat_is_not() {
    let part = |text: &str| json!([refusal(text)]);
    let one = |text: &str| json!([message(part(text))]);
    let unnamed = |event: Value| without(event, &["output_index", "item_id"]);
    let rows = [
        (
            "done contradicts a delta, nothing after it",
            wire(
                vec![
                    item_added(),
                    delta("refusal", 0, "no "),
                    refusal_done(0, "never"),
                ],
                json!([]),
            ),
            one("no never"),
            vec!["no ", "never"],
        ),
        (
            "two done events, nothing after them",
            wire(
                vec![
                    item_added(),
                    refusal_done(0, "first"),
                    refusal_done(0, "second"),
                ],
                json!([]),
            ),
            one("firstsecond"),
            vec!["first", "second"],
        ),
        (
            "delta after the done, nothing after it",
            wire(
                vec![
                    item_added(),
                    refusal_done(0, "no"),
                    delta("refusal", 0, " more"),
                ],
                json!([]),
            ),
            one("no more"),
            vec!["no", " more"],
        ),
        (
            "done contradicts a delta, item and body repeat the done",
            wire(
                vec![
                    item_added(),
                    delta("refusal", 0, "no "),
                    refusal_done(0, "never"),
                    item_done(part("never")),
                ],
                one("never"),
            ),
            one("no never"),
            vec!["no ", "never"],
        ),
        (
            "two done events, item repeats the first and body the second",
            wire(
                vec![
                    item_added(),
                    refusal_done(0, "first"),
                    refusal_done(0, "second"),
                    item_done(part("first")),
                ],
                one("second"),
            ),
            one("firstsecond"),
            vec!["first", "second"],
        ),
        (
            "delta after the done, item repeats the done and body all of it",
            wire(
                vec![
                    item_added(),
                    refusal_done(0, "no"),
                    delta("refusal", 0, " more"),
                    item_done(part("no")),
                ],
                one("no more"),
            ),
            one("no more"),
            vec!["no", " more"],
        ),
        (
            "delta after a second done, item repeats the two",
            wire(
                vec![
                    item_added(),
                    refusal_done(0, "first"),
                    refusal_done(0, "second"),
                    delta("refusal", 0, " more"),
                    item_done(part("second more")),
                ],
                one("firstsecond more"),
            ),
            one("firstsecond more"),
            vec!["first", "second", " more"],
        ),
        (
            "deltas after the done, a second done cuts them short and goes on",
            wire(
                vec![
                    item_added(),
                    refusal_done(0, "no"),
                    delta("refusal", 0, "ne"),
                    refusal_done(0, "never"),
                    item_done(part("never")),
                ],
                one("never"),
            ),
            one("nonever"),
            vec!["no", "ne", "ver"],
        ),
        (
            "body alone contradicts, non-ASCII",
            wire(
                vec![item_added(), delta("refusal", 0, "d\u{e9}sol\u{e9}")],
                one("d\u{e8}s"),
            ),
            one("d\u{e9}sol\u{e9}d\u{e8}s"),
            vec!["d\u{e9}sol\u{e9}", "d\u{e8}s"],
        ),
        (
            "two done events of no open item, body repeats the first",
            wire(
                vec![refusal_done(0, "first"), refusal_done(0, "second")],
                one("first"),
            ),
            json!([unnamed_message(part("firstsecond"))]),
            vec!["first", "second"],
        ),
        (
            "no open item, item repeats it, more follows, body repeats the item",
            wire(
                vec![
                    unnamed(delta("refusal", 0, "no")),
                    item_added(),
                    item_done(part("no")),
                    unnamed(delta("refusal", 0, " more")),
                ],
                one("no"),
            ),
            json!([unnamed_message(part("no more"))]),
            vec!["no", " more"],
        ),
        (
            "no open item, item repeats it, body goes on with more",
            wire(
                vec![
                    unnamed(delta("refusal", 0, "no")),
                    item_added(),
                    item_done(part("no")),
                ],
                one("no way"),
            ),
            json!([unnamed_message(part("no")), message(part("no way"))]),
            vec!["no", "no way"],
        ),
        (
            "no open item, item repeats it and then contradicts it",
            wire(
                vec![
                    unnamed(delta("refusal", 0, "no")),
                    item_added(),
                    refusal_done(0, "no"),
                    item_done(part("never")),
                ],
                one("never"),
            ),
            json!([unnamed_message(part("no")), message(part("never"))]),
            vec!["no", "never"],
        ),
    ];
    assert_delivered(rows).await;
}

/// An event or a body message speaks for the message its id and index name.
/// An id no message opened with does not make a repeat new text: the index
/// decides for an event, and in the body each copy the stream showed accounts
/// for one. Text that may be another message's is shown.
#[tokio::test]
async fn refusal_text_is_a_repeat_only_of_the_message_it_names() {
    let part = |text: &str| json!([refusal(text)]);
    let named = |id: &str, text: &str| with(message(part(text)), "id", json!(id));
    let at = |index: u32, id: &str, mut event: Value| {
        event["output_index"] = json!(index);
        let holder = if event.get("item").is_some() {
            &mut event["item"]["id"]
        } else {
            &mut event["item_id"]
        };
        *holder = json!(id);
        event
    };
    let empty = |index: u32, id: &str| {
        [
            at(index, id, item_added()),
            at(index, id, item_done(json!([]))),
        ]
    };
    let shown = |index: u32, id: &str, text: &str| {
        [
            at(index, id, item_added()),
            at(index, id, refusal_done(0, text)),
            at(index, id, item_done(part(text))),
        ]
    };
    let first = shown(0, "msg_1", "no").to_vec();
    // `first`, then a message that ends without text.
    let then_empty = |index: u32, id: &str| [first.clone(), empty(index, id).to_vec()].concat();
    let and = |mut events: Vec<Value>, last: Value| {
        events.push(last);
        events
    };
    let unattached = |event: Value| without(event, &["output_index", "item_id"]);
    let by_id = |id: &str, event: Value| without(at(0, id, event), &["output_index"]);
    let one = json!([named("msg_1", "no")]);
    let text = with(message(json!([output_text("hello")])), "id", json!("msg_1"));
    // A message with text, then one with the refusal "no".
    let text_then_refusal = [
        vec![
            item_added(),
            delta("output_text", 0, "hello"),
            item_done(json!([output_text("hello")])),
        ],
        shown(1, "msg_r", "no").to_vec(),
    ]
    .concat();
    let text_and = |refused: Value| json!([text.clone(), refused]);
    // `first`, then a message the stream leaves at "ne".
    let then_cut_short = |added: Value| {
        let mut more = at(1, "msg_2", delta("refusal", 0, "ne"));
        more["item_id"] = added["item"]["id"].clone();
        [first.clone(), vec![added, more]].concat()
    };
    let rows = [
        (
            "text of no message, then a message whose text starts with it",
            wire(
                vec![
                    unattached(delta("refusal", 0, "no")),
                    item_added(),
                    refusal_done(0, "no way"),
                ],
                json!([]),
            ),
            json!([unnamed_message(part("no")), named("msg_1", "no way")]),
            vec!["no", "no way"],
        ),
        (
            "same text from an item that never opened",
            wire(
                and(first.clone(), at(99, "msg_99", refusal_done(0, "no"))),
                json!([]),
            ),
            json!([named("msg_1", "no"), unnamed_message(part("no"))]),
            vec!["no", "no"],
        ),
        (
            "late repeat under a new id, at a closed message's index",
            wire(
                and(first.clone(), at(0, "msg_2", refusal_done(0, "no"))),
                json!([]),
            ),
            one.clone(),
            vec!["no"],
        ),
        (
            "other text under a new id, at a closed message's index",
            wire(
                and(first.clone(), at(0, "msg_2", refusal_done(0, "never"))),
                json!([]),
            ),
            json!([named("msg_1", "nonever")]),
            vec!["no", "never"],
        ),
        (
            "other text in deltas under a new id, at a closed message's index",
            wire(
                [
                    first.clone(),
                    vec![
                        at(0, "msg_2", delta("refusal", 0, "ne")),
                        at(0, "msg_2", delta("refusal", 0, "ver")),
                        at(0, "msg_2", refusal_done(0, "never")),
                    ],
                ]
                .concat(),
                json!([]),
            ),
            json!([named("msg_1", "nonever")]),
            vec!["no", "ne", "ver"],
        ),
        (
            "late repeat by id only",
            wire(
                and(
                    first.clone(),
                    without(refusal_done(0, "no"), &["output_index"]),
                ),
                json!([]),
            ),
            one.clone(),
            vec!["no"],
        ),
        (
            "late repeat by id at a reused index",
            wire(
                and(then_empty(0, "msg_2"), refusal_done(0, "no")),
                json!([]),
            ),
            one.clone(),
            vec!["no"],
        ),
        (
            "same text, id and index naming two messages",
            wire(
                and(
                    and(first.clone(), at(1, "msg_2", item_added())),
                    at(1, "msg_1", refusal_done(0, "no")),
                ),
                json!([]),
            ),
            json!([named("msg_1", "no"), unnamed_message(part("no"))]),
            vec!["no", "no"],
        ),
        (
            "late repeat by index only",
            wire(
                and(first.clone(), without(refusal_done(0, "no"), &["item_id"])),
                json!([]),
            ),
            one.clone(),
            vec!["no"],
        ),
        (
            "same text at a reused index, no id",
            wire(
                and(
                    then_empty(0, "msg_2"),
                    without(refusal_done(0, "no"), &["item_id"]),
                ),
                json!([]),
            ),
            json!([named("msg_1", "no"), unnamed_message(part("no"))]),
            vec!["no", "no"],
        ),
        (
            "same text from two items that never opened, at one index",
            wire(
                vec![
                    refusal_done(0, "no"),
                    at(0, "msg_2", refusal_done(0, "no")),
                    without(refusal_done(0, "no"), &["output_index"]),
                ],
                json!([]),
            ),
            json!([unnamed_message(part("no"))]),
            vec!["no"],
        ),
        (
            "a new id on each event of an item that never opened",
            wire(
                vec![
                    at(0, "msg_a", delta("refusal", 0, "no ")),
                    at(0, "msg_b", delta("refusal", 0, "way")),
                    at(0, "msg_c", refusal_done(0, "no way")),
                ],
                json!([]),
            ),
            json!([unnamed_message(part("no way"))]),
            vec!["no ", "way"],
        ),
        (
            "same text under two ids that never opened, no index",
            wire(
                vec![
                    by_id("msg_a", refusal_done(0, "no")),
                    by_id("msg_b", refusal_done(0, "no")),
                ],
                json!([]),
            ),
            json!([unnamed_message(part("no"))]),
            vec!["no"],
        ),
        (
            "a new id on each event of an item that never opened, no index",
            wire(
                vec![
                    by_id("msg_a", delta("refusal", 0, "no ")),
                    by_id("msg_b", delta("refusal", 0, "way")),
                    by_id("msg_c", refusal_done(0, "no way")),
                ],
                json!([]),
            ),
            json!([unnamed_message(part("no way"))]),
            vec!["no ", "way"],
        ),
        (
            "deltas with no id, then done with one, of an item that never opened",
            wire(
                vec![
                    without(delta("refusal", 0, "no "), &["item_id"]),
                    refusal_done(0, "no way"),
                    without(delta("refusal", 0, " at all"), &["item_id"]),
                ],
                json!([]),
            ),
            json!([unnamed_message(part("no way at all"))]),
            vec!["no ", "way", " at all"],
        ),
        (
            "older message's text at a reused index",
            wire(
                [
                    empty(0, "msg_1").to_vec(),
                    shown(0, "msg_2", "second").to_vec(),
                    vec![refusal_done(0, "first")],
                ]
                .concat(),
                json!([]),
            ),
            json!([named("msg_2", "second"), named("msg_1", "first")]),
            vec!["second", "first"],
        ),
        (
            "two messages share an id, the index tells them apart",
            wire(
                and(
                    then_empty(1, "msg_1"),
                    at(1, "msg_1", refusal_done(0, "no")),
                ),
                json!([]),
            ),
            json!([named("msg_1", "no"), named("msg_1", "no")]),
            vec!["no", "no"],
        ),
        (
            "two messages share an id, no index",
            wire(
                and(
                    then_empty(1, "msg_1"),
                    without(refusal_done(0, "no"), &["output_index"]),
                ),
                json!([]),
            ),
            json!([named("msg_1", "no"), unnamed_message(part("no"))]),
            vec!["no", "no"],
        ),
        (
            "body leaves out one of two messages sharing an id",
            wire(then_empty(1, "msg_1"), json!([named("msg_1", "second")])),
            json!([named("msg_1", "no"), named("msg_1", "second")]),
            vec!["no", "second"],
        ),
        (
            "body leaves out one of two messages sharing an id, same text",
            wire(then_empty(1, "msg_1"), json!([named("msg_1", "no")])),
            one.clone(),
            vec!["no"],
        ),
        (
            "body leaves out a message and gives no id",
            wire(
                then_empty(1, "msg_2"),
                json!([unnamed_message(part("second"))]),
            ),
            json!([named("msg_1", "no"), unnamed_message(part("second"))]),
            vec!["no", "second"],
        ),
        (
            "body leaves out a message and gives no id, same text",
            wire(then_empty(1, "msg_2"), json!([unnamed_message(part("no"))])),
            one.clone(),
            vec!["no"],
        ),
        (
            "body has an unknown id beside a known one",
            wire(
                then_empty(1, "msg_2"),
                json!([
                    named("msg_unknown", "second"),
                    with(message(json!([])), "id", json!("msg_2"))
                ]),
            ),
            json!([named("msg_1", "no"), named("msg_unknown", "second")]),
            vec!["no", "second"],
        ),
        (
            "body has an unknown id beside a known one, same text",
            wire(
                then_empty(1, "msg_2"),
                json!([
                    named("msg_unknown", "no"),
                    with(message(json!([])), "id", json!("msg_2"))
                ]),
            ),
            one.clone(),
            vec!["no"],
        ),
        (
            "body lists the text and the refusal, ids unchanged",
            wire(text_then_refusal.clone(), text_and(named("msg_r", "no"))),
            text_and(named("msg_r", "no")),
            vec!["no"],
        ),
        (
            "body lists the text, and the refusal under a new id",
            wire(text_then_refusal.clone(), text_and(named("msg_x", "no"))),
            text_and(named("msg_r", "no")),
            vec!["no"],
        ),
        (
            "body leaves out the text and has the refusal under a new id",
            wire(text_then_refusal.clone(), json!([named("msg_x", "no")])),
            text_and(named("msg_r", "no")),
            vec!["no"],
        ),
        (
            "body has the refusal under a new id, at another part",
            wire(
                text_then_refusal,
                json!([with(
                    message(json!([output_text("hello"), refusal("no")])),
                    "id",
                    json!("msg_x")
                )]),
            ),
            json!([text, named("msg_r", "no"), named("msg_x", "no")]),
            vec!["no", "no"],
        ),
        (
            "body has the refusal under two new ids, the stream showed one",
            wire(
                first.clone(),
                json!([named("msg_a", "no"), named("msg_b", "no")]),
            ),
            json!([named("msg_1", "no"), named("msg_b", "no")]),
            vec!["no", "no"],
        ),
        (
            "body has the refusal under a new id and then under its own",
            wire(
                first.clone(),
                json!([named("msg_x", "no"), named("msg_1", "no")]),
            ),
            json!([named("msg_1", "no"), named("msg_x", "no")]),
            vec!["no", "no"],
        ),
        (
            "body has text begun before its message opened, under a new id",
            wire(
                [
                    vec![
                        delta("refusal", 0, "no "),
                        item_added(),
                        delta("refusal", 0, "way"),
                        item_done(json!([])),
                    ],
                    empty(1, "msg_2").to_vec(),
                ]
                .concat(),
                json!([named("msg_x", "no way")]),
            ),
            json!([unnamed_message(part("no ")), named("msg_1", "way")]),
            vec!["no ", "way"],
        ),
        (
            "body leaves out one of two messages that share a text, new id",
            wire(
                [
                    first.clone(),
                    vec![
                        at(1, "msg_2", item_added()),
                        at(1, "msg_2", refusal_done(0, "no")),
                        at(1, "msg_2", refusal_done(1, "never")),
                    ],
                ]
                .concat(),
                json!([with(
                    message(json!([refusal("no"), refusal("never")])),
                    "id",
                    json!("msg_x")
                )]),
            ),
            json!([
                named("msg_1", "no"),
                with(
                    message(json!([refusal("no"), refusal("never")])),
                    "id",
                    json!("msg_2")
                )
            ]),
            vec!["no", "no", "never"],
        ),
        (
            "body gives every message a new id and goes on with the last",
            wire(
                then_cut_short(at(1, "msg_2", item_added())),
                json!([named("msg_a", "no"), named("msg_b", "never")]),
            ),
            json!([named("msg_1", "no"), named("msg_2", "never")]),
            vec!["no", "ne", "ver"],
        ),
        (
            "body gives an id to a message that opened without one, and goes on",
            wire(
                then_cut_short(with(
                    at(1, "", item_added()),
                    "item",
                    unnamed_message(json!([])),
                )),
                json!([named("msg_1", "no"), named("msg_2", "never")]),
            ),
            json!([named("msg_1", "no"), unnamed_message(part("never"))]),
            vec!["no", "ne", "ver"],
        ),
        (
            "body leaves out one id and goes on with that message",
            wire(
                then_cut_short(at(1, "msg_2", item_added())),
                json!([named("msg_1", "no"), unnamed_message(part("never"))]),
            ),
            json!([named("msg_1", "no"), named("msg_2", "never")]),
            vec!["no", "ne", "ver"],
        ),
    ];
    assert_delivered(rows).await;
}

/// Refusal text of no message that resumes after another message's text is
/// shown on both sides of it.
#[tokio::test]
async fn unattached_refusal_text_split_by_another_message_is_all_shown() {
    // Arrange
    let unattached = |event: Value| without(event, &["output_index", "item_id"]);
    let wire = wire(
        vec![
            unattached(delta("refusal", 0, "no ")),
            item_added(),
            delta("output_text", 0, "middle"),
            unattached(delta("refusal", 0, "way")),
        ],
        json!([]),
    );

    // Act
    let out = Box::pin(exchange(Client::Responses, true, wire)).await;

    // Assert
    let events = responses_events(&out.body);
    let finished: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "response.output_item.done")
        .map(|event| event["item"].clone())
        .collect();
    let part = |text: &str| json!([refusal(text)]);
    assert_eq!(
        finished,
        [
            unnamed_message(part("no ")),
            message(json!([output_text("middle")])),
            unnamed_message(part("way")),
        ]
    );
    let texts = completed_output(&events).to_string();
    for text in ["no ", "way", "middle"] {
        assert_eq!(texts.matches(text).count(), 1, "{text}: {texts}");
    }
}

// --- which target answers ----------------------------------------------------

const FALLBACK_TEXT: &str = "fallback answer";

/// What two requests in a row did to a two-target chain whose first target
/// opens its breaker on one failure.
#[derive(Debug, PartialEq, Eq)]
struct Walk {
    /// Whether each reply came from the fallback.
    from_fallback: [bool; 2],
    /// `(model, outcome, fallback_count)` of each ledger row.
    recorded: Vec<(String, String, i64)>,
    /// Calls the first target received: one means its breaker opened.
    primary_calls: usize,
}

async fn serve(route: &str, wire: String) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(wire),
        )
        .mount(&server)
        .await;
    server
}

/// Two streamed requests from a Responses client to `[m, fallback]`, whose
/// first target sends `wire`.
async fn walk(wire: String) -> Walk {
    let tmp = TempDir::new().expect("tempdir");
    let primary = serve("/responses", wire).await;
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c", "object": "chat.completion.chunk", "model": "up", "created": 1,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let fallback = serve(
        "/chat/completions",
        data_lines(&[
            chunk(json!({"content": FALLBACK_TEXT}), Value::Null),
            chunk(json!({}), json!("stop")),
        ]) + "data: [DONE]\n\n",
    )
    .await;
    let mut config = config(Lane::ResponsesOverResponses, &primary.uri());
    for entry in config.providers.values_mut() {
        entry.runtime.circuit_failures = Some(1);
    }
    config.providers.insert(
        "p2".into(),
        ProviderEntry::openai_compat(fallback.uri(), crate::test_secret::file_ref("k")),
    );
    config
        .models
        .insert("fallback".into(), ModelEntry::new("p2", "up"));
    config.aliases.insert(
        "chain".into(),
        AliasValue::Chain(vec![NICKNAME.into(), "fallback".into()]),
    );
    let router = build_router(config, tmp.path()).await;
    let ledger = tmp.path().join("usage.db");
    let (handle, writer) = start_writer(ledger.clone(), CHANNEL_CAPACITY, 0);
    let state =
        AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle.clone());
    let mut from_fallback = [false; 2];
    for (at, answered) in from_fallback.iter_mut().enumerate() {
        let body = json!({"model": "chain", "stream": true, "input": "q"}).to_string();
        let resp = ingress_handle(
            Arc::clone(&state),
            headers(),
            Some(RequestId(format!("r{at}"))),
            Ok(Bytes::from(body)),
            ResponsesIngress,
        )
        .await;
        assert_eq!(resp.status(), 200);
        let body = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        *answered = String::from_utf8_lossy(&body).contains(FALLBACK_TEXT);
    }
    drop(state);
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let db = open(&ledger).expect("open ledger");
    let recorded = db
        .conn()
        .prepare("SELECT model, outcome, fallback_count FROM requests ORDER BY rowid")
        .expect("prepare")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    Walk {
        from_fallback,
        recorded,
        primary_calls: primary.received_requests().await.map_or(0, |r| r.len()),
    }
}

/// A refusal is the first target's answer whether it came as deltas or only
/// in the finished item or the terminal body, and whether or not it named an
/// open message item. A stream with no content, or whose refusal events carry
/// no text, falls back and debits the breaker, and fails when there is nothing
/// to fall back to. So does plain text that names no open message item.
#[tokio::test]
async fn a_refusal_is_the_answer_and_an_empty_stream_still_falls_back() {
    let answered = || Walk {
        from_fallback: [false, false],
        recorded: vec![(NICKNAME.into(), "ok".into(), 0); 2],
        primary_calls: 2,
    };
    let fell_back = || Walk {
        from_fallback: [true, true],
        recorded: vec![("fallback".into(), "ok".into(), 1); 2],
        primary_calls: 1,
    };
    let failed = || (502, "upstream_error".to_owned());
    let body = json!([message(json!([refusal("no way")]))]);
    // (name, wire, the walk, status and outcome with no fallback)
    let rows = [
        (
            "refusal deltas",
            wire(
                vec![item_added(), delta("refusal", 0, "no way")],
                body.clone(),
            ),
            answered(),
            (200, "ok".to_owned()),
        ),
        (
            "refusal in the terminal body only",
            wire(Vec::new(), body.clone()),
            answered(),
            (200, "ok".to_owned()),
        ),
        (
            "refusal in an incomplete terminal body only",
            wire_ending("incomplete", Vec::new(), body),
            answered(),
            (200, "ok".to_owned()),
        ),
        (
            "refusal in the finished item only",
            wire(
                vec![item_added(), item_done(json!([refusal("no way")]))],
                json!([]),
            ),
            answered(),
            (200, "ok".to_owned()),
        ),
        (
            "no content at all",
            wire(Vec::new(), json!([])),
            fell_back(),
            failed(),
        ),
        (
            "an empty refusal delta alone",
            wire(vec![item_added(), delta("refusal", 0, "")], json!([])),
            fell_back(),
            failed(),
        ),
        (
            "an empty refusal done event alone",
            wire(vec![item_added(), refusal_done(0, "")], json!([])),
            fell_back(),
            failed(),
        ),
        (
            "a refusal done event whose text is null",
            wire(
                vec![
                    item_added(),
                    with(refusal_done(0, ""), "refusal", json!(null)),
                ],
                json!([]),
            ),
            fell_back(),
            failed(),
        ),
        (
            "a refusal done event whose text is an object",
            wire(
                vec![
                    item_added(),
                    with(refusal_done(0, ""), "refusal", json!({"text": "no way"})),
                ],
                json!([]),
            ),
            fell_back(),
            failed(),
        ),
        (
            "an empty refusal done event naming no open item",
            wire(vec![refusal_done(0, "")], json!([])),
            fell_back(),
            failed(),
        ),
        (
            "a refusal delta naming no open item",
            wire(vec![delta("refusal", 0, "no way")], json!([])),
            answered(),
            (200, "ok".to_owned()),
        ),
        (
            "a refusal done event naming no open item",
            wire(vec![refusal_done(0, "no way")], json!([])),
            answered(),
            (200, "ok".to_owned()),
        ),
        (
            "a text delta naming no open item (control)",
            wire(vec![delta("output_text", 0, "no way")], json!([])),
            fell_back(),
            failed(),
        ),
    ];
    let mut failures = Vec::new();
    for (name, wire, expected, alone_expected) in rows {
        // Act
        let walked = Box::pin(walk(wire.clone())).await;
        let alone = Box::pin(exchange(Client::Responses, true, wire)).await;

        // Assert
        if walked != expected {
            failures.push(format!("{name}: {walked:?}, want {expected:?}"));
        }
        let got = (alone.status, alone.recorded.0);
        if got != alone_expected {
            failures.push(format!("{name}, no fallback: {got:?}\n{}", alone.body));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The most refusal parts one stream carries.
const REFUSAL_PART_CAP: usize = 4096;

/// A refusal with more parts than one stream carries is still the first
/// target's answer. The client gets the parts up to the cap in a stream that
/// ends as any other: every item and part closed once, and one terminal event
/// whose body holds the parts that were streamed.
#[tokio::test]
async fn a_refusal_past_the_part_cap_is_the_answer_and_ends_normally() {
    let parts = |count: usize| -> Vec<Value> {
        (0..count).map(|at| refusal(&format!("no {at}"))).collect()
    };
    let body = |count: usize| wire(Vec::new(), json!([message(json!(parts(count)))]));
    let deltas = |count: usize| {
        let mut events = vec![item_added()];
        events.extend((0..count).map(|at| {
            let at = u32::try_from(at).expect("a part index");
            delta("refusal", at, &format!("no {at}"))
        }));
        wire(events, json!([]))
    };
    for (name, wire) in [
        ("body at the cap (control)", body(REFUSAL_PART_CAP)),
        ("body past the cap", body(REFUSAL_PART_CAP + 1)),
        ("deltas at the cap (control)", deltas(REFUSAL_PART_CAP)),
        ("deltas past the cap", deltas(REFUSAL_PART_CAP + 1)),
    ] {
        // Act
        let walked = Box::pin(walk(wire.clone())).await;
        let out = Box::pin(exchange(Client::Responses, true, wire)).await;

        // Assert
        let answered = Walk {
            from_fallback: [false, false],
            recorded: vec![(NICKNAME.into(), "ok".into(), 0); 2],
            primary_calls: 2,
        };
        assert_eq!(walked, answered, "{name}");
        assert_eq!((out.status, out.recorded), (200, recorded_ok()), "{name}");
        let events = responses_events(&out.body);
        let terminal: Vec<_> = events
            .iter()
            .enumerate()
            .filter(|(_, event)| {
                let kind = event["type"].as_str().unwrap_or_default();
                [
                    "response.completed",
                    "response.incomplete",
                    "response.failed",
                    "error",
                ]
                .contains(&kind)
            })
            .map(|(at, event)| (at, event["type"].clone()))
            .collect();
        let last = (events.len() - 1, json!("response.completed"));
        assert_eq!(terminal, [last], "{name}");
        let places = |kind: &str| -> Vec<(Option<u64>, Option<u64>)> {
            events
                .iter()
                .filter(|event| event["type"] == kind)
                .map(|event| {
                    (
                        event["output_index"].as_u64(),
                        event["content_index"].as_u64(),
                    )
                })
                .collect()
        };
        let every_part: Vec<_> = (0..REFUSAL_PART_CAP as u64)
            .map(|at| (Some(0), Some(at)))
            .collect();
        for (kind, want) in [
            ("response.output_item.added", &vec![(Some(0), None)]),
            ("response.output_item.done", &vec![(Some(0), None)]),
            ("response.content_part.added", &every_part),
            ("response.refusal.done", &every_part),
            ("response.content_part.done", &every_part),
        ] {
            assert!(
                places(kind) == *want,
                "{name}: {kind} is not once per place"
            );
        }
        let owed = json!([message(json!(parts(REFUSAL_PART_CAP)))]);
        assert!(
            completed_output(&events) == owed,
            "{name}: completed output"
        );
    }
}

// --- Chat and Messages clients ----------------------------------------------

/// The refusal text `client` is shown: a Messages client reads it as text.
fn refusal_shown(client: Client, streamed: bool, body: &str) -> String {
    if !streamed {
        let reply: Value = serde_json::from_str(body).expect("whole body");
        let blocks = reply["content"].as_array().into_iter().flatten();
        return match client {
            Client::Messages => blocks.filter_map(|block| block["text"].as_str()).collect(),
            _ => {
                let message = &reply["choices"][0]["message"];
                assert!(message["content"].is_null(), "{message}");
                message["refusal"].as_str().unwrap_or_default().to_owned()
            }
        };
    }
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter_map(|event| {
            let text = match client {
                Client::Messages => &event["delta"]["text"],
                _ => &event["choices"][0]["delta"]["refusal"],
            };
            text.as_str().map(str::to_owned)
        })
        .collect()
}

/// However a Responses upstream spreads a refusal over its events, a Chat and
/// a Messages client read its text once, whole and streamed. A whole reply is
/// read from the terminal body, so the rows whose body is empty are streamed
/// only: there one kind of event is the only source of the text.
#[tokio::test]
async fn chat_and_messages_clients_get_a_refusal_once_however_it_is_spread() {
    let no = json!([refusal("no way")]);
    let full = json!([message(no.clone())]);
    let deltas = vec![
        item_added(),
        delta("refusal", 0, "no "),
        delta("refusal", 0, "way"),
    ];
    let done = vec![item_added(), refusal_done(0, "no way")];
    let item = vec![item_added(), item_done(no.clone())];
    let all = [
        deltas.clone(),
        vec![refusal_done(0, "no way"), item_done(no)],
    ]
    .concat();
    let two_parts = json!([message(json!([refusal("no "), refusal("way")]))]);
    // (name, events, terminal output)
    let rows = [
        ("deltas, done, item and body", all, full.clone()),
        ("deltas and body", deltas.clone(), full.clone()),
        ("done event and body", done.clone(), full.clone()),
        ("finished item and body", item.clone(), full.clone()),
        ("deltas alone", deltas, json!([])),
        ("done event alone", done, json!([])),
        ("finished item alone", item, json!([])),
        ("body alone", Vec::new(), full),
        ("two parts in the body", Vec::new(), two_parts),
    ];
    for (name, events, output) in rows {
        for client in [Client::Chat, Client::Messages] {
            for streamed in [false, true] {
                if !streamed && output == json!([]) {
                    continue;
                }
                // Act
                let wire = wire(events.clone(), output.clone());
                let got = Box::pin(exchange(client, streamed, wire)).await;

                // Assert
                let name = format!("{client:?}, streamed {streamed}, {name}");
                assert_eq!((got.status, got.recorded), (200, recorded_ok()), "{name}");
                assert_eq!(
                    refusal_shown(client, streamed, &got.body),
                    "no way",
                    "{name}: {}",
                    got.body
                );
            }
        }
    }
}

/// All the text a stream shows `client`, refusal text included.
fn text_shown(client: Client, body: &str) -> String {
    let texts = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter_map(|event| {
            let delta = &event["choices"][0]["delta"];
            let text = match client {
                Client::Messages => event["delta"]["text"].as_str(),
                Client::Chat => delta["refusal"].as_str().or(delta["content"].as_str()),
                Client::Responses => ["response.output_text.delta", "response.refusal.delta"]
                    .contains(&event["type"].as_str()?)
                    .then(|| event["delta"].as_str())
                    .flatten(),
            };
            text.map(str::to_owned)
        });
    texts.collect()
}

/// An upstream that changes a message's id on the way, in a later event or in
/// its terminal body, still shows every client its refusal text once.
#[tokio::test]
async fn a_message_id_that_changes_does_not_repeat_the_refusal_for_any_client() {
    let at = |index: u32, id: &str, event: Value| {
        let mut event = with(event, "output_index", json!(index));
        let holder = if event.get("item").is_some() {
            &mut event["item"]["id"]
        } else {
            &mut event["item_id"]
        };
        *holder = json!(id);
        event
    };
    let part = || json!([refusal("no way")]);
    let named = |id: &str| with(message(part()), "id", json!(id));
    let hello = json!([output_text("hello")]);
    let text = message(hello.clone());
    let text_then_refusal = vec![
        at(0, "msg_1", item_added()),
        at(0, "msg_1", delta("output_text", 0, "hello")),
        at(0, "msg_1", item_done(hello)),
        at(1, "msg_2", item_added()),
        at(1, "msg_2", delta("refusal", 0, "no way")),
        at(1, "msg_2", item_done(part())),
    ];
    let late_done = [
        text_then_refusal.clone(),
        vec![at(1, "msg_new", refusal_done(0, "no way"))],
    ]
    .concat();
    let every_event = vec![
        at(0, "msg_a", item_added()),
        at(0, "msg_b", delta("refusal", 0, "no ")),
        at(0, "msg_c", delta("refusal", 0, "way")),
        at(0, "msg_d", refusal_done(0, "no way")),
        at(0, "msg_e", item_done(part())),
    ];
    // (name, events, terminal output, text shown)
    let rows = [
        (
            "one id throughout (control)",
            text_then_refusal.clone(),
            json!([text, named("msg_2")]),
            "hellono way",
        ),
        (
            "a new id in the body",
            text_then_refusal.clone(),
            json!([text, named("msg_new")]),
            "hellono way",
        ),
        (
            "a new id in a body that omits the text",
            text_then_refusal,
            json!([named("msg_new")]),
            "hellono way",
        ),
        (
            "a new id on a late done event",
            late_done,
            json!([text, named("msg_2")]),
            "hellono way",
        ),
        (
            "a new id on every event",
            every_event,
            json!([named("msg_f")]),
            "no way",
        ),
    ];
    let mut failures = Vec::new();
    for (name, events, output, expected) in rows {
        for client in [Client::Responses, Client::Chat, Client::Messages] {
            // Act
            let wire = wire(events.clone(), output.clone());
            let got = Box::pin(exchange(client, true, wire)).await;

            // Assert
            assert_eq!(got.status, 200, "{client:?}, {name}");
            let shown = text_shown(client, &got.body);
            if shown != expected {
                failures.push(format!("{client:?}, {name}: {shown:?}, want {expected:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
