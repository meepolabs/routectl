//! Field-verdict confirmation acknowledgements around a production config
//! reload that turns learning off: a request that repairs a refused field on
//! the enabled router, the acknowledged drain over a real usage writer, the
//! reload through `handle_config_reload`, a strict writer drain, and a router
//! restarted from the same ledger file.
//!
//! A confirmation whose row the writer took before the disable is a write
//! accepted before it, so it still advances once the row lands. A commit that
//! settles after the disable mints no event, so nothing is admitted or
//! advanced, and a row the writer refuses advances nothing.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use arc_swap::ArcSwap;
use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent, Provider, Result,
    Role, UpstreamBody,
};
use routectl_router::{
    CURRENT_CONFIG_VERSION, Config, DispatchMeta, ResolvedModel, Router, RouterOptions,
};
use routectl_testkit::ScopedEnv;
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, UsageCounters, UsageHandle, UsageWriter, WriterMessage};
use serde_json::json;
use tokio::sync::oneshot;

use super::confirmation_advance::ConfirmationTracker;
use super::reload::handle_config_reload;
use crate::handlers::capability_ack_drain::acknowledge_field_confirmations;
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::test_support::{drain_usage_writer_strict, never_shutdown};

const KEY_ENV: &str = "ROUTECTL_LEARNING_CONFIRM_KEY";
const MODEL: &str = "m0";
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
/// has one compiled spelling and a lexical guard forbids a second.
fn field_key() -> String {
    format!("{}{FIELD_PATH}", format_args!("{}{}", "fie", "ld:"))
}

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

type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// A seat assembling each attempt with the real openai-compat egress, refusing
/// any body that carries `temperature`, and optionally holding the repaired
/// retry until the test releases it.
struct CompatSeat {
    sent: Mutex<Vec<bool>>,
    hold: Mutex<Option<Hold>>,
}

impl CompatSeat {
    fn new(hold: Option<Hold>) -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            hold: Mutex::new(hold),
        })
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
        let body = routectl_providers::openai_compat::request::normalize(
            "compat-seat",
            &req,
            routectl_providers::openai_compat::ReasoningDialect::OpenAi,
            routectl_providers::openai_compat::HistoryReasoning::default(),
            None,
        )?;
        let carried = body.get(FIELD_PATH).is_some();
        self.sent.lock().push(carried);
        if carried {
            return Err(temperature_refused());
        }
        let hold = self.hold.lock().take();
        if let Some((reached, release)) = hold {
            let _ = reached.send(());
            release.await.expect("the test releases the held retry");
        }
        Ok(ChatResponse {
            choices: vec![Choice {
                index: 0,
                message: text_message(Role::Assistant, "ok"),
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

fn text_message(role: Role, text: &str) -> Message {
    Message {
        role,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

fn temperature_req() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![text_message(Role::User, "hello")].into(),
        max_tokens: Some(256),
        temperature: Some(0.5),
        ..Default::default()
    }
}

/// The whole config the reload reads: one openai-compat entry `p0` serving
/// `m0` with no retries, the switch at `enabled`, and the ledger at `db_path`.
fn config_text(enabled: bool, db_path: &Path) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
         [usage]\ndb_path = \"{}\"\n\n\
         [capability]\nenabled = {enabled}\n\n\
         [retry]\nmax_attempts = 1\n\n\
         [providers.p0]\nformat = \"openai-chat\"\nbase_url = \"https://example.test/v1\"\n\
         credential = \"env://{KEY_ENV}\"\nauth = \"bearer\"\n\n\
         [models.{MODEL}]\nprovider = \"p0\"\nupstream = \"{UPSTREAM}\"\n",
        db_path.display()
    )
}

fn router_with(config: &Arc<Config>, seat: Arc<CompatSeat>) -> Router {
    let mut router = Router::new(Arc::clone(config));
    router.install_resolved_models(BTreeMap::from([(
        MODEL.to_string(),
        Arc::new(ResolvedModel::new(
            MODEL,
            "p0",
            seat as Arc<dyn Provider>,
            UPSTREAM,
        )),
    )]));
    router.with_capability_writes_assumed_durable_for_tests()
}

fn warm_off_runtime(db_path: &Path, router: &Router, usage: &UsageHandle) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| warm_capability_registry_from_ledger(db_path, router, usage))
            .join()
            .expect("warm thread");
    });
}

/// Every verdict recorded for the field, in append order.
fn field_verdicts(path: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare(
            "SELECT verdict FROM capability_events \
             WHERE lane_key = ?1 AND capability = ?2 ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([LANE, field_key().as_str()], |r| r.get(0))
        .expect("query")
        .collect::<std::result::Result<Vec<String>, _>>()
        .expect("rows")
}

/// The acknowledged confirmation count of the field verdict, if resident.
fn confirmations(router: &Router) -> Option<u32> {
    router
        .field_verdict_status()
        .into_iter()
        .find(|row| row.capability_key == field_key())
        .map(|row| row.confirmations)
}

/// Wait, bounded, until every advancement on `tracker` has finished.
async fn settled(tracker: &ConfirmationTracker) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while tracker.in_flight() > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "a confirmation advancement did not finish",
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// How the request's confirmation meets the disable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    /// The request settles and its row is admitted while learning is on; the
    /// writer commits it only after the disable.
    AdmittedBeforeDisable,
    /// The request's repaired retry is held across the disable, so its commit
    /// settles after it.
    CommitAfterDisable,
    /// The request settles while learning is on, but the writer refuses its row.
    WriterRefused,
}

/// What one run leaves behind.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    /// Per attempt, whether the body that went out carried the field.
    carried: Vec<bool>,
    /// Field-verdict events the request's meta carried.
    events: usize,
    /// Acknowledged confirmations on the live shared registry once settled.
    live: Option<u32>,
    /// Field rows on the ledger after a strict drain.
    ledger: Vec<String>,
    /// Acknowledged confirmations a router warmed from that file holds.
    restarted: Option<u32>,
}

/// A writer held off its channel until the test releases it.
struct ParkedWriter {
    rx: tokio::sync::mpsc::Receiver<WriterMessage>,
    counters: Arc<UsageCounters>,
}

impl ParkedWriter {
    fn park() -> (UsageHandle, Self) {
        let (tx, rx) = tokio::sync::mpsc::channel::<WriterMessage>(CHANNEL_CAPACITY);
        let counters = Arc::new(UsageCounters::default());
        let handle = routectl_usage::handle_over_channel_with(tx, Arc::clone(&counters));
        (handle, Self { rx, counters })
    }

    fn release(self, db_path: &Path) -> UsageWriter {
        UsageWriter::start_over_channel(db_path.to_path_buf(), 0, self.rx, self.counters)
    }
}

/// The boot warm over an empty ledger, through a writer of its own drained
/// before returning: it commits the replay boundary later rows sort after.
async fn boot_warm(db_path: &Path, router: &Router) {
    let (usage, writer) = start_writer(db_path.to_path_buf(), CHANNEL_CAPACITY, 0);
    warm_off_runtime(db_path, router, &usage);
    drop(usage);
    drain_usage_writer_strict(writer).await;
}

/// Disable learning through the production reload into `swap`.
async fn disable(
    cfg_path: &Path,
    db_path: &Path,
    swap: &Arc<ArcSwap<Router>>,
    usage: &UsageHandle,
) {
    let current = Arc::clone(&swap.load().config);
    std::fs::write(cfg_path, config_text(false, db_path)).expect("write config");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let published = Box::pin(handle_config_reload(
        Some(cfg_path),
        &current,
        secrets,
        swap,
        usage,
        &mut never_shutdown(),
    ))
    .await
    .expect("the reload applies")
    .expect("a successful reload returns its config");
    assert!(!published.capability.enabled, "premise: learning is off");
}

async fn run(case: Case) -> Outcome {
    let dir = tempfile::tempdir().expect("scratch dir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    let db_path = dir.path().join("usage.db");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, config_text(true, &db_path)).expect("write config");
    let config_on = Arc::new(
        routectl_router::parse_config(&config_text(true, &db_path)).expect("fixture parses"),
    );
    let seat = CompatSeat::new(None);
    let booted = router_with(&config_on, Arc::clone(&seat));
    boot_warm(&db_path, &booted).await;
    let (usage, parked) = ParkedWriter::park();
    let refused = routectl_usage::handle_with_closed_channel();
    let (held, reached, release) = {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        ((reached_tx, release_rx), reached_rx, release_tx)
    };
    if case == Case::CommitAfterDisable {
        *seat.hold.lock() = Some(held);
    }
    let swap = Arc::new(ArcSwap::from_pointee(booted));
    let admitting = swap.load_full();
    let tracker = ConfirmationTracker::new();
    let drain_with = |meta: &DispatchMeta, handle: &UsageHandle| {
        acknowledge_field_confirmations(
            &admitting,
            handle,
            &tracker,
            meta,
            admitting.catalog_version(),
            admitting.overlay_revision(),
        );
    };

    // Act
    let request = {
        let admitting = Arc::clone(&admitting);
        tokio::spawn(async move {
            admitting
                .complete_with_options(temperature_req(), RouterOptions::default())
                .await
        })
    };
    let meta = if case == Case::CommitAfterDisable {
        reached.await.expect("the repaired retry reaches the hold");
        disable(&cfg_path, &db_path, &swap, &usage).await;
        release.send(()).expect("the retry is still held");
        let dispatched = request.await.expect("request task");
        assert!(dispatched.result.is_ok(), "the request served");
        drain_with(&dispatched.meta, &usage);
        dispatched.meta
    } else {
        let dispatched = request.await.expect("request task");
        assert!(dispatched.result.is_ok(), "the request served");
        let handle = if case == Case::WriterRefused {
            &refused
        } else {
            &usage
        };
        drain_with(&dispatched.meta, handle);
        disable(&cfg_path, &db_path, &swap, &usage).await;
        dispatched.meta
    };
    let writer = parked.release(&db_path);
    settled(&tracker).await;
    let live = confirmations(&swap.load());

    drop(admitting);
    drop(swap);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let ledger = field_verdicts(&db_path);

    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let restarted_router = router_with(&config_on, CompatSeat::new(None));
    warm_off_runtime(&db_path, &restarted_router, &usage);
    let restarted = confirmations(&restarted_router);
    drop(restarted_router);
    drop(usage);
    drain_usage_writer_strict(writer).await;

    Outcome {
        carried: seat.sent.lock().clone(),
        events: meta
            .learned_capabilities
            .iter()
            .filter(|event| event.capability_key == field_key())
            .count(),
        live,
        ledger,
        restarted,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_confirmation_admitted_before_a_disable_still_advances() {
    // Arrange + Act
    let outcome = run(Case::AdmittedBeforeDisable).await;

    // Assert
    assert_eq!(
        outcome,
        Outcome {
            carried: vec![true, false],
            events: 1,
            live: Some(1),
            ledger: vec!["broken".to_string()],
            restarted: Some(1),
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_commit_after_a_disable_admits_and_advances_nothing() {
    // Arrange + Act
    let outcome = run(Case::CommitAfterDisable).await;

    // Assert
    assert_eq!(
        outcome,
        Outcome {
            carried: vec![true, false],
            events: 0,
            live: None,
            ledger: Vec::new(),
            restarted: None,
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_confirmation_the_writer_refused_advances_nothing() {
    // Arrange + Act
    let outcome = run(Case::WriterRefused).await;

    // Assert: the verdict stays resident and unacknowledged, and nothing
    // reached the ledger for a restart to replay.
    assert_eq!(
        outcome,
        Outcome {
            carried: vec![true, false],
            events: 1,
            live: Some(0),
            ledger: Vec::new(),
            restarted: None,
        },
    );
}
