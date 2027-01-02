//! The `[capability] enabled` master switch over reasoning-replay learning,
//! across the real persistence boundary: a real `UsageWriter` over a scratch
//! SQLite ledger, the real capture drain, the real startup warm, and a
//! restarted `Router` rebuilt from the same file.
//!
//! Prior history is seeded through the writer, traffic runs, every handle is
//! dropped and the writer drains (a request finishing does not mean its rows
//! are written), and only then is the ledger file read back. The assertions
//! are on those persisted rows and on the restarted router, never on an
//! in-memory record.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_core::{
    CODEX_OAUTH, ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent,
    Provider, ReasoningDetail, ReasoningDetailKind, ReplayScheme, RequestObservation, Result, Role,
};
use routectl_router::{Config, ResolvedModel, Router, RouterOptions};
use routectl_usage::test_support::start_writer;
use routectl_usage::{BatchCommit, CHANNEL_CAPACITY, CapabilityEvent, UsageHandle};
use serde_json::json;

use crate::handlers::usage_capture::{UsageCapture, build_usage_draft};
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::ledger_reader::epoch_ms_now;
use crate::server::test_support::drain_usage_writer_strict;

/// The proven replay-rejection body, byte-exact. Inline because the fixture
/// corpus never ships; it carries no secret.
const REPLAY_REJECT_BODY: &str = r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#;

const KIND: &str = "openai-responses";
/// A codex artifact replayed onto the `p1` lane serving `wire-a`.
const LANE_A: &str = "p1#wire-a";
/// The same artifact scheme onto the lane serving `wire-b`.
const LANE_B: &str = "p1#wire-b";
const CODEX_REPLAY_KEY: &str = "reasoning_replay:codex";
/// One day in milliseconds: an event this old is well past a one-hour decay
/// window, so it replays as a lapsed negative.
const MS_PER_DAY: i64 = 86_400_000;

/// A mantle-lane backend recording, per upstream call, whether the request
/// still carried a reasoning artifact. It rejects a carried artifact with the
/// proven replay rejection unless `serves_carried`, and always serves a
/// stripped request.
struct RecordingReplayProvider {
    serves_carried: AtomicBool,
    carried: Mutex<Vec<bool>>,
}

impl RecordingReplayProvider {
    fn new(serves_carried: bool) -> Self {
        Self {
            serves_carried: AtomicBool::new(serves_carried),
            carried: Mutex::new(Vec::new()),
        }
    }

    fn carried(&self) -> Vec<bool> {
        self.carried.lock().clone()
    }
}

#[async_trait::async_trait]
impl Provider for RecordingReplayProvider {
    fn id(&self) -> &'static str {
        "replay-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("replay-mock", "unused"))
    }
    fn replay_lane(&self) -> ReplayScheme {
        ReplayScheme::Mantle
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let carries = req
            .messages
            .iter()
            .any(|message| !message.reasoning_details.is_empty());
        self.carried.lock().push(carries);
        if carries && !self.serves_carried.load(Ordering::SeqCst) {
            return Err(Error::upstream("replay-mock", 400, REPLAY_REJECT_BODY));
        }
        Ok(ChatResponse {
            choices: vec![Choice {
                index: 0,
                message: assistant("ok", Vec::new()),
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
                logprobs: None,
            }],
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("replay-mock", 500, "unused"))
    }
}

fn assistant(text: &str, reasoning_details: Vec<ReasoningDetail>) -> Message {
    Message {
        role: Role::Assistant,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

/// A request to `model` whose one assistant turn echoes a codex artifact.
fn req_carrying_codex(model: &str) -> ChatRequest {
    let artifact = ReasoningDetail {
        kind: ReasoningDetailKind::Encrypted,
        id: Some("rs_1".into()),
        format: Some(CODEX_OAUTH.to_string()),
        index: None,
        payload: json!({"encrypted_content": "opaque"}),
    };
    ChatRequest {
        model: model.into(),
        messages: vec![assistant("prior answer", vec![artifact])].into(),
        ..Default::default()
    }
}

/// One openai-responses entry `p1`, a one-hour decay window, the switch at
/// `enabled`, and the usage ledger at `db_path`.
fn config(enabled: bool, db_path: &Path) -> Arc<Config> {
    let toml_text = format!(
        "[capability]\nenabled = {enabled}\ndecay_hours = 1\n\n\
         [providers.p1]\nformat = \"openai-responses\"\n\
         base_url = \"https://api.openai.com/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n"
    );
    let mut config: Config = toml::from_str(&toml_text).expect("valid test toml");
    config.usage.db_path = db_path.to_path_buf();
    Arc::new(config)
}

/// A router whose `m-a` serves `wire-a` (lane A) and `m-b` serves `wire-b`
/// (lane B), each through its own recording provider.
fn router_with(
    config: &Arc<Config>,
    lane_a: Arc<dyn Provider>,
    lane_b: Arc<dyn Provider>,
) -> Router {
    let mut router = Router::new(config.clone());
    router.install_resolved_models(BTreeMap::from([
        (
            "m-a".to_string(),
            Arc::new(ResolvedModel::new("m-a", "p1", lane_a, "wire-a")),
        ),
        (
            "m-b".to_string(),
            Arc::new(ResolvedModel::new("m-b", "p1", lane_b, "wire-b")),
        ),
    ]));
    router
}

/// Run the blocking startup warm off the runtime thread, as `serve` does.
fn warm_off_runtime(db_path: &Path, router: &Router, usage: &UsageHandle) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                warm_capability_registry_from_ledger(db_path, router, usage);
            })
            .join()
            .expect("warm thread");
    });
}

/// Commit a batch off the runtime thread; the acknowledged path blocks.
fn commit_off_runtime(usage: &UsageHandle, events: Vec<CapabilityEvent>) -> BatchCommit {
    std::thread::scope(|scope| {
        scope
            .spawn(|| usage.commit_capability_events_blocking(events, 1))
            .join()
            .expect("commit thread")
    })
}

fn broken_replay(ts: i64, lane: &str, catalog: i64) -> CapabilityEvent {
    CapabilityEvent {
        ts,
        lane_key: lane.to_string(),
        capability: CODEX_REPLAY_KEY.to_string(),
        verdict: "broken".to_string(),
        phase: "f1".to_string(),
        source: "live".to_string(),
        tier: "self-identifying".to_string(),
        evidence_class: None,
        upstream_token: None,
        catalog_version: catalog,
        overlay_revision: 0,
        provider_kind: Some(KIND.to_string()),
        vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
    }
}

/// One capability row, every column.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LedgerRow {
    id: i64,
    ts: i64,
    lane_key: Option<String>,
    capability: Option<String>,
    verdict: Option<String>,
    phase: Option<String>,
    source: Option<String>,
    tier: Option<String>,
    evidence_class: Option<String>,
    upstream_token: Option<String>,
    catalog_version: Option<i64>,
    overlay_revision: Option<i64>,
    provider_kind: Option<String>,
    vocab_version: Option<i64>,
}

/// Every capability row in append order.
fn ledger_rows(path: &Path) -> Vec<LedgerRow> {
    let conn = rusqlite::Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare(
            "SELECT id, ts, lane_key, capability, verdict, phase, source, tier, \
             evidence_class, upstream_token, catalog_version, overlay_revision, \
             provider_kind, vocab_version FROM capability_events ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([], |r| {
        Ok(LedgerRow {
            id: r.get(0)?,
            ts: r.get(1)?,
            lane_key: r.get(2)?,
            capability: r.get(3)?,
            verdict: r.get(4)?,
            phase: r.get(5)?,
            source: r.get(6)?,
            tier: r.get(7)?,
            evidence_class: r.get(8)?,
            upstream_token: r.get(9)?,
            catalog_version: r.get(10)?,
            overlay_revision: r.get(11)?,
            provider_kind: r.get(12)?,
            vocab_version: r.get(13)?,
        })
    })
    .expect("query")
    .collect::<std::result::Result<Vec<_>, _>>()
    .expect("rows")
}

/// The replay entries a router holds, as (lane, still acting).
fn replay_residents(router: &Router) -> Vec<(String, bool)> {
    let now = std::time::Instant::now();
    let mut rows: Vec<(String, bool)> = router
        .learned_capability_snapshot()
        .into_iter()
        .filter(|entry| entry.feature_key == CODEX_REPLAY_KEY)
        .map(|entry| (entry.state_key, entry.expires_at > now))
        .collect();
    rows.sort();
    rows
}

/// Dispatch `req` and drain its meta through the real capture path.
async fn dispatch_and_drain(router: &Router, usage: &UsageHandle, req: ChatRequest) {
    let dispatched = router
        .complete_with_options(req.clone(), RouterOptions::default())
        .await;
    assert!(dispatched.result.is_ok(), "the request served");
    let capture = UsageCapture::new(
        build_usage_draft("openai", &req, "req".into(), routectl_usage::Harness::Other),
        usage.clone(),
        "ingress".to_string(),
        RequestObservation::new(),
    );
    capture.drain_capability_events(&dispatched.meta, router.catalog_version(), 0);
}

/// What one switch position leaves behind on the real ledger.
struct Outcome {
    /// Per lane, what each upstream call carried during the live session.
    carried_a: Vec<bool>,
    carried_b: Vec<bool>,
    seeded: Vec<LedgerRow>,
    after: Vec<LedgerRow>,
    /// The ledger once the restarted session's writer has drained too.
    after_restart: Vec<LedgerRow>,
    /// Per lane, what the first request after the restart carried.
    restarted_carried_a: Vec<bool>,
    restarted_residents: Vec<(String, bool)>,
}

/// Seed lane A with nothing and lane B with a lapsed replay negative through
/// the real writer; warm a live router; send one carried request per lane
/// (lane A refuses the carry, lane B now serves it); drain; read back; restart
/// from the same file and send one more lane-A request.
async fn run_session(enabled: bool) -> Outcome {
    let dir = tempfile::tempdir().expect("scratch ledger dir");
    let db_path = dir.path().join("usage.db");
    let config = config(enabled, &db_path);
    let catalog = i64::from(Router::new(config.clone()).catalog_version());
    let now = epoch_ms_now();

    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let committed = commit_off_runtime(
        &usage,
        vec![
            CapabilityEvent::tombstone(now - 2 * MS_PER_DAY, catalog, 0),
            broken_replay(now - MS_PER_DAY, LANE_B, catalog),
        ],
    );
    assert_eq!(committed, BatchCommit::Committed { rows: 2 }, "seeded");
    let seeded = ledger_rows(&db_path);

    let lane_a = Arc::new(RecordingReplayProvider::new(false));
    let lane_b = Arc::new(RecordingReplayProvider::new(true));
    let live = router_with(&config, lane_a.clone(), lane_b.clone());
    warm_off_runtime(&db_path, &live, &usage);
    assert_eq!(
        replay_residents(&live),
        vec![(LANE_B.to_string(), false)],
        "premise: the seeded negative is resident and lapsed",
    );
    dispatch_and_drain(&live, &usage, req_carrying_codex("m-a")).await;
    dispatch_and_drain(&live, &usage, req_carrying_codex("m-b")).await;
    drop(live);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let after = ledger_rows(&db_path);

    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let restarted_a = Arc::new(RecordingReplayProvider::new(false));
    let restarted = router_with(
        &config,
        restarted_a.clone(),
        Arc::new(RecordingReplayProvider::new(true)),
    );
    warm_off_runtime(&db_path, &restarted, &usage);
    let restarted_residents = replay_residents(&restarted);
    dispatch_and_drain(&restarted, &usage, req_carrying_codex("m-a")).await;
    drop(restarted);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let after_restart = ledger_rows(&db_path);

    Outcome {
        carried_a: lane_a.carried(),
        carried_b: lane_b.carried(),
        seeded,
        after,
        after_restart,
        restarted_carried_a: restarted_a.carried(),
        restarted_residents,
    }
}

/// The (lane, capability, verdict) of each row past the seeded prefix.
fn appended(outcome: &Outcome) -> Vec<(String, String, String)> {
    outcome.after[outcome.seeded.len()..]
        .iter()
        .map(|row| {
            (
                row.lane_key.clone().unwrap_or_default(),
                row.capability.clone().unwrap_or_default(),
                row.verdict.clone().unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn disabled_replay_learning_persists_nothing_and_keeps_history_across_restart() {
    // Mutation check: drop the switch guard in `plan_replay_carry` -> red: the
    // disabled session persists a lane-A `broken` and a lane-B `cleared` row.

    // Arrange + Act
    let outcome = run_session(false).await;

    // Assert: the immediate repair served lane A and lane B carried as sent.
    assert_eq!(
        outcome.carried_a,
        vec![true, false],
        "lane A: carry, repair"
    );
    assert_eq!(outcome.carried_b, vec![true], "lane B: carried as sent");
    // No learned or cleared row reached the ledger, and every seeded row is
    // still there byte for byte.
    assert!(
        appended(&outcome).is_empty(),
        "rows: {:?}",
        appended(&outcome)
    );
    assert_eq!(outcome.after, outcome.seeded, "history unchanged");
    // After the restart the seeded negative is resident, and lane A, with
    // nothing learned, still carries first.
    assert_eq!(
        outcome.restarted_residents,
        vec![(LANE_B.to_string(), false)],
        "the seeded negative survives the restart",
    );
    assert_eq!(outcome.restarted_carried_a, vec![true, false]);
    assert_eq!(
        outcome.after_restart, outcome.after,
        "the restarted session persists nothing either",
    );
}

#[tokio::test]
async fn enabled_replay_learning_persists_commit_and_clear_across_restart() {
    // Arrange + Act
    let outcome = run_session(true).await;

    // Assert: the same traffic commits lane A and clears lane B on the ledger.
    assert_eq!(
        outcome.carried_a,
        vec![true, false],
        "lane A: carry, repair"
    );
    assert_eq!(outcome.carried_b, vec![true], "lane B: carried, succeeded");
    assert_eq!(
        appended(&outcome),
        vec![
            (LANE_A.into(), CODEX_REPLAY_KEY.into(), "broken".into()),
            (LANE_B.into(), CODEX_REPLAY_KEY.into(), "cleared".into()),
        ],
    );
    assert_eq!(
        outcome.after[..outcome.seeded.len()],
        outcome.seeded[..],
        "the seeded prefix is untouched",
    );
    // After the restart the commit acts on lane A and the clear holds on B.
    assert_eq!(
        outcome.restarted_residents,
        vec![(LANE_A.to_string(), true)],
    );
    assert_eq!(outcome.restarted_carried_a, vec![false], "proactive strip");
    assert_eq!(
        outcome.after_restart, outcome.after,
        "a proactive strip settles nothing, so the restart adds no row",
    );
}
