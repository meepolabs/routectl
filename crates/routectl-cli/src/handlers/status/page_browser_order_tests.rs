// What the dashboard shows when two readers of one daemon reach its
// attention memory out of the order they observed in: the page polls the
// real status routes, and the test holds the page's own /status reads while
// another reader moves the memory. Every assertion is on what an operator
// sees on Now (the list, its head count, the verdict strip, the Now badge
// and the favicon), never on a payload field. `include!`d into
// `page::tests::browser`; the scenario lives in page_browser_order_driver.js.

use std::path::PathBuf;

use axum::body::{Body, to_bytes};
use axum::http::Request;
use futures::stream::BoxStream;
use routectl_auth::SecretRef;
use routectl_auth::atomic_write::write_0600_atomic;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider};
use routectl_router::runtime_state::UnusableCause;
use routectl_router::{CURRENT_CONFIG_VERSION, ResolvedModel, Router};
use routectl_testkit::ScopedEnv;
use serde_json::json;
use tower::ServiceExt;

use crate::handlers::status::attention::AttentionState;
use crate::handlers::status::test_hooks::StatusTestHooks;
use crate::handlers::status::{DaemonMeta, StatusState, status_router};

const ORDER_DRIVER: &str = include_str!("page_browser_order_driver.js");

const ORDER_BUDGET_MS: u64 = 60_000;

const SEAT_MODEL: &str = "m-seat";
const UNUSABLE_KEY: &str = "account_unusable:anthropic#work";
const DOCTOR_KEY: &str = "doctor_failure:auth/oauth credentials";
const HEALTHY: &str = "Healthy";

/// The id the page gives the Now list's row for `key` (dash_50_dom.js
/// `idKey`: every character outside [A-Za-z0-9] as `_<hex>_`).
fn now_row_id(key: &str) -> String {
    let mut id = String::from("now-attention-k");
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() {
            id.push(ch);
        } else {
            id.push_str(&format!("_{:x}_", u32::from(ch)));
        }
    }
    id
}

/// A provider that fails at once, never dialing anything.
struct Unused;

#[async_trait::async_trait]
impl Provider for Unused {
    fn id(&self) -> &'static str {
        "p"
    }
    fn normalize_request(&self, _: &ChatRequest) -> routectl_core::Result<Value> {
        Ok(Value::Null)
    }
    fn normalize_response(&self, _: Value) -> routectl_core::Result<ChatResponse> {
        Err(Error::normalize_response("p", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> routectl_core::Result<ChatResponse> {
        Err(Error::upstream("p", 500, "unused"))
    }
    async fn stream(
        &self,
        _: ChatRequest,
    ) -> routectl_core::Result<BoxStream<'static, routectl_core::Result<ChatChunk>>> {
        Err(Error::upstream("p", 500, "unused"))
    }
}

fn seat_config() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [providers.seat]\nformat = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\nauth = \"bearer\"\n\
         credential = \"oauth://anthropic#work\"\n\
         [models.{SEAT_MODEL}]\nprovider = \"seat\"\nupstream = \"u\"\n"
    )
}

fn seat_router(config: &str) -> Router {
    let parsed = routectl_router::parse_config(config).expect("the fixture config parses");
    let mut router = Router::new(Arc::new(parsed));
    let provider: Arc<dyn Provider> = Arc::new(Unused);
    let model = ResolvedModel::new(SEAT_MODEL, "seat", provider, "u").with_auth_secret_ref(
        SecretRef::parse("oauth://anthropic#work").expect("the fixture ref parses"),
    );
    router.install_resolved_models(
        std::iter::once((SEAT_MODEL.to_string(), Arc::new(model))).collect(),
    );
    router
}

/// A daemon over one subscription seat, with an on-disk config and a
/// credential store under a scoped config home. The store starts absent,
/// which the doctor passes.
struct LiveDaemon {
    state: Arc<StatusState>,
    router: Arc<arc_swap::ArcSwap<Router>>,
    creds: PathBuf,
    _xdg: ScopedEnv,
    _dir: tempfile::TempDir,
}

impl LiveDaemon {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let config = seat_config();
        let config_path = dir.path().join("config.toml");
        std::fs::write(&config_path, &config).expect("write config");
        let creds = dir.path().join("routectl").join("credentials.json");
        std::fs::create_dir_all(creds.parent().expect("parent")).expect("mkdir");
        let router = Arc::new(arc_swap::ArcSwap::from_pointee(seat_router(&config)));
        let app = crate::server::AppState::for_test(Arc::clone(&router));
        let mut status = StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test())
            .with_test_hooks(StatusTestHooks::default());
        // Started now: a run ends well inside the seat drivers' start-up
        // grace, so the seat's own item is the only one that moves the
        // verdict, the badge and the favicon.
        status.attention = Arc::new(AttentionState::started_at(std::time::Instant::now()));
        status.usage_db_path = dir.path().join("absent-usage.db");
        Self {
            state: Arc::new(status),
            router,
            creds,
            _xdg: xdg,
            _dir: dir,
        }
    }

    fn handle(&self) -> Handle {
        Handle {
            state: Arc::clone(&self.state),
            router: Arc::clone(&self.router),
            creds: self.creds.clone(),
        }
    }
}

/// What the server side of a run holds: the status state, the router it
/// marks, and the credential store it breaks.
#[derive(Clone)]
struct Handle {
    state: Arc<StatusState>,
    router: Arc<arc_swap::ArcSwap<Router>>,
    creds: PathBuf,
}

impl Handle {
    fn hooks(&self) -> &StatusTestHooks {
        &self.state.test_hooks
    }

    fn mark_unusable(&self) {
        assert!(
            self.router
                .load()
                .mark_credential_unusable_for_tests(SEAT_MODEL, UnusableCause::NotLoggedIn)
        );
    }

    fn clear_unusable(&self) {
        assert!(self.router.load().reset_credential_for_tests(SEAT_MODEL));
    }

    fn break_store(&self) {
        write_0600_atomic(&self.creds, b"not json").expect("write a malformed credential store");
    }

    fn repair_store(&self) {
        std::fs::remove_file(&self.creds).expect("remove the credential store");
    }

    /// Another reader: one `/status/attention` read, its panel.
    async fn other_reader(&self) -> Value {
        let resp = status_router()
            .with_state(Arc::clone(&self.state))
            .oneshot(
                Request::get("/status/attention")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).expect("a JSON body")
    }

    /// Hold the page's poll at reconcile, then arm `next` so the page's
    /// following poll is caught there, and let this one finish.
    async fn finish_poll_catching_next(
        &self,
        next: &crate::handlers::status::test_hooks::ReadHold,
    ) {
        self.hooks().hold_before_reconcile.arrived().await;
        next.arm();
        self.hooks().hold_before_reconcile.release();
    }
}

fn order_run<F, Fut>(daemon: &LiveDaemon, polls: u32, server_side: F) -> (Value, Value)
where
    F: FnOnce(Handle) -> Fut,
    Fut: std::future::Future<Output = Value> + Send + 'static,
{
    order_run_failing(daemon, polls, &[], server_side)
}

/// [`order_run`] with the zero-based /status answers in `fail` failing the
/// way an unreachable daemon does.
fn order_run_failing<F, Fut>(
    daemon: &LiveDaemon,
    polls: u32,
    fail: &[u32],
    server_side: F,
) -> (Value, Value)
where
    F: FnOnce(Handle) -> Fut,
    Fut: std::future::Future<Output = Value> + Send + 'static,
{
    let set = format!(
        "window.routectlOrderPolls = {polls}; window.routectlOrderFail = {};",
        json!(fail)
    );
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), ORDER_DRIVER].into_boxed_slice());
    let scenario = Scenario {
        name: "order-polls",
        hash: "now",
        snippets,
        budget_ms: ORDER_BUDGET_MS,
    };
    let fut = server_side(daemon.handle());
    let (report, other) = run_live_scenario(&scenario, Arc::clone(&daemon.state), fut);
    (report.result, other)
}

/// The keys an answer the server sent listed in `state`.
fn served_keys(served: &Value, state: &str) -> Vec<String> {
    served["items"]
        .as_array()
        .unwrap_or_else(|| panic!("served items: {served}"))
        .iter()
        .filter(|item| item["state"] == state)
        .map(|item| item["key"].as_str().expect("a key").to_string())
        .collect()
}

fn panel_keys(panel: &Value, state: &str) -> Vec<String> {
    panel["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("panel items: {panel}"))
        .iter()
        .filter(|item| item["state"] == state)
        .map(|item| item["key"].as_str().expect("a key").to_string())
        .collect()
}

/// The row the page drew for `key` on Now, if any.
fn row<'a>(seen: &'a Value, key: &str) -> Option<&'a Value> {
    let id = now_row_id(key);
    seen["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["id"] == id.as_str())
}

/// The operator-visible fields of one observation, for comparison.
fn visible(seen: &Value) -> Value {
    json!({
        "head_count": seen["head_count"],
        "clear": seen["clear"],
        "verdict_word": seen["verdict_word"],
        "verdict_text": seen["verdict_text"],
        "badge": seen["badge"],
        "favicon": seen["favicon"],
    })
}

/// The page shows `key` as an active problem: an active row, a head count, a
/// Now badge, no all-clear line.
fn assert_shows_active(seen: &Value, key: &str, case: &str) {
    let drawn = row(seen, key).unwrap_or_else(|| panic!("{case}: no row for {key}: {seen:#}"));
    assert_eq!(drawn["recovered"], false, "{case}: {seen:#}");
    assert_ne!(
        seen["badge"],
        Value::Null,
        "{case}: the Now badge cleared: {seen:#}"
    );
    assert_eq!(
        seen["clear"],
        Value::Null,
        "{case}: an all-clear line: {seen:#}"
    );
}

/// The defect, on the router family. The page shows one account unusable.
/// The seat clears and the page's next poll samples it cleared, but is held
/// before it reaches the memory; the seat is marked unusable again and
/// another reader (the standalone attention route) records it, so the
/// memory's newest sample holds it active. The held poll is released only
/// after that reader has answered: its sample saw the seat clear and is
/// older than the memory's. What the page shows after that reply must still
/// be the problem the newest observation holds: the row, the head count,
/// the verdict, the Now badge and the favicon as before, with no all-clear
/// in between. The poll after it shows the same.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn older_empty_sample_cannot_clear_newer_problem() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().mark_unusable();
    daemon.state.test_hooks.hold_before_reconcile.arm();

    // Act
    let (result, other) = order_run(&daemon, 3, |h| async move {
        h.finish_poll_catching_next(&h.hooks().hold_before_gather)
            .await;
        h.hooks().hold_before_gather.arrived().await;
        h.clear_unusable();
        h.hooks().hold_before_reconcile.arm();
        h.hooks().hold_before_gather.release();
        h.hooks().hold_before_reconcile.arrived().await;
        h.mark_unusable();
        let other = h.other_reader().await;
        h.hooks().hold_before_reconcile.release();
        other
    });

    // Assert
    let served = result["served"].as_array().expect("served");
    let seen = result["seen"].as_array().expect("seen");
    assert_eq!(
        served_keys(&served[0], "active"),
        vec![UNUSABLE_KEY],
        "premise: poll 0 lists it"
    );
    assert_eq!(
        panel_keys(&other, "active"),
        vec![UNUSABLE_KEY],
        "premise: the other reader holds it"
    );
    assert_shows_active(&seen[0], UNUSABLE_KEY, "poll 0");
    assert_ne!(
        seen[0]["verdict_word"], HEALTHY,
        "premise: poll 0 is not healthy"
    );
    assert_shows_active(&seen[1], UNUSABLE_KEY, "after the late older reply");
    assert_eq!(
        visible(&seen[1]),
        visible(&seen[0]),
        "after the late older reply the page still shows the problem"
    );
    assert_shows_active(&seen[2], UNUSABLE_KEY, "the next poll");
}

/// The fresh-clear twin: the page shows one account unusable, the seat
/// clears, and the page's next ordinary poll (a newer sample, no other
/// reader in between) clears the list, the head count, the verdict, the Now
/// badge and the favicon, with no manual refresh. A display that kept every
/// problem it once showed fails here.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn newer_clear_sample_clears_the_shown_problem_on_the_next_poll() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().mark_unusable();
    daemon.state.test_hooks.hold_before_reconcile.arm();

    // Act
    let (result, _) = order_run(&daemon, 3, |h| async move {
        h.finish_poll_catching_next(&h.hooks().hold_before_gather)
            .await;
        h.hooks().hold_before_gather.arrived().await;
        h.clear_unusable();
        h.hooks().hold_before_gather.release();
        Value::Null
    });

    // Assert
    let served = result["served"].as_array().expect("served");
    let seen = result["seen"].as_array().expect("seen");
    assert_eq!(
        served_keys(&served[0], "active"),
        vec![UNUSABLE_KEY],
        "premise: poll 0 lists it"
    );
    assert_eq!(
        served_keys(&served[1], "active"),
        Vec::<String>::new(),
        "premise: poll 1 is clear"
    );
    assert_shows_active(&seen[0], UNUSABLE_KEY, "poll 0");
    for (i, after) in seen.iter().enumerate().skip(1) {
        let case = format!("poll {i}");
        let drawn = row(after, UNUSABLE_KEY);
        assert!(
            drawn.is_none_or(|r| r["recovered"] == true),
            "{case}: still drawn active: {after:#}"
        );
        assert_eq!(after["badge"], Value::Null, "{case}: {after:#}");
        assert_eq!(after["head_count"], "", "{case}: {after:#}");
        assert_eq!(after["verdict_word"], HEALTHY, "{case}: {after:#}");
        assert_eq!(after["favicon"], OK_ICON, "{case}: {after:#}");
    }
}

const OK_ICON: &str = "4caf50";
const STALE_ICON: &str = "9aa5b5";

/// The doctor family's analog. The page shows one doctor failure. The page's
/// next gather runs with the store repaired (so its report omits the
/// failure) and is held inside its gather; meanwhile the store is broken
/// again and another reader runs a whole gather that begins and ends
/// inside the held one and records the failure. The held gather is released
/// only after that reader has answered: it saw the store repaired and began
/// before the applied gather ended, so its result is read-only. What the
/// page shows after that reply must still be the failure: the row, the head
/// count and the Now badge as before. The store stays broken, so the poll
/// after it lists the failure again.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn older_doctor_gather_cannot_clear_a_newer_doctor_failure() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().break_store();
    daemon.state.test_hooks.hold_before_reconcile.arm();

    // Act
    let (result, other) = order_run(&daemon, 3, |h| async move {
        h.hooks().hold_before_reconcile.arrived().await;
        h.repair_store();
        h.hooks().hold_in_gather.arm();
        h.hooks().hold_before_reconcile.release();
        h.hooks().hold_in_gather.arrived().await;
        h.break_store();
        let other = h.other_reader().await;
        h.hooks().hold_in_gather.release();
        other
    });

    // Assert
    let served = result["served"].as_array().expect("served");
    let seen = result["seen"].as_array().expect("seen");
    assert_eq!(
        served_keys(&served[0], "active"),
        vec![DOCTOR_KEY],
        "premise: poll 0 lists it"
    );
    assert_eq!(
        panel_keys(&other, "active"),
        vec![DOCTOR_KEY],
        "premise: the other reader holds it"
    );
    assert_eq!(
        served[1]["coverage"], "current",
        "premise: the late reply carries its own report"
    );
    assert_shows_active(&seen[0], DOCTOR_KEY, "poll 0");
    assert_shows_active(&seen[1], DOCTOR_KEY, "after the late older gather");
    assert_eq!(
        visible(&seen[1]),
        visible(&seen[0]),
        "after the late older gather the page still shows the failure"
    );
}

/// The doctor family's fresh-clear twin: the page shows one doctor failure,
/// the store is repaired, and the page's next ordinary poll (a gather begun
/// after every applied one ended, no other reader) shows it recovered, with
/// no active row, no head count and no Now badge.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn newer_doctor_gather_clears_the_shown_failure_on_the_next_poll() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().break_store();
    daemon.state.test_hooks.hold_before_reconcile.arm();

    // Act
    let (result, _) = order_run(&daemon, 3, |h| async move {
        h.finish_poll_catching_next(&h.hooks().hold_before_gather)
            .await;
        h.hooks().hold_before_gather.arrived().await;
        h.repair_store();
        h.hooks().hold_before_gather.release();
        Value::Null
    });

    // Assert
    let served = result["served"].as_array().expect("served");
    let seen = result["seen"].as_array().expect("seen");
    assert_eq!(
        served_keys(&served[0], "active"),
        vec![DOCTOR_KEY],
        "premise: poll 0 lists it"
    );
    assert_eq!(
        served_keys(&served[1], "recovered"),
        vec![DOCTOR_KEY],
        "premise: poll 1 records the recovery"
    );
    assert_shows_active(&seen[0], DOCTOR_KEY, "poll 0");
    for (i, after) in seen.iter().enumerate().skip(1) {
        let case = format!("poll {i}");
        let drawn = row(after, DOCTOR_KEY).unwrap_or_else(|| panic!("{case}: {after:#}"));
        assert_eq!(drawn["recovered"], true, "{case}: {after:#}");
        assert_eq!(after["badge"], Value::Null, "{case}: {after:#}");
        assert_eq!(after["head_count"], "", "{case}: {after:#}");
        assert_eq!(after["favicon"], OK_ICON, "{case}: {after:#}");
    }
}

/// A failed /status poll after one that showed the problem: the page keeps
/// the problem and marks it not current. The verdict carries a note naming
/// the failure, the poll indicator says it is reconnecting and stale, and
/// the favicon turns grey.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn a_failed_poll_keeps_the_problem_and_marks_it_not_current() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().mark_unusable();

    // Act
    let (result, _) = order_run_failing(&daemon, 2, &[1], |_| async { Value::Null });

    // Assert
    let seen = result["seen"].as_array().expect("seen");
    assert_eq!(
        result["served"][1]["failed"], true,
        "premise: poll 1 failed"
    );
    assert_shows_active(&seen[0], UNUSABLE_KEY, "poll 0");
    assert_eq!(
        seen[0]["verdict_note"],
        Value::Null,
        "poll 0: {:#}",
        seen[0]
    );
    let failed = &seen[1];
    assert_shows_active(failed, UNUSABLE_KEY, "after the failed poll");
    assert_eq!(
        failed["verdict_word"], seen[0]["verdict_word"],
        "{failed:#}"
    );
    let note = failed["verdict_note"]
        .as_str()
        .unwrap_or_else(|| panic!("{failed:#}"));
    assert!(note.ends_with("the daemon cannot be reached"), "{note}");
    assert!(
        failed["poll"]
            .as_str()
            .is_some_and(|p| p.starts_with("Reconnecting - stale")),
        "{failed:#}"
    );
    assert_eq!(failed["favicon"], STALE_ICON, "{failed:#}");
}

/// Two successful polls in a row whose router sample is behind the
/// memory's (each sampled with the seat clear and held after sampling while
/// another reader records it unusable again), then an ordinary poll. Every one of them shows the problem the
/// newest observation holds, as live data: an active row, no verdict note,
/// a live poll indicator.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn repeated_behind_replies_keep_showing_the_newer_problem() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().mark_unusable();
    daemon.state.test_hooks.hold_before_reconcile.arm();

    // Act
    let (result, others) = order_run(&daemon, 4, |h| async move {
        let mut others = Vec::new();
        h.finish_poll_catching_next(&h.hooks().hold_before_gather)
            .await;
        for _ in 0..2 {
            h.hooks().hold_before_gather.arrived().await;
            h.clear_unusable();
            h.hooks().hold_before_reconcile.arm();
            h.hooks().hold_before_gather.release();
            h.hooks().hold_before_reconcile.arrived().await;
            h.mark_unusable();
            others.push(h.other_reader().await);
            h.hooks().hold_before_gather.arm();
            h.hooks().hold_before_reconcile.release();
        }
        h.hooks().hold_before_gather.arrived().await;
        h.hooks().hold_before_gather.release();
        Value::Array(others)
    });

    // Assert
    let served = result["served"].as_array().expect("served");
    let seen = result["seen"].as_array().expect("seen");
    for other in others.as_array().expect("others") {
        assert_eq!(panel_keys(other, "active"), vec![UNUSABLE_KEY], "premise");
    }
    assert_eq!(
        others.as_array().map(Vec::len),
        Some(2),
        "premise: one other reader per behind poll"
    );
    assert_eq!(
        served_keys(&served[0], "active"),
        vec![UNUSABLE_KEY],
        "premise: poll 0 lists it"
    );
    assert_shows_active(&seen[0], UNUSABLE_KEY, "poll 0");
    let shown: Vec<Value> = seen.iter().map(visible).collect();
    for i in [1, 2, 3] {
        assert_shows_active(&seen[i], UNUSABLE_KEY, &format!("poll {i}: {shown:#?}"));
        assert_eq!(seen[i]["verdict_note"], Value::Null, "poll {i}");
        assert!(
            seen[i]["poll"]
                .as_str()
                .is_some_and(|p| p.starts_with("Live - ")),
            "poll {i}: {:#}",
            seen[i]
        );
    }
}

/// A poll whose doctor gather fails (coverage `unavailable`) after one that
/// showed a doctor failure: the failure held in memory stays listed active,
/// and the list, its head count, the verdict, the Now badge and the Doctor
/// badge read as before. Whether the page marks the doctor data as not
/// current is left open here.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn a_poll_with_no_doctor_report_keeps_the_held_failure_listed() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().break_store();
    daemon.state.test_hooks.hold_before_reconcile.arm();

    // Act
    let (result, _) = order_run(&daemon, 2, |h| async move {
        h.hooks().hold_before_reconcile.arrived().await;
        h.hooks()
            .fail_next_doctor_gather
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.hooks().hold_before_reconcile.release();
        Value::Null
    });

    // Assert
    let served = result["served"].as_array().expect("served");
    let seen = result["seen"].as_array().expect("seen");
    assert_eq!(served[0]["coverage"], "current", "premise");
    assert_eq!(served[1]["coverage"], "unavailable", "premise");
    assert_eq!(
        served_keys(&served[1], "active"),
        vec![DOCTOR_KEY],
        "premise: held from memory"
    );
    assert_shows_active(&seen[1], DOCTOR_KEY, "after the unavailable gather");
    for field in [
        "head_count",
        "verdict_word",
        "verdict_text",
        "badge",
        "doctor_badge",
    ] {
        assert_eq!(seen[1][field], seen[0][field], "{field}: {:#}", seen[1]);
    }
}

/// The reverse of the defect: an older problem cannot undo a fresh
/// recovery. The page shows one account unusable. Its next poll samples the
/// seat still unusable and is held before it reaches the memory; the seat
/// clears and another reader records the recovery. The held poll is
/// released only after that reader has answered: its sample is older and
/// saw the problem. What the page shows after that reply is the recovery:
/// no active row, no head count, no Now badge, a healthy verdict and a green
/// favicon. The recovery is newer than the late reply's own instant, so its
/// row says only "recovered", with no age. The next ordinary poll shows the
/// recovery with its age.
#[test]
#[ignore = "drives a system headless Chrome"]
#[serial_test::serial]
fn older_problem_sample_cannot_undo_a_newer_recovery() {
    // Arrange
    let daemon = LiveDaemon::new();
    daemon.handle().mark_unusable();
    daemon.state.test_hooks.hold_before_reconcile.arm();

    // Act
    let (result, other) = order_run(&daemon, 3, |h| async move {
        h.finish_poll_catching_next(&h.hooks().hold_before_reconcile)
            .await;
        h.hooks().hold_before_reconcile.arrived().await;
        // The held poll's instant is taken before the hold; the recovery is
        // dated by the other reader's, which must fall in a later millisecond.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        h.clear_unusable();
        let other = h.other_reader().await;
        h.hooks().hold_before_reconcile.release();
        other
    });

    // Assert
    let served = result["served"].as_array().expect("served");
    let seen = result["seen"].as_array().expect("seen");
    assert_eq!(
        served_keys(&served[0], "active"),
        vec![UNUSABLE_KEY],
        "premise: poll 0 lists it"
    );
    assert_eq!(
        panel_keys(&other, "recovered"),
        vec![UNUSABLE_KEY],
        "premise: the other reader recorded the recovery"
    );
    assert_shows_active(&seen[0], UNUSABLE_KEY, "poll 0");
    for (i, after) in seen.iter().enumerate().skip(1) {
        let case = format!("poll {i}");
        let drawn = row(after, UNUSABLE_KEY).unwrap_or_else(|| panic!("{case}: {after:#}"));
        assert_eq!(drawn["recovered"], true, "{case}: {after:#}");
        assert_eq!(after["badge"], Value::Null, "{case}: {after:#}");
        assert_eq!(after["head_count"], "", "{case}: {after:#}");
        assert_eq!(after["verdict_word"], HEALTHY, "{case}: {after:#}");
        assert_eq!(after["favicon"], OK_ICON, "{case}: {after:#}");
    }
    let late = row(&seen[1], UNUSABLE_KEY).expect("drawn");
    assert!(
        late["text"]
            .as_str()
            .is_some_and(|t| t.ends_with("recovered")),
        "the late reply's row has no age: {late:#}"
    );
    let next = row(&seen[2], UNUSABLE_KEY).expect("drawn");
    assert!(
        next["text"]
            .as_str()
            .is_some_and(|t| t.contains("recovered under 1 min ago")),
        "control: the next poll dates it: {next:#}"
    );
}
