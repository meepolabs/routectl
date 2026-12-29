//! What each client dialect is sent for an absent, a zero and a positive
//! cache-read count, on the complete body and the stream's usage: from
//! canonical usage, and from an upstream's reply bytes. The cache-write count
//! of an Anthropic stream is followed from its reply bytes too.

use std::collections::BTreeMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue};
use routectl_core::schema::{ChunkChoice, ChunkDelta, Usage, UsageDelta};
use routectl_core::{ChatChunk, ChatResponse, Choice, Message, MessageContent, Role};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, Router};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::anthropic::AnthropicIngress;
use super::openai::OpenAiIngress;
use super::openai_responses::ResponsesIngress;
use super::{IngressAdapter, StreamRequestContext};
use crate::handlers::ingress_handle::ingress_handle;
use crate::server::AppState;

const CACHE_KEYS: [&str; 4] = [
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "prompt_tokens_details",
    "input_tokens_details",
];

fn complete(adapter: &dyn IngressAdapter, read: Option<u32>) -> Value {
    let response = ChatResponse {
        id: "c1".into(),
        model: "m".into(),
        created: 1,
        choices: vec![Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        usage: Some(Usage {
            prompt_tokens: 100,
            completion_tokens: 7,
            total_tokens: 107,
            cache_read_input_tokens: read,
            ..Usage::default()
        }),
        ..ChatResponse::default()
    };
    let bytes = adapter.render_response(response).expect("renders");
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    body["usage"].clone()
}

/// The last usage object any rendered event of the stream carries.
fn streamed(adapter: &dyn IngressAdapter, read: Option<u32>) -> Value {
    let chunk = ChatChunk {
        id: "c1".into(),
        model: "m".into(),
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta::default(),
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        usage: Some(UsageDelta {
            prompt_tokens: Some(100),
            completion_tokens: Some(7),
            total_tokens: Some(107),
            cache_read_input_tokens: read,
            ..UsageDelta::default()
        }),
        ..ChatChunk::default()
    };
    let mut state = adapter.new_stream_state(&StreamRequestContext::default());
    let mut events = adapter
        .render_chunk(chunk, state.as_mut())
        .expect("renders");
    events.extend(adapter.render_eos(state.as_mut()));
    last_usage(events.iter().map(|e| e.data.as_str()))
}

fn last_usage<'a>(data: impl Iterator<Item = &'a str>) -> Value {
    data.filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter_map(|data| {
            [&data["usage"], &data["response"]["usage"]]
                .into_iter()
                .find(|usage| usage.is_object())
                .cloned()
        })
        .last()
        .expect("the stream reports usage")
}

/// The cache members of a rendered usage object.
fn cache_members(usage: &Value) -> Value {
    usage
        .as_object()
        .expect("usage object")
        .iter()
        .filter(|(key, _)| CACHE_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The cache-read members a client of `dialect` is sent for `count`.
fn expected_members(dialect: &str, count: Option<u32>) -> Value {
    match (dialect, count) {
        (_, None) => json!({}),
        ("chat", Some(n)) if n > 0 => {
            json!({"cache_read_input_tokens": n, "prompt_tokens_details": {"cached_tokens": n}})
        }
        ("responses", Some(n)) => json!({"input_tokens_details": {"cached_tokens": n}}),
        (_, Some(n)) => json!({"cache_read_input_tokens": n}),
    }
}

const COUNTS: [Option<u32>; 3] = [None, Some(0), Some(40)];

#[test]
fn a_zero_cache_read_is_visible_to_a_client_of_every_dialect() {
    let rows: [(&str, &dyn IngressAdapter); 3] = [
        ("anthropic", &AnthropicIngress),
        ("chat", &OpenAiIngress),
        ("responses", &ResponsesIngress),
    ];
    for (dialect, adapter) in rows {
        for count in COUNTS {
            // Act
            let body = cache_members(&complete(adapter, count));
            let stream = cache_members(&streamed(adapter, count));

            // Assert
            let want = expected_members(dialect, count);
            assert_eq!(body, want, "{dialect} complete, {count:?}");
            assert_eq!(stream, want, "{dialect} stream, {count:?}");
        }
    }
}

// ------------------------------------------- upstream bytes to client bytes

#[derive(Clone, Copy, Debug)]
enum Upstream {
    AnthropicStream,
    /// States the count as its cache write, beside a cache read of 40.
    AnthropicWriteStream,
    GeminiComplete,
    GeminiStream,
}

impl Upstream {
    const fn streams(self) -> bool {
        !matches!(self, Self::GeminiComplete)
    }

    fn provider(self, base: &str) -> ProviderEntry {
        let key = crate::test_secret::file_ref("k");
        match self {
            Self::AnthropicStream | Self::AnthropicWriteStream => {
                ProviderEntry::anthropic_api(key).with_base_url(base)
            }
            Self::GeminiComplete | Self::GeminiStream => {
                ProviderEntry::gemini(key).with_base_url(base)
            }
        }
    }

    fn reply(self, count: Option<u32>) -> ResponseTemplate {
        let template = ResponseTemplate::new(200);
        match self {
            Self::AnthropicStream => template.set_body_raw(
                anthropic_sse(with_count(
                    json!({"input_tokens": 100, "output_tokens": 1}),
                    "cache_read_input_tokens",
                    count,
                )),
                "text/event-stream",
            ),
            Self::AnthropicWriteStream => template.set_body_raw(
                anthropic_sse(with_count(
                    json!({"input_tokens": 100, "output_tokens": 1,
                        "cache_read_input_tokens": 40}),
                    "cache_creation_input_tokens",
                    count,
                )),
                "text/event-stream",
            ),
            Self::GeminiComplete => template.set_body_json(gemini_body(count)),
            Self::GeminiStream => template.set_body_raw(
                format!("data: {}\n\n", gemini_body(count)),
                "text/event-stream",
            ),
        }
    }
}

fn with_count(mut usage: Value, key: &str, count: Option<u32>) -> Value {
    if let Some(n) = count {
        usage[key] = json!(n);
    }
    usage
}

fn gemini_body(count: Option<u32>) -> Value {
    json!({
        "candidates": [{"content": {"parts": [{"text": "ok"}], "role": "model"},
                        "finishReason": "STOP", "index": 0}],
        "usageMetadata": with_count(
            json!({"promptTokenCount": 140, "candidatesTokenCount": 7, "totalTokenCount": 147}),
            "cachedContentTokenCount", count),
        "modelVersion": "u", "responseId": "r"
    })
}

/// An Anthropic stream opening with `opener` usage and closing with
/// output-only usage.
fn anthropic_sse(opener: Value) -> String {
    [
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "u",
            "content": [], "stop_reason": null, "stop_sequence": null, "usage": opener}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null},
               "usage": {"output_tokens": 7}}),
        json!({"type": "message_stop"}),
    ]
    .iter()
    .map(|e| {
        format!(
            "event: {}\ndata: {e}\n\n",
            e["type"].as_str().expect("type")
        )
    })
    .collect()
}

async fn router(upstream: Upstream, base: &str) -> Router {
    let config = Config {
        providers: BTreeMap::from([("p".to_string(), upstream.provider(base))]),
        models: BTreeMap::from([("m".to_string(), ModelEntry::new("p", "u"))]),
        aliases: BTreeMap::from([("a".to_string(), AliasValue::Single("m".to_string()))]),
        ..Default::default()
    };
    let cookies = tempfile::tempdir().expect("cookie scratch");
    crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        Arc::new(routectl_auth::MemoryStore::new()),
        cookies.path().join("cookies.json"),
        false,
    )
    .await
    .expect("router builds")
}

/// The usage a client of `dialect` receives when `upstream` replies with
/// `count`.
async fn client_usage(dialect: &str, upstream: Upstream, count: Option<u32>) -> Value {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(upstream.reply(count))
        .mount(&server)
        .await;
    let router = router(upstream, &server.uri()).await;
    let state = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    let stream = upstream.streams();
    let messages = json!([{"role": "user", "content": "hi"}]);
    let body = match dialect {
        "responses" => json!({"model": "a", "stream": stream, "input": "hi"}),
        _ => json!({"model": "a", "max_tokens": 16, "stream": stream, "messages": messages}),
    };
    let body = Ok(Bytes::from(body.to_string()));
    let response = match dialect {
        "anthropic" => ingress_handle(state, headers, None, body, AnthropicIngress).await,
        "chat" => ingress_handle(state, headers, None, body, OpenAiIngress).await,
        _ => ingress_handle(state, headers, None, body, ResponsesIngress).await,
    };
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("client body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf-8");
    if stream {
        last_usage(text.lines().filter_map(|line| line.strip_prefix("data: ")))
    } else {
        last_usage(std::iter::once(text.as_str()))
    }
}

#[tokio::test]
async fn an_upstreams_cache_read_reaches_a_client_of_every_dialect_as_it_was_stated() {
    let mut mismatches = Vec::new();
    for upstream in [
        Upstream::AnthropicStream,
        Upstream::GeminiComplete,
        Upstream::GeminiStream,
    ] {
        for dialect in ["anthropic", "chat", "responses"] {
            for count in COUNTS {
                // Act
                let got = cache_members(&client_usage(dialect, upstream, count).await);

                let want = expected_members(dialect, count);
                if got != want {
                    mismatches.push(format!(
                        "{upstream:?} to {dialect}, {count:?}: got {got}, want {want}"
                    ));
                }
            }
        }
    }

    // Assert
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[tokio::test]
async fn an_anthropic_streams_cache_write_reaches_the_client_dialects_that_have_one() {
    let anthropic = |write: Option<u32>| {
        with_count(
            json!({"cache_read_input_tokens": 40}),
            "cache_creation_input_tokens",
            write,
        )
    };
    let chat = |write: Option<u32>| {
        let mut usage = anthropic(write);
        usage["prompt_tokens_details"] =
            with_count(json!({"cached_tokens": 40}), "cache_write_tokens", write);
        usage
    };
    for count in COUNTS {
        for (dialect, want) in [
            ("anthropic", anthropic(count)),
            ("chat", chat(count)),
            (
                "responses",
                json!({"input_tokens_details": {"cached_tokens": 40}}),
            ),
        ] {
            // Act
            let usage = client_usage(dialect, Upstream::AnthropicWriteStream, count).await;

            // Assert
            assert_eq!(cache_members(&usage), want, "{dialect}, {count:?}");
        }
    }
}
