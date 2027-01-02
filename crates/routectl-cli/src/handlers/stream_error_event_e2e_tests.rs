//! What a bare `error` event at the end of a Responses upstream's stream does
//! to the client, the routing and the ledger row, held against
//! `response.failed` with the same error: real `ingress_handle`, real egress,
//! loopback mocks. The chain is the failing target, a second account on the
//! same upstream model, and a target on another model.

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use routectl_router::{AliasValue, ModelEntry, ProviderEntry};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, open};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::stream_refusal_settle_tests::{
    CLEAN, Lane, NICKNAME, build_router, compat_wire, config, data_lines, headers, responses_wire,
};
use crate::handlers::ingress_handle::ingress_handle;
use crate::handlers::reply_content_e2e_tests::request;
use crate::handlers::zero_detection_tests::{
    ALIAS, Ingress, chat_complete, event_payloads, responses_provider, sse_response,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];
const TWIN: &str = "twin";
const FALLBACK: &str = "fallback";
const DETAIL: &str = "upstream words";
const PARTIAL: &str = "partial text";

/// The events of a stream that ends in `last`, after some text when `began`.
fn upstream_wire(began: bool, last: Value) -> String {
    let mut events = vec![json!({"type": "response.created", "response": {
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": "in_progress", "model": "upstream", "output": []}})];
    if began {
        events.extend([
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": {"type": "message", "id": "msg_1", "role": "assistant",
                            "status": "in_progress", "content": []}}),
            json!({"type": "response.output_text.delta", "output_index": 0,
                   "item_id": "msg_1", "content_index": 0, "delta": PARTIAL}),
        ]);
    }
    events.push(last);
    data_lines(&events)
}

fn failed(error: &Value) -> Value {
    json!({"type": "response.failed", "response": {
        "id": "resp_1", "status": "failed", "model": "upstream", "output": [], "error": error}})
}

/// Who may answer after the failing target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chain {
    Alone,
    WithFallbacks,
}

/// The ledger row of one request.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    model: Option<String>,
    outcome: String,
    http_status: Option<i64>,
    error_class: Option<String>,
    resolved_class: Option<String>,
    missing_terminals: Option<i64>,
    attempts: i64,
    fallbacks: i64,
}

/// What two requests in a row left behind.
#[derive(Debug, PartialEq)]
struct Exchange {
    status: u16,
    /// The first reply's JSON, minted ids and clock stamps blanked.
    reply: Vec<Value>,
    /// Whether each reply's body, as sent, holds the upstream's message.
    shows_detail: [bool; 2],
    rows: Vec<Row>,
    /// Calls the failing target, its twin and the fallback had received after
    /// each request.
    calls: [[usize; 3]; 2],
}

fn blank_minted(value: &mut Value) {
    match value {
        Value::Object(members) => {
            for (key, member) in members {
                if ["id", "item_id", "created", "created_at"].contains(&key.as_str()) {
                    *member = Value::Null;
                } else {
                    blank_minted(member);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(blank_minted),
        _ => {}
    }
}

fn payloads(body: &[u8]) -> Vec<Value> {
    let mut payloads =
        serde_json::from_slice(body).map_or_else(|_| event_payloads(body), |whole| vec![whole]);
    payloads.iter_mut().for_each(blank_minted);
    payloads
}

async fn serve(answer: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&server)
        .await;
    server
}

/// The request of `client` sent twice to a chain whose first target answers
/// `wire`, one same-target retry allowed and the breaker opening on the
/// `breaker_after`th failure.
async fn exchange(
    client: Ingress,
    streamed: bool,
    chain: Chain,
    breaker_after: u32,
    wire: String,
) -> Exchange {
    let tmp = TempDir::new().expect("tempdir");
    let fallback_answer = if streamed {
        sse_response(compat_wire(CLEAN))
    } else {
        chat_complete()
    };
    let servers = [
        serve(sse_response(wire)).await,
        serve(sse_response(responses_wire(CLEAN))).await,
        serve(fallback_answer).await,
    ];
    let mut config = config(Lane::ResponsesOverResponses, &servers[0].uri());
    config.retry.max_attempts = 2;
    config.retry.initial_backoff_ms = 1;
    config.retry.jitter_ms = 0;
    for entry in config.providers.values_mut() {
        entry.runtime.circuit_failures = Some(breaker_after);
    }
    let twin = responses_provider(&servers[1].uri());
    config.providers.insert("p-twin".into(), twin);
    config.providers.insert(
        "p-fallback".into(),
        ProviderEntry::openai_compat(servers[2].uri(), crate::test_secret::file_ref("k")),
    );
    config
        .models
        .insert(TWIN.into(), ModelEntry::new("p-twin", "upstream"));
    config
        .models
        .insert(FALLBACK.into(), ModelEntry::new("p-fallback", "other"));
    let targets = match chain {
        Chain::Alone => vec![NICKNAME.into()],
        Chain::WithFallbacks => vec![NICKNAME.into(), TWIN.into(), FALLBACK.into()],
    };
    config
        .aliases
        .insert(ALIAS.into(), AliasValue::Chain(targets));
    let router = build_router(config, tmp.path()).await;
    let ledger = tmp.path().join("usage.db");
    let (handle, writer) = start_writer(ledger.clone(), CHANNEL_CAPACITY, 0);
    let state =
        AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle.clone());

    let mut replies = Vec::new();
    let mut shows_detail = [false; 2];
    let mut calls = [[0; 3]; 2];
    for (at, calls) in calls.iter_mut().enumerate() {
        let state = Arc::clone(&state);
        let id = Some(RequestId(format!("r{at}")));
        let body = Ok(Bytes::from(request(client, streamed).to_string()));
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
        shows_detail[at] = String::from_utf8_lossy(&body).contains(DETAIL);
        replies.push((status, payloads(&body)));
        for (calls, server) in calls.iter_mut().zip(&servers) {
            *calls = server.received_requests().await.map_or(0, |r| r.len());
        }
    }
    drop(state);
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let rows = open(&ledger)
        .expect("open ledger")
        .conn()
        .prepare(
            "SELECT model, outcome, http_status, error_class, resolved_class, \
             missing_terminals, attempt_count, fallback_count FROM requests ORDER BY rowid",
        )
        .expect("prepare")
        .query_map([], |row| {
            Ok(Row {
                model: row.get(0)?,
                outcome: row.get(1)?,
                http_status: row.get(2)?,
                error_class: row.get(3)?,
                resolved_class: row.get(4)?,
                missing_terminals: row.get(5)?,
                attempts: row.get(6)?,
                fallbacks: row.get(7)?,
            })
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    let (status, reply) = replies.swap_remove(0);
    Exchange {
        status,
        reply,
        shows_detail,
        rows,
        calls,
    }
}

/// One upstream error: its object as `response.failed` carries it, the same
/// error as a bare `error` event, and the targets that must have been called
/// when it comes before any content.
struct Case {
    name: &'static str,
    error: Value,
    event: Value,
    /// With a breaker that never opens on failures alone: the calls of a
    /// whole and of a streamed request.
    calls: [[[usize; 3]; 2]; 2],
}

impl Case {
    /// Only an exceeded context window is told in the upstream's own words.
    fn is_told_in_full(&self) -> bool {
        self.name == "context_length_exceeded"
    }
}

fn cases() -> Vec<Case> {
    let flat = |code: &'static str, calls| Case {
        name: code,
        error: json!({"code": code, "message": DETAIL}),
        event: json!({"type": "error", "code": code, "message": DETAIL}),
        calls,
    };
    // The twin serves, after a retry when the request is not streamed.
    let transient = [[[2, 1, 0], [4, 2, 0]], [[1, 1, 0], [2, 2, 0]]];
    let usage_limit = json!({"type": "usage_limit_reached", "code": "usage_limit_reached",
                             "message": DETAIL, "resets_in_seconds": 1800});
    vec![
        flat("rate_limit_exceeded", transient),
        flat("insufficient_quota", transient),
        flat("server_error", transient),
        flat("vendor_specific_code", transient),
        // Never retried, and the twin on the same model is skipped.
        flat("context_length_exceeded", [[[1, 0, 1], [2, 0, 2]]; 2]),
        // The account is parked at once and stays so for the second request.
        Case {
            name: "usage_limit_reached",
            event: json!({"type": "error", "error": usage_limit}),
            error: usage_limit,
            calls: [[[1, 1, 0], [1, 2, 0]]; 2],
        },
    ]
}

/// The error code `client` reads at the end of `got`, for the two dialects
/// whose error has one.
fn client_code(client: Ingress, got: &Exchange) -> Option<&str> {
    let last = got.reply.last().expect("a reply");
    match client {
        Ingress::Anthropic => None,
        Ingress::Chat => last["error"]["code"].as_str(),
        Ingress::Responses => last["response"]["error"]["code"]
            .as_str()
            .or_else(|| last["error"]["code"].as_str()),
    }
}

/// Before any content an `error` event with a code retries, falls back,
/// cools the account down and records its row as `response.failed` does, and
/// a client with no fallback reads the same error: the upstream's code, and
/// its message for an exceeded context window alone.
#[tokio::test]
async fn an_error_event_before_content_routes_as_response_failed_does() {
    for case in cases() {
        for client in CLIENTS {
            for streamed in [false, true] {
                for chain in [Chain::WithFallbacks, Chain::Alone] {
                    for breaker_after in [1, 100] {
                        // Act
                        let run = |last| {
                            let wire = upstream_wire(false, last);
                            Box::pin(exchange(client, streamed, chain, breaker_after, wire))
                        };
                        let of_error = run(case.event.clone()).await;
                        let of_failed = run(failed(&case.error)).await;

                        // Assert
                        let row = format!(
                            "{}, {client:?}, streamed {streamed}, {chain:?}, breaker {breaker_after}",
                            case.name
                        );
                        assert_eq!(of_error, of_failed, "{row}");
                        let shown = chain == Chain::Alone && case.is_told_in_full();
                        for (event, got) in [("error", &of_error), ("failed", &of_failed)] {
                            let reply = &got.reply;
                            assert_eq!(got.shows_detail, [shown; 2], "{row}, {event}: {reply:?}");
                        }
                        if chain == Chain::Alone && client != Ingress::Anthropic {
                            assert_eq!(client_code(client, &of_error), Some(case.name), "{row}");
                        }
                        if chain == Chain::WithFallbacks && breaker_after == 100 {
                            assert_eq!(of_error.calls, case.calls[usize::from(streamed)], "{row}");
                            assert_eq!(of_error.status, 200, "{row}");
                        }
                    }
                }
            }
        }
    }
}

/// After partial content there is no fallback: the client keeps the text and
/// reads the same error as for `response.failed`, with the upstream's code
/// and, for an exceeded context window alone, its message.
#[tokio::test]
async fn an_error_event_after_content_ends_the_reply_as_response_failed_does() {
    for case in cases() {
        for client in CLIENTS {
            for breaker_after in [1, 100] {
                // Act
                let run = |last| {
                    let wire = upstream_wire(true, last);
                    Box::pin(exchange(
                        client,
                        true,
                        Chain::WithFallbacks,
                        breaker_after,
                        wire,
                    ))
                };
                let of_error = run(case.event.clone()).await;
                let of_failed = run(failed(&case.error)).await;

                // Assert
                let row = format!("{}, {client:?}, breaker {breaker_after}", case.name);
                assert_eq!(of_error, of_failed, "{row}");
                assert_eq!(of_error.calls[0], [1, 0, 0], "{row}: no fallback");
                assert_eq!(of_error.rows[0].missing_terminals, Some(0), "{row}");
                let reply = json!(of_error.reply).to_string();
                assert!(reply.contains(PARTIAL), "{row}: {reply}");
                if client != Ingress::Anthropic {
                    assert_eq!(client_code(client, &of_error), Some(case.name), "{row}");
                }
                for (event, got) in [("error", &of_error), ("failed", &of_failed)] {
                    let shown = [case.is_told_in_full(); 2];
                    assert_eq!(got.shows_detail, shown, "{row}, {event}: {reply}");
                }
            }
        }
    }
}

/// An `error` event and `response.failed` in one stream are one error for the
/// client, the one `response.failed` carries, in either order.
#[tokio::test]
async fn an_error_event_beside_response_failed_is_one_error_for_the_client() {
    let error = json!({"type": "error", "code": "server_error", "message": DETAIL});
    let terminal = failed(&json!({"code": "rate_limit_exceeded", "message": DETAIL}));
    for client in CLIENTS {
        let run = |events: &[Value]| {
            let wire = upstream_wire(true, events[0].clone()) + &data_lines(&events[1..]);
            Box::pin(exchange(client, true, Chain::WithFallbacks, 100, wire))
        };
        let alone = run(std::slice::from_ref(&terminal)).await;

        for events in [
            [error.clone(), terminal.clone()],
            [terminal.clone(), error.clone()],
        ] {
            assert_eq!(run(&events).await, alone, "{client:?}: {events:?}");
        }
    }
}
