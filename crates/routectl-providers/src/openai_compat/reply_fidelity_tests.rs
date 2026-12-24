//! What a Chat upstream replies reaches the caller complete and in order,
//! from a whole reply and from a stream.

use futures::StreamExt;
use routectl_core::{ChatChunk, ChatRequest, Error, Provider, Result};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{OpenAiCompatConfig, OpenAiCompatProvider, ReasoningDialect};

async fn provider_answering(
    dialect: ReasoningDialect,
    answer: ResponseTemplate,
) -> (MockServer, OpenAiCompatProvider) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&server)
        .await;
    let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
        reasoning_dialect: dialect,
        ..OpenAiCompatConfig::new("reply-test", server.uri(), "api-key-fixture")
    });
    (server, provider)
}

fn user_request() -> ChatRequest {
    serde_json::from_value(json!({
        "model": "m", "messages": [{"role": "user", "content": "hi"}],
    }))
    .expect("fixture is a canonical request")
}

/// The `choices` a whole reply carrying `choices` is delivered as.
async fn whole_choices(dialect: ReasoningDialect, choices: Value) -> Value {
    let answer = ResponseTemplate::new(200)
        .set_body_json(json!({"id": "c", "model": "m", "created": 1, "choices": choices}));
    let (_server, provider) = provider_answering(dialect, answer).await;
    let reply = provider.complete(user_request()).await.expect("a reply");
    serde_json::to_value(reply.choices).expect("choices serialize")
}

/// Every item a stream of `frames`, closed by `[DONE]`, delivers.
async fn stream_items(dialect: ReasoningDialect, frames: &[Value]) -> Vec<Result<ChatChunk>> {
    let body: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .chain(std::iter::once("data: [DONE]\n\n".to_owned()))
        .collect();
    let answer = ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body);
    let (_server, provider) = provider_answering(dialect, answer).await;
    provider
        .stream(user_request())
        .await
        .expect("stream opens")
        .collect()
        .await
}

fn frame(choices: Value) -> Value {
    json!({"id": "c", "model": "m", "choices": choices})
}

fn delta(delta: Value) -> Value {
    frame(json!([{"index": 0, "delta": delta, "finish_reason": null}]))
}

fn finish(reason: &str) -> Value {
    frame(json!([{"index": 0, "delta": {}, "finish_reason": reason}]))
}

/// The entries of the array member `key` over all of choice `index`'s
/// deltas, in arrival order.
fn streamed_entries(items: &[Result<ChatChunk>], index: u32, key: &str) -> Vec<Value> {
    items
        .iter()
        .map(|item| item.as_ref().expect("no stream error"))
        .flat_map(|chunk| &chunk.choices)
        .filter(|choice| choice.index == index)
        .filter_map(|choice| {
            let delta = serde_json::to_value(&choice.delta).expect("delta serializes");
            delta.get(key)?.as_array().cloned()
        })
        .flatten()
        .collect()
}

/// `(format, text)` of each typed reasoning entry; ids are generated.
fn lifted(details: &[Value]) -> Vec<(&str, &str)> {
    details
        .iter()
        .map(|d| {
            (
                d["format"].as_str().expect("a format tag"),
                d["text"].as_str().expect("reasoning text"),
            )
        })
        .collect()
}

#[tokio::test]
async fn parallel_calls_and_upstream_reasoning_details_arrive_unchanged_and_in_order() {
    let details = json!([
        {"type": "reasoning.text", "id": "r0", "format": "anthropic-claude-v1", "index": 0,
         "text": "weighing", "signature": "c2ln"},
        {"type": "reasoning.encrypted", "id": "r1", "format": "openai-responses-v1", "index": 1,
         "data": "b3BhcXVl"},
    ]);
    let call = |id: &str, arguments: &str| {
        json!({"id": id, "type": "function",
               "function": {"name": "lookup", "arguments": arguments}})
    };
    let calls = json!([
        call("call_b", "{\"city\": \"Oslo\"}"),
        call("call_a", "{\"city\": \"Bergen\"}")
    ]);
    let mut call_deltas = calls.clone();
    call_deltas[0]["index"] = json!(0);
    call_deltas[1]["index"] = json!(1);

    for dialect in [ReasoningDialect::OpenAi, ReasoningDialect::OpenRouter] {
        let whole = whole_choices(
            dialect,
            json!([{"index": 0, "finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": null,
                "reasoning_details": details, "tool_calls": calls,
            }}]),
        )
        .await;
        let streamed = stream_items(
            dialect,
            &[
                delta(json!({"role": "assistant", "reasoning_details": details})),
                delta(json!({"tool_calls": call_deltas})),
                finish("tool_calls"),
            ],
        )
        .await;

        let message = &whole[0]["message"];
        assert_eq!(message["reasoning_details"], details, "{dialect:?} whole");
        assert_eq!(message["tool_calls"], calls, "{dialect:?} whole");
        assert_eq!(
            json!(streamed_entries(&streamed, 0, "reasoning_details")),
            details,
            "{dialect:?} streamed"
        );
        assert_eq!(
            json!(streamed_entries(&streamed, 0, "tool_calls")),
            call_deltas,
            "{dialect:?} streamed"
        );
    }
}

#[tokio::test]
async fn plain_reasoning_becomes_one_typed_entry_on_every_choice() {
    for (dialect, format) in [
        (ReasoningDialect::DeepSeek, "deepseek-v1"),
        (ReasoningDialect::Vllm, "vllm-reasoning-v1"),
    ] {
        let whole = whole_choices(
            dialect,
            json!([
                {"index": 0, "finish_reason": "stop", "message":
                    {"role": "assistant", "content": "a", "reasoning_content": "first"}},
                {"index": 1, "finish_reason": "stop", "message":
                    {"role": "assistant", "content": "b", "reasoning_content": "second"}},
            ]),
        )
        .await;
        let streamed = stream_items(
            dialect,
            &[
                frame(json!([
                    {"index": 0, "delta": {"reasoning_content": "first"}, "finish_reason": null},
                    {"index": 1, "delta": {"reasoning_content": "second"}, "finish_reason": null},
                ])),
                frame(json!([
                    {"index": 0, "delta": {}, "finish_reason": "stop"},
                    {"index": 1, "delta": {}, "finish_reason": "stop"},
                ])),
            ],
        )
        .await;

        for (choice, text) in [(0_u32, "first"), (1, "second")] {
            let whole_details = whole[choice as usize]["message"]["reasoning_details"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let streamed_details = streamed_entries(&streamed, choice, "reasoning_details");
            assert_eq!(
                lifted(&whole_details),
                [(format, text)],
                "{dialect:?} whole, choice {choice}"
            );
            assert_eq!(
                lifted(&streamed_details),
                [(format, text)],
                "{dialect:?} streamed, choice {choice}"
            );
        }
    }
}

#[tokio::test]
async fn usage_and_finish_reason_each_arrive_once_in_the_order_sent() {
    let usage = || {
        json!({"id": "c", "model": "m", "choices": [],
               "usage": {"prompt_tokens": 7, "completion_tokens": 2, "total_tokens": 9}})
    };
    let usage_seen = json!({"usage": [7, 2, 9]});
    let finish_seen = json!({"finish": "stop"});
    let rows = [
        (
            "usage first",
            [usage(), finish("stop")],
            [&usage_seen, &finish_seen],
        ),
        (
            "finish first",
            [finish("stop"), usage()],
            [&finish_seen, &usage_seen],
        ),
    ];
    for (name, [third, fourth], expected) in rows {
        let items = stream_items(
            ReasoningDialect::OpenAi,
            &[delta(json!({"content": "ok"})), third, fourth],
        )
        .await;

        let mut seen = Vec::new();
        for item in &items {
            let chunk = item.as_ref().expect("no stream error");
            if let Some(u) = &chunk.usage {
                seen.push(json!({"usage": [u.prompt_tokens, u.completion_tokens, u.total_tokens]}));
            }
            for reason in chunk
                .choices
                .iter()
                .filter_map(|c| c.finish_reason.as_ref())
            {
                seen.push(json!({"finish": reason}));
            }
        }
        assert_eq!(seen.iter().collect::<Vec<_>>(), expected, "{name}");
    }
}

#[tokio::test]
async fn an_error_object_after_text_ends_the_stream_with_the_upstream_error() {
    let text = |text: &str, error: Option<Value>| {
        let mut frame = delta(json!({"content": text}));
        if let Some(error) = error {
            frame["error"] = error;
        }
        frame
    };
    let error = json!({"error":
        {"message": "model overloaded", "type": "overloaded_error", "code": 503}});
    // A null `error` member on an ordinary chunk is not an error.
    let rows = [
        ("no error member", None, None),
        ("null error member", Some(Value::Null), None),
        ("error object", None, Some(error)),
    ];
    for dialect in [ReasoningDialect::OpenAi, ReasoningDialect::RawThinkTag] {
        for (name, member, failure) in &rows {
            let mut frames = vec![text("one ", member.clone()), text("two", member.clone())];
            frames.extend(failure.clone());
            frames.push(text(" three", None));
            frames.push(finish("stop"));

            let items = stream_items(dialect, &frames).await;

            let received: String = items
                .iter()
                .filter_map(|item| item.as_ref().ok())
                .flat_map(|chunk| &chunk.choices)
                .filter_map(|choice| choice.delta.content.as_deref())
                .collect();
            let errors: Vec<(u16, &str, Option<&str>)> = items
                .iter()
                .filter_map(|item| item.as_ref().err())
                .map(|err| match err {
                    Error::Upstream {
                        status,
                        body,
                        upstream_type,
                        ..
                    } => (*status, body.as_str(), upstream_type.as_deref()),
                    other => panic!("{dialect:?} {name}: not an upstream error: {other:?}"),
                })
                .collect();
            if failure.is_some() {
                assert_eq!(received, "one two", "{dialect:?} {name}");
                assert_eq!(
                    errors,
                    [(503, "model overloaded", Some("overloaded_error"))],
                    "{dialect:?} {name}"
                );
                assert!(
                    items.last().is_some_and(Result::is_err),
                    "{dialect:?} {name}"
                );
            } else {
                assert_eq!(received, "one two three", "{dialect:?} {name}");
                assert!(errors.is_empty(), "{dialect:?} {name}: {errors:?}");
            }
        }
    }
}
