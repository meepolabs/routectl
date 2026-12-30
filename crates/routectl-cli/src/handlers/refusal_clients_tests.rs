//! What each client receives when an upstream refuses, whole and streamed:
//! a real egress reads a synthetic reply from a loopback mock, on a
//! two-target chain whose first target opens its breaker on one failure, and
//! the reply runs through the real `ingress_handle` to client bytes.

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use routectl_router::{AliasValue, ModelEntry, ProviderEntry, ReasoningDialect};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, open};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::stream_refusal_settle_tests::{
    CLEAN, Lane, NICKNAME, REASONING_THEN_REFUSAL, REFUSAL, REFUSAL_ONLY, Reply, TEXT_THEN_REFUSAL,
    build_router, compat_frame, compat_wire, config, data_lines, headers, responses_body,
    responses_wire,
};
use crate::handlers::ingress_handle::ingress_handle;
use crate::handlers::reply_content_e2e_tests::{chat_reply, messages_reply, request};
use crate::handlers::zero_detection_tests::{ALIAS, Ingress, event_payloads, sse_response};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];
const FALLBACK_TEXT: &str = "fallback answer";
pub(super) const TEXT: &str = "Here is";
const THOUGHT: &str = "thinking";

// --- the upstreams ------------------------------------------------------------

/// How an upstream ends its reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ending {
    Stop,
    Length,
    /// An in-band upstream failure in place of the finish.
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Upstream {
    Chat,
    Responses,
    /// A Responses upstream that sends its refusal only in the finished item
    /// and the terminal body, with no refusal event.
    ResponsesBodyOnly,
}

const UPSTREAMS: [Upstream; 3] = [
    Upstream::Chat,
    Upstream::Responses,
    Upstream::ResponsesBodyOnly,
];

impl Upstream {
    const fn lane(self) -> Lane {
        match self {
            Self::Chat => Lane::ChatOverCompat,
            Self::Responses | Self::ResponsesBodyOnly => Lane::ResponsesOverResponses,
        }
    }

    const fn route(self) -> &'static str {
        match self {
            Self::Chat => "/chat/completions",
            Self::Responses | Self::ResponsesBodyOnly => "/responses",
        }
    }

    /// `reply` as this upstream answers a client that did or did not ask for
    /// a stream.
    pub(super) fn answer(self, reply: Reply, ending: Ending, streamed: bool) -> ResponseTemplate {
        match self {
            Self::Chat if streamed => sse_response(chat_stream(reply, ending)),
            Self::Chat => chat_whole(reply, ending),
            Self::Responses => sse_response(responses_stream(reply, ending)),
            Self::ResponsesBodyOnly => {
                let reply = Reply {
                    refusal_events: false,
                    ..reply
                };
                sse_response(responses_stream(reply, ending))
            }
        }
    }
}

/// The JSON payloads of an SSE body.
fn frames(wire: &str) -> Vec<Value> {
    event_payloads(wire.as_bytes())
}

fn done_terminated(frames: &[Value]) -> String {
    data_lines(frames) + "data: [DONE]\n\n"
}

fn chat_stream(reply: Reply, ending: Ending) -> String {
    let mut frames = frames(&compat_wire(reply));
    let finish = frames
        .iter()
        .position(|frame| frame["choices"][0]["finish_reason"].is_string())
        .expect("a finish");
    match ending {
        Ending::Stop => {}
        Ending::Length => frames[finish]["choices"][0]["finish_reason"] = json!("length"),
        Ending::Error => {
            frames.truncate(finish);
            frames.push(json!({"error": {"message": "overloaded", "type": "server_error"}}));
        }
    }
    done_terminated(&frames)
}

/// A Responses upstream answers every request with a stream.
fn responses_stream(reply: Reply, ending: Ending) -> String {
    let mut frames = frames(&responses_wire(reply));
    let last = frames.last_mut().expect("a terminal event");
    match ending {
        Ending::Stop => {}
        Ending::Length => {
            last["type"] = json!("response.incomplete");
            last["response"]["status"] = json!("incomplete");
            last["response"]["incomplete_details"] = json!({"reason": "max_output_tokens"});
        }
        Ending::Error => {
            *last = json!({"type": "response.failed", "response": {
                "id": "resp_1", "status": "failed", "model": "upstream", "output": [],
                "error": {"code": "server_error", "message": "overloaded"}}});
        }
    }
    data_lines(&frames)
}

fn chat_whole(reply: Reply, ending: Ending) -> ResponseTemplate {
    let finish = if ending == Ending::Length {
        "length"
    } else {
        "stop"
    };
    let mut message = json!({"role": "assistant", "content": reply.text,
                             "refusal": reply.refusal.then_some(REFUSAL)});
    if let Some(reasoning) = reply.reasoning {
        message["reasoning_content"] = json!(reasoning);
    }
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "chatcmpl-1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": "upstream",
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 40, "completion_tokens": 5, "total_tokens": 45}}))
}

// --- one exchange -------------------------------------------------------------

/// What two requests in a row left behind.
struct Exchange {
    status: u16,
    /// The first reply.
    body: Vec<u8>,
    /// `(model, outcome, fallback_count)` of each ledger row.
    recorded: Vec<(String, String, i64)>,
    /// Calls the first target and the fallback received. One call to the
    /// first target means its breaker opened.
    calls: (usize, usize),
}

/// The `recorded` and `calls` of an [`Exchange`].
type Routing = (Vec<(String, String, i64)>, (usize, usize));

/// The routing of two requests the first target answered.
fn answered() -> Routing {
    (vec![(NICKNAME.to_owned(), "ok".to_owned(), 0); 2], (2, 0))
}

/// The routing of two requests the first target failed before any content.
fn fell_back() -> Routing {
    (vec![("fallback".to_owned(), "ok".to_owned(), 1); 2], (1, 2))
}

async fn serve(route: &str, answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

async fn calls(server: &MockServer) -> usize {
    server.received_requests().await.map_or(0, |r| r.len())
}

/// `body` sent twice by `client` to a chain whose first target gives `answer`.
async fn exchange_of(
    client: Ingress,
    body: &Value,
    upstream: Upstream,
    dialect: ReasoningDialect,
    answer: ResponseTemplate,
) -> Exchange {
    let tmp = TempDir::new().expect("tempdir");
    let primary = serve(upstream.route(), answer).await;
    let fallback_wire = done_terminated(&[
        compat_frame(&json!({"content": FALLBACK_TEXT}), &Value::Null),
        compat_frame(&json!({}), &json!("stop")),
    ]);
    let fallback = serve("/chat/completions", sse_response(fallback_wire)).await;
    let mut config = config(upstream.lane(), &primary.uri());
    for entry in config.providers.values_mut() {
        entry.runtime.circuit_failures = Some(1);
    }
    for model in config.models.values_mut() {
        *model = model.clone().with_reasoning_dialect(dialect);
    }
    config.providers.insert(
        "p2".into(),
        ProviderEntry::openai_compat(fallback.uri(), crate::test_secret::file_ref("k")),
    );
    config
        .models
        .insert("fallback".into(), ModelEntry::new("p2", "up"));
    config.aliases.insert(
        ALIAS.into(),
        AliasValue::Chain(vec![NICKNAME.into(), "fallback".into()]),
    );
    let router = build_router(config, tmp.path()).await;
    let ledger = tmp.path().join("usage.db");
    let (handle, writer) = start_writer(ledger.clone(), CHANNEL_CAPACITY, 0);
    let state =
        AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle.clone());
    let mut replies = Vec::new();
    for at in 0..2 {
        let state = Arc::clone(&state);
        let id = Some(RequestId(format!("r{at}")));
        let body = Ok(Bytes::from(body.to_string()));
        let resp = match client {
            Ingress::Anthropic => {
                ingress_handle(state, headers(), id, body, AnthropicIngress).await
            }
            Ingress::Chat => ingress_handle(state, headers(), id, body, OpenAiIngress).await,
            Ingress::Responses => {
                ingress_handle(state, headers(), id, body, ResponsesIngress).await
            }
        };
        let status = resp.status().as_u16();
        let body = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        replies.push((status, body.to_vec()));
    }
    drop(state);
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let recorded = open(&ledger)
        .expect("open ledger")
        .conn()
        .prepare("SELECT model, outcome, fallback_count FROM requests ORDER BY rowid")
        .expect("prepare")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    let (status, body) = replies.swap_remove(0);
    Exchange {
        status,
        body,
        recorded,
        calls: (calls(&primary).await, calls(&fallback).await),
    }
}

async fn exchange(
    client: Ingress,
    upstream: Upstream,
    reply: Reply,
    ending: Ending,
    streamed: bool,
) -> Exchange {
    let body = request(client, streamed);
    let answer = upstream.answer(reply, ending, streamed);
    let dialect = ReasoningDialect::Deepseek;
    Box::pin(exchange_of(client, &body, upstream, dialect, answer)).await
}

// --- what the client holds ------------------------------------------------------

/// The pieces of a reply in order: the kind and the text of each.
type Said = Vec<(&'static str, String)>;

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// `(what was said, how it ended)` of a reply, in the client's own terms.
fn read(client: Ingress, body: &[u8], streamed: bool) -> (Said, Value) {
    match client {
        Ingress::Anthropic => read_messages(body, streamed),
        Ingress::Chat => read_chat(body, streamed),
        Ingress::Responses => read_responses(body, streamed),
    }
}

fn read_messages(body: &[u8], streamed: bool) -> (Said, Value) {
    let (blocks, stop, _) = messages_reply(body, streamed);
    let said = blocks
        .iter()
        .map(|block| match block["type"].as_str() {
            Some("thinking") => ("reasoning", text_of(&block["thinking"])),
            Some("text") => ("text", text_of(&block["text"])),
            other => panic!("an unexpected block {other:?}: {block}"),
        })
        .collect();
    (said, stop)
}

/// The one choice of a Chat reply. A whole message's `content` is a string or
/// null, never a list of parts.
fn read_chat(body: &[u8], streamed: bool) -> (Said, Value) {
    let replies = if streamed {
        event_payloads(body)
    } else {
        vec![serde_json::from_slice(body).expect("completion")]
    };
    let mut held = [
        ("reasoning", String::new()),
        ("text", String::new()),
        ("refusal", String::new()),
    ];
    let mut finish = Value::Null;
    for choice in replies
        .iter()
        .flat_map(|reply| reply["choices"].as_array().into_iter().flatten())
    {
        let part = &choice[if streamed { "delta" } else { "message" }];
        let content = &part["content"];
        assert!(content.is_null() || content.is_string(), "{content}");
        let details = part["reasoning_details"].as_array().into_iter().flatten();
        held[0]
            .1
            .extend(details.map(|d| text_of(&d["text"]) + &text_of(&d["summary"])));
        held[1].1.push_str(&text_of(content));
        held[2].1.push_str(&text_of(&part["refusal"]));
        if choice["finish_reason"].is_string() {
            finish = choice["finish_reason"].clone();
        }
    }
    let said = held.into_iter().filter(|(_, text)| !text.is_empty());
    (said.collect(), finish)
}

/// A Responses reply. The deltas of a streamed one must add up to the text
/// its final body holds.
fn read_responses(body: &[u8], streamed: bool) -> (Said, Value) {
    let response = if streamed {
        let last = event_payloads(body).pop().expect("a terminal event");
        last["response"].clone()
    } else {
        serde_json::from_slice(body).expect("response")
    };
    let mut said = Said::new();
    for item in response["output"].as_array().into_iter().flatten() {
        for list in ["summary", "content"] {
            for part in item[list].as_array().into_iter().flatten() {
                said.push(match part["type"].as_str() {
                    Some("refusal") => ("refusal", text_of(&part["refusal"])),
                    Some("output_text") => ("text", text_of(&part["text"])),
                    _ => ("reasoning", text_of(&part["text"])),
                });
            }
        }
    }
    if streamed {
        for (kind, event) in [
            ("text", "response.output_text.delta"),
            ("refusal", "response.refusal.delta"),
        ] {
            let live: String = event_payloads(body)
                .iter()
                .filter(|e| e["type"] == event)
                .map(|e| text_of(&e["delta"]))
                .collect();
            let whole: String = said
                .iter()
                .filter(|(of, _)| *of == kind)
                .map(|(_, text)| text.as_str())
                .collect();
            assert_eq!(live, whole, "{kind} deltas");
        }
    }
    (said, response["status"].clone())
}

/// What `client` must be shown of `reply` from `upstream`: a Messages client
/// reads refusal text as text, in a block of its own, and a Responses client
/// is not sent reasoning in the format of another provider kind.
fn owed(client: Ingress, upstream: Upstream, reply: Reply) -> Said {
    let is_foreign = client == Ingress::Responses && upstream == Upstream::Chat;
    let refusal = if client == Ingress::Anthropic {
        "text"
    } else {
        "refusal"
    };
    [
        ("reasoning", reply.reasoning.filter(|_| !is_foreign)),
        ("text", reply.text),
        (refusal, reply.refusal.then_some(REFUSAL)),
    ]
    .into_iter()
    .filter_map(|(kind, text)| Some((kind, text?.to_owned())))
    .collect()
}

/// How `client` sees a refused or plain reply that ended with `ending`.
fn closing(client: Ingress, refused: bool, ending: Ending) -> Value {
    json!(match (client, ending) {
        (Ingress::Anthropic, _) if refused => "refusal",
        (Ingress::Anthropic, Ending::Length) => "max_tokens",
        (Ingress::Anthropic, _) => "end_turn",
        (Ingress::Chat, Ending::Length) => "length",
        (Ingress::Chat, _) => "stop",
        (Ingress::Responses, Ending::Length) => "incomplete",
        (Ingress::Responses, _) => "completed",
    })
}

// --- both modes, every client ---------------------------------------------------

/// A refusal is the first target's answer for every client, whole and
/// streamed: its text is shown once, after what came before it, the reply
/// closes in the client's own terms, and there is no fallback and no breaker
/// failure. A cut by length changes only how it closes. The replies without a
/// refusal are the controls.
#[tokio::test]
async fn a_refusal_is_shown_once_and_is_the_answer_for_every_client() {
    let rows = [
        ("plain text (control)", CLEAN),
        ("refusal alone", REFUSAL_ONLY),
        ("after text", TEXT_THEN_REFUSAL),
        ("after reasoning", REASONING_THEN_REFUSAL),
    ];
    let mut failures = Vec::new();
    for upstream in UPSTREAMS {
        for client in CLIENTS {
            for streamed in [false, true] {
                for (row, reply) in rows {
                    for ending in [Ending::Stop, Ending::Length] {
                        // Act
                        let got = exchange(client, upstream, reply, ending, streamed).await;

                        // Assert
                        let name = format!(
                            "{upstream:?} to {client:?}, streamed {streamed}, {row}, {ending:?}"
                        );
                        if (got.recorded.clone(), got.calls) != answered() {
                            let calls = got.calls;
                            failures.push(format!("{name}: {:?}, calls {calls:?}", got.recorded));
                            continue;
                        }
                        let seen = read(client, &got.body, streamed);
                        let want = (
                            owed(client, upstream, reply),
                            closing(client, reply.refusal, ending),
                        );
                        if seen != want {
                            failures.push(format!("{name}: {seen:?}, want {want:?}"));
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A configured stop sequence is never named as what ended a refusal.
#[tokio::test]
async fn a_refusal_with_a_stop_sequence_configured_names_none() {
    for upstream in UPSTREAMS {
        for (client, member) in [
            (Ingress::Anthropic, "stop_sequences"),
            (Ingress::Chat, "stop"),
        ] {
            for streamed in [false, true] {
                // Arrange
                let mut body = request(client, streamed);
                body[member] = json!(["END"]);
                let answer = upstream.answer(TEXT_THEN_REFUSAL, Ending::Stop, streamed);

                // Act
                let dialect = ReasoningDialect::Deepseek;
                let got = Box::pin(exchange_of(client, &body, upstream, dialect, answer)).await;

                // Assert
                let name = format!("{upstream:?} to {client:?}, streamed {streamed}");
                let want = (
                    owed(client, upstream, TEXT_THEN_REFUSAL),
                    closing(client, true, Ending::Stop),
                );
                assert_eq!(read(client, &got.body, streamed), want, "{name}");
                let body = String::from_utf8_lossy(&got.body);
                assert!(!body.contains("END"), "{name}: {body}");
            }
        }
    }
}

/// An upstream error after refusal text ends the stream as an error for every
/// client, with the text shown and no fallback, and counts against the first
/// target as any provider error does.
#[tokio::test]
async fn an_upstream_error_after_a_refusal_keeps_the_error_ending() {
    for upstream in UPSTREAMS {
        for client in CLIENTS {
            // Act
            let got = exchange(client, upstream, REFUSAL_ONLY, Ending::Error, true).await;

            // Assert
            let name = format!("{upstream:?} to {client:?}");
            let body = String::from_utf8_lossy(&got.body);
            assert_eq!(got.status, 200, "{name}");
            assert!(body.contains(REFUSAL), "{name}: {body}");
            let events = event_payloads(&got.body);
            let last = events.last().expect("events");
            let failed = match client {
                Ingress::Chat => last["error"].is_object(),
                Ingress::Anthropic => last["type"] == "error",
                Ingress::Responses => last["type"] == "response.failed",
            };
            assert!(failed, "{name}: {last}");
            assert!(
                !body.contains(r#""stop_reason":"refusal""#),
                "{name}: {body}"
            );
            let (model, outcome, fallbacks) = &got.recorded[0];
            assert_eq!((model.as_str(), *fallbacks), (NICKNAME, 0), "{name}");
            assert_ne!(outcome, "ok", "{name}");
            assert_eq!(got.calls, (1, 1), "{name}: the breaker opened");
        }
    }
}

// --- beside a tool call -----------------------------------------------------------

/// Where an upstream reports the usage of a reply, which decides the render
/// path that closes a streamed Messages reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Usage {
    WithTheFinish,
    AfterTheFinish,
    Never,
}

impl Upstream {
    /// The places this upstream can report usage in. A Responses upstream's
    /// finish and usage share its terminal event.
    const fn usages(self) -> &'static [Usage] {
        match self {
            Self::Chat => &[Usage::WithTheFinish, Usage::AfterTheFinish, Usage::Never],
            Self::Responses | Self::ResponsesBodyOnly => &[Usage::WithTheFinish, Usage::Never],
        }
    }
}

/// A reply of text, a refusal and a tool call from `upstream`.
pub(super) fn refusal_beside_a_call(
    upstream: Upstream,
    ending: Ending,
    usage: Usage,
    streamed: bool,
) -> ResponseTemplate {
    if upstream != Upstream::Chat {
        return responses_refusal_beside_a_call(upstream, ending, usage);
    }
    let finish = json!(if ending == Ending::Length {
        "length"
    } else {
        "tool_calls"
    });
    let mut call = json!({"id": "call_1", "type": "function",
                          "function": {"name": "look", "arguments": r#"{"q":1}"#}});
    let counts = json!({"prompt_tokens": 40, "completion_tokens": 5, "total_tokens": 45});
    if !streamed {
        return ResponseTemplate::new(200).set_body_json(json!({
            "id": "c", "object": "chat.completion", "created": 1, "model": "upstream",
            "choices": [{"index": 0, "finish_reason": finish,
                         "message": {"role": "assistant", "content": TEXT,
                                     "refusal": REFUSAL, "tool_calls": [call]}}],
            "usage": counts}));
    }
    call["index"] = json!(0);
    let mut frames = vec![
        compat_frame(&json!({"content": TEXT}), &Value::Null),
        compat_frame(&json!({"refusal": REFUSAL}), &Value::Null),
        compat_frame(&json!({"tool_calls": [call]}), &Value::Null),
        compat_frame(&json!({}), &finish),
    ];
    match usage {
        Usage::WithTheFinish => frames[3]["usage"] = counts,
        Usage::AfterTheFinish => {
            let mut last = compat_frame(&json!({}), &Value::Null);
            last["choices"] = json!([]);
            last["usage"] = counts;
            frames.push(last);
        }
        Usage::Never => {}
    }
    sse_response(done_terminated(&frames))
}

fn responses_refusal_beside_a_call(
    upstream: Upstream,
    ending: Ending,
    usage: Usage,
) -> ResponseTemplate {
    let arguments = json!(r#"{"q":1}"#);
    let mut call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1",
                          "name": "look", "arguments": "", "status": "in_progress"});
    let reply = Reply {
        refusal_events: upstream == Upstream::Responses,
        ..TEXT_THEN_REFUSAL
    };
    let mut events = frames(&responses_stream(reply, ending));
    let mut last = events.pop().expect("a terminal event");
    events.push(json!({"type": "response.output_item.added", "output_index": 1, "item": call}));
    events.push(
        json!({"type": "response.function_call_arguments.delta", "output_index": 1,
                       "item_id": "fc_1", "delta": arguments}),
    );
    call["arguments"] = arguments;
    call["status"] = json!("completed");
    events.push(json!({"type": "response.output_item.done", "output_index": 1, "item": call}));
    let output = last["response"]["output"].as_array_mut();
    output.expect("output").push(call);
    if usage == Usage::Never {
        let response = last["response"].as_object_mut();
        response.expect("a response").remove("usage");
    }
    events.push(last);
    sse_response(data_lines(&events))
}

async fn beside_a_call(
    client: Ingress,
    upstream: Upstream,
    ending: Ending,
    usage: Usage,
    streamed: bool,
) -> Vec<u8> {
    let body = request(client, streamed);
    let answer = refusal_beside_a_call(upstream, ending, usage, streamed);
    let dialect = ReasoningDialect::Openai;
    Box::pin(exchange_of(client, &body, upstream, dialect, answer))
        .await
        .body
}

/// The blocks a Messages client reads of [`refusal_beside_a_call`].
pub(super) fn blocks_beside_a_call() -> [Value; 3] {
    [
        json!({"type": "text", "text": TEXT}),
        json!({"type": "text", "text": REFUSAL}),
        json!({"type": "tool_use", "id": "call_1", "name": "look", "input": {"q": 1}}),
    ]
}

/// A refusal beside a tool call keeps both for a Chat client.
#[tokio::test]
async fn a_chat_client_gets_a_refusal_and_the_call_beside_it() {
    for upstream in UPSTREAMS {
        for streamed in [false, true] {
            // Act
            let usage = Usage::Never;
            let body = beside_a_call(Ingress::Chat, upstream, Ending::Stop, usage, streamed).await;

            // Assert
            let name = format!("{upstream:?}, streamed {streamed}");
            let (said, _) = read(Ingress::Chat, &body, streamed);
            assert_eq!(
                said,
                owed(Ingress::Chat, upstream, TEXT_THEN_REFUSAL),
                "{name}"
            );
            assert_eq!(
                chat_reply(&body, streamed).calls,
                [(
                    "call_1".to_owned(),
                    "look".to_owned(),
                    r#"{"q":1}"#.to_owned()
                )],
                "{name}"
            );
        }
    }
}

/// A Messages client reads the text, the refusal and then the call, each
/// once, and is told to run the call, wherever the upstream reports its
/// usage. After a length cut, which may have cut the call, the reply closes
/// with `max_tokens`. The refusal without a call is the control.
#[tokio::test]
async fn a_refusal_beside_a_tool_call_stops_a_messages_reply_with_tool_use() {
    let client = Ingress::Anthropic;
    let mut failures = Vec::new();
    for upstream in UPSTREAMS {
        for (ending, stop) in [(Ending::Stop, "tool_use"), (Ending::Length, "max_tokens")] {
            for streamed in [false, true] {
                let usages = if streamed {
                    upstream.usages()
                } else {
                    &[Usage::WithTheFinish]
                };
                for usage in usages {
                    // Act
                    let body = beside_a_call(client, upstream, ending, *usage, streamed).await;

                    // Assert
                    let (blocks, got, _) = messages_reply(&body, streamed);
                    if blocks != blocks_beside_a_call() || got != stop {
                        failures.push(format!(
                            "{upstream:?}, {ending:?}, streamed {streamed}, usage {usage:?}: \
                             {got}, want {stop}, {blocks:?}"
                        ));
                    }
                }
                let control = exchange(client, upstream, TEXT_THEN_REFUSAL, ending, streamed).await;
                let (_, got) = read(client, &control.body, streamed);
                if got != "refusal" {
                    failures.push(format!(
                        "{upstream:?}, {ending:?}, streamed {streamed}, no call: {got}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// --- a Chat upstream ------------------------------------------------------------

/// A Chat stream of one frame per delta, then a stop.
fn chat_deltas(deltas: &[Value]) -> ResponseTemplate {
    let mut frames: Vec<Value> = deltas
        .iter()
        .map(|delta| compat_frame(delta, &Value::Null))
        .collect();
    frames.push(compat_frame(&json!({}), &json!("stop")));
    sse_response(done_terminated(&frames))
}

/// A `delta.refusal` that is not text is not a refusal: beside text the reply
/// is a plain one, and with nothing else the stream is empty and falls back.
#[tokio::test]
async fn a_refusal_member_that_holds_no_text_is_not_a_refusal() {
    for member in [json!(null), json!(""), json!(7), json!({"text": REFUSAL})] {
        for client in CLIENTS {
            for (content, routing, shown) in [
                (json!(TEXT), answered(), TEXT),
                (json!(null), fell_back(), FALLBACK_TEXT),
            ] {
                // Arrange
                let answer = chat_deltas(&[
                    json!({"role": "assistant", "refusal": member}),
                    json!({"content": content, "refusal": member}),
                ]);

                // Act
                let body = request(client, true);
                let dialect = ReasoningDialect::Deepseek;
                let got =
                    Box::pin(exchange_of(client, &body, Upstream::Chat, dialect, answer)).await;

                // Assert
                let name = format!("{client:?}, content {content}, refusal {member}");
                assert_eq!((got.recorded, got.calls), routing, "{name}");
                let want = (
                    vec![("text", shown.to_owned())],
                    closing(client, false, Ending::Stop),
                );
                assert_eq!(read(client, &got.body, true), want, "{name}");
            }
        }
    }
}

/// A Chat stream may end with no finish reason. A refusal then still closes a
/// Messages reply as one, unless a call beside it may be cut: that reply, like
/// a plain one, names no stop reason.
#[tokio::test]
async fn a_chat_stream_with_no_finish_reason_closes_a_refused_messages_reply() {
    let call = json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                      "function": {"name": "look", "arguments": r#"{"q":1}"#}}]});
    let text = json!({"content": TEXT});
    let refusal = json!({"refusal": REFUSAL});
    let refused = json!({"stop_reason": "refusal", "stop_sequence": null});
    let [text_block, refusal_block, call_block] = blocks_beside_a_call();
    let rows = [
        (
            "a refusal",
            vec![&text, &refusal],
            vec![&text_block, &refusal_block],
            vec![refused],
        ),
        (
            "a refusal beside a call",
            vec![&text, &refusal, &call],
            vec![&text_block, &refusal_block, &call_block],
            vec![],
        ),
        (
            "plain text (control)",
            vec![&text],
            vec![&text_block],
            vec![],
        ),
    ];
    for (row, deltas, blocks, closing) in rows {
        // Arrange
        let frames: Vec<Value> = deltas
            .into_iter()
            .map(|delta| compat_frame(delta, &Value::Null))
            .collect();
        let answer = sse_response(done_terminated(&frames));
        let body = request(Ingress::Anthropic, true);

        // Act
        let dialect = ReasoningDialect::Openai;
        let got = Box::pin(exchange_of(
            Ingress::Anthropic,
            &body,
            Upstream::Chat,
            dialect,
            answer,
        ))
        .await;

        // Assert
        assert_eq!((got.recorded, got.calls), answered(), "{row}");
        let shown = messages_reply(&got.body, true).0;
        assert_eq!(shown.iter().collect::<Vec<_>>(), blocks, "{row}");
        let events = event_payloads(&got.body);
        let sent: Vec<Value> = events
            .iter()
            .filter(|event| event["type"] == "message_delta")
            .map(|event| event["delta"].clone())
            .collect();
        assert_eq!(sent, closing, "{row}");
        assert_eq!(events.last().expect("events")["type"], "message_stop");
    }
}

/// With two choices of which only the second refuses, a Chat client gets the
/// refusal text on that choice alone, also when each choice comes in a frame
/// of its own.
#[tokio::test]
async fn a_streamed_refusal_stays_on_the_choice_that_refused() {
    // Arrange
    let (head, tail) = REFUSAL.split_at(8);
    let on = |index: u32, delta: Value| {
        let mut frame = compat_frame(&delta, &Value::Null);
        frame["choices"][0]["index"] = json!(index);
        frame
    };
    let mut both = on(0, json!({"content": TEXT, "refusal": null}));
    both["choices"]
        .as_array_mut()
        .expect("choices")
        .push(json!({"index": 1, "delta": {"content": null, "refusal": head}}));
    let frames = [
        both,
        on(1, json!({"refusal": tail})),
        on(0, json!({"content": "."})),
    ];
    let answer = sse_response(done_terminated(&frames));
    let mut body = request(Ingress::Chat, true);
    body["n"] = json!(2);

    // Act
    let got = Box::pin(exchange_of(
        Ingress::Chat,
        &body,
        Upstream::Chat,
        ReasoningDialect::Openai,
        answer,
    ))
    .await;

    // Assert
    let choices: Vec<Value> = event_payloads(&got.body)
        .iter()
        .flat_map(|event| event["choices"].as_array().cloned().unwrap_or_default())
        .collect();
    assert_eq!(
        choices,
        [
            json!({"index": 0, "delta": {"content": TEXT}}),
            json!({"index": 1, "delta": {"refusal": head}}),
            json!({"index": 1, "delta": {"refusal": tail}}),
            json!({"index": 0, "delta": {"content": "."}}),
        ]
    );
}

/// Refusal text from a model whose reasoning comes in `<think>` tags reaches
/// every client, beside text and in a frame of its own.
#[tokio::test]
async fn a_refusal_from_a_think_tag_model_reaches_every_client() {
    let tagged = json!({"content": format!("<think>{THOUGHT}</think>")});
    for client in CLIENTS {
        for deltas in [
            vec![tagged.clone(), json!({"content": TEXT, "refusal": REFUSAL})],
            vec![
                tagged.clone(),
                json!({"content": TEXT}),
                json!({"refusal": REFUSAL}),
            ],
        ] {
            // Act
            let got = Box::pin(exchange_of(
                client,
                &request(client, true),
                Upstream::Chat,
                ReasoningDialect::RawThinkTag,
                chat_deltas(&deltas),
            ))
            .await;

            // Assert
            let name = format!("{client:?}, {} frames", deltas.len());
            let reply = Reply {
                reasoning: Some(THOUGHT),
                ..TEXT_THEN_REFUSAL
            };
            let want = (
                owed(client, Upstream::Chat, reply),
                closing(client, true, Ending::Stop),
            );
            assert_eq!(read(client, &got.body, true), want, "{name}");
        }
    }
}

// --- a Responses upstream ---------------------------------------------------------

/// `event` of a Responses stream about the item at `output_index`, with the
/// members of `rest`.
fn item_event(event: &str, output_index: u32, rest: Value) -> Value {
    let mut whole = json!({"type": format!("response.{event}"), "output_index": output_index});
    let members = rest.as_object().expect("members").clone();
    whole.as_object_mut().expect("an event").extend(members);
    whole
}

/// The message identity on a Responses upstream's refusal chunks routes them
/// for a Responses client and never reaches another client's bytes, in
/// whatever order text and refusals of two items arrive, and also when one
/// event settles two refusal parts.
#[tokio::test]
async fn upstream_item_identity_reaches_only_a_responses_client() {
    // Arrange
    let message = |id: &str, content: Value| json!({"type": "message", "id": id, "role": "assistant", "content": content});
    let no = |text: &str| json!({"type": "refusal", "refusal": text});
    let yes = |text: &str| json!({"type": "output_text", "text": text, "annotations": []});
    let delta = |kind: &str, item: u32, id: &str, part: u32, text: &str| {
        let rest = json!({"item_id": id, "content_index": part, "delta": text});
        item_event(&format!("{kind}.delta"), item, rest)
    };
    let first = message("msg_first", json!([yes("a c"), no("no ")]));
    let second = message("msg_second", json!([no("never "), no("ever")]));
    let mut completed = responses_body(CLEAN, "completed");
    completed["output"] = json!([first, second]);
    let events = [
        json!({"type": "response.created", "response": responses_body(CLEAN, "in_progress")}),
        item_event(
            "output_item.added",
            0,
            json!({"item": message("msg_first", json!([]))}),
        ),
        item_event(
            "output_item.added",
            1,
            json!({"item": message("msg_second", json!([]))}),
        ),
        delta("output_text", 0, "msg_first", 0, "a"),
        delta("refusal", 0, "msg_first", 1, "no "),
        delta("output_text", 0, "msg_first", 0, " c"),
        item_event("output_item.done", 0, json!({"item": first})),
        item_event("output_item.done", 1, json!({"item": second})),
        json!({"type": "response.completed", "response": completed}),
    ];

    for client in CLIENTS {
        for streamed in [false, true] {
            // Act
            let got = Box::pin(exchange_of(
                client,
                &request(client, streamed),
                Upstream::Responses,
                ReasoningDialect::Openai,
                sse_response(data_lines(&events)),
            ))
            .await;

            // Assert
            let name = format!("{client:?}, streamed {streamed}");
            assert_eq!((got.recorded, got.calls), answered(), "{name}");
            let body = String::from_utf8_lossy(&got.body);
            let mut identity = [
                "msg_first",
                "msg_second",
                "item_id",
                "message_part",
                "upstream_meta",
            ]
            .into_iter()
            .filter(|name| body.contains(name));
            if client == Ingress::Responses {
                assert!(!streamed || identity.next().is_some(), "{name}: {body}");
                continue;
            }
            assert_eq!(identity.next(), None, "{name}: {body}");
            let (said, _) = read(client, &got.body, streamed);
            let refusal = said.iter().filter(|(_, text)| text.contains("ever"));
            assert_eq!(refusal.count(), 1, "{name}: {said:?}");
            let mut words: Vec<String> = said
                .iter()
                .flat_map(|(_, text)| text.split_whitespace().map(str::to_owned))
                .collect();
            words.sort();
            assert_eq!(words, ["a", "c", "ever", "never", "no"], "{name}: {said:?}");
        }
    }
}

/// Unmodeled events, items and members of a Responses upstream stay out of
/// every other client's refused reply.
#[tokio::test]
async fn a_refused_reply_carries_no_unmodeled_member_to_other_clients() {
    // Arrange
    let mut events = frames(&responses_wire(REFUSAL_ONLY));
    for event in &mut events {
        event["zz_event"] = json!("zz_future");
        if event["item"].is_object() {
            event["item"]["zz_item"] = json!("zz_future");
        }
    }
    events.insert(
        2,
        json!({"type": "response.zz_future.delta", "output_index": 0}),
    );

    for client in CLIENTS {
        // Act
        let got = Box::pin(exchange_of(
            client,
            &request(client, true),
            Upstream::Responses,
            ReasoningDialect::Openai,
            sse_response(data_lines(&events)),
        ))
        .await;

        // Assert
        let body = String::from_utf8_lossy(&got.body);
        assert!(body.contains(REFUSAL), "{client:?}: {body}");
        assert_eq!(
            body.contains("zz_"),
            client == Ingress::Responses,
            "{client:?}: {body}"
        );
    }
}
