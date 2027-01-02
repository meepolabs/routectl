//! A router-imposed attempt deadline is the `timeout` failure class, and a
//! transport failure stays `network-error`, through the real config loader
//! and the real anthropic-api egress.
//!
//! The deadline comes from a provider that never answers under a short
//! `request_timeout_ms`; the transport failure from the real egress dialing a
//! loopback port that is bound but not listening, so the connection is
//! refused. The refusing provider gets a deadline far longer than a refusal
//! takes, so a loaded machine cannot turn its failure into a deadline. Each `[retry.classes]` cell sets the two caps independently:
//! an explicit `timeout` count wins, and without one the deadline inherits
//! the resolved `network-error` cap.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::stream::BoxStream;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_cli::server::load_effective_config;
use routectl_core::failure_class::FailureClass;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Error, ProbeOutcome, Provider, ReplayScheme, Result,
    TokenCount,
};
use routectl_router::class_policy::ConfigFailureClass;
use routectl_router::{
    BuildOptions, CURRENT_CONFIG_VERSION, ClassPolicySource, Config, ResolvedModel, Router,
    RouterOptions, build_resolved_models, derive_effective_view,
};
use routectl_testkit::{CapturedEvent, secret_file_ref, with_capture};
use serde_json::{Value, json};

mod common;

const DEADLINE_MS: u64 = 100;
const TRANSPORT_DEADLINE_MS: u64 = 30_000;
const OUTER_BOUND: Duration = Duration::from_secs(30);
const CLASS_DECISION: &str = "router failure class decision";

/// Counts every call into the wrapped provider, then delegates.
struct Counted {
    inner: Arc<dyn Provider>,
    calls: AtomicUsize,
}

impl Counted {
    fn wrap(inner: Arc<dyn Provider>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Provider for Counted {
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.complete(req).await
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.stream(req).await
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.count_tokens(req).await
    }
    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        self.inner.on_auth_failure().await
    }
    async fn probe(&self) -> ProbeOutcome {
        self.inner.probe().await
    }
    fn replay_lane(&self) -> ReplayScheme {
        self.inner.replay_lane()
    }
}

/// A provider whose calls never return; it opens no connection.
struct Hanging;

#[async_trait::async_trait]
impl Provider for Hanging {
    fn id(&self) -> &'static str {
        "hanging"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("hanging", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        std::future::pending().await
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        std::future::pending().await
    }
}

/// A loopback port that is bound but never listens, held for the test's
/// life so no sibling can take it: every connection to it is refused.
struct RefusedPort {
    socket: tokio::net::TcpSocket,
}

impl RefusedPort {
    fn reserve() -> Self {
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        socket
            .bind("127.0.0.1:0".parse().expect("addr"))
            .expect("bind");
        Self { socket }
    }

    fn port(&self) -> u16 {
        self.socket.local_addr().expect("addr").port()
    }
}

fn config_text(classes: &str, refused: u16, cred: &str) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [retry]\nmax_attempts = 2\ninitial_backoff_ms = 0\njitter_ms = 0\n\n{classes}\n\
         [providers.p-hang]\nformat = \"anthropic-messages\"\n\
         base_url = \"http://127.0.0.1:{refused}\"\ncredential = \"{cred}\"\nauth = \"x-api-key\"\n\
         request_timeout_ms = {DEADLINE_MS}\n\n\
         [providers.p-net]\nformat = \"anthropic-messages\"\n\
         base_url = \"http://127.0.0.1:{refused}\"\ncredential = \"{cred}\"\nauth = \"x-api-key\"\n\
         request_timeout_ms = {TRANSPORT_DEADLINE_MS}\n\n\
         [models.hang]\nprovider = \"p-hang\"\nupstream = \"up-hang\"\n\n\
         [models.net]\nprovider = \"p-net\"\nupstream = \"up-net\"\n\n\
         [aliases]\nhang1 = [\"hang\"]\nnet1 = [\"net\"]\n"
    )
}

fn write_config(dir: &Path, text: &str) -> PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(&path, text).expect("write config");
    path
}

async fn build_models(config: &Config) -> BTreeMap<String, Arc<ResolvedModel>> {
    let store: Arc<dyn SecretStore> = Arc::new(MemoryStore);
    let opts = BuildOptions::new()
        .with_mint_installation_id(false)
        .with_persist_cookie_jar(false);
    let (models, failed) = build_resolved_models(config, store, opts)
        .await
        .expect("build_resolved_models");
    assert!(failed.is_empty(), "provider build failures: {failed:?}");
    models
}

fn with_provider(model: &ResolvedModel, provider: Arc<dyn Provider>) -> Arc<ResolvedModel> {
    let mut out = model.clone();
    out.provider = provider;
    Arc::new(out)
}

/// A completion above the default `probe_max_tokens`, so it is never an
/// availability probe.
fn request(alias: &str) -> ChatRequest {
    serde_json::from_value(json!({
        "model": alias,
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .expect("request json")
}

/// One attempt's class decision: `(effective_class, retry_cap)`.
fn class_decisions(events: &[CapturedEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|e| e.message == CLASS_DECISION)
        .map(|e| {
            (
                e.field("effective_class").unwrap_or("-").to_string(),
                e.field("retry_cap").unwrap_or("-").to_string(),
            )
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
struct Observed {
    calls: usize,
    decisions: Vec<(String, String)>,
}

/// Dispatch one completion to the failing model `nickname` and record what
/// the walk did: the upstream calls and each attempt's class decision.
async fn run(config: &Config, nickname: &str) -> Observed {
    let built = build_models(config).await;
    let failing = match nickname {
        "hang" => Counted::wrap(Arc::new(Hanging)),
        _ => Counted::wrap(built[nickname].provider.clone()),
    };
    let mut models = built.clone();
    models.insert(
        nickname.to_string(),
        with_provider(&built[nickname], failing.clone()),
    );
    let mut router = Router::new(Arc::new(config.clone()));
    router.install_resolved_models(models);

    let alias = format!("{nickname}1");
    let (dispatched, events) = with_capture(async {
        let walk = router.complete_with_options(request(&alias), RouterOptions::default());
        tokio::time::timeout(OUTER_BOUND, walk)
            .await
            .expect("the walk ends")
    })
    .await;
    assert!(
        matches!(dispatched.result, Err(Error::Upstream { status: 0, .. })),
        "{nickname}: {:?}",
        dispatched.result
    );
    Observed {
        calls: failing.calls(),
        decisions: class_decisions(&events),
    }
}

fn decisions(class: &str, cap: u32, attempts: usize) -> Vec<(String, String)> {
    vec![(class.to_string(), cap.to_string()); attempts]
}

/// The `timeout` row of the effective view: `(retry_cap, source)`.
fn timeout_row(config: &Config) -> (u32, ClassPolicySource) {
    let view = derive_effective_view(config, None, None);
    let row = view
        .classes
        .iter()
        .find(|c| c.class == ConfigFailureClass::Timeout)
        .expect("a timeout row");
    (row.retry_cap, row.source)
}

struct Cell {
    name: &'static str,
    classes: &'static str,
    timeout_cap: u32,
    network_cap: u32,
    deadline_calls: usize,
    transport_calls: usize,
    timeout_source: ClassPolicySource,
}

const CELLS: &[Cell] = &[
    Cell {
        name: "timeout 0, network-error 2",
        classes: "[retry.classes]\ntimeout = 0\nnetwork-error = 2\n",
        timeout_cap: 0,
        network_cap: 2,
        deadline_calls: 1,
        transport_calls: 2,
        timeout_source: ClassPolicySource::Config,
    },
    Cell {
        name: "timeout 2, network-error 0",
        classes: "[retry.classes]\ntimeout = 2\nnetwork-error = 0\n",
        timeout_cap: 2,
        network_cap: 0,
        deadline_calls: 2,
        transport_calls: 1,
        timeout_source: ClassPolicySource::Config,
    },
    Cell {
        name: "timeout omitted, network-error 0",
        classes: "[retry.classes]\nnetwork-error = 0\n",
        timeout_cap: 0,
        network_cap: 0,
        deadline_calls: 1,
        transport_calls: 1,
        timeout_source: ClassPolicySource::Config,
    },
    Cell {
        name: "timeout omitted, network-error 2 (the default value)",
        classes: "[retry.classes]\nnetwork-error = 2\n",
        timeout_cap: 2,
        network_cap: 2,
        deadline_calls: 2,
        transport_calls: 2,
        timeout_source: ClassPolicySource::Config,
    },
    Cell {
        name: "both omitted",
        classes: "",
        timeout_cap: 2,
        network_cap: 2,
        deadline_calls: 2,
        transport_calls: 2,
        timeout_source: ClassPolicySource::BakedDefault,
    },
];

#[tokio::test]
async fn a_deadline_spends_the_timeout_cap_and_a_refused_connection_the_network_error_cap() {
    let refused = RefusedPort::reserve();
    let cred = secret_file_ref("test-key");
    for cell in CELLS {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_config(
            dir.path(),
            &config_text(cell.classes, refused.port(), &cred),
        );
        let config = load_effective_config(&path)
            .unwrap_or_else(|e| panic!("{}: the config loads: {e}", cell.name))
            .config;

        // Act
        let deadline = run(&config, "hang").await;
        let transport = run(&config, "net").await;

        // Assert
        let name = cell.name;
        assert_eq!(
            config.retry.resolved_class(&FailureClass::Timeout),
            (cell.timeout_cap, true),
            "{name}: resolved timeout cap"
        );
        assert_eq!(
            config.retry.resolved_class(&FailureClass::NetworkError),
            (cell.network_cap, true),
            "{name}: resolved network-error cap"
        );
        assert_eq!(
            timeout_row(&config),
            (cell.timeout_cap, cell.timeout_source),
            "{name}: effective view timeout row"
        );
        assert_eq!(
            deadline,
            Observed {
                calls: cell.deadline_calls,
                decisions: decisions("timeout", cell.timeout_cap, cell.deadline_calls),
            },
            "{name}: deadline"
        );
        assert_eq!(
            transport,
            Observed {
                calls: cell.transport_calls,
                decisions: decisions("network_error", cell.network_cap, cell.transport_calls),
            },
            "{name}: transport failure"
        );
    }
}

// ---------------------------------------------------------------- ledger

/// A loopback listener that accepts every connection and never answers,
/// holding each socket open so the client sees neither data nor EOF.
async fn stalling_origin() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _held = socket;
                std::future::pending::<()>().await;
            });
        }
    });
    port
}

/// A routectl server over one alias per failing origin, with one attempt
/// per request, and the path of its isolated ledger.
async fn serve(stalls: u16, refused: u16) -> (String, PathBuf) {
    let cred = common::file_ref("k");
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [retry]\nmax_attempts = 1\n\n\
         [providers.p-stall]\nformat = \"anthropic-messages\"\n\
         base_url = \"http://127.0.0.1:{stalls}\"\ncredential = \"{cred}\"\nauth = \"x-api-key\"\n\
         request_timeout_ms = {DEADLINE_MS}\n\n\
         [providers.p-net]\nformat = \"anthropic-messages\"\n\
         base_url = \"http://127.0.0.1:{refused}\"\ncredential = \"{cred}\"\nauth = \"x-api-key\"\n\
         request_timeout_ms = {TRANSPORT_DEADLINE_MS}\n\n\
         [models.stall]\nprovider = \"p-stall\"\nupstream = \"up-stall\"\n\n\
         [models.net]\nprovider = \"p-net\"\nupstream = \"up-net\"\n\n\
         [aliases]\nstall1 = [\"stall\"]\nnet1 = [\"net\"]\n"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &text);
    let config = load_effective_config(&path).expect("loads").config;
    let config = common::isolate_usage_db(Arc::new(config));
    let ledger = config.usage.db_path.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        routectl_cli::server::serve_on_listener(config, listener, None)
            .await
            .expect("server failed");
    });
    common::readiness::await_health(&base).await;
    (base, ledger)
}

/// Send one Messages turn tagged `request_id`; return the status and body.
async fn send_turn(base: &str, alias: &str, request_id: &str) -> (u16, Value) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let resp = client
        .post(format!("{base}/v1/messages"))
        .header("x-request-id", request_id)
        .json(&json!({
            "model": alias,
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .expect("request sent");
    let status = resp.status().as_u16();
    (status, resp.json().await.expect("json body"))
}

/// The persisted `resolved_class` of `request_id`, once its row lands.
async fn ledger_class(ledger: &Path, request_id: &str) -> Option<String> {
    let deadline = Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
    loop {
        if let Ok(db) = routectl_usage::open_readonly(ledger)
            && let Ok(class) = db.conn().query_row(
                "SELECT resolved_class FROM requests WHERE request_id = ?1",
                [request_id],
                |r| r.get::<_, Option<String>>(0),
            )
        {
            return class;
        }
        assert!(Instant::now() < deadline, "row {request_id} never landed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_exhausted_deadline_keeps_its_client_response_and_records_the_timeout_class() {
    // Arrange
    let refused = RefusedPort::reserve();
    let (base, ledger) = serve(stalling_origin().await, refused.port()).await;
    let gateway_error = json!({
        "type": "error",
        "error": {"type": "api_error", "message": "upstream error (HTTP 0)"}
    });

    // Act
    let deadline = send_turn(&base, "stall1", "deadline-exhausted").await;
    let transport = send_turn(&base, "net1", "transport-exhausted").await;

    // Assert
    assert_eq!(deadline, (502, gateway_error.clone()), "deadline response");
    assert_eq!(transport, (502, gateway_error), "transport response");
    assert_eq!(
        ledger_class(&ledger, "deadline-exhausted").await.as_deref(),
        Some("timeout")
    );
    assert_eq!(
        ledger_class(&ledger, "transport-exhausted")
            .await
            .as_deref(),
        Some("network-error")
    );
}
