//! Usage figures from the request to the reader: requests through
//! `ingress_handle` against a loopback upstream, written by the usage writer
//! and read back through the grouped query.

use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use routectl_router::{Config, ProviderRuntimePolicy};
use routectl_usage::{
    CHANNEL_CAPACITY, GroupDim, QuerySpec, RowCost, UsageDb, UsageHandle, UsageWriter,
    open_readonly,
};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ingress_handle;
use super::opening_rig::{build, compat_provider, config, session_headers};
use crate::ingress::openai::OpenAiIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;

const PROBE: &str = "probe";
const LANDING_BUDGET: Duration = Duration::from_secs(10);

/// A daemon state over `config` with a persisting ledger.
struct Rig {
    state: Arc<AppState>,
    usage: UsageHandle,
    /// Held so the writer keeps running; behind a lock only so futures
    /// borrowing the rig stay `Send`.
    _writer: parking_lot::Mutex<UsageWriter>,
    dir: tempfile::TempDir,
}

impl Rig {
    async fn new(config: Config) -> Self {
        let dir = tempfile::tempdir().expect("ledger dir");
        let (usage, writer) = UsageWriter::start(dir.path().join("usage.db"), CHANNEL_CAPACITY, 0);
        let router = Arc::new(ArcSwap::from_pointee(build(config).await));
        Self {
            state: AppState::for_test_with_usage(router, usage.clone()),
            usage,
            _writer: parking_lot::Mutex::new(writer),
            dir,
        }
    }

    async fn respond(&self, request_id: &str) -> axum::response::Response {
        let body = json!({"model": "a", "messages": [{"role": "user", "content": "q"}]});
        ingress_handle(
            Arc::clone(&self.state),
            session_headers(None),
            Some(RequestId(request_id.to_string())),
            Ok(Bytes::from(body.to_string())),
            OpenAiIngress,
        )
        .await
    }

    async fn send(&self, request_id: &str) {
        let resp = self.respond(request_id).await;
        to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body drains");
    }

    /// The ledger once `rows` rows have landed.
    async fn ledger(&self, rows: u64) -> UsageDb {
        let deadline = Instant::now() + LANDING_BUDGET;
        while self.usage.counters().persisted() < rows {
            assert!(Instant::now() < deadline, "{rows} rows never landed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        open_readonly(self.dir.path().join("usage.db")).expect("open ledger")
    }
}

/// How one target of the chain behaves.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Serves,
    /// Fails its first call and serves the next.
    FailsOnce,
    Fails,
    /// Over its request limit when the probe arrives, so never dialed by it.
    Gated,
    /// A context window no request fits, so dropped before the walk.
    TooSmall,
    /// Accepts the call and answers long after the client has gone.
    Hangs,
}

#[derive(Clone, Copy)]
enum Client {
    Reads,
    /// Leaves with the response built and unread.
    DropsBody,
    /// Leaves while the last target is being dialed.
    LeavesMidDispatch,
}

/// What the ledger recorded of the probe, and what the query counts for it.
#[derive(Debug, PartialEq)]
struct Recorded {
    outcome: String,
    provider: String,
    attempts: i64,
    fallback_count: i64,
    fallback_served: i64,
}

fn served(last: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64, "model": last,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}}))
}

async fn mount(upstream: &MockServer, name: &str, target: Target) {
    let on = |template: ResponseTemplate| {
        Mock::given(method("POST"))
            .and(path(format!("/{name}/v1/chat/completions")))
            .respond_with(template)
    };
    let failed = || ResponseTemplate::new(503);
    match target {
        Target::Fails => on(failed()).mount(upstream).await,
        Target::Hangs => {
            on(served(name).set_delay(Duration::from_mins(1)))
                .mount(upstream)
                .await;
        }
        Target::FailsOnce => {
            on(failed()).up_to_n_times(1).mount(upstream).await;
            on(served(name)).mount(upstream).await;
        }
        Target::Serves | Target::Gated | Target::TooSmall => {
            on(served(name)).mount(upstream).await;
        }
    }
}

const NAMES: [&str; 3] = ["p0", "p1", "p2"];
const MODELS: [&str; 3] = ["m0", "m1", "m2"];

fn chain_config(base: &str, targets: &[Target]) -> Config {
    let providers = targets
        .iter()
        .zip(NAMES)
        .map(|(target, name)| {
            let mut runtime = ProviderRuntimePolicy::default();
            runtime.rpm_limit = (*target == Target::Gated).then_some(1);
            let entry = compat_provider(base, &format!("/{name}")).with_runtime(runtime);
            (name, entry)
        })
        .collect();
    let models: Vec<_> = (0..targets.len())
        .map(|i| (MODELS[i], NAMES[i], "upstream"))
        .collect();
    let mut config = config(providers, &models, &[("a", &MODELS[..targets.len()])]);
    for (target, model) in targets.iter().zip(MODELS) {
        if *target == Target::TooSmall {
            config.models.get_mut(model).expect("model").context_window = Some(1);
        }
    }
    config.window_gate.enabled = true;
    config.retry.max_attempts = if targets.contains(&Target::FailsOnce) {
        2
    } else {
        1
    };
    config.retry.initial_backoff_ms = 1;
    config
}

async fn probe(targets: &[Target], client: Client) -> Recorded {
    let upstream = MockServer::start().await;
    for (target, name) in targets.iter().zip(NAMES) {
        mount(&upstream, name, *target).await;
    }
    let rig = Rig::new(chain_config(&upstream.uri(), targets)).await;
    // Each priming request spends the one token of the next gated target.
    let gated = targets.iter().filter(|t| **t == Target::Gated).count();
    for i in 0..gated {
        rig.send(&format!("prime-{i}")).await;
    }
    match client {
        Client::Reads => rig.send(PROBE).await,
        Client::DropsBody => drop(rig.respond(PROBE).await),
        Client::LeavesMidDispatch => {
            let last = format!("/{}/v1/chat/completions", NAMES[targets.len() - 1]);
            tokio::select! {
                _ = rig.respond(PROBE) => panic!("the last target answered"),
                () = dialed(&upstream, &last) => {}
            }
        }
    }
    let mut db = rig.ledger(gated as u64 + 1).await;
    recorded(&mut db)
}

async fn dialed(upstream: &MockServer, wanted: &str) {
    let deadline = Instant::now() + LANDING_BUDGET;
    loop {
        let requests = upstream.received_requests().await.expect("recording");
        if requests.iter().any(|r| r.url.path() == wanted) {
            return;
        }
        assert!(Instant::now() < deadline, "{wanted} was never dialed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn recorded(db: &mut UsageDb) -> Recorded {
    let (outcome, provider, model, attempts, fallback_count) = db
        .conn()
        .query_row(
            "SELECT outcome, provider, model, attempt_count, fallback_count \
             FROM requests WHERE request_id = ?1",
            [PROBE],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, String>(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            },
        )
        .expect("the probe row");
    let spec = QuerySpec {
        from_ms: 0,
        to_ms: i64::MAX,
        group_by: GroupDim::Model,
        alias_filter: None,
        provider_filter: None,
        model_filter: Some(model),
        bucket: None,
        entry_accounts: Default::default(),
    };
    let result = routectl_usage::query(
        db,
        &spec,
        |_| RowCost::Unpriced(Vec::new()),
        Instant::now() + Duration::from_mins(1),
    )
    .expect("query");
    assert_eq!(result.totals.requests, 1, "only the probe ended there");
    Recorded {
        outcome,
        provider,
        attempts,
        fallback_count,
        fallback_served: result.totals.fallback_served,
    }
}

/// `fallback_count` is the position of the last target reached in the chain
/// the walk was given, and the query counts a request that succeeded past the
/// first. The position is not a number of dials or of failures: a gated
/// target is passed without a dial and still moves it, a target dropped before
/// the walk does not, and a request abandoned mid-dispatch records 0 beside
/// its second target.
#[tokio::test]
async fn only_a_success_past_the_first_position_counts_as_served_by_fallback() {
    use Client::{DropsBody, LeavesMidDispatch, Reads};
    use Target::{Fails, FailsOnce, Gated, Hangs, Serves, TooSmall};
    type Row = (
        &'static str,
        &'static [Target],
        Client,
        (&'static str, &'static str, i64, i64, i64),
    );
    // Expected: outcome, provider, attempt_count, fallback_count, fallback_served.
    let rows: [Row; 9] = [
        (
            "first target serves",
            &[Serves, Serves],
            Reads,
            ("ok", "p0", 1, 0, 0),
        ),
        (
            "same target retried",
            &[FailsOnce, Serves],
            Reads,
            ("ok", "p0", 2, 0, 0),
        ),
        (
            "second serves",
            &[Fails, Serves],
            Reads,
            ("ok", "p1", 2, 1, 1),
        ),
        (
            "two gated, third serves",
            &[Gated, Gated, Serves],
            Reads,
            ("ok", "p2", 1, 2, 1),
        ),
        (
            "first dropped by its window",
            &[TooSmall, Serves],
            Reads,
            ("ok", "p1", 1, 0, 0),
        ),
        (
            "both fail",
            &[Fails, Fails],
            Reads,
            ("upstream_error", "p1", 2, 1, 0),
        ),
        (
            "unread second answer",
            &[Fails, Serves],
            DropsBody,
            ("client_disconnect", "p1", 2, 1, 0),
        ),
        (
            "unread first answer",
            &[Serves, Serves],
            DropsBody,
            ("client_disconnect", "p0", 1, 0, 0),
        ),
        (
            "left during the second dial",
            &[Fails, Hangs],
            LeavesMidDispatch,
            ("cancelled", "p1", 0, 0, 0),
        ),
    ];
    for (name, targets, client, expected) in rows {
        let got = probe(targets, client).await;

        let (outcome, provider, attempts, fallback_count, fallback_served) = expected;
        assert_eq!(
            got,
            Recorded {
                outcome: outcome.to_string(),
                provider: provider.to_string(),
                attempts,
                fallback_count,
                fallback_served,
            },
            "{name}"
        );
    }
}
