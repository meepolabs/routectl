//! A streamed reply that ends with nothing in it, from every provider format,
//! for every client, alone and with a second target. Every request runs
//! through the real `ingress_handle` and a real egress. Upstreams are loopback
//! servers; no test leaves the host.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Bytes, to_bytes};
use axum::http::header;
use axum::response::Response;
use routectl_router::runtime_state::CircuitPhase;
use routectl_router::{CURRENT_CONFIG_VERSION, ResolvedModel, Router, parse_config};
use routectl_testkit::{CapturedEvent, ClosingServer, with_capture};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, UsageHandle, UsageWriter, open};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::ingress_handle::ingress_handle;
use super::past_freeform_call_e2e_tests::Target;
use super::paused_reply_e2e_tests::ending;
use super::reply_content_e2e_tests::{
    THOUGHT, chat_body, chat_chunk, chat_reply, messages_body, messages_frames, messages_reply,
    request,
};
use super::response_wire::trace_tests::invoke_chunk;
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::{ALIAS, Ingress, UPSTREAM, event_payloads, json_headers, sse};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];
const RESPONSES: Target = Target::Responses(routectl_providers::openai_responses::AuthKind::ApiKey);
const FALLBACK_TEXT: &str = "fallback answer";
/// Far longer than the handler waits before it opens the client's stream.
const OPENED_BY: Duration = Duration::from_secs(20);
const DELIVERED: &str = "stream ended without content; delivering its finish reason";

/// How an upstream ends a reply that has no content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// With this reason, in the upstream's own words.
    Reason(&'static str),
    /// Gemini alone: the prompt was blocked, so there is no candidate.
    BlockedPrompt,
    /// Properly, naming no reason.
    NoReason,
    /// The connection closes with bytes outstanding.
    Cut,
}

/// What an upstream sends: its content type, its bytes, and whether they stop
/// short of what was announced.
struct Wire {
    content_type: &'static str,
    body: Vec<u8>,
    is_cut: bool,
}

const EVENT_STREAM: &str = "application/vnd.amazon.eventstream";

impl Wire {
    fn json(body: &Value) -> Self {
        Self {
            content_type: "application/json",
            body: body.to_string().into_bytes(),
            is_cut: false,
        }
    }

    fn events(frames: &[Value], done: bool) -> Self {
        let named: Vec<(Option<&str>, Value)> = frames
            .iter()
            .map(|frame| (frame["type"].as_str(), frame.clone()))
            .collect();
        Self {
            content_type: "text/event-stream",
            body: sse(&named, done).into_bytes(),
            is_cut: false,
        }
    }

    fn binary(body: Vec<u8>) -> Self {
        Self {
            content_type: EVENT_STREAM,
            body,
            is_cut: false,
        }
    }

    fn http(&self) -> Vec<u8> {
        let announced = self.body.len() + if self.is_cut { 64 } else { 0 };
        let mut http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {}\r\ncontent-length: {announced}\r\n\
             connection: close\r\n\r\n",
            self.content_type
        )
        .into_bytes();
        http.extend(&self.body);
        http
    }
}

/// The reply of `target` that holds `thought`, if any, and ends in `end`.
fn reply(target: Target, streamed: bool, thought: Option<&str>, end: End) -> Wire {
    let mut wire = match target {
        Target::Compat => chat_wire(streamed, thought, end),
        Target::Anthropic | Target::Invoke => messages_wire(target, streamed, thought, end),
        Target::Converse => converse_wire(streamed, thought, end),
        Target::Gemini => gemini_wire(streamed, thought, end),
        Target::Responses(_) => responses_wire(thought, end),
    };
    wire.is_cut = end == End::Cut;
    wire
}

/// The first `kept` frames for a cut reply, else all of them.
fn until_cut(mut frames: Vec<Value>, kept: usize, end: End) -> Vec<Value> {
    if end == End::Cut {
        frames.truncate(kept);
    }
    frames
}

const fn reason(end: End) -> Option<&'static str> {
    match end {
        End::Reason(reason) => Some(reason),
        _ => None,
    }
}

fn chat_wire(streamed: bool, thought: Option<&str>, end: End) -> Wire {
    if !streamed {
        let mut message = json!({"role": "assistant", "content": null});
        if let Some(thought) = thought {
            message["reasoning_content"] = json!(thought);
        }
        let mut body = chat_body(message, "");
        body["choices"][0]["finish_reason"] = json!(reason(end));
        return Wire::json(&body);
    }
    let mut frames = vec![chat_chunk(json!({"role": "assistant"}), None).1];
    if let Some(thought) = thought {
        frames.push(chat_chunk(json!({"reasoning_content": thought}), None).1);
    }
    let kept = frames.len();
    if let Some(reason) = reason(end) {
        frames.push(chat_chunk(json!({}), Some(reason)).1);
    }
    let mut usage = chat_chunk(json!({}), None).1;
    usage["choices"] = json!([]);
    usage["usage"] = json!({"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4});
    frames.push(usage);
    Wire::events(&until_cut(frames, kept, end), end != End::Cut)
}

fn messages_wire(target: Target, streamed: bool, thought: Option<&str>, end: End) -> Wire {
    let blocks: Vec<Value> = thought
        .map(|text| json!({"type": "thinking", "thinking": text, "signature": "sig"}))
        .into_iter()
        .collect();
    let stop = (reason(end).unwrap_or_default(), Value::Null);
    if !streamed {
        let mut body = messages_body(&blocks, stop);
        body["stop_reason"] = json!(reason(end));
        return Wire::json(&body);
    }
    let mut frames = messages_frames(&blocks, stop);
    let kept = frames.len() - 2;
    frames[kept]["delta"]["stop_reason"] = json!(reason(end));
    let frames = until_cut(frames, kept, end);
    if target == Target::Invoke {
        return Wire::binary(frames.iter().flat_map(invoke_chunk).collect());
    }
    Wire::events(&frames, false)
}

fn converse_wire(streamed: bool, thought: Option<&str>, end: End) -> Wire {
    let usage = json!({"inputTokens": 3, "outputTokens": 9, "totalTokens": 12});
    if !streamed {
        let content: Vec<Value> = thought
            .map(|text| {
                json!({"reasoningContent": {"reasoningText": {"text": text, "signature": "sig"}}})
            })
            .into_iter()
            .collect();
        return Wire::json(&json!({
            "output": {"message": {"role": "assistant", "content": content}},
            "stopReason": reason(end), "usage": usage}));
    }
    let mut wire = converse_frame("messageStart", &json!({"role": "assistant"}));
    if let Some(text) = thought {
        let delta = json!({"contentBlockIndex": 0, "delta": {"reasoningContent": {"text": text}}});
        wire.extend(converse_frame("contentBlockDelta", &delta));
        wire.extend(converse_frame(
            "contentBlockStop",
            &json!({"contentBlockIndex": 0}),
        ));
    }
    if end != End::Cut {
        let stop = reason(end).map_or_else(|| json!({}), |reason| json!({"stopReason": reason}));
        wire.extend(converse_frame("messageStop", &stop));
        let metadata = json!({"usage": usage, "metrics": {"latencyMs": 1}});
        wire.extend(converse_frame("metadata", &metadata));
    }
    Wire::binary(wire)
}

fn gemini_wire(streamed: bool, thought: Option<&str>, end: End) -> Wire {
    let stamped = |mut event: Value| {
        event["responseId"] = json!("g1");
        event["modelVersion"] = json!(UPSTREAM);
        event
    };
    let parts: Vec<Value> = thought
        .map(|text| json!({"text": text, "thought": true}))
        .into_iter()
        .collect();
    let mut last = if end == End::BlockedPrompt {
        json!({"promptFeedback": {"blockReason": "SAFETY"}})
    } else {
        let mut candidate = json!({"index": 0, "content": {"role": "model", "parts": parts}});
        if let Some(reason) = reason(end) {
            candidate["finishReason"] = json!(reason);
        }
        json!({"candidates": [candidate]})
    };
    if end != End::Cut {
        last["usageMetadata"] =
            json!({"promptTokenCount": 3, "candidatesTokenCount": 1, "totalTokenCount": 4});
    }
    let last = stamped(last);
    if streamed {
        Wire::events(&[last], false)
    } else {
        Wire::json(&last)
    }
}

/// A Responses upstream answers whole and streamed requests alike: a stream.
fn responses_wire(thought: Option<&str>, end: End) -> Wire {
    let response = |status: &str, output: &[Value]| {
        json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
               "model": UPSTREAM, "status": status, "output": output,
               "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}})
    };
    let mut frames =
        vec![json!({"type": "response.created", "response": response("in_progress", &[])})];
    let mut output = Vec::new();
    if let Some(text) = thought {
        let item = json!({"type": "reasoning", "id": "rs_1",
                          "summary": [{"type": "summary_text", "text": text}]});
        frames.extend([
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
            json!({"type": "response.reasoning_summary_text.delta", "output_index": 0,
                   "item_id": "rs_1", "summary_index": 0, "delta": text}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        ]);
        output.push(item);
    }
    let kept = frames.len();
    let status = if end == End::Reason("completed") {
        "completed"
    } else {
        "incomplete"
    };
    let mut last = response(status, &output);
    if let (Some(reason), "incomplete") = (reason(end), status) {
        last["incomplete_details"] = json!({"reason": reason});
    }
    frames.push(json!({"type": format!("response.{status}"), "response": last}));
    Wire::events(&until_cut(frames, kept, end), false)
}

// ---------------------------------------------------------------------------
// One exchange
// ---------------------------------------------------------------------------

/// The ledger row of one request.
#[derive(Clone, Debug, Default, PartialEq)]
struct Row {
    model: Option<String>,
    outcome: String,
    http_status: Option<i64>,
    error_class: Option<String>,
    resolved_class: Option<String>,
    finish_reason: Option<String>,
    /// Input and output tokens.
    tokens: [Option<i64>; 2],
    attempts: i64,
    fallbacks: i64,
    ttfb_ms: Option<i64>,
    latency_ms: i64,
}

/// What one request left behind.
#[derive(Debug)]
struct Exchange {
    status: u16,
    body: Vec<u8>,
    /// Requests each target received, in chain order.
    calls: Vec<usize>,
    /// Whether the first target's breaker, which opens on one failure, opened.
    breaker_opened: bool,
    row: Row,
    /// Problems listed for the request, known limits of a format left out.
    listed_problems: usize,
    log: Vec<CapturedEvent>,
}

impl Exchange {
    /// The logged WARNs and the line of a delivered empty ending, with the
    /// text a reader would search for the reason.
    fn told(&self) -> Vec<String> {
        self.log
            .iter()
            .filter(|event| event.level == tracing::Level::WARN || event.message == DELIVERED)
            .map(|event| {
                let detail = event
                    .field("error")
                    .or_else(|| event.field("finish_reason"));
                let class = event.field("returned_class").unwrap_or("-");
                format!("{} [{}] {}", event.message, class, detail.unwrap_or("-"))
            })
            .collect()
    }
}

/// The request of `client`, asking for a Chat stream's usage. A Responses
/// one lists its input, since routectl rewrites a plain string.
fn asked(client: Ingress, streamed: bool) -> Value {
    let mut body = request(client, streamed);
    if client == Ingress::Responses {
        body["input"] = json!([{"type": "message", "role": "user", "content": "hi"}]);
    }
    if client == Ingress::Chat && streamed {
        body["stream_options"] = json!({"include_usage": true});
    }
    body
}

/// The one ledger the exchanges of a test write to, each under its place in
/// the order sent.
struct Ledger {
    tmp: tempfile::TempDir,
    handle: UsageHandle,
    writer: UsageWriter,
}

impl Ledger {
    fn start() -> Self {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let (handle, writer) = start_writer(tmp.path().join("usage.db"), CHANNEL_CAPACITY, 0);
        Self {
            tmp,
            handle,
            writer,
        }
    }

    /// Waits for every row, and gives each of `sent` its own.
    async fn fill(self, sent: &mut [Exchange]) {
        drop(self.handle);
        drain_usage_writer_strict(self.writer).await;
        let ledger = open(self.tmp.path().join("usage.db")).expect("open ledger");
        for (at, exchange) in sent.iter_mut().enumerate() {
            exchange.row = row_of(ledger.conn(), &format!("r{at}"));
        }
    }
}

/// A router whose alias walks one target per `(target, base URL)`, each asked
/// once and its breaker opening on one failure.
async fn router_over(chain: &[(Target, String)]) -> Router {
    let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n\n");
    let mut models = BTreeMap::new();
    for (at, (target, base)) in chain.iter().enumerate() {
        let (model, name) = (format!("m{at}"), format!("p{at}"));
        text.push_str(&format!(
            "[providers.{name}]\n{}\n[models.{model}]\nprovider = \"{name}\"\n\
             upstream = \"{}\"\n\n",
            target.provider_toml(base),
            target.upstream(),
        ));
        let provider = target.provider(&name, base).await;
        let resolved = ResolvedModel::new(model.clone(), name, provider, target.upstream());
        models.insert(model, Arc::new(resolved));
    }
    let names: Vec<&String> = models.keys().collect();
    text.push_str(&format!(
        "[aliases]\n{ALIAS} = {names:?}\n\n[retry]\nmax_attempts = 1\n"
    ));
    let mut router = Router::new(Arc::new(parse_config(&text).expect("valid test config")));
    router.install_resolved_models(models);
    router
}

/// What the handler returns for the request of `client`, its body unread.
async fn respond(state: Arc<AppState>, client: Ingress, streamed: bool, id: &str) -> Response {
    let id = Some(RequestId(id.into()));
    let body = Ok(Bytes::from(asked(client, streamed).to_string()));
    let headers = json_headers();
    match client {
        Ingress::Anthropic => ingress_handle(state, headers, id, body, AnthropicIngress).await,
        Ingress::Chat => ingress_handle(state, headers, id, body, OpenAiIngress).await,
        Ingress::Responses => ingress_handle(state, headers, id, body, ResponsesIngress).await,
    }
}

async fn body_of(resp: Response) -> Vec<u8> {
    let body = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    body.to_vec()
}

/// Sends one request of `client`, the `at`th of its test, through a chain
/// whose targets answer `chain`. Its row is read by [`Ledger::fill`].
async fn exchange(
    usage: &UsageHandle,
    at: usize,
    client: Ingress,
    streamed: bool,
    chain: &[(Target, Wire)],
) -> Exchange {
    let (mut servers, mut targets) = (Vec::new(), Vec::new());
    for (target, wire) in chain {
        let http = wire.http();
        let server = ClosingServer::start(move |_| http.clone()).await;
        targets.push((*target, server.uri()));
        servers.push(server);
    }
    let router = router_over(&targets).await;
    let router = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let state = AppState::for_test_with_usage(Arc::clone(&router), usage.clone());
    let problems = Arc::clone(&state.problems);

    let served = async {
        let resp = respond(state, client, streamed, &format!("r{at}")).await;
        (resp.status().as_u16(), body_of(resp).await)
    };
    let ((status, body), log) = with_capture(Box::pin(served)).await;

    let breaker_opened = router
        .load()
        .status_targets(Instant::now())
        .iter()
        .find(|target| target.nickname == "m0")
        .is_some_and(|target| target.gate.circuit != CircuitPhase::Closed);
    Exchange {
        status,
        body,
        calls: servers.iter().map(|server| server.heads().len()).collect(),
        breaker_opened,
        row: Row::default(),
        listed_problems: problems
            .snapshot()
            .rows
            .iter()
            .filter(|row| !row.key.kind.is_known_limit())
            .count(),
        log,
    }
}

fn row_of(ledger: &rusqlite::Connection, request_id: &str) -> Row {
    ledger
        .query_row(
            "SELECT model, outcome, http_status, error_class, resolved_class, finish_reason, \
             input_tokens, output_tokens, attempt_count, fallback_count, ttfb_ms, latency_ms \
             FROM requests WHERE request_id = ?1",
            [request_id],
            |row| {
                Ok(Row {
                    model: row.get(0)?,
                    outcome: row.get(1)?,
                    http_status: row.get(2)?,
                    error_class: row.get(3)?,
                    resolved_class: row.get(4)?,
                    finish_reason: row.get(5)?,
                    tokens: [row.get(6)?, row.get(7)?],
                    attempts: row.get(8)?,
                    fallbacks: row.get(9)?,
                    ttfb_ms: row.get(10)?,
                    latency_ms: row.get(11)?,
                })
            },
        )
        .expect("one row")
}

/// The second target: a Chat upstream that answers in words.
fn fallback(streamed: bool) -> (Target, Wire) {
    let message = json!({"role": "assistant", "content": FALLBACK_TEXT});
    let wire = if streamed {
        let frames = [
            chat_chunk(message, None).1,
            chat_chunk(json!({}), Some("stop")).1,
        ];
        Wire::events(&frames, true)
    } else {
        Wire::json(&chat_body(message, "stop"))
    };
    (Target::Compat, wire)
}

/// What `client` reads of a served reply: how it ended, what it holds, and
/// its usage.
fn read(client: Ingress, streamed: bool, body: &[u8]) -> Value {
    match client {
        Ingress::Anthropic => {
            let (blocks, stop, usage) = messages_reply(body, streamed);
            json!([stop, blocks, usage])
        }
        Ingress::Chat => {
            let reply = chat_reply(body, streamed);
            json!([reply.finish, reply.content, reply.usage])
        }
        Ingress::Responses => {
            let (_, response) = ending(body, streamed);
            let how = json!([response["status"], response["incomplete_details"]]);
            json!([how, response["output"], response["usage"]])
        }
    }
}

// ---------------------------------------------------------------------------
// What each ending does
// ---------------------------------------------------------------------------

/// What an empty reply of this ending is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Is {
    /// The answer. The log names its reason in this word.
    TheAnswer(&'static str),
    /// No answer: the next target is asked. The log names its reason in this
    /// word, if it had one.
    NoAnswer(Option<&'static str>),
}

const FILTERED: Is = Is::TheAnswer("content_filter");
const CUT_AT_LIMIT: Is = Is::TheAnswer("length");
const ORDINARY: Is = Is::NoAnswer(Some("stop"));
const UNKNOWN: Is = Is::NoAnswer(Some("other"));
const WINDOW_FULL: Is = Is::NoAnswer(Some("context_window"));
const NOTHING: Is = Is::NoAnswer(None);

fn endings(target: Target) -> Vec<(End, Is)> {
    use End::{BlockedPrompt, Cut, NoReason, Reason};
    let claude = || {
        vec![
            (Reason("refusal"), FILTERED),
            (Reason("max_tokens"), CUT_AT_LIMIT),
            (Reason("model_context_window_exceeded"), WINDOW_FULL),
            (Reason("end_turn"), ORDINARY),
            (Reason("pause_turn"), UNKNOWN),
            (Reason("zq-new-reason"), UNKNOWN),
        ]
    };
    let mut rows = match target {
        Target::Compat => vec![
            (Reason("content_filter"), FILTERED),
            (Reason("length"), CUT_AT_LIMIT),
            (Reason("stop"), ORDINARY),
            (Reason("zq-new-reason"), UNKNOWN),
        ],
        Target::Anthropic | Target::Invoke => claude(),
        Target::Converse => [
            claude(),
            vec![
                (Reason("guardrail_intervened"), FILTERED),
                (Reason("content_filtered"), FILTERED),
            ],
        ]
        .concat(),
        Target::Responses(_) => vec![
            (Reason("content_filter"), FILTERED),
            (Reason("max_output_tokens"), CUT_AT_LIMIT),
            (Reason("completed"), ORDINARY),
            (Reason("zq-new-reason"), UNKNOWN),
        ],
        Target::Gemini => vec![
            (BlockedPrompt, FILTERED),
            (Reason("SAFETY"), FILTERED),
            (Reason("MAX_TOKENS"), CUT_AT_LIMIT),
            (Reason("STOP"), ORDINARY),
        ],
    };
    rows.extend([(NoReason, NOTHING), (Cut, NOTHING)]);
    rows
}

/// Whether an answered stream without content has every event its format
/// opens and closes a reply with, and no other.
fn is_whole_stream(client: Ingress, body: &[u8]) -> bool {
    if client == Ingress::Chat {
        let text = String::from_utf8_lossy(body);
        return text.trim_end().ends_with("data: [DONE]") && text.matches("[DONE]").count() == 1;
    }
    let events = event_payloads(body);
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .filter(|kind| *kind != "ping")
        .collect();
    if client == Ingress::Anthropic {
        return kinds == ["message_start", "message_delta", "message_stop"];
    }
    kinds
        == [
            "response.created",
            "response.in_progress",
            "response.incomplete",
        ]
}

/// Every way `got` differs from what `is` says of a streamed reply. `whole` is
/// the same reply sent whole.
fn differences(
    client: Ingress,
    is: Is,
    has_fallback: bool,
    got: &Exchange,
    whole: Option<&Exchange>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut check = |what: &str, holds: bool| {
        if !holds {
            wrong.push(what.to_owned());
        }
    };
    let told = got.told().join("\n");
    check("no provider text in the log", !told.contains("zq-"));
    check(
        "no provider text in an error",
        got.status == 200 || !String::from_utf8_lossy(&got.body).contains("zq-"),
    );
    match is {
        Is::TheAnswer(word) => {
            let whole = whole.expect("a reply with a reason can be sent whole");
            check("status", got.status == 200);
            let calls: &[usize] = if has_fallback { &[1, 0] } else { &[1] };
            check("only the first target is asked", got.calls == calls);
            check("the breaker stays closed", !got.breaker_opened);
            check("the row is ok", got.row.outcome == "ok");
            check("no error class", got.row.error_class.is_none());
            check(
                "the row's reason",
                got.row.finish_reason.is_some() && got.row.finish_reason == whole.row.finish_reason,
            );
            check(
                "the row's tokens",
                got.row.tokens[0].is_some() && got.row.tokens == whole.row.tokens,
            );
            let ttfb = got.row.ttfb_ms.unwrap_or(-1);
            check("first byte", (0..=got.row.latency_ms).contains(&ttfb));
            check("no problem is listed", got.listed_problems == 0);
            check(
                "the client reads what a whole reply says",
                got.status == 200
                    && read(client, true, &got.body) == read(client, false, &whole.body),
            );
            check("the stream is whole", is_whole_stream(client, &got.body));
            check(
                "one line names the reason",
                got.told() == [format!("{DELIVERED} [-] {word}")],
            );
        }
        Is::NoAnswer(word) => {
            check("the breaker opens", got.breaker_opened);
            check("one line per attempt", !got.told().is_empty());
            if let Some(word) = word {
                check(
                    "the log names the reason",
                    told.contains(&format!("finish reason: {word} (buffered")),
                );
            }
            if has_fallback {
                check("status", got.status == 200);
                check("the second target is asked", got.calls == [1, 1]);
                check(
                    "the second target answers",
                    String::from_utf8_lossy(&got.body).contains(FALLBACK_TEXT),
                );
            } else {
                check("status", got.status == 502);
                check("the row is an error", got.row.outcome == "upstream_error");
            }
        }
    }
    wrong
}

async fn walk(target: Target) {
    // Act
    let ledger = Ledger::start();
    let mut sent = Vec::new();
    // (row, client, what the ending is, whether a second target is there, the
    // place of the same reply sent whole); no row for a whole one
    let mut streams = Vec::new();
    for (end, is) in endings(target) {
        for client in CLIENTS {
            let name = format!("{target:?}, {end:?}, {client:?}");
            let whole = (end != End::Cut).then_some(sent.len());
            if whole.is_some() {
                let chain = [(target, reply(target, false, None, end))];
                sent.push(exchange(&ledger.handle, sent.len(), client, false, &chain).await);
            }
            for has_fallback in [false, true] {
                let mut chain = vec![(target, reply(target, true, None, end))];
                chain.extend(has_fallback.then(|| fallback(true)));
                let row = format!("{name}, fallback={has_fallback}");
                streams.push((row, client, is, has_fallback, sent.len(), whole));
                sent.push(exchange(&ledger.handle, sent.len(), client, true, &chain).await);
            }
        }
    }
    ledger.fill(&mut sent).await;

    // Assert
    let mut failures = Vec::new();
    for (row, client, is, has_fallback, at, whole) in streams {
        let whole = whole.map(|at| &sent[at]);
        let wrong = differences(client, is, has_fallback, &sent[at], whole);
        if !wrong.is_empty() {
            failures.push(format!("{row}: {wrong:?}, got {:?}", sent[at]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn an_empty_chat_stream_is_answered_by_its_reason() {
    Box::pin(walk(Target::Compat)).await;
}

#[tokio::test]
async fn an_empty_messages_stream_is_answered_by_its_reason() {
    Box::pin(walk(Target::Anthropic)).await;
}

#[tokio::test]
async fn an_empty_invoke_stream_is_answered_by_its_reason() {
    Box::pin(walk(Target::Invoke)).await;
}

#[tokio::test]
async fn an_empty_converse_stream_is_answered_by_its_reason() {
    Box::pin(walk(Target::Converse)).await;
}

#[tokio::test]
async fn an_empty_responses_stream_is_answered_by_its_reason() {
    Box::pin(walk(RESPONSES)).await;
}

#[tokio::test]
async fn an_empty_gemini_stream_is_answered_by_its_reason() {
    Box::pin(walk(Target::Gemini)).await;
}

/// The base URL of an upstream that keeps `wire` back until it is released.
async fn holding(wire: Wire, released: Arc<Notify>) -> String {
    let answer = move || {
        let (released, body) = (Arc::clone(&released), wire.body.clone());
        let head = [(header::CONTENT_TYPE, wire.content_type)];
        async move {
            released.notified().await;
            (head, body)
        }
    };
    let app = axum::Router::new().fallback(answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    base
}

/// A refusal that comes once the client's stream is open still ends that
/// stream once, with the refusal, and the second target is not asked. The
/// provider sends nothing until the handler has returned the response.
#[tokio::test]
async fn a_refusal_after_the_stream_was_opened_ends_it_once() {
    for client in CLIENTS {
        // Arrange
        let released = Arc::new(Notify::new());
        let refusal = reply(Target::Anthropic, true, None, End::Reason("refusal"));
        let first = holding(refusal, Arc::clone(&released)).await;
        let http = fallback(true).1.http();
        let second = ClosingServer::start(move |_| http.clone()).await;
        let chain = [(Target::Anthropic, first), (Target::Compat, second.uri())];
        let router = arc_swap::ArcSwap::from_pointee(router_over(&chain).await);
        let state = AppState::for_test(Arc::new(router));

        // Act
        let opening = Box::pin(respond(state, client, true, "r0"));
        let opened = tokio::time::timeout(OPENED_BY, opening).await;
        released.notify_one();

        // Assert
        let resp = opened.unwrap_or_else(|_| {
            panic!("{client:?}: the stream opens while the refusal is held back")
        });
        let status = resp.status().as_u16();
        let got = body_of(resp).await;
        let told = &read(client, true, &got)[0];
        let expected = match client {
            Ingress::Anthropic => json!("refusal"),
            Ingress::Chat => json!("content_filter"),
            Ingress::Responses => json!(["incomplete", {"reason": "refusal"}]),
        };
        assert_eq!((status, told), (200, &expected), "{client:?}");
        assert!(is_whole_stream(client, &got), "{client:?}");
        assert!(second.heads().is_empty(), "{client:?}");
    }
}

/// Reasoning is content: a stream that holds it is the answer whatever its
/// ending. The client reads the reasoning too, except a Responses client that
/// of Converse or Gemini, which its format has no item for.
#[tokio::test]
async fn reasoning_alone_is_the_answer_whatever_its_ending() {
    // (target, a refusal or block, the length limit, an ordinary end)
    let rows = [
        (Target::Compat, ["content_filter", "length", "stop"]),
        (Target::Anthropic, ["refusal", "max_tokens", "end_turn"]),
        (Target::Invoke, ["refusal", "max_tokens", "end_turn"]),
        (Target::Converse, ["refusal", "max_tokens", "end_turn"]),
        (
            RESPONSES,
            ["content_filter", "max_output_tokens", "completed"],
        ),
        (Target::Gemini, ["SAFETY", "MAX_TOKENS", "STOP"]),
    ];
    // Act
    let ledger = Ledger::start();
    let (mut sent, mut names) = (Vec::new(), Vec::new());
    for (target, reasons) in rows {
        for reason in reasons {
            for client in CLIENTS {
                let first = reply(target, true, Some(THOUGHT), End::Reason(reason));
                let chain = [(target, first), fallback(true)];
                sent.push(exchange(&ledger.handle, sent.len(), client, true, &chain).await);
                let has_item = client != Ingress::Responses
                    || !matches!(target, Target::Converse | Target::Gemini);
                names.push((format!("{target:?}, {reason}, {client:?}"), has_item));
            }
        }
    }
    ledger.fill(&mut sent).await;

    // Assert
    for ((row, has_item), got) in names.iter().zip(&sent) {
        let shown = String::from_utf8_lossy(&got.body).contains(THOUGHT);
        assert_eq!(shown, *has_item, "{row}");
        let served = (got.status, got.calls.as_slice(), got.breaker_opened);
        assert_eq!(served, (200, &[1, 0][..], false), "{row}");
        assert_eq!(got.row.outcome, "ok", "{row}");
    }
}
