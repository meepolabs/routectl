//! The response leg end to end: a request through `ingress_handle`, a real
//! egress against a mock upstream, and the CLI renderer's output compared
//! with what the upstream sent. Each FIDELITY dialect, complete and stream.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, header};
use routectl_router::wire_check_state::{CheckOutcome, WireCheckParams, WireCheckSnapshot};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, Router};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::ingress::{
    ErrorEnvelopeShape, IngressAdapter, IngressStreamState, RenderContext, ResponseEdits, SseEvent,
    StreamErrorClass, StreamRequestContext,
};
use crate::server::AppState;
use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse};

pub(super) const CHECK_EVERY: (u32, u32) = (8, 1);
const CHECK_NONE: (u32, u32) = (0, 1000);

#[derive(Clone, Copy, Debug)]
pub(super) enum Dialect {
    Anthropic,
    Chat,
    Responses,
}

pub(super) const DIALECTS: [Dialect; 3] = [Dialect::Anthropic, Dialect::Chat, Dialect::Responses];

impl Dialect {
    pub(super) const fn lane(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic->anthropic-api",
            Self::Chat => "chat->openai-compat",
            Self::Responses => "responses->openai-responses",
        }
    }

    fn provider(self, base: &str) -> ProviderEntry {
        let key = crate::test_secret::file_ref("k");
        match self {
            Self::Anthropic => ProviderEntry::anthropic_api(key).with_base_url(base),
            Self::Chat => ProviderEntry::openai_compat(base, key),
            Self::Responses => ProviderEntry::openai_responses(key)
                .with_openai_responses_auth_kind(
                    routectl_providers::openai_responses::AuthKind::ApiKey,
                )
                .with_openai_responses_base_url(base),
        }
    }

    const fn upstream_path(self) -> &'static str {
        match self {
            Self::Anthropic => "/v1/messages",
            Self::Chat => "/chat/completions",
            Self::Responses => "/responses",
        }
    }

    pub(super) fn request_body(self, stream: bool) -> Value {
        match self {
            Self::Anthropic => json!({
                "model": "a", "max_tokens": 16, "stream": stream,
                "messages": [{"role": "user", "content": "hi"}]
            }),
            Self::Chat => json!({
                "model": "a", "stream": stream,
                "messages": [{"role": "user", "content": "hi"}]
            }),
            Self::Responses => json!({
                "model": "a", "stream": stream,
                "input": [{"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": "hi"}]}]
            }),
        }
    }

    /// A complete upstream body carrying `extra` as a top-level member the
    /// renderer has no slot for.
    fn complete_body(self, extra: Option<(&str, Value)>) -> Value {
        let mut body = match self {
            Self::Anthropic => json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn", "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}
            }),
            Self::Chat => json!({
                "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
                "model": "upstream", "system_fingerprint": null,
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
            }),
            Self::Responses => responses_body(),
        };
        if let (Some((key, value)), Some(object)) = (extra, body.as_object_mut()) {
            object.insert(key.to_string(), value);
        }
        body
    }

    /// The upstream's stream for the same answer.
    pub(super) fn stream_body(self, extra: Option<(&str, Value)>) -> String {
        let frames: Vec<(Option<&str>, Value)> = match self {
            Self::Anthropic => {
                let mut start = json!({
                    "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
                    "content": [], "stop_reason": null, "stop_sequence": null,
                    "usage": {"input_tokens": 3, "output_tokens": 0}
                });
                if let (Some((key, value)), Some(object)) = (extra, start.as_object_mut()) {
                    object.insert(key.to_string(), value);
                }
                vec![
                    (
                        Some("message_start"),
                        json!({"type": "message_start", "message": start}),
                    ),
                    (
                        Some("content_block_start"),
                        json!({"type": "content_block_start", "index": 0,
                        "content_block": {"type": "text", "text": ""}}),
                    ),
                    (
                        Some("content_block_delta"),
                        json!({"type": "content_block_delta", "index": 0,
                        "delta": {"type": "text_delta", "text": "ok"}}),
                    ),
                    (
                        Some("content_block_stop"),
                        json!({"type": "content_block_stop", "index": 0}),
                    ),
                    (
                        Some("message_delta"),
                        json!({"type": "message_delta",
                        "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                        "usage": {"input_tokens": 3, "output_tokens": 1}}),
                    ),
                    (Some("message_stop"), json!({"type": "message_stop"})),
                ]
            }
            Self::Chat => {
                let mut first = json!({"id": "c1", "object": "chat.completion.chunk",
                    "created": 1_700_000_000_i64, "model": "upstream",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"}}]});
                if let (Some((key, value)), Some(object)) = (extra, first.as_object_mut()) {
                    object.insert(key.to_string(), value);
                }
                vec![
                    (None, first),
                    (
                        None,
                        json!({"id": "c1", "object": "chat.completion.chunk",
                        "created": 1_700_000_000_i64, "model": "upstream",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                    ),
                ]
            }
            Self::Responses => {
                let mut done = responses_body();
                if let (Some((key, value)), Some(object)) = (extra, done.as_object_mut()) {
                    object.insert(key.to_string(), value);
                }
                let item = json!({"type": "message", "id": "m1", "role": "assistant",
                                  "status": "completed", "content": []});
                let mut created = responses_body();
                created["status"] = json!("in_progress");
                created["output"] = json!([]);
                vec![
                    (
                        Some("response.created"),
                        json!({"type": "response.created", "response": created}),
                    ),
                    (
                        Some("response.output_item.added"),
                        json!({
                        "type": "response.output_item.added", "output_index": 0, "item": item}),
                    ),
                    (
                        Some("response.content_part.added"),
                        json!({
                        "type": "response.content_part.added", "output_index": 0,
                        "content_index": 0,
                        "part": {"type": "output_text", "text": "", "annotations": []}}),
                    ),
                    (
                        Some("response.output_text.delta"),
                        json!({
                        "type": "response.output_text.delta", "output_index": 0,
                        "content_index": 0, "delta": "ok"}),
                    ),
                    (
                        Some("response.completed"),
                        json!({"type": "response.completed", "response": done}),
                    ),
                ]
            }
        };
        let mut wire = String::new();
        for (event, data) in frames {
            if let Some(event) = event {
                wire.push_str(&format!("event: {event}\n"));
            }
            wire.push_str(&format!("data: {data}\n\n"));
        }
        if matches!(self, Self::Chat) {
            wire.push_str("data: [DONE]\n\n");
        }
        wire
    }
}

fn responses_body() -> Value {
    json!({
        "id": "resp_1", "object": "response", "created_at": 0,
        "status": "completed", "model": "upstream",
        "output": [{"type": "message", "id": "m1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
        "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
    })
}

pub(super) async fn upstream(
    dialect: Dialect,
    stream: bool,
    extra: Option<(&str, Value)>,
) -> MockServer {
    let server = MockServer::start().await;
    let template = if stream {
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(dialect.stream_body(extra))
    } else if matches!(dialect, Dialect::Responses) {
        // The Responses egress reads every answer as a stream; its complete
        // render echoes a nonzero upstream `created_at`, which the stream
        // render has no slot for.
        let extra = extra.or(Some(("created_at", json!(1_700_000_000_i64))));
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(dialect.stream_body(extra))
    } else {
        ResponseTemplate::new(200).set_body_json(dialect.complete_body(extra))
    };
    Mock::given(method("POST"))
        .and(path(dialect.upstream_path()))
        .respond_with(template)
        .mount(&server)
        .await;
    server
}

pub(super) async fn router(
    dialect: Dialect,
    base: &str,
    (first_n, sample_one_in): (u32, u32),
) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([("p".to_string(), dialect.provider(base))]),
        models: BTreeMap::from([("m".to_string(), ModelEntry::new("p", "upstream"))]),
        aliases: BTreeMap::from([("a".to_string(), AliasValue::Single("m".to_string()))]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    let cookies = tempfile::tempdir().expect("cookie scratch");
    crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        secrets,
        cookies.path().join("chatgpt.json"),
        false,
    )
    .await
    .expect("build router")
    .with_wire_check_params(WireCheckParams::sampling_for_tests(first_n, sample_one_in))
}

/// What the client-facing renderer does to the response in a test run.
#[derive(Clone, Copy)]
pub(super) enum Render {
    /// The production renderer, unchanged.
    AsShipped,
    /// The production renderer, then one upstream member removed.
    Dropping,
    /// As `Dropping`, with the removal declared.
    DroppingDeclared,
}

/// Send one request through the ingress and return the bytes the client
/// received, after the response is over.
async fn send(
    dialect: Dialect,
    swap: &Arc<arc_swap::ArcSwap<Router>>,
    stream: bool,
    render: Render,
) -> Vec<u8> {
    let resp = respond(dialect, swap, stream, render).await;
    to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec()
}

/// Send one request through the ingress and return the response before
/// its body is read.
async fn respond(
    dialect: Dialect,
    swap: &Arc<arc_swap::ArcSwap<Router>>,
    stream: bool,
    render: Render,
) -> axum::response::Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    let body = Bytes::from(serde_json::to_vec(&dialect.request_body(stream)).expect("json"));
    let state = AppState::for_test(Arc::clone(swap));
    match dialect {
        Dialect::Anthropic => {
            let adapter = DroppingAdapter::new(AnthropicIngress, dialect, render);
            ingress_handle(state, headers, None, Ok(body), adapter).await
        }
        Dialect::Chat => {
            let adapter = DroppingAdapter::new(OpenAiIngress, dialect, render);
            ingress_handle(state, headers, None, Ok(body), adapter).await
        }
        Dialect::Responses => {
            let adapter = DroppingAdapter::new(ResponsesIngress, dialect, render);
            ingress_handle(state, headers, None, Ok(body), adapter).await
        }
    }
}

/// Run one request on `dialect` and return the router's wire-check state
/// once the response is over, with the bytes the client got.
async fn run(
    dialect: Dialect,
    stream: bool,
    extra: Option<(&str, Value)>,
    sampling: (u32, u32),
) -> (WireCheckSnapshot, Vec<u8>) {
    run_rendering(dialect, stream, extra, sampling, Render::AsShipped).await
}

async fn run_rendering(
    dialect: Dialect,
    stream: bool,
    extra: Option<(&str, Value)>,
    sampling: (u32, u32),
    render: Render,
) -> (WireCheckSnapshot, Vec<u8>) {
    let server = upstream(dialect, stream, extra).await;
    let router = router(dialect, &server.uri(), sampling).await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let client = send(dialect, &swap, stream, render).await;
    let snapshot = swap.load().wire_check_snapshot();
    (snapshot, client)
}

impl Dialect {
    /// The member a dropping renderer removes: its pointer in a complete
    /// body, its pointer in the stream frame that carries it, and the path
    /// the assembled document names it by.
    const fn dropped(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Anthropic => ("/role", "/message/role", "/role"),
            Self::Chat => (
                "/choices/0/finish_reason",
                "/choices/0/finish_reason",
                "/choices/0/finish_reason",
            ),
            Self::Responses => ("/status", "/response/status", "/status"),
        }
    }

    const fn dropped_pattern(self) -> &'static str {
        match self {
            Self::Anthropic => "/role",
            Self::Chat => "/choices/*/finish_reason",
            Self::Responses => "/status",
        }
    }
}

/// A production adapter whose rendered output loses one member when the
/// render is `Dropping`, as a renderer with a fidelity bug would.
pub(super) struct DroppingAdapter<A> {
    inner: A,
    dialect: Dialect,
    render: Render,
}

impl<A> DroppingAdapter<A> {
    pub(super) const fn new(inner: A, dialect: Dialect, render: Render) -> Self {
        Self {
            inner,
            dialect,
            render,
        }
    }

    fn declare(&self, edits: &mut ResponseEdits) {
        if matches!(self.render, Render::DroppingDeclared) {
            edits.declare(
                EditSite::StreamStragglerDrop,
                self.dialect.dropped_pattern(),
                EditKind::Remove,
            );
        }
    }

    fn drop_from(&self, mut value: Value, pointer: &str) -> Value {
        if matches!(self.render, Render::AsShipped) {
            return value;
        }
        if let Some((parent, member)) = pointer.rsplit_once('/')
            && let Some(object) = value.pointer_mut(parent).and_then(Value::as_object_mut)
        {
            object.remove(member);
        }
        value
    }

    fn drop_from_events(&self, events: Vec<SseEvent>) -> Vec<SseEvent> {
        let (_, frame_pointer, _) = self.dialect.dropped();
        events
            .into_iter()
            .map(|event| match serde_json::from_str::<Value>(&event.data) {
                Ok(data) => SseEvent {
                    data: self.drop_from(data, frame_pointer).to_string(),
                    ..event
                },
                Err(_) => event,
            })
            .collect()
    }
}

impl<A: IngressAdapter> IngressAdapter for DroppingAdapter<A> {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn dialect(&self) -> routectl_core::wire_check::IngressDialect {
        self.inner.dialect()
    }
    fn error_envelope_shape(&self) -> ErrorEnvelopeShape {
        self.inner.error_envelope_shape()
    }
    fn parse_request(
        &self,
        headers: &HeaderMap,
        body: &[u8],
    ) -> routectl_core::Result<ChatRequest> {
        self.inner.parse_request(headers, body)
    }
    fn render_response(&self, resp: ChatResponse) -> routectl_core::Result<bytes::Bytes> {
        self.render_response_declared(
            resp,
            &RenderContext::default(),
            &mut ResponseEdits::default(),
        )
    }
    fn render_response_declared(
        &self,
        resp: ChatResponse,
        ctx: &RenderContext,
        edits: &mut ResponseEdits,
    ) -> routectl_core::Result<bytes::Bytes> {
        let body = self.inner.render_response_declared(resp, ctx, edits)?;
        self.declare(edits);
        let value: Value = serde_json::from_slice(&body).expect("rendered json");
        let (body_pointer, _, _) = self.dialect.dropped();
        Ok(serde_json::to_vec(&self.drop_from(value, body_pointer))
            .expect("json")
            .into())
    }
    fn new_stream_state(&self, ctx: &StreamRequestContext) -> Box<dyn IngressStreamState> {
        self.inner.new_stream_state(ctx)
    }
    fn early_frame(&self, state: &mut dyn IngressStreamState) -> Vec<SseEvent> {
        self.drop_from_events(self.inner.early_frame(state))
    }
    fn declare_early_frame_edits(
        &self,
        state: &mut dyn IngressStreamState,
        edits: &mut ResponseEdits,
    ) {
        self.inner.declare_early_frame_edits(state, edits);
    }
    fn render_chunk(
        &self,
        chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
    ) -> routectl_core::Result<Vec<SseEvent>> {
        self.render_chunk_declared(chunk, state, &mut ResponseEdits::default())
    }
    fn render_chunk_declared(
        &self,
        chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
        edits: &mut ResponseEdits,
    ) -> routectl_core::Result<Vec<SseEvent>> {
        let events = self.inner.render_chunk_declared(chunk, state, edits)?;
        self.declare(edits);
        Ok(self.drop_from_events(events))
    }
    fn render_eos(&self, state: &mut dyn IngressStreamState) -> Vec<SseEvent> {
        self.drop_from_events(self.inner.render_eos(state))
    }
    fn render_eos_declared(
        &self,
        state: &mut dyn IngressStreamState,
        edits: &mut ResponseEdits,
    ) -> Vec<SseEvent> {
        self.drop_from_events(self.inner.render_eos_declared(state, edits))
    }
    fn render_error_eos(
        &self,
        state: &mut dyn IngressStreamState,
        error: &dyn std::fmt::Display,
        class: &StreamErrorClass,
    ) -> Vec<SseEvent> {
        self.inner.render_error_eos(state, error, class)
    }
}

pub(super) fn outcomes(snapshot: &WireCheckSnapshot) -> Vec<(&'static str, CheckOutcome, u64)> {
    snapshot
        .checks
        .iter()
        .map(|c| (c.lane.label(), c.outcome, c.reading.count))
        .collect()
}

fn response_findings(snapshot: &WireCheckSnapshot) -> Vec<(String, &'static str)> {
    snapshot
        .findings
        .iter()
        .filter(|f| f.leg == routectl_core::wire_check::Leg::Response)
        .map(|f| {
            (
                f.path.as_str().to_string(),
                f.class.map_or("-", |c| c.label()),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_faithful_response_records_clean_on_both_legs() {
    for dialect in DIALECTS {
        for stream in [false, true] {
            let (snapshot, client) = run(dialect, stream, None, CHECK_EVERY).await;

            assert_eq!(
                response_findings(&snapshot),
                Vec::<(String, &str)>::new(),
                "{dialect:?} stream={stream}: {}",
                String::from_utf8_lossy(&client)
            );
            assert_eq!(
                outcomes(&snapshot),
                [(dialect.lane(), CheckOutcome::Clean, 2)],
                "{dialect:?} stream={stream}"
            );
        }
    }
}

#[tokio::test]
async fn a_renderer_that_drops_an_upstream_key_is_counted_on_the_response_leg_by_path() {
    for dialect in DIALECTS {
        for stream in [false, true] {
            let (snapshot, _) =
                run_rendering(dialect, stream, None, CHECK_EVERY, Render::Dropping).await;

            let (_, _, path) = dialect.dropped();
            assert_eq!(
                response_findings(&snapshot),
                [(path.to_string(), "missing")],
                "{dialect:?} stream={stream}"
            );
            let loss: Vec<_> = snapshot
                .loss
                .iter()
                .map(|c| (c.lane.label(), c.path_class.label(), c.reading.count))
                .collect();
            assert_eq!(
                loss,
                [(dialect.lane(), "missing", 1)],
                "{dialect:?} stream={stream}"
            );
        }
    }
}

#[tokio::test]
async fn a_drop_the_renderer_declares_records_clean() {
    for dialect in DIALECTS {
        for stream in [false, true] {
            let (snapshot, _) =
                run_rendering(dialect, stream, None, CHECK_EVERY, Render::DroppingDeclared).await;

            assert!(
                response_findings(&snapshot).is_empty(),
                "{dialect:?} stream={stream}: {:?}",
                response_findings(&snapshot)
            );
            assert_eq!(
                outcomes(&snapshot),
                [(dialect.lane(), CheckOutcome::Clean, 2)],
                "{dialect:?} stream={stream}"
            );
        }
    }
}

#[tokio::test]
async fn an_unadmitted_success_records_no_response_check() {
    for dialect in DIALECTS {
        for stream in [false, true] {
            let (snapshot, client) =
                run_rendering(dialect, stream, None, CHECK_NONE, Render::Dropping).await;

            assert!(
                !client.is_empty(),
                "{dialect:?} stream={stream}: the client was served"
            );
            assert_eq!(outcomes(&snapshot), [], "{dialect:?} stream={stream}");
            assert!(snapshot.findings.is_empty(), "{dialect:?} stream={stream}");
        }
    }
}

/// The Responses stream renderer has no upstream timestamp to echo (the
/// canonical chunk carries none), so a nonzero upstream `created_at` is
/// lost. Pinned as a detection: the check names it on the response leg.
#[tokio::test]
async fn the_responses_stream_render_loses_the_upstream_created_at() {
    let (snapshot, _) = run(
        Dialect::Responses,
        true,
        Some(("created_at", json!(1_700_000_000_i64))),
        CHECK_EVERY,
    )
    .await;

    assert_eq!(
        response_findings(&snapshot),
        [("/created_at".to_string(), "changed")]
    );
}

/// One `message_start` and a text block, then nothing: a stream the
/// upstream never finished.
pub(super) fn anthropic_unfinished_stream() -> String {
    let frames = [
        (
            "message_start",
            json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "ok"}}),
        ),
    ];
    frames
        .iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect()
}

#[tokio::test]
async fn an_upstream_stream_cut_mid_response_records_incomplete_never_clean() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(anthropic_unfinished_stream()),
        )
        .mount(&server)
        .await;
    let router = router(Dialect::Anthropic, &server.uri(), CHECK_EVERY).await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));

    let (client, events) = routectl_testkit::with_capture(Box::pin(send(
        Dialect::Anthropic,
        &swap,
        true,
        Render::AsShipped,
    )))
    .await;

    let client = String::from_utf8_lossy(&client);
    assert_eq!(
        incomplete_reasons(&events),
        [("upstream".to_string(), "upstream_error".to_string())]
    );
    assert!(
        client.contains("event: error"),
        "the client saw the failure: {client}"
    );
    let snapshot = swap.load().wire_check_snapshot();
    assert_eq!(
        outcomes(&snapshot),
        [
            (Dialect::Anthropic.lane(), CheckOutcome::Clean, 1),
            (Dialect::Anthropic.lane(), CheckOutcome::Incomplete, 1),
        ],
        "the request leg is clean; the response leg is incomplete"
    );
    assert!(snapshot.findings.is_empty());
}

/// An upstream that sends the first frames of a stream and then holds the
/// connection open, so the client can leave mid-response.
pub(super) struct HangingUpstream {
    pub(super) base: String,
}

impl HangingUpstream {
    pub(super) async fn start() -> Self {
        Self::start_with(anthropic_unfinished_stream()).await
    }

    /// An upstream that sends `body` as the first frames of a stream and
    /// then holds the connection open.
    pub(super) async fn start_with(body: String) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 64 * 1024];
                    let _ = socket.read(&mut buf).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                         transfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                });
            }
        });
        Self { base }
    }
}

/// The (side, reason) of every response check that found nothing complete
/// to compare.
fn incomplete_reasons(events: &[routectl_testkit::CapturedEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|e| e.message == "wire check had no complete response to compare")
        .map(|e| {
            (
                e.field("side").unwrap_or_default().to_string(),
                e.field("reason").unwrap_or_default().to_string(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_client_leaving_mid_stream_records_incomplete_never_clean() {
    let (recorded, events) =
        routectl_testkit::with_capture(Box::pin(client_leaves_mid_stream())).await;

    assert_eq!(
        recorded,
        [
            (Dialect::Anthropic.lane(), CheckOutcome::Clean, 1),
            (Dialect::Anthropic.lane(), CheckOutcome::Incomplete, 1),
        ]
    );
    assert_eq!(
        incomplete_reasons(&events),
        [("upstream".to_string(), "disconnect".to_string())]
    );
}

async fn client_leaves_mid_stream() -> Vec<(&'static str, CheckOutcome, u64)> {
    use futures::StreamExt;

    let upstream = HangingUpstream::start().await;
    let router = router(Dialect::Anthropic, &upstream.base, CHECK_EVERY).await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body =
        Bytes::from(serde_json::to_vec(&Dialect::Anthropic.request_body(true)).expect("json"));
    let resp = ingress_handle(
        AppState::for_test(Arc::clone(&swap)),
        headers,
        None,
        Ok(body),
        AnthropicIngress,
    )
    .await;
    let mut frames = resp.into_body().into_data_stream();
    let first = frames
        .next()
        .await
        .expect("a first frame")
        .expect("frame bytes");
    assert!(!first.is_empty());

    drop(frames);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let outcomes = outcomes(&swap.load().wire_check_snapshot());
            if outcomes.len() > 1 {
                return outcomes;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the response leg records once the client leaves")
}

/// A Chat upstream answer whose stop value or usage makes one renderer
/// exception fire.
fn chat_complete_with(finish_reason: &str, usage: Value) -> Value {
    json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": "upstream", "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": finish_reason,
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": usage
    })
}

fn chat_stream_with(chunk_extra: Option<(&str, Value)>, finish_reason: &str) -> String {
    let mut first = json!({"id": "c1", "object": "chat.completion.chunk",
        "created": 1_700_000_000_i64, "model": "upstream",
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"}}]});
    if let (Some((key, value)), Some(object)) = (chunk_extra, first.as_object_mut()) {
        object.insert(key.to_string(), value);
    }
    let last = json!({"id": "c1", "object": "chat.completion.chunk",
        "created": 1_700_000_000_i64, "model": "upstream",
        "choices": [{"index": 0, "delta": {}, "finish_reason": finish_reason}]});
    format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n")
}

/// A Chat stream whose trailing chunk carries `usage`.
fn chat_stream_with_usage(usage: &Value) -> String {
    let body = chat_stream_with(None, "stop");
    let usage_chunk = json!({"id": "c1", "object": "chat.completion.chunk",
        "created": 1_700_000_000_i64, "model": "upstream", "choices": [], "usage": usage});
    body.replace(
        "data: [DONE]",
        &format!("data: {usage_chunk}\n\ndata: [DONE]"),
    )
}

async fn chat_run(template: ResponseTemplate, stream: bool) -> WireCheckSnapshot {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(template)
        .mount(&server)
        .await;
    let router = router(Dialect::Chat, &server.uri(), CHECK_EVERY).await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    send(Dialect::Chat, &swap, stream, Render::AsShipped).await;
    swap.load().wire_check_snapshot()
}

fn sse(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

/// Each Chat renderer exception, single-sourced: the row where it fires
/// records clean only because its site declared the edit (the deletion
/// mutation of that one declare call turns exactly that row's findings
/// non-empty), and the row where it does not fire stays clean with nothing
/// to declare.
#[tokio::test]
async fn each_declared_chat_exception_explains_only_its_own_change() {
    let usage = json!({"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4});
    let cached = json!({"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4,
                        "cache_read_input_tokens": 2});
    let zero_details = json!({"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4,
                              "prompt_tokens_details": {"cached_tokens": 0, "audio_tokens": 0},
                              "completion_tokens_details": {"reasoning_tokens": 0}});
    let rows: Vec<(&str, ResponseTemplate, bool)> = vec![
        (
            "finish_reason rewrite fires (complete)",
            ResponseTemplate::new(200).set_body_json(chat_complete_with("refusal", usage.clone())),
            false,
        ),
        (
            "finish_reason rewrite fires (stream)",
            sse(chat_stream_with(None, "refusal")),
            true,
        ),
        (
            "finish_reason already valid",
            ResponseTemplate::new(200).set_body_json(chat_complete_with("stop", usage.clone())),
            false,
        ),
        (
            "cached_tokens added",
            ResponseTemplate::new(200).set_body_json(chat_complete_with("stop", cached)),
            false,
        ),
        (
            "all-zero usage details left out (complete)",
            ResponseTemplate::new(200)
                .set_body_json(chat_complete_with("stop", zero_details.clone())),
            false,
        ),
        (
            "all-zero usage details left out (stream)",
            sse(chat_stream_with_usage(&zero_details)),
            true,
        ),
        (
            "complete envelope stamped over upstream values",
            ResponseTemplate::new(200).set_body_json(json!({
                "id": "", "created": 0, "model": "upstream",
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": usage.clone()
            })),
            false,
        ),
        (
            "stream envelope stamped over upstream values",
            sse(chat_stream_with(Some(("created", json!(1))), "stop")),
            true,
        ),
    ];

    for (name, template, stream) in rows {
        let snapshot = chat_run(template, stream).await;

        assert_eq!(
            response_findings(&snapshot),
            Vec::<(String, &str)>::new(),
            "{name}"
        );
        assert_eq!(
            outcomes(&snapshot),
            [(Dialect::Chat.lane(), CheckOutcome::Clean, 2)],
            "{name}"
        );
    }
}

/// An upstream `system_fingerprint` reaches the Chat stream client, so the
/// response leg records no finding for it.
#[tokio::test]
async fn the_chat_stream_render_echoes_an_upstream_system_fingerprint() {
    let snapshot = chat_run(
        sse(chat_stream_with(
            Some(("system_fingerprint", json!("fp_1"))),
            "stop",
        )),
        true,
    )
    .await;

    assert_eq!(
        outcomes(&snapshot),
        [(Dialect::Chat.lane(), CheckOutcome::Clean, 2)]
    );
    assert_eq!(response_findings(&snapshot), Vec::<(String, &str)>::new());
}

/// Past the early-flush grace the client gets a synthetic `message_start`
/// before the check exists, built from the request-seeded usage estimate;
/// the client's document still starts with it. Single-sourced: the row
/// whose upstream sends no usage records clean only because the early
/// frame's estimate-backed `/usage` is declared, and the row with real
/// upstream usage stays clean because the closing usage restates it.
#[tokio::test]
async fn a_warm_held_anthropic_stream_records_a_clean_response_leg() {
    let rows: [(&str, ResponseTemplate); 2] = [
        (
            "upstream opening and closing frames carry usage",
            sse(Dialect::Anthropic.stream_body(None)),
        ),
        (
            "upstream opening and closing frames carry no usage",
            anthropic_stream_with(
                anthropic_start("msg_1", None),
                vec![anthropic_delta("end_turn", None)],
            ),
        ),
    ];
    for (name, template) in rows {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(Dialect::Anthropic.upstream_path()))
            .respond_with(template.set_delay(WARM_HOLD_UPSTREAM_DELAY))
            .mount(&server)
            .await;
        let router = router(Dialect::Anthropic, &server.uri(), CHECK_EVERY).await;
        let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));

        let client = send(Dialect::Anthropic, &swap, true, Render::AsShipped).await;

        let snapshot = swap.load().wire_check_snapshot();
        assert_eq!(
            response_findings(&snapshot),
            Vec::<(String, &str)>::new(),
            "{name}: {}",
            String::from_utf8_lossy(&client)
        );
        assert_eq!(
            outcomes(&snapshot),
            [(Dialect::Anthropic.lane(), CheckOutcome::Clean, 2)],
            "{name}"
        );
    }
}

/// Longer than the handler's early-flush grace, so the stream goes
/// warm-hold.
const WARM_HOLD_UPSTREAM_DELAY: std::time::Duration = std::time::Duration::from_secs(3);

/// The complete-body compare waits for the body to leave: nothing is
/// recorded for the response leg while the client has not taken it.
#[tokio::test]
async fn a_complete_response_is_compared_only_after_its_body_is_taken() {
    for dialect in [Dialect::Anthropic, Dialect::Chat] {
        let server = upstream(dialect, false, None).await;
        let router = router(dialect, &server.uri(), CHECK_EVERY).await;
        let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));

        let resp = respond(dialect, &swap, false, Render::AsShipped).await;
        let before = outcomes(&swap.load().wire_check_snapshot());
        let body = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        let after = outcomes(&swap.load().wire_check_snapshot());

        assert!(!body.is_empty());
        assert_eq!(
            before,
            [(dialect.lane(), CheckOutcome::Clean, 1)],
            "{dialect:?}: only the request leg before"
        );
        assert_eq!(
            after,
            [(dialect.lane(), CheckOutcome::Clean, 2)],
            "{dialect:?}: the response leg after"
        );
    }
}

/// A complete body dropped before the client took it was never received,
/// so its check records `incomplete`, never `clean`.
#[tokio::test]
async fn a_complete_response_dropped_unread_records_incomplete_never_clean() {
    for dialect in [Dialect::Anthropic, Dialect::Chat] {
        let server = upstream(dialect, false, None).await;
        let router = router(dialect, &server.uri(), CHECK_EVERY).await;
        let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
        let resp = respond(dialect, &swap, false, Render::AsShipped).await;

        let ((), events) = routectl_testkit::with_capture(async { drop(resp) }).await;

        assert_eq!(
            outcomes(&swap.load().wire_check_snapshot()),
            [
                (dialect.lane(), CheckOutcome::Clean, 1),
                (dialect.lane(), CheckOutcome::Incomplete, 1),
            ],
            "{dialect:?}: the request leg is clean; the unread response is not"
        );
        assert_eq!(
            incomplete_reasons(&events),
            [("client".to_string(), "cancelled".to_string())],
            "{dialect:?}"
        );
    }
}

/// An Anthropic stream whose one tool call carries `elements` array
/// members in its input, and a delta the upstream sends after closing that
/// block, which the client render has no open block to carry, so the two
/// documents differ inside the large block.
fn anthropic_tool_stream(elements: usize) -> String {
    let items: Vec<String> = (0..elements).map(|n| n.to_string()).collect();
    let partial = format!("{{\"xs\":[{}]}}", items.join(","));
    let frames = [
        (
            "message_start",
            json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_1", "name": "f", "input": {},
                              "caller": "direct"}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": partial}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "late_delta", "late": true}}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta",
            "delta": {"stop_reason": "tool_use", "stop_sequence": null},
            "usage": {"input_tokens": 3, "output_tokens": 1}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    frames
        .iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect()
}

/// The compare a finished stream runs on drop is bounded: a document the
/// diff cannot finish within its node budget records `budget`, and one too
/// large to assemble records `incomplete`; neither is walked in full or
/// called `clean`.
#[tokio::test]
async fn an_oversize_streamed_document_records_a_bounded_outcome() {
    let max = routectl_core::wire_check::MAX_DIFF_NODES;
    let rows = [
        ("over the diff budget", max * 3 / 4, CheckOutcome::Budget),
        ("over the assembly cap", max + 1, CheckOutcome::Incomplete),
    ];
    for (name, elements, expected) in rows {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(Dialect::Anthropic.upstream_path()))
            .respond_with(sse(anthropic_tool_stream(elements)))
            .mount(&server)
            .await;
        let router = router(Dialect::Anthropic, &server.uri(), CHECK_EVERY).await;
        let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));

        let client = send(Dialect::Anthropic, &swap, true, Render::AsShipped).await;

        assert!(
            String::from_utf8_lossy(&client).contains("message_stop"),
            "{name}: the client was served"
        );
        let mut recorded = outcomes(&swap.load().wire_check_snapshot());
        recorded.sort_by_key(|(_, outcome, _)| *outcome != CheckOutcome::Clean);
        assert_eq!(
            recorded,
            [
                (Dialect::Anthropic.lane(), CheckOutcome::Clean, 1),
                (Dialect::Anthropic.lane(), expected, 1),
            ],
            "{name}"
        );
    }
}

/// An Anthropic stream from its named frames.
fn anthropic_sse(frames: &[(&str, Value)]) -> ResponseTemplate {
    sse(frames
        .iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect())
}

fn anthropic_start(id: &str, usage: Option<Value>) -> (&'static str, Value) {
    let mut message = json!({"id": id, "type": "message", "role": "assistant",
        "model": "upstream", "content": [], "stop_reason": null, "stop_sequence": null});
    if let (Some(usage), Some(object)) = (usage, message.as_object_mut()) {
        object.insert("usage".to_string(), usage);
    }
    (
        "message_start",
        json!({"type": "message_start", "message": message}),
    )
}

fn anthropic_text_block() -> [(&'static str, Value); 3] {
    [
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "ok"}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
    ]
}

fn anthropic_delta(stop_reason: &str, usage: Option<Value>) -> (&'static str, Value) {
    let mut delta = json!({"type": "message_delta",
        "delta": {"stop_reason": stop_reason, "stop_sequence": null}});
    if let (Some(usage), Some(object)) = (usage, delta.as_object_mut()) {
        object.insert("usage".to_string(), usage);
    }
    ("message_delta", delta)
}

fn anthropic_stream_with(
    start: (&'static str, Value),
    tail: Vec<(&'static str, Value)>,
) -> ResponseTemplate {
    let mut frames = vec![start];
    frames.extend(anthropic_text_block());
    frames.extend(tail);
    frames.push(("message_stop", json!({"type": "message_stop"})));
    anthropic_sse(&frames)
}

/// An Anthropic stream whose thinking block arrives in three
/// `thinking_delta` frames with no text (display omitted), each carrying a
/// per-frame `estimated_tokens`.
fn anthropic_thinking_frames_with_estimates() -> Vec<(&'static str, Value)> {
    let mut frames = vec![
        anthropic_start(
            "msg_1",
            Some(json!({"input_tokens": 3, "output_tokens": 0})),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "thinking", "thinking": ""}}),
        ),
    ];
    frames.extend((0..3).map(|_| {
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "thinking_delta", "thinking": "", "estimated_tokens": 4}}),
        )
    }));
    frames.extend([
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "signature_delta", "signature": "sig"}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        anthropic_delta(
            "end_turn",
            Some(json!({"input_tokens": 3, "output_tokens": 1})),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]);
    frames
}

/// The shared complete Anthropic body without its `key` member.
fn anthropic_complete_without(key: &str) -> Value {
    let mut body = Dialect::Anthropic.complete_body(None);
    if let Some(object) = body.as_object_mut() {
        object.remove(key);
    }
    body
}

async fn anthropic_run(template: ResponseTemplate, stream: bool) -> WireCheckSnapshot {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(Dialect::Anthropic.upstream_path()))
        .respond_with(template)
        .mount(&server)
        .await;
    let router = router(Dialect::Anthropic, &server.uri(), CHECK_EVERY).await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    send(Dialect::Anthropic, &swap, stream, Render::AsShipped).await;
    swap.load().wire_check_snapshot()
}

/// Each Anthropic renderer exception, single-sourced: the row where it
/// fires records clean only because its site declared the edit (deleting
/// that one declare call turns exactly that row's findings non-empty), and
/// the baseline row, where none fires, stays clean with nothing declared.
#[tokio::test]
async fn each_declared_anthropic_exception_explains_only_its_own_change() {
    let usage = json!({"input_tokens": 3, "output_tokens": 1});
    let opening = json!({"input_tokens": 3, "output_tokens": 0, "cache_read_input_tokens": 5});
    let rows: Vec<(&str, ResponseTemplate, bool)> = vec![
        (
            "baseline (complete)",
            ResponseTemplate::new(200).set_body_json(Dialect::Anthropic.complete_body(None)),
            false,
        ),
        (
            "upstream_meta withheld",
            ResponseTemplate::new(200).set_body_json(
                Dialect::Anthropic.complete_body(Some(("upstream_meta", json!({"k": 1})))),
            ),
            false,
        ),
        (
            "null stop_sequence stamped where the upstream sent none",
            ResponseTemplate::new(200).set_body_json(anthropic_complete_without("stop_sequence")),
            false,
        ),
        (
            "baseline (stream)",
            anthropic_stream_with(
                anthropic_start(
                    "msg_1",
                    Some(json!({"input_tokens": 3, "output_tokens": 0})),
                ),
                vec![anthropic_delta("end_turn", Some(usage.clone()))],
            ),
            true,
        ),
        (
            "closing usage fills a missing input count",
            anthropic_stream_with(
                anthropic_start("msg_1", None),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"output_tokens": 1})),
                )],
            ),
            true,
        ),
        (
            "closing usage fills a missing output count",
            anthropic_stream_with(
                anthropic_start("msg_1", None),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"input_tokens": 3})),
                )],
            ),
            true,
        ),
        (
            "closing usage restates the opening input over a zero placeholder",
            anthropic_stream_with(
                anthropic_start("msg_1", Some(opening)),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"input_tokens": 0, "output_tokens": 1})),
                )],
            ),
            true,
        ),
        (
            "a zero cache read stated only beside placeholder zeros is kept",
            anthropic_stream_with(
                anthropic_start(
                    "msg_1",
                    Some(json!({"input_tokens": 3, "output_tokens": 0})),
                ),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"input_tokens": 0, "output_tokens": 1,
                                "cache_read_input_tokens": 0})),
                )],
            ),
            true,
        ),
        (
            "a zero cache write stated only beside placeholder zeros is kept",
            anthropic_stream_with(
                anthropic_start(
                    "msg_1",
                    Some(json!({"input_tokens": 3, "output_tokens": 0})),
                ),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"input_tokens": 0, "output_tokens": 1,
                                "cache_creation_input_tokens": 0})),
                )],
            ),
            true,
        ),
        (
            "a zero cache write stated only by the opening is kept",
            anthropic_stream_with(
                anthropic_start(
                    "msg_1",
                    Some(json!({"input_tokens": 3, "output_tokens": 0,
                                "cache_creation_input_tokens": 0})),
                ),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"output_tokens": 1})),
                )],
            ),
            true,
        ),
        (
            "a zero cache write only the opening states is kept beside a closing input",
            anthropic_stream_with(
                anthropic_start(
                    "msg_1",
                    Some(json!({"input_tokens": 3, "output_tokens": 0,
                                "cache_creation_input_tokens": 0})),
                ),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"input_tokens": 3, "output_tokens": 1})),
                )],
            ),
            true,
        ),
        (
            "a zero cache write is kept when no input count is positive",
            anthropic_stream_with(
                anthropic_start(
                    "msg_1",
                    Some(json!({"input_tokens": 0, "output_tokens": 0,
                                "cache_creation_input_tokens": 0})),
                ),
                vec![anthropic_delta(
                    "end_turn",
                    Some(json!({"output_tokens": 1})),
                )],
            ),
            true,
        ),
        (
            "message_start id minted for an empty upstream id",
            anthropic_stream_with(
                anthropic_start("", Some(json!({"input_tokens": 3, "output_tokens": 0}))),
                vec![anthropic_delta("end_turn", Some(usage.clone()))],
            ),
            true,
        ),
        (
            "frames after message_stop withheld",
            anthropic_stream_with(
                anthropic_start(
                    "msg_1",
                    Some(json!({"input_tokens": 3, "output_tokens": 0})),
                ),
                vec![
                    anthropic_delta("end_turn", Some(usage.clone())),
                    anthropic_delta("max_tokens", Some(json!({"output_tokens": 2}))),
                ],
            ),
            true,
        ),
        (
            "message_start usage stamped where the upstream sent none",
            anthropic_stream_with(
                anthropic_start("msg_1", None),
                vec![anthropic_delta("end_turn", None)],
            ),
            true,
        ),
        (
            "thinking frames' estimated_tokens summed on one thinking_delta",
            anthropic_sse(&anthropic_thinking_frames_with_estimates()),
            true,
        ),
        (
            "a repeated stop reason withheld",
            anthropic_stream_with(
                anthropic_start("msg_1", None),
                vec![
                    anthropic_delta("end_turn", None),
                    anthropic_delta("max_tokens", None),
                ],
            ),
            true,
        ),
    ];

    for (name, template, stream) in rows {
        let snapshot = anthropic_run(template, stream).await;

        assert_eq!(
            response_findings(&snapshot),
            Vec::<(String, &str)>::new(),
            "{name}"
        );
        assert_eq!(
            outcomes(&snapshot),
            [(Dialect::Anthropic.lane(), CheckOutcome::Clean, 2)],
            "{name}"
        );
    }
}

/// The Responses `status` / `incomplete_details` rebuild and the message
/// item `status` the render writes, single-sourced per path and per
/// transport: each row differs from the upstream at one path, and records
/// clean only because the rebuild declared it.
#[tokio::test]
async fn the_declared_responses_status_rebuild_explains_only_its_own_change() {
    let rows = [
        (
            "status the finish reason cannot name",
            Some(("status", json!("incomplete"))),
            "completed",
        ),
        (
            "incomplete_details null withheld",
            Some(("incomplete_details", Value::Null)),
            "completed",
        ),
        ("message item status rewritten", None, "in_progress"),
        (
            "error null withheld",
            Some(("error", Value::Null)),
            "completed",
        ),
    ];
    for (name, extra, item_status) in rows {
        for stream in [false, true] {
            let mut body = Dialect::Responses.stream_body(extra.clone()).replace(
                "\"status\":\"completed\",\"type\":\"message\"",
                &format!("\"status\":\"{item_status}\",\"type\":\"message\""),
            );
            if !stream {
                // The complete render echoes the upstream's timestamp, as in
                // the shared faithful fixture.
                body = body.replace("\"created_at\":0", "\"created_at\":1700000000");
            }
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(Dialect::Responses.upstream_path()))
                .respond_with(sse(body))
                .mount(&server)
                .await;
            let router = router(Dialect::Responses, &server.uri(), CHECK_EVERY).await;
            let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
            let client = send(Dialect::Responses, &swap, stream, Render::AsShipped).await;
            let snapshot = swap.load().wire_check_snapshot();

            assert_eq!(
                response_findings(&snapshot),
                Vec::<(String, &str)>::new(),
                "{name} stream={stream}: {}",
                String::from_utf8_lossy(&client)
            );
            assert_eq!(
                outcomes(&snapshot),
                [(Dialect::Responses.lane(), CheckOutcome::Clean, 2)],
                "{name} stream={stream}"
            );
        }
    }
}

/// An upstream's `response.incomplete` stream records clean for every reason
/// the render gives back, also one it writes under another name.
#[tokio::test]
async fn an_incomplete_responses_reply_records_clean_for_every_reason() {
    // (upstream reason, reason the client reads)
    let rows = [
        ("max_output_tokens", "max_output_tokens"),
        ("content_filter", "content_filter"),
        ("pause_turn", "pause_turn"),
        ("content_filtered", "content_filter"),
        ("guardrail_intervened", "content_filter"),
        ("model_context_window_exceeded", "max_output_tokens"),
        ("refusal", "refusal"),
    ];
    for (reason, told) in rows {
        for stream in [false, true] {
            // Arrange
            let mut done = responses_body();
            done["created_at"] = json!(if stream { 0 } else { 1_700_000_000_i64 });
            done["status"] = json!("incomplete");
            done["incomplete_details"] = json!({"reason": reason});
            let opened = Dialect::Responses.stream_body(None);
            let (opened, _) = opened
                .split_once("event: response.completed")
                .expect("terminal event");
            let last = json!({"type": "response.incomplete", "response": done});
            let body = format!("{opened}event: response.incomplete\ndata: {last}\n\n");
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path(Dialect::Responses.upstream_path()))
                .respond_with(sse(body))
                .mount(&server)
                .await;
            let router = router(Dialect::Responses, &server.uri(), CHECK_EVERY).await;
            let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));

            // Act
            let client = send(Dialect::Responses, &swap, stream, Render::AsShipped).await;
            let snapshot = swap.load().wire_check_snapshot();

            // Assert
            let client = String::from_utf8_lossy(&client);
            let context = format!("{reason} stream={stream}: {client}");
            let details = json!({"reason": told}).to_string();
            assert!(client.contains(&details), "{context}");
            assert!(client.contains("\"status\":\"incomplete\""), "{context}");
            assert_eq!(
                client.contains("event: response.incomplete\n"),
                stream,
                "{context}"
            );
            assert_eq!(
                response_findings(&snapshot),
                Vec::<(String, &str)>::new(),
                "{context}"
            );
            assert_eq!(
                outcomes(&snapshot),
                [(Dialect::Responses.lane(), CheckOutcome::Clean, 2)],
                "{context}"
            );
        }
    }
}

/// The upstream's stream for a message followed by a freeform custom tool
/// call, an output item the canonical chunk does not model.
fn responses_message_then_custom_call_stream() -> (String, Value) {
    let call = json!({"type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1",
                      "name": "tool_freeform", "input": "ls -la", "status": "completed"});
    let mut done = responses_body();
    done["output"]
        .as_array_mut()
        .expect("output")
        .push(call.clone());
    let mut created = responses_body();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let message = json!({"type": "message", "id": "m1", "role": "assistant",
                         "status": "completed", "content": []});
    let pending_call = json!({"type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1",
                              "name": "tool_freeform", "input": "", "status": "in_progress"});
    let frames = [
        json!({"type": "response.created", "response": created}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": message}),
        json!({"type": "response.content_part.added", "output_index": 0, "content_index": 0,
               "part": {"type": "output_text", "text": "", "annotations": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
               "delta": "ok"}),
        json!({"type": "response.output_item.added", "output_index": 1, "item": pending_call}),
        json!({"type": "response.custom_tool_call_input.delta", "output_index": 1,
               "item_id": "ctc_1", "delta": "ls -la", "obfuscation": "x1"}),
        json!({"type": "response.custom_tool_call_input.done", "output_index": 1,
               "item_id": "ctc_1", "input": "ls -la", "obfuscation": "x2"}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": call}),
        json!({"type": "response.completed", "response": done}),
    ];
    let mut wire = String::new();
    for frame in frames {
        let event = frame["type"].as_str().expect("type").to_string();
        wire.push_str(&format!("event: {event}\ndata: {frame}\n\n"));
    }
    (wire, call)
}

/// `(output_index, item)` of every client event named `event`.
fn client_items(client: &[u8], event: &str) -> Vec<(u64, Value)> {
    String::from_utf8_lossy(client)
        .split("\n\n")
        .filter_map(|block| block.lines().find_map(|l| l.strip_prefix("data: ")))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter(|data| data["type"] == event)
        .map(|data| {
            (
                data["output_index"].as_u64().unwrap_or(u64::MAX),
                data["item"].clone(),
            )
        })
        .collect()
}

/// A streamed unmodeled output item reaches a Responses client as its own
/// item, at the index the upstream gave it, in the stream and in the
/// completed body, so the check finds nothing missing at `/output/1`.
#[tokio::test]
async fn a_streamed_custom_tool_call_reaches_the_responses_client_at_its_index() {
    // Arrange
    let (body, call) = responses_message_then_custom_call_stream();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(Dialect::Responses.upstream_path()))
        .respond_with(sse(body))
        .mount(&server)
        .await;
    let router = router(Dialect::Responses, &server.uri(), CHECK_EVERY).await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));

    // Act
    let client = send(Dialect::Responses, &swap, true, Render::AsShipped).await;
    let snapshot = swap.load().wire_check_snapshot();

    // Assert
    let wire = String::from_utf8_lossy(&client).to_string();
    for event in ["response.output_item.added", "response.output_item.done"] {
        let carried: Vec<_> = client_items(&client, event)
            .into_iter()
            .filter(|(_, item)| item["type"] == "custom_tool_call")
            .collect();
        assert_eq!(carried, [(1, call.clone())], "{event}: {wire}");
    }
    let completed = String::from_utf8_lossy(&client)
        .split("\n\n")
        .filter_map(|block| block.lines().find_map(|l| l.strip_prefix("data: ")))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .find(|data| data["type"] == "response.completed")
        .expect("response.completed");
    let output = completed["response"]["output"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(output.len(), 2, "{wire}");
    assert_eq!(output[0]["type"], "message", "{wire}");
    assert_eq!(output[1]["type"], "custom_tool_call", "{wire}");
    assert_eq!(output[1], call, "{wire}");
    let findings = response_findings(&snapshot);
    assert!(
        !findings
            .iter()
            .any(|(path, _)| path.starts_with("/output/1")),
        "{findings:?}"
    );
    assert_eq!(findings, Vec::<(String, &str)>::new(), "{wire}");
    assert_eq!(
        outcomes(&snapshot),
        [(Dialect::Responses.lane(), CheckOutcome::Clean, 2)]
    );
}

/// One codex-lane answer carrying a message, a freeform custom tool call
/// and a function call whose optional argument came back empty, as each
/// daily client receives it: a Responses client declaring its tools in
/// namespaces, and an Anthropic client declaring the same function flat.
mod codex_lane_mixed_output {
    use std::sync::Mutex;

    use futures::stream::BoxStream;
    use routectl_core::{
        Provider, ReplayScheme, RequestObservation, Result, StaticToken, TokenSource,
    };
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };
    use routectl_router::ResolvedModel;

    use super::*;

    const LANE: &str = "openai-responses";
    const UNREPRESENTABLE: &str = "output_item_unrepresentable";
    const EMPTY_OPTIONAL: &str = "codex_empty_optional_dropped";

    #[derive(Clone, Copy, Debug)]
    enum Client {
        Responses,
        Anthropic,
    }

    fn read_doc_schema() -> Value {
        json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "pages": {"type": "string"}},
            "required": ["path"]
        })
    }

    fn request_body(client: Client, stream: bool) -> Value {
        match client {
            Client::Responses => json!({
                "model": "a", "stream": stream,
                "input": [
                    {"type": "additional_tools", "role": "developer", "tools": [
                        {"type": "namespace", "name": "functions", "description": "work tools",
                         "tools": [
                            {"type": "custom", "name": "exec", "description": "run",
                             "format": {"type": "grammar", "syntax": "lark",
                                        "definition": "start: /.+/"}},
                            {"type": "function", "name": "read_doc", "description": "read",
                             "parameters": read_doc_schema(), "strict": false}
                         ]},
                        {"type": "namespace", "name": "helpers", "description": "helpers",
                         "tools": [
                            {"type": "function", "name": "list_items", "description": "list",
                             "parameters": {"type": "object",
                                            "properties": {"dir": {"type": "string"}}},
                             "strict": false}
                         ]}
                    ]},
                    {"type": "message", "role": "user",
                     "content": [{"type": "input_text", "text": "read it"}]}
                ]
            }),
            Client::Anthropic => json!({
                "model": "a", "max_tokens": 64, "stream": stream,
                "tools": [{"name": "read_doc", "description": "read",
                           "input_schema": read_doc_schema()}],
                "messages": [{"role": "user", "content": "read it"}]
            }),
        }
    }

    fn message_item() -> Value {
        json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
               "content": [{"type": "output_text", "text": "ok", "annotations": []}]})
    }

    fn custom_call_item() -> Value {
        json!({"type": "custom_tool_call", "id": "ctc_1", "call_id": "call_exec",
               "name": "exec", "input": "ls -la", "status": "completed"})
    }

    const READ_DOC_ARGUMENTS: &str = r#"{"path":"a.md","pages":""}"#;

    fn function_call_item() -> Value {
        json!({"type": "function_call", "id": "fc_1", "call_id": "call_read",
               "name": "read_doc", "arguments": READ_DOC_ARGUMENTS, "status": "completed"})
    }

    /// The upstream's stream: each item opened, filled by its deltas and
    /// closed in turn, then the completed body holding all three. The
    /// Responses egress reads a complete answer from this same stream; its
    /// complete render echoes a nonzero `created_at`, which the stream render
    /// has no slot for.
    fn upstream_stream(created_at: i64) -> String {
        let response = |status: &str, output: Value| {
            json!({"id": "resp_1", "object": "response", "created_at": created_at,
                   "status": status, "model": "upstream", "output": output,
                   "usage": {"input_tokens": 3, "output_tokens": 5, "total_tokens": 8}})
        };
        let mut pending_message = message_item();
        pending_message["status"] = json!("in_progress");
        pending_message["content"] = json!([]);
        let mut pending_custom = custom_call_item();
        pending_custom["status"] = json!("in_progress");
        pending_custom["input"] = json!("");
        let mut pending_call = function_call_item();
        pending_call["status"] = json!("in_progress");
        pending_call["arguments"] = json!("");
        let part = json!({"type": "output_text", "text": "ok", "annotations": []});
        let frames = [
            json!({"type": "response.created", "response": response("in_progress", json!([]))}),
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": pending_message}),
            json!({"type": "response.content_part.added", "output_index": 0,
                   "item_id": "msg_1", "content_index": 0,
                   "part": {"type": "output_text", "text": "", "annotations": []}}),
            json!({"type": "response.output_text.delta", "output_index": 0,
                   "item_id": "msg_1", "content_index": 0, "delta": "ok"}),
            json!({"type": "response.output_text.done", "output_index": 0,
                   "item_id": "msg_1", "content_index": 0, "text": "ok"}),
            json!({"type": "response.content_part.done", "output_index": 0,
                   "item_id": "msg_1", "content_index": 0, "part": part}),
            json!({"type": "response.output_item.done", "output_index": 0,
                   "item": message_item()}),
            json!({"type": "response.output_item.added", "output_index": 1,
                   "item": pending_custom}),
            json!({"type": "response.custom_tool_call_input.delta", "output_index": 1,
                   "item_id": "ctc_1", "delta": "ls -la"}),
            json!({"type": "response.output_item.done", "output_index": 1,
                   "item": custom_call_item()}),
            json!({"type": "response.output_item.added", "output_index": 2,
                   "item": pending_call}),
            json!({"type": "response.function_call_arguments.delta", "output_index": 2,
                   "item_id": "fc_1", "delta": r#"{"path":"a.md","#}),
            json!({"type": "response.function_call_arguments.delta", "output_index": 2,
                   "item_id": "fc_1", "delta": r#""pages":""}"#}),
            json!({"type": "response.function_call_arguments.done", "output_index": 2,
                   "item_id": "fc_1", "arguments": READ_DOC_ARGUMENTS}),
            json!({"type": "response.output_item.done", "output_index": 2,
                   "item": function_call_item()}),
            json!({"type": "response.completed", "response": response(
                "completed",
                json!([message_item(), custom_call_item(), function_call_item()]),
            )}),
        ];
        frames
            .iter()
            .map(|frame| {
                let event = frame["type"].as_str().expect("type");
                format!("event: {event}\ndata: {frame}\n\n")
            })
            .collect()
    }

    /// The real codex-lane provider, keeping each dispatched request's
    /// observation slot so the test can read what the request was charged.
    struct ObservedProvider {
        inner: OpenAiResponsesProvider,
        slots: Arc<Mutex<Vec<RequestObservation>>>,
    }

    impl ObservedProvider {
        fn keep(&self, req: &ChatRequest) {
            if let Some(slot) = &req.routectl_internal.observation {
                self.slots.lock().expect("slots").push(slot.clone());
            }
        }
    }

    #[async_trait::async_trait]
    impl Provider for ObservedProvider {
        fn id(&self) -> &str {
            self.inner.id()
        }
        fn normalize_request(&self, req: &ChatRequest) -> Result<Value> {
            self.inner.normalize_request(req)
        }
        fn normalize_response(&self, raw: Value) -> Result<ChatResponse> {
            self.inner.normalize_response(raw)
        }
        async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
            self.keep(&req);
            self.inner.complete(req).await
        }
        async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            self.keep(&req);
            self.inner.stream(req).await
        }
        async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
            self.inner.on_auth_failure().await
        }
        fn replay_lane(&self) -> ReplayScheme {
            self.inner.replay_lane()
        }
    }

    /// A router whose one target is the ChatGPT-OAuth Responses provider
    /// dialing `base`, checking every request. Built directly rather than
    /// through the factory, which would resolve an installation id under
    /// the real config folder.
    fn codex_router(base: &str, slots: &Arc<Mutex<Vec<RequestObservation>>>) -> Router {
        let mut retry = RetryPolicy::default();
        retry.max_attempts = 1;
        let entry = ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
            .with_openai_responses_auth_kind(AuthKind::ChatgptOauth)
            .with_account_id_ref(crate::test_secret::file_ref("acct-synthetic"))
            .with_openai_responses_base_url(base);
        let config = Config {
            providers: BTreeMap::from([("p".to_string(), entry)]),
            models: BTreeMap::from([("m".to_string(), ModelEntry::new("p", "upstream"))]),
            aliases: BTreeMap::from([("a".to_string(), AliasValue::Single("m".to_string()))]),
            retry,
            ..Default::default()
        };
        let token = Arc::new(StaticToken::new("synthetic-bearer")) as Arc<dyn TokenSource>;
        let mut cfg = OpenAiResponsesConfig::new_with_auth("openai-responses:p", token);
        cfg.account_id = Some("acct-synthetic".into());
        cfg.base_url = base.to_string();
        cfg.auth_kind = AuthKind::ChatgptOauth;
        cfg.persist_cookie_jar = false;
        let cookies = tempfile::tempdir().expect("cookie scratch");
        let provider = ObservedProvider {
            inner: OpenAiResponsesProvider::new_with_cookie_path_for_tests(
                cfg,
                cookies.path().join("chatgpt.json"),
            ),
            slots: Arc::clone(slots),
        };
        let (first_n, sample_one_in) = CHECK_EVERY;
        let mut router = Router::new(Arc::new(config))
            .with_wire_check_params(WireCheckParams::sampling_for_tests(first_n, sample_one_in));
        router.install_resolved_models(BTreeMap::from([(
            "m".to_string(),
            Arc::new(ResolvedModel::new("m", "p", Arc::new(provider), "upstream")),
        )]));
        router
    }

    struct Served {
        client: Vec<u8>,
        snapshot: WireCheckSnapshot,
        slots: Vec<RequestObservation>,
    }

    async fn serve(client: Client, stream: bool) -> Served {
        let created_at = if stream { 0 } else { 1_700_000_000 };
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(sse(upstream_stream(created_at)))
            .mount(&server)
            .await;
        let slots = Arc::new(Mutex::new(Vec::new()));
        let swap = Arc::new(arc_swap::ArcSwap::from_pointee(codex_router(
            &server.uri(),
            &slots,
        )));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        let body = Bytes::from(serde_json::to_vec(&request_body(client, stream)).expect("json"));
        let state = AppState::for_test(Arc::clone(&swap));
        let resp = match client {
            Client::Responses => {
                ingress_handle(state, headers, None, Ok(body), ResponsesIngress).await
            }
            Client::Anthropic => {
                ingress_handle(state, headers, None, Ok(body), AnthropicIngress).await
            }
        };
        let client = to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec();
        let snapshot = swap.load().wire_check_snapshot();
        let slots = slots.lock().expect("slots").clone();
        Served {
            client,
            snapshot,
            slots,
        }
    }

    fn frames(client: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(client)
            .split("\n\n")
            .filter_map(|block| block.lines().find_map(|l| l.strip_prefix("data: ")))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .collect()
    }

    /// The function call a Responses client should get back: namespaced as
    /// declared, the empty optional `pages` removed.
    fn assert_returned_call(row: &str, call: &Value) {
        assert_eq!(call["type"], "function_call", "{row}: {call}");
        assert_eq!(call["name"], "read_doc", "{row}: {call}");
        assert_eq!(call["call_id"], "call_read", "{row}: {call}");
        assert_eq!(call["namespace"], "functions", "{row}: {call}");
        let arguments: Value =
            serde_json::from_str(call["arguments"].as_str().expect("arguments string"))
                .expect("arguments json");
        assert_eq!(arguments, json!({"path": "a.md"}), "{row}: {call}");
    }

    fn assert_responses_output(row: &str, output: &[Value]) {
        let types: Vec<&str> = output.iter().filter_map(|i| i["type"].as_str()).collect();
        assert_eq!(
            types,
            ["message", "custom_tool_call", "function_call"],
            "{row}: {output:?}"
        );
        assert_eq!(output[0]["content"][0]["text"], "ok", "{row}");
        assert_eq!(output[1], custom_call_item(), "{row}");
        assert_returned_call(row, &output[2]);
    }

    fn responses_complete_output(row: &str, client: &[u8]) -> Vec<Value> {
        let body: Value = serde_json::from_slice(client).expect("json body");
        let output = body["output"].as_array().cloned().unwrap_or_default();
        assert_responses_output(row, &output);
        output
    }

    /// The streamed items, checked dense and in order, and identical to the
    /// completed body's output.
    fn responses_stream_output(row: &str, client: &[u8]) -> Vec<Value> {
        let frames = frames(client);
        let indexed = |event: &str| -> Vec<(u64, Value)> {
            frames
                .iter()
                .filter(|f| f["type"] == event)
                .map(|f| {
                    (
                        f["output_index"].as_u64().unwrap_or(u64::MAX),
                        f["item"].clone(),
                    )
                })
                .collect()
        };
        let added = indexed("response.output_item.added");
        let done = indexed("response.output_item.done");
        let added_indices: Vec<u64> = added.iter().map(|(i, _)| *i).collect();
        let done_indices: Vec<u64> = done.iter().map(|(i, _)| *i).collect();
        assert_eq!(added_indices, [0, 1, 2], "{row}: added {added:?}");
        assert_eq!(done_indices, [0, 1, 2], "{row}: done {done:?}");
        let done_items: Vec<Value> = done.into_iter().map(|(_, item)| item).collect();
        assert_responses_output(row, &done_items);
        let completed = frames
            .iter()
            .find(|f| f["type"] == "response.completed")
            .unwrap_or_else(|| panic!("{row}: no response.completed"));
        let output = completed["response"]["output"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            output, done_items,
            "{row}: completed body vs streamed items"
        );
        output
    }

    /// The Anthropic message's content blocks and stop reason, from a
    /// complete body or reassembled from the stream.
    fn anthropic_message(client: &[u8], stream: bool) -> (Vec<Value>, Value) {
        if !stream {
            let body: Value = serde_json::from_slice(client).expect("json body");
            let content = body["content"].as_array().cloned().unwrap_or_default();
            return (content, body["stop_reason"].clone());
        }
        let mut blocks: Vec<Value> = Vec::new();
        let mut partial_json: Vec<String> = Vec::new();
        let mut stop_reason = Value::Null;
        for frame in frames(client) {
            match frame["type"].as_str() {
                Some("content_block_start") => {
                    blocks.push(frame["content_block"].clone());
                    partial_json.push(String::new());
                }
                Some("content_block_delta") => {
                    let at = blocks.len() - 1;
                    let delta = &frame["delta"];
                    match delta["type"].as_str() {
                        Some("text_delta") => {
                            let text = format!(
                                "{}{}",
                                blocks[at]["text"].as_str().unwrap_or_default(),
                                delta["text"].as_str().unwrap_or_default()
                            );
                            blocks[at]["text"] = json!(text);
                        }
                        Some("input_json_delta") => partial_json[at]
                            .push_str(delta["partial_json"].as_str().unwrap_or_default()),
                        _ => {}
                    }
                }
                Some("message_delta") => stop_reason = frame["delta"]["stop_reason"].clone(),
                _ => {}
            }
        }
        for (block, json) in blocks.iter_mut().zip(&partial_json) {
            if block["type"] == "tool_use" && !json.is_empty() {
                block["input"] = serde_json::from_str(json).expect("tool input json");
            }
        }
        (blocks, stop_reason)
    }

    /// Whether this request's observation slot holds `class` on the lane.
    /// Noting a pair the slot already holds returns false, so the probe
    /// reads the set without a reader of its own.
    fn charged(slot: &RequestObservation, class: &'static str) -> bool {
        !slot.note_translation_drop(LANE, class)
    }

    fn assert_charged(row: &str, slots: &[RequestObservation], expected: &[&'static str]) {
        let [slot] = slots else {
            panic!("{row}: one dispatch: {} slots", slots.len());
        };
        assert_eq!(
            slot.snapshot().translation_drops,
            u64::try_from(expected.len()).expect("small"),
            "{row}: distinct drops charged to the request"
        );
        for class in [UNREPRESENTABLE, EMPTY_OPTIONAL] {
            assert_eq!(
                charged(slot, class),
                expected.contains(&class),
                "{row}: {class}"
            );
        }
    }

    fn assert_responses_client(row: &str, stream: bool, served: &Served) {
        let output = if stream {
            responses_stream_output(row, &served.client)
        } else {
            responses_complete_output(row, &served.client)
        };
        assert_eq!(output[2]["id"], "fc_1", "{row}: call item id");
        assert_eq!(output[2]["status"], "completed", "{row}: call item status");
        assert_eq!(
            response_findings(&served.snapshot),
            [],
            "{row}: {}",
            String::from_utf8_lossy(&served.client)
        );
        assert_charged(row, &served.slots, &[EMPTY_OPTIONAL]);
    }

    fn assert_anthropic_client(row: &str, stream: bool, served: &Served) {
        let wire = String::from_utf8_lossy(&served.client).to_string();
        let (content, stop_reason) = anthropic_message(&served.client, stream);
        let types: Vec<&str> = content.iter().filter_map(|b| b["type"].as_str()).collect();
        assert_eq!(types, ["text", "tool_use"], "{row}: {wire}");
        assert_eq!(content[0]["text"], "ok", "{row}: {wire}");
        assert_eq!(content[1]["name"], "read_doc", "{row}: {wire}");
        assert_eq!(
            content[1]["input"],
            json!({"path": "a.md"}),
            "{row}: {wire}"
        );
        assert_eq!(stop_reason, "tool_use", "{row}: {wire}");
        assert!(
            !wire.contains("custom_tool_call") && !wire.contains("ls -la"),
            "{row}: the custom call reached the client: {wire}"
        );
        assert_charged(row, &served.slots, &[UNREPRESENTABLE, EMPTY_OPTIONAL]);
    }

    #[tokio::test]
    async fn each_client_gets_the_message_the_custom_call_and_the_namespaced_call_as_its_dialect_allows()
     {
        let rows = [
            ("responses client, complete", Client::Responses, false),
            ("responses client, stream", Client::Responses, true),
            ("anthropic client, complete", Client::Anthropic, false),
            ("anthropic client, stream", Client::Anthropic, true),
        ];
        for (row, client, stream) in rows {
            // Arrange + Act
            let served = serve(client, stream).await;

            // Assert
            match client {
                Client::Responses => assert_responses_client(row, stream, &served),
                Client::Anthropic => assert_anthropic_client(row, stream, &served),
            }
        }
    }
}
