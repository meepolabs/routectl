//! A daemon over scripted loopback upstreams, for the tests of the problem
//! list: what each client sends, what an upstream answers, and the panel read
//! back.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::wire_check::outline_planting::MARKERS;
use routectl_router::wire_check_state::WireCheckParams;
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, Router};
use serde_json::{Value, json};

use super::observation_reconcile_daemon_tests::{Daemon, WAIT, usage_dir};
use super::problems::ProblemStore;
use crate::test_secret::file_ref;

pub(super) const ALIAS: &str = "a";
/// An upstream id no price table lists.
pub(super) const CUSTOM: &str = "acme-internal-7";

/// Two Claude ids the shipped price table lists, read from it, so no test
/// names a model the next regeneration can drop.
pub(super) fn listed_models() -> [&'static str; 2] {
    static IDS: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        let table = routectl_router::prices::shipped_table().expect("a shipped table");
        let json = table.to_canonical_json().expect("the table serializes");
        let table: Value = serde_json::from_slice(&json).expect("JSON");
        table["providers"]
            .as_array()
            .expect("providers")
            .iter()
            .filter(|provider| provider["id"] == "anthropic")
            .flat_map(|provider| provider["models"].as_array().expect("models"))
            .filter_map(|model| model["id"].as_str())
            .filter(|id| id.starts_with("claude-"))
            .map(str::to_owned)
            .collect()
    });
    let [first, second, ..] = IDS.as_slice() else {
        panic!("the shipped table lists two Claude models: {:?}", *IDS);
    };
    [first, second]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Client {
    Messages,
    Chat,
    Responses,
}

impl Client {
    pub(super) const ALL: [Self; 3] = [Self::Messages, Self::Chat, Self::Responses];

    pub(super) const fn route(self) -> &'static str {
        match self {
            Self::Messages => "/v1/messages",
            Self::Chat => "/v1/chat/completions",
            Self::Responses => "/v1/responses",
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Messages => "anthropic",
            Self::Chat => "chat",
            Self::Responses => "responses",
        }
    }

    pub(super) fn body(self, streamed: bool) -> Value {
        match self {
            Self::Messages => json!({"model": ALIAS, "max_tokens": 64, "stream": streamed,
                "messages": [{"role": "user", "content": "hi"}]}),
            Self::Chat => json!({"model": ALIAS, "stream": streamed,
                "messages": [{"role": "user", "content": "hi"}]}),
            Self::Responses => json!({"model": ALIAS, "stream": streamed, "input": "hi"}),
        }
    }

    /// A body its [`Self::lossy_wire`] has no place for one member of, and
    /// the known limit that is listed as.
    pub(super) fn lossy_body(self, streamed: bool) -> Value {
        let mut body = self.body(streamed);
        match self {
            Self::Messages => {
                body["tools"] = json!([{"type": "web_search_20250305", "name": "web_search"}]);
            }
            Self::Chat => {
                body["response_format"] = json!({"type": "json_schema", "json_schema":
                    {"name": "answer", "strict": true, "schema": {"type": "object"}}});
            }
            Self::Responses => {
                body["tools"] = json!([
                    {"type": "function", "name": "lookup", "parameters": {"type": "object"}},
                    {"type": "web_search", "search_context_size": "low"}
                ]);
            }
        }
        body
    }

    pub(super) const fn lossy_wire(self) -> Wire {
        match self {
            Self::Messages => Wire::Chat,
            Self::Chat | Self::Responses => Wire::Messages,
        }
    }

    pub(super) const fn limit(self) -> (&'static str, &'static str) {
        match self {
            Self::Messages => (
                "openai-compat/non_custom_tool_unrepresentable",
                "openai-compat",
            ),
            Self::Chat => (
                "anthropic/response_format_keys_unrepresentable",
                "anthropic",
            ),
            Self::Responses => ("anthropic/search_setting_unsupported", "anthropic"),
        }
    }
}

/// The upstream format a target speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wire {
    Chat,
    Messages,
    Responses,
    /// Messages events in the frames of a Bedrock stream. Only the first
    /// target of a rig can speak it, and only with [`Answer::Shared`].
    Invoke,
}

impl Wire {
    /// Its breaker stays off, so that every request reaches the upstream.
    pub(super) fn provider(self, base: &str) -> ProviderEntry {
        let mut provider = match self {
            Self::Chat => ProviderEntry::openai_compat(base, file_ref("k")),
            Self::Messages => ProviderEntry::anthropic_api(file_ref("k")).with_base_url(base),
            Self::Responses => ProviderEntry::openai_responses(file_ref("k"))
                .with_openai_responses_auth_kind(
                    routectl_providers::openai_responses::AuthKind::ApiKey,
                )
                .with_openai_responses_base_url(base),
            Self::Invoke => unreachable!("has a config of its own"),
        };
        provider.runtime.circuit_failures = Some(0);
        provider
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Chat => "openai-compat",
            Self::Messages => "anthropic-api",
            Self::Responses => "openai-responses",
            Self::Invoke => "bedrock-invoke",
        }
    }

    pub(super) fn whole(self) -> String {
        match self {
            Self::Chat => json!({
                "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
                "model": "u", "choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}}),
            Self::Responses => return events(&[self.opening(), self.ending()].concat()),
            Self::Messages | Self::Invoke => json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": "u",
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn", "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}}),
        }
        .to_string()
    }

    /// The events of a stream up to some text.
    pub(super) fn opening(self) -> Vec<Value> {
        match self {
            Self::Chat => vec![chat_chunk(
                &json!({"role": "assistant", "content": "ok"}),
                None,
            )],
            Self::Responses => vec![
                json!({"type": "response.created", "response": responses_reply("in_progress", &json!([]))}),
                json!({"type": "response.output_item.added", "output_index": 0,
                    "item": {"type": "message", "id": "m1", "role": "assistant",
                        "status": "in_progress", "content": []}}),
                json!({"type": "response.content_part.added", "output_index": 0, "item_id": "m1",
                    "content_index": 0,
                    "part": {"type": "output_text", "text": "", "annotations": []}}),
                json!({"type": "response.output_text.delta", "output_index": 0, "item_id": "m1",
                    "content_index": 0, "delta": "ok"}),
            ],
            Self::Messages | Self::Invoke => vec![
                json!({"type": "message_start", "message": {"id": "msg_1", "type": "message",
                    "role": "assistant", "model": "u", "content": [], "stop_reason": null,
                    "stop_sequence": null, "usage": {"input_tokens": 3, "output_tokens": 0}}}),
                json!({"type": "content_block_start", "index": 0,
                    "content_block": {"type": "text", "text": ""}}),
                json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "ok"}}),
            ],
        }
    }

    pub(super) fn ending(self) -> Vec<Value> {
        match self {
            Self::Chat => vec![chat_chunk(&json!({}), Some("stop"))],
            Self::Responses => {
                let item = json!({"type": "message", "id": "m1", "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "ok", "annotations": []}]});
                vec![
                    json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
                    json!({"type": "response.completed",
                        "response": responses_reply("completed", &json!([item]))}),
                ]
            }
            Self::Messages | Self::Invoke => vec![
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn",
                    "stop_sequence": null}, "usage": {"output_tokens": 1}}),
                json!({"type": "message_stop"}),
            ],
        }
    }
}

pub(super) fn chat_chunk(delta: &Value, finish: Option<&str>) -> Value {
    json!({"id": "c1", "object": "chat.completion.chunk", "created": 1_700_000_000_i64,
           "model": "u", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

pub(super) fn responses_reply(status: &str, output: &Value) -> Value {
    json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": status, "model": "u", "output": output,
        "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}})
}

/// What an upstream does with one request.
#[derive(Clone, Debug)]
pub(super) enum Answer {
    Healthy,
    /// This status with this body.
    Status(u16, String),
    /// A whole body that is not JSON, or an event that is not JSON.
    Unreadable,
    /// A stream whose first event is not JSON.
    UnreadableFirst,
    /// The connection is lost inside the reply, or inside the stream.
    Reset,
    /// The connection is lost before any reply.
    ResetFirst,
    /// The stream ends early without a transport error.
    Cut,
    /// A tool call with an index no client format can hold.
    Unrenderable,
    /// Exactly these bytes, which a test replaces between two requests.
    Shared(Arc<Mutex<Vec<u8>>>),
    /// This status after longer than a stream waits to open.
    Late(u16),
    /// Some of the reply, and then nothing until the client leaves.
    Hangs,
}

pub(super) fn head(status: u16, kind: &str, length: Option<usize>) -> String {
    let length = length.map_or(String::new(), |n| format!("content-length: {n}\r\n"));
    let framing = if length.is_empty() {
        "transfer-encoding: chunked\r\n"
    } else {
        ""
    };
    format!(
        "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\n{length}{framing}connection: close\r\n\r\n"
    )
}

pub(super) fn events(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            let name = event["type"]
                .as_str()
                .map_or(String::new(), |t| format!("event: {t}\n"));
            format!("{name}data: {event}\n\n")
        })
        .collect()
}

/// `text` as one chunk of a chunked body; the closing chunk is the caller's.
pub(super) fn chunked(text: &str) -> String {
    format!("{:x}\r\n{text}\r\n", text.len())
}

impl Answer {
    fn wire(&self, wire: Wire, streamed: bool) -> Vec<u8> {
        const SSE: &str = "text/event-stream";
        const JSON: &str = "application/json";
        let whole = |body: &str, declared| head(200, JSON, Some(declared)) + body;
        let stream = |body: &str, closed: bool| {
            head(200, SSE, None) + &chunked(body) + if closed { "0\r\n\r\n" } else { "" }
        };
        let opening = events(&wire.opening());
        let text = match self {
            Self::Shared(wire) => return wire.lock().clone(),
            Self::ResetFirst => String::new(),
            Self::Late(status) => head(*status, JSON, Some(2)) + "{}",
            Self::Status(status, body) => head(*status, JSON, Some(body.len())) + body,
            Self::Healthy if streamed => stream(&(opening + &events(&wire.ending())), true),
            Self::Healthy => whole(&wire.whole(), wire.whole().len()),
            Self::Unreadable if streamed => stream(&(opening + "data: {\"type\":\n\n"), true),
            Self::Unreadable => whole("{\"id\":", 6),
            Self::UnreadableFirst => stream("data: {\"type\":\n\n", true),
            Self::Reset | Self::Hangs if streamed => stream(&opening, false),
            Self::Reset | Self::Hangs => whole("{\"id\":", 4096),
            Self::Cut => stream(&opening, true),
            Self::Unrenderable => {
                let call = json!({"tool_calls": [{"index": 1_000_000, "id": "t",
                    "type": "function", "function": {"name": "f", "arguments": "{}"}}]});
                stream(&(opening + &events(&[chat_chunk(&call, None)])), true)
            }
        };
        text.into_bytes()
    }
}

/// A loopback upstream that answers each request and closes.
pub(super) struct Upstream {
    pub(super) base: String,
    calls: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Upstream {
    pub(super) async fn start(wire: Wire, answer: Answer) -> Self {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                let answer = answer.clone();
                tokio::spawn(async move {
                    let request = read_request(&mut socket).await;
                    let streamed = request["stream"] == json!(true);
                    if matches!(answer, Answer::Late(_)) {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                    let _ = socket.write_all(&answer.wire(wire, streamed)).await;
                    if matches!(answer, Answer::Hangs) {
                        let _ = socket.read(&mut [0; 1]).await;
                    }
                });
            }
        });
        Self { base, calls, task }
    }

    pub(super) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Value {
    use tokio::io::AsyncReadExt as _;
    let mut raw = Vec::new();
    loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..at]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse().expect("a length"));
            if raw.len() >= at + 4 + length {
                return serde_json::from_slice(&raw[at + 4..]).unwrap_or(Value::Null);
            }
        }
        if socket.read_buf(&mut raw).await.unwrap_or(0) == 0 {
            return Value::Null;
        }
    }
}

/// One target: what it speaks, what its upstream does, its upstream model id.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub(super) wire: Wire,
    pub(super) answer: Answer,
    pub(super) model: &'static str,
}

impl Target {
    pub(super) const fn new(wire: Wire, answer: Answer) -> Self {
        Self {
            wire,
            answer,
            model: CUSTOM,
        }
    }
}

/// A daemon over a chain of targets, each tried once.
pub(super) struct Rig {
    pub(super) daemon: Daemon,
    pub(super) store: Arc<ProblemStore>,
    pub(super) upstreams: Vec<Upstream>,
    pub(super) _usage: tempfile::TempDir,
}

impl Rig {
    pub(super) async fn start(targets: &[Target]) -> Self {
        Self::tapped(targets, None).await
    }

    /// [`Self::start`], with the member at `lost` missing from every body the
    /// wire check compares.
    pub(super) async fn tapped(targets: &[Target], lost: Option<&'static str>) -> Self {
        Self::prepared(targets, lost, |_| {}, |_| {}).await
    }

    /// [`Self::tapped`], over the config as `adjust` and the router as
    /// `prepare` leaves it. Target `n` is model `m<n>` on provider `p<n>`.
    pub(super) async fn prepared(
        targets: &[Target],
        lost: Option<&'static str>,
        adjust: impl FnOnce(&mut Config),
        prepare: impl FnOnce(&Router),
    ) -> Self {
        let mut config = Config::default();
        config.retry.max_attempts = 1;
        let mut upstreams = Vec::new();
        for (n, target) in targets.iter().enumerate() {
            let upstream = Upstream::start(target.wire, target.answer.clone()).await;
            if target.wire == Wire::Invoke {
                config = super::wire_loss_daemon_tests::bedrock_config();
                for provider in config.providers.values_mut() {
                    provider.runtime.circuit_failures = Some(0);
                }
                upstreams.push(upstream);
                break;
            }
            config
                .providers
                .insert(format!("p{n}"), target.wire.provider(&upstream.base));
            config.models.insert(
                format!("m{n}"),
                ModelEntry::new(format!("p{n}"), target.model),
            );
            upstreams.push(upstream);
        }
        let is_invoke = targets.iter().any(|target| target.wire == Wire::Invoke);
        if !is_invoke {
            let chain = (0..targets.len()).map(|n| format!("m{n}")).collect();
            // A client can name a model by any of the markers too.
            let chain = AliasValue::Chain(chain);
            let names = MARKERS.into_iter().chain([ALIAS]);
            config.aliases = names.map(|name| (name.to_owned(), chain.clone())).collect();
        }
        let (usage, db_path) = usage_dir();
        config.usage.db_path = db_path;
        adjust(&mut config);
        // Every answered call is compared, not only the first few.
        let mut router = if is_invoke {
            let origin = &upstreams[0].base;
            super::wire_loss_daemon_tests::bedrock_router(Arc::new(config.clone()), origin).await
        } else {
            build(&config).await
        };
        router = router.with_wire_check_params(WireCheckParams::sampling_for_tests(u32::MAX, 1));
        if let Some(pointer) = lost {
            router = router.with_wire_tap_drop_for_tests(pointer);
        }
        prepare(&router);
        let store = Arc::<ProblemStore>::default();
        let daemon = Daemon::spawn_listing(config, router, Arc::clone(&store)).await;
        Self {
            daemon,
            store,
            upstreams,
            _usage: usage,
        }
    }

    pub(super) fn post(&self, client: Client, id: &str, body: &Value) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("{}{}", self.daemon.base_url, client.route()))
            .header("anthropic-version", "2023-06-01")
            .header("x-request-id", id)
            .json(body)
    }

    /// Send `body`, read the whole answer and wait for its usage row.
    pub(super) async fn send(&self, client: Client, id: &str, body: &Value) -> (u16, String) {
        let answer = self.post(client, id, body).send().await.expect("an answer");
        let status = answer.status().as_u16();
        let text = answer.text().await.expect("a body");
        self.daemon.await_row(id).await;
        (status, text)
    }

    pub(super) async fn panel(&self) -> Value {
        let url = format!("{}/status/problems", self.daemon.base_url);
        let answer = reqwest::get(url).await.expect("the panel");
        assert_eq!(answer.status(), 200);
        answer.json().await.expect("JSON")
    }

    /// The panel once it holds `rows` rows. A row comes a moment after the
    /// usage row, so the panel is read until it is there.
    pub(super) async fn panel_with(&self, rows: usize) -> Value {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let panel = self.panel().await;
            if listed(&panel).len() == rows {
                return panel;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{rows} rows: {panel}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub(super) fn calls(&self) -> Vec<usize> {
        self.upstreams.iter().map(Upstream::calls).collect()
    }
}

pub(super) async fn build(config: &Config) -> Router {
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let jar = cookies.path().join("chatgpt.json");
    let config = Arc::new(config.clone());
    super::build_router_from_config_with_cookie_path_for_tests(config, secrets, jar, false)
        .await
        .expect("a router")
}

pub(super) type Listed = (String, String, String, bool);

/// `(kind, provider format, client format, streamed)` of every row, problems
/// first.
pub(super) fn listed(panel: &Value) -> Vec<Listed> {
    ["problems", "known_limits"]
        .iter()
        .flat_map(|group| panel["data"][*group].as_array().expect("rows"))
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap_or("-").to_owned();
            (
                text("kind"),
                text("provider_format"),
                text("client_format"),
                row["streamed"].as_bool().expect("a flag"),
            )
        })
        .collect()
}

/// The first row of `group`.
pub(super) fn first<'p>(panel: &'p Value, group: &str) -> &'p Value {
    &panel["data"][group][0]
}
