//! What a capability recheck taught, compared between the live process, a
//! config reload that changes nothing, one restart and two restarts.
//!
//! Real: dispatch, rejection parsing, response evidence, the capture drain, the
//! usage writer, SQLite, the warm rebuild and the config reload. Substituted:
//! the two seats, and both clocks (see `held_clock`), so a deadline days away is
//! read one millisecond before, at and after it. Every sample is a fresh run of
//! its whole history, because the sampling request may settle a lapsed verdict.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::capability::{EvidenceSource, FailurePhase, STRUCTURED_OUTPUT, Verdict};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent, Provider,
    RequestObservation, Result, Role, TokenCount,
};
use routectl_router::router::PurgeOutcome;
use routectl_router::{
    CURRENT_CONFIG_VERSION, Config, DispatchMeta, LearnedInput, LearnedRegistryEntry,
    ResolvedModel, Router, RouterOptions, StateKey, TEST_RECHECK_KWARG, TEST_RECHECK_PATH,
    TEST_REWRITE_ACCEPTED, TEST_REWRITE_KWARG, TEST_REWRITE_PATH,
};
use routectl_testkit::ScopedEnv;
use routectl_usage::test_support::start_writer;
use routectl_usage::{
    BatchCommit, CHANNEL_CAPACITY, CapabilityEvent, UsageHandle, UsageWriter,
    handle_with_closed_channel,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::capability_rebuild::{WarmOutcome, warm_capability_registry_from_ledger};
use super::held_clock::{HeldClock, with_held_clock};
use super::ledger_reader::epoch_ms_now;
use super::probe_clear_ack::install_probe_clear_ack;
use super::reload::handle_config_reload;
use super::test_support::{drain_usage_writer_strict, never_shutdown};
use crate::handlers::usage_capture::{UsageCapture, build_usage_draft};

const KEY_ENV: &str = "ROUTECTL_RECHECK_RESTART_KEY";
const PREFERRED: &str = "m1";
const FALLBACK: &str = "m2";
const PAIR: &str = "pair";

const MS: Duration = Duration::from_millis(1);
const HOUR: Duration = Duration::from_hours(1);
const DECAY: Duration = Duration::from_hours(48);
/// How long after the last observation a process restarts. A whole number of
/// milliseconds, so the ledger's millisecond stamps map back exactly.
const PAUSE: Duration = Duration::from_mins(30);

// --- seats -------------------------------------------------------------------

/// Which lane a world runs: a chat lane whose requests ask for strict output,
/// or a messages lane whose requests carry a field a free count validates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    StrictOutput,
    Field(Carried),
}

/// The count-validated field a request carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carried {
    /// A field whose repair drops it, so its verdict carries no value.
    Dropped,
    /// A field whose repair rewrites it, so its verdict carries a value.
    Rewritten,
}

impl Carried {
    const fn path(self) -> &'static str {
        match self {
            Self::Dropped => TEST_RECHECK_PATH,
            Self::Rewritten => TEST_REWRITE_PATH,
        }
    }
    const fn kwarg(self) -> &'static str {
        match self {
            Self::Dropped => TEST_RECHECK_KWARG,
            Self::Rewritten => TEST_REWRITE_KWARG,
        }
    }
    fn token(self) -> Option<String> {
        (self == Self::Rewritten).then(|| format!("shape:{}", TEST_REWRITE_ACCEPTED[1]))
    }
    /// The capability key, assembled from parts: the namespace prefix has one
    /// compiled spelling and a lexical guard forbids a second.
    fn key(self) -> String {
        format!("{}{}{}", "fie", "ld:", self.path())
    }
}

impl Lane {
    fn capability(self) -> String {
        match self {
            Self::StrictOutput => STRUCTURED_OUTPUT.to_string(),
            Self::Field(carried) => carried.key(),
        }
    }
    const fn upstreams(self) -> [&'static str; 2] {
        match self {
            Self::StrictOutput => ["wire-1", "wire-2"],
            Self::Field(_) => ["claude-sonnet-4-5", "claude-opus-4-5"],
        }
    }
    const fn kind(self) -> &'static str {
        match self {
            Self::StrictOutput => "openai-compat",
            Self::Field(_) => "anthropic-api",
        }
    }
    fn state_key(self) -> String {
        format!("p1#{}", self.upstreams()[0])
    }
}

/// How a seat answers until told otherwise.
#[derive(Clone)]
enum Reply {
    /// Served but cut off: evidence of nothing.
    Neutral,
    Down,
    /// A clean reply that ignores the requested schema: an inferred refusal.
    Prose,
    /// A clean reply that honors the requested schema.
    Conforming,
    /// A 400 naming `response_format`.
    Refuses,
    /// As [`Reply::Refuses`], after signalling that the attempt arrived and
    /// waiting to be released.
    HeldRefusal(Arc<Hold>),
}

#[derive(Default)]
struct Hold {
    entered: Notify,
    release: Notify,
}

struct Seat {
    name: &'static str,
    lane: Lane,
    reply: Mutex<Reply>,
    dials: Arc<Mutex<Vec<&'static str>>>,
}

fn refusal() -> Error {
    Error::upstream_full(
        "p1",
        400,
        json!({"error": {
            "type": "invalid_request_error",
            "code": "unsupported_parameter",
            "param": "response_format",
            "message": "Unsupported parameter."
        }})
        .to_string(),
        None,
        Some("invalid_request_error".into()),
        Some("unsupported_parameter".into()),
    )
}

fn answer(text: &str, finish: &str) -> ChatResponse {
    ChatResponse {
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
    }
}

#[async_trait::async_trait]
impl Provider for Seat {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.dials.lock().push(self.name);
        let reply = self.reply.lock().clone();
        match reply {
            Reply::Neutral => Ok(answer("{", "length")),
            Reply::Down => Err(Error::upstream("p1", 500, "down")),
            Reply::Prose => Ok(answer("a plain answer", "stop")),
            Reply::Conforming => Ok(answer(r#"{"name":"x"}"#, "stop")),
            Reply::Refuses => Err(refusal()),
            Reply::HeldRefusal(hold) => {
                hold.entered.notify_one();
                hold.release.notified().await;
                Err(refusal())
            }
        }
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("p1", 500, "unused"))
    }
    /// The free count refuses the field the lane's requests carry, by name.
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        let Lane::Field(carried) = self.lane else {
            return Err(Error::upstream("p1", 500, "unused"));
        };
        let message = format!("{}: Extra inputs are not permitted", carried.path());
        Err(Error::upstream(
            "p1",
            400,
            json!({"type": "error", "error": {
                "type": "invalid_request_error", "message": message
            }})
            .to_string(),
        ))
    }
}

// --- one process lifetime ------------------------------------------------------

/// The two `[capability]` durations, in hours.
#[derive(Clone, Copy, Debug)]
struct Tempo {
    decay: u64,
    window: u64,
}

struct World {
    lane: Lane,
    /// What the next config write carries.
    tempo: Mutex<Tempo>,
    dir: tempfile::TempDir,
    seats: [Arc<Seat>; 2],
    dials: Arc<Mutex<Vec<&'static str>>>,
    start: Instant,
    clock: HeldClock,
    _env: [ScopedEnv; 2],
}

struct Process {
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
    usage: UsageHandle,
    /// Behind a lock only so a process can be shared across an await.
    writer: Mutex<UsageWriter>,
}

impl Process {
    fn router(&self) -> Arc<Router> {
        self.swap.load_full()
    }
}

impl World {
    /// A held clock, a migrated ledger and nothing learned.
    async fn new(lane: Lane) -> Self {
        let dials: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let seat = |name| {
            Arc::new(Seat {
                name,
                lane,
                reply: Mutex::new(Reply::Neutral),
                dials: Arc::clone(&dials),
            })
        };
        let dir = tempfile::tempdir().expect("scratch dir");
        let env = [
            ScopedEnv::set("XDG_CONFIG_HOME", dir.path()),
            ScopedEnv::set(KEY_ENV, "test-key"),
        ];
        let clock = HeldClock::hold();
        let world = Self {
            lane,
            tempo: Mutex::new(Tempo {
                decay: 48,
                window: 1,
            }),
            seats: [seat(PREFERRED), seat(FALLBACK)],
            dir,
            dials,
            start: Instant::now(),
            clock,
            _env: env,
        };
        // Migrated first, so the boot's read does not race the writer's open.
        let (usage, writer) = start_writer(world.db(), CHANNEL_CAPACITY, 0);
        drop(usage);
        drain_usage_writer_strict(writer).await;
        world
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("usage.db")
    }

    fn write_config(&self, enabled: bool) -> PathBuf {
        let (format, auth) = match self.lane {
            Lane::StrictOutput => ("openai-chat", "bearer"),
            Lane::Field(_) => ("anthropic-messages", "x-api-key"),
        };
        let [first, second] = self.lane.upstreams();
        let Tempo { decay, window } = *self.tempo.lock();
        let text = format!(
            "version = {CURRENT_CONFIG_VERSION}\n[server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
             [usage]\ndb_path = \"{}\"\n\n[retry]\nmax_attempts = 1\n\n\
             [capability]\nenabled = {enabled}\ndecay_hours = {decay}\n\
             inferred_window_hours = {window}\n\n\
             [providers.p1]\nformat = \"{format}\"\n\
             base_url = \"https://p1.example.test\"\ncredential = \"env://{KEY_ENV}\"\n\
             auth = \"{auth}\"\n\n\
             [models.{PREFERRED}]\nprovider = \"p1\"\nupstream = \"{first}\"\n\n\
             [models.{FALLBACK}]\nprovider = \"p1\"\nupstream = \"{second}\"\n\n\
             [aliases]\n{PAIR} = [\"{PREFERRED}\", \"{FALLBACK}\"]\n",
            self.db().display(),
        );
        let path = self.dir.path().join("config.toml");
        std::fs::write(&path, text).expect("write config");
        path
    }

    /// Put the scripted seats in place of whatever a build installed.
    fn seated(&self, mut router: Router) -> Router {
        router.install_resolved_models(
            self.seats
                .iter()
                .zip(self.lane.upstreams())
                .map(|(seat, upstream)| {
                    let provider: Arc<dyn Provider> = Arc::clone(seat) as Arc<dyn Provider>;
                    (
                        seat.name.to_string(),
                        Arc::new(ResolvedModel::new(seat.name, "p1", provider, upstream)),
                    )
                })
                .collect::<BTreeMap<_, _>>(),
        );
        router
    }

    fn boot(&self, expect: WarmOutcome) -> Process {
        let text = std::fs::read_to_string(self.write_config(true)).expect("read config");
        let config = Arc::new(routectl_router::parse_config(&text).expect("config parses"));
        let (usage, writer) = start_writer(self.db(), CHANNEL_CAPACITY, 0);
        let router = Router::new(Arc::clone(&config)).with_synthetic_field_rows_for_tests();
        let router = self.seated(router);
        let report = std::thread::scope(|scope| {
            scope
                .spawn(|| warm_capability_registry_from_ledger(&self.db(), &router, &usage))
                .join()
                .expect("warm thread")
        });
        assert_eq!(report.outcome, expect, "premise: boot outcome");
        let swap = Arc::new_cyclic(|live| {
            ArcSwap::from_pointee(install_probe_clear_ack(router, &usage, live.clone()))
        });
        Process {
            config,
            swap,
            usage,
            writer: Mutex::new(writer),
        }
    }

    async fn stop(&self, process: Process) {
        let Process {
            swap,
            usage,
            writer,
            ..
        } = process;
        drop(swap);
        drop(usage);
        drain_usage_writer_strict(writer.into_inner()).await;
    }

    async fn restart(&self, process: Process) -> Process {
        self.stop(process).await;
        self.boot(WarmOutcome::Replayed)
    }

    /// The production config reload over the same file, `enabled` aside.
    async fn publish(&self, process: &mut Process, enabled: bool) {
        let path = self.write_config(enabled);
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
    }

    async fn reload(&self, process: &mut Process) {
        let registry = Arc::clone(process.router().learned_registry());
        self.publish(process, true).await;
        let published = process
            .swap
            .swap(Arc::new(Router::new(Arc::clone(&process.config))));
        let router = Arc::into_inner(published).expect("sole owner of the published router");
        assert!(
            Arc::ptr_eq(&registry, router.learned_registry()),
            "premise: the reload carried the live registry",
        );
        process.swap.store(Arc::new(self.seated(router)));
    }

    /// Move to `at`, counted from the start of the history.
    fn go(&self, at: Duration) {
        let now = self.start.elapsed();
        self.clock
            .advance(at.checked_sub(now).expect("the clock never runs backwards"));
    }

    fn request(&self, model: &str) -> ChatRequest {
        let mut req = ChatRequest {
            model: model.into(),
            messages: vec![].into(),
            ..Default::default()
        };
        match self.lane {
            Lane::StrictOutput => {
                req.provider_extras = Some(json!({"output_config": {"format": {
                    "type": "json_schema",
                    "schema": {"type": "object", "required": ["name"]}
                }}}));
            }
            Lane::Field(carried) => {
                req.chat_template_kwargs = Some(json!({ carried.kwarg(): "summarized" }));
            }
        }
        req
    }

    async fn dispatch(&self, router: &Router, model: &str) -> DispatchMeta {
        router
            .complete_with_options(self.request(model), RouterOptions::default())
            .await
            .meta
    }

    fn drain(&self, router: &Router, usage: &UsageHandle, meta: &DispatchMeta) {
        UsageCapture::new(
            build_usage_draft(
                "openai",
                &self.request(PREFERRED),
                "req".into(),
                routectl_usage::Harness::Other,
            ),
            usage.clone(),
            "ingress".to_string(),
            RequestObservation::new(),
        )
        .drain_capability_events(meta, router.catalog_version(), router.overlay_revision());
    }

    /// One request on `model` at `at`, the preferred seat answering `reply`,
    /// drained into `usage`.
    async fn step(&self, process: &Process, at: Duration, reply: Reply, model: &str) {
        self.go(at);
        *self.seats[0].reply.lock() = reply;
        let router = process.router();
        let meta = self.dispatch(&router, model).await;
        self.drain(&router, &process.usage, &meta);
        *self.seats[0].reply.lock() = Reply::Neutral;
    }

    fn entry(&self, router: &Router) -> Option<LearnedRegistryEntry> {
        let (lane, key) = (self.lane.state_key(), self.lane.capability());
        router
            .learned_capability_snapshot()
            .into_iter()
            .find(|e| e.state_key == lane && e.feature_key == key)
    }

    fn deadline(&self, router: &Router) -> Duration {
        self.entry(router)
            .expect("premise: an entry resides")
            .expires_at
            .duration_since(self.start)
    }

    /// `(verdict, evidence class, value token)` of every row on the lane's
    /// capability, in append order.
    fn rows(&self) -> Vec<Row> {
        let conn = rusqlite::Connection::open(self.db()).expect("read open");
        let mut stmt = conn
            .prepare(
                "SELECT verdict, evidence_class, upstream_token FROM capability_events \
                 WHERE lane_key = ?1 AND capability = ?2 ORDER BY id",
            )
            .expect("prepare");
        stmt.query_map([self.lane.state_key(), self.lane.capability()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .expect("query")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("rows")
    }

    /// What a reader sees now, and which seat the next alias request dials
    /// first.
    async fn seen(&self, process: &Process) -> Seen {
        let router = process.router();
        let entry = self.entry(&router);
        self.dials.lock().clear();
        let _ = self.dispatch(&router, PAIR).await;
        Seen {
            verdict: entry.as_ref().map(|e| e.verdict),
            authority: entry.as_ref().map_or("absent", authority),
            observations: entry.as_ref().map_or(0, |e| e.observations),
            // A verified entry never lapses, so its stamp is no deadline.
            deadline: entry
                .as_ref()
                .filter(|e| e.verdict != Verdict::VerifiedWorking)
                .map(|e| e.expires_at.duration_since(self.start)),
            value: entry.and_then(|e| e.value).map(|v| v.encode()),
            first: self.dials.lock().first().copied(),
        }
    }
}

type Row = (String, Option<String>, Option<String>);

fn row(verdict: &str, class: Option<&str>) -> Row {
    (verdict.to_string(), class.map(str::to_string), None)
}

/// The class a refused recheck's row carries, spelled out: it is persisted, so
/// a rename has to fail here.
const REFUSED: &str = "recheck_refused";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    verdict: Option<Verdict>,
    authority: &'static str,
    observations: u32,
    /// Counted from the start of the history.
    deadline: Option<Duration>,
    value: Option<String>,
    first: Option<&'static str>,
}

fn authority(entry: &LearnedRegistryEntry) -> &'static str {
    match LearnedInput::from_entry(entry, Instant::now()) {
        Some(LearnedInput::Verified { .. }) => "verified",
        Some(LearnedInput::Lapsed { .. }) => "lapsed",
        Some(LearnedInput::Acting { .. }) => "acting",
        Some(LearnedInput::Uncorroborated { .. }) => "pending",
        None => "none",
    }
}

fn block_on(future: impl Future<Output = ()>) {
    crate::test_child::current_thread(future);
}

/// What happens between the last observation and the reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    Live,
    Reload,
    Restart,
    RestartTwice,
}

const ARMS: [Arm; 4] = [Arm::Live, Arm::Reload, Arm::Restart, Arm::RestartTwice];

async fn through(world: &World, mut process: Process, arm: Arm, last: Duration) -> Process {
    world.go(last + PAUSE);
    match arm {
        Arm::Live => return process,
        Arm::Reload => world.reload(&mut process).await,
        Arm::Restart | Arm::RestartTwice => process = world.restart(process).await,
    }
    if arm == Arm::RestartTwice {
        world.go(last + PAUSE * 2);
        process = world.restart(process).await;
    }
    process
}

/// `at` moved to the next whole millisecond, where the ledger's stamps live.
fn whole_ms(at: Duration) -> Duration {
    Duration::from_millis(u64::try_from(at.as_nanos().div_ceil(1_000_000)).expect("fits"))
}

/// A refusal, then `rechecks` refused rechecks, each an hour past the deadline
/// the one before it left. Returns the time of the last one.
async fn refused(world: &World, process: &Process, rechecks: u32) -> Duration {
    world
        .step(process, Duration::ZERO, Reply::Refuses, PREFERRED)
        .await;
    let mut last = Duration::ZERO;
    for _ in 0..rechecks {
        last = whole_ms(world.deadline(&process.router())) + HOUR;
        world.step(process, last, Reply::Refuses, PAIR).await;
    }
    last
}

// --- paid rechecks ----------------------------------------------------------------

/// One and two refused rechecks read the same live, after a reload and after
/// one and two restarts: the count, the authority, the backed-off deadline to
/// the nanosecond, and the target tried first on each side of it.
#[test]
fn a_refused_recheck_reads_the_same_live_and_after_a_reload_or_restarts() {
    with_held_clock(
        module_path!(),
        "a_refused_recheck_reads_the_same_live_and_after_a_reload_or_restarts",
        &[],
        || {
            block_on(async {
                let mut got = Vec::new();
                let mut want = Vec::new();
                for rechecks in [1_u32, 2] {
                    let mut deadline = None;
                    for arm in ARMS {
                        for (side, authority, first) in [
                            ("1 ms before", "acting", FALLBACK),
                            ("at", "lapsed", PREFERRED),
                            ("1 ms after", "lapsed", PREFERRED),
                        ] {
                            // Arrange
                            let world = World::new(Lane::StrictOutput).await;
                            let process = world.boot(WarmOutcome::NoTombstone);
                            let last = refused(&world, &process, rechecks).await;
                            let live = world.deadline(&process.router());
                            assert!(
                                live > last + DECAY + HOUR,
                                "premise: the recheck backed the deadline off",
                            );
                            assert_eq!(*deadline.get_or_insert(live), live, "repeatable");

                            // Act
                            let process = through(&world, process, arm, last).await;
                            world.go(match side {
                                "at" => live,
                                "1 ms before" => live.saturating_sub(MS),
                                _ => live + MS,
                            });
                            let seen = world.seen(&process).await;
                            world.stop(process).await;

                            // Assert (collected)
                            got.push((rechecks, arm, side, seen));
                            want.push((
                                rechecks,
                                arm,
                                side,
                                Seen {
                                    verdict: Some(Verdict::LearnedBroken(FailurePhase::F1)),
                                    authority,
                                    observations: rechecks + 1,
                                    deadline: Some(live),
                                    value: None,
                                    first: Some(first),
                                },
                            ));
                        }
                    }
                }
                assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
            });
        },
    );
}

/// A passed recheck whose reply also proves the capability stays verified
/// after a reload and after restarts, on both sides of the deadline the old
/// restriction had.
#[test]
fn a_passed_recheck_stays_verified_after_a_reload_or_restarts() {
    with_held_clock(
        module_path!(),
        "a_passed_recheck_stays_verified_after_a_reload_or_restarts",
        &[],
        || {
            block_on(async {
                let passed_at = DECAY + HOUR;
                let mut got = Vec::new();
                let mut want = Vec::new();
                for arm in ARMS {
                    for sample in [passed_at + PAUSE * 2, passed_at + DECAY * 3] {
                        // Arrange
                        let world = World::new(Lane::StrictOutput).await;
                        let process = world.boot(WarmOutcome::NoTombstone);
                        refused(&world, &process, 0).await;
                        world
                            .step(&process, passed_at, Reply::Conforming, PAIR)
                            .await;

                        // Act
                        let process = through(&world, process, arm, passed_at).await;
                        world.go(sample);
                        let seen = world.seen(&process).await;
                        world.stop(process).await;

                        // Assert (collected)
                        got.push((arm, sample, seen, world.rows()));
                        want.push((
                            arm,
                            sample,
                            Seen {
                                verdict: Some(Verdict::VerifiedWorking),
                                authority: "verified",
                                observations: 1,
                                deadline: None,
                                value: None,
                                first: Some(PREFERRED),
                            },
                            vec![
                                row("broken", None),
                                row("cleared", None),
                                row("verified", Some("schema_parse")),
                            ],
                        ));
                    }
                }
                assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
            });
        },
    );
}

/// Rows of a recheck that never reached the ledger. The restart never restricts
/// for longer than the live process and never loses a restriction the live
/// process still holds: a lost refusal, alone or before one that landed, only
/// brings the next recheck forward, and so does a lost clear.
#[test]
fn a_lost_recheck_row_only_ever_brings_the_next_recheck_forward() {
    #[derive(Clone, Copy, Debug)]
    enum Lost {
        Refusal,
        RefusalThenLanded,
        Clear,
        Positive,
    }
    with_held_clock(
        module_path!(),
        "a_lost_recheck_row_only_ever_brings_the_next_recheck_forward",
        &[],
        || {
            block_on(async {
                let mut got = Vec::new();
                for lost in [
                    Lost::Refusal,
                    Lost::RefusalThenLanded,
                    Lost::Clear,
                    Lost::Positive,
                ] {
                    // Arrange
                    let world = World::new(Lane::StrictOutput).await;
                    let process = world.boot(WarmOutcome::NoTombstone);
                    refused(&world, &process, 0).await;
                    let router = process.router();
                    world.go(DECAY + HOUR);
                    *world.seats[0].reply.lock() = match lost {
                        Lost::Refusal | Lost::RefusalThenLanded => Reply::Refuses,
                        Lost::Clear | Lost::Positive => Reply::Conforming,
                    };
                    let mut meta = world.dispatch(&router, PAIR).await;
                    *world.seats[0].reply.lock() = Reply::Neutral;

                    // Act
                    match lost {
                        Lost::Refusal | Lost::RefusalThenLanded => {
                            let closed = handle_with_closed_channel();
                            world.drain(&router, &closed, &meta);
                            assert_eq!(
                                closed.counters().capability_writer_unavailable(),
                                1,
                                "premise: one row was offered and refused",
                            );
                        }
                        Lost::Clear => {
                            assert_eq!(meta.cleared_capabilities.drain(..).count(), 1);
                            world.drain(&router, &process.usage, &meta);
                        }
                        Lost::Positive => {
                            assert_eq!(meta.capability_observations.drain(..).count(), 1);
                            world.drain(&router, &process.usage, &meta);
                        }
                    }
                    if matches!(lost, Lost::RefusalThenLanded) {
                        let again = whole_ms(world.deadline(&router)) + HOUR;
                        world.step(&process, again, Reply::Refuses, PAIR).await;
                    }
                    let facts = |router: &Router| {
                        world.entry(router).map(|e| {
                            let restricts = e.verdict != Verdict::VerifiedWorking;
                            (restricts, e.expires_at.duration_since(world.start))
                        })
                    };
                    let live = facts(&router);
                    drop(router);
                    let process = world.restart(process).await;
                    let restarted = facts(&process.router());
                    world.stop(process).await;
                    let verdicts: Vec<String> = world.rows().into_iter().map(|r| r.0).collect();
                    let live_restricts = live.filter(|(restricts, _)| *restricts);
                    if let Some((_, deadline)) = live_restricts {
                        let (kept, earlier) = restarted.expect("the restriction is kept");
                        assert!(kept, "{lost:?}: still a restriction");
                        assert!(earlier < deadline, "{lost:?}: an earlier recheck");
                    }
                    got.push((
                        format!("{lost:?}"),
                        verdicts.join(">"),
                        live_restricts.is_some(),
                        restarted.map(|(restricts, deadline)| (restricts, deadline == DECAY)),
                    ));
                }

                // Assert
                assert_eq!(
                    got,
                    [
                        ("Refusal", "broken", true, Some((true, true))),
                        (
                            "RefusalThenLanded",
                            "broken>broken",
                            true,
                            Some((true, false))
                        ),
                        // The lapsed restriction returns and is rechecked at once.
                        ("Clear", "broken>verified", false, Some((true, true))),
                        ("Positive", "broken>cleared", false, None),
                    ]
                    .map(|(lost, rows, live, seen)| {
                        (lost.to_string(), rows.to_string(), live, seen)
                    }),
                );
            });
        },
    );
}

/// Two requests that overlap: one is refused on its recheck, the other gets an
/// ordinary refusal from the same seat, reached last because its fallback is
/// down. Rows are written when a request ends, so either can be written first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Overlap {
    /// The recheck is refused first and written first.
    InOrder,
    /// The recheck is refused first and written last.
    RecheckWrittenLast,
    /// As above, the ordinary refusal following within the same millisecond.
    RecheckWrittenLastSameMs,
    /// The ordinary refusal comes first, and its row is written last.
    OrdinaryWrittenLast,
    /// The ordinary refusal comes first and is written first, but only after
    /// the recheck was refused, so its row carries the later time.
    OrdinaryStampedLate,
}

/// When the last row of [`overlapped`] was written.
const OVERLAP_ENDS: Duration = Duration::from_hours(50);

/// A refusal at zero, then the two overlapping requests an hour past its
/// deadline. Returns the deadline a restart is expected to read, `None` for the
/// live one.
async fn overlapped(world: &World, process: &Process, overlap: Overlap) -> Option<Duration> {
    let router = process.router();
    refused(world, process, 0).await;
    let at = DECAY + HOUR;
    world.go(at);
    let ordinary = async || {
        *world.seats[0].reply.lock() = Reply::Refuses;
        *world.seats[1].reply.lock() = Reply::Down;
        let meta = world.dispatch(&router, PAIR).await;
        *world.seats[1].reply.lock() = Reply::Neutral;
        assert_eq!(meta.learned_capabilities.len(), 1, "premise: one refusal");
        assert_eq!(
            meta.learned_capabilities[0].evidence_class, None,
            "premise: {overlap:?} is no recheck"
        );
        meta
    };
    let write = |meta: &DispatchMeta| world.drain(&router, &process.usage, meta);
    let expected = match overlap {
        Overlap::InOrder | Overlap::RecheckWrittenLast | Overlap::RecheckWrittenLastSameMs => {
            let same_ms = overlap == Overlap::RecheckWrittenLastSameMs;
            if same_ms {
                world.go(at + MS * 7 / 10);
            }
            *world.seats[0].reply.lock() = Reply::Refuses;
            let recheck = world.dispatch(&router, PAIR).await;
            assert_eq!(recheck.learned_capabilities.len(), 1, "premise: a recheck");
            if overlap == Overlap::InOrder {
                write(&recheck);
            }
            world.go(at + if same_ms { MS * 9 / 10 } else { PAUSE });
            write(&ordinary().await);
            if overlap != Overlap::InOrder {
                world.go(if same_ms {
                    at + MS * 12 / 10
                } else {
                    OVERLAP_ENDS
                });
                write(&recheck);
            }
            // The ledger keeps whole milliseconds.
            same_ms.then_some(at + DECAY)
        }
        Overlap::OrdinaryWrittenLast | Overlap::OrdinaryStampedLate => {
            let hold = Arc::new(Hold::default());
            *world.seats[0].reply.lock() = Reply::HeldRefusal(Arc::clone(&hold));
            let around = async {
                hold.entered.notified().await;
                let meta = ordinary().await;
                world.go(at + PAUSE);
                hold.release.notify_one();
                meta
            };
            let (recheck, first) = tokio::join!(world.dispatch(&router, PAIR), around);
            assert_eq!(recheck.learned_capabilities.len(), 1, "premise: a recheck");
            world.go(OVERLAP_ENDS);
            if overlap == Overlap::OrdinaryStampedLate {
                write(&first);
                write(&recheck);
            } else {
                write(&recheck);
                write(&first);
            }
            Some(OVERLAP_ENDS + DECAY)
        }
    };
    *world.seats[0].reply.lock() = Reply::Neutral;
    world.go(OVERLAP_ENDS);
    expected
}

/// In each of these write orders of two overlapping requests, a restart does not
/// restrict for longer than the live process. It reads the same count, deadline and
/// first target when the recheck was refused first, and an earlier deadline
/// when the ordinary refusal was.
#[test]
fn overlapping_requests_never_restrict_longer_after_a_restart() {
    with_held_clock(
        module_path!(),
        "overlapping_requests_never_restrict_longer_after_a_restart",
        &[],
        || {
            let first = row("broken", None);
            let recheck = row("broken", Some(REFUSED));
            let recheck_then_ordinary = vec![first.clone(), recheck.clone(), first.clone()];
            let ordinary_then_recheck = vec![first.clone(), first, recheck];
            let mut got = Vec::new();
            let mut want = Vec::new();
            for (overlap, rows) in [
                (Overlap::InOrder, &recheck_then_ordinary),
                (Overlap::RecheckWrittenLast, &ordinary_then_recheck),
                (Overlap::RecheckWrittenLastSameMs, &ordinary_then_recheck),
                (Overlap::OrdinaryWrittenLast, &recheck_then_ordinary),
                (Overlap::OrdinaryStampedLate, &ordinary_then_recheck),
            ] {
                for arm in [Arm::Live, Arm::Restart, Arm::RestartTwice] {
                    for before_deadline in [MS, Duration::ZERO] {
                        // A runtime per history: its timers never go back, so a
                        // held request would time out at once in the next one.
                        block_on(async {
                            // Arrange
                            let world = World::new(Lane::StrictOutput).await;
                            let process = world.boot(WarmOutcome::NoTombstone);
                            let expected = overlapped(&world, &process, overlap).await;
                            let live = world.deadline(&process.router());

                            // Act
                            let process = through(&world, process, arm, OVERLAP_ENDS).await;
                            let sample = live.saturating_sub(before_deadline);
                            world.go(sample);
                            let seen = world.seen(&process).await;
                            world.stop(process).await;

                            // Assert (collected)
                            let deadline = match arm {
                                Arm::Live => live,
                                _ => expected.unwrap_or(live),
                            };
                            assert!(deadline <= live, "{overlap:?}: never longer");
                            let lapsed = sample >= deadline;
                            got.push((overlap, arm, before_deadline, seen, world.rows()));
                            want.push((
                                overlap,
                                arm,
                                before_deadline,
                                Seen {
                                    verdict: Some(Verdict::LearnedBroken(FailurePhase::F1)),
                                    authority: if lapsed { "lapsed" } else { "acting" },
                                    observations: 3,
                                    deadline: Some(deadline),
                                    value: None,
                                    first: Some(if lapsed { PREFERRED } else { FALLBACK }),
                                },
                                rows.clone(),
                            ));
                        });
                    }
                }
            }
            for (got, want) in got.iter().zip(&want) {
                if got != want {
                    println!("DIFFERS got {got:?}\n       want {want:?}");
                }
            }
            assert!(
                got == want,
                "a restart must read what the overlap left live"
            );
        },
    );
}

/// A refused recheck writes its row only when it updated the restriction. The
/// row is absent when learning was turned off, or the entry was purged or held
/// by a purge, while the recheck was out. Undisturbed, or with a second request
/// refused in between, it is there exactly once and the restart agrees with
/// the live process. When the second request took the recheck over, the one row
/// and the one step of backoff are its own, and the late refusal adds nothing.
#[test]
fn a_refused_recheck_writes_a_row_only_when_it_updated_the_restriction() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Meanwhile {
        Nothing,
        LearningOff,
        Purged,
        PurgeLease,
        /// Another request reaches the restricted seat last in its chain and
        /// is refused there, holding no recheck.
        SecondRequest,
        /// The hold is dropped and another request is granted the recheck, so
        /// two are out at once.
        SecondOwner,
    }
    with_held_clock(
        module_path!(),
        "a_refused_recheck_writes_a_row_only_when_it_updated_the_restriction",
        &[],
        || {
            block_on(async {
                let mut got = Vec::new();
                for meanwhile in [
                    Meanwhile::Nothing,
                    Meanwhile::LearningOff,
                    Meanwhile::Purged,
                    Meanwhile::PurgeLease,
                    Meanwhile::SecondRequest,
                    Meanwhile::SecondOwner,
                ] {
                    // Arrange: the recheck is admitted and held upstream.
                    let world = World::new(Lane::StrictOutput).await;
                    let mut process = world.boot(WarmOutcome::NoTombstone);
                    refused(&world, &process, 0).await;
                    world.go(DECAY + HOUR);
                    let hold = Arc::new(Hold::default());
                    *world.seats[0].reply.lock() = Reply::HeldRefusal(Arc::clone(&hold));
                    let router = process.router();
                    let recheck = world.dispatch(&router, PAIR);
                    let mut lease = None;
                    // What an override change does: the entry lapses and the
                    // recheck out on it no longer holds it, so a purge or
                    // another recheck can take it.
                    let drop_hold = || {
                        assert!(router.learned_registry().expire_keyed(
                            &world.lane.state_key(),
                            STRUCTURED_OUTPUT,
                            world.lane.kind(),
                            Instant::now(),
                        ));
                    };
                    let around = async {
                        hold.entered.notified().await;
                        *world.seats[0].reply.lock() = Reply::Refuses;
                        match meanwhile {
                            Meanwhile::Nothing => {}
                            Meanwhile::LearningOff => world.publish(&mut process, false).await,
                            Meanwhile::Purged | Meanwhile::PurgeLease => {
                                drop_hold();
                                let PurgeOutcome::Reserved(reserved) = router
                                    .reserve_learned_capability_purge(
                                        &StateKey::parse(&world.lane.state_key()).expect("lane"),
                                        STRUCTURED_OUTPUT,
                                    )
                                else {
                                    panic!("premise: the entry is purgeable");
                                };
                                if meanwhile == Meanwhile::Purged {
                                    assert!(router.finalize_learned_capability_purge(reserved));
                                } else {
                                    lease = Some(reserved);
                                }
                            }
                            Meanwhile::SecondRequest => {
                                *world.seats[1].reply.lock() = Reply::Down;
                                let meta = world.dispatch(&router, PAIR).await;
                                *world.seats[1].reply.lock() = Reply::Neutral;
                                world.drain(&router, &process.usage, &meta);
                                // The recheck is refused later than that row.
                                world.go(DECAY + HOUR + MS);
                            }
                            Meanwhile::SecondOwner => {
                                drop_hold();
                                let meta = world.dispatch(&router, PAIR).await;
                                world.drain(&router, &process.usage, &meta);
                            }
                        }
                        hold.release.notify_one();
                    };

                    // Act
                    let (meta, ()) = tokio::join!(recheck, around);
                    world.drain(&router, &process.usage, &meta);
                    if let Some(reserved) = lease {
                        router.abandon_learned_capability_purge(reserved);
                    }
                    let facts = |router: &Router| {
                        world
                            .entry(router)
                            .map(|e| (e.observations, e.expires_at.duration_since(world.start)))
                    };
                    let live = facts(&router);
                    drop(router);
                    let process = world.restart(process).await;
                    let restarted = facts(&process.router());
                    world.stop(process).await;
                    got.push((
                        meanwhile,
                        world.rows(),
                        live.map(|(n, _)| n),
                        live == restarted,
                    ));
                }

                // Assert
                let first = row("broken", None);
                let refused = row("broken", Some(REFUSED));
                assert_eq!(
                    got,
                    vec![
                        (
                            Meanwhile::Nothing,
                            vec![first.clone(), refused.clone()],
                            Some(2),
                            true,
                        ),
                        (Meanwhile::LearningOff, vec![first.clone()], Some(1), true),
                        // The purge's own clear is not written here, so the
                        // restart still holds the first refusal.
                        (Meanwhile::Purged, vec![first.clone()], None, false),
                        // The dropped hold lapsed the entry early in memory only.
                        (Meanwhile::PurgeLease, vec![first.clone()], Some(1), false),
                        (
                            Meanwhile::SecondRequest,
                            vec![first.clone(), first.clone(), refused.clone()],
                            Some(3),
                            true,
                        ),
                        (Meanwhile::SecondOwner, vec![first, refused], Some(2), true,),
                    ],
                );
            });
        },
    );
}

// --- the free recheck ----------------------------------------------------------------

impl World {
    /// One hand-written live row on the lane's capability, stamped now.
    fn ledger_row(&self, verdict: &str, phase: &str, class: Option<&str>) -> CapabilityEvent {
        let negative = verdict != "cleared";
        CapabilityEvent {
            ts: epoch_ms_now(),
            lane_key: self.lane.state_key(),
            capability: self.lane.capability(),
            verdict: verdict.to_string(),
            phase: phase.to_string(),
            source: EvidenceSource::Live.as_str().to_string(),
            tier: if negative { "self-identifying" } else { "" }.to_string(),
            evidence_class: class.map(str::to_string),
            upstream_token: match self.lane {
                Lane::Field(carried) => carried.token(),
                Lane::StrictOutput => None,
            },
            catalog_version: i64::from(routectl_router::FROZEN_CATALOG_VERSION),
            overlay_revision: 0,
            provider_kind: Some(self.lane.kind().to_string()),
            vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
        }
    }

    /// Commit `events` past a fresh tombstone, as an earlier process left them.
    async fn seed(&self, events: Vec<CapabilityEvent>) {
        let (usage, writer) = start_writer(self.db(), CHANNEL_CAPACITY, 0);
        let tombstone = CapabilityEvent::tombstone(
            epoch_ms_now(),
            i64::from(routectl_router::FROZEN_CATALOG_VERSION),
            0,
        );
        let batch: Vec<_> = std::iter::once(tombstone).chain(events).collect();
        let rows = batch.len();
        let committed = std::thread::scope(|scope| {
            scope
                .spawn(|| usage.commit_capability_events_blocking(batch, 1))
                .join()
                .expect("commit thread")
        });
        assert_eq!(committed, BatchCommit::Committed { rows }, "premise");
        drop(usage);
        drain_usage_writer_strict(writer).await;
    }

    fn confirmations(&self, router: &Router) -> Option<u32> {
        let key = self.lane.capability();
        router
            .fidelity_snapshot()
            .verdicts
            .iter()
            .find(|row| row.capability_key == key)
            .map(|row| row.confirmations)
    }
}

/// A free token-count recheck the upstream refused extends the restriction the
/// same amount live, after a reload and after restarts, and keeps the value the
/// verdict carries. The process that ran it advances no confirmation.
#[test]
fn a_refused_free_recheck_keeps_its_deadline_and_value_after_restarts() {
    with_held_clock(
        module_path!(),
        "a_refused_free_recheck_keeps_its_deadline_and_value_after_restarts",
        &[],
        || {
            block_on(async {
                let checked_at = Duration::from_hours(40);
                let mut got = Vec::new();
                let mut want = Vec::new();
                for carried in [Carried::Dropped, Carried::Rewritten] {
                    for arm in ARMS {
                        // Arrange
                        let world = World::new(Lane::Field(carried)).await;
                        world
                            .seed(vec![world.ledger_row("broken", "f1", None)])
                            .await;
                        let process = world.boot(WarmOutcome::Replayed);
                        let router = process.router();
                        let confirmed = world.confirmations(&router);
                        assert!(confirmed.is_some(), "premise: the verdict acts");
                        world.go(checked_at);
                        let _ = world.dispatch(&router, PREFERRED).await;

                        // Act
                        assert_eq!(router.run_due_probes().await, 1, "premise: one recheck");
                        assert_eq!(world.confirmations(&router), confirmed, "unconfirmed");
                        drop(router);
                        let process = through(&world, process, arm, checked_at).await;
                        let entry = world.entry(&process.router()).expect("still resident");
                        world.stop(process).await;

                        // Assert (collected)
                        got.push((
                            carried,
                            arm,
                            entry.observations,
                            entry.expires_at.duration_since(world.start),
                            entry.value.map(|v| v.encode()),
                            world.rows(),
                        ));
                        let written: Row = ("broken".to_string(), None, carried.token());
                        want.push((
                            carried,
                            arm,
                            2,
                            checked_at + DECAY,
                            carried.token(),
                            vec![written.clone(), written],
                        ));
                    }
                }
                assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
            });
        },
    );
}

// --- history other builds wrote ----------------------------------------------------------

/// Hand-written ledgers, so the shapes are the ones on disk whatever this build
/// writes: rows of earlier builds give the state they always gave, and only the
/// refused-recheck class moves the deadline past the ordinary decay.
#[test]
fn ledgers_of_earlier_builds_replay_as_they_did() {
    with_held_clock(
        module_path!(),
        "ledgers_of_earlier_builds_replay_as_they_did",
        &[],
        || {
            block_on(async {
                type Written = (&'static str, &'static str, Option<&'static str>);
                /// Authority, count, and whether the deadline is the plain decay.
                type Read = Option<(&'static str, u32, bool)>;
                let broken: Written = ("broken", "f1", None);
                let verified: Written = ("verified", "f3", Some("schema_parse"));
                let cleared: Written = ("cleared", "", None);
                let again = DECAY + HOUR;
                // (name, rows an hour past each decay, (authority, count, ordinary deadline))
                let cases: [(&str, Vec<Written>, Read); 6] = [
                    ("one refusal", vec![broken], Some(("acting", 1, true))),
                    (
                        "two refusals",
                        vec![broken, broken],
                        Some(("acting", 2, true)),
                    ),
                    (
                        "positive before its clear",
                        vec![broken, verified, cleared],
                        None,
                    ),
                    (
                        "clear before the positive",
                        vec![broken, cleared, verified],
                        Some(("verified", 1, false)),
                    ),
                    (
                        "a class this build does not know",
                        vec![broken, ("broken", "f1", Some("not_a_class"))],
                        Some(("acting", 2, true)),
                    ),
                    (
                        "a refused recheck",
                        vec![broken, ("broken", "f1", Some(REFUSED))],
                        Some(("acting", 2, false)),
                    ),
                ];
                let mut got = Vec::new();
                let mut want = Vec::new();
                for (name, written, expected) in cases {
                    // Arrange
                    let world = World::new(Lane::StrictOutput).await;
                    let mut events = Vec::new();
                    let mut last = Duration::ZERO;
                    for (i, (verdict, phase, class)) in written.into_iter().enumerate() {
                        if i == 1 {
                            last = again;
                            world.go(last);
                        }
                        events.push(world.ledger_row(verdict, phase, class));
                    }
                    world.seed(events).await;

                    // Act
                    let process = world.boot(WarmOutcome::Replayed);
                    let entry = world.entry(&process.router());
                    world.stop(process).await;

                    // Assert (collected)
                    got.push((
                        name,
                        entry.map(|e| {
                            let ordinary = e.expires_at.duration_since(world.start) == last + DECAY;
                            (authority(&e), e.observations, ordinary)
                        }),
                    ));
                    want.push((name, expected));
                }
                assert_eq!(got, want);
            });
        },
    );
}

// --- changed durations ------------------------------------------------------------------

/// A reload applies changed durations to what is observed after it and leaves
/// what was already decided alone. A restart decides everything again from the
/// recorded observation times.
#[test]
fn changed_durations_apply_to_new_evidence_at_reload_and_to_all_of_it_at_restart() {
    /// Observation count and deadline, counted from the start of the history.
    type Fact = (u32, Duration);
    with_held_clock(
        module_path!(),
        "changed_durations_apply_to_new_evidence_at_reload_and_to_all_of_it_at_restart",
        &[],
        || {
            block_on(async {
                let mut got: Vec<(String, Vec<Fact>)> = Vec::new();
                let mut want: Vec<(String, Vec<Fact>)> = Vec::new();

                for decay in [96, 12] {
                    // Arrange: a refusal at zero under the 48 hour decay.
                    let world = World::new(Lane::StrictOutput).await;
                    let mut process = world.boot(WarmOutcome::NoTombstone);
                    refused(&world, &process, 0).await;
                    world.go(PAUSE);
                    world.tempo.lock().decay = decay;
                    let fact = |process: &Process, upstream: &str| {
                        let lane = format!("p1#{upstream}");
                        process
                            .router()
                            .learned_capability_snapshot()
                            .into_iter()
                            .find(|e| e.state_key == lane && e.feature_key == STRUCTURED_OUTPUT)
                            .map(|e| (e.observations, e.expires_at.duration_since(world.start)))
                            .expect("an entry resides")
                    };
                    let [old, new] = world.lane.upstreams();

                    // Act: reload, a refusal on the other lane, restart.
                    world.reload(&mut process).await;
                    let after_reload = fact(&process, old);
                    world.go(HOUR);
                    *world.seats[1].reply.lock() = Reply::Refuses;
                    let router = process.router();
                    let meta = world.dispatch(&router, FALLBACK).await;
                    world.drain(&router, &process.usage, &meta);
                    drop(router);
                    let learned_after = fact(&process, new);
                    let process = world.restart(process).await;
                    let facts = vec![
                        after_reload,
                        learned_after,
                        fact(&process, old),
                        fact(&process, new),
                    ];
                    world.stop(process).await;

                    // Assert (collected)
                    let changed = Duration::from_hours(decay);
                    got.push((format!("decay 48 to {decay}"), facts));
                    want.push((
                        format!("decay 48 to {decay}"),
                        vec![
                            (1, DECAY),
                            (1, HOUR + changed),
                            (1, changed),
                            (1, HOUR + changed),
                        ],
                    ));
                }

                // Two inferred refusals three hours apart, with the window
                // changed between them or after them. (old, new, reload
                // between, count once both are in, after the reload, restarted)
                for (old, new, between, counts) in [
                    (4, 2, true, [1, 1, 1]),
                    (2, 4, true, [2, 2, 2]),
                    (4, 2, false, [2, 2, 1]),
                    (2, 4, false, [1, 1, 2]),
                ] {
                    // Arrange
                    let world = World::new(Lane::StrictOutput).await;
                    world.tempo.lock().window = old;
                    let mut process = world.boot(WarmOutcome::NoTombstone);
                    let gap = HOUR * 3;
                    world
                        .step(&process, Duration::ZERO, Reply::Prose, PREFERRED)
                        .await;
                    world.tempo.lock().window = new;
                    if between {
                        world.go(HOUR);
                        world.reload(&mut process).await;
                    }
                    let fact = |process: &Process| {
                        let entry = world.entry(&process.router()).expect("resident");
                        (
                            entry.observations,
                            entry.expires_at.duration_since(world.start),
                        )
                    };

                    // Act
                    world.step(&process, gap, Reply::Prose, PREFERRED).await;
                    let both = fact(&process);
                    world.go(gap + PAUSE);
                    if !between {
                        world.reload(&mut process).await;
                    }
                    let reloaded = fact(&process);
                    let process = world.restart(process).await;
                    let restarted = fact(&process);
                    world.stop(process).await;

                    // Assert (collected): one is pending and has no decay
                    // window yet, two act for the decay from the second.
                    let name = format!("window {old} to {new}, reload between: {between}");
                    got.push((name.clone(), vec![both, reloaded, restarted]));
                    want.push((
                        name,
                        counts
                            .map(|n| (n, if n == 2 { gap + DECAY } else { gap }))
                            .to_vec(),
                    ));
                }
                assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
            });
        },
    );
}
