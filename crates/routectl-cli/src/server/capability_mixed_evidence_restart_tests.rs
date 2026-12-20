//! Mixed advisory and explicit evidence on one learned lane, across the real
//! persistence boundary.
//!
//! Live traffic runs through real dispatches on a scripted provider: prose
//! replies to a strict-output request produce the response-evidence
//! suspicion, and a 400 naming `response_format` reaches the real rejection
//! matcher. Every dispatch drains through the production capture drain into a
//! real `UsageWriter` over a scratch SQLite ledger. Then, from the same live
//! history, two restarts are compared against the live registry:
//!
//! - a direct restart: a fresh router warmed from the ledger the live session
//!   left behind;
//! - a reload then restart: the live registry carried to a replacement
//!   router, the real boundary batch committed, then a fresh router warmed.
//!
//! Each arm runs its own live session on its own ledger, so neither restart
//! reads rows the other wrote. Assertions are on persisted rows and restarted
//! routers, after every handle is dropped and the writer drained.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_core::capability::{
    EvidenceSource, FailurePhase, STRUCTURED_OUTPUT, SignalTier, Verdict,
};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent, Provider,
    RequestObservation, Result, Role,
};
use routectl_router::{
    AliasValue, CellContext, Config, DisplayInputs, LearnedInput, LearnedRegistryEntry,
    ResolvedModel, Router, RouterOptions, resolve_display,
};
use routectl_usage::{CHANNEL_CAPACITY, UsageHandle, UsageWriter};
use serde_json::{Value, json};

use super::{BoundaryOutcomeReport, admit_capability_boundary};
use crate::handlers::usage_capture::{UsageCapture, build_usage_draft};
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::test_support::drain_usage_writer_strict;

const LANE: &str = "p1#wire-1";

/// An alias walking the learned model first, then a second model on its own
/// lane of the same provider.
const PAIR: &str = "pair";
const PREFERRED: &str = "m1";
const FALLBACK: &str = "m2";

// --- scripted provider -------------------------------------------------

#[derive(Clone)]
enum Step {
    /// A clean prose reply: a suspected absence for a strict-output request.
    Prose,
    /// A 400 naming `response_format` as an unsupported parameter.
    RejectResponseFormat,
    /// A JSON reply carrying the schema's required key: direct evidence the
    /// strict output was honored.
    Conforming,
    /// Signal that the attempt reached the upstream, then answer as
    /// [`Step::Conforming`] only once the test releases it.
    HeldConforming(Arc<Hold>),
    /// A reply cut off at the output limit: served, but no clean stop, so no
    /// detector reads it and it is evidence of nothing.
    Truncated,
}

/// The two signals of a held reply. `Notify` keeps a permit, so neither side
/// can miss the other's signal.
#[derive(Default)]
struct Hold {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct Scripted {
    name: &'static str,
    steps: Mutex<VecDeque<Step>>,
    dials: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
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
        let step = self.steps.lock().pop_front();
        match step {
            Some(Step::Prose) => Ok(prose()),
            Some(Step::Truncated) => {
                let mut cut = reply_text("{");
                cut.choices[0].finish_reason = Some("length".into());
                Ok(cut)
            }
            Some(Step::Conforming) => Ok(reply_text(r#"{"name":"x"}"#)),
            Some(Step::HeldConforming(hold)) => {
                hold.entered.notify_one();
                hold.release.notified().await;
                Ok(reply_text(r#"{"name":"x"}"#))
            }
            Some(Step::RejectResponseFormat) => Err(Error::upstream_full(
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
            )),
            None => Err(Error::upstream("p1", 500, "script exhausted")),
        }
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("p1", 500, "unused"))
    }
}

fn prose() -> ChatResponse {
    reply_text("a plain answer")
}

fn reply_text(text: &str) -> ChatResponse {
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
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        ..Default::default()
    }
}

fn structured_output_request() -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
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

// --- harness -----------------------------------------------------------

/// The test config over a scratch ledger, with `capability_extra` appended to
/// its `[capability]` table.
fn config_with(db_path: &Path, capability_extra: &str) -> Arc<Config> {
    let toml_text = format!(
        "[capability]\nenabled = true\n{capability_extra}\n\
         [providers.p1]\nformat = \"openai-chat\"\n\
         base_url = \"https://example.test/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n"
    );
    let mut config: Config = toml::from_str(&toml_text).expect("valid test toml");
    config.usage.db_path = db_path.to_path_buf();
    config.aliases.insert(
        PAIR.to_string(),
        AliasValue::Chain(vec![PREFERRED.to_string(), FALLBACK.to_string()]),
    );
    Arc::new(config)
}

/// A router and the two scripted seats it dispatches to.
struct Seated {
    router: Router,
    seats: [Arc<Scripted>; 2],
    dials: Arc<Mutex<Vec<&'static str>>>,
}

/// A router serving `m1` on the learned lane from `steps`, and `m2` on a
/// lane of its own with no script.
fn router_with(config: &Arc<Config>, steps: &[Step]) -> Seated {
    let dials = Arc::new(Mutex::new(Vec::new()));
    let seat = |name, steps: &[Step]| {
        Arc::new(Scripted {
            name,
            steps: Mutex::new(steps.iter().cloned().collect()),
            dials: Arc::clone(&dials),
        })
    };
    let seats = [seat(PREFERRED, steps), seat(FALLBACK, &[])];
    let mut router = Router::new(config.clone());
    router.install_resolved_models(
        [("wire-1", &seats[0]), ("wire-2", &seats[1])]
            .into_iter()
            .map(|(upstream, seat)| {
                let provider: Arc<dyn Provider> = Arc::clone(seat) as Arc<dyn Provider>;
                (
                    seat.name.to_string(),
                    Arc::new(ResolvedModel::new(seat.name, "p1", provider, upstream)),
                )
            })
            .collect::<BTreeMap<_, _>>(),
    );
    Seated {
        router,
        seats,
        dials,
    }
}

/// The next routing decision on the alias for the strict-output request:
/// the seats dialed in order and the model that served. Each seat answers
/// with a truncated reply, which serves and is evidence of nothing.
type Route = (Vec<&'static str>, Option<String>);

async fn next_route(seated: &Seated) -> Route {
    seated.dials.lock().clear();
    for seat in &seated.seats {
        *seat.steps.lock() = VecDeque::from([Step::Truncated]);
    }
    let mut req = structured_output_request();
    req.model = PAIR.into();
    let done = seated
        .router
        .complete_with_options(req, RouterOptions::default())
        .await;
    for seat in &seated.seats {
        seat.steps.lock().clear();
    }
    (seated.dials.lock().clone(), done.meta.served_model)
}

fn warm_off_runtime(db_path: &Path, router: &Router, usage: &UsageHandle) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| warm_capability_registry_from_ledger(db_path, router, usage))
            .join()
            .expect("warm thread");
    });
}

/// The lane's structured-output entry: (verdict, phase, tier, source,
/// observations), or `None` when nothing resides.
type Resident = Option<(Verdict, FailurePhase, SignalTier, EvidenceSource, u32)>;

fn resident(router: &Router) -> Resident {
    router
        .learned_capability_snapshot()
        .into_iter()
        .find(|e| e.state_key == LANE && e.feature_key == STRUCTURED_OUTPUT)
        .map(|e| (e.verdict, e.phase, e.signal_tier, e.source, e.observations))
}

/// Non-tombstone capability rows: (verdict, phase, tier, evidence class).
fn ledger_rows(path: &Path) -> Vec<(String, String, String, Option<String>)> {
    let conn = rusqlite::Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare(
            "SELECT verdict, phase, tier, evidence_class FROM capability_events \
             WHERE lane_key = ?1 AND capability = ?2 ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([LANE, STRUCTURED_OUTPUT], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?.unwrap_or_default(),
            r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            r.get(3)?,
        ))
    })
    .expect("query")
    .collect::<std::result::Result<Vec<_>, _>>()
    .expect("rows")
}

#[derive(Clone, Copy, Debug)]
enum Restart {
    Direct,
    ReloadThenRestart,
}

/// What one arm observed: the live registry before shutdown, the persisted
/// rows, and the restarted registry, with the next routing decision on each
/// side of the restart.
#[derive(Debug)]
struct Session {
    live: Resident,
    rows: Vec<(String, String, String, Option<String>)>,
    restarted: Resident,
    live_display: Shown,
    restarted_display: Shown,
    live_entry: Option<LearnedRegistryEntry>,
    restarted_entry: Option<LearnedRegistryEntry>,
    live_route: Route,
    restarted_route: Route,
}

/// Run `steps` as live traffic on a fresh ledger, drain each dispatch through
/// the production drain, then restart per `restart` and read everything back.
async fn run_session(steps: &[Step], restart: Restart) -> Session {
    run_session_with("", Duration::ZERO, steps, restart).await
}

/// [`run_session`] with `capability_extra` in the config and `gap` between
/// consecutive dispatches.
async fn run_session_with(
    capability_extra: &str,
    gap: Duration,
    steps: &[Step],
    restart: Restart,
) -> Session {
    let dir = tempfile::tempdir().expect("scratch ledger dir");
    let db_path = dir.path().join("usage.db");
    let config = config_with(&db_path, capability_extra);
    let (usage, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);

    // The live boot: an empty ledger fails closed to a fresh tombstone.
    let live_seated = router_with(&config, steps);
    let live = &live_seated.router;
    warm_off_runtime(&db_path, live, &usage);
    drive(live, &usage, steps, gap).await;
    let live_state = resident(live);
    let live_display = display(live, &config);
    let live_entry = entry(live);
    // A truncated reply teaches nothing, so routing here leaves the registry
    // both restarts start from as the live traffic left it.
    let live_route = next_route(&live_seated).await;
    assert_eq!(
        resident(live),
        live_state,
        "premise: routing left the live entry as it was",
    );

    if matches!(restart, Restart::ReloadThenRestart) {
        let mut reloaded = router_with(&config, &[]).router;
        reloaded.carry_over_learned_from(live);
        let reloaded = Arc::new(reloaded);
        let (_tx, mut never) = tokio::sync::watch::channel(());
        let outcome = match admit_capability_boundary(&usage, &reloaded) {
            Ok(admitted) => admitted.settle(&mut never).await,
            Err(failure) => BoundaryOutcomeReport::Failed(failure),
        };
        assert!(
            matches!(outcome, BoundaryOutcomeReport::Committed { .. }),
            "premise: the boundary committed, got {outcome:?}",
        );
    }
    drop(live_seated);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let rows = ledger_rows(&db_path);

    let (usage, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);
    let restarted_seated = router_with(&config, &[]);
    let restarted = &restarted_seated.router;
    warm_off_runtime(&db_path, restarted, &usage);
    let restarted_state = resident(restarted);
    let restarted_display = display(restarted, &config);
    let restarted_entry = entry(restarted);
    let restarted_route = next_route(&restarted_seated).await;
    assert_eq!(
        resident(restarted),
        restarted_state,
        "premise: routing left the restarted entry as it was",
    );
    drop(restarted_seated);
    drop(usage);
    drain_usage_writer_strict(writer).await;

    Session {
        live: live_state,
        rows,
        restarted: restarted_state,
        live_display,
        restarted_display,
        live_entry,
        restarted_entry,
        live_route,
        restarted_route,
    }
}

/// The lane's structured-output entry in full.
fn entry(router: &Router) -> Option<LearnedRegistryEntry> {
    router
        .learned_capability_snapshot()
        .into_iter()
        .find(|e| e.state_key == LANE && e.feature_key == STRUCTURED_OUTPUT)
}

/// Dispatch one live request and drain its capability events to the writer.
async fn dispatch_and_drain(live: &Router, usage: &UsageHandle) {
    let req = structured_output_request();
    let dispatched = live
        .complete_with_options(req.clone(), RouterOptions::default())
        .await;
    let capture = UsageCapture::new(
        build_usage_draft("openai", &req, "req".into(), routectl_usage::Harness::Other),
        usage.clone(),
        "ingress".to_string(),
        RequestObservation::new(),
    );
    capture.drain_capability_events(
        &dispatched.meta,
        live.catalog_version(),
        live.overlay_revision(),
    );
}

/// Dispatch one request per step. A held first step is admitted first and
/// released only after every later step has settled; a held step anywhere
/// else is released before it is dispatched.
async fn drive(live: &Router, usage: &UsageHandle, steps: &[Step], gap: Duration) {
    match steps.first() {
        Some(Step::HeldConforming(hold)) => {
            let rest = async {
                hold.entered.notified().await;
                for _ in &steps[1..] {
                    dispatch_and_drain(live, usage).await;
                }
                hold.release.notify_one();
            };
            tokio::join!(dispatch_and_drain(live, usage), rest);
        }
        _ => {
            for (i, step) in steps.iter().enumerate() {
                if i > 0 && !gap.is_zero() {
                    tokio::time::sleep(gap).await;
                }
                if let Step::HeldConforming(hold) = step {
                    hold.release.notify_one();
                }
                dispatch_and_drain(live, usage).await;
            }
        }
    }
}

/// The lane's structured-output cell through the shared display resolver:
/// (shown verdict, shown source, action token, evidence strength).
type Shown = (
    &'static str,
    Option<&'static str>,
    &'static str,
    Option<&'static str>,
);

fn display(router: &Router, config: &Config) -> Shown {
    let learned = router
        .learned_capability_snapshot()
        .iter()
        .find(|e| e.state_key == LANE && e.feature_key == STRUCTURED_OUTPUT)
        .and_then(|entry| LearnedInput::from_entry(entry, std::time::Instant::now()));
    let resolution = resolve_display(DisplayInputs {
        pinned: false,
        override_verdict: router.override_registry().resolve(
            "p1",
            "m1",
            STRUCTURED_OUTPUT,
            "openai-compat",
        ),
        learned,
        seed: None,
        ctx: CellContext::for_lane(config, "p1", "wire-1", STRUCTURED_OUTPUT),
    });
    (
        resolution.display_verdict(),
        resolution.display_source(),
        resolution.as_str(),
        resolution.display_evidence(),
    )
}

const RESTARTS: [Restart; 2] = [Restart::Direct, Restart::ReloadThenRestart];

const PENDING: &str = routectl_router::EVIDENCE_PENDING;
const ADVISORY: &str = routectl_router::EVIDENCE_ADVISORY;
const AUTHORITATIVE: &str = routectl_router::EVIDENCE_AUTHORITATIVE;
const VERIFIED: &str = routectl_router::EVIDENCE_VERIFIED;

// --- evidence strength across restart ----------------------------------------

/// Each evidence strength the display grades reads the same live, after a
/// direct restart and after a reload then restart, with the verdict, source
/// and action unchanged: one prose reply is pending, two are advisory, a
/// conforming reply after them verifies, and an explicit rejection after them
/// is authoritative. Read through the shared display resolver on the live
/// and the replayed registry.
#[tokio::test]
async fn each_evidence_strength_reads_the_same_live_and_after_either_restart() {
    // (name, live steps, expected display)
    let rows: [(&str, &[Step], Shown); 4] = [
        (
            "one prose reply",
            &[Step::Prose],
            ("broken", Some("live"), "none", Some(PENDING)),
        ),
        (
            "two prose replies",
            &[Step::Prose, Step::Prose],
            ("broken", Some("live"), "none", Some(ADVISORY)),
        ),
        (
            "two prose replies then a conforming one",
            &[Step::Prose, Step::Prose, Step::Conforming],
            ("verified", Some("live"), "allow", Some(VERIFIED)),
        ),
        (
            "two prose replies then a rejection",
            &[Step::Prose, Step::Prose, Step::RejectResponseFormat],
            ("broken", Some("live"), "route_away", Some(AUTHORITATIVE)),
        ),
    ];

    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, steps, shown) in rows {
        for restart in RESTARTS {
            // Act
            let session = run_session(steps, restart).await;

            // Assert (collected)
            got.push((
                name,
                format!("{restart:?}"),
                session.live_display,
                session.restarted_display,
            ));
            want.push((name, format!("{restart:?}"), shown, shown));
        }
    }
    assert_eq!(got, want);
}

// --- corroborated suspicion alone ----------------------------------------

/// Two prose replies corroborate a live structured-output suspicion. Both
/// restarts must reproduce the live corroboration; the reload arm is the
/// positive control that the restated count replays as two.
#[tokio::test]
async fn a_corroborated_suspicion_replays_corroborated_after_either_restart() {
    // Arrange
    let steps = [Step::Prose, Step::Prose];
    let expected_live: Resident = Some((
        Verdict::LearnedBroken(FailurePhase::F3),
        FailurePhase::F3,
        SignalTier::Inferred,
        EvidenceSource::Live,
        2,
    ));

    let mut got = Vec::new();
    for restart in RESTARTS {
        // Act
        let session = run_session(&steps, restart).await;

        // Assert (collected): the live premise, then the restarted state.
        assert_eq!(session.live, expected_live, "{restart:?}: live premise");
        got.push((restart, session.rows.len(), session.restarted));
    }
    let restarted: Vec<(String, Resident)> = got
        .iter()
        .map(|(restart, _, state)| (format!("{restart:?}"), *state))
        .collect();
    let want: Vec<(String, Resident)> = RESTARTS
        .iter()
        .map(|restart| (format!("{restart:?}"), expected_live))
        .collect();
    assert_eq!(restarted, want, "persisted rows per arm: {got:?}");
}

// --- suspicion then explicit rejection -------------------------------------

/// A pending, then corroborated, suspicion followed by an explicit
/// `response_format` rejection. The rejection carries routing authority: the
/// live entry, the persisted rows, and both restarts must all hold an F1
/// self-identifying negative. The empty-lane control runs the rejection alone.
#[tokio::test]
async fn an_explicit_rejection_after_a_suspicion_holds_f1_live_and_after_restart() {
    // (name, live steps)
    let rows: [(&str, &[Step]); 3] = [
        ("rejection alone (control)", &[Step::RejectResponseFormat]),
        (
            "pending suspicion then rejection",
            &[Step::Prose, Step::RejectResponseFormat],
        ),
        (
            "corroborated suspicion then rejection",
            &[Step::Prose, Step::Prose, Step::RejectResponseFormat],
        ),
    ];
    let f1 = Some((
        Verdict::LearnedBroken(FailurePhase::F1),
        FailurePhase::F1,
        SignalTier::SelfIdentifying,
        EvidenceSource::Live,
    ));
    let strip = |r: Resident| r.map(|(v, p, t, s, _)| (v, p, t, s));

    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, steps) in rows {
        for restart in RESTARTS {
            // Act
            let session = run_session(steps, restart).await;

            // Assert (collected): live, last persisted row, restarted.
            let last_row = session.rows.last().map(|r| (r.0.clone(), r.1.clone()));
            got.push((
                name,
                format!("{restart:?}"),
                strip(session.live),
                last_row,
                strip(session.restarted),
            ));
            want.push((
                name,
                format!("{restart:?}"),
                f1,
                Some(("broken".to_string(), "f1".to_string())),
                f1,
            ));
        }
    }
    assert_eq!(got, want);
}

// --- authority and order across restart ------------------------------------

/// The resident verdict without its observation count, which replay of a
/// pending first suspicion does not yet reconstruct.
type Authority = Option<(Verdict, FailurePhase, SignalTier, EvidenceSource)>;

/// (name, steps, holder, shown, next route, persisted verdicts in order)
type AgreementRow = (
    &'static str,
    Vec<Step>,
    Authority,
    Shown,
    Route,
    Vec<&'static str>,
);

/// Live, direct restart and reload then restart agree on which evidence holds
/// the lane, read through the resident entry and the shared display resolver,
/// and on the next request's route: advisory and verified states keep the
/// learned seat first, and only an explicit rejection moves it behind the
/// second seat. The ledger holds exactly the rows that make it so.
#[tokio::test]
async fn live_and_both_restarts_agree_on_which_evidence_holds_the_lane() {
    let suspect = Some((
        Verdict::LearnedBroken(FailurePhase::F3),
        FailurePhase::F3,
        SignalTier::Inferred,
        EvidenceSource::Live,
    ));
    let verified = Some((
        Verdict::VerifiedWorking,
        FailurePhase::F3,
        SignalTier::SelfIdentifying,
        EvidenceSource::Live,
    ));
    let f1 = Some((
        Verdict::LearnedBroken(FailurePhase::F1),
        FailurePhase::F1,
        SignalTier::SelfIdentifying,
        EvidenceSource::Live,
    ));
    let shown_suspect: Shown = ("broken", Some("live"), "none", Some(ADVISORY));
    let shown_verified: Shown = ("verified", Some("live"), "allow", Some(VERIFIED));
    let shown_f1: Shown = ("broken", Some("live"), "route_away", Some(AUTHORITATIVE));
    let preferred_first: Route = (vec![PREFERRED], Some(PREFERRED.to_string()));
    let demoted: Route = (vec![FALLBACK], Some(FALLBACK.to_string()));
    let held = || Step::HeldConforming(Arc::new(Hold::default()));
    let rows: Vec<AgreementRow> = vec![
        (
            "corroborated suspicion then success",
            vec![Step::Prose, Step::Prose, Step::Conforming],
            verified,
            shown_verified,
            preferred_first.clone(),
            vec!["suspect", "suspect", "verified"],
        ),
        (
            "pending suspicion then success",
            vec![Step::Prose, Step::Conforming],
            verified,
            shown_verified,
            preferred_first.clone(),
            vec!["suspect", "verified"],
        ),
        (
            "success released after the suspicion it predates",
            vec![held(), Step::Prose, Step::Prose],
            suspect,
            shown_suspect,
            preferred_first.clone(),
            vec!["suspect", "suspect"],
        ),
        (
            "suspicion then a success admitted after it",
            vec![Step::Prose, Step::Prose, held()],
            verified,
            shown_verified,
            preferred_first.clone(),
            vec!["suspect", "suspect", "verified"],
        ),
        (
            "verified then inferred absence twice",
            vec![Step::Conforming, Step::Prose, Step::Prose],
            verified,
            shown_verified,
            preferred_first.clone(),
            vec!["verified"],
        ),
        (
            "verified then explicit rejection",
            vec![Step::Conforming, Step::RejectResponseFormat],
            f1,
            shown_f1,
            demoted.clone(),
            vec!["verified", "broken"],
        ),
        (
            "pending suspicion then explicit rejection",
            vec![Step::Prose, Step::RejectResponseFormat],
            f1,
            shown_f1,
            demoted.clone(),
            vec!["suspect", "broken"],
        ),
        (
            "corroborated suspicion then explicit rejection",
            vec![Step::Prose, Step::Prose, Step::RejectResponseFormat],
            f1,
            shown_f1,
            demoted.clone(),
            vec!["suspect", "suspect", "broken"],
        ),
    ];
    let strip = |r: Resident| r.map(|(v, p, t, s, _)| (v, p, t, s));

    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, steps, holder, shown, route, persisted) in &rows {
        for restart in RESTARTS {
            // Act
            let session = run_session(steps, restart).await;

            // Assert (collected): live, ledger, restarted.
            let verdicts: Vec<String> = session.rows.iter().map(|r| r.0.clone()).collect();
            let live_rows: Vec<String> = match restart {
                Restart::Direct => verdicts,
                // The boundary restates the resident entry after the live rows.
                Restart::ReloadThenRestart => verdicts[..persisted.len()].to_vec(),
            };
            got.push((
                *name,
                format!("{restart:?}"),
                strip(session.live),
                session.live_display,
                session.live_route,
                live_rows,
                strip(session.restarted),
                session.restarted_display,
                session.restarted_route,
            ));
            want.push((
                *name,
                format!("{restart:?}"),
                *holder,
                *shown,
                route.clone(),
                persisted
                    .iter()
                    .map(|v| (*v).to_string())
                    .collect::<Vec<_>>(),
                *holder,
                *shown,
                route.clone(),
            ));
        }
    }
    assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
}

// --- pending suspicions across restart ----------------------------------------

/// A config whose inferred window is zero hours: a second observation at any
/// later instant falls outside it and resets the entry to pending.
const NO_WINDOW: &str = "inferred_window_hours = 0\n";

/// Far enough apart that consecutive rows carry distinct millisecond stamps,
/// so replay sees the same ordering in time that the live registry did.
const DISTINCT_MS: Duration = Duration::from_millis(5);

/// A single pending suspicion replays as pending after either restart: one
/// observation, routing allowed. Live, the persisted row and both restarts
/// agree; the ledger holds exactly the one pending row before any restatement.
#[tokio::test]
async fn a_pending_suspicion_replays_pending_after_either_restart() {
    let pending = Some((
        Verdict::LearnedBroken(FailurePhase::F3),
        FailurePhase::F3,
        SignalTier::Inferred,
        EvidenceSource::Live,
        1,
    ));
    let suspect_row = (
        "suspect".to_string(),
        "f3".to_string(),
        "inferred".to_string(),
        Some("schema_mismatch".to_string()),
    );

    let mut got = Vec::new();
    for restart in RESTARTS {
        // Act
        let session = run_session(&[Step::Prose], restart).await;

        // Assert (collected)
        got.push((
            format!("{restart:?}"),
            session.live,
            session.rows.first().cloned(),
            session.restarted,
            session.restarted_display,
        ));
    }
    let want: Vec<_> = RESTARTS
        .iter()
        .map(|restart| {
            (
                format!("{restart:?}"),
                pending,
                Some(suspect_row.clone()),
                pending,
                ("broken", Some("live"), "none", Some(PENDING)),
            )
        })
        .collect();
    assert_eq!(got, want);
}

/// A second suspicion outside the inferred window resets the entry to a fresh
/// pending observation live, and both restarts replay that reset rather than
/// a corroboration. The in-window twin of the same two replies corroborates,
/// so the window is what decides the row.
#[tokio::test]
async fn a_second_suspicion_outside_the_window_replays_as_a_reset_pending_entry() {
    let at = |n| {
        Some((
            Verdict::LearnedBroken(FailurePhase::F3),
            FailurePhase::F3,
            SignalTier::Inferred,
            EvidenceSource::Live,
            n,
        ))
    };
    // (name, capability config, expected live and restarted state)
    let rows: [(&str, &str, Resident); 2] = [
        ("outside the window", NO_WINDOW, at(1)),
        ("inside the window (control)", "", at(2)),
    ];

    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, extra, expected) in rows {
        for restart in RESTARTS {
            // Act
            let session =
                run_session_with(extra, DISTINCT_MS, &[Step::Prose, Step::Prose], restart).await;

            // Assert (collected)
            let live_rows = session.rows.iter().filter(|r| r.0 == "suspect").count();
            got.push((
                name,
                format!("{restart:?}"),
                session.live,
                session.restarted,
                live_rows >= 2,
            ));
            want.push((name, format!("{restart:?}"), expected, expected, true));
        }
    }
    assert_eq!(got, want);
}

/// Three suspicions inside the window replay as an acting, corroborated
/// entry with three observations after either restart, and the decay the
/// restarted entry carries runs from the last observation, as the boundary
/// restatement stamps it.
#[tokio::test]
async fn three_suspicions_replay_acting_with_decay_from_the_last() {
    let mut got = Vec::new();
    for restart in RESTARTS {
        // Act
        let session = run_session_with(
            "",
            DISTINCT_MS,
            &[Step::Prose, Step::Prose, Step::Prose],
            restart,
        )
        .await;

        // Assert (collected)
        let live = session.live_entry.expect("premise: the live entry resides");
        let restarted = session
            .restarted_entry
            .expect("the restarted entry resides");
        let decay = |e: &LearnedRegistryEntry| e.expires_at.saturating_duration_since(e.last_seen);
        let drift = restarted
            .last_seen
            .max(live.last_seen)
            .saturating_duration_since(restarted.last_seen.min(live.last_seen));
        got.push((
            format!("{restart:?}"),
            session.rows.iter().filter(|r| r.0 == "suspect").count() >= 3,
            restarted.observations,
            restarted.signal_tier,
            decay(&restarted) == decay(&live),
            drift < Duration::from_secs(1),
            session.restarted_display,
        ));
    }
    let want: Vec<_> = RESTARTS
        .iter()
        .map(|restart| {
            (
                format!("{restart:?}"),
                true,
                3,
                SignalTier::Inferred,
                true,
                true,
                ("broken", Some("live"), "none", Some(ADVISORY)),
            )
        })
        .collect();
    assert_eq!(got, want);
}

/// Persisting the pending observation adds exactly one row per pending
/// observation and leaves every other row as it was: a corroborated
/// suspicion is the pending row then the corroborating row, with no
/// restatement and nothing else on the direct path.
#[tokio::test]
async fn persisting_a_pending_suspicion_adds_only_its_own_row() {
    // Act
    let one = run_session(&[Step::Prose], Restart::Direct).await;
    let two = run_session(&[Step::Prose, Step::Prose], Restart::Direct).await;
    let rejected = run_session(&[Step::RejectResponseFormat], Restart::Direct).await;

    // Assert
    let suspect = (
        "suspect".to_string(),
        "f3".to_string(),
        "inferred".to_string(),
        Some("schema_mismatch".to_string()),
    );
    let broken = (
        "broken".to_string(),
        "f1".to_string(),
        "self-identifying".to_string(),
        None,
    );
    assert_eq!(
        (one.rows, two.rows, rejected.rows),
        (
            vec![suspect.clone()],
            vec![suspect.clone(), suspect],
            vec![broken],
        ),
    );
}
