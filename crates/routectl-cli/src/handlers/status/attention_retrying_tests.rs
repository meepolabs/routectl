//! `/status/attention` across a breaker whose cooldown lapses: the list is
//! driven through a real router whose circuit trips, lapses, and is then
//! settled by the next request, so each read sees the phase the router
//! itself reports.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use futures::stream::BoxStream;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent, Provider, Role,
    Usage,
};
use routectl_router::{CURRENT_CONFIG_VERSION, Config, ResolvedModel, Router};
use serde_json::Value;
use tower::ServiceExt;

use super::super::{DaemonMeta, StatusState, status_router};
use crate::commands::doctor::daemon_attention::{DaemonAttention, parse, render};
use crate::server::AppState;

const COOLDOWN: Duration = Duration::from_millis(100);
const PAST_COOLDOWN: Duration = Duration::from_millis(250);
/// Keeps two reads in different epoch milliseconds, so a date taken at one
/// cannot pass for the other.
const READ_GAP: Duration = Duration::from_millis(50);
const ROUTE_KEY: &str = "route_circuit_open:m";

/// Fails every request with a server error until `answers` is set, then
/// answers with a one-token reply. Never dials anything.
struct Switchable {
    answers: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl Provider for Switchable {
    fn id(&self) -> &'static str {
        "p"
    }
    fn normalize_request(&self, _: &ChatRequest) -> routectl_core::Result<Value> {
        Ok(Value::Null)
    }
    fn normalize_response(&self, _: Value) -> routectl_core::Result<ChatResponse> {
        Err(Error::normalize_response("p", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> routectl_core::Result<ChatResponse> {
        if !self.answers.load(Ordering::SeqCst) {
            return Err(Error::upstream("p", 500, "unused"));
        }
        Ok(ChatResponse {
            model: req.model,
            choices: vec![Choice {
                logprobs: None,
                index: 0,
                message: message("ok"),
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
            }],
            usage: Some(Usage {
                prompt_tokens: 3,
                completion_tokens: 1,
                total_tokens: 4,
                ..Default::default()
            }),
            ..Default::default()
        })
    }
    async fn stream(
        &self,
        _: ChatRequest,
    ) -> routectl_core::Result<BoxStream<'static, routectl_core::Result<ChatChunk>>> {
        Err(Error::upstream("p", 500, "unused"))
    }
}

fn message(text: &str) -> Message {
    Message {
        role: Role::User,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        max_tokens: Some(16),
        messages: vec![message("hi")].into(),
        ..Default::default()
    }
}

/// Model `m` on provider `p`, whose breaker trips on one failure and stays
/// open for [`COOLDOWN`]. Returns the switch that makes `p` answer.
fn breaker_router() -> (Router, Arc<AtomicBool>) {
    let config: Config = toml::from_str(&format!(
        "version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\n\n\
         [providers.p]\nformat = \"openai-chat\"\nbase_url = \"https://p.example.invalid/v1\"\n\
         credential = \"env://ATTENTION_RETRYING_TEST_KEY\"\nauth = \"bearer\"\n\
         circuit_failures = 1\ncircuit_cooldown_ms = {}\n",
        COOLDOWN.as_millis()
    ))
    .expect("fixture config parses");
    let answers = Arc::new(AtomicBool::new(false));
    let provider: Arc<dyn Provider> = Arc::new(Switchable {
        answers: Arc::clone(&answers),
    });
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        "m".to_string(),
        Arc::new(ResolvedModel::new("m", "p", provider, "u")),
    )]));
    (router, answers)
}

struct Rig {
    state: Arc<StatusState>,
    swap: Arc<ArcSwap<Router>>,
    answers: Arc<AtomicBool>,
}

impl Rig {
    fn new() -> Self {
        let (router, answers) = breaker_router();
        let swap = Arc::new(ArcSwap::from_pointee(router));
        let app = AppState::for_test(Arc::clone(&swap));
        let state = Arc::new(StatusState::from_app(&app, None, DaemonMeta::for_test()));
        Self {
            state,
            swap,
            answers,
        }
    }

    /// Sends one request; `Ok` when the provider answered.
    async fn dispatch(&self) -> bool {
        self.swap.load_full().complete(request()).await.is_ok()
    }

    async fn read(&self) -> Value {
        let resp = status_router()
            .with_state(Arc::clone(&self.state))
            .oneshot(
                Request::builder()
                    .uri("/status/attention")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).expect("json body");
        assert!(json["unavailable"].is_null(), "{json}");
        json
    }

    /// Trips the breaker and returns the read that lists it open.
    async fn tripped(&self) -> Value {
        assert!(!self.dispatch().await, "premise: the request fails");
        let open = self.read().await;
        let item = route_item(&open).unwrap_or_else(|| panic!("premise: listed open: {open:#}"));
        assert_eq!(item["state"], "active", "premise: {open:#}");
        open
    }
}

fn route_item(json: &Value) -> Option<&Value> {
    json["data"]["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|item| item["key"] == ROUTE_KEY)
}

fn now_ms() -> i64 {
    crate::local_time::unix_ms(time::OffsetDateTime::now_utc())
}

/// A circuit whose cooldown has lapsed with no request since is not
/// recovered: nothing has succeeded on the lane, so its item stays listed,
/// active and degraded, saying it retries, and it moves the verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lapsed_cooldown_without_a_success_stays_listed_not_recovered() {
    // Arrange
    let rig = Rig::new();
    rig.tripped().await;
    tokio::time::sleep(PAST_COOLDOWN).await;

    // Act
    let lapsed = rig.read().await;

    // Assert
    let item = route_item(&lapsed)
        .unwrap_or_else(|| panic!("a lapsed circuit stays on the list: {lapsed:#}"));
    assert_ne!(
        item["state"], "recovered",
        "no request has succeeded: {item:#}"
    );
    assert!(item["recovered_at_ms"].is_null(), "{item:#}");
    assert_eq!(item["state"], "active", "{item:#}");
    assert_eq!(item["severity"], "degraded", "{item:#}");
    assert!(
        item["cause"]
            .as_str()
            .expect("cause")
            .ends_with(", retrying on the next request"),
        "{item:#}"
    );
    let counts = &lapsed["data"]["counts"];
    assert_eq!(counts["degraded"], 1, "{lapsed:#}");
    assert_eq!(counts["recovered"], 0, "{lapsed:#}");
    assert_eq!(
        lapsed["data"]["verdict"]["severity"], "degraded",
        "{lapsed:#}"
    );
}

/// The item is recovered only once a request has succeeded on the lane (the
/// circuit closed), and its recovery dates from that success, not from the
/// earlier read that saw the cooldown lapse.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_item_recovers_from_the_first_read_after_a_success() {
    // Arrange
    let rig = Rig::new();
    rig.tripped().await;
    tokio::time::sleep(PAST_COOLDOWN).await;
    let _lapsed = rig.read().await;
    tokio::time::sleep(READ_GAP).await;
    rig.answers.store(true, Ordering::SeqCst);
    let before_success = now_ms();
    assert!(rig.dispatch().await, "premise: the probe succeeds");

    // Act
    let closed = rig.read().await;

    // Assert
    let item = route_item(&closed)
        .unwrap_or_else(|| panic!("a closed circuit is listed recovered: {closed:#}"));
    assert_eq!(item["state"], "recovered", "{item:#}");
    let recovered_at = item["recovered_at_ms"].as_i64().expect("recovered_at_ms");
    assert!(
        recovered_at >= before_success,
        "recovered at {recovered_at}, before the success at {before_success}: {item:#}"
    );
}

/// A probe that fails after the cooldown keeps one continuous item: the same
/// key, still dated from the first opening, with no recovered entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_probe_keeps_one_item_dated_from_the_first_opening() {
    // Arrange
    let rig = Rig::new();
    let open = rig.tripped().await;
    let first_since = route_item(&open).expect("listed")["since_ms"].clone();
    assert!(first_since.is_i64(), "premise: {open:#}");
    tokio::time::sleep(PAST_COOLDOWN).await;
    let _lapsed = rig.read().await;
    assert!(!rig.dispatch().await, "premise: the probe fails");

    // Act
    let reopened = rig.read().await;

    // Assert
    let item = route_item(&reopened).unwrap_or_else(|| panic!("listed: {reopened:#}"));
    assert_eq!(item["state"], "active", "{item:#}");
    assert_eq!(item["since_ms"], first_since, "{item:#}");
    assert_eq!(reopened["data"]["counts"]["recovered"], 0, "{reopened:#}");
}

/// Once a request succeeds, the recovered item and the line `routectl
/// doctor` prints for it say what the circuit was, never that it retries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recovered_item_and_its_doctor_line_never_say_retrying() {
    // Arrange
    let rig = Rig::new();
    rig.tripped().await;
    tokio::time::sleep(PAST_COOLDOWN).await;
    let lapsed = rig.read().await;
    rig.answers.store(true, Ordering::SeqCst);
    assert!(rig.dispatch().await, "premise: the probe succeeds");

    // Act
    let closed = rig.read().await;
    let body = serde_json::to_vec(&closed).expect("serializes");
    let parsed = parse(&body).expect("the served list reads");
    let lines = render(&DaemonAttention {
        address: "http://127.0.0.1:1/status/attention".to_string(),
        schema_version: parsed.schema_version,
        as_of: parsed.as_of,
        data: parsed.data,
        list: parsed.list,
    });

    // Assert
    let was = route_item(&lapsed).expect("premise: listed")["cause"].clone();
    assert!(
        was.as_str()
            .expect("cause")
            .ends_with(", retrying on the next request"),
        "premise: {lapsed:#}"
    );
    let item = route_item(&closed).unwrap_or_else(|| panic!("listed: {closed:#}"));
    assert_eq!(item["state"], "recovered", "{item:#}");
    assert_eq!(item["cause"], "Circuit open, for under 1 min", "{item:#}");
    let line = lines
        .iter()
        .find(|line| line.contains("route_circuit_open (recovered): m:"))
        .unwrap_or_else(|| panic!("no recovered route line: {lines:#?}"));
    assert_eq!(
        line,
        "  degraded route_circuit_open (recovered): m: Circuit open, for under 1 min"
    );
}
