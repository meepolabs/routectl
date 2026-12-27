//! What a client gets when an upstream answers a success status with a body
//! routectl cannot use, end to end: a real daemon, real HTTP into every
//! ingress, real Chat, Anthropic and Bedrock egresses dialing raw loopback
//! origins, and the ledger rows read back after a graceful stop.
//!
//! Every lane chains to a second target that always answers, so its call
//! count shows whether the request fell back.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::failure_class::LastOutcome;
use routectl_core::{Provider, StaticToken};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
};
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_router::{CURRENT_CONFIG_VERSION, Config, ResolvedModel, Router, parse_config};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::problems::{ProblemKind, ProblemStore};
use super::test_support::isolate_usage_db;

const WAIT: Duration = Duration::from_secs(10);
const ALIAS: &str = "chain";
const FIRST: &str = "first";
const SECOND: &str = "second";
const REGION: &str = "us-east-1";
const MODEL_ID: &str = "us.anthropic.claude-sonnet-4-5";
const FIRST_TEXT: &str = "from-the-first-target";
const SECOND_TEXT: &str = "from-the-second-target";
/// Reply text that must reach neither the client's error nor a log line.
const REPLY_MARKER: &str = "zq-reply-marker";
/// The message every client reads for a reply routectl could not use.
const UNUSABLE_REPLY: &str = "upstream response could not be processed";
const FIRST_COUNT: u64 = 42;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Chat,
    Anthropic,
    Invoke,
    Converse,
}

impl Lane {
    const ALL: [Self; 4] = [Self::Chat, Self::Anthropic, Self::Invoke, Self::Converse];
    const COUNTING: [Self; 3] = [Self::Anthropic, Self::Invoke, Self::Converse];

    fn provider_toml(self) -> String {
        let key = crate::test_secret::file_ref(&key());
        let aws = format!(
            "cloud = {{ name = \"aws\", region = \"{REGION}\" }}\n\
             credential = \"{key}\"\nauth = \"bearer\"\n"
        );
        match self {
            Self::Chat => format!(
                "format = \"openai-chat\"\nbase_url = \"http://127.0.0.1:9\"\ncredential = \"{key}\"\nauth = \"bearer\"\n"
            ),
            Self::Anthropic => format!(
                "format = \"anthropic-messages\"\nbase_url = \"http://127.0.0.1:9\"\n\
                 credential = \"{key}\"\nauth = \"x-api-key\"\n"
            ),
            Self::Invoke => format!("format = \"bedrock-invoke\"\n{aws}"),
            Self::Converse => format!("format = \"bedrock-converse\"\n{aws}"),
        }
    }

    async fn provider(self, id: &str, origin: &str) -> Arc<dyn Provider> {
        match self {
            Self::Chat => Arc::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new(
                id,
                origin,
                key(),
            ))),
            Self::Anthropic => Arc::new(anthropic_provider(id, origin)),
            Self::Invoke => Arc::new(bedrock_provider(id, BedrockApiShape::Invoke, origin).await),
            Self::Converse => {
                Arc::new(bedrock_provider(id, BedrockApiShape::Converse, origin).await)
            }
        }
    }

    /// A well-formed whole reply on this lane's wire, carrying `text`.
    fn intact_reply(self, text: &str) -> String {
        match self {
            Self::Chat => json!({
                "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
                "model": MODEL_ID,
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": text}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
            }),
            Self::Anthropic | Self::Invoke => json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": MODEL_ID,
                "content": [{"type": "text", "text": text}],
                "stop_reason": "end_turn", "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}
            }),
            Self::Converse => json!({
                "output": {"message": {"role": "assistant", "content": [{"text": text}]}},
                "stopReason": "end_turn",
                "usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4},
                "metrics": {"latencyMs": 1}
            }),
        }
        .to_string()
    }

    fn intact_count(self) -> String {
        match self {
            Self::Invoke | Self::Converse => json!({"inputTokens": FIRST_COUNT}),
            Self::Chat | Self::Anthropic => json!({"input_tokens": FIRST_COUNT}),
        }
        .to_string()
    }
}

fn key() -> String {
    ["malformed", "reply", "test", "key"].join("-")
}

fn anthropic_provider(id: &str, origin: &str) -> AnthropicApiProvider {
    AnthropicApiProvider::new(AnthropicApiConfig {
        id: id.into(),
        auth: Arc::new(StaticToken::new(key())),
        base_url: origin.into(),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: None,
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity: false,
        mantle: None,
    })
}

async fn bedrock_provider(id: &str, api_shape: BedrockApiShape, origin: &str) -> BedrockProvider {
    let creds = BedrockCreds::BearerKey { key: key() };
    let resolved = auth::resolve(&creds, REGION)
        .await
        .expect("bearer creds resolve");
    let cfg = BedrockConfig {
        id: id.into(),
        region: REGION.into(),
        model_id: MODEL_ID.into(),
        api_shape,
        creds,
        user_agent: None,
        header_extras: Vec::new(),
    };
    BedrockProvider::new(cfg, resolved)
        .expect("canonical region")
        .with_runtime_origin_for_tests(origin)
}

/// One upstream answer. `declared` is the `content-length` it claims; a
/// larger one than `body` holds is a connection cut mid-body.
#[derive(Clone, Debug)]
struct Reply {
    status: u16,
    declared: usize,
    body: String,
}

impl Reply {
    fn whole(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        Self {
            status,
            declared: body.len(),
            body,
        }
    }

    /// A 200 whose whole body is JSON that stops inside a string.
    fn malformed() -> Self {
        Self::whole(200, format!("{{\"id\":\"{REPLY_MARKER}"))
    }

    /// A 200 whose connection closes before the declared length arrived.
    fn cut() -> Self {
        Self {
            declared: 4096,
            ..Self::malformed()
        }
    }

    /// A 200 declaring far more than routectl buffers (16 MiB).
    fn over_size() -> Self {
        Self {
            declared: 64 * 1024 * 1024,
            ..Self::malformed()
        }
    }

    const fn is_whole(&self) -> bool {
        self.declared == self.body.len()
    }

    fn wire(&self) -> Vec<u8> {
        format!(
            "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{}",
            self.status, self.declared, self.body
        )
        .into_bytes()
    }
}

/// A loopback origin answering every request with one [`Reply`], then
/// closing the connection.
struct Origin {
    url: String,
    calls: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Origin {
    async fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let url = format!("http://{}", listener.local_addr().expect("read addr"));
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.expect("accept");
                read_request(&mut socket).await;
                counted.fetch_add(1, Ordering::SeqCst);
                socket.write_all(&reply.wire()).await.expect("answer");
                socket.shutdown().await.expect("close");
            }
        });
        Self { url, calls, task }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Drop for Origin {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Read one whole request. Closing a socket with unread bytes resets it,
/// which would lose the answer instead of cutting it.
async fn read_request(socket: &mut TcpStream) {
    let mut seen = Vec::new();
    let mut buf = [0_u8; 4096];
    loop {
        if let Some(head_end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&seen[..head_end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .expect("a sized request body")
                .trim()
                .parse()
                .expect("a numeric length");
            if seen.len() >= head_end + 4 + length {
                return;
            }
        }
        let read = socket.read(&mut buf).await.expect("read the request");
        assert_ne!(read, 0, "the request ended early");
        seen.extend_from_slice(&buf[..read]);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Client {
    Messages,
    Chat,
    Responses,
    CountTokens,
}

impl Client {
    const REPLIES: [Self; 3] = [Self::Messages, Self::Chat, Self::Responses];

    const fn route(self) -> &'static str {
        match self {
            Self::Messages => "/v1/messages",
            Self::Chat => "/v1/chat/completions",
            Self::Responses => "/v1/responses",
            Self::CountTokens => "/v1/messages/count_tokens",
        }
    }

    fn request(self) -> Value {
        let messages = json!([{"role": "user", "content": "hi"}]);
        match self {
            Self::Messages => json!({"model": ALIAS, "max_tokens": 64, "messages": messages}),
            Self::Chat | Self::CountTokens => json!({"model": ALIAS, "messages": messages}),
            Self::Responses => json!({"model": ALIAS, "input": "hi"}),
        }
    }

    /// The whole error body this client reads for a reply routectl could not
    /// use.
    fn unusable_reply_error(self) -> Value {
        match self {
            Self::Messages | Self::CountTokens => json!({
                "type": "error",
                "error": {"type": "api_error", "message": UNUSABLE_REPLY}
            }),
            Self::Chat | Self::Responses => json!({
                "error": {"type": "bad_gateway", "code": "bad_gateway",
                          "message": UNUSABLE_REPLY, "param": null}
            }),
        }
    }
}

/// The ledger columns that say how a request ended.
#[derive(Debug, PartialEq, Eq)]
struct LedgerRow {
    outcome: String,
    http_status: Option<i64>,
    error_class: Option<String>,
    resolved_class: Option<String>,
    attempts: i64,
    fallbacks: i64,
}

/// A served chain of `lane` then an Anthropic target that always answers.
struct Rig {
    first: Origin,
    second: Origin,
    base_url: String,
    usage_db: std::path::PathBuf,
    router: Arc<ArcSwap<Router>>,
    problems: Arc<ProblemStore>,
    stop: tokio::sync::oneshot::Sender<()>,
    handle: tokio::task::JoinHandle<()>,
    _usage_dir: tempfile::TempDir,
}

/// What one request came back as.
struct Answer {
    status: u16,
    body: Value,
}

impl Rig {
    async fn start(lane: Lane, reply: Reply) -> Self {
        let first = Origin::start(reply).await;
        let second =
            Origin::start(Reply::whole(200, Lane::Anthropic.intact_reply(SECOND_TEXT))).await;
        let mut config = chain_config(lane);
        let usage_dir = isolate_usage_db(&mut config);
        let mut router = Router::new(Arc::new(config.clone()));
        router.install_resolved_models(BTreeMap::from([
            resolved(FIRST, lane.provider(FIRST, &first.url).await),
            resolved(SECOND, Lane::Anthropic.provider(SECOND, &second.url).await),
        ]));
        let usage_db = config.usage.db_path.clone();
        let problems = Arc::<ProblemStore>::default();
        let (base_url, router, stop, handle) = serve(config, router, Arc::clone(&problems)).await;
        let rig = Self {
            first,
            second,
            base_url,
            usage_db,
            router,
            problems,
            stop,
            handle,
            _usage_dir: usage_dir,
        };
        rig.await_health().await;
        rig
    }

    async fn await_health(&self) {
        let deadline = Instant::now() + WAIT;
        loop {
            if reqwest::get(format!("{}/health", self.base_url))
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the daemon never answered /health"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn send(&self, client: Client) -> Answer {
        let resp = reqwest::Client::new()
            .post(format!("{}{}", self.base_url, client.route()))
            .header("anthropic-version", "2023-06-01")
            .header("x-request-id", request_id(client))
            .json(&client.request())
            .send()
            .await
            .expect("the daemon answers");
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.expect("response body");
        let body = serde_json::from_slice(&bytes).expect("a JSON body");
        Answer { status, body }
    }

    /// Calls the first and the second target received.
    fn calls(&self) -> (usize, usize) {
        (self.first.calls(), self.second.calls())
    }

    /// The last outcome the first target's breaker recorded.
    fn first_seat_outcome(&self) -> Option<LastOutcome> {
        self.router
            .load()
            .status_targets(Instant::now())
            .into_iter()
            .find(|t| t.state_key == FIRST)
            .expect("the first target has a status row")
            .gate
            .last_outcome
    }

    /// Stop gracefully, so the ledger is drained, and read `clients`' rows.
    async fn stop_and_read(self, clients: &[Client]) -> Vec<LedgerRow> {
        let _ = self.stop.send(());
        tokio::time::timeout(WAIT, self.handle)
            .await
            .expect("the daemon stops")
            .expect("the daemon task does not panic");
        clients
            .iter()
            .map(|client| ledger_row(&self.usage_db, &request_id(*client)))
            .collect()
    }
}

fn request_id(client: Client) -> String {
    format!("malformed-reply-{client:?}").to_lowercase()
}

fn ledger_row(db_path: &std::path::Path, request_id: &str) -> LedgerRow {
    let db = routectl_usage::open_readonly(db_path).expect("read-only open");
    db.conn()
        .query_row(
            "SELECT outcome, http_status, error_class, resolved_class, attempt_count, \
             fallback_count FROM requests WHERE request_id = ?1",
            [request_id],
            |r| {
                Ok(LedgerRow {
                    outcome: r.get(0)?,
                    http_status: r.get(1)?,
                    error_class: r.get(2)?,
                    resolved_class: r.get(3)?,
                    attempts: r.get(4)?,
                    fallbacks: r.get(5)?,
                })
            },
        )
        .unwrap_or_else(|why| panic!("exactly one row for {request_id}: {why}"))
}

/// Retries are allowed and immediate, so a failure routectl treats as
/// transient shows up as extra calls to the first target.
fn chain_config(lane: Lane) -> Config {
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [retry]\nmax_attempts = 3\ninitial_backoff_ms = 0\njitter_ms = 0\n\n\
         [providers.{FIRST}]\n{}\n\
         [providers.{SECOND}]\n{}\n\
         [models.{FIRST}]\nprovider = \"{FIRST}\"\nupstream = \"{MODEL_ID}\"\n\n\
         [models.{SECOND}]\nprovider = \"{SECOND}\"\nupstream = \"{MODEL_ID}\"\n\n\
         [aliases]\n{ALIAS} = [\"{FIRST}\", \"{SECOND}\"]\n",
        lane.provider_toml(),
        Lane::Anthropic.provider_toml(),
    );
    parse_config(&text).expect("valid chain config")
}

fn resolved(name: &str, provider: Arc<dyn Provider>) -> (String, Arc<ResolvedModel>) {
    (
        name.to_string(),
        Arc::new(ResolvedModel::new(name, name, provider, MODEL_ID)),
    )
}

async fn serve(
    config: Config,
    router: Router,
    problems: Arc<ProblemStore>,
) -> (
    String,
    Arc<ArcSwap<Router>>,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base_url = format!("http://{}", listener.local_addr().expect("read addr"));
    let (observer_tx, observer_rx) = tokio::sync::oneshot::channel();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let handle = tokio::spawn(async move {
        super::serve::serve_on_listener_with_injected_router(
            Arc::new(config),
            listener,
            None,
            Some(secrets),
            super::serve::DaemonTestSeams {
                injected_router: Some(router),
                router_observer: Some(observer_tx),
                shutdown: Some(stopped),
                problems: Some(problems),
                ..Default::default()
            },
        )
        .await
        .expect("the daemon serves");
    });
    let router = tokio::time::timeout(WAIT, observer_rx)
        .await
        .expect("the daemon publishes its router at boot")
        .expect("the observer is not dropped before publication");
    (base_url, router, stop, handle)
}

/// `lane` answers `reply` to each of `clients`: each reads a 502 naming no
/// reply content, the problem list holds a reply that came whole and none that
/// was cut or answers a token count, the request is neither retried nor sent to the second
/// target, the first target's breaker records nothing, and the ledger files
/// it as a reply that could not be used.
async fn assert_502_without_fallback(lane: Lane, reply: Reply, clients: &[Client]) {
    let rig = Rig::start(lane, reply.clone()).await;
    for (sent, client) in clients.iter().enumerate() {
        let answer = rig.send(*client).await;

        assert_eq!(
            rig.calls(),
            (sent + 1, 0),
            "{lane:?} to {client:?}: calls to the first and second target"
        );
        assert_eq!(
            (answer.status, answer.body),
            (502, client.unusable_reply_error()),
            "{lane:?} to {client:?}: {reply:?}"
        );
    }
    assert_eq!(rig.first_seat_outcome(), None, "{lane:?}: no breaker debit");
    let problems = Arc::clone(&rig.problems);
    for (client, row) in clients.iter().zip(rig.stop_and_read(clients).await) {
        assert_eq!(
            row,
            LedgerRow {
                outcome: "upstream_error".into(),
                http_status: None,
                error_class: Some("normalize_response".into()),
                resolved_class: None,
                attempts: 1,
                fallbacks: 0,
            },
            "{lane:?} to {client:?}: ledger row"
        );
    }
    // The daemon has stopped, so nothing is on its way to the list.
    let rows = problems.snapshot().rows;
    let is_listed = reply.is_whole() && *clients != [Client::CountTokens];
    let expected = if is_listed { clients.len() } else { 0 };
    assert_eq!(rows.len(), expected, "{lane:?} {reply:?}: {rows:?}");
    for row in rows {
        assert_eq!(row.key.kind, ProblemKind::ReplyUnreadable, "{lane:?}");
    }
}

#[tokio::test]
async fn a_malformed_chat_reply_is_a_502_without_fallback() {
    assert_502_without_fallback(Lane::Chat, Reply::malformed(), &Client::REPLIES).await;
}

#[tokio::test]
async fn a_malformed_anthropic_reply_is_a_502_without_fallback() {
    assert_502_without_fallback(Lane::Anthropic, Reply::malformed(), &Client::REPLIES).await;
}

#[tokio::test]
async fn a_malformed_bedrock_invoke_reply_is_a_502_without_fallback() {
    assert_502_without_fallback(Lane::Invoke, Reply::malformed(), &Client::REPLIES).await;
}

#[tokio::test]
async fn a_malformed_bedrock_converse_reply_is_a_502_without_fallback() {
    assert_502_without_fallback(Lane::Converse, Reply::malformed(), &Client::REPLIES).await;
}

#[tokio::test]
async fn a_chat_reply_cut_mid_body_is_a_502_without_fallback() {
    assert_502_without_fallback(Lane::Chat, Reply::cut(), &Client::REPLIES).await;
}

#[tokio::test]
async fn an_anthropic_reply_cut_mid_body_is_a_502_without_fallback() {
    assert_502_without_fallback(Lane::Anthropic, Reply::cut(), &Client::REPLIES).await;
}

#[tokio::test]
async fn a_bedrock_reply_cut_mid_body_is_a_502_without_fallback() {
    for lane in [Lane::Invoke, Lane::Converse] {
        assert_502_without_fallback(lane, Reply::cut(), &Client::REPLIES).await;
    }
}

#[tokio::test]
async fn a_malformed_token_count_is_a_502() {
    for lane in Lane::COUNTING {
        assert_502_without_fallback(lane, Reply::malformed(), &[Client::CountTokens]).await;
    }
}

#[tokio::test]
async fn a_token_count_cut_mid_body_is_a_502() {
    for lane in Lane::COUNTING {
        assert_502_without_fallback(lane, Reply::cut(), &[Client::CountTokens]).await;
    }
}

#[tokio::test]
async fn an_intact_reply_and_count_reach_the_client_from_the_first_target() {
    for lane in Lane::ALL {
        let rig = Rig::start(lane, Reply::whole(200, lane.intact_reply(FIRST_TEXT))).await;
        for client in Client::REPLIES {
            let answer = rig.send(client).await;

            assert_eq!(
                answer.status, 200,
                "{lane:?} to {client:?}: {}",
                answer.body
            );
            assert!(
                answer.body.to_string().contains(FIRST_TEXT),
                "{lane:?} to {client:?}: {}",
                answer.body
            );
        }
        assert_eq!(rig.calls(), (3, 0), "{lane:?}");
    }
    for lane in Lane::COUNTING {
        let rig = Rig::start(lane, Reply::whole(200, lane.intact_count())).await;

        let answer = rig.send(Client::CountTokens).await;

        assert_eq!(
            (answer.status, &answer.body["input_tokens"]),
            (200, &json!(FIRST_COUNT)),
            "{lane:?} count"
        );
    }
}

/// A 503 and a reply over the size limit are transient upstream failures:
/// the second target serves the request.
#[tokio::test]
async fn a_503_and_an_over_size_reply_still_fall_back() {
    let unavailable = Reply::whole(
        503,
        json!({"type": "error", "error": {"type": "api_error", "message": "down"}}).to_string(),
    );
    for lane in Lane::ALL {
        for reply in [unavailable.clone(), Reply::over_size()] {
            for client in Client::REPLIES {
                let rig = Rig::start(lane, reply.clone()).await;

                let answer = rig.send(client).await;

                let case = format!("{lane:?} to {client:?}, HTTP {}", reply.status);
                assert_eq!(answer.status, 200, "{case}: {}", answer.body);
                assert!(
                    answer.body.to_string().contains(SECOND_TEXT),
                    "{case}: {}",
                    answer.body
                );
                assert_eq!(rig.second.calls(), 1, "{case}");
            }
        }
    }
}

/// The log names why the reply was unusable without quoting any of it.
#[tokio::test]
async fn an_unusable_reply_is_logged_without_its_content() {
    for lane in Lane::ALL {
        for reply in [Reply::malformed(), Reply::cut()] {
            let ((), events) = routectl_testkit::with_capture(async {
                let rig = Rig::start(lane, reply.clone()).await;
                rig.send(Client::Messages).await;
            })
            .await;

            let logged = events
                .iter()
                .find(|e| e.message == "response normalization failed; suppressed in HTTP response")
                .unwrap_or_else(|| panic!("{lane:?} {reply:?}: the failure is logged"));
            assert_eq!(logged.level, tracing::Level::ERROR);
            assert!(
                logged.field("detail").is_some_and(|d| !d.is_empty()),
                "{logged:?}"
            );
            let quoting: Vec<_> = events
                .iter()
                .filter(|e| format!("{e:?}").contains(REPLY_MARKER))
                .collect();
            assert!(quoting.is_empty(), "{lane:?}: {quoting:?}");
        }
    }
}
