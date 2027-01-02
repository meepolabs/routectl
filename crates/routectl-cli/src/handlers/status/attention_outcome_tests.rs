//! What the status surfaces say after a router attempt deadline versus a
//! transport failure, driven through a real router: the `/status/health`
//! row's stored outcome, and the provider fold `routectl doctor` prints from
//! the served `/status/attention` list. Both failures trip the breaker at the
//! same threshold.

use std::collections::BTreeMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use futures::stream::BoxStream;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider};
use routectl_router::{CURRENT_CONFIG_VERSION, Config, ResolvedModel, Router};
use serde_json::Value;
use tower::ServiceExt;

use super::super::{DaemonMeta, StatusState, status_router};
use crate::commands::doctor::daemon_attention::{DaemonAttention, parse, render};
use crate::server::AppState;

const DEADLINE_MS: u64 = 50;
const TRANSPORT_DEADLINE_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug)]
enum Failing {
    /// The call never returns, so the router's attempt deadline fires.
    Hangs,
    /// A status-0 transport failure, at once.
    RefusesConnection,
}

impl Failing {
    const fn deadline_ms(self) -> u64 {
        match self {
            Self::Hangs => DEADLINE_MS,
            Self::RefusesConnection => TRANSPORT_DEADLINE_MS,
        }
    }

    async fn fail<T>(self) -> routectl_core::Result<T> {
        match self {
            Self::Hangs => std::future::pending().await,
            Self::RefusesConnection => Err(Error::upstream("relay", 0, "connection refused")),
        }
    }
}

/// A provider that fails every call as `self.0` says; it never dials.
struct FailingProvider(Failing);

#[async_trait::async_trait]
impl Provider for FailingProvider {
    fn id(&self) -> &'static str {
        "failing"
    }
    fn normalize_request(&self, _: &ChatRequest) -> routectl_core::Result<Value> {
        Ok(Value::Null)
    }
    fn normalize_response(&self, _: Value) -> routectl_core::Result<ChatResponse> {
        Err(Error::normalize_response("failing", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> routectl_core::Result<ChatResponse> {
        self.0.fail().await
    }
    async fn stream(
        &self,
        _: ChatRequest,
    ) -> routectl_core::Result<BoxStream<'static, routectl_core::Result<ChatChunk>>> {
        self.0.fail().await
    }
}

/// Models `m-a` and `m-b` on provider entry `relay`, one attempt per
/// request, a breaker opening after `circuit_failures` failures.
fn router_over(how: Failing, circuit_failures: u32) -> Router {
    let config: Config = toml::from_str(&format!(
        "version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\n\n\
         [providers.relay]\nformat = \"openai-chat\"\nbase_url = \"https://relay.example.invalid/v1\"\n\
         credential = \"env://ATTENTION_OUTCOME_TEST_KEY\"\nauth = \"bearer\"\n\
         circuit_failures = {circuit_failures}\nrequest_timeout_ms = {}\n",
        how.deadline_ms()
    ))
    .expect("fixture config parses");
    let provider: Arc<dyn Provider> = Arc::new(FailingProvider(how));
    let models = ["m-a", "m-b"]
        .into_iter()
        .map(|nickname| {
            let model = ResolvedModel::new(nickname, "relay", Arc::clone(&provider), "u");
            (nickname.to_string(), Arc::new(model))
        })
        .collect::<BTreeMap<_, _>>();
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

/// Fails one request on each model, then serves the status routes over the
/// router.
async fn after_one_failure_each(router: Router) -> Arc<StatusState> {
    for model in ["m-a", "m-b"] {
        let failed = router.complete(request(model)).await;
        assert!(
            matches!(failed, Err(Error::Upstream { status: 0, .. })),
            "premise: {model} fails at status 0: {failed:?}"
        );
    }
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    Arc::new(StatusState::from_app(&app, None, DaemonMeta::for_test()))
}

async fn get(state: &Arc<StatusState>, uri: &str) -> Vec<u8> {
    let resp = status_router()
        .with_state(Arc::clone(state))
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

const ROWS: [(Failing, &str, &str); 2] = [
    (Failing::Hangs, "timeout", "timed out"),
    (
        Failing::RefusesConnection,
        "transport_error",
        "connection failed",
    ),
];

/// With the circuit still closed, each health row shows the stored outcome:
/// `timeout` after a router deadline, `transport_error` after a transport
/// failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_health_row_stores_timeout_for_a_deadline_and_transport_error_otherwise() {
    for (how, token, _) in ROWS {
        // Arrange
        let state = after_one_failure_each(router_over(how, 5)).await;

        // Act
        let body = get(&state, "/status/health").await;

        // Assert
        let json: Value = serde_json::from_slice(&body).expect("json body");
        let rows: Vec<(&str, &str, &str)> = json["data"]["targets"]
            .as_array()
            .expect("targets")
            .iter()
            .map(|t| {
                (
                    t["state_key"].as_str().unwrap_or("-"),
                    t["circuit"].as_str().unwrap_or("-"),
                    t["last_outcome"].as_str().unwrap_or("-"),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [("m-a", "closed", token), ("m-b", "closed", token)],
            "{how:?}"
        );
    }
}

/// With the breaker opening on the first failure, both routes fold into one
/// provider item, and the line `routectl doctor` prints for it names the
/// outcome in words: "timed out" after router deadlines, "connection failed"
/// after transport failures.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_doctor_fold_reads_timed_out_for_deadlines_and_connection_failed_otherwise() {
    for (how, token, words) in ROWS {
        // Arrange
        let state = after_one_failure_each(router_over(how, 1)).await;

        // Act
        let body = get(&state, "/status/attention").await;
        let parsed = parse(&body).expect("the served list reads");
        let lines = render(&DaemonAttention {
            address: "http://127.0.0.1:1/status/attention".to_string(),
            schema_version: parsed.schema_version,
            as_of: parsed.as_of,
            data: parsed.data,
            list: parsed.list,
        });

        // Assert
        let fold: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains("provider_failing"))
            .collect();
        let expected_prefix = format!(
            "  degraded provider_failing: relay: Circuit open on 2 routes, last outcome {words}, for "
        );
        assert!(
            fold.len() == 1 && fold[0].starts_with(&expected_prefix),
            "{how:?}: {lines:#?}"
        );
        assert!(
            lines.contains(&format!(
                "      raw: breaker_open (last_outcome={token}, routes=2)"
            )),
            "{how:?}: {lines:#?}"
        );
    }
}
