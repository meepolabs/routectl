//! A request admitted while learning is on, held between its classified
//! replay rejection and its repaired success, then released around a
//! production config reload. What the released request leaves behind is read
//! on the live shared registry, on the real ledger after a strict drain, and
//! on a router restarted from that ledger file.
//!
//! The held router is built with a test-owned provider so the hold is
//! deterministic; the reload itself goes through `handle_config_reload` and
//! publishes into the same swap the daemon serves from.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use arc_swap::ArcSwap;
use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::{
    CODEX_OAUTH, ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent,
    Provider, ReasoningDetail, ReasoningDetailKind, ReplayScheme, RequestObservation, Result, Role,
};
use routectl_router::{
    CURRENT_CONFIG_VERSION, Config, Dispatched, ResolvedModel, Router, RouterOptions,
};
use routectl_testkit::ScopedEnv;
use routectl_usage::test_support::start_writer;
use routectl_usage::{BatchCommit, CHANNEL_CAPACITY, CapabilityEvent, UsageHandle};
use serde_json::json;
use tokio::sync::oneshot;

use super::reload::handle_config_reload;
use super::reload_failure::ReloadFailure;
use crate::handlers::usage_capture::{UsageCapture, build_usage_draft};
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::ledger_reader::epoch_ms_now;
use crate::server::test_support::{drain_usage_writer_strict, never_shutdown};

/// The proven replay-rejection body, byte-exact; it carries no secret.
const REPLAY_REJECT_BODY: &str = r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#;

const KEY_ENV: &str = "ROUTECTL_LEARNING_SETTLE_KEY";
const MODEL: &str = "m-a";
const LANE: &str = "p1#wire-a";
const CODEX_REPLAY_KEY: &str = "reasoning_replay:codex";

type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// A mantle-lane backend that refuses a carried codex artifact with the
/// replay rejection and serves the stripped retry, but only after signalling
/// that the retry arrived and waiting for the test to release it.
struct HeldRepairProvider {
    carried: Mutex<Vec<bool>>,
    hold: Mutex<Option<Hold>>,
}

impl HeldRepairProvider {
    /// The provider, the signal that the repaired retry is held, and the
    /// sender that releases it.
    fn new() -> (Arc<Self>, oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let provider = Arc::new(Self {
            carried: Mutex::new(Vec::new()),
            hold: Mutex::new(Some((reached_tx, release_rx))),
        });
        (provider, reached_rx, release_tx)
    }

    fn carried(&self) -> Vec<bool> {
        self.carried.lock().clone()
    }
}

#[async_trait::async_trait]
impl Provider for HeldRepairProvider {
    fn id(&self) -> &'static str {
        "held-replay-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("held-replay-mock", "unused"))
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
        if carries {
            return Err(Error::upstream("held-replay-mock", 400, REPLAY_REJECT_BODY));
        }
        let hold = self.hold.lock().take();
        if let Some((reached, release)) = hold {
            let _ = reached.send(());
            release.await.expect("the test releases the held retry");
        }
        Ok(ChatResponse {
            choices: vec![Choice {
                index: 0,
                message: assistant(Vec::new()),
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
                logprobs: None,
            }],
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("held-replay-mock", 500, "unused"))
    }
}

fn assistant(reasoning_details: Vec<ReasoningDetail>) -> Message {
    Message {
        role: Role::Assistant,
        content: MessageContent::Text("prior answer".into()),
        reasoning: None,
        reasoning_details,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

fn req_carrying_codex() -> ChatRequest {
    let artifact = ReasoningDetail {
        kind: ReasoningDetailKind::Encrypted,
        id: Some("rs_1".into()),
        format: Some(CODEX_OAUTH.to_string()),
        index: None,
        payload: json!({"encrypted_content": "opaque"}),
    };
    ChatRequest {
        model: MODEL.into(),
        messages: vec![assistant(vec![artifact])].into(),
        ..Default::default()
    }
}

/// The whole config the reload reads: one openai-responses entry `p1`, the
/// switch at `enabled`, and the ledger at `db_path`.
fn config_text(enabled: bool, db_path: &Path) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
         [usage]\ndb_path = \"{}\"\n\n\
         [capability]\nenabled = {enabled}\ndecay_hours = 1\n\n\
         [providers.p1]\nformat = \"openai-responses\"\n\
         base_url = \"https://api.openai.com/v1\"\ncredential = \"env://{KEY_ENV}\"\n\
         auth = \"bearer\"\n",
        db_path.display()
    )
}

fn parsed(enabled: bool, db_path: &Path) -> Arc<Config> {
    Arc::new(routectl_router::parse_config(&config_text(enabled, db_path)).expect("fixture parses"))
}

/// A router from `config` whose `m-a` serves `wire-a` through `provider`.
fn router_with(config: &Arc<Config>, provider: Arc<dyn Provider>) -> Router {
    let mut router = Router::new(config.clone());
    router.install_resolved_models(BTreeMap::from([(
        MODEL.to_string(),
        Arc::new(ResolvedModel::new(MODEL, "p1", provider, "wire-a")),
    )]));
    router
}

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

fn commit_off_runtime(usage: &UsageHandle, events: Vec<CapabilityEvent>) -> BatchCommit {
    std::thread::scope(|scope| {
        scope
            .spawn(|| usage.commit_capability_events_blocking(events, 1))
            .join()
            .expect("commit thread")
    })
}

/// Every capability row as (lane, capability, verdict), in append order.
fn ledger_rows(path: &Path) -> Vec<(String, String, String)> {
    let conn = rusqlite::Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare(
            "SELECT COALESCE(lane_key, ''), COALESCE(capability, ''), \
             COALESCE(verdict, '') FROM capability_events ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("rows")
}

/// The codex replay entries a router holds, by lane.
fn replay_lanes(router: &Router) -> Vec<String> {
    let mut lanes: Vec<String> = router
        .learned_capability_snapshot()
        .into_iter()
        .filter(|entry| entry.feature_key == CODEX_REPLAY_KEY)
        .map(|entry| entry.state_key)
        .collect();
    lanes.sort();
    lanes
}

/// Drain a finished dispatch's meta through the real capture path.
fn drain_meta(router: &Router, usage: &UsageHandle, dispatched: &Dispatched) {
    let capture = UsageCapture::new(
        build_usage_draft(
            "openai",
            &req_carrying_codex(),
            "req".into(),
            routectl_usage::Harness::Other,
        ),
        usage.clone(),
        "ingress".to_string(),
        RequestObservation::new(),
    );
    capture.drain_capability_events(&dispatched.meta, router.catalog_version(), 0);
}

/// What happens around the held repaired retry.
#[derive(Debug, Clone, Copy)]
enum Around {
    /// No reload at all.
    NoReload,
    /// A reload whose config does not load; the previous router stays.
    RejectedReload,
    /// The request settles and drains, and only then learning turns off.
    SettledThenDisable,
    /// Learning turns off while the retry is held.
    Disable,
    /// Learning turns off and back on while the retry is held.
    DisableThenEnable,
    /// A reload that keeps learning on lands while the retry is held.
    EnabledReload,
}

/// What one run leaves behind.
struct Outcome {
    carried: Vec<bool>,
    /// The live shared registry once the request has been drained.
    resident: Vec<String>,
    /// Rows past the seeded prefix after a strict drain.
    appended: Vec<(String, String, String)>,
    /// Residents of a router warmed from the drained file.
    restarted: Vec<String>,
}

async fn run(around: Around) -> Outcome {
    let dir = tempfile::tempdir().expect("scratch dir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    let db_path = dir.path().join("usage.db");
    let cfg_path = dir.path().join("config.toml");
    let write_config = |text: &str| std::fs::write(&cfg_path, text).expect("write config");
    write_config(&config_text(true, &db_path));
    let config_on = parsed(true, &db_path);
    let catalog = i64::from(Router::new(config_on.clone()).catalog_version());
    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let seeded = commit_off_runtime(
        &usage,
        vec![CapabilityEvent::tombstone(
            epoch_ms_now() - 10_000,
            catalog,
            0,
        )],
    );
    assert_eq!(seeded, BatchCommit::Committed { rows: 1 }, "seeded");
    let seeded_len = ledger_rows(&db_path).len();

    let (provider, reached, release) = HeldRepairProvider::new();
    let live = router_with(&config_on, provider.clone());
    warm_off_runtime(&db_path, &live, &usage);
    assert!(replay_lanes(&live).is_empty(), "premise: nothing resident");
    let swap = Arc::new(ArcSwap::from_pointee(live));
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let held_router = swap.load_full();
    let reload = |current: Arc<Config>| {
        let (cfg_path, secrets, swap, usage) = (&cfg_path, secrets.clone(), &swap, &usage);
        async move {
            Box::pin(handle_config_reload(
                Some(cfg_path),
                &current,
                secrets,
                swap,
                usage,
                &mut never_shutdown(),
            ))
            .await
        }
    };
    let current = Mutex::new(config_on.clone());
    let publish = |enabled: bool| {
        write_config(&config_text(enabled, &db_path));
        let (current, held_router, swap) = (&current, &held_router, &swap);
        async move {
            let previous = current.lock().clone();
            let published = reload(previous)
                .await
                .expect("the reload applies")
                .expect("a successful reload returns its config");
            assert_eq!(published.capability.enabled, enabled, "premise: switch");
            assert!(!Arc::ptr_eq(held_router, &swap.load_full()), "a new router");
            *current.lock() = published;
        }
    };

    // Act: admit the request on the enabled router and hold its repaired
    // retry, after the carried attempt was refused.
    let request_router = Arc::clone(&held_router);
    let request = tokio::spawn(async move {
        request_router
            .complete_with_options(req_carrying_codex(), RouterOptions::default())
            .await
    });
    reached.await.expect("the repaired retry reaches the hold");
    let settle = |release: oneshot::Sender<()>, request: tokio::task::JoinHandle<Dispatched>| {
        let (held_router, usage) = (&held_router, &usage);
        async move {
            release.send(()).expect("the request is still held");
            let dispatched = request.await.expect("request task");
            assert!(dispatched.result.is_ok(), "the request served");
            drain_meta(held_router, usage, &dispatched);
        }
    };
    match around {
        Around::NoReload => settle(release, request).await,
        Around::RejectedReload => {
            write_config("this is = = not toml");
            assert_eq!(
                reload(config_on.clone()).await.err(),
                Some(ReloadFailure::ConfigLoadFailed),
                "premise: the reload is rejected",
            );
            assert!(Arc::ptr_eq(&held_router, &swap.load_full()), "router kept");
            settle(release, request).await;
        }
        Around::SettledThenDisable => {
            settle(release, request).await;
            publish(false).await;
        }
        Around::Disable => {
            publish(false).await;
            settle(release, request).await;
        }
        Around::DisableThenEnable => {
            publish(false).await;
            publish(true).await;
            settle(release, request).await;
        }
        Around::EnabledReload => {
            publish(true).await;
            settle(release, request).await;
        }
    }
    let resident = replay_lanes(&swap.load());
    drop(held_router);
    drop(swap);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let appended = ledger_rows(&db_path)[seeded_len..].to_vec();

    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let (restart_provider, _, _) = HeldRepairProvider::new();
    let restarted_router = router_with(&config_on, restart_provider);
    warm_off_runtime(&db_path, &restarted_router, &usage);
    let restarted = replay_lanes(&restarted_router);
    drop(restarted_router);
    drop(usage);
    drain_usage_writer_strict(writer).await;

    Outcome {
        carried: provider.carried(),
        resident,
        appended,
        restarted,
    }
}

fn broken_row() -> Vec<(String, String, String)> {
    vec![(LANE.into(), CODEX_REPLAY_KEY.into(), "broken".into())]
}

#[tokio::test]
#[serial_test::serial]
async fn a_held_repair_settled_without_a_successful_disable_persists_its_verdict() {
    for around in [
        Around::NoReload,
        Around::RejectedReload,
        Around::SettledThenDisable,
        Around::EnabledReload,
    ] {
        // Arrange + Act
        let outcome = run(around).await;

        // Assert: the carried attempt was refused and the stripped retry
        // served; its verdict is resident, persisted and restored at restart.
        assert_eq!(
            outcome.carried,
            vec![true, false],
            "{around:?}: carry, repair"
        );
        assert_eq!(
            outcome.resident,
            vec![LANE.to_string()],
            "{around:?}: resident"
        );
        assert_eq!(outcome.appended, broken_row(), "{around:?}: persisted");
        assert_eq!(
            outcome.restarted,
            vec![LANE.to_string()],
            "{around:?}: restart"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_held_repair_released_after_a_successful_disable_teaches_nothing() {
    // Arrange + Act: every row runs before any assertion, so each row's
    // outcome is reported on its own.
    let mut taught = Vec::new();
    for around in [Around::Disable, Around::DisableThenEnable] {
        let outcome = run(around).await;
        assert_eq!(
            outcome.carried,
            vec![true, false],
            "{around:?}: carry, repair"
        );
        taught.push((
            format!("{around:?}"),
            outcome.resident,
            outcome.appended,
            outcome.restarted,
        ));
    }

    // Assert: each request finished with its immediate repair, but nothing
    // was learned: not in memory, not on the ledger, not at restart.
    let nothing = |label: &str| (label.to_string(), Vec::new(), Vec::new(), Vec::new());
    assert_eq!(
        taught,
        vec![nothing("Disable"), nothing("DisableThenEnable")],
        "per row: (label, resident, appended rows, restarted residents)",
    );
}

/// A backend that streams a schema-conforming reply: its first chunk at once,
/// the rest only after the test opens the gate, so reloads can land
/// mid-stream.
struct GatedStreamProvider {
    gate: Mutex<Option<oneshot::Receiver<()>>>,
}

fn stream_chunk(content: Option<&str>, finish_reason: Option<&str>) -> ChatChunk {
    ChatChunk {
        choices: vec![routectl_core::ChunkChoice {
            index: 0,
            delta: routectl_core::ChunkDelta {
                content: content.map(str::to_string),
                ..routectl_core::ChunkDelta::default()
            },
            finish_reason: finish_reason.map(str::to_string),
            matched_stop_sequence: None,
        }],
        ..ChatChunk::default()
    }
}

#[async_trait::async_trait]
impl Provider for GatedStreamProvider {
    fn id(&self) -> &'static str {
        "gated-stream-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("gated-stream-mock", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(Error::upstream("gated-stream-mock", 500, "unused"))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        use futures::StreamExt as _;
        let gate = self.gate.lock().take();
        let head = futures::stream::iter([Ok(stream_chunk(Some(r#"{"na"#), None))]);
        let rest = futures::stream::once(async move {
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            futures::stream::iter([
                Ok(stream_chunk(Some(r#"me":"ok"}"#), None)),
                Ok(stream_chunk(None, Some("stop"))),
            ])
        })
        .flatten();
        Ok(head.chain(rest).boxed())
    }
}

/// A streamed strict-output request whose schema the reply satisfies.
fn strict_stream_request() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![].into(),
        stream: Some(true),
        provider_extras: Some(json!({
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "schema": { "type": "object", "required": ["name"] }
                }
            }
        })),
        ..Default::default()
    }
}

/// What happens while the stream is between its first chunk and its end.
#[derive(Debug, Clone, Copy)]
enum MidStream {
    /// A reload that keeps learning on.
    EnabledReload,
    /// Learning turns off and back on.
    DisableThenEnable,
}

/// Verified entries on the live router and rows past the seeded prefix after a
/// strict drain, for one stream admitted on the enabled router.
async fn stream_run(mid: MidStream) -> (usize, Vec<(String, String, String)>) {
    use futures::StreamExt as _;
    let dir = tempfile::tempdir().expect("scratch dir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    let db_path = dir.path().join("usage.db");
    let cfg_path = dir.path().join("config.toml");
    let write_config = |enabled: bool| {
        std::fs::write(&cfg_path, config_text(enabled, &db_path)).expect("write config");
    };
    write_config(true);
    let config_on = parsed(true, &db_path);
    let catalog = i64::from(Router::new(config_on.clone()).catalog_version());
    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let seeded = commit_off_runtime(
        &usage,
        vec![CapabilityEvent::tombstone(
            epoch_ms_now() - 10_000,
            catalog,
            0,
        )],
    );
    assert_eq!(seeded, BatchCommit::Committed { rows: 1 }, "seeded");
    let seeded_len = ledger_rows(&db_path).len();
    let (gate_tx, gate_rx) = oneshot::channel();
    let provider = Arc::new(GatedStreamProvider {
        gate: Mutex::new(Some(gate_rx)),
    });
    let swap = Arc::new(ArcSwap::from_pointee(router_with(&config_on, provider)));
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let mut current = config_on.clone();
    let publish = async |enabled: bool, current: &mut Arc<Config>| {
        write_config(enabled);
        let published = Box::pin(handle_config_reload(
            Some(&cfg_path),
            current,
            secrets.clone(),
            &swap,
            &usage,
            &mut never_shutdown(),
        ))
        .await
        .expect("the reload applies")
        .expect("a successful reload returns its config");
        assert_eq!(published.capability.enabled, enabled, "premise: switch");
        *current = published;
    };

    // Act: admit the stream on the enabled router and read its first chunk.
    let admitting = swap.load_full();
    let mut dispatched = admitting
        .stream_with_options(strict_stream_request(), RouterOptions::default())
        .await;
    let carrier = dispatched.meta.stream_evidence.take();
    assert!(
        carrier.is_some(),
        "premise: the enabled router hands out a carrier"
    );
    let mut body = dispatched
        .result
        .unwrap_or_else(|_| panic!("the stream opens"));
    assert!(
        body.next().await.expect("first chunk").is_ok(),
        "the first chunk is an error"
    );
    match mid {
        MidStream::EnabledReload => publish(true, &mut current).await,
        MidStream::DisableThenEnable => {
            publish(false, &mut current).await;
            publish(true, &mut current).await;
        }
    }
    assert!(
        swap.load().learned_registry().snapshot().is_empty(),
        "premise: nothing yet"
    );
    gate_tx.send(()).expect("the stream is still gated");
    while let Some(item) = body.next().await {
        assert!(item.is_ok(), "a stream item is an error");
    }
    drop(admitting);
    let mut slot = crate::handlers::stream_evidence_settle::StreamEvidenceSlot::new(
        crate::handlers::stream_evidence_settle::StreamEvidenceSettler::new(Arc::clone(&swap)),
    );
    slot.hold(carrier);
    let mut pending = slot.into_pending();
    pending.end(routectl_core::wire_check::StreamExit::Ended);
    let capture = UsageCapture::new(
        build_usage_draft(
            "openai",
            &strict_stream_request(),
            "req".into(),
            routectl_usage::Harness::Other,
        ),
        usage.clone(),
        "ingress".to_string(),
        RequestObservation::new(),
    );
    pending.settle(&capture);

    let verified = swap
        .load()
        .learned_registry()
        .snapshot()
        .iter()
        .filter(|entry| entry.verdict == routectl_core::capability::Verdict::VerifiedWorking)
        .count();
    drop(capture);
    drop(swap);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    (verified, ledger_rows(&db_path)[seeded_len..].to_vec())
}

#[tokio::test]
#[serial_test::serial]
async fn stream_evidence_admitted_before_a_disable_teaches_nothing_after_re_enable() {
    // Arrange + Act: both rows run before any assertion.
    let mut rows = Vec::new();
    for mid in [MidStream::EnabledReload, MidStream::DisableThenEnable] {
        let (verified, appended) = stream_run(mid).await;
        let verdicts: Vec<String> = appended.into_iter().map(|(_, _, v)| v).collect();
        rows.push((format!("{mid:?}"), verified, verdicts));
    }

    // Assert: the enabled reload still teaches through the live router; the
    // stream admitted before the disable does not, though the live router
    // settling it has learning on again.
    assert_eq!(
        rows,
        vec![
            ("EnabledReload".to_string(), 1, vec!["verified".to_string()]),
            ("DisableThenEnable".to_string(), 0, Vec::new()),
        ],
        "per row: (label, verified entries, appended verdicts)",
    );
}
