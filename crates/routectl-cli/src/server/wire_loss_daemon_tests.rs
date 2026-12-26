//! A member lost from the egress body on each FIDELITY lane, end to end: a
//! real daemon, real HTTP into its ingress, a real egress against a mock
//! upstream, and the router's wire-tap drop seam removing one member from
//! the body the egress deposited. The live check must count the loss on
//! `rc_wire_loss_total{lane,missing}` and the health panel must name it by
//! path.
//!
//! In-crate because the router-injection seam is `cfg(test)` only; the Bedrock
//! lane needs it to aim a real provider at the mock origin.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use routectl_auth::{MemoryStore, SecretStore};
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
};
use routectl_router::{
    AliasValue, CURRENT_CONFIG_VERSION, Config, ModelEntry, ProviderEntry, ResolvedModel,
    RetryPolicy, Router, parse_config,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::test_support::isolate_usage_db;

pub(super) const ALIAS: &str = "a";
const NICKNAME: &str = "m";
const PROVIDER: &str = "p";
const UPSTREAM: &str = "upstream";
const BEDROCK_MODEL_ID: &str = "us.anthropic.claude-sonnet-4-5";
const REGION: &str = "us-east-1";

/// One FIDELITY lane: the member its tap drops and what the client sends.
#[derive(Clone, Copy, Debug)]
enum FidelityLane {
    AnthropicApi,
    BedrockInvoke,
    OpenaiCompat,
    OpenaiResponses,
}

impl FidelityLane {
    const fn label(self) -> &'static str {
        match self {
            Self::AnthropicApi => "anthropic->anthropic-api",
            Self::BedrockInvoke => "anthropic->bedrock-invoke",
            Self::OpenaiCompat => "chat->openai-compat",
            Self::OpenaiResponses => "responses->openai-responses",
        }
    }

    /// The member the egress body loses, as the tap removes it and as the
    /// check names it.
    const fn dropped(self) -> &'static str {
        match self {
            Self::AnthropicApi | Self::BedrockInvoke => "/max_tokens",
            Self::OpenaiCompat => "/temperature",
            Self::OpenaiResponses => "/max_output_tokens",
        }
    }

    const fn route(self) -> &'static str {
        match self {
            Self::AnthropicApi | Self::BedrockInvoke => "/v1/messages",
            Self::OpenaiCompat => "/v1/chat/completions",
            Self::OpenaiResponses => "/v1/responses",
        }
    }

    fn request_body(self) -> Value {
        match self {
            Self::AnthropicApi | Self::BedrockInvoke => json!({
                "model": ALIAS, "max_tokens": 16,
                "messages": [{"role": "user", "content": "hi"}]
            }),
            Self::OpenaiCompat => json!({
                "model": ALIAS, "temperature": 0.5,
                "messages": [{"role": "user", "content": "hi"}]
            }),
            Self::OpenaiResponses => json!({
                "model": ALIAS, "max_output_tokens": 16,
                "input": [{"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": "hi"}]}]
            }),
        }
    }

    fn upstream_answer(self) -> ResponseTemplate {
        match self {
            Self::AnthropicApi | Self::BedrockInvoke => {
                ResponseTemplate::new(200).set_body_json(json!({
                    "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
                    "content": [{"type": "text", "text": "ok"}],
                    "stop_reason": "end_turn", "stop_sequence": null,
                    "usage": {"input_tokens": 3, "output_tokens": 1}
                }))
            }
            Self::OpenaiCompat => ResponseTemplate::new(200).set_body_json(json!({
                "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
                "model": UPSTREAM, "system_fingerprint": null,
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
            })),
            Self::OpenaiResponses => ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(responses_stream()),
        }
    }
}

/// The Responses egress reads every answer as a stream, so the upstream
/// answers with one: created, the output text, completed.
pub(super) fn responses_stream() -> String {
    let done = json!({
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": "completed", "model": UPSTREAM,
        "output": [{"type": "message", "id": "m1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
        "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
    });
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let frames = [
        (
            "response.created",
            json!({"type": "response.created", "response": created}),
        ),
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": {"type": "message", "id": "m1", "role": "assistant",
                            "status": "completed", "content": []}}),
        ),
        (
            "response.content_part.added",
            json!({"type": "response.content_part.added", "output_index": 0,
                   "content_index": 0,
                   "part": {"type": "output_text", "text": "", "annotations": []}}),
        ),
        (
            "response.output_text.delta",
            json!({"type": "response.output_text.delta", "output_index": 0,
                   "content_index": 0, "delta": "ok"}),
        ),
        (
            "response.completed",
            json!({"type": "response.completed", "response": done}),
        ),
    ];
    frames
        .iter()
        .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
        .collect()
}

fn single_target_config(provider: ProviderEntry) -> Config {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), provider)]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(PROVIDER, UPSTREAM))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    }
}

fn bearer_key() -> String {
    ["wire", "loss", "test", "key"].join("-")
}

pub(super) fn bedrock_config() -> Config {
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [providers.{PROVIDER}]\n\
         format = \"bedrock-invoke\"\n\
         cloud = {{ name = \"aws\", region = \"{REGION}\" }}\n\
         credential = \"{key_ref}\"\n\
         auth = \"bearer\"\n\n\
         [models.{NICKNAME}]\n\
         provider = \"{PROVIDER}\"\n\
         upstream = \"{BEDROCK_MODEL_ID}\"\n\n\
         [aliases]\n\
         {ALIAS} = \"{NICKNAME}\"\n\n\
         [retry]\n\
         max_attempts = 1\n",
        key_ref = crate::test_secret::file_ref(&bearer_key()),
    );
    parse_config(&text).expect("valid bedrock test config")
}

pub(super) async fn bedrock_router(config: Arc<Config>, origin: &str) -> Router {
    let creds = BedrockCreds::BearerKey { key: bearer_key() };
    let cfg = BedrockConfig {
        id: format!("bedrock:{PROVIDER}"),
        region: REGION.into(),
        model_id: BEDROCK_MODEL_ID.into(),
        api_shape: BedrockApiShape::Invoke,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, REGION)
        .await
        .expect("bearer creds resolve");
    let provider = BedrockProvider::new(cfg, resolved)
        .expect("canonical region")
        .with_runtime_origin_for_tests(origin);
    let mut router = Router::new(config);
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(provider),
            BEDROCK_MODEL_ID,
        )),
    )]));
    router
}

/// The lane's config and router, aimed at `origin`, before the drop seam.
async fn lane_router(lane: FidelityLane, origin: &str) -> (Config, Router) {
    let key = crate::test_secret::file_ref("k");
    let provider = match lane {
        FidelityLane::BedrockInvoke => {
            let config = bedrock_config();
            let router = bedrock_router(Arc::new(config.clone()), origin).await;
            return (config, router);
        }
        FidelityLane::AnthropicApi => ProviderEntry::anthropic_api(key).with_base_url(origin),
        FidelityLane::OpenaiCompat => ProviderEntry::openai_compat(origin, key),
        FidelityLane::OpenaiResponses => ProviderEntry::openai_responses(key)
            .with_openai_responses_auth_kind(routectl_providers::openai_responses::AuthKind::ApiKey)
            .with_openai_responses_base_url(origin),
    };
    let config = single_target_config(provider);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let router = super::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config.clone()),
        secrets,
        cookies.path().join("chatgpt.json"),
        false,
    )
    .await
    .expect("build router");
    (config, router)
}

/// A running daemon serving an injected router, torn down by
/// [`Daemon::shutdown`].
pub(super) struct Daemon {
    pub(super) base_url: String,
    /// The daemon's own isolated usage ledger.
    pub(super) usage_db: std::path::PathBuf,
    handle: tokio::task::JoinHandle<()>,
    _usage_dir: tempfile::TempDir,
}

impl Daemon {
    pub(super) async fn spawn(config: Config, router: Router) -> Self {
        Self::spawn_at(config, router, None).await
    }

    /// [`Self::spawn`] with an on-disk config path, which the served doctor
    /// needs to build its report.
    pub(super) async fn spawn_at(
        mut config: Config,
        router: Router,
        config_path: Option<std::path::PathBuf>,
    ) -> Self {
        let usage_dir = isolate_usage_db(&mut config);
        let usage_db = config.usage.db_path.clone();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let base_url = format!("http://{}", listener.local_addr().expect("read addr"));
        let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        let handle = tokio::spawn(async move {
            super::serve::serve_on_listener_with_injected_router(
                Arc::new(config),
                listener,
                config_path,
                Some(secrets),
                super::serve::DaemonTestSeams {
                    injected_router: Some(router),
                    ..Default::default()
                },
            )
            .await
            .expect("the daemon serves");
        });
        let daemon = Self {
            base_url,
            usage_db,
            handle,
            _usage_dir: usage_dir,
        };
        daemon.await_health().await;
        daemon
    }

    async fn await_health(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if reqwest::get(format!("{}/health", self.base_url))
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the daemon never answered /health"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn send(&self, lane: FidelityLane) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("{}{}", self.base_url, lane.route()))
            .header("anthropic-version", "2023-06-01")
            .json(&lane.request_body())
            .send()
            .await
            .expect("the daemon answers")
    }

    async fn wire_check_rows(&self) -> Value {
        let resp = reqwest::get(format!("{}/status/health", self.base_url))
            .await
            .expect("GET /status/health");
        assert!(resp.status().is_success(), "GET /status/health failed");
        let body: Value = resp.json().await.expect("health panel json");
        body["data"]["wire_check"].clone()
    }

    pub(super) async fn shutdown(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// Run one request on `lane` through a daemon whose taps drop the lane's
/// member, and return the health panel's wire-check rows afterwards.
async fn rows_after_a_dropped_member(lane: FidelityLane) -> Value {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(lane.upstream_answer())
        .mount(&upstream)
        .await;
    let (config, router) = lane_router(lane, &upstream.uri()).await;
    let daemon = Daemon::spawn(config, router.with_wire_tap_drop_for_tests(lane.dropped())).await;

    let resp = daemon.send(lane).await;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    assert!(status.is_success(), "{lane:?}: {status} {body}");
    let received = upstream.received_requests().await.expect("recording");
    let sent: Value = serde_json::from_slice(&received[0].body).expect("upstream body json");
    assert!(
        sent.pointer(lane.dropped()).is_some(),
        "{lane:?}: the seam drops only from the deposit, the wire still carries it: {sent}"
    );
    let rows = daemon.wire_check_rows().await;
    daemon.shutdown().await;
    rows
}

/// Assert `rows` count exactly one `missing` loss on `lane` and name it by
/// the dropped path on the request leg.
fn assert_counted_and_named(lane: FidelityLane, rows: &Value) {
    let loss: Vec<(&str, &str, u64)> = rows["loss"]
        .as_array()
        .expect("loss rows")
        .iter()
        .map(|r| {
            (
                r["lane"].as_str().unwrap_or_default(),
                r["path_class"].as_str().unwrap_or_default(),
                r["count"].as_u64().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(loss, [(lane.label(), "missing", 1)], "{lane:?}: {rows}");
    let named: Vec<(&str, &str, &str, &str)> = rows["loss_findings"]
        .as_array()
        .expect("loss finding rows")
        .iter()
        .map(|r| {
            (
                r["lane"].as_str().unwrap_or_default(),
                r["leg"].as_str().unwrap_or_default(),
                r["path"].as_str().unwrap_or_default(),
                r["path_class"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        named,
        [(lane.label(), "request", lane.dropped(), "missing")],
        "{lane:?}: {rows}"
    );
}

async fn a_lost_member_is_counted_and_named(lane: FidelityLane) {
    let rows = rows_after_a_dropped_member(lane).await;

    assert_counted_and_named(lane, &rows);
}

#[tokio::test]
async fn a_member_lost_on_anthropic_to_anthropic_api_is_counted_and_named_by_path() {
    a_lost_member_is_counted_and_named(FidelityLane::AnthropicApi).await;
}

#[tokio::test]
async fn a_member_lost_on_anthropic_to_bedrock_invoke_is_counted_and_named_by_path() {
    a_lost_member_is_counted_and_named(FidelityLane::BedrockInvoke).await;
}

#[tokio::test]
async fn a_member_lost_on_chat_to_openai_compat_is_counted_and_named_by_path() {
    a_lost_member_is_counted_and_named(FidelityLane::OpenaiCompat).await;
}

#[tokio::test]
async fn a_member_lost_on_responses_to_openai_responses_is_counted_and_named_by_path() {
    a_lost_member_is_counted_and_named(FidelityLane::OpenaiResponses).await;
}

/// A Chat output limit on its way to a real openai-compat egress, and what the
/// live check reports missing from the body that left.
mod chat_limit {
    use super::*;

    use futures::stream::BoxStream;
    use routectl_core::wire_check::Leg;
    use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Provider, Result};
    use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
    use routectl_usage::{BatchCommit, CHANNEL_CAPACITY, CapabilityEvent, UsageWriter};

    use super::super::capability_rebuild::{WarmOutcome, warm_capability_registry_from_ledger};
    use super::super::ledger_reader::epoch_ms_now;
    use super::super::test_support::drain_usage_writer_strict;

    const LIMIT_NAMES: [&str; 2] = ["max_tokens", "max_completion_tokens"];
    const MINIMUM: u64 = 16;
    const LEARNED_MAXIMUM: u64 = 8_000;
    /// An upstream whose body spells the limit `max_completion_tokens`.
    const MODERN_UPSTREAM: &str = "gpt-5";

    /// Where the config places the provider: a start restores nothing learned
    /// about a server on this machine, which is where the mock listens.
    const CONFIGURED_BASE: &str = "https://chat.example.test/v1";

    /// The real egress, whose recorded body of a served request has lost the
    /// output limit. The bytes sent and the edits declared are its own.
    struct LosesTheLimit(OpenAiCompatProvider);

    #[async_trait::async_trait]
    impl Provider for LosesTheLimit {
        fn id(&self) -> &str {
            self.0.id()
        }
        fn normalize_request(&self, req: &ChatRequest) -> Result<Value> {
            self.0.normalize_request(req)
        }
        fn normalize_response(&self, raw: Value) -> Result<ChatResponse> {
            self.0.normalize_response(raw)
        }
        async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
            let tap = req.routectl_internal.wire_tap.clone().expect("a tap");
            let served = self.0.complete(req).await?;
            let recorded = tap.take_request();
            let mut body: Value =
                serde_json::from_slice(recorded.request().expect("a body")).expect("JSON");
            let members = body.as_object_mut().expect("an object");
            let removed = LIMIT_NAMES.map(|name| members.remove(name));
            assert!(removed.iter().any(Option::is_some), "the limit was sent");
            tap.deposit(serde_json::to_vec(&body).expect("serialize").into());
            for edit in recorded.edits(Leg::Request) {
                tap.declare(edit.clone());
            }
            Ok(served)
        }
        async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            self.0.stream(req).await
        }
    }

    fn limit_of(body: &Value) -> Option<u64> {
        LIMIT_NAMES.iter().find_map(|name| body[*name].as_u64())
    }

    /// Refuses a limit below [`MINIMUM`], naming it.
    async fn upstream_with_a_minimum() -> MockServer {
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                let Some(sent) = limit_of(&body).filter(|sent| *sent < MINIMUM) else {
                    return FidelityLane::OpenaiCompat.upstream_answer();
                };
                let message = format!(
                    "Invalid 'max_tokens': integer below minimum value. Expected a value >= \
                     {MINIMUM}, but got {sent} instead."
                );
                ResponseTemplate::new(400).set_body_json(json!({"error": {
                    "message": message, "type": "invalid_request_error", "param": null,
                    "code": null}}))
            })
            .mount(&upstream)
            .await;
        upstream
    }

    /// Have `router` start knowing [`LEARNED_MAXIMUM`] for `upstream_model`,
    /// read from a ledger as a start reads it.
    async fn learn_the_maximum(router: &Router, upstream_model: &str) {
        let dir = tempfile::tempdir().expect("ledger scratch");
        let db = dir.path().join("usage.db");
        drop(routectl_usage::open(db.clone()).expect("create the ledger"));
        let (usage, writer) = UsageWriter::start(db.clone(), CHANNEL_CAPACITY, 0);
        let catalog = i64::from(router.catalog_version());
        let overlay = i64::try_from(router.overlay_revision()).expect("a small revision");
        let ts = epoch_ms_now();
        let learned = CapabilityEvent {
            ts,
            lane_key: format!("{PROVIDER}#{upstream_model}"),
            capability: format!("{}{}max_tokens", "fie", "ld:"),
            verdict: "broken".to_string(),
            phase: "f1".to_string(),
            source: "live".to_string(),
            tier: "self-identifying".to_string(),
            evidence_class: None,
            upstream_token: Some(format!("ceiling:{LEARNED_MAXIMUM}")),
            catalog_version: catalog,
            overlay_revision: overlay,
            provider_kind: Some("openai-compat".to_string()),
            vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
        };
        let events = vec![CapabilityEvent::tombstone(ts, catalog, overlay), learned];
        let (committed, warmed) = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    (
                        usage.commit_capability_events_blocking(events, 1),
                        warm_capability_registry_from_ledger(&db, router, &usage).outcome,
                    )
                })
                .join()
                .expect("ledger thread")
        });
        assert_eq!(committed, BatchCommit::Committed { rows: 2 }, "premise");
        assert_eq!(warmed, WarmOutcome::Replayed, "premise");
        drop(usage);
        drain_usage_writer_strict(writer).await;
    }

    /// Serve a Chat request carrying `limits` twice on `upstream_model`, and
    /// return the limits sent upstream and the paths reported lost. The daemon
    /// knows [`LEARNED_MAXIMUM`] from its start.
    async fn lost_paths(
        upstream_model: &str,
        limits: &Value,
        is_lost: bool,
    ) -> (Vec<Option<u64>>, Vec<String>) {
        let upstream = upstream_with_a_minimum().await;
        let entry =
            ProviderEntry::openai_compat(CONFIGURED_BASE, crate::test_secret::file_ref("k"));
        let mut config = single_target_config(entry);
        config.models.insert(
            NICKNAME.to_string(),
            ModelEntry::new(PROVIDER, upstream_model),
        );
        let egress =
            OpenAiCompatProvider::new(OpenAiCompatConfig::new(PROVIDER, upstream.uri(), "k"));
        let provider: Arc<dyn Provider> = if is_lost {
            Arc::new(LosesTheLimit(egress))
        } else {
            Arc::new(egress)
        };
        let mut router = Router::new(Arc::new(config.clone()));
        router.install_resolved_models(BTreeMap::from([(
            NICKNAME.to_string(),
            Arc::new(ResolvedModel::new(
                NICKNAME,
                PROVIDER,
                provider,
                upstream_model,
            )),
        )]));
        learn_the_maximum(&router, upstream_model).await;
        let daemon = Daemon::spawn(config, router).await;
        let mut body = json!({"model": ALIAS, "messages": [{"role": "user", "content": "hi"}]});
        body.as_object_mut()
            .expect("an object")
            .extend(limits.as_object().expect("an object").clone());
        for _ in 0..2 {
            let reply = reqwest::Client::new()
                .post(format!("{}/v1/chat/completions", daemon.base_url))
                .json(&body)
                .send()
                .await
                .expect("the daemon answers");
            assert!(
                reply.status().is_success(),
                "{limits}: {:?}",
                reply.text().await
            );
        }
        let rows = daemon.wire_check_rows().await;
        daemon.shutdown().await;
        let sent = upstream
            .received_requests()
            .await
            .expect("recording")
            .iter()
            .map(|request| limit_of(&serde_json::from_slice(&request.body).expect("JSON")))
            .collect();
        let mut lost: Vec<String> = rows["loss_findings"]
            .as_array()
            .expect("loss finding rows")
            .iter()
            .map(|row| row["path"].as_str().expect("a path").to_string())
            .collect();
        lost.sort_unstable();
        lost.dedup();
        (sent, lost)
    }

    /// A second limit name dropped beside a null is an edit routectl made on
    /// purpose, whatever it held, so only the null itself is reported; a limit that was raised,
    /// lowered or merely renamed and then vanished is reported under the name
    /// the client used. Each lost row's twin, its limit in place, reports
    /// nothing.
    #[tokio::test]
    async fn only_a_limit_the_client_set_and_no_body_carries_is_reported_lost() {
        /// Name, limit members, limits sent, the path lost with the limit.
        type Row = (&'static str, Value, Vec<Option<u64>>, &'static str);
        let rows: [Row; 6] = [
            (
                "raised",
                json!({"max_tokens": 1}),
                vec![Some(1), Some(16), Some(1), Some(16)],
                "/max_tokens",
            ),
            (
                "raised, other name",
                json!({"max_completion_tokens": 1}),
                vec![Some(1), Some(16), Some(1), Some(16)],
                "/max_completion_tokens",
            ),
            (
                "lowered",
                json!({"max_tokens": 100_000}),
                vec![Some(8_000), Some(8_000)],
                "/max_tokens",
            ),
            (
                "lowered, other name",
                json!({"max_completion_tokens": 100_000}),
                vec![Some(8_000), Some(8_000)],
                "/max_completion_tokens",
            ),
            (
                "unchanged",
                json!({"max_tokens": 32}),
                vec![Some(32), Some(32)],
                "/max_tokens",
            ),
            (
                "both names",
                json!({"max_tokens": 32, "max_completion_tokens": 32}),
                vec![Some(32), Some(32)],
                "/max_tokens",
            ),
        ];
        for upstream_model in [UPSTREAM, MODERN_UPSTREAM] {
            for other in [json!(16), json!(null)] {
                let name = format!("null beside {other} on {upstream_model}");
                let limits = json!({"max_tokens": null, "max_completion_tokens": other});

                let (sent, lost) = lost_paths(upstream_model, &limits, false).await;

                assert_eq!(sent, [None, None], "{name}");
                assert_eq!(lost, ["/max_tokens"], "{name}");
            }
            for (name, limits, expected_sent, path) in &rows {
                for is_lost in [true, false] {
                    let name = format!("{name} on {upstream_model}, lost {is_lost}");

                    let (sent, lost) = lost_paths(upstream_model, limits, is_lost).await;

                    assert_eq!(&sent, expected_sent, "{name}");
                    let expected: &[&str] = if is_lost { &[*path] } else { &[] };
                    assert_eq!(lost, expected, "{name}");
                }
            }
        }
    }
}
