//! A stored login that cannot be renewed for now while another target can take
//! the request, with the real credentials store, the real provider and, where
//! the client's answer matters, a real daemon: the request goes on to the next
//! login or model, the login costs one token call and stays in service, and
//! the client gets an error only when every target failed. The upstream and
//! the token endpoint are local, and every token is synthetic.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use futures::TryStreamExt as _;
use routectl_auth::OAuthStore;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow, TokenEndpoint};
use routectl_auth::oauth::unix_now;
use routectl_core::{ChatRequest, Error};
use routectl_router::{CURRENT_CONFIG_VERSION, Config, Router};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::observation_reconcile_daemon_tests::Daemon;
use super::router_build::build_router_from_config;
use super::test_support::isolate_usage_db;

/// How long a test that hangs goes on.
const WAIT: Duration = Duration::from_mins(1);
/// The attempt deadline of the tests that let it pass. They run on tokio's
/// paused clock, which [`hold_clock`] keeps from moving by itself, so a slow
/// machine does not use the deadline up.
const DEADLINE: Duration = Duration::from_millis(300);

/// How many times [`pause`] waits for a request that should not come.
const EARLY_PAUSES: usize = 25;

/// What the upstream answers the tokens of one login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upstream {
    Serves,
    /// Rejects the token stored at the start and serves every later one.
    RejectsTheFirst,
    RejectsAll,
    /// Rejects every token and names it as the cause.
    RejectsAllByName,
    Fails(u16),
}

/// What the token endpoint does for one login.
#[derive(Clone, Debug)]
enum Renewal {
    Answers(ScriptedRefresh),
    /// Issues a new token that cannot be written to the credentials file.
    IsNotSaved,
    /// The same in a command, which ends before a later save.
    IsNotSavedByACommand,
    /// Issues a new token. The first call is answered once it is let go.
    Hangs,
    /// Finally refuses the login. The first call is answered once it is let go.
    HangsAndRefuses,
}

/// Each failure of a renewal that may pass.
fn passing_failures() -> [Renewal; 8] {
    [
        Renewal::Answers(ScriptedRefresh::Transient),
        Renewal::Answers(ScriptedRefresh::NoToken),
        Renewal::Answers(ScriptedRefresh::TokenEndpoint(400)),
        Renewal::Answers(ScriptedRefresh::TokenEndpoint(401)),
        Renewal::Answers(ScriptedRefresh::TokenEndpoint(403)),
        Renewal::Answers(ScriptedRefresh::TokenEndpoint(429)),
        Renewal::Answers(ScriptedRefresh::TokenEndpoint(503)),
        Renewal::IsNotSavedByACommand,
    ]
}

/// The local servers. Login `x` holds `x-0` and, once renewed, `x-1`.
#[derive(Debug)]
struct World {
    upstream: BTreeMap<&'static str, Upstream>,
    renewal: BTreeMap<&'static str, Renewal>,
    /// The tokens the upstream saw, in order.
    sent: Mutex<Vec<String>>,
    /// Token calls by login.
    calls: Mutex<BTreeMap<String, usize>>,
    let_go: Notify,
    /// Login b's first request lets the hanging token call go and waits for
    /// the new token to be stored.
    b_lets_go: AtomicBool,
    creds: PathBuf,
}

#[async_trait::async_trait]
impl TokenEndpoint for World {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        let login = refresh_token.strip_prefix("rt-").expect("a refresh token");
        let is_first = {
            let mut calls = self.calls.lock().unwrap();
            let count = calls.entry(login.to_string()).or_default();
            *count += 1;
            *count == 1
        };
        let hangs = matches!(
            self.renewal[login],
            Renewal::Hangs | Renewal::HangsAndRefuses
        );
        if hangs && is_first {
            self.let_go.notified().await;
        }
        let minted = || ScriptedRefresh::MintPair {
            access: format!("{login}-1"),
            refresh: format!("rt-{login}"),
            expires_in: Some(3600),
        };
        match &self.renewal[login] {
            Renewal::Answers(ScriptedRefresh::Mint(_))
            | Renewal::IsNotSaved
            | Renewal::IsNotSavedByACommand
            | Renewal::Hangs => minted(),
            Renewal::Answers(answer) => answer.clone(),
            Renewal::HangsAndRefuses => ScriptedRefresh::RefreshExpired,
        }
    }
}

impl World {
    async fn await_saved(&self, token: &str) {
        let deadline = Instant::now() + WAIT;
        while !std::fs::read_to_string(&self.creds)
            .unwrap()
            .contains(token)
        {
            assert!(Instant::now() < deadline, "{token} was never stored");
            pause().await;
        }
    }
}

/// A moment of real time, also while tokio's clock is paused.
pub(super) async fn pause() {
    let moment = || std::thread::sleep(Duration::from_millis(2));
    tokio::task::spawn_blocking(moment).await.unwrap();
}

/// Keep tokio's paused clock where it is until the sender is dropped. Tokio
/// takes a runtime that only waits for a socket as idle and would move the
/// clock to the next timer, past an answer already on its way; it never does
/// while a blocking task runs. A test that hangs gets its clock back after
/// [`WAIT`], and the timeout of its request then ends it.
pub(super) fn hold_clock() -> mpsc::Sender<()> {
    let (hold, released) = mpsc::channel::<()>();
    tokio::task::spawn_blocking(move || released.recv_timeout(WAIT));
    hold
}

async fn answer(
    State(world): State<Arc<World>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    let bearer = headers["authorization"].to_str().unwrap();
    let token = bearer.strip_prefix("Bearer ").unwrap().to_string();
    let (login, number) = token.split_once('-').unwrap();
    world.sent.lock().unwrap().push(token.clone());
    if login == "b" && world.b_lets_go.swap(false, Ordering::SeqCst) {
        world.let_go.notify_one();
        world.await_saved("a-1").await;
    }
    let refusal = |status: u16, message: String| {
        let body = json!({"type": "error",
                          "error": {"type": "api_error", "message": message}});
        let status = StatusCode::from_u16(status).unwrap();
        (status, [("retry-after", "3")], axum::Json(body)).into_response()
    };
    match world.upstream[login] {
        Upstream::Fails(status) => return refusal(status, format!("{login} fails")),
        Upstream::RejectsAll => return refusal(401, format!("{login} is rejected")),
        Upstream::RejectsAllByName => {
            let body = json!({"type": "error", "error": {
                "type": "authentication_error", "message": "OAuth access token is invalid."}});
            return (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
        }
        Upstream::RejectsTheFirst if number == "0" => {
            return refusal(401, format!("{login} is rejected"));
        }
        Upstream::RejectsTheFirst | Upstream::Serves => {}
    }
    if uri.path().ends_with("count_tokens") {
        return axum::Json(json!({"input_tokens": 7})).into_response();
    }
    let mut message = json!({
        "id": "msg_1", "type": "message", "role": "assistant",
        "content": [{"type": "text", "text": "ok"}], "model": "claude-sonnet-4-6",
        "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1}});
    if body["stream"] != true {
        return axum::Json(message).into_response();
    }
    message["content"] = json!([]);
    message["stop_reason"] = Value::Null;
    let events: String = [
        json!({"type": "message_start", "message": message}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
    .iter()
    .map(|event| {
        let name = event["type"].as_str().unwrap();
        format!("event: {name}\ndata: {event}\n\n")
    })
    .collect();
    ([("content-type", "text/event-stream")], events).into_response()
}

/// Model `pooled` on a pool of logins a and b, `a1` and `a2` on login a, `b1`
/// on login b, and the chains `pair` and `back` over them.
fn config_text(server: &str, deadline: Option<Duration>) -> String {
    let mut text =
        format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\njitter_ms = 0\n");
    if let Some(ms) = deadline.map(|deadline| deadline.as_millis()) {
        text.push_str(&format!(
            "request_timeout_ms = {ms}\nstream_first_byte_timeout_ms = {ms}\n"
        ));
    }
    for login in ["a", "b"] {
        text.push_str(&format!(
            "[providers.{login}]\nformat = \"anthropic-messages\"\nbase_url = \"{server}\"\n\
             credential = \"oauth://test-loopback#{login}\"\nauth = \"bearer\"\n"
        ));
    }
    for (model, provider) in [("pooled", "both"), ("a1", "a"), ("a2", "a"), ("b1", "b")] {
        text.push_str(&format!(
            "[models.{model}]\nprovider = \"{provider}\"\nupstream = \"claude-sonnet-4-6\"\n"
        ));
    }
    text + "[pools.both]\nmembers = [\"a\", \"b\"]\n\
            [aliases]\npair = [\"a1\", \"b1\"]\nback = [\"a1\", \"b1\", \"a2\"]\n"
}

/// Both logins live an hour; login a has `left_a` seconds of it to go.
fn write_logins(creds: &Path, left_a: u64) {
    let now = unix_now();
    let record = |login: &str, left: u64| {
        json!({"access_token": format!("{login}-0"), "refresh_token": format!("rt-{login}"),
               "token_type": "Bearer", "expires_at_unix": now + left, "scopes": [],
               "obtained_at_unix": now + left - 3600,
               "account": {"email": null, "account_id": null}})
    };
    let file = json!({"schema_version": 1, "providers": {
        "test-loopback#a": record("a", left_a), "test-loopback#b": record("b", 3600)}});
    std::fs::write(creds, serde_json::to_vec(&file).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Surface {
    Whole,
    Streamed,
    Count,
}

const SURFACES: [Surface; 3] = [Surface::Whole, Surface::Streamed, Surface::Count];

/// One row: login a, which cannot be renewed, and login b.
struct Case {
    a: Upstream,
    /// How many seconds login a's token has left.
    left_a: u64,
    renewal_a: Renewal,
    b: Upstream,
    renewal_b: Renewal,
    /// How long an attempt may take, if not the minutes of the default.
    deadline: Option<Duration>,
}

impl Case {
    /// Login a is rejected and its renewal goes as `renewal_a`; b serves.
    const fn rejected(renewal_a: Renewal) -> Self {
        Self {
            a: Upstream::RejectsTheFirst,
            left_a: 3600,
            renewal_a,
            b: Upstream::Serves,
            renewal_b: Renewal::Answers(ScriptedRefresh::Transient),
            deadline: None,
        }
    }

    /// [`Self::rejected`] for a request that waits until its deadline.
    fn left_waiting(renewal_a: Renewal) -> Self {
        Self {
            deadline: Some(DEADLINE),
            ..Self::rejected(renewal_a)
        }
    }
}

struct Rig {
    world: Arc<World>,
    router: Router,
    store: Arc<OAuthStore>,
    config: Arc<Config>,
    server: tokio::task::JoinHandle<()>,
    _clock: mpsc::Sender<()>,
    _dir: tempfile::TempDir,
    _usage_dir: tempfile::TempDir,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Rig {
    async fn new(case: Case) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("credentials.json");
        write_logins(&creds, 3600);
        let is_command = matches!(case.renewal_a, Renewal::IsNotSavedByACommand);
        let is_unsaved = is_command || matches!(case.renewal_a, Renewal::IsNotSaved);
        let world = Arc::new(World {
            upstream: BTreeMap::from([("a", case.a), ("b", case.b)]),
            renewal: BTreeMap::from([("a", case.renewal_a), ("b", case.renewal_b)]),
            sent: Mutex::default(),
            calls: Mutex::default(),
            let_go: Notify::new(),
            b_lets_go: AtomicBool::new(false),
            creds: creds.clone(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .fallback(answer)
            .with_state(world.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let flow = ScriptedRefreshFlow::answered_by(world.clone());
        let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, Arc::new(flow))
            .await
            .unwrap();
        if !is_command {
            store.keep_running();
        }
        let store = Arc::new(store);
        let mut config =
            routectl_router::parse_config(&config_text(&address, case.deadline)).unwrap();
        let usage_dir = isolate_usage_db(&mut config);
        let config = Arc::new(config);
        let router = build_router_from_config(config.clone(), store.clone())
            .await
            .unwrap();
        write_logins(&creds, case.left_a);
        store.reload_from_disk().await.unwrap();
        store.require_request_record_for_tests();
        // The pause after a failed renewal lasts however slow the machine is.
        store.set_cooldown_clock_for_tests(unix_now());
        if is_unsaved {
            // The lock file of a write cannot be opened.
            std::fs::create_dir(creds.with_file_name("credentials.json.lock")).unwrap();
        }
        Self {
            world,
            router,
            store,
            config,
            server,
            _clock: hold_clock(),
            _dir: dir,
            _usage_dir: usage_dir,
        }
    }

    async fn send(&self, model: &str, surface: Surface) -> Result<(), Error> {
        self.send_with_max_tokens(16, model, surface).await
    }

    async fn send_probe(&self, model: &str, surface: Surface) -> Result<(), Error> {
        self.send_with_max_tokens(1, model, surface).await
    }

    async fn send_with_max_tokens(
        &self,
        max_tokens: u32,
        model: &str,
        surface: Surface,
    ) -> Result<(), Error> {
        let request: ChatRequest = serde_json::from_value(json!({
            "model": model, "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": "hi"}]}))
        .unwrap();
        let answer = async {
            match surface {
                Surface::Whole => self.router.complete(request).await.map(drop),
                Surface::Count => self.router.count_tokens(request).await.map(drop),
                Surface::Streamed => {
                    let chunks = self.router.stream(request).await?;
                    chunks.try_for_each(|_| async { Ok(()) }).await
                }
            }
        };
        tokio::time::timeout(WAIT, Box::pin(answer))
            .await
            .expect("the request ends")
    }

    async fn await_token_call(&self) {
        let deadline = Instant::now() + WAIT;
        while self.calls() == [0, 0] {
            assert!(Instant::now() < deadline, "no token call was made");
            pause().await;
        }
    }

    /// The deadline of a request passes while it waits for the renewal.
    async fn pass_deadline(&self) {
        self.await_token_call().await;
        tokio::time::advance(DEADLINE).await;
    }

    /// The answers to `requests`, each of which waits until its deadline. The
    /// clock goes on until the last answer, since each wait starts at its own
    /// time.
    async fn outwait<T>(&self, requests: impl Future<Output = T>) -> T {
        let deadlines = async {
            self.await_token_call().await;
            let end = Instant::now() + WAIT;
            loop {
                assert!(Instant::now() < end, "the requests never ended");
                tokio::time::advance(Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            biased;
            answers = requests => answers,
            () = deadlines => unreachable!("the clock moves until the answers are in"),
        }
    }

    /// Let the hanging token call go and wait until its refusal is noted.
    async fn refuse(&self) {
        self.world.let_go.notify_one();
        let deadline = Instant::now() + WAIT;
        while self.store.renewal_failures().is_empty() {
            assert!(Instant::now() < deadline, "the refusal was never noted");
            pause().await;
        }
    }

    /// Token calls for logins a and b.
    fn calls(&self) -> [usize; 2] {
        let calls = self.world.calls.lock().unwrap();
        ["a", "b"].map(|login| calls.get(login).copied().unwrap_or(0))
    }

    fn sent(&self) -> Vec<String> {
        self.world.sent.lock().unwrap().clone()
    }

    /// Whether login a is marked unusable, and whether it is paused.
    fn state_of_a(&self) -> (bool, bool) {
        let targets = self.router.status_targets(Instant::now());
        let gate = &targets.iter().find(|t| t.nickname == "a2").unwrap().gate;
        (
            gate.credential_unusable.is_some(),
            gate.credential_park.is_some(),
        )
    }

    /// Whether every target is neither paused nor marked.
    fn is_untouched(&self) -> bool {
        self.router
            .status_targets(Instant::now())
            .iter()
            .all(|target| {
                target.gate.credential_unusable.is_none() && target.gate.credential_park.is_none()
            })
    }
}

#[tokio::test]
async fn the_next_login_or_model_serves_for_one_token_call_however_many_requests_come() {
    for failure in passing_failures() {
        for left_a in [3600, 5] {
            for (model, surface, parallel) in [
                ("pooled", Surface::Whole, 1),
                ("pooled", Surface::Streamed, 8),
                ("pooled", Surface::Count, 1),
                ("pooled", Surface::Count, 8),
                ("pair", Surface::Whole, 8),
                ("pair", Surface::Streamed, 1),
                ("pair", Surface::Count, 8),
            ] {
                // Arrange
                let rig = Rig::new(Case {
                    left_a,
                    ..Case::rejected(failure.clone())
                })
                .await;

                // Act
                let together = (0..parallel).map(|_| rig.send(model, surface));
                let first = futures::future::join_all(together).await;
                let next = rig.send(model, surface).await;

                // Assert
                let case = format!("{failure:?}, {left_a} s left, {model} {surface:?} {parallel}");
                assert!(first.iter().all(Result::is_ok), "{case}: {first:?}");
                assert!(next.is_ok(), "{case}, during the pause: {next:?}");
                assert_eq!(rig.calls(), [1, 0], "{case}");
                assert!(rig.is_untouched(), "{case}");
            }
        }
    }
}

/// The token was due, so the request spent its one call on it. The new token
/// is rejected as well, and a second call is refused.
#[tokio::test]
async fn a_request_that_has_spent_its_token_call_goes_on_to_the_next_login() {
    for surface in SURFACES {
        // Arrange
        let mints = Renewal::Answers(ScriptedRefresh::Mint(String::new()));
        let rig = Rig::new(Case {
            a: Upstream::RejectsAll,
            left_a: 240,
            ..Case::rejected(mints)
        })
        .await;

        // Act
        let answer = rig.send("pooled", surface).await;

        // Assert
        assert!(answer.is_ok(), "{surface:?}: {answer:?}");
        assert_eq!(rig.sent(), ["a-1", "b-0"], "{surface:?}");
        assert_eq!(rig.calls(), [1, 0], "{surface:?}");
        assert!(rig.is_untouched(), "{surface:?}");
    }
}

/// The chain names login a again on a second model. It is offered once more
/// there, for no second token call, and its error is the last of three equals. A
/// command that renewed the login and could not save it does not send the
/// spent login again.
#[tokio::test]
async fn a_chain_that_comes_back_to_the_login_makes_one_token_call_and_ends() {
    for surface in [Surface::Whole, Surface::Streamed] {
        for failure in passing_failures() {
            // Arrange
            let rig = Rig::new(Case {
                b: Upstream::Fails(503),
                ..Case::rejected(failure.clone())
            })
            .await;

            // Act
            let answer = rig.send("back", surface).await;

            // Assert
            let case = format!("{surface:?} {failure:?}");
            assert!(
                matches!(answer, Err(Error::StoredLogin(_))),
                "{case}: {answer:?}"
            );
            let sent: &[&str] = match failure {
                Renewal::IsNotSavedByACommand => &["a-0", "b-0"],
                _ => &["a-0", "b-0", "a-0"],
            };
            assert_eq!(rig.sent(), sent, "{case}");
            assert_eq!(rig.calls(), [1, 0], "{case}");
        }
    }
}

/// The gateway goes on with a renewed login that it could not save as with one
/// that it could: the new token goes out, and one that is rejected as well
/// costs no second token call, in this request or the next. Only a rejection
/// that names the token pauses the login.
#[tokio::test]
async fn a_chain_walks_an_unsaved_login_as_a_saved_one() {
    let rows = [
        (Upstream::RejectsTheFirst, true, false),
        (Upstream::RejectsAll, false, false),
        (Upstream::RejectsAllByName, false, true),
    ];
    for surface in [Surface::Whole, Surface::Streamed] {
        for (a, is_served, is_paused) in rows {
            let mut walks = Vec::new();
            for renewal in [
                Renewal::Answers(ScriptedRefresh::Mint(String::new())),
                Renewal::IsNotSaved,
            ] {
                // Arrange
                let rig = Rig::new(Case {
                    a,
                    b: Upstream::Fails(503),
                    ..Case::rejected(renewal)
                })
                .await;

                // Act
                let mut walk = Vec::new();
                for _ in 0..2 {
                    let answer = rig.send("back", surface).await;
                    let answer = answer.map_err(|err| err.to_string());
                    walk.push((answer, rig.sent(), rig.calls(), rig.state_of_a()));
                }
                walks.push(walk);
            }

            // Assert
            let case = format!("{surface:?} {a:?}");
            assert_eq!(walks[0], walks[1], "{case}");
            for (answer, sent, calls, state) in &walks[1] {
                assert_eq!(sent[..2], ["a-0", "a-1"], "{case}");
                assert_eq!(answer.is_ok(), is_served, "{case}: {answer:?}");
                assert_eq!(*calls, [1, 0], "{case}");
                assert_eq!(*state, (false, is_paused), "{case}");
            }
        }
    }
}

/// Both logins are rejected and neither can be renewed: 8 parallel requests,
/// then 8 more during the pauses.
#[tokio::test]
async fn two_rejected_logins_cost_one_token_call_each() {
    for surface in SURFACES {
        for failure in passing_failures() {
            // Arrange
            let rig = Rig::new(Case {
                b: Upstream::RejectsAll,
                ..Case::rejected(failure.clone())
            })
            .await;

            // Act
            for _ in 0..2 {
                let together = (0..8).map(|_| rig.send("pair", surface));
                let answers = futures::future::join_all(together).await;
                assert!(
                    answers
                        .iter()
                        .all(|answer| matches!(answer, Err(Error::StoredLogin(_)))),
                    "{surface:?} {failure:?}: {answers:?}"
                );
            }

            // Assert
            assert_eq!(rig.calls(), [1, 1], "{surface:?} {failure:?}");
        }
    }
}

/// The token call hangs. The wait ends at the deadline and login b serves; the
/// renewal goes on, and the next request is served with the new token.
#[tokio::test(start_paused = true)]
async fn a_hanging_renewal_is_left_at_the_deadline_and_finished_for_the_next_request() {
    for surface in SURFACES {
        // Arrange
        let rig = Rig::new(Case::left_waiting(Renewal::Hangs)).await;

        // Act
        let request = rig.send("pooled", surface);
        let (left, ()) = tokio::join!(request, rig.pass_deadline());
        let untouched = rig.is_untouched();
        rig.world.let_go.notify_one();
        rig.world.await_saved("a-1").await;
        let next = rig.send("pooled", surface).await;

        // Assert
        assert!(left.is_ok(), "{surface:?}: {left:?}");
        assert!(next.is_ok(), "{surface:?}: {next:?}");
        assert!(untouched, "{surface:?}");
        assert_eq!(rig.sent(), ["a-0", "b-0", "a-1"], "{surface:?}");
        assert_eq!(rig.calls(), [1, 0], "{surface:?}");
    }
}

/// The final refusal comes when every request has left at its deadline: 4 in
/// turn or 8 parallel. The next ones take it without a call and set the login
/// aside, as they do when they hear the refusal themselves: a rejected login is
/// marked, one that was only due is paused. They use the login's second model,
/// because the deadline of an attempt that renews first counts at the breaker.
#[tokio::test(start_paused = true)]
async fn a_final_refusal_after_the_deadline_sets_the_login_aside_without_a_second_call() {
    for surface in SURFACES {
        for left_a in [3600, 240, 5] {
            for (in_turn, parallel) in [(4, 1), (1, 8)] {
                // Arrange
                let rig = Rig::new(Case {
                    left_a,
                    ..Case::left_waiting(Renewal::HangsAndRefuses)
                })
                .await;
                let send = |model| (0..parallel).map(move |_| model);
                let together = |model| {
                    futures::future::join_all(send(model).map(|model| rig.send(model, surface)))
                };

                // Act
                let left = rig.outwait(together("a1")).await;
                rig.refuse().await;
                for _ in 0..in_turn {
                    together("a2").await;
                }

                // Assert
                let case = format!("{surface:?}, {left_a} s left, {in_turn} x {parallel}");
                assert!(left.iter().all(Result::is_err), "{case}: {left:?}");
                assert_eq!(rig.calls(), [1, 0], "{case}");
                assert_eq!(rig.state_of_a(), (left_a == 3600, left_a != 3600), "{case}");
            }
        }
    }
}

/// A probe never sets a login aside, so it gets the refusal nobody heard
/// without a call and leaves it to the next ordinary request.
#[tokio::test(start_paused = true)]
async fn a_probe_leaves_a_final_refusal_nobody_heard_to_the_next_request() {
    for surface in SURFACES {
        for left_a in [3600, 240] {
            for probes in [1, 2] {
                // Arrange
                let rig = Rig::new(Case {
                    left_a,
                    ..Case::left_waiting(Renewal::HangsAndRefuses)
                })
                .await;

                // Act
                let mut seen = Vec::new();
                for round in 0..3 {
                    let request = rig.send("a1", surface);
                    let left = if round == 0 {
                        let left = rig.outwait(request).await;
                        rig.refuse().await;
                        left
                    } else {
                        request.await
                    };
                    assert!(left.is_err(), "{surface:?}: {left:?}");
                    for _ in 0..probes {
                        let probe = rig.send_probe("a2", surface).await;
                        assert!(probe.is_err(), "{surface:?}: {probe:?}");
                    }
                    seen.push((rig.calls()[0], rig.state_of_a()));
                }

                // Assert
                let aside = (left_a == 3600, left_a != 3600);
                assert_eq!(
                    seen,
                    [(1, (false, false)), (1, aside), (1, aside)],
                    "{surface:?}, {left_a} s left, {probes} probes"
                );
            }
        }
    }
}

/// A probe that hears the refusal of its own token call leaves nothing: the
/// next one asks for itself, and only the ordinary request sets the login aside.
#[tokio::test]
async fn a_probe_that_hears_the_refusal_of_its_own_call_leaves_none() {
    for surface in SURFACES {
        for left_a in [3600, 240] {
            // Arrange
            let refuses = Renewal::Answers(ScriptedRefresh::RefreshExpired);
            let rig = Rig::new(Case {
                left_a,
                ..Case::rejected(refuses)
            })
            .await;

            // Act
            let mut seen = Vec::new();
            for is_probe in [true, true, false] {
                let answer = if is_probe {
                    rig.send_probe("a2", surface).await
                } else {
                    rig.send("a2", surface).await
                };
                assert!(answer.is_err(), "{surface:?}: {answer:?}");
                seen.push((rig.calls()[0], rig.state_of_a()));
            }

            // Assert
            let aside = (left_a == 3600, left_a != 3600);
            assert_eq!(
                seen,
                [(1, (false, false)), (2, (false, false)), (3, aside)],
                "{surface:?}, {left_a} s left"
            );
        }
    }
}

/// The renewed login could not be saved, and the request goes on: with the
/// next login in a command, with the renewed login in the gateway. The log says
/// so without the file's path, which holds the home directory.
#[tokio::test]
async fn the_log_of_a_failed_save_holds_no_path() {
    let kept = "renewed login could not be saved; it is used from memory and saved once \
                credentials.json can be written";
    let dropped = "renewed login could not be saved; its new token is dropped";
    let walks_on = r#"StoredLogin("the renewed login could not be saved")"#;
    for surface in SURFACES {
        for (renewal, warning, walk_on) in [
            (Renewal::IsNotSaved, kept, None),
            (Renewal::IsNotSavedByACommand, dropped, Some(walks_on)),
        ] {
            // Arrange: the error of a damaged file names its path.
            let case = format!("{surface:?} {renewal:?}");
            let rig = Rig::new(Case::rejected(renewal)).await;
            let lock = rig.world.creds.with_file_name("credentials.json.lock");
            std::fs::remove_dir(lock).unwrap();
            std::fs::write(&rig.world.creds, "{").unwrap();

            // Act
            let request = Box::pin(rig.send("pooled", surface));
            let (answer, events) = routectl_testkit::with_capture(request).await;

            // Assert
            assert!(answer.is_ok(), "{case}: {answer:?}");
            let warnings = events.iter().filter(|event| event.message == warning);
            assert_eq!(warnings.count(), 1, "{case}");
            let lines: Vec<_> = events
                .iter()
                .filter(|event| event.message == "fallback to next")
                .map(|event| event.field("error"))
                .collect();
            assert_eq!(lines, Vec::from_iter(walk_on.map(Some)), "{case}");
            let folder = rig.world.creds.parent().unwrap().display().to_string();
            assert!(!format!("{events:?}").contains(&folder), "{case}");
        }
    }
}

/// The renewal the request no longer waited for ends while login b answers, so
/// login a serves when the chain comes back to it.
#[tokio::test(start_paused = true)]
async fn a_renewal_that_ends_during_the_walk_serves_when_the_chain_comes_back() {
    for surface in [Surface::Whole, Surface::Streamed] {
        // Arrange
        let rig = Rig::new(Case {
            b: Upstream::Fails(503),
            ..Case::left_waiting(Renewal::Hangs)
        })
        .await;
        rig.world.b_lets_go.store(true, Ordering::SeqCst);

        // Act
        let request = rig.send("back", surface);
        let (answer, ()) = tokio::join!(request, rig.pass_deadline());

        // Assert
        assert!(answer.is_ok(), "{surface:?}: {answer:?}");
        assert_eq!(rig.sent(), ["a-0", "b-0", "a-1"], "{surface:?}");
        assert_eq!(rig.calls(), [1, 0], "{surface:?}");
    }
}

/// Login a is renewed, and its new token waits for the credentials file, which
/// another process keeps locked. The request waits as long as an attempt may
/// take and goes on to login b; the token is saved once the file is free.
#[tokio::test(start_paused = true)]
async fn a_login_that_waits_for_the_locked_file_leaves_the_request_to_the_next_at_the_deadline() {
    for surface in SURFACES {
        for (left_a, sent) in [(5, &["b-0", "a-1"][..]), (3600, &["a-0", "b-0", "a-1"])] {
            // Arrange
            let mints = Renewal::Answers(ScriptedRefresh::Mint(String::new()));
            let rig = Rig::new(Case {
                left_a,
                ..Case::left_waiting(mints)
            })
            .await;
            let lock_path = rig.world.creds.with_file_name("credentials.json.lock");
            let lock = std::fs::File::create(lock_path).unwrap();
            lock.lock().unwrap();

            // Act
            let request = rig.send("pooled", surface);
            let deadline = async {
                let last = Duration::from_millis(1);
                rig.await_token_call().await;
                tokio::time::advance(DEADLINE.saturating_sub(last)).await;
                // Real time for a request to login b that is on its way too early.
                for _ in 0..EARLY_PAUSES {
                    pause().await;
                }
                let early = rig.sent();
                tokio::time::advance(last).await;
                early
            };
            let (left, early) = tokio::join!(request, deadline);
            let untouched = rig.is_untouched();
            drop(lock);
            rig.world.await_saved("a-1").await;
            let next = rig.send("pooled", surface).await;

            // Assert
            let case = format!("{surface:?}, {left_a} s left");
            assert!(!early.contains(&"b-0".to_string()), "{case}: {early:?}");
            assert!(left.is_ok(), "{case}: {left:?}");
            assert!(untouched, "{case}");
            assert!(next.is_ok(), "{case}: {next:?}");
            assert_eq!(rig.sent(), sent, "{case}");
            assert_eq!(rig.calls(), [1, 0], "{case}");
        }
    }
}

/// The client leaves while its request waits for the renewal: no other login
/// is dialed for it, and the renewal is finished for the next request.
#[tokio::test]
async fn a_client_that_leaves_during_the_wait_loses_nothing_for_the_next_one() {
    for surface in SURFACES {
        // Arrange
        let rig = Rig::new(Case::rejected(Renewal::Hangs)).await;

        // Act
        tokio::select! {
            answer = rig.send("pooled", surface) => panic!("{surface:?}: {answer:?}"),
            () = rig.await_token_call() => {}
        }
        rig.world.let_go.notify_one();
        rig.world.await_saved("a-1").await;
        let next = rig.send("pooled", surface).await;

        // Assert
        assert!(next.is_ok(), "{surface:?}: {next:?}");
        assert_eq!(rig.sent(), ["a-0", "a-1"], "{surface:?}");
        assert_eq!(rig.calls(), [1, 0], "{surface:?}");
    }
}

const LOGIN_ERROR: &str =
    "auth error: server-side credential resolution failed; run `routectl doctor` to see why";

/// Status, `Retry-After` and message of the answer a client got.
type Answer = (u16, Option<String>, String);

async fn ask(daemon: &Daemon, model: &str, surface: Surface) -> Answer {
    let path = match surface {
        Surface::Count => "/v1/messages/count_tokens",
        _ => "/v1/messages",
    };
    let mut body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
    if surface != Surface::Count {
        body["max_tokens"] = 16.into();
        body["stream"] = (surface == Surface::Streamed).into();
    }
    let answer = reqwest::Client::new()
        .post(format!("{}{path}", daemon.base_url))
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = answer.status().as_u16();
    let wait = answer
        .headers()
        .get("retry-after")
        .map(|wait| wait.to_str().unwrap().to_string());
    let body: Value = answer.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap().to_string();
    (status, wait, message)
}

/// Login a cannot be renewed, and what becomes of login b.
#[tokio::test]
async fn a_client_whose_every_target_failed_gets_the_error_the_ranking_picks() {
    let mints = || Renewal::Answers(ScriptedRefresh::Mint(String::new()));
    let down = || Renewal::Answers(ScriptedRefresh::Transient);
    let login_error = || (503, None, LOGIN_ERROR);
    let wait = || Some("3".to_string());
    let rows = [
        (
            Upstream::Fails(429),
            down(),
            false,
            (429, wait(), "upstream error (HTTP 429): b fails"),
        ),
        (
            Upstream::Fails(503),
            down(),
            false,
            (503, wait(), "upstream error (HTTP 503): b fails"),
        ),
        (
            Upstream::RejectsAll,
            mints(),
            false,
            (401, None, "upstream error (HTTP 401): b is rejected"),
        ),
        (Upstream::RejectsAll, down(), false, login_error()),
        (Upstream::Serves, down(), true, login_error()),
    ];
    for left_a in [3600, 5] {
        for (b, renewal_b, is_b_parked, (status, wait, message)) in rows.clone() {
            // Arrange
            let case = format!("{left_a} s left, {b:?}, {renewal_b:?}, parked {is_b_parked}");
            let mut rig = Rig::new(Case {
                left_a,
                b,
                renewal_b,
                ..Case::rejected(down())
            })
            .await;
            let router = std::mem::replace(
                &mut rig.router,
                Router::new(Arc::new(routectl_router::Config::default())),
            );
            let daemon = Daemon::spawn((*rig.config).clone(), router).await;
            for surface in SURFACES {
                if is_b_parked {
                    let until = Instant::now() + Duration::from_mins(10);
                    let reason = routectl_core::UpstreamReason::CredentialExpired;
                    let router = daemon.live_router();
                    assert!(router.park_credential_for_tests("b1", reason, until));
                }

                // Act
                let answer = ask(&daemon, "pair", surface).await;

                // Assert
                let expected = (status, wait.clone(), message.to_string());
                assert_eq!(answer, expected, "{case}, {surface:?}");
            }
            daemon.shutdown().await;
        }
    }
}
