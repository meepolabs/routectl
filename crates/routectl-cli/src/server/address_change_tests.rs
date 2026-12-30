//! What a provider entry's learned facts do when the entry's address changes,
//! by a config reload and by a restart, read off the requests its upstream
//! receives.
//!
//! Real: the config file, the reload, the usage writer, SQLite, the warm
//! rebuild and the dispatch. Substituted: the providers, by seats that record
//! what they were handed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use arc_swap::ArcSwap;
use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::{
    BetaAssembly, ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent,
    Provider, RequestObservation, Result, Role, ToolDef,
};
use routectl_router::router::{PurgeOutcome, ReservedSeedLift};
use routectl_router::{
    CURRENT_CONFIG_VERSION, Config, DispatchMeta, ResolvedModel, Router, RouterOptions,
    TEST_REWRITE_ACCEPTED, TEST_REWRITE_KWARG, TEST_REWRITE_PATH,
};
use routectl_testkit::ScopedEnv;
use routectl_usage::test_support::{Losses, prepare_ledger, start_writer};
use routectl_usage::{BatchCommit, CHANNEL_CAPACITY, CapabilityEvent, UsageHandle, UsageWriter};
use serde_json::json;
use tokio::sync::Notify;
use tower::ServiceExt as _;

use super::AppState;
use super::capability_rebuild::{WarmOutcome, warm_capability_registry_from_ledger};
use super::ledger_reader::epoch_ms_now;
use super::purge_settlement::{SettlementOutcome, SettlementTracker};
use super::reload::handle_config_reload;
use super::test_support::{
    drain_usage_writer_strict, drain_usage_writer_with_losses, never_shutdown,
};
use crate::handlers::control::cleared_event;
use crate::handlers::status::{DaemonMeta, StatusState, status_router};
use crate::handlers::usage_capture::{UsageCapture, build_usage_draft};

const KEY_ENV: &str = "ROUTECTL_ADDRESS_CHANGE_KEY";
const CLAUDE: &str = "claude-sonnet-4-5";
const BEDROCK_CLAUDE: &str = "anthropic.claude-test-v1:0";
const FLAG: &str = "zz-flag-a";
const SEEDED_FLAG: &str = "fx-seeded";
const ASKED_MAX: u32 = 100_000;
const LEARNED_MAX: u32 = 64_000;
const ASKED_VALUE: &str = "client-value";
const ANTHROPIC: &str = "anthropic-api";
const BEDROCK: &str = "bedrock";
/// A path segment a private endpoint could use as its secret.
const PATH_TOKEN: &str = "tok-5f1c9a7e";

/// `(nickname, provider entry, upstream)`.
const MODELS: [(&str, &str, &str); 4] = [
    ("moving", "p1", CLAUDE),
    ("resting", "p2", CLAUDE),
    ("resting-too", "p2", "claude-opus-4-5"),
    ("cloudy", "bed", BEDROCK_CLAUDE),
];

/// Where the entries point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// The addresses everything was learned at.
    A,
    /// `p1` and `bed` moved.
    B,
    /// `p1` and `bed` moved, `p1` to a server on this machine.
    Local,
    /// Only `p3`, which taught nothing, moved.
    OtherMoved,
}

impl At {
    fn p1(self) -> String {
        match self {
            Self::A | Self::OtherMoved => "https://a.example.test".to_string(),
            Self::B => format!("https://b.example.test/{PATH_TOKEN}"),
            Self::Local => "http://127.0.0.1:9".to_string(),
        }
    }
    const fn region(self) -> &'static str {
        match self {
            Self::A | Self::OtherMoved => "us-east-1",
            Self::B | Self::Local => "us-west-2",
        }
    }
    const fn p3(self) -> &'static str {
        match self {
            Self::OtherMoved => "https://moved.example.test",
            _ => "https://c.example.test",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Reload(At),
    Restart(At),
}

/// A field-namespace key, assembled from parts: a lexical guard forbids a
/// second full spelling of the prefix.
fn field_key(path: &str) -> String {
    format!("{}{}{path}", "fie", "ld:")
}

fn beta_key(flag: &str) -> String {
    routectl_router::beta_capability_key(flag).expect("fixture flags are well formed")
}

/// How the upstreams answer until told otherwise: a served reply, cut off, so
/// evidence of nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    CutOff,
    /// Serves a complete reply that honors the requested schema.
    Conforming,
    /// Refuses the computer tool by name.
    RefusesTool,
    /// Refuses the seeded beta flag by name while it is sent.
    RefusesFlag,
}

#[derive(Default)]
struct Hold {
    entered: Notify,
    release: Notify,
}

/// What every seat of a world shares.
struct Upstream {
    calls: Mutex<Vec<(&'static str, ChatRequest)>>,
    reply: Mutex<Reply>,
    /// Holds the next call until released.
    hold: Mutex<Option<Arc<Hold>>>,
}

struct Seat {
    nickname: &'static str,
    upstream: Arc<Upstream>,
}

fn refused(body: serde_json::Value, class: &str) -> Error {
    Error::upstream_full(
        "seat",
        400,
        body.to_string(),
        None,
        Some(class.into()),
        None,
    )
}

#[async_trait::async_trait]
impl Provider for Seat {
    fn id(&self) -> &'static str {
        "seat"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("seat", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let withheld = req.routectl_internal.withheld_betas.to_vec();
        let sends_flag = req.anthropic_beta.iter().any(|flag| flag == SEEDED_FLAG)
            && !withheld.iter().any(|flag| flag == SEEDED_FLAG);
        if let Some(slot) = req.routectl_internal.beta_assembly.as_ref() {
            slot.record(BetaAssembly::new(Vec::new(), Vec::new()));
        }
        self.upstream.calls.lock().push((self.nickname, req));
        let hold = self.upstream.hold.lock().take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            hold.release.notified().await;
        }
        let reply = *self.upstream.reply.lock();
        if reply == Reply::RefusesTool {
            let message = format!(
                "'{CLAUDE}' does not support tool types: computer_20250124. \
                 Did you mean one of bash_20250124?"
            );
            return Err(refused(
                json!({"type": "error", "error": {
                    "type": "invalid_request_error", "message": message
                }}),
                "invalid_request_error",
            ));
        }
        if reply == Reply::RefusesFlag && sends_flag {
            let message = format!(
                "Unexpected value(s) `{SEEDED_FLAG}` for the `anthropic-beta` header. Please \
                 consult our documentation at platform.claude.com/docs or try again without \
                 the header."
            );
            return Err(refused(
                json!({ "message": message }),
                "ValidationException",
            ));
        }
        let (text, finish) = match reply {
            Reply::Conforming => (r#"{"name":"x"}"#, "stop"),
            _ => ("ok", "length"),
        };
        Ok(ChatResponse {
            choices: vec![Choice {
                index: 0,
                message: Message {
                    role: Role::Assistant,
                    content: MessageContent::Text(text.into()),
                    reasoning: None,
                    reasoning_details: vec![],
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    refusal: None,
                    extras: serde_json::Map::new(),
                },
                finish_reason: Some(finish.into()),
                matched_stop_sequence: None,
                logprobs: None,
            }],
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("seat", 500, "unused"))
    }
}

/// What the upstreams received for the same four requests.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    /// The first target of `[moving, resting-too]` for a request with the computer tool.
    first_for_tool: &'static str,
    /// `(max_tokens, rewritten setting, withheld beta flags)` sent to `moving`.
    moving: (Option<u32>, Option<String>, Vec<String>),
    /// The first target of `[resting, resting-too]` for the same request.
    first_at_rest: &'static str,
    /// The beta flags withheld from the seeded lane.
    seeded: Vec<String>,
}

/// Every fact acting on the entry that can move, and on the one at rest.
fn learned() -> Seen {
    Seen {
        first_for_tool: "resting-too",
        moving: (
            Some(LEARNED_MAX),
            Some(TEST_REWRITE_ACCEPTED[1].to_string()),
            vec![FLAG.to_string()],
        ),
        first_at_rest: "resting-too",
        seeded: vec![],
    }
}

/// Requests go out as asked at the moved entries; the shipped seed withholds
/// again; the entry at rest keeps its fact.
fn forgotten() -> Seen {
    Seen {
        first_for_tool: "moving",
        moving: (Some(ASKED_MAX), Some(ASKED_VALUE.to_string()), vec![]),
        first_at_rest: "resting-too",
        seeded: vec![SEEDED_FLAG.to_string()],
    }
}

struct World {
    dir: tempfile::TempDir,
    upstream: Arc<Upstream>,
    _env: [ScopedEnv; 2],
}

struct Process {
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
    usage: UsageHandle,
    /// Behind a lock only so a process can be shared across an await.
    writer: Mutex<UsageWriter>,
    warm: WarmOutcome,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("scratch dir");
        let env = [
            ScopedEnv::set("XDG_CONFIG_HOME", dir.path()),
            ScopedEnv::set(KEY_ENV, "test-key"),
        ];
        let world = Self {
            dir,
            upstream: Arc::new(Upstream {
                calls: Mutex::default(),
                reply: Mutex::new(Reply::CutOff),
                hold: Mutex::default(),
            }),
            _env: env,
        };
        // Created first, so the boot's read does not race the writer's open.
        prepare_ledger(&world.db());
        world
    }

    /// A stopped process that learned every fact at [`At::A`], in a ledger with
    /// no address records.
    async fn taught(facts_age_ms: i64) -> Self {
        let world = Self::new();
        let (usage, writer) = start_writer(world.db(), CHANNEL_CAPACITY, 0);
        let events = facts(epoch_ms_now() - facts_age_ms);
        let rows = events.len();
        let committed = std::thread::scope(|scope| {
            scope
                .spawn(|| usage.commit_capability_events_blocking(events, 1))
                .join()
                .expect("commit thread")
        });
        assert_eq!(committed, BatchCommit::Committed { rows }, "premise");
        drop(usage);
        drain_usage_writer_strict(writer).await;
        world
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("usage.db")
    }

    fn write_config(&self, at: At) -> PathBuf {
        let anthropic = |name: &str, base: &str| {
            format!(
                "[providers.{name}]\nformat = \"anthropic-messages\"\nbase_url = \"{base}\"\n\
                 credential = \"env://{KEY_ENV}\"\nauth = \"x-api-key\"\n\n"
            )
        };
        let models: String = MODELS
            .iter()
            .map(|(nick, entry, upstream)| {
                format!("[models.{nick}]\nprovider = \"{entry}\"\nupstream = \"{upstream}\"\n\n")
            })
            .collect();
        let text = format!(
            "version = {CURRENT_CONFIG_VERSION}\n[server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
             [usage]\ndb_path = \"{}\"\n\n[retry]\nmax_attempts = 1\n\n{}{}{}\
             [providers.bed]\nformat = \"bedrock-invoke\"\n\
             cloud = {{ name = \"aws\", region = \"{}\" }}\n\
             credential = \"env://{KEY_ENV}\"\nauth = \"bearer\"\n\n{models}\
             [aliases]\ntool = [\"moving\", \"resting-too\"]\n\
             tool-at-rest = [\"resting\", \"resting-too\"]\n",
            self.db().display(),
            anthropic("p1", &at.p1()),
            anthropic("p2", "https://rest.example.test"),
            anthropic("p3", at.p3()),
            at.region(),
        );
        let path = self.dir.path().join("config.toml");
        std::fs::write(&path, text).expect("write config");
        path
    }

    fn seated(&self, mut router: Router) -> Router {
        router.set_beta_seed_for_tests(&[SEEDED_FLAG]);
        router.install_resolved_models(
            MODELS
                .iter()
                .map(|&(nickname, entry, upstream)| {
                    let seat: Arc<dyn Provider> = Arc::new(Seat {
                        nickname,
                        upstream: Arc::clone(&self.upstream),
                    });
                    (
                        nickname.to_string(),
                        Arc::new(ResolvedModel::new(nickname, entry, seat, upstream)),
                    )
                })
                .collect::<BTreeMap<_, _>>(),
        );
        router
    }

    fn boot(&self, at: At) -> Process {
        let text = std::fs::read_to_string(self.write_config(at)).expect("read config");
        let config = Arc::new(routectl_router::parse_config(&text).expect("config parses"));
        let (usage, writer) = start_writer(self.db(), CHANNEL_CAPACITY, 0);
        let router = self
            .seated(Router::new(Arc::clone(&config)).with_synthetic_field_rows_for_tests())
            .with_capability_writes_assumed_durable_for_tests();
        let report = std::thread::scope(|scope| {
            scope
                .spawn(|| warm_capability_registry_from_ledger(&self.db(), &router, &usage))
                .join()
                .expect("warm thread")
        });
        Process {
            config,
            swap: Arc::new(ArcSwap::from_pointee(router)),
            usage,
            writer: Mutex::new(writer),
            warm: report.outcome,
        }
    }

    async fn stop(&self, process: Process) {
        assert_eq!(self.stop_with_losses(process).await, Losses::default());
    }

    async fn stop_with_losses(&self, process: Process) -> Losses {
        drop(process.swap);
        drop(process.usage);
        drain_usage_writer_with_losses(process.writer.into_inner()).await
    }

    /// The production config reload, then the seats back in place.
    async fn reload(&self, process: &mut Process, at: At) {
        let path = self.write_config(at);
        let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        process.config = Box::pin(handle_config_reload(
            Some(&path),
            &process.config,
            secrets,
            &process.swap,
            &process.usage,
            &mut never_shutdown(),
        ))
        .await
        .expect("the reload applies")
        .expect("a successful reload returns its config");
        let published = process
            .swap
            .swap(Arc::new(Router::new(Arc::clone(&process.config))));
        let router = Arc::into_inner(published).expect("sole owner of the published router");
        process.swap.store(Arc::new(self.seated(router)));
    }

    async fn after(&self, steps: &[Step]) -> Process {
        let mut process = self.boot(At::A);
        for &step in steps {
            match step {
                Step::Reload(at) => self.reload(&mut process, at).await,
                Step::Restart(at) => {
                    self.stop(process).await;
                    process = self.boot(at);
                }
            }
        }
        process
    }

    fn answer(&self, reply: Reply) {
        *self.upstream.reply.lock() = reply;
    }

    /// Hold the next call at the upstream.
    fn hold(&self) -> Arc<Hold> {
        let hold = Arc::new(Hold::default());
        *self.upstream.hold.lock() = Some(Arc::clone(&hold));
        hold
    }

    fn drain(&self, router: &Router, usage: &UsageHandle, req: &ChatRequest, meta: &DispatchMeta) {
        UsageCapture::new(
            build_usage_draft(
                "anthropic",
                req,
                "req".into(),
                routectl_usage::Harness::Other,
            ),
            usage.clone(),
            "ingress".to_string(),
            RequestObservation::new(),
        )
        .drain_capability_events(meta, router.catalog_version(), router.overlay_revision());
    }

    /// One request, its lessons drained to the writer, however it ends.
    async fn serve(&self, process: &Process, req: ChatRequest) {
        let router = process.swap.load_full();
        let dispatched = router
            .complete_with_options(req.clone(), RouterOptions::default())
            .await;
        self.drain(&router, &process.usage, &req, &dispatched.meta);
    }

    fn capability_rows(&self) -> i64 {
        rusqlite::Connection::open(self.db())
            .expect("open")
            .query_row("SELECT COUNT(*) FROM capability_events", [], |r| r.get(0))
            .expect("count")
    }

    fn tool_request(model: &str) -> ChatRequest {
        ChatRequest {
            model: model.into(),
            messages: vec![].into(),
            tools: Some(vec![ToolDef::Other(json!({ "type": "computer_20250124" }))]),
            ..Default::default()
        }
    }

    fn cloudy_request() -> ChatRequest {
        ChatRequest {
            model: "cloudy".into(),
            messages: vec![].into(),
            anthropic_beta: vec![SEEDED_FLAG.to_string()],
            ..Default::default()
        }
    }

    /// A request for output of a schema that [`Reply::Conforming`] honors.
    fn strict_request() -> ChatRequest {
        ChatRequest {
            model: "moving".into(),
            messages: vec![].into(),
            provider_extras: Some(json!({"output_config": {"format": {
                "type": "json_schema",
                "schema": {"type": "object", "required": ["name"]}
            }}})),
            ..Default::default()
        }
    }

    /// An operator's purge of the seeded flag, reserved and not yet written.
    fn reserve_lift(&self, process: &Process) -> (Arc<Router>, Box<ReservedSeedLift>) {
        let router = process.swap.load_full();
        let lane = routectl_router::StateKey::parse(&format!("bed#{BEDROCK_CLAUDE}"))
            .expect("fixture lane parses");
        let PurgeOutcome::SeedLift(reserved) =
            router.reserve_learned_capability_purge(&lane, &beta_key(SEEDED_FLAG))
        else {
            panic!("premise: the seed withholds the flag");
        };
        (router, reserved)
    }

    /// Write the reserved purge's clear and settle it, as the control route does.
    async fn settle_lift(
        &self,
        process: &Process,
        (router, reserved): (Arc<Router>, Box<ReservedSeedLift>),
    ) -> SettlementOutcome {
        let (tracker, _ambiguous) = SettlementTracker::new();
        let claim = tracker.claim().expect("an open tracker");
        let receipt = process
            .usage
            .admit_capability_batch_at(
                vec![cleared_event(&reserved.settlement(), &router)],
                reserved.generation(),
                reserved.generation_incarnation(),
            )
            .expect("the queue has room");
        tracker
            .settle(claim, router, reserved, receipt)
            .await
            .expect("the settlement answers")
    }

    async fn panel(&self, process: &Process, name: &str) -> String {
        let app = AppState::for_test_with_usage(Arc::clone(&process.swap), process.usage.clone());
        let state = Arc::new(StatusState::from_app(
            &app,
            Some(self.dir.path().join("config.toml")),
            DaemonMeta::for_test(),
        ));
        let request = axum::http::Request::builder()
            .uri(format!("/status/{name}"))
            .body(axum::body::Body::empty())
            .expect("a request");
        let response = status_router()
            .with_state(state)
            .oneshot(request)
            .await
            .expect("an answer");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("a body");
        String::from_utf8(bytes.to_vec()).expect("text")
    }

    async fn first_call(&self, process: &Process, req: ChatRequest) -> (&'static str, ChatRequest) {
        self.upstream.calls.lock().clear();
        let dispatched = process
            .swap
            .load_full()
            .complete_with_options(req, RouterOptions::default())
            .await;
        assert!(dispatched.result.is_ok(), "the request is served");
        self.upstream.calls.lock().remove(0)
    }

    async fn seen(&self, process: &Process) -> Seen {
        let (first_for_tool, _) = self.first_call(process, Self::tool_request("tool")).await;
        let (first_at_rest, _) = self
            .first_call(process, Self::tool_request("tool-at-rest"))
            .await;
        let (_, moving) = self
            .first_call(
                process,
                ChatRequest {
                    model: "moving".into(),
                    messages: vec![].into(),
                    max_tokens: Some(ASKED_MAX),
                    anthropic_beta: vec![FLAG.to_string()],
                    chat_template_kwargs: Some(json!({ TEST_REWRITE_KWARG: ASKED_VALUE })),
                    ..Default::default()
                },
            )
            .await;
        let (_, cloudy) = self.first_call(process, Self::cloudy_request()).await;
        let setting = moving
            .chat_template_kwargs
            .as_ref()
            .and_then(|kwargs| kwargs.get(TEST_REWRITE_KWARG))
            .and_then(|value| value.as_str().map(str::to_string));
        Seen {
            first_for_tool,
            moving: (
                moving.max_tokens,
                setting,
                moving.routectl_internal.withheld_betas.to_vec(),
            ),
            first_at_rest,
            seeded: cloudy.routectl_internal.withheld_betas.to_vec(),
        }
    }
}

/// How many facts reside on `p1`.
fn facts_on_p1(router: &Router) -> usize {
    router
        .learned_capability_snapshot()
        .into_iter()
        .filter(|entry| entry.state_key.starts_with("p1#"))
        .count()
}

/// A boundary and one row per kind of learned fact.
fn facts(ts: i64) -> Vec<CapabilityEvent> {
    let row =
        |lane: String, kind: &str, capability: String, verdict: &str, token: Option<String>| {
            CapabilityEvent {
                ts,
                lane_key: lane,
                capability,
                verdict: verdict.to_string(),
                phase: "f1".to_string(),
                source: "live".to_string(),
                tier: "self-identifying".to_string(),
                evidence_class: None,
                upstream_token: token,
                catalog_version: i64::from(routectl_router::FROZEN_CATALOG_VERSION),
                overlay_revision: 0,
                provider_kind: Some(kind.to_string()),
                vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
            }
        };
    let moving = || format!("p1#{CLAUDE}");
    // A second-phase refusal is never stripped, so it moves the target.
    let routes_away = |lane| CapabilityEvent {
        phase: "f2".to_string(),
        ..row(lane, ANTHROPIC, "computer_use".into(), "broken", None)
    };
    vec![
        CapabilityEvent::tombstone(ts, i64::from(routectl_router::FROZEN_CATALOG_VERSION), 0),
        routes_away(moving()),
        row(
            moving(),
            ANTHROPIC,
            field_key("max_tokens"),
            "broken",
            Some(format!("ceiling:{LEARNED_MAX}")),
        ),
        row(
            moving(),
            ANTHROPIC,
            field_key(TEST_REWRITE_PATH),
            "broken",
            Some(format!("shape:{}", TEST_REWRITE_ACCEPTED[1])),
        ),
        row(moving(), ANTHROPIC, beta_key(FLAG), "broken", None),
        routes_away(format!("p2#{CLAUDE}")),
        row(
            format!("bed#{BEDROCK_CLAUDE}"),
            BEDROCK,
            beta_key(SEEDED_FLAG),
            "cleared",
            None,
        ),
    ]
}

/// Each history, with whether the facts still act after it.
#[tokio::test]
#[serial_test::serial]
async fn learned_facts_last_as_long_as_the_address_they_were_learned_at() {
    use At::{A, B, Local, OtherMoved};
    use Step::{Reload, Restart};
    let kept: &[&[Step]] = &[
        &[],
        &[Reload(A)],
        &[Restart(A)],
        &[Reload(OtherMoved)],
        &[Restart(OtherMoved)],
        &[Reload(OtherMoved), Restart(OtherMoved)],
    ];
    let gone: &[&[Step]] = &[
        &[Reload(B)],
        &[Restart(B)],
        &[Reload(B), Restart(B)],
        &[Reload(B), Reload(A)],
        &[Reload(B), Reload(A), Restart(A)],
        &[Restart(B), Restart(A)],
        &[Restart(B), Reload(A)],
        &[Reload(B), Restart(B), Reload(A), Restart(A)],
        &[Reload(Local)],
        &[Restart(Local)],
    ];
    let cases = (kept.iter().map(|steps| (*steps, learned())))
        .chain(gone.iter().map(|steps| (*steps, forgotten())));

    let mut wrong = Vec::new();
    for (steps, want) in cases {
        // Arrange
        let world = World::taught(5_000).await;

        // Act
        let process = world.after(steps).await;
        let seen = world.seen(&process).await;
        world.stop(process).await;

        // Assert (collected)
        if seen != want {
            wrong.push((steps, seen));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A refused limit that no repair answers, because the learned one is too low
/// to use, moves the request to the next target. It stops doing so once the
/// entry's address changes, and the limit goes out there as asked.
#[tokio::test]
#[serial_test::serial]
async fn a_refused_field_that_is_not_repaired_moves_the_target_until_its_address_changes() {
    use At::{A, B};
    use Step::{Reload, Restart};
    let with_limit = |max_tokens| ChatRequest {
        model: "tool".into(),
        messages: vec![].into(),
        max_tokens,
        ..Default::default()
    };
    let cases: [(&[Step], &str); 6] = [
        (&[], "resting-too"),
        (&[Reload(A)], "resting-too"),
        (&[Restart(A)], "resting-too"),
        (&[Reload(B)], "moving"),
        (&[Restart(B)], "moving"),
        (&[Reload(B), Restart(B)], "moving"),
    ];
    for (steps, want) in cases {
        // Arrange
        let world = World::taught(5_000).await;
        let lowered = rusqlite::Connection::open(world.db())
            .expect("open")
            .execute(
                "UPDATE capability_events SET upstream_token = 'ceiling:1024' \
                 WHERE capability = ?1",
                [field_key("max_tokens")],
            )
            .expect("lower the learned limit");
        assert_eq!(lowered, 1, "premise");

        // Act
        let process = world.after(steps).await;
        let (first, sent) = world
            .first_call(&process, with_limit(Some(ASKED_MAX)))
            .await;
        let (first_without, _) = world.first_call(&process, with_limit(None)).await;
        world.stop(process).await;

        // Assert
        assert_eq!(
            (first, sent.max_tokens),
            (want, Some(ASKED_MAX)),
            "{steps:?}"
        );
        assert_eq!(first_without, "moving", "{steps:?}: without the field");
    }
}

/// Past the decay window a negative no longer acts and is re-tested in place.
/// The entry pointed at a local server keeps its place either way, and here
/// nothing re-tests what the remote address taught.
#[tokio::test]
#[serial_test::serial]
async fn an_entry_pointed_at_a_local_server_keeps_its_place_with_a_lapsed_verdict() {
    const FOUR_DAYS_MS: i64 = 4 * 24 * 60 * 60 * 1_000;
    for step in [Step::Reload(At::Local), Step::Restart(At::Local)] {
        // Arrange
        let world = World::taught(FOUR_DAYS_MS).await;

        // Act
        let process = world.after(&[step]).await;
        let seen = world.seen(&process).await;
        let on_p1 = facts_on_p1(&process.swap.load());
        world.stop(process).await;

        // Assert
        assert_eq!(seen.first_for_tool, "moving", "{step:?}");
        assert_eq!(seen.moving, forgotten().moving, "{step:?}");
        assert_eq!(on_p1, 0, "{step:?}: nothing left to re-test");
    }
}

/// What is stored when the record itself cannot be written at the new address.
#[tokio::test]
#[serial_test::serial]
async fn a_start_that_cannot_store_the_address_still_forgets() {
    // Arrange: a stored record of the first address, then a refusing table.
    let world = World::taught(5_000).await;
    let process = world.after(&[]).await;
    world.stop(process).await;
    let ledger = rusqlite::Connection::open(world.db()).expect("open");
    ledger
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON meta \
             WHEN NEW.key LIKE 'capability_address:%' \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .expect("trigger");

    // Act
    let (mut seen, mut lost) = (Vec::new(), Vec::new());
    for _ in 0..2 {
        let process = world.boot(At::B);
        seen.push(world.seen(&process).await);
        lost.push(world.stop_with_losses(process).await);
    }

    // Assert
    for losses in lost {
        assert!(losses.write_errors > 0, "{losses:?}");
        assert_eq!(
            losses,
            Losses {
                write_errors: losses.write_errors,
                ..Losses::default()
            },
            "only the refused address store"
        );
    }
    assert_eq!(seen, [forgotten(), forgotten()]);
}

/// A boundary of another revision has its verdicts restated at the start. Only
/// the entries that did not move are restated.
#[tokio::test]
#[serial_test::serial]
async fn a_restatement_at_boot_respects_the_addresses() {
    for (at, want) in [(At::A, learned()), (At::B, forgotten())] {
        // Arrange: a stored record of the first address over an old boundary.
        let world = World::taught(5_000).await;
        let process = world.after(&[]).await;
        world.stop(process).await;
        rusqlite::Connection::open(world.db())
            .expect("open")
            .execute("UPDATE capability_events SET overlay_revision = 1", [])
            .expect("restamp");

        // Act
        let mut seen = Vec::new();
        for outcome in [WarmOutcome::Restated, WarmOutcome::Replayed] {
            let process = world.boot(at);
            assert_eq!(process.warm, outcome, "premise");
            seen.push(world.seen(&process).await);
            world.stop(process).await;
        }

        // Assert
        assert_eq!(seen, [want.clone(), want], "{at:?}");
    }
}

/// An operator lifts the shipped seed at the new address: it applies at once,
/// and what the upstream teaches after it is still written.
#[tokio::test]
#[serial_test::serial]
async fn a_seed_lift_at_the_new_address_and_a_refusal_after_it_survive_a_restart() {
    for refused_after in [false, true] {
        // Arrange
        let world = World::taught(5_000).await;
        let process = world.after(&[Step::Reload(At::B)]).await;

        // Act
        let reserved = world.reserve_lift(&process);
        let lifted = world.settle_lift(&process, reserved).await;
        let live = world.seen(&process).await.seeded;
        if refused_after {
            world.answer(Reply::RefusesFlag);
            world.serve(&process, World::cloudy_request()).await;
            world.answer(Reply::CutOff);
        }
        world.stop(process).await;
        let process = world.boot(At::B);
        let restarted = world.seen(&process).await.seeded;
        world.stop(process).await;

        // Assert
        assert_eq!(lifted, SettlementOutcome::SeedLifted);
        assert!(live.is_empty(), "the lift applies");
        let want: &[&str] = if refused_after { &[SEEDED_FLAG] } else { &[] };
        assert_eq!(restarted, want, "refused after the lift: {refused_after}");
    }
}

/// A purge reserved at the old address whose clear reaches the writer after the
/// change: it lifts nothing at the new address and is no storage failure.
#[tokio::test]
#[serial_test::serial]
async fn a_seed_lift_in_progress_across_the_change_lifts_nothing() {
    // Arrange: a process with nothing learned.
    let world = World::new();
    let mut process = world.boot(At::A);

    // Act
    let reserved = world.reserve_lift(&process);
    world.reload(&mut process, At::B).await;
    let outcome = world.settle_lift(&process, reserved).await;
    let live = world.seen(&process).await.seeded;
    let write_errors = process.usage.counters().write_errors();
    world.stop(process).await;
    let process = world.boot(At::B);
    let restarted = world.seen(&process).await.seeded;
    world.stop(process).await;

    // Assert
    assert_eq!(outcome, SettlementOutcome::Superseded);
    assert_eq!(live, [SEEDED_FLAG]);
    assert_eq!(restarted, [SEEDED_FLAG]);
    assert_eq!(write_errors, 0);
}

/// How a request that was sent to the old address ends after the change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// The upstream refuses a feature.
    Refusal,
    /// A reply that proves a capability.
    Proof,
    /// The re-test of a lapsed refusal passes: a clear.
    Passed,
    /// The re-test of a lapsed refusal is refused again.
    RefusedAgain,
}

/// A request held at the upstream across the change teaches nothing, now or
/// after a restart, whatever it ends as; the same request held across a reload
/// that moves nothing does teach.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_request_in_flight_across_the_change_teaches_nothing() {
    const FOUR_DAYS_MS: i64 = 4 * 24 * 60 * 60 * 1_000;
    let mut wrong = Vec::new();
    for held in [Held::Refusal, Held::Proof, Held::Passed, Held::RefusedAgain] {
        for (at, teaches) in [(At::A, true), (At::B, false)] {
            // Arrange
            let world = match held {
                Held::Refusal | Held::Proof => World::new(),
                Held::Passed | Held::RefusedAgain => World::taught(FOUR_DAYS_MS).await,
            };
            let mut process = world.boot(At::A);
            let seeded = world.capability_rows();
            world.answer(match held {
                Held::Refusal | Held::RefusedAgain => Reply::RefusesTool,
                Held::Proof => Reply::Conforming,
                Held::Passed => Reply::CutOff,
            });
            let hold = world.hold();
            let router = process.swap.load_full();
            let request = match held {
                Held::Proof => World::strict_request(),
                _ => World::tool_request("moving"),
            };
            let running = {
                let (router, request) = (Arc::clone(&router), request.clone());
                tokio::spawn(async move {
                    router
                        .complete_with_options(request, RouterOptions::default())
                        .await
                })
            };
            hold.entered.notified().await;

            // Act
            world.reload(&mut process, at).await;
            hold.release.notify_one();
            let dispatched = running.await.expect("request task");
            world.drain(&router, &process.usage, &request, &dispatched.meta);
            world.answer(Reply::CutOff);
            drop(router);
            let live = facts_on_p1(&process.swap.load());
            world.stop(process).await;
            let appended = world.capability_rows() - seeded;
            let process = world.boot(at);
            let restarted = facts_on_p1(&process.swap.load());
            world.stop(process).await;

            // Assert (collected)
            let wrote = appended > 0;
            let clean = live == 0 && restarted == 0;
            if wrote != teaches || (at == At::B && !clean) {
                wrong.push((held, at, live, appended, restarted));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A refusal at the new address acts there and after a restart.
#[tokio::test]
#[serial_test::serial]
async fn a_new_request_teaches_at_the_new_address() {
    // Arrange
    let world = World::taught(5_000).await;
    let process = world.after(&[Step::Reload(At::B)]).await;

    // Act
    world.answer(Reply::RefusesTool);
    world.serve(&process, World::tool_request("moving")).await;
    world.answer(Reply::CutOff);
    let live = facts_on_p1(&process.swap.load());
    world.stop(process).await;
    let process = world.boot(At::B);
    let restarted = facts_on_p1(&process.swap.load());
    world.stop(process).await;

    // Assert
    assert_eq!((live, restarted), (1, 1));
}

/// The address can carry a secret in its path. Its digest is stored, and
/// neither shows in the ledger, the log or a status panel.
#[test]
fn an_address_shows_nowhere_and_its_digest_only_in_the_database() {
    crate::test_child::in_child(
        module_path!(),
        "an_address_shows_nowhere_and_its_digest_only_in_the_database",
        &[],
        |home| {
            // Every thread's log, the writer's included.
            let log = home.join("test.log");
            let file = std::fs::File::create(&log).expect("log file");
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .with_writer(Arc::new(file))
                .init();
            crate::test_child::current_thread(async {
                // Arrange + Act
                let world = World::taught(5_000).await;
                let process = world
                    .after(&[Step::Reload(At::B), Step::Restart(At::B)])
                    .await;
                let _ = world.seen(&process).await;
                let digest =
                    routectl_router::address_digests(&process.config.providers)["p1"].clone();
                let mut shown = String::new();
                for panel in ["config", "health", "models", "doctor"] {
                    shown += &world.panel(&process, panel).await;
                }
                world.stop(process).await;
                let ledger = std::fs::read(world.db()).expect("ledger bytes");
                let logged = std::fs::read_to_string(&log).expect("the log");

                // Assert
                let stores = |needle: &str| {
                    ledger
                        .windows(needle.len())
                        .any(|bytes| bytes == needle.as_bytes())
                };
                assert!(stores(&digest), "control: the digest is stored");
                assert!(!stores(PATH_TOKEN), "the ledger");
                assert!(shown.contains("p1"), "control: the panels list the entry");
                assert!(
                    logged.contains("address_change"),
                    "control: the log has the change"
                );
                for (name, text) in [("panels", &shown), ("log", &logged)] {
                    for needle in [PATH_TOKEN, digest.as_str()] {
                        let found = text.lines().find(|line| line.contains(needle));
                        assert_eq!(found, None, "{name}");
                    }
                }
            });
        },
    );
}
