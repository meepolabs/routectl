//! What a client receives when a Responses upstream refuses: each of the
//! three real ingresses, streamed and whole, over the real openai-responses
//! egress reading synthetic SSE from a loopback mock, with the outcome the
//! ledger records once the reply has ended.

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use routectl_router::{AliasValue, ModelEntry, ProviderEntry};
use routectl_usage::{CHANNEL_CAPACITY, UsageWriter, open};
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
    let (handle, writer) = UsageWriter::start(ledger.clone(), CHANNEL_CAPACITY, 0);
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

/// `events` between the response's opening event and a completed body
/// whose output is `output`.
fn wire(events: Vec<Value>, output: Value) -> String {
    let mut completed = responses_body(CLEAN, "completed");
    completed["output"] = output;
    let mut all = vec![json!({"type": "response.created",
                              "response": responses_body(CLEAN, "in_progress")})];
    all.extend(events);
    all.push(json!({"type": "response.completed", "response": completed}));
    data_lines(&all)
}

/// However the upstream spreads a refusal over its events, the client gets
/// its text once, and the parts keep the upstream's order.
#[tokio::test]
async fn a_refusal_is_delivered_once_however_the_upstream_spreads_it() {
    let no = json!([refusal("no way")]);
    let full = json!([message(no.clone())]);
    let split = [
        item_added(),
        delta("refusal", 0, "no "),
        delta("refusal", 0, "way"),
    ];
    // (name, wire, the content parts the client is owed, refusal deltas)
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
            no.clone(),
            vec!["no ", "way"],
        ),
        (
            "deltas with nothing after them",
            wire(split.to_vec(), json!([])),
            no.clone(),
            vec!["no ", "way"],
        ),
        (
            "done event alone",
            wire(vec![item_added(), refusal_done(0, "no way")], json!([])),
            no.clone(),
            vec!["no way"],
        ),
        (
            "finished item alone",
            wire(vec![item_added(), item_done(no.clone())], json!([])),
            no.clone(),
            vec!["no way"],
        ),
        (
            "completed body alone, item closed without it",
            wire(vec![item_added(), item_done(json!([]))], full.clone()),
            no.clone(),
            vec!["no way"],
        ),
        (
            "completed body alone, no item events",
            wire(Vec::new(), full.clone()),
            no.clone(),
            vec!["no way"],
        ),
        (
            "completed body naming another item id",
            wire(split.to_vec(), {
                let mut item = message(no.clone());
                item["id"] = json!("msg_other");
                json!([item])
            }),
            no.clone(),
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
            no.clone(),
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
                full,
            ),
            no,
            vec!["no way"],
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
            json!([refusal("no way"), output_text("but")]),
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
            json!([refusal("d\u{e9}sol\u{e9}"), refusal("no way")]),
            vec!["d\u{e9}sol\u{e9}", "no way"],
        ),
    ];
    let mut failures = Vec::new();
    for (name, wire, content, deltas) in rows {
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
        let want = json!([message(content.clone())]);
        for (what, got, want) in [
            ("deltas", json!(sent), json!(deltas)),
            ("finished parts", json!(parts), content),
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
    let (handle, writer) = UsageWriter::start(ledger.clone(), CHANNEL_CAPACITY, 0);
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
/// in the terminal body. A stream with no content, or whose refusal events
/// carry no text or name no open message item, falls back and debits the
/// breaker, and fails when there is nothing to fall back to.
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
            wire(Vec::new(), body),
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
            "a refusal delta naming no open item",
            wire(vec![delta("refusal", 0, "no way")], json!([])),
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

// --- Chat and Messages clients ----------------------------------------------

/// Pins current behavior (characterization), not the intended product
/// behavior: the whole reply carries the refusal as a content part, and the
/// streamed one drops it, which leaves a refusal alone with no content.
#[tokio::test]
async fn chat_and_messages_clients_get_a_refusal_only_in_a_whole_reply() {
    for client in [Client::Chat, Client::Messages] {
        for (name, reply, streams) in [
            ("refusal alone", REFUSAL_ONLY, false),
            ("reasoning then refusal", REASONING_THEN_REFUSAL, true),
            ("text then refusal", TEXT_THEN_REFUSAL, true),
        ] {
            for refusal_events in [true, false] {
                // Arrange
                let reply = Reply {
                    refusal_events,
                    ..reply
                };

                // Act
                let whole = Box::pin(exchange(client, false, responses_wire(reply))).await;
                let streamed = Box::pin(exchange(client, true, responses_wire(reply))).await;

                // Assert
                let name = format!("{client:?} / {name}, refusal events {refusal_events}");
                assert_eq!(whole.recorded, recorded_ok(), "{name}: whole");
                assert_eq!(whole.body.matches(REFUSAL).count(), 1, "{name}: whole");
                assert!(!streamed.body.contains(REFUSAL), "{name}: streamed");
                let expected = if streams {
                    (200, recorded_ok())
                } else {
                    let failed = ("upstream_error".to_owned(), Some("streaming".to_owned()));
                    (502, failed)
                };
                assert_eq!((streamed.status, streamed.recorded), expected, "{name}");
            }
        }
    }
}
