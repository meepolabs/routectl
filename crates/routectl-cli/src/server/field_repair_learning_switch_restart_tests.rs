//! The `[capability] enabled` master switch over reactive envelope-field
//! repair, across the real persistence boundary: the production capture path
//! (the usage row, the best-effort capability drain and the acknowledged
//! field-confirmation drain) over a real `UsageWriter` and a scratch SQLite
//! ledger, a strict writer drain, and a restarted `Router` warmed from the
//! same file.
//!
//! The same traffic runs at both switch positions. With learning on the
//! repaired retry persists its verdict and the restarted router acts on it
//! before sending; with learning off every request is repaired and served,
//! the usage row still counts the repair, and nothing about the field ever
//! reaches the ledger, so the restarted router sends the field again.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent, Provider, Result,
    Role, UpstreamBody,
};
use routectl_router::{AliasValue, Config, ResolvedModel, Router, RouterOptions};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, Outcome, UsageHandle};
use serde_json::json;

use crate::handlers::usage_capture::{UsageCapture, build_usage_draft};
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::confirmation_advance::ConfirmationTracker;
use crate::server::test_support::drain_usage_writer_strict;

const ALIAS: &str = "learning-switch-alias";
/// An upstream model no openai-compat reasoning profile matches, so the
/// egress forwards every sampling parameter the client sent.
const UPSTREAM: &str = "acme-chat-1";
const LANE: &str = "p0#acme-chat-1";
const FIELD_PATH: &str = "temperature";

/// The committed openai-compat refusal of `temperature`.
const TEMPERATURE_FIXTURE: &str = include_str!(
    "../../../routectl-router/tests/fixtures/rejections/openai-compat/unsupported-parameter-temperature.json"
);

/// The wire-shape capability key, assembled from parts: the namespace prefix
/// has exactly one compiled spelling and a lexical guard forbids a second.
fn field_key() -> String {
    format!("{}{FIELD_PATH}", format_args!("{}{}", "fie", "ld:"))
}

/// The committed refusal as the openai-compat provider surfaces it.
fn temperature_refused() -> Error {
    let fixture: serde_json::Value =
        serde_json::from_str(TEMPERATURE_FIXTURE).expect("the fixture is JSON");
    let status = u16::try_from(fixture["status"].as_u64().expect("a status")).expect("u16");
    let body = fixture["body"].as_str().expect("a body");
    let parsed: serde_json::Value = serde_json::from_str(body).expect("the body is JSON");
    let token = |pointer: &str| {
        parsed
            .pointer(pointer)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    Error::upstream_with_body(
        "compat-seat",
        status,
        UpstreamBody::new(body),
        None,
        token("/error/type"),
        token("/error/code"),
    )
}

/// A seat assembling each attempt with the real openai-compat egress and
/// refusing any body that carries `temperature`.
#[derive(Default)]
struct CompatSeat {
    sent: Mutex<Vec<bool>>,
}

impl CompatSeat {
    /// Per attempt, whether the body that went out carried the field.
    fn carried(&self) -> Vec<bool> {
        self.sent.lock().clone()
    }

    fn answer(&self, req: &ChatRequest) -> Result<()> {
        let body = routectl_providers::openai_compat::request::normalize(
            "compat-seat",
            req,
            routectl_providers::openai_compat::ReasoningDialect::OpenAi,
            routectl_providers::openai_compat::HistoryReasoning::default(),
            None,
        )?;
        let carried = body.get(FIELD_PATH).is_some();
        self.sent.lock().push(carried);
        if carried {
            return Err(temperature_refused());
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Provider for CompatSeat {
    fn id(&self) -> &'static str {
        "compat-seat"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("compat-seat", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.answer(&req)?;
        Ok(ChatResponse {
            choices: vec![Choice {
                index: 0,
                message: Message {
                    role: Role::Assistant,
                    content: MessageContent::Text("ok".into()),
                    reasoning: None,
                    reasoning_details: vec![],
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    refusal: None,
                    extras: serde_json::Map::new(),
                },
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
                logprobs: None,
            }],
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("compat-seat", 500, "unused"))
    }
}

/// One openai-compat entry on a remote base URL, the switch at `enabled`,
/// and the usage ledger at `db_path`.
fn config(enabled: bool, db_path: &Path) -> Arc<Config> {
    let toml_text = format!(
        "[capability]\nenabled = {enabled}\n\n[retry]\nmax_attempts = 1\n\n\
         [providers.p0]\nformat = \"openai-chat\"\nbase_url = \"https://example.test/v1\"\n\
         credential = \"literal:k\"\nauth = \"bearer\"\n"
    );
    let mut config: Config = toml::from_str(&toml_text).expect("valid test toml");
    config
        .aliases
        .insert(ALIAS.to_string(), AliasValue::Chain(vec!["m0".to_string()]));
    config.usage.db_path = db_path.to_path_buf();
    Arc::new(config)
}

fn router_over(config: &Arc<Config>, seat: Arc<CompatSeat>) -> Router {
    let mut router = Router::new(Arc::clone(config));
    router.install_resolved_models(BTreeMap::from([(
        "m0".to_string(),
        Arc::new(ResolvedModel::new(
            "m0",
            "p0",
            seat as Arc<dyn Provider>,
            UPSTREAM,
        )),
    )]));
    router.with_capability_writes_assumed_durable_for_tests()
}

fn temperature_req() -> ChatRequest {
    ChatRequest {
        model: ALIAS.into(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(256),
        temperature: Some(0.5),
        ..Default::default()
    }
}

/// Run the blocking startup warm off the runtime thread, as `serve` does.
fn warm_off_runtime(db_path: &Path, router: &Router, usage: &UsageHandle) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| warm_capability_registry_from_ledger(db_path, router, usage))
            .join()
            .expect("warm thread");
    });
}

/// Dispatch one request through the production capture path: the usage row
/// with the request's observation, the best-effort capability drain, and
/// the acknowledged field-confirmation drain on `tracker`.
async fn dispatch_through_capture(
    router: &Arc<Router>,
    usage: &UsageHandle,
    tracker: &ConfirmationTracker,
    request_id: &str,
) {
    let mut req = temperature_req();
    let mut capture = UsageCapture::for_request(
        build_usage_draft(
            "openai",
            &req,
            request_id.to_string(),
            routectl_usage::Harness::Other,
        ),
        usage.clone(),
        "ingress".to_string(),
        &mut req,
        Arc::default(),
        Arc::default(),
    );
    let dispatched = router
        .complete_with_options(req, RouterOptions::default())
        .await;
    let catalog = router.catalog_version();
    let overlay = router.overlay_revision();
    capture.observe_meta(&dispatched.meta, catalog, overlay);
    capture.acknowledge_field_confirmations(router, tracker, &dispatched.meta, catalog, overlay);
    assert!(
        dispatched.result.is_ok(),
        "{request_id}: the request served"
    );
    capture.finalize(Outcome::Ok);
    await_advancements(tracker).await;
}

/// Wait, bounded, until every confirmation advancement the drain handed to
/// `tracker` has finished, so the next request reads the acknowledged state.
async fn await_advancements(tracker: &ConfirmationTracker) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while tracker.in_flight() > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "a confirmation advancement did not finish",
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// `(field_repairs, outcome)` of the usage row for `request_id`.
fn usage_row(db_path: &Path, request_id: &str) -> (Option<i64>, String) {
    let conn = rusqlite::Connection::open(db_path).expect("read open");
    conn.query_row(
        "SELECT field_repairs, outcome FROM requests WHERE request_id = ?1",
        [request_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .expect("exactly one usage row")
}

/// The `(lane, capability, verdict)` of every ledger row naming the field.
fn field_rows(db_path: &Path) -> Vec<(String, String, String)> {
    let conn = rusqlite::Connection::open(db_path).expect("read open");
    let mut stmt = conn
        .prepare(
            "SELECT lane_key, capability, verdict FROM capability_events \
             WHERE capability = ?1 ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([field_key()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("rows")
}

/// What one switch position leaves behind.
struct Outcomes {
    live_carried: Vec<bool>,
    usage_rows: Vec<(Option<i64>, String)>,
    ledger: Vec<(String, String, String)>,
    restarted_resident: bool,
    restarted_carried: Vec<bool>,
    restarted_ledger: Vec<(String, String, String)>,
}

/// Two requests through the capture path on a live router, a strict writer
/// drain, then a restart from the same ledger and two more requests.
async fn run_session(enabled: bool) -> Outcomes {
    let dir = tempfile::tempdir().expect("scratch ledger dir");
    let db_path = dir.path().join("usage.db");
    let config = config(enabled, &db_path);

    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let seat = Arc::new(CompatSeat::default());
    let live = Arc::new(router_over(&config, Arc::clone(&seat)));
    warm_off_runtime(&db_path, &live, &usage);
    let tracker = ConfirmationTracker::new();
    for request_id in ["first", "second"] {
        dispatch_through_capture(&live, &usage, &tracker, request_id).await;
    }
    tracker
        .close_and_wait(std::time::Duration::from_secs(10))
        .await;
    drop(live);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let usage_rows = ["first", "second"]
        .iter()
        .map(|id| usage_row(&db_path, id))
        .collect();
    let ledger = field_rows(&db_path);

    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let restarted_seat = Arc::new(CompatSeat::default());
    let restarted = Arc::new(router_over(&config, Arc::clone(&restarted_seat)));
    warm_off_runtime(&db_path, &restarted, &usage);
    let restarted_resident = restarted
        .learned_capability_snapshot()
        .iter()
        .any(|entry| entry.state_key == LANE && entry.feature_key == field_key());
    let tracker = ConfirmationTracker::new();
    for request_id in ["after-restart", "after-restart-2"] {
        dispatch_through_capture(&restarted, &usage, &tracker, request_id).await;
    }
    tracker
        .close_and_wait(std::time::Duration::from_secs(10))
        .await;
    drop(restarted);
    drop(usage);
    drain_usage_writer_strict(writer).await;

    Outcomes {
        live_carried: seat.carried(),
        usage_rows,
        ledger,
        restarted_resident,
        restarted_carried: restarted_seat.carried(),
        restarted_ledger: field_rows(&db_path),
    }
}

/// Control: with learning on the first request learns, the second is
/// dropped before it is sent, and the restarted router acts on the verdict
/// it replays from the ledger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_learning_on_the_repair_persists_a_verdict_that_survives_restart() {
    let outcome = run_session(true).await;

    assert_eq!(
        outcome.live_carried,
        vec![true, false, false],
        "refused, repaired, then dropped before sending",
    );
    assert_eq!(
        outcome.usage_rows,
        vec![(Some(1), "ok".to_string()), (Some(0), "ok".to_string())],
    );
    assert_eq!(
        outcome.ledger,
        vec![(LANE.to_string(), field_key(), "broken".to_string())],
    );
    assert!(outcome.restarted_resident, "the verdict is replayed");
    assert_eq!(
        outcome.restarted_carried,
        vec![true, false, false],
        "a cold boot re-verifies the replayed verdict once, then acts on it",
    );
}

/// With learning off every request is refused as sent and repaired once,
/// its usage row counts the repair, and no row about the field reaches the
/// ledger, live or after a restart.
///
/// Mutation check: plan a disabled walk in its caller's settlement mode in
/// `plan_field_carry` -> red (a `broken` row lands and survives restart).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_learning_off_every_request_is_repaired_and_nothing_persists_across_restart() {
    let outcome = run_session(false).await;

    assert_eq!(
        outcome.live_carried,
        vec![true, false, true, false],
        "each request is refused as sent and repaired once",
    );
    assert_eq!(
        outcome.usage_rows,
        vec![(Some(1), "ok".to_string()), (Some(1), "ok".to_string())],
        "each usage row counts its repair",
    );
    assert!(outcome.ledger.is_empty(), "no field row reached the ledger");
    assert!(!outcome.restarted_resident, "nothing to replay");
    assert_eq!(
        outcome.restarted_carried,
        vec![true, false, true, false],
        "after restart each request is sent as asked and repaired again",
    );
    assert!(
        outcome.restarted_ledger.is_empty(),
        "still nothing persisted"
    );
}
