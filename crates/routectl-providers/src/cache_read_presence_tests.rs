//! Whether an absent, a zero and a positive upstream cache-read count stay
//! distinct in canonical usage, for every provider adapter on the complete
//! and the streamed path.

use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use routectl_core::{ChatChunk, ChatResponse, Result, UsageInputSource};
use serde_json::{Value, json};

const POSITIVE: u32 = 40;

/// `usage` with `count` at `key`, or without `key` when the count is absent.
fn with_count(mut usage: Value, key: &str, count: Option<u32>) -> Value {
    if let Some(n) = count {
        usage[key] = json!(n);
    }
    usage
}

/// The cache-read count a consumer holds after the whole stream: the last
/// one any chunk stated.
fn streamed_read(chunks: &[ChatChunk]) -> Option<u32> {
    let usages: Vec<_> = chunks.iter().filter_map(|c| c.usage.as_ref()).collect();
    assert!(!usages.is_empty(), "the stream reported usage");
    usages.iter().rev().find_map(|u| u.cache_read_input_tokens)
}

fn complete_read(response: Result<ChatResponse>) -> Option<u32> {
    response
        .expect("complete body parses")
        .usage
        .expect("usage reported")
        .cache_read_input_tokens
}

fn collect(stream: BoxStream<'static, Result<ChatChunk>>) -> Vec<ChatChunk> {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(stream.map(|c| c.expect("stream decodes")).collect())
}

fn frame(event_type: &str, payload: &Value) -> Vec<u8> {
    let string = |s: &str| HeaderValue::String(s.to_string().into());
    let message = Message::new(Bytes::from(payload.to_string()))
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string(event_type)));
    let mut wire = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut wire).expect("frame encodes");
    wire
}

// ---------------------------------------------------------------- Anthropic

fn anthropic_body(usage: Value) -> Value {
    json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn", "stop_sequence": null, "usage": usage
    })
}

fn anthropic_events(opener: Value, closing: Value) -> [Value; 3] {
    [
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [], "stop_reason": null, "stop_sequence": null, "usage": opener}}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": closing}),
        json!({"type": "message_stop"}),
    ]
}

fn anthropic_stream(opener: Value, closing: Value) -> Vec<ChatChunk> {
    let mut state = crate::anthropic_api::sse::SseState::default().with_vendor_opening();
    anthropic_events(opener, closing)
        .iter()
        .filter_map(|e| {
            state
                .parse_event("t", &e.to_string())
                .expect("event parses")
        })
        .collect()
}

fn invoke_stream(opener: Value, closing: Value) -> Vec<ChatChunk> {
    let wire: Vec<u8> = anthropic_events(opener, closing)
        .iter()
        .flat_map(|e| {
            frame(
                "chunk",
                &json!({"bytes": STANDARD.encode(e.to_string().as_bytes())}),
            )
        })
        .collect();
    let bytes = futures::stream::iter(vec![Ok(Bytes::from(wire))]);
    collect(crate::bedrock::eventstream::invoke_stream(
        "t".into(),
        bytes,
    ))
}

const ANTHROPIC_READ: &str = "cache_read_input_tokens";

fn anthropic_usage(count: Option<u32>) -> Value {
    with_count(
        json!({"input_tokens": 100, "output_tokens": 7}),
        ANTHROPIC_READ,
        count,
    )
}

fn output_only() -> Value {
    json!({"output_tokens": 7})
}

// ----------------------------------------------------------------- Converse

fn converse_usage(count: Option<u32>) -> Value {
    with_count(
        json!({"inputTokens": 100, "outputTokens": 7}),
        "cacheReadInputTokens",
        count,
    )
}

fn converse_complete(count: Option<u32>) -> Option<u32> {
    complete_read(crate::bedrock::converse::normalize_response(
        "t",
        json!({
            "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
            "stopReason": "end_turn", "usage": converse_usage(count)
        }),
    ))
}

fn converse_stream(count: Option<u32>) -> Option<u32> {
    let wire = [
        frame("messageStart", &json!({"role": "assistant"})),
        frame("messageStop", &json!({"stopReason": "end_turn"})),
        frame("metadata", &json!({"usage": converse_usage(count)})),
    ]
    .concat();
    let bytes = futures::stream::iter(vec![Ok(Bytes::from(wire))]);
    streamed_read(&collect(crate::bedrock::eventstream::converse_stream(
        "t".into(),
        bytes,
    )))
}

// ------------------------------------------------------------------- Gemini

fn gemini_body(count: Option<u32>) -> Value {
    json!({
        "candidates": [{"content": {"parts": [{"text": "ok"}], "role": "model"},
                        "finishReason": "STOP", "index": 0}],
        "usageMetadata": with_count(
            json!({"promptTokenCount": 140, "candidatesTokenCount": 7, "totalTokenCount": 147}),
            "cachedContentTokenCount", count),
        "modelVersion": "m", "responseId": "r"
    })
}

fn gemini_complete(count: Option<u32>) -> Option<u32> {
    let body = serde_json::from_value(gemini_body(count)).expect("gemini body");
    complete_read(crate::gemini::response::translate("t", body))
}

fn gemini_stream(count: Option<u32>) -> Option<u32> {
    use crate::gemini::sse::{GeminiStreamState, parse_data_line};
    let event = parse_data_line("t", &gemini_body(count).to_string()).expect("event parses");
    let chunks = GeminiStreamState::default()
        .parse_event("t", event)
        .expect("event applies");
    streamed_read(&chunks)
}

// ---------------------------------------------------------------- Responses

fn responses_body(count: Option<u32>) -> Value {
    json!({
        "id": "resp_1", "object": "response", "status": "completed", "model": "m",
        "output": [{"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
        "usage": {"input_tokens": 140, "output_tokens": 7, "total_tokens": 147,
                  "input_tokens_details": with_count(json!({}), "cached_tokens", count)}
    })
}

fn responses_complete(count: Option<u32>) -> Option<u32> {
    use crate::openai_responses::{AuthKind, response::translate};
    let body = serde_json::from_value(responses_body(count)).expect("responses body");
    complete_read(translate("t", AuthKind::ApiKey, body))
}

fn responses_stream(count: Option<u32>) -> Option<u32> {
    use crate::openai_responses::sse::{ResponsesStreamState, parse_data_line};
    let event = json!({"type": "response.completed", "response": responses_body(count)});
    let event = parse_data_line("t", &event.to_string()).expect("event parses");
    let chunks = ResponsesStreamState::default()
        .parse_event("t", event)
        .expect("event applies");
    streamed_read(&chunks)
}

// --------------------------------------------------- OpenAI-compatible Chat

fn chat_usage(count: Option<u32>) -> Value {
    json!({"prompt_tokens": 140, "completion_tokens": 7, "total_tokens": 147,
           "prompt_tokens_details": with_count(json!({}), "cached_tokens", count)})
}

fn chat_hit_tokens_usage(count: Option<u32>) -> Value {
    with_count(
        json!({"prompt_tokens": 140, "completion_tokens": 7, "total_tokens": 147}),
        "prompt_cache_hit_tokens",
        count,
    )
}

fn chat_complete(usage: Value) -> Option<u32> {
    use crate::openai_compat::{dialect::ReasoningDialect, response::normalize};
    let body = json!({
        "id": "c1", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                     "finish_reason": "stop"}],
        "usage": usage
    });
    complete_read(normalize("t", body, ReasoningDialect::Passthrough))
}

fn chat_usage_event(usage: Value) -> String {
    json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
           "choices": [], "usage": usage})
    .to_string()
}

fn chat_stream(usage: Value) -> Option<u32> {
    use crate::openai_compat::{dialect::ReasoningDialect, sse::parse_event};
    let chunk = parse_event(
        "t",
        &chat_usage_event(usage),
        ReasoningDialect::Passthrough,
        &mut 0,
    );
    streamed_read(&[chunk.expect("chunk parses").expect("a usage chunk")])
}

fn chat_think_tag_stream(usage: Value) -> Option<u32> {
    let chunk = crate::openai_compat::sse::ThinkTagAccumulator::new()
        .process("t", &chat_usage_event(usage));
    streamed_read(&[chunk.expect("chunk parses").expect("a usage chunk")])
}

/// One adapter path: how it reads a reply whose cache-read count is given.
struct Lane {
    name: &'static str,
    read: fn(Option<u32>) -> Option<u32>,
}

const LANES: [Lane; 17] = [
    Lane {
        name: "anthropic complete",
        read: |n| {
            complete_read(crate::anthropic_api::response::normalize(
                "t",
                anthropic_body(anthropic_usage(n)),
            ))
        },
    },
    Lane {
        name: "anthropic stream, closing usage restates a positive input",
        read: |n| streamed_read(&anthropic_stream(anthropic_usage(n), anthropic_usage(n))),
    },
    Lane {
        name: "anthropic stream, output-only closing usage",
        read: |n| streamed_read(&anthropic_stream(anthropic_usage(n), output_only())),
    },
    Lane {
        name: "bedrock invoke complete",
        read: |n| {
            complete_read(crate::bedrock::invoke::normalize_response(
                "t",
                anthropic_body(anthropic_usage(n)),
            ))
        },
    },
    Lane {
        name: "bedrock invoke stream, closing usage restates a positive input",
        read: |n| streamed_read(&invoke_stream(anthropic_usage(n), anthropic_usage(n))),
    },
    Lane {
        name: "bedrock invoke stream, output-only closing usage",
        read: |n| streamed_read(&invoke_stream(anthropic_usage(n), output_only())),
    },
    Lane {
        name: "bedrock converse complete",
        read: converse_complete,
    },
    Lane {
        name: "bedrock converse stream",
        read: converse_stream,
    },
    Lane {
        name: "gemini complete",
        read: gemini_complete,
    },
    Lane {
        name: "gemini stream",
        read: gemini_stream,
    },
    Lane {
        name: "responses complete",
        read: responses_complete,
    },
    Lane {
        name: "responses stream",
        read: responses_stream,
    },
    Lane {
        name: "chat complete",
        read: |n| chat_complete(chat_usage(n)),
    },
    Lane {
        name: "chat stream",
        read: |n| chat_stream(chat_usage(n)),
    },
    Lane {
        name: "chat stream, think-tag dialect",
        read: |n| chat_think_tag_stream(chat_usage(n)),
    },
    Lane {
        name: "chat complete, prompt_cache_hit_tokens",
        read: |n| chat_complete(chat_hit_tokens_usage(n)),
    },
    Lane {
        name: "chat stream, prompt_cache_hit_tokens",
        read: |n| chat_stream(chat_hit_tokens_usage(n)),
    },
];

#[test]
fn every_adapter_keeps_absent_zero_and_positive_cache_reads_distinct() {
    let mut mismatches = Vec::new();
    for lane in &LANES {
        for count in [None, Some(0), Some(POSITIVE)] {
            // Act
            let got = (lane.read)(count);

            if got != count {
                mismatches.push(format!("{}: sent {count:?}, got {got:?}", lane.name));
            }
        }
    }

    // Assert
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// What the closing chunk of an Anthropic-shape stream carries.
#[derive(Debug, PartialEq)]
struct Closing {
    read: Option<u32>,
    write: Option<u32>,
    prompt: Option<u32>,
    source: Option<UsageInputSource>,
}

fn closing_of(chunks: &[ChatChunk]) -> Closing {
    let chunk = chunks.last().expect("a closing chunk");
    let usage = chunk.usage.as_ref().expect("closing usage");
    Closing {
        read: usage.cache_read_input_tokens,
        write: usage.cache_creation_input_tokens,
        prompt: usage.prompt_tokens,
        source: chunk
            .upstream_meta
            .as_ref()
            .and_then(|m| m.usage_input_source),
    }
}

const fn closing(
    read: Option<u32>,
    write: Option<u32>,
    prompt: Option<u32>,
    source: Option<UsageInputSource>,
) -> Closing {
    Closing {
        read,
        write,
        prompt,
        source,
    }
}

const OPENING: Option<UsageInputSource> = Some(UsageInputSource::VendorOpening);
const EXPLICIT: Option<UsageInputSource> = Some(UsageInputSource::ExplicitFinal);

/// `(case, opener usage, closing usage, what the closing chunk carries)`.
fn stream_cases() -> Vec<(&'static str, Value, Value, Closing)> {
    let all_zero = json!({"input_tokens": 0, "output_tokens": 7,
        "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0});
    let opener = |read: u32| {
        json!({"input_tokens": 100, "output_tokens": 1,
            "cache_creation_input_tokens": 0, "cache_read_input_tokens": read})
    };
    let bare = json!({"input_tokens": 100, "output_tokens": 1});
    vec![
        (
            "positive opener, placeholder zeros: the opener is kept",
            opener(700),
            all_zero.clone(),
            closing(Some(700), Some(0), Some(800), OPENING),
        ),
        (
            "positive opener, output-only close: the opener is kept",
            opener(700),
            output_only(),
            closing(Some(700), Some(0), Some(800), OPENING),
        ),
        (
            "positive opener, close states only a zero read: the opener is kept",
            opener(700),
            json!({"output_tokens": 7, "cache_read_input_tokens": 0}),
            closing(Some(700), Some(0), Some(800), OPENING),
        ),
        (
            "zero opener, placeholder zeros: the read stays zero",
            opener(0),
            all_zero.clone(),
            closing(Some(0), Some(0), Some(100), OPENING),
        ),
        (
            "zero opener, output-only close: the zero is kept",
            opener(0),
            output_only(),
            closing(Some(0), Some(0), Some(100), OPENING),
        ),
        (
            "zero opener, close states only a positive input: the zero is kept",
            opener(0),
            json!({"input_tokens": 100, "output_tokens": 7}),
            closing(Some(0), Some(0), Some(100), EXPLICIT),
        ),
        (
            "opener without a read, close all zeros: the zero is kept",
            bare.clone(),
            all_zero.clone(),
            closing(Some(0), Some(0), Some(100), OPENING),
        ),
        (
            "opener without a read, close states a zero read and a positive input",
            bare.clone(),
            anthropic_usage(Some(0)),
            closing(Some(0), None, Some(100), EXPLICIT),
        ),
        (
            "no read stated anywhere",
            bare,
            output_only(),
            closing(None, None, Some(100), OPENING),
        ),
        (
            "zero opener with a cache write, output-only close: both are kept",
            json!({"input_tokens": 100, "output_tokens": 1,
                "cache_creation_input_tokens": 300, "cache_read_input_tokens": 0}),
            output_only(),
            closing(Some(0), Some(300), Some(400), OPENING),
        ),
        (
            "conflicting positives: the close wins",
            opener(700),
            anthropic_usage(Some(900)),
            closing(Some(900), Some(0), Some(1000), EXPLICIT),
        ),
        (
            "positive opener, close states a zero read and a positive input: the close wins",
            opener(700),
            anthropic_usage(Some(0)),
            closing(Some(0), Some(0), Some(100), EXPLICIT),
        ),
        (
            "zeros in every input count of both events: a zero read, no prompt total",
            json!({"input_tokens": 0, "output_tokens": 1,
                "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}),
            all_zero,
            closing(Some(0), Some(0), None, None),
        ),
    ]
}

#[test]
fn an_anthropic_shape_stream_settles_the_cache_read_from_its_two_reports() {
    let mut mismatches = Vec::new();
    for (case, opener, close, want) in stream_cases() {
        // Act
        let anthropic = closing_of(&anthropic_stream(opener.clone(), close.clone()));
        let invoke = closing_of(&invoke_stream(opener, close));

        for (lane, got) in [("anthropic", anthropic), ("invoke", invoke)] {
            if got != want {
                mismatches.push(format!("{lane}: {case}: got {got:?}, want {want:?}"));
            }
        }
    }

    // Assert
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn a_later_closing_event_does_not_zero_a_positive_read_an_earlier_one_reported() {
    let zeros = json!({"input_tokens": 0, "output_tokens": 9, "cache_read_input_tokens": 0});
    for (name, last) in [("output-only", output_only()), ("placeholder zeros", zeros)] {
        // Arrange
        let [start, first, _] =
            anthropic_events(anthropic_usage(Some(0)), anthropic_usage(Some(900)));
        let [_, second, stop] = anthropic_events(json!(null), last);
        let mut state = crate::anthropic_api::sse::SseState::default();

        // Act
        let chunks: Vec<_> = [start, first, second, stop]
            .iter()
            .filter_map(|e| {
                state
                    .parse_event("t", &e.to_string())
                    .expect("event parses")
            })
            .collect();

        // Assert
        assert_eq!(streamed_read(&chunks), Some(900), "{name}");
    }
}

#[test]
fn a_gemini_terminal_event_replaces_the_whole_interim_usage() {
    use crate::gemini::sse::{GeminiStreamState, parse_data_line};
    // Arrange: an interim event reporting a positive cached count, then a
    // terminal event whose own usage states `last`, or no usage at all.
    let interim = json!({
        "candidates": [{"content": {"parts": [{"text": "o"}], "role": "model"}, "index": 0}],
        "usageMetadata": {"promptTokenCount": 140, "cachedContentTokenCount": 40}
    });
    let mut without_usage = gemini_body(None);
    without_usage
        .as_object_mut()
        .expect("object")
        .remove("usageMetadata");
    let rows = [
        ("no usage on the terminal event", without_usage, Some(40)),
        ("terminal count absent", gemini_body(None), None),
        ("terminal count zero", gemini_body(Some(0)), Some(0)),
        ("terminal count positive", gemini_body(Some(90)), Some(90)),
    ];

    for (name, terminal, want) in rows {
        // Act
        let mut state = GeminiStreamState::default();
        let mut chunks = Vec::new();
        for event in [&interim, &terminal] {
            let event = parse_data_line("t", &event.to_string()).expect("event parses");
            chunks.extend(state.parse_event("t", event).expect("event applies"));
        }

        // Assert
        assert_eq!(streamed_read(&chunks), want, "{name}");
    }
}
