//! The message items of a Responses upstream's reply, their content parts and
//! the sources those name in `annotations`, as each client receives them,
//! whole and streamed. Every request runs through the real `ingress_handle`
//! against a loopback stub.

use std::collections::BTreeMap;

use axum::http::StatusCode;
use routectl_providers::openai_responses::AuthKind;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::past_freeform_call_e2e_tests::{Answer, Client, Gateway, Target};
use super::reply_content_e2e_tests::{
    chat_reply, messages_reply, named_sse, received, request, responses_reply,
};
use super::zero_detection_tests::{
    Case, Ingress, case, event_payloads, responses_provider, undeclared,
};

const ANNOTATION_ADDED: &str = "response.output_text.annotation.added";

pub(super) fn source(name: &str, start: usize, end: usize) -> Value {
    json!({"type": "url_citation", "url": format!("https://example.com/{name}"),
           "title": "caf\u{e9}", "start_index": start, "end_index": end})
}

pub(super) fn text(text: &str, annotations: Value) -> Value {
    json!({"type": "output_text", "text": text, "annotations": annotations})
}

fn plain(content: &str) -> Value {
    text(content, json!([]))
}

fn refusal(text: &str) -> Value {
    json!({"type": "refusal", "refusal": text})
}

pub(super) fn message(id: Option<&str>, content: Vec<Value>) -> Value {
    let mut item = json!({"type": "message", "role": "assistant", "status": "completed",
                          "content": content});
    if let Some(id) = id {
        item["id"] = json!(id);
    }
    item
}

fn call() -> Value {
    json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "look",
           "arguments": "{\"q\":1}", "status": "completed"})
}

fn reasoning() -> Value {
    json!({"type": "reasoning", "id": "rs_1",
           "summary": [{"type": "summary_text", "text": "plan"}]})
}

pub(super) fn body(output: &[Value]) -> Value {
    json!({"id": "resp_1", "object": "response", "created_at": 1, "status": "completed",
           "error": null, "incomplete_details": null, "model": "m", "output": output,
           "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}})
}

/// Which events of a stream name the sources of a part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Named {
    Everywhere,
    Live,
    /// The closing events of the item, and not the part's own.
    ItemDone,
}

/// The events that stream `item` at `at`, as OpenAI sends them.
pub(super) fn item_events(at: usize, item: &Value, named: Named) -> Vec<Value> {
    let on = |mut event: Value| {
        event["output_index"] = json!(at);
        if event.get("item").is_none() && item.get("id").is_some() {
            event["item_id"] = item["id"].clone();
        }
        event
    };
    let bare = |mut item: Value| {
        for part in item["content"].as_array_mut().into_iter().flatten() {
            if part["type"] == "output_text" {
                part["annotations"] = json!([]);
            }
        }
        item
    };
    let mut opened = item.clone();
    let mut inner = Vec::new();
    match item["type"].as_str().expect("a type") {
        "message" => {
            opened["status"] = json!("in_progress");
            opened["content"] = json!([]);
            for (index, part) in item["content"]
                .as_array()
                .expect("parts")
                .iter()
                .enumerate()
            {
                inner.extend(part_events(index, part, named).into_iter().map(on));
            }
        }
        "function_call" => {
            opened["status"] = json!("in_progress");
            opened["arguments"] = json!("");
            let whole = &item["arguments"];
            inner.push(on(
                json!({"type": "response.function_call_arguments.delta", "delta": whole}),
            ));
            inner.push(on(
                json!({"type": "response.function_call_arguments.done", "arguments": whole}),
            ));
        }
        _ => {
            opened["summary"] = json!([]);
            let text = &item["summary"][0]["text"];
            inner.push(on(json!({"type": "response.reasoning_summary_part.added",
                "summary_index": 0, "part": {"type": "summary_text", "text": ""}})));
            inner.push(on(json!({"type": "response.reasoning_summary_text.delta",
                "summary_index": 0, "delta": text})));
            inner.push(on(json!({"type": "response.reasoning_summary_text.done",
                "summary_index": 0, "text": text})));
            inner.push(on(json!({"type": "response.reasoning_summary_part.done",
                "summary_index": 0, "part": item["summary"][0]})));
        }
    }
    let closed = if named == Named::Live {
        bare(item.clone())
    } else {
        item.clone()
    };
    let mut events = vec![on(
        json!({"type": "response.output_item.added", "item": opened}),
    )];
    events.extend(inner);
    events.push(on(
        json!({"type": "response.output_item.done", "item": closed}),
    ));
    events
}

fn part_events(index: usize, part: &Value, named: Named) -> Vec<Value> {
    let at = |mut event: Value| {
        event["content_index"] = json!(index);
        event
    };
    let (kind, member) = match part["type"].as_str() {
        Some("refusal") => ("refusal", "refusal"),
        Some("output_text") => ("output_text", "text"),
        _ => return Vec::new(),
    };
    let mut empty = part.clone();
    empty[member] = json!("");
    let mut done = part.clone();
    let mut sources = Vec::new();
    if kind == "output_text" {
        empty["annotations"] = json!([]);
        sources.clone_from(part["annotations"].as_array().expect("a list"));
        if named != Named::Everywhere {
            done["annotations"] = json!([]);
        }
    }
    let mut events = vec![at(
        json!({"type": "response.content_part.added", "part": empty}),
    )];
    if part[member] != "" {
        events.push(at(
            json!({"type": format!("response.{kind}.delta"), "delta": part[member]}),
        ));
    }
    if named != Named::ItemDone {
        for (nth, annotation) in sources.iter().enumerate() {
            events.push(at(
                json!({"type": ANNOTATION_ADDED, "annotation_index": nth,
                                  "annotation": annotation}),
            ));
        }
    }
    events.push(at(
        json!({"type": format!("response.{kind}.done"), member: part[member]}),
    ));
    events.push(at(
        json!({"type": "response.content_part.done", "part": done}),
    ));
    events
}

/// A stream that sends the `items` one after the other.
fn streamed_as(items: &[Value], named: Named) -> ResponseTemplate {
    let mut created = body(&[]);
    created["status"] = json!("in_progress");
    let mut frames = vec![json!({"type": "response.created", "response": created})];
    for (at, item) in items.iter().enumerate() {
        frames.extend(item_events(at, item, named));
    }
    frames.push(json!({"type": "response.completed", "response": body(items)}));
    named_sse(&frames)
}

fn asked(client: Ingress, streamed: bool, items: &[Value]) -> Case {
    asked_of(client, streamed, streamed_as(items, Named::Everywhere))
}

pub(super) fn asked_of(client: Ingress, streamed: bool, upstream: ResponseTemplate) -> Case {
    case(
        "message items",
        client,
        request(client, streamed),
        upstream,
        responses_provider,
    )
}

/// The output of a reply as a client reads it from the events alone, by
/// `output_index`, after checking that every event about a part names one that
/// is open or was, and that the closing events hold what was streamed, each
/// source named in an event of its own included.
pub(super) fn assembled(events: &[Value]) -> Vec<Value> {
    let mut texts: BTreeMap<(u64, u64), String> = BTreeMap::new();
    let mut done: BTreeMap<u64, Value> = BTreeMap::new();
    let mut parts_done: BTreeMap<(u64, u64), Value> = BTreeMap::new();
    let mut sources: BTreeMap<(u64, u64), Vec<Value>> = BTreeMap::new();
    for event in events {
        let at = event["output_index"].as_u64().unwrap_or_default();
        let part = (at, event["content_index"].as_u64().unwrap_or_default());
        match event["type"].as_str().unwrap_or_default() {
            "response.content_part.added" => {
                assert!(texts.insert(part, String::new()).is_none(), "{event}");
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                let more = event["delta"].as_str().expect("a delta");
                texts.get_mut(&part).expect("an open part").push_str(more);
            }
            ANNOTATION_ADDED => {
                assert!(texts.contains_key(&part), "no such part: {event}");
                let held = sources.entry(part).or_default();
                assert_eq!(event["annotation_index"], held.len(), "{event}");
                held.push(event["annotation"].clone());
            }
            "response.output_text.done" => assert_eq!(event["text"], texts[&part]),
            "response.refusal.done" => assert_eq!(event["refusal"], texts[&part]),
            "response.content_part.done" => {
                parts_done.insert(part, event["part"].clone());
            }
            "response.output_item.done" => {
                done.insert(at, event["item"].clone());
            }
            _ => {}
        }
    }
    for ((item, index), part) in &parts_done {
        let index = usize::try_from(*index).expect("an index");
        assert_eq!(done[item]["content"][index], *part, "part {item}/{index}");
    }
    for (at, part) in &parts_done {
        let named = sources.remove(at).unwrap_or_default();
        let listed = part["annotations"].as_array().cloned();
        assert_eq!(named, listed.unwrap_or_default(), "part {at:?}");
    }
    assert!(sources.is_empty(), "sources of no part: {sources:?}");
    done.into_values().collect()
}

fn completed_output(events: &[Value]) -> Vec<Value> {
    let last = events.last().expect("a last event");
    assert_eq!(last["type"], "response.completed");
    last["response"]["output"]
        .as_array()
        .expect("output")
        .clone()
}

fn whole_output(client: &[u8]) -> Vec<Value> {
    let body: Value = serde_json::from_slice(client).expect("a response");
    body["output"].as_array().expect("output").clone()
}

/// Replies whose items a Responses client gets back as the upstream sent
/// them.
fn replies() -> Vec<(&'static str, Vec<Value>)> {
    let cited = || {
        text(
            "caf\u{e9} \u{1f600} x",
            json!([source("a", 5, 6), source("b", 7, 8)]),
        )
    };
    let mut phased = message(None, vec![plain("one")]);
    phased["phase"] = json!("commentary");
    let mut final_answer = message(None, vec![text("two", json!([source("a", 0, 3)]))]);
    final_answer["phase"] = json!("final_answer");
    let with_id = |mut item: Value| {
        item["id"] = json!("msg_1");
        item
    };
    vec![
        (
            "one cited part",
            vec![message(Some("msg_1"), vec![cited()])],
        ),
        (
            "another kind of source",
            vec![message(
                Some("msg_1"),
                vec![text(
                    "a",
                    json!([
                {"type": "file_citation", "file_id": "file_1", "filename": "f", "index": 0},
                {"type": "zz_future", "deep": {"list": [1, null]}}]),
                )],
            )],
        ),
        (
            "two parts of one item",
            vec![message(
                Some("msg_1"),
                vec![cited(), text("tail", json!([source("c", 0, 4)]))],
            )],
        ),
        (
            "a refusal between two texts",
            vec![message(
                Some("msg_1"),
                vec![
                    cited(),
                    refusal("no"),
                    text("b", json!([source("c", 0, 1)])),
                ],
            )],
        ),
        (
            "two items",
            vec![
                message(Some("msg_1"), vec![plain("one")]),
                message(Some("msg_2"), vec![cited()]),
            ],
        ),
        (
            "two items with one id",
            vec![with_id(phased.clone()), with_id(final_answer.clone())],
        ),
        ("two items without an id", vec![phased, final_answer]),
        (
            "two items after a reasoning item, before a call",
            vec![
                reasoning(),
                message(Some("msg_1"), vec![cited()]),
                message(Some("msg_2"), vec![plain("two")]),
                call(),
            ],
        ),
    ]
}

#[tokio::test]
async fn a_responses_client_gets_every_message_item_part_and_source_back() {
    for (row, items) in replies() {
        // Act
        let whole = received(&asked(Ingress::Responses, false, &items)).await;
        let streamed = received(&asked(Ingress::Responses, true, &items)).await;

        // Assert
        let events = event_payloads(&streamed);
        assert_eq!(whole_output(&whole), items, "{row}, whole");
        assert_eq!(assembled(&events), items, "{row}, streamed");
        assert_eq!(completed_output(&events), items, "{row}, completed");
    }
}

/// A call or a reasoning item between two message items keeps them apart. A
/// whole reply lists reasoning first and calls last, as it does for any reply.
#[tokio::test]
async fn an_item_between_two_messages_does_not_join_them() {
    let first = message(Some("msg_1"), vec![text("a", json!([source("a", 0, 1)]))]);
    let second = message(Some("msg_2"), vec![text("b", json!([source("b", 0, 1)]))]);
    let rows = [
        (call(), [first.clone(), second.clone(), call()]),
        (reasoning(), [reasoning(), first.clone(), second.clone()]),
    ];
    for (between, expected) in rows {
        let items = [first.clone(), between, second.clone()];
        let whole = received(&asked(Ingress::Responses, false, &items)).await;
        assert_eq!(whole_output(&whole), expected);
        let streamed = received(&asked(Ingress::Responses, true, &items)).await;
        let of_messages = |output: Vec<Value>| -> Vec<Value> {
            let is_message = |item: &Value| item["type"] == "message";
            output.into_iter().filter(is_message).collect()
        };
        let events = event_payloads(&streamed);
        let messages = [first.clone(), second.clone()];
        assert_eq!(of_messages(assembled(&events)), messages);
        assert_eq!(of_messages(completed_output(&events)), messages);
    }
}

/// The reply compares clean with what the upstream sent, with nothing
/// declared for it.
#[tokio::test]
async fn message_items_parts_and_sources_leave_no_undeclared_difference() {
    for (row, items) in replies() {
        for streamed in [false, true] {
            let found = undeclared(asked(Ingress::Responses, streamed, &items)).await;
            assert_eq!(found, Vec::<String>::new(), "{row}, streamed={streamed}");
        }
    }
}

/// A reply cut at the token limit keeps its items and their sources, and ends
/// as unfinished.
#[tokio::test]
async fn an_unfinished_reply_keeps_its_items_and_sources() {
    let items = [
        message(Some("msg_1"), vec![text("one", json!([source("a", 0, 3)]))]),
        message(Some("msg_2"), vec![text("tw", json!([source("b", 0, 2)]))]),
    ];
    let reason = json!({"reason": "max_output_tokens"});
    let mut cut = body(&items);
    cut["status"] = json!("incomplete");
    cut["incomplete_details"] = reason.clone();
    let mut frames: Vec<Value> = (0..)
        .zip(&items)
        .flat_map(|(at, item)| item_events(at, item, Named::Everywhere))
        .collect();
    frames.push(json!({"type": "response.incomplete", "response": cut}));
    for streamed in [false, true] {
        // Act
        let probe = asked_of(Ingress::Responses, streamed, named_sse(&frames));
        let client = received(&probe).await;

        // Assert
        let reply: Value = if streamed {
            let events = event_payloads(&client);
            assert_eq!(assembled(&events), items);
            let last = events.last().expect("a last event");
            assert_eq!(last["type"], "response.incomplete");
            last["response"].clone()
        } else {
            serde_json::from_slice(&client).expect("a response")
        };
        assert_eq!(reply["output"], json!(items), "streamed={streamed}");
        assert_eq!(reply["status"], "incomplete", "streamed={streamed}");
        assert_eq!(reply["incomplete_details"], reason, "streamed={streamed}");
    }
}

/// The control for the clean comparison: a part of a type this gateway does not
/// keep is reported on the same lane, at its own place.
#[tokio::test]
async fn a_lost_part_beside_a_cited_one_is_reported() {
    let cited = text("a", json!([source("a", 0, 1)]));
    let items = [message(
        Some("msg_1"),
        vec![cited, json!({"type": "zz_part", "zz": 1})],
    )];
    let found = undeclared(asked_of(
        Ingress::Responses,
        false,
        streamed_as(&items, Named::Everywhere),
    ))
    .await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("/output/0/content/1"), "{found:?}");
}

/// A stream may name the sources in some of its events only. Each event the
/// client gets names what the upstream's own did.
#[tokio::test]
async fn a_stream_names_sources_in_the_events_its_upstream_did() {
    let parts = [
        ("one", json!([source("a", 0, 3)])),
        ("two", json!([source("b", 0, 3)])),
    ];
    let cited: Vec<Value> = parts.iter().map(|(t, a)| text(t, a.clone())).collect();
    let bare: Vec<Value> = parts.iter().map(|(t, _)| plain(t)).collect();
    // (where the upstream names them, live events, the closing item's content)
    let rows = [(Named::Live, 2, bare), (Named::ItemDone, 0, cited.clone())];
    for (named, live, content) in rows {
        // Arrange
        let items = [message(Some("msg_1"), cited.clone())];
        let probe = asked_of(Ingress::Responses, true, streamed_as(&items, named));

        // Act
        let events = event_payloads(&received(&probe).await);

        // Assert
        let added: Vec<Value> = events
            .iter()
            .filter(|event| event["type"] == ANNOTATION_ADDED)
            .map(|event| event["content_index"].clone())
            .collect();
        let expected: Vec<Value> = (0..live).map(|index| json!(index)).collect();
        assert_eq!(added, expected, "{named:?}");
        let output = [message(Some("msg_1"), content)];
        assert_eq!(completed_output(&events), output, "{named:?}");
    }
}

/// A part with no text, and an item with nothing else, are left out: a client
/// sends back what it got, and Claude refuses empty text. The parts after one
/// keep their sources, at their new position.
#[tokio::test]
async fn an_empty_part_is_left_out_and_the_next_keeps_its_sources() {
    let cited = || text("b", json!([source("a", 0, 1)]));
    let shown = vec![message(Some("msg_1"), vec![cited()])];
    let rows = [
        (
            "an empty part first",
            vec![message(Some("msg_1"), vec![plain(""), cited()])],
            shown.clone(),
        ),
        (
            "an item with an empty part, and one with none",
            vec![
                message(Some("msg_0"), vec![plain("")]),
                message(Some("msg_1"), vec![cited()]),
                message(Some("msg_2"), vec![]),
            ],
            shown,
        ),
        (
            "an item with no part before a call",
            vec![message(Some("msg_0"), vec![]), call()],
            vec![call()],
        ),
    ];
    for (row, items, shown) in rows {
        // Act
        let whole = received(&asked(Ingress::Responses, false, &items)).await;
        let streamed = received(&asked(Ingress::Responses, true, &items)).await;

        // Assert
        let events = event_payloads(&streamed);
        assert_eq!(whole_output(&whole), shown, "{row}, whole");
        assert_eq!(assembled(&events), shown, "{row}, streamed");
        assert_eq!(completed_output(&events), shown, "{row}, completed");
    }
}

/// The wire check still reports a part that was left out for being empty.
#[tokio::test]
async fn an_empty_part_left_out_is_reported() {
    let items = [message(Some("msg_1"), vec![plain(""), plain("b")])];
    for streamed in [false, true] {
        let found = undeclared(asked(Ingress::Responses, streamed, &items)).await;
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("/output/0/content/0 missing"),
            "{found:?}"
        );
    }
}

/// The live event for a source of a part that never gets text has no part to
/// name. It is left out, and shifts no other part's sources.
#[tokio::test]
async fn a_source_of_a_part_with_no_text_is_left_out_of_a_stream() {
    let empty = text("", json!([source("a", 0, 0)]));
    let cited = text("b", json!([source("b", 0, 1)]));
    let items = [message(Some("msg_1"), vec![empty, cited.clone()])];

    let streamed = received(&asked(Ingress::Responses, true, &items)).await;

    let shown = [message(Some("msg_1"), vec![cited])];
    assert_eq!(assembled(&event_payloads(&streamed)), shown);
}

/// A source sent ahead of its part's text waits for the part.
#[tokio::test]
async fn a_source_ahead_of_its_text_goes_out_once_its_part_is_open() {
    // Arrange
    let content = vec![plain("a"), text("b", json!([source("a", 0, 1)]))];
    let items = [message(Some("msg_1"), content)];
    let mut frames = item_events(0, &items[0], Named::Everywhere);
    let at = frames
        .iter()
        .position(|frame| frame["type"] == ANNOTATION_ADDED)
        .expect("a source");
    frames.swap(at - 1, at);
    frames.push(json!({"type": "response.completed", "response": body(&items)}));

    // Act
    let client = received(&asked_of(Ingress::Responses, true, named_sse(&frames))).await;

    // Assert
    assert_eq!(assembled(&event_payloads(&client)), items);
}

/// A part whose text goes on after another part began is shown in pieces. No
/// piece is the whole part, so none lists its sources.
#[tokio::test]
async fn a_part_that_comes_back_lists_no_sources() {
    // Arrange
    let cited = |content: &str| text(content, json!([source("a", 0, 2)]));
    let whole = message(Some("msg_1"), vec![cited("ac"), cited("b")]);
    let on = |index: usize, delta: &str| {
        json!({"type": "response.output_text.delta", "output_index": 0, "item_id": "msg_1",
               "content_index": index, "delta": delta})
    };
    let mut frames = item_events(0, &whole, Named::ItemDone);
    let done = frames.pop().expect("the item's end");
    frames.truncate(1);
    frames.extend([on(0, "a"), on(1, "b"), on(0, "c"), done]);
    frames.push(json!({"type": "response.completed", "response": body(&[whole])}));

    // Act
    let client = received(&asked_of(Ingress::Responses, true, named_sse(&frames))).await;

    // Assert
    let shown = vec![plain("a"), cited("b"), plain("c")];
    assert_eq!(
        completed_output(&event_payloads(&client)),
        [message(Some("msg_1"), shown)]
    );
}

/// Every source of a long list arrives, whole and streamed.
#[tokio::test]
async fn a_long_list_of_sources_arrives_whole() {
    let sources: Vec<Value> = (0..5_000).map(|n| source(&n.to_string(), 0, 1)).collect();
    let items = [message(
        Some("msg_1"),
        vec![text("a", json!(sources)), plain("b")],
    )];

    let whole = received(&asked(Ingress::Responses, false, &items)).await;
    let streamed = received(&asked(Ingress::Responses, true, &items)).await;

    assert!(whole_output(&whole) == items, "whole");
    let events = event_payloads(&streamed);
    assert!(assembled(&events) == items, "streamed");
    assert!(completed_output(&events) == items, "completed");
}

/// `annotations` that is no list names no source: the stream shows an empty
/// list.
#[tokio::test]
async fn annotations_that_are_no_list_stream_as_an_empty_one() {
    for odd in [Value::Null, json!(3), json!({"a": 1})] {
        // Arrange
        let mut frames = item_events(
            0,
            &message(Some("msg_1"), vec![plain("a")]),
            Named::Everywhere,
        );
        for frame in &mut frames {
            if frame["type"] == "response.content_part.done" {
                frame["part"]["annotations"] = odd.clone();
            }
            if frame["type"] == "response.output_item.done" {
                frame["item"]["content"][0]["annotations"] = odd.clone();
            }
        }
        frames.push(json!({"type": "response.completed", "response": body(&[])}));

        // Act
        let client = received(&asked_of(Ingress::Responses, true, named_sse(&frames))).await;

        // Assert
        let (items, _, _) = responses_reply(&client, true);
        assert_eq!(items, [message(None, vec![plain("a")])], "{odd}");
    }
}

/// A client of another format gets one text for the same reply, and nothing of
/// the items or their sources.
#[tokio::test]
async fn a_client_of_another_format_gets_the_text_alone() {
    let items = [
        message(
            Some("msg_1"),
            vec![text("one ", json!([source("a", 0, 3)])), plain("two ")],
        ),
        message(Some("msg_2"), vec![plain("three")]),
    ];
    for streamed in [false, true] {
        // Act
        let chat = received(&asked(Ingress::Chat, streamed, &items)).await;
        let messages = received(&asked(Ingress::Anthropic, streamed, &items)).await;

        // Assert
        let context = format!("streamed={streamed}");
        assert_eq!(
            chat_reply(&chat, streamed).content,
            "one two three",
            "{context}"
        );
        assert_eq!(
            messages_reply(&messages, streamed).0,
            [json!({"type": "text", "text": "one two three"})],
            "{context}"
        );
        for (client, bytes) in [("chat", chat), ("messages", messages)] {
            let bytes = String::from_utf8(bytes).expect("UTF-8");
            for trace in ["example.com", "annotation", "msg_1", "msg_2"] {
                assert!(!bytes.contains(trace), "{client}, {context}: {trace}");
            }
        }
    }
}

/// What `target` is sent for the turns between the first and the last, when a
/// Responses client sends `reply` back as it got it.
async fn next_turn(target: Target, reply: &[Value]) -> Value {
    let user = |text: &str| {
        json!({"type": "message", "role": "user",
               "content": [{"type": "input_text", "text": text}]})
    };
    let input = [&[user("go")], reply, &[user("next")]].concat();
    let gateway = Gateway::new(&[(target, Answer::Serves)], false).await;

    let answer = gateway
        .send(Client::Responses, &json!({"model": "a", "input": input}))
        .await;

    assert_eq!(answer.status, StatusCode::OK, "{target:?}: {}", answer.body);
    let sent: Value = serde_json::from_str(&gateway.received_text().await).expect("JSON");
    let turns = ["input", "messages", "contents"]
        .iter()
        .find_map(|name| sent[*name].as_array())
        .expect("a history");
    json!(turns[1..turns.len() - 1])
}

/// The next request keeps the message items and text parts of the reply apart
/// as each format can: a Converse turn holds the texts of both items.
#[tokio::test]
async fn a_reply_sent_back_keeps_its_items_and_parts_apart_in_every_format() {
    let reply = |items: &[&[&str]]| -> Vec<Value> {
        let part = |t: &&str| plain(t);
        (0..)
            .zip(items)
            .map(|(at, parts): (usize, _)| {
                let id = format!("msg_{at}");
                message(Some(&id), parts.iter().map(part).collect())
            })
            .collect()
    };
    let two_items = reply(&[&["a"], &["b"]]);
    let two_parts = reply(&[&["a", "b"]]);
    let typed = |t: &str| json!({"type": "text", "text": t});
    let bare = |t: &str| json!({"text": t});
    let output = |t: &str| json!({"type": "output_text", "text": t});
    let turn = |content: Vec<Value>| json!({"role": "assistant", "content": content});
    let model = |parts: Vec<Value>| json!({"role": "model", "parts": parts});
    let item =
        |content: Vec<Value>| json!({"type": "message", "role": "assistant", "content": content});
    let typed_turns = (
        json!([turn(vec![typed("a")]), turn(vec![typed("b")])]),
        json!([turn(vec![typed("a"), typed("b")])]),
    );
    let as_got = (json!(two_items), json!(two_parts));
    // (target, what it is sent for two items, and for two parts of one item)
    let rows = [
        (Target::Responses(AuthKind::ApiKey), as_got.clone()),
        (Target::Responses(AuthKind::ChatgptOauth), as_got),
        (
            Target::Responses(AuthKind::BedrockMantle),
            (
                json!([item(vec![output("a")]), item(vec![output("b")])]),
                json!([item(vec![output("a"), output("b")])]),
            ),
        ),
        (Target::Compat, typed_turns.clone()),
        (Target::Anthropic, typed_turns.clone()),
        (Target::Invoke, typed_turns),
        (
            Target::Converse,
            (
                json!([turn(vec![bare("a"), bare("b")])]),
                json!([turn(vec![bare("a"), bare("b")])]),
            ),
        ),
        (
            Target::Gemini,
            (
                json!([model(vec![bare("a")]), model(vec![bare("b")])]),
                json!([model(vec![bare("a"), bare("b")])]),
            ),
        ),
    ];
    for streamed in [false, true] {
        // Arrange
        let mut got = Vec::new();
        for items in [&two_items, &two_parts] {
            let client = received(&asked(Ingress::Responses, streamed, items)).await;
            got.push(if streamed {
                completed_output(&event_payloads(&client))
            } else {
                whole_output(&client)
            });
        }
        for (target, (of_items, of_parts)) in &rows {
            for (reply, expected) in got.iter().zip([of_items, of_parts]) {
                // Act
                let sent = next_turn(*target, reply).await;

                // Assert
                assert_eq!(sent, *expected, "{target:?}, streamed={streamed}");
            }
        }
    }
}
