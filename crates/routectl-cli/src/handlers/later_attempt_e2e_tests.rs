//! What a request's second attempt sends and returns, through
//! `ingress_handle` with the real parsers, egresses and renderers: the body
//! the next pool seat gets, the whole reply a client reads after a fallback,
//! and the error it reads when every target failed. Against the scripted
//! loopback upstream in `opening_rig`.

use routectl_router::PoolEntry;
use routectl_router::config::SeatSelection;
use serde_json::{Value, json};

use super::opening_rig::*;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;

const ALIAS: &str = "ask";
/// Dials the second target of [`ALIAS`] alone.
const DIRECT: &str = "direct";
const ANTHROPIC_MODEL: &str = "claude-opus-4-7";

fn unavailable() -> Script {
    Script::error(
        503,
        &json!({"type": "error", "error": {"type": "api_error", "message": "down"}}),
    )
}

/// A Messages body with thinking, tools, a signed thinking turn, a tool pair
/// and cache markers, whose tool result reads `result`.
fn tool_history_body(model: &str, result: &str) -> Value {
    let marker = json!({"type": "ephemeral", "ttl": "1h"});
    json!({
        "model": model,
        "max_tokens": 4096,
        "thinking": {"type": "enabled", "budget_tokens": 2048},
        "system": [
            {"type": "text", "text": "Answer briefly."},
            {"type": "text", "text": "Cite the file.", "cache_control": marker},
        ],
        "tools": [
            {"name": "search", "description": "Find text", "input_schema": {"type": "object"}},
            {"name": "read", "input_schema": {"type": "object"}, "cache_control": marker},
        ],
        "tool_choice": {"type": "auto"},
        "messages": [
            {"role": "user", "content": "Where is it?"},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Search first.", "signature": "EgVzaWcxMQ=="},
                {"type": "tool_use", "id": "toolu_A", "name": "search", "input": {"q": "x"}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_A", "content": result},
                {"type": "text", "text": "Go on."},
            ]},
        ],
    })
}

#[tokio::test]
async fn the_next_pool_seat_gets_the_whole_request_the_first_seat_refused() {
    for stream in [false, true] {
        // Arrange: two login seats; the first is down.
        let upstream = Upstream::start().await;
        upstream.mount("/seat-a/v1/messages", "", unavailable());
        let served = if stream {
            Script::sse(anthropic_stream(Some(OPENER), Some(TERMINAL)))
        } else {
            Script::json(&anthropic_tool_reply())
        };
        upstream.mount("/seat-b/v1/messages", "", served);
        let mut pooled = config(
            vec![
                ("a", oauth_seat(upstream.base(), "/seat-a", "a")),
                ("b", oauth_seat(upstream.base(), "/seat-b", "b")),
            ],
            &[(ALIAS, "pool", ANTHROPIC_MODEL)],
            &[],
        );
        pooled.pools.insert(
            "pool".to_string(),
            PoolEntry::new(vec!["a".to_string(), "b".to_string()])
                .with_seat_selection(SeatSelection::FillFirst),
        );
        let state = daemon(build(pooled).await);
        let mut request = tool_history_body(ALIAS, "{\n  \"rows\": [1, 2]\n}");
        request["stream"] = json!(stream);

        // Act
        let turn = send(
            &state,
            AnthropicIngress,
            session_headers(Some(SESSION)),
            &request,
        )
        .await;

        // Assert: both seats got the whole request; only the model name and
        // the tool result's whitespace changed.
        assert_eq!(turn.status.as_u16(), 200, "stream={stream}: {}", turn.raw);
        let mut expected = tool_history_body(ANTHROPIC_MODEL, "{\"rows\":[1,2]}");
        if stream {
            expected["stream"] = json!(true);
        }
        for seat in ["/seat-a", "/seat-b"] {
            let bodies = upstream.bodies(&format!("{seat}/v1/messages"));
            assert_eq!(bodies.len(), 1, "stream={stream} {seat}");
            let sent: Value = serde_json::from_str(&bodies[0]).expect("json body");
            assert_eq!(sent, expected, "stream={stream} {seat}");
        }
    }
}

fn anthropic_tool_reply() -> Value {
    json!({
        "id": "msg_01", "type": "message", "role": "assistant", "model": ANTHROPIC_MODEL,
        "content": [
            {"type": "text", "text": "Searching."},
            {"type": "tool_use", "id": "toolu_R", "name": "search", "input": {"q": "y"}},
        ],
        "stop_reason": "tool_use", "stop_sequence": null,
        "usage": {"input_tokens": 101, "output_tokens": 17,
                  "cache_read_input_tokens": 33, "cache_creation_input_tokens": 5},
    })
}

fn chat_tool_reply() -> Value {
    json!({
        "id": "cc_1", "object": "chat.completion", "created": 1, "model": "glm-4.6",
        "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
            "role": "assistant", "content": "Searching.",
            "tool_calls": [{"id": "toolu_R", "type": "function",
                            "function": {"name": "search", "arguments": "{\"q\":\"y\"}"}}]}}],
        "usage": {"prompt_tokens": 139, "completion_tokens": 17, "total_tokens": 156,
                  "prompt_tokens_details": {"cached_tokens": 33}},
    })
}

/// Target `a` speaks Messages at `a`'s `/a`; target `b` speaks Messages or
/// Chat Completions at `b`'s `/b`. Separate origins, because a refused
/// request is not sent to the same origin again.
async fn two_targets(
    a: &Upstream,
    b: &Upstream,
    b_speaks_chat: bool,
) -> std::sync::Arc<crate::server::AppState> {
    let (second, model) = if b_speaks_chat {
        (compat_provider(b.base(), "/b"), "glm-4.6")
    } else {
        (anthropic_provider(b.base(), "/b"), ANTHROPIC_MODEL)
    };
    daemon(
        build(config(
            vec![("a", anthropic_provider(a.base(), "/a")), ("b", second)],
            &[("first", "a", ANTHROPIC_MODEL), ("second", "b", model)],
            &[(ALIAS, &["first", "second"]), (DIRECT, &["second"])],
        ))
        .await,
    )
}

/// The blocks of `kind` in a Messages reply.
fn blocks(reply: &Value, kind: &str) -> Vec<Value> {
    reply["content"]
        .as_array()
        .expect("content blocks")
        .iter()
        .filter(|block| block["type"] == kind)
        .cloned()
        .collect()
}

/// The reply equals what the same target answers when dialed alone, and
/// carries the upstream's text, call, stop reason and usage.
#[tokio::test]
async fn a_whole_reply_after_a_fallback_equals_the_reply_of_a_direct_dial() {
    let rows = [
        (
            "messages",
            "/b/v1/messages",
            false,
            anthropic_tool_reply(),
            (101, 5),
        ),
        (
            "chat",
            "/b/v1/chat/completions",
            true,
            chat_tool_reply(),
            (106, 0),
        ),
    ];

    for (name, path, speaks_chat, reply, (input, cache_write)) in rows {
        // Arrange
        let (a, b) = (Upstream::start().await, Upstream::start().await);
        a.mount("/a/v1/messages", "", unavailable());
        b.mount(path, "", Script::json(&reply));
        let state = two_targets(&a, &b, speaks_chat).await;
        let ask = async |alias: &str| {
            let request = messages_body(alias, &turn_one(), false);
            let headers = session_headers(Some(SESSION));
            let turn = send(&state, AnthropicIngress, headers, &request).await;
            assert_eq!(turn.status.as_u16(), 200, "{name} {alias}: {}", turn.raw);
            serde_json::from_str::<Value>(&turn.raw).expect("json body")
        };

        // Act
        let direct = ask(DIRECT).await;
        assert_eq!(a.hits("/a/v1/messages"), 0, "{name}: premise");
        let fallen_back = ask(ALIAS).await;
        assert_eq!(a.hits("/a/v1/messages"), 1, "{name}: premise");

        // Assert: each reply names the alias its client asked for.
        assert_eq!(direct["model"], DIRECT, "{name}");
        let mut expected = direct;
        expected["model"] = json!(ALIAS);
        assert_eq!(fallen_back, expected, "{name}");
        assert_eq!(
            blocks(&fallen_back, "text"),
            [json!({"type": "text", "text": "Searching."})],
            "{name}"
        );
        assert_eq!(
            blocks(&fallen_back, "tool_use"),
            [json!({"type": "tool_use", "id": "toolu_R", "name": "search", "input": {"q": "y"}})],
            "{name}"
        );
        assert_eq!(fallen_back["stop_reason"], "tool_use", "{name}");
        let usage = &fallen_back["usage"];
        assert_eq!(usage["input_tokens"], input, "{name}: {usage}");
        assert_eq!(usage["output_tokens"], 17, "{name}: {usage}");
        assert_eq!(usage["cache_read_input_tokens"], 33, "{name}: {usage}");
        assert_eq!(
            usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
            cache_write,
            "{name}: {usage}"
        );
    }
}

#[tokio::test]
async fn a_refused_request_is_the_error_the_client_reads_whichever_target_answered_last() {
    let refusal = || {
        Script::error(
            400,
            &json!({"type": "error", "error": {
                "type": "invalid_request_error", "message": "the request is malformed"}}),
        )
    };
    let message = "upstream error (HTTP 400): the request is malformed";
    let messages_error = json!({"type": "error", "error": {
        "type": "invalid_request_error", "message": message}});
    let chat_error = json!({"error": {
        "type": "invalid_request_error", "code": "invalid_request_error",
        "message": message, "param": null}});

    for refused_first in [true, false] {
        for stream in [false, true] {
            // Arrange
            let (a, b) = (Upstream::start().await, Upstream::start().await);
            let (first, second) = if refused_first {
                (refusal(), unavailable())
            } else {
                (unavailable(), refusal())
            };
            a.mount("/a/v1/messages", "", first);
            b.mount("/b/v1/messages", "", second);
            let state = two_targets(&a, &b, false).await;
            let request = messages_body(ALIAS, &turn_one(), stream);
            let chat_request = json!({"model": ALIAS, "stream": stream, "messages": turn_one()});

            // Act
            let headers = session_headers(Some(SESSION));
            let messages = send(&state, AnthropicIngress, headers.clone(), &request).await;
            let chat = send(&state, OpenAiIngress, headers, &chat_request).await;

            // Assert
            let label = format!("refused_first={refused_first} stream={stream}");
            assert_eq!(a.hits("/a/v1/messages"), 2, "{label}: premise");
            assert_eq!(b.hits("/b/v1/messages"), 2, "{label}: premise");
            for (client, turn, expected) in [
                ("messages", messages, &messages_error),
                ("chat", chat, &chat_error),
            ] {
                assert_eq!(turn.status.as_u16(), 400, "{label} {client}: {}", turn.raw);
                let received: Value = serde_json::from_str(&turn.raw).expect("json envelope");
                assert_eq!(&received, expected, "{label} {client}");
            }
        }
    }
}
