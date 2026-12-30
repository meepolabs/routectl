//! What each client receives, and what the router and the ledger record,
//! when a reply holds refusal text: streamed, as canonical chunks from a
//! scripted provider, and whole, from a loopback Chat upstream. Every request
//! runs through the real `ingress_handle` to client bytes.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Bytes, to_bytes};
use futures::stream::{BoxStream, StreamExt as _};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, Error, OpaqueSseEvent, Provider,
    Result, UsageDelta,
};
use routectl_router::{AliasValue, Config, ProviderEntry, ResolvedModel, Router};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, open};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::ingress_handle::ingress_handle;
use super::reply_content_e2e_tests::{
    PARIS, TEXT, THOUGHT, chat_reply, chat_whole, messages_reply, received, request, text_block,
    tool_use_blocks,
};
use super::zero_detection_tests::{
    ALIAS, Ingress, case, chat_provider, deepseek_model, event_payloads, json_headers,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];
const REFUSAL: &str = "I can't help with that.";
const FALLBACK_TEXT: &str = "fallback answer";

// --- the scripted upstreams ---------------------------------------------------

pub(super) fn on_choice(index: u32, delta: ChunkDelta) -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index,
            delta,
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        ..ChatChunk::default()
    }
}

pub(super) fn text_delta(text: &str) -> ChunkDelta {
    ChunkDelta {
        content: Some(text.into()),
        ..ChunkDelta::default()
    }
}

pub(super) fn refusal_delta(text: &str) -> ChunkDelta {
    ChunkDelta {
        refusal: Some(text.into()),
        ..ChunkDelta::default()
    }
}

fn text(text: &str) -> ChatChunk {
    on_choice(0, text_delta(text))
}

fn refusal(text: &str) -> ChatChunk {
    on_choice(0, refusal_delta(text))
}

fn thinking() -> ChatChunk {
    let detail = json!({"type": "reasoning.text", "text": THOUGHT, "index": 0});
    on_choice(
        0,
        ChunkDelta {
            reasoning_details: vec![serde_json::from_value(detail).expect("a detail")],
            ..ChunkDelta::default()
        },
    )
}

fn paris_call() -> Value {
    json!({"index": 0, "id": "call_a", "type": "function",
           "function": {"name": "weather", "arguments": PARIS}})
}

fn call() -> ChatChunk {
    on_choice(
        0,
        ChunkDelta {
            tool_calls: Some(vec![paris_call()]),
            ..ChunkDelta::default()
        },
    )
}

fn server_tool_block() -> Value {
    json!({"type": "server_tool_use", "id": "srv_1", "name": "web_search", "input": {}})
}

/// A block of a tool the provider runs itself.
fn server_tool() -> ChatChunk {
    ChatChunk {
        opaque_events: vec![
            OpaqueSseEvent::ContentBlockStart {
                upstream_index: 1,
                type_tag: "server_tool_use".into(),
                raw_data: server_tool_block().to_string().into_bytes(),
            },
            OpaqueSseEvent::ContentBlockStop { upstream_index: 1 },
        ],
        ..ChatChunk::default()
    }
}

fn finish(reason: &str) -> ChatChunk {
    let mut chunk = on_choice(0, ChunkDelta::default());
    chunk.choices[0].finish_reason = Some(reason.into());
    chunk
}

fn matched_stop() -> ChatChunk {
    let mut chunk = finish("stop");
    chunk.choices[0].matched_stop_sequence = Some("END".into());
    chunk
}

fn usage() -> Option<UsageDelta> {
    Some(UsageDelta {
        prompt_tokens: Some(3),
        completion_tokens: Some(1),
        total_tokens: Some(4),
        ..UsageDelta::default()
    })
}

pub(super) fn usage_chunk() -> ChatChunk {
    ChatChunk {
        usage: usage(),
        ..ChatChunk::default()
    }
}

/// Where a stream reports its usage, which decides the render path that
/// closes the message.
#[derive(Clone, Copy, Debug)]
enum Usage {
    WithTheFinish,
    AfterTheFinish,
    Never,
}

impl Usage {
    const ALL: [Self; 3] = [Self::WithTheFinish, Self::AfterTheFinish, Self::Never];

    fn close(self, mut finish: ChatChunk) -> Vec<ChatChunk> {
        match self {
            Self::WithTheFinish => {
                finish.usage = usage();
                vec![finish]
            }
            Self::AfterTheFinish => vec![finish, usage_chunk()],
            Self::Never => vec![finish],
        }
    }
}

/// A provider that streams `chunks`, then an upstream error when `fails`.
struct Scripted {
    chunks: Vec<ChatChunk>,
    fails: bool,
    calls: AtomicUsize,
}

impl Scripted {
    fn new(chunks: Vec<ChatChunk>, fails: bool) -> Arc<Self> {
        Arc::new(Self {
            chunks,
            fails,
            calls: AtomicUsize::new(0),
        })
    }
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn id(&self) -> &'static str {
        "scripted"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("scripted", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(Error::upstream("scripted", 500, "unused"))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut items: Vec<Result<ChatChunk>> = self.chunks.iter().cloned().map(Ok).collect();
        if self.fails {
            items.push(Err(Error::upstream("scripted", 503, "overloaded")));
        }
        Ok(futures::stream::iter(items).boxed())
    }
}

// --- one exchange -------------------------------------------------------------

pub(super) type Figures = (Option<String>, Option<i64>, Option<i64>);

/// What two requests in a row left behind on a two-target chain whose
/// breakers open on one failure.
pub(super) struct Exchange {
    /// The first reply.
    pub(super) body: Vec<u8>,
    /// `(model, outcome, fallback_count)` of each ledger row.
    pub(super) recorded: Vec<(String, String, i64)>,
    /// Finish reason, input and output tokens of the first ledger row.
    pub(super) figures: Figures,
    /// Calls the first target received: one means its breaker opened.
    pub(super) primary_calls: usize,
    pub(super) fallback_calls: usize,
}

pub(super) async fn exchange(client: Ingress, chunks: Vec<ChatChunk>, fails: bool) -> Exchange {
    let tmp = TempDir::new().expect("tempdir");
    let primary = Scripted::new(chunks, fails);
    let fallback = Scripted::new(vec![text(FALLBACK_TEXT), finish("stop")], false);
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    let mut models = BTreeMap::new();
    for (nickname, provider) in [("m1", &primary), ("m2", &fallback)] {
        let mut entry = ProviderEntry::openai_compat(
            "https://example.test/v1",
            crate::test_secret::file_ref("k"),
        );
        entry.runtime.circuit_failures = Some(1);
        config.providers.insert(nickname.into(), entry);
        let provider: Arc<dyn Provider> = Arc::<Scripted>::clone(provider);
        let model = ResolvedModel::new(nickname, nickname, provider, "upstream");
        models.insert(nickname.to_string(), Arc::new(model));
    }
    config.aliases.insert(
        ALIAS.into(),
        AliasValue::Chain(vec!["m1".into(), "m2".into()]),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    let ledger = tmp.path().join("usage.db");
    let (handle, writer) = start_writer(ledger.clone(), CHANNEL_CAPACITY, 0);
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let state = AppState::for_test_with_usage(swap, handle.clone());
    let mut replies = Vec::new();
    for at in 0..2 {
        let state = Arc::clone(&state);
        let id = Some(RequestId(format!("r{at}")));
        let body = Ok(Bytes::from(request(client, true).to_string()));
        let headers = json_headers();
        let resp = match client {
            Ingress::Anthropic => ingress_handle(state, headers, id, body, AnthropicIngress).await,
            Ingress::Chat => ingress_handle(state, headers, id, body, OpenAiIngress).await,
            Ingress::Responses => ingress_handle(state, headers, id, body, ResponsesIngress).await,
        };
        assert_eq!(resp.status(), 200, "{client:?}");
        let body = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        replies.push(body.to_vec());
    }
    drop(state);
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let ledger = open(&ledger).expect("open ledger");
    let figures = ledger
        .conn()
        .query_row(
            "SELECT finish_reason, input_tokens, output_tokens FROM requests ORDER BY rowid",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("a row");
    let recorded = ledger
        .conn()
        .prepare("SELECT model, outcome, fallback_count FROM requests ORDER BY rowid")
        .expect("prepare")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query")
        .collect::<std::result::Result<_, _>>()
        .expect("rows");
    Exchange {
        body: replies.swap_remove(0),
        recorded,
        figures,
        primary_calls: primary.calls.load(Ordering::SeqCst),
        fallback_calls: fallback.calls.load(Ordering::SeqCst),
    }
}

/// The text a stream client is shown, refusal text included.
pub(super) fn shown(client: Ingress, body: &[u8]) -> String {
    event_payloads(body)
        .iter()
        .filter_map(|event| match client {
            Ingress::Anthropic => event["delta"]["text"].as_str(),
            Ingress::Chat => {
                let delta = &event["choices"][0]["delta"];
                delta["refusal"].as_str().or(delta["content"].as_str())
            }
            Ingress::Responses => ["response.refusal.delta", "response.output_text.delta"]
                .contains(&event["type"].as_str().unwrap_or_default())
                .then(|| event["delta"].as_str())
                .flatten(),
        })
        .collect()
}

/// The `delta` of every `message_delta` in a Messages stream.
fn message_deltas(body: &[u8]) -> Vec<Value> {
    event_payloads(body)
        .into_iter()
        .filter(|event| event["type"] == "message_delta")
        .map(|event| event["delta"].clone())
        .collect()
}

fn refusal_block() -> Value {
    json!({"type": "text", "text": REFUSAL})
}

// --- streamed: every client ---------------------------------------------------

/// Refusal text with nothing else is the first target's answer for every
/// client: shown once, recorded as a success, with no fallback and no breaker
/// failure. Empty refusal text is not an answer, so that stream falls back.
#[tokio::test]
async fn a_streamed_refusal_alone_is_the_answer_for_every_client() {
    for client in CLIENTS {
        for (row, text, answers) in [("refusal", REFUSAL, true), ("empty refusal", "", false)] {
            // Arrange
            let chunks = [
                vec![refusal(text)],
                Usage::AfterTheFinish.close(finish("stop")),
            ]
            .concat();

            // Act
            let got = exchange(client, chunks, false).await;

            // Assert
            let name = format!("{client:?}, {row}");
            let (expected, model, fallbacks, calls) = if answers {
                (REFUSAL, "m1", 0, (2, 0))
            } else {
                (FALLBACK_TEXT, "m2", 1, (1, 2))
            };
            assert_eq!(shown(client, &got.body), expected, "{name}");
            assert_eq!(
                got.recorded,
                vec![(model.to_owned(), "ok".to_owned(), fallbacks); 2],
                "{name}"
            );
            assert_eq!((got.primary_calls, got.fallback_calls), calls, "{name}");
        }
    }
}

// --- streamed: a Messages client ------------------------------------------------

/// Refusal text is a text block of its own, never joined to the text on
/// either side of it, and its fragments are one block. A reply without
/// refusal text is unchanged.
#[tokio::test]
async fn a_messages_stream_shows_refusal_text_in_its_own_block() {
    let thought = json!({"type": "thinking", "thinking": THOUGHT});
    let both = ChunkDelta {
        content: Some(TEXT.into()),
        ..refusal_delta(REFUSAL)
    };
    let (head, tail) = REFUSAL.split_at(8);
    // (row, chunks, blocks, stop reason)
    let rows = [
        (
            "no refusal (control)",
            vec![text(TEXT)],
            vec![text_block()],
            "end_turn",
        ),
        (
            "an empty refusal",
            vec![text(TEXT), refusal("")],
            vec![text_block()],
            "end_turn",
        ),
        (
            "in fragments",
            vec![refusal(head), refusal(tail)],
            vec![refusal_block()],
            "refusal",
        ),
        (
            "after thinking",
            vec![thinking(), refusal(REFUSAL)],
            vec![thought, refusal_block()],
            "refusal",
        ),
        (
            "after text",
            vec![text(TEXT), refusal(REFUSAL)],
            vec![text_block(), refusal_block()],
            "refusal",
        ),
        (
            "before text",
            vec![refusal(REFUSAL), text(TEXT)],
            vec![refusal_block(), text_block()],
            "refusal",
        ),
        (
            "in one delta with text",
            vec![on_choice(0, both)],
            vec![text_block(), refusal_block()],
            "refusal",
        ),
    ];
    for (row, head, blocks, stop_reason) in rows {
        // Arrange
        let chunks = [head, Usage::AfterTheFinish.close(finish("stop"))].concat();

        // Act
        let got = exchange(Ingress::Anthropic, chunks, false).await;

        // Assert
        let (content, stop, _) = messages_reply(&got.body, true);
        assert_eq!((content, stop), (blocks, json!(stop_reason)), "{row}");
    }
}

/// The blocks a Messages stream sent decide how it closes once it showed
/// refusal text, wherever its usage came: `tool_use` when a call is among
/// them, else `refusal`, with no stop sequence and whatever the finish was.
/// Only a length cut beside a call is read from the finish. With no finish
/// reason a call may be cut, so the client is not told to run it. The same
/// stream without refusal text keeps its own reason, or none.
#[tokio::test]
async fn a_messages_stream_with_refusal_text_closes_by_the_blocks_it_sent() {
    let [paris, _] = tool_use_blocks();
    let nothing = || (vec![], vec![]);
    let a_call = || (vec![call()], vec![paris.clone()]);
    let own_tool = (vec![server_tool()], vec![server_tool_block()]);
    let no_finish = || on_choice(0, ChunkDelta::default());
    // (row, (chunks, blocks) after the text, finish, closing without a
    // refusal, stop reason with one); null and `None` are no closing delta
    let rows = [
        (
            "stop",
            nothing(),
            finish("stop"),
            json!(["end_turn", null]),
            Some("refusal"),
        ),
        (
            "length",
            nothing(),
            finish("length"),
            json!(["max_tokens", null]),
            Some("refusal"),
        ),
        (
            "a matched stop sequence",
            nothing(),
            matched_stop(),
            json!(["stop_sequence", "END"]),
            Some("refusal"),
        ),
        (
            "a content filter",
            nothing(),
            finish("content_filter"),
            json!(["refusal", null]),
            Some("refusal"),
        ),
        (
            "tool_calls without a call",
            nothing(),
            finish("tool_calls"),
            json!(["tool_use", null]),
            Some("refusal"),
        ),
        (
            "a server tool",
            own_tool,
            finish("stop"),
            json!(["end_turn", null]),
            Some("refusal"),
        ),
        (
            "a call",
            a_call(),
            finish("tool_calls"),
            json!(["tool_use", null]),
            Some("tool_use"),
        ),
        (
            "a call, stop",
            a_call(),
            finish("stop"),
            json!(["end_turn", null]),
            Some("tool_use"),
        ),
        (
            "a call, a matched stop sequence",
            a_call(),
            matched_stop(),
            json!(["stop_sequence", "END"]),
            Some("tool_use"),
        ),
        (
            "a call, a content filter",
            a_call(),
            finish("content_filter"),
            json!(["refusal", null]),
            Some("tool_use"),
        ),
        (
            "a call, length",
            a_call(),
            finish("length"),
            json!(["max_tokens", null]),
            Some("max_tokens"),
        ),
        (
            "no finish reason",
            nothing(),
            no_finish(),
            Value::Null,
            Some("refusal"),
        ),
        (
            "a call, no finish reason",
            a_call(),
            no_finish(),
            Value::Null,
            None,
        ),
    ];
    for (row, (after, after_blocks), finish, plain, with_refusal) in rows {
        for usage in Usage::ALL {
            for refused in [false, true] {
                // Arrange
                let (said, block, closing) = if refused {
                    (
                        refusal(REFUSAL),
                        refusal_block(),
                        with_refusal.map_or(Value::Null, |stop| json!([stop, null])),
                    )
                } else {
                    (text(TEXT), text_block(), plain.clone())
                };
                let has_usage_alone = matches!(usage, Usage::AfterTheFinish);
                let deltas: Vec<Value> = (has_usage_alone || !closing.is_null())
                    .then(|| json!({"stop_reason": closing[0], "stop_sequence": closing[1]}))
                    .into_iter()
                    .collect();
                let chunks = [vec![said], after.clone(), usage.close(finish.clone())].concat();

                // Act
                let got = exchange(Ingress::Anthropic, chunks, false).await;

                // Assert
                let name = format!("{row}, usage {usage:?}, refused {refused}");
                assert_eq!(message_deltas(&got.body), deltas, "{name}");
                let blocks = [vec![block], after_blocks.clone()].concat();
                assert_eq!(messages_reply(&got.body, true).0, blocks, "{name}");
            }
        }
    }
}

/// Usage reported while the reply is still going closes nothing: the one
/// `message_delta` after refusal text names the refusal.
#[tokio::test]
async fn usage_reported_mid_stream_after_a_refusal_waits_for_the_stop_reason() {
    // Arrange
    let head = vec![refusal(REFUSAL), usage_chunk()];
    let chunks = [head, Usage::AfterTheFinish.close(finish("stop"))].concat();

    // Act
    let got = exchange(Ingress::Anthropic, chunks, false).await;

    // Assert
    let reasons: Vec<Value> = message_deltas(&got.body)
        .iter()
        .map(|delta| delta["stop_reason"].clone())
        .collect();
    assert_eq!(reasons, [json!("refusal")]);
}

/// Usage reported before the finish reason reaches a Messages client on one
/// `message_delta`, whatever ends the reply, and the usage row records it.
#[tokio::test]
async fn usage_before_the_ending_reaches_a_messages_client_and_the_row() {
    let head = vec![text(TEXT), usage_chunk()];
    let finished = [head.clone(), vec![finish("stop")]].concat();
    // (row, chunks, upstream fails, stop reason, last event, finish recorded)
    let rows = [
        (
            "a finish",
            finished,
            false,
            json!("end_turn"),
            "message_stop",
            Some("stop"),
        ),
        (
            "no finish",
            head.clone(),
            false,
            Value::Null,
            "message_stop",
            None,
        ),
        ("an error", head, true, Value::Null, "error", None),
    ];
    for (row, chunks, fails, stop, last, recorded) in rows {
        // Act
        let got = exchange(Ingress::Anthropic, chunks, fails).await;

        // Assert
        let events = event_payloads(&got.body);
        let deltas: Vec<&Value> = events
            .iter()
            .filter(|event| event["type"] == "message_delta")
            .collect();
        assert_eq!(
            deltas,
            [&json!({"type": "message_delta",
                     "delta": {"stop_reason": stop, "stop_sequence": null},
                     "usage": {"input_tokens": 3, "output_tokens": 1}})],
            "{row}"
        );
        assert_eq!(events.last().expect("events")["type"], last, "{row}");
        let figures = (recorded.map(str::to_owned), Some(3), Some(1));
        assert_eq!(got.figures, figures, "{row}");
    }
}

/// An upstream error after refusal text ends a Messages stream with the
/// error event and no stop reason.
#[tokio::test]
async fn an_upstream_error_after_refusal_text_keeps_the_error_ending() {
    // Act
    let got = exchange(Ingress::Anthropic, vec![refusal(REFUSAL)], true).await;

    // Assert
    assert_eq!(shown(Ingress::Anthropic, &got.body), REFUSAL);
    let events = event_payloads(&got.body);
    assert_eq!(events.last().expect("events")["type"], "error");
    assert!(message_deltas(&got.body).is_empty(), "{events:?}");
    assert_ne!(got.recorded[0].1, "ok");
}

// --- streamed: choices ----------------------------------------------------------

/// A Chat client gets refusal text as `delta.refusal` on the choice that
/// refused, with every finish reason as the upstream sent it, and no
/// `refusal` member on any other delta. The clients whose format has one
/// reply are shown choice 0.
#[tokio::test]
async fn refusal_text_stays_on_the_choice_that_refused() {
    // Arrange
    let mut said = text(TEXT);
    said.choices
        .extend(on_choice(1, refusal_delta(REFUSAL)).choices);
    let mut stop = finish("stop");
    stop.choices.extend(finish("stop").choices);
    stop.choices[1].index = 1;
    let chunks = vec![said, stop, usage_chunk()];

    // Act
    let to_chat = exchange(Ingress::Chat, chunks.clone(), false).await;
    let to_messages = exchange(Ingress::Anthropic, chunks.clone(), false).await;
    let to_responses = exchange(Ingress::Responses, chunks, false).await;

    // Assert
    let events = event_payloads(&to_chat.body);
    let choices: Vec<Value> = events
        .iter()
        .flat_map(|event| event["choices"].as_array().cloned().unwrap_or_default())
        .collect();
    assert_eq!(
        choices,
        [
            json!({"index": 0, "delta": {"content": TEXT}}),
            json!({"index": 1, "delta": {"refusal": REFUSAL}}),
            json!({"index": 0, "delta": {}, "finish_reason": "stop"}),
            json!({"index": 1, "delta": {}, "finish_reason": "stop"}),
        ]
    );
    let (blocks, stop, _) = messages_reply(&to_messages.body, true);
    assert_eq!((blocks, stop), (vec![text_block()], json!("end_turn")));
    assert_eq!(shown(Ingress::Responses, &to_responses.body), TEXT);
}

// --- whole: a Messages client -----------------------------------------------------

/// A whole reply from a Chat upstream that holds refusal text shows it to a
/// Messages client as a text block after the text and before the calls, with
/// no stop sequence. It stops with `tool_use` when it holds a call, with
/// `max_tokens` when a length cut may have cut that call, else with
/// `refusal`. The same reply without refusal text, or with an empty one,
/// keeps its own stop reason.
#[tokio::test]
async fn a_whole_refusal_from_a_chat_upstream_reaches_a_messages_client() {
    let [paris, _] = tool_use_blocks();
    let thought = json!({"type": "thinking", "thinking": THOUGHT});
    let call = json!({"id": "call_a", "type": "function",
                      "function": {"name": "weather", "arguments": PARIS}});
    let with_call = json!({"content": TEXT, "tool_calls": [call]});
    // (row, message, finish, blocks before the refusal, blocks after it,
    // closing without a refusal, stop reason with one)
    let rows = [
        (
            "alone",
            json!({"content": null}),
            "stop",
            vec![],
            vec![],
            json!(["end_turn", null]),
            "refusal",
        ),
        (
            "after thinking",
            json!({"content": null, "reasoning_content": THOUGHT}),
            "stop",
            vec![thought],
            vec![],
            json!(["end_turn", null]),
            "refusal",
        ),
        (
            "after text",
            json!({"content": TEXT}),
            "length",
            vec![text_block()],
            vec![],
            json!(["max_tokens", null]),
            "refusal",
        ),
        (
            "text ended by a stop sequence",
            json!({"content": TEXT}),
            "stop",
            vec![text_block()],
            vec![],
            json!(["stop_sequence", "END"]),
            "refusal",
        ),
        (
            "text and a call",
            with_call.clone(),
            "tool_calls",
            vec![text_block()],
            vec![paris.clone()],
            json!(["tool_use", null]),
            "tool_use",
        ),
        (
            "a call, stop",
            with_call.clone(),
            "stop",
            vec![text_block()],
            vec![paris.clone()],
            json!(["end_turn", null]),
            "tool_use",
        ),
        (
            "a call, length",
            with_call,
            "length",
            vec![text_block()],
            vec![paris],
            json!(["max_tokens", null]),
            "max_tokens",
        ),
        (
            "tool_calls without a call",
            json!({"content": TEXT}),
            "tool_calls",
            vec![text_block()],
            vec![],
            json!(["tool_use", null]),
            "refusal",
        ),
    ];
    for (row, message, finish, before, after, plain, with_refusal) in rows {
        for refusal in [Value::Null, json!(""), json!(REFUSAL)] {
            // Arrange
            let refused = refusal == REFUSAL;
            let name = format!("{row}, refusal {refusal}");
            let mut message = message.clone();
            message["role"] = json!("assistant");
            message["refusal"] = refusal;
            let mut body = request(Ingress::Anthropic, false);
            if plain[1].is_string() {
                body["stop_sequences"] = json!([plain[1]]);
            }
            let upstream = chat_whole(message, finish);
            let mut probe = case(row, Ingress::Anthropic, body, upstream, chat_provider);
            probe.model = deepseek_model;

            // Act
            let client = received(&probe).await;

            // Assert
            let reply: Value = serde_json::from_slice(&client).expect("message");
            let shown = refused.then(refusal_block);
            let blocks: Vec<Value> = before
                .iter()
                .cloned()
                .chain(shown)
                .chain(after.clone())
                .collect();
            let expected = if refused {
                json!([with_refusal, null])
            } else {
                plain.clone()
            };
            assert_eq!(reply["content"], json!(blocks), "{name}");
            assert_eq!(
                json!([reply["stop_reason"], reply["stop_sequence"]]),
                expected,
                "{name}"
            );
        }
    }
}

/// A Chat client keeps a whole refusal in `message.refusal` with the
/// upstream's own finish reason.
#[tokio::test]
async fn a_whole_refusal_reaches_a_chat_client_as_the_upstream_sent_it() {
    // Arrange
    let message = json!({"role": "assistant", "content": null, "refusal": REFUSAL});
    let probe = case(
        "whole refusal",
        Ingress::Chat,
        request(Ingress::Chat, false),
        chat_whole(message, "stop"),
        chat_provider,
    );

    // Act
    let client = received(&probe).await;

    // Assert
    let reply: Value = serde_json::from_slice(&client).expect("completion");
    assert_eq!(reply["choices"][0]["message"]["refusal"], REFUSAL);
    assert_eq!(chat_reply(&client, false).finish, "stop");
}
