//! A reply that shows its reasoning before its message items, as a Responses
//! client receives it, whole and streamed, from a Responses provider and from
//! a Chat provider on the default `reasoning_dialect`. Every request runs
//! through the real `ingress_handle` against a loopback stub.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::default_dialect_reasoning_e2e_tests::{asked as asked_of_chat, default_model, reply};
use super::reply_content_e2e_tests::{named_sse, received};
use super::reply_message_items_e2e_tests::{
    Named, asked_of, assembled, body, item_events, message, source, text,
};
use super::zero_detection_tests::{
    Case, Egress, Ingress, chat_provider, event_payloads, undeclared,
};

const THOUGHT: &str = "weigh caf\u{e9} \u{1f600}";
/// [`THOUGHT`] in the two deltas a stream sends it in.
const DELTAS: [&str; 2] = ["weigh ", "caf\u{e9} \u{1f600}"];
const LIMIT: &str = "max_output_tokens";

/// Two message items, each naming its source.
fn cited_items() -> [Value; 2] {
    [("msg_1", "caf\u{e9} one", "a"), ("msg_2", "two", "b")].map(|(id, content, name)| {
        let end = content.chars().count();
        message(Some(id), vec![text(content, json!([source(name, 0, end)]))])
    })
}

/// A reasoning item with its text under `list`, in parts of the type `kind`.
fn reasoning_item(list: &str, kind: &str) -> Value {
    let mut item = json!({"type": "reasoning", "id": "rs_1", "summary": []});
    item[list] = json!([{"type": kind, "text": THOUGHT}]);
    item
}

/// The events that stream a reasoning item with its text under `content`.
fn content_reasoning_events(item: &Value) -> Vec<Value> {
    let on = |mut event: Value| {
        event["output_index"] = json!(0);
        event
    };
    let mut opened = item.clone();
    opened["content"] = json!([]);
    let mut events = vec![on(
        json!({"type": "response.output_item.added", "item": opened}),
    )];
    events.extend(DELTAS.map(|delta| {
        on(
            json!({"type": "response.reasoning_text.delta", "item_id": "rs_1",
                  "content_index": 0, "delta": delta}),
        )
    }));
    events.push(on(
        json!({"type": "response.reasoning_text.done", "item_id": "rs_1",
               "content_index": 0, "text": THOUGHT}),
    ));
    events.push(on(
        json!({"type": "response.output_item.done", "item": item}),
    ));
    events
}

/// A Responses upstream that sends `items`, finished or cut at the limit.
fn responses_upstream(items: &[Value], is_cut: bool) -> ResponseTemplate {
    let mut created = body(&[]);
    created["status"] = json!("in_progress");
    let mut frames = vec![json!({"type": "response.created", "response": created})];
    for (at, item) in items.iter().enumerate() {
        frames.extend(
            if item["content"].is_array() && item["type"] == "reasoning" {
                content_reasoning_events(item)
            } else {
                item_events(at, item, Named::Everywhere)
            },
        );
    }
    let mut last = body(items);
    let event = if is_cut {
        last["status"] = json!("incomplete");
        last["incomplete_details"] = json!({ "reason": LIMIT });
        "response.incomplete"
    } else {
        "response.completed"
    };
    frames.push(json!({"type": event, "response": last}));
    named_sse(&frames)
}

/// A Chat upstream that sends its reasoning in `forms`: `reasoning` in two
/// deltas, its own `reasoning_details`, or both.
fn chat_upstream(streamed: bool, forms: &[&str], is_cut: bool) -> ResponseTemplate {
    let details = json!([{"type": "reasoning.text", "id": "h1", "index": 0,
                          "format": "openai-responses-v1", "text": THOUGHT}]);
    let mut whole = json!({"content": "caf\u{e9} one"});
    let mut deltas = Vec::new();
    for form in forms {
        if *form == "reasoning_details" {
            whole[*form] = details.clone();
            deltas.push(json!({ *form: details }));
        } else {
            whole[*form] = json!(THOUGHT);
            deltas.extend(DELTAS.map(|delta| json!({ *form: delta })));
        }
    }
    deltas.extend([json!({"content": "caf\u{e9} "}), json!({"content": "one"})]);
    let finish = if is_cut { "length" } else { "stop" };
    reply(streamed, whole, &deltas, finish)
}

/// One provider's reply: its name, the request, and the message items a
/// client gets of it.
struct Row {
    name: String,
    probe: Case,
    messages: Vec<Value>,
}

fn rows(streamed: bool, is_cut: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    for (list, kind) in [("summary", "summary_text"), ("content", "reasoning_text")] {
        let [first, second] = cited_items();
        let items = [reasoning_item(list, kind), first, second];
        rows.push(Row {
            name: format!("responses, {list}, streamed={streamed}"),
            probe: asked_of(
                Ingress::Responses,
                streamed,
                responses_upstream(&items, is_cut),
            ),
            messages: items[1..].to_vec(),
        });
    }
    for forms in [
        &["reasoning_content"][..],
        &["reasoning", "reasoning_details"],
        &["reasoning_details", "reasoning"],
    ] {
        let mut probe = asked_of_chat(
            Ingress::Responses,
            default_model,
            streamed,
            chat_upstream(streamed, forms, is_cut),
        );
        probe.egress = Egress::Translation {
            provider: chat_provider,
            lane: "responses->openai-compat",
        };
        rows.push(Row {
            name: format!("chat, {forms:?}, streamed={streamed}"),
            probe,
            messages: vec![message(None, vec![text("caf\u{e9} one", json!([]))])],
        });
    }
    rows
}

/// The texts of a reasoning item, wherever it holds them.
fn thoughts(item: &Value) -> Vec<&str> {
    ["summary", "content"]
        .iter()
        .flat_map(|list| item[*list].as_array().into_iter().flatten())
        .map(|part| part["text"].as_str().expect("text"))
        .collect()
}

/// The reasoning a stream sent in deltas, by the item it belongs to.
fn streamed_thoughts(events: &[Value]) -> BTreeMap<u64, String> {
    let mut held: BTreeMap<u64, String> = BTreeMap::new();
    for event in events {
        if let Some("response.reasoning_text.delta" | "response.reasoning_summary_text.delta") =
            event["type"].as_str()
        {
            let at = event["output_index"].as_u64().expect("an index");
            let more = event["delta"].as_str().expect("a delta");
            held.entry(at).or_default().push_str(more);
        }
    }
    held
}

/// The reasoning comes first and once, then the message items with their ids,
/// text and sources: in a whole reply, in a stream's events, and in the
/// response that closes it. A finished reply and one cut at the limit differ
/// only in how they end.
#[tokio::test]
async fn shown_reasoning_stands_once_before_every_message_item() {
    for is_cut in [false, true] {
        for streamed in [false, true] {
            for row in rows(streamed, is_cut) {
                // Act
                let client = received(&row.probe).await;

                // Assert
                let name = format!("{}, cut={is_cut}", row.name);
                let status = if is_cut { "incomplete" } else { "completed" };
                let response = if streamed {
                    let events = event_payloads(&client);
                    let last = events.last().expect("a last event");
                    assert_eq!(last["type"], format!("response.{status}"), "{name}");
                    let output = json!(assembled(&events));
                    assert_eq!(last["response"]["output"], output, "{name}");
                    let live = BTreeMap::from([(0, THOUGHT.to_owned())]);
                    assert_eq!(streamed_thoughts(&events), live, "{name}");
                    last["response"].clone()
                } else {
                    serde_json::from_slice(&client).expect("a response")
                };
                let output = response["output"].as_array().expect("output");
                assert_eq!(output[0]["type"], "reasoning", "{name}");
                assert_eq!(thoughts(&output[0]), [THOUGHT], "{name}");
                assert_eq!(output[1..], row.messages, "{name}");
                assert_eq!(response["status"], status, "{name}");
                let details = is_cut.then(|| json!({ "reason": LIMIT }));
                assert_eq!(
                    response.get("incomplete_details"),
                    details.as_ref(),
                    "{name}"
                );
            }
        }
    }
}

/// Such a reply leaves the wire check nothing to explain. From a Chat provider
/// it compares the request alone, as for any reply of another format.
#[tokio::test]
async fn a_reasoned_reply_leaves_no_undeclared_difference() {
    for is_cut in [false, true] {
        for streamed in [false, true] {
            for row in rows(streamed, is_cut) {
                let found = undeclared(row.probe).await;
                assert_eq!(found, Vec::<String>::new(), "{}, cut={is_cut}", row.name);
            }
        }
    }
}
