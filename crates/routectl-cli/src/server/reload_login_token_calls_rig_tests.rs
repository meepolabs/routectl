//! The router, credentials store and loopback servers behind
//! `reload_login_token_calls_tests.rs`, and the clock its rows run on.

use super::super::*;
use super::Row;
use crate::server::seat_driver::{self, ManagedSeat, RefreshJob, SeatJob, SeatVerdict};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use futures::TryStreamExt as _;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow, TokenEndpoint};
use routectl_auth::{CredentialProbeFailure, SecretRef, StoredLogin};
use routectl_core::{AuthRecovery, ChatRequest, Credential, Error};
use routectl_router::RouterOptions;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use tracing::Instrument as _;
use tracing_subscriber::registry::{LookupSpan as _, Registry};

pub(super) const HOUR: u64 = 3600;
/// Shorter than the five minutes before expiry at which an hour-long token is
/// renewed: such a token is renewed at half its life.
pub(super) const SHORT: u64 = 200;
/// The token endpoint names no lifetime.
pub(super) const NO_EXPIRY: u64 = 0;

#[derive(Clone, Copy, Debug)]
pub(super) enum Endpoint {
    Mints,
    /// Renews the stored access token itself, with a new refresh token.
    MintsTheSameToken,
    /// Renews the login, whose file cannot be written.
    MintsUnsaved,
    Answers(u16),
    AnswersWithoutToken,
    Unreachable,
    /// Refuses the refresh token itself.
    Refuses,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejects {
    Nothing,
    EveryToken,
    /// The token stored before the first request.
    TheFirstToken,
    /// Every token but the one another client stored.
    EveryTokenButTheSharedOne,
    /// Every token, with a 401 that does not name the token as the cause.
    EveryTokenUnnamed,
}

/// How the login stands with the router once the traffic is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// In service, and every request was served.
    Served,
    /// In service, and some request failed.
    Failing,
    Paused,
    NeedsLogin,
}

/// What happens to login a while the requests run.
#[derive(Clone, Copy, Debug)]
pub(super) enum Event {
    /// This many seconds of the stored token's life pass.
    Ages(u64),
    /// Another client that shares the login renews it and writes the file;
    /// the reload follows after `reload_after`.
    RotatedElsewhere { reload_after: Duration },
    /// The same with another login added, so that the reload rebuilds the
    /// router and its providers.
    RotatedAndRebuilt,
}

/// The loopback server. Login a holds `acc-<n>` and `rt-<n>`, counted up by
/// each renewal from the stored 0; login b holds `acc-b` and gets a 503. The
/// logins of [`POOL`] hold `acc-<name>` and `rt-<name>` and live as long as
/// login a.
#[derive(Debug)]
pub(super) struct World {
    pub(super) endpoint: Endpoint,
    pub(super) rejects: Rejects,
    /// The lifetime of a new token, in seconds.
    pub(super) lifetime: u64,
    /// A refresh token works again after it was spent.
    pub(super) is_reusable: bool,
    pub(super) minted: Mutex<u64>,
    /// The refresh token not spent yet.
    pub(super) unspent: Mutex<String>,
    pub(super) token_calls: AtomicUsize,
    pub(super) calls_by_request: Mutex<BTreeMap<usize, usize>>,
    /// By the refresh token spent.
    pub(super) calls_by_token: Mutex<BTreeMap<String, usize>>,
    pub(super) timing: Timing,
    /// The one login of [`POOL`] that is answered otherwise. The rest of them are
    /// renewed then, each with refresh tokens of its own.
    pub(super) failing: OnceLock<(&'static str, Endpoint)>,
    /// The clock of the refresh pause.
    clock: OnceLock<PauseClock>,
    /// How long the first answer to a request takes, where it differs.
    pub(super) first_answer_after: Mutex<BTreeMap<usize, Duration>>,
    pub(super) wire: Arc<Wire>,
    /// Asks for the reload that follows a write of the credentials file.
    pub(super) written: Option<mpsc::Sender<file_watch::ReloadRequest>>,
}

pub(super) const UPSTREAM_DELAY: Duration = Duration::from_millis(103);
pub(super) const TOKEN_DELAY: Duration = Duration::from_millis(62);
/// From an answer of the token endpoint to the reload its write triggers.
pub(super) const RELOAD_DELAY: Duration = Duration::from_millis(257);

impl World {
    fn renew(&self, spent: &str) -> ScriptedRefresh {
        let is_of = |seat: &str| spent.starts_with(&format!("rt-{seat}"));
        let failing = self.failing.get();
        let endpoint = failing.filter(|(seat, _)| is_of(seat));
        match endpoint.map_or(self.endpoint, |(_, endpoint)| *endpoint) {
            Endpoint::Answers(status) => return ScriptedRefresh::TokenEndpoint(status),
            Endpoint::AnswersWithoutToken => return ScriptedRefresh::NoToken,
            Endpoint::Unreachable => return ScriptedRefresh::Transient,
            Endpoint::Refuses => return ScriptedRefresh::RefreshExpired,
            Endpoint::Mints | Endpoint::MintsTheSameToken | Endpoint::MintsUnsaved => {}
        }
        if failing.is_some() && POOL.into_iter().any(is_of) {
            return self.renew_one_of_the_pool(spent);
        }
        let mut minted = self.minted.lock().unwrap();
        let mut unspent = self.unspent.lock().unwrap();
        if !self.is_reusable && spent != *unspent {
            return ScriptedRefresh::RefreshExpired;
        }
        *minted += 1;
        *unspent = format!("rt-{minted}");
        let access = match self.endpoint {
            Endpoint::MintsTheSameToken => "acc-0".into(),
            _ => format!("acc-{minted}"),
        };
        ScriptedRefresh::MintPair {
            access,
            refresh: unspent.clone(),
            expires_in: (self.lifetime != NO_EXPIRY).then_some(self.lifetime),
        }
    }

    /// Renew a login of [`POOL`] whose refresh tokens work once each.
    fn renew_one_of_the_pool(&self, spent: &str) -> ScriptedRefresh {
        if self.calls_by_token.lock().unwrap()[spent] > 1 {
            return ScriptedRefresh::RefreshExpired;
        }
        ScriptedRefresh::MintPair {
            access: spent.replacen("rt-", "acc-", 1) + "+",
            refresh: format!("{spent}+"),
            expires_in: Some(self.lifetime),
        }
    }

    fn serve(&self, bearer: &str, streamed: bool) -> Response {
        if bearer == "acc-b" {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let rejection = match self.rejects {
            Rejects::Nothing => None,
            Rejects::EveryTokenButTheSharedOne if bearer == "acc-shared" => None,
            Rejects::TheFirstToken if bearer != "acc-0" => None,
            Rejects::EveryToken | Rejects::EveryTokenButTheSharedOne | Rejects::TheFirstToken => {
                Some("OAuth access token is invalid.")
            }
            Rejects::EveryTokenUnnamed => Some("unauthorized"),
        };
        if let Some(message) = rejection {
            let body = serde_json::json!({
                "type": "error",
                "error": {"type": "authentication_error", "message": message}
            });
            return (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
        }
        let mut message = serde_json::json!({
            "id": "msg_1", "type": "message", "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "model": "claude-sonnet-4-6", "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        if !streamed {
            return axum::Json(message).into_response();
        }
        message["content"] = serde_json::json!([]);
        message["stop_reason"] = serde_json::Value::Null;
        let events: String = [
            serde_json::json!({"type": "message_start", "message": message}),
            serde_json::json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}),
            serde_json::json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "ok"}}),
            serde_json::json!({"type": "content_block_stop", "index": 0}),
            serde_json::json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 1}}),
            serde_json::json!({"type": "message_stop"}),
        ]
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect();
        ([("content-type", "text/event-stream")], events).into_response()
    }
}

#[async_trait::async_trait]
impl TokenEndpoint for World {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        self.token_calls.fetch_add(1, Ordering::SeqCst);
        *self
            .calls_by_token
            .lock()
            .unwrap()
            .entry(refresh_token.into())
            .or_default() += 1;
        if let Some(request) = request_of_the_current_span() {
            *self
                .calls_by_request
                .lock()
                .unwrap()
                .entry(request)
                .or_default() += 1;
        }
        let answer = self.renew(refresh_token);
        tokio::time::sleep(self.timing.token_delay).await;
        if let Some(clock) = self.clock.get() {
            clock.advance();
        }
        if let (ScriptedRefresh::MintPair { .. }, Some(written)) = (&answer, self.written.clone()) {
            tokio::spawn(async move {
                tokio::time::sleep(RELOAD_DELAY).await;
                let _ = written.send(file_watch::ReloadRequest::Credentials).await;
            });
        }
        answer
    }
}

pub(super) async fn upstream(
    State(world): State<Arc<World>>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    let bearer = headers["authorization"].to_str().unwrap();
    let bearer = bearer.strip_prefix("Bearer ").unwrap();
    let answer = world.serve(bearer, body["stream"] == true);
    let text = body["messages"][0]["content"].to_string();
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    let request = digits.parse().unwrap();
    world.wire.left(request);
    let first = world.first_answer_after.lock().unwrap().remove(&request);
    tokio::time::sleep(first.unwrap_or(world.timing.upstream_delay)).await;
    world.wire.back_on(request);
    answer
}

tokio::task_local! {
    /// The number of the request this task sends.
    static REQUEST: usize;
}

/// The number of a request, kept on its span. A token call runs in the span of
/// the request that needed it, whichever task makes it.
struct RequestNumber(usize);

/// Run `request` in a span that names it as number `number`.
fn numbered<F: Future>(number: usize, request: F) -> impl Future<Output = F::Output> {
    let span = tracing::error_span!("numbered request");
    tracing::dispatcher::get_default(|subscriber| {
        let registry = subscriber.downcast_ref::<Registry>();
        if let Some((registry, id)) = registry.zip(span.id()) {
            let span = registry.span(&id).expect("just made");
            span.extensions_mut().insert(RequestNumber(number));
        }
    });
    request.instrument(span)
}

fn request_of_the_current_span() -> Option<usize> {
    let id = tracing::Span::current().id()?;
    tracing::dispatcher::get_default(|subscriber| {
        let span = subscriber.downcast_ref::<Registry>()?.span(&id)?;
        span.scope()
            .find_map(|span| Some(span.extensions().get::<RequestNumber>()?.0))
    })
}

/// Moves the clock of the refresh pause with tokio's.
#[derive(Clone)]
struct PauseClock {
    store: Arc<routectl_auth::OAuthStore>,
    started_at: u64,
    started: tokio::time::Instant,
}

impl PauseClock {
    fn advance(&self) {
        self.store
            .set_cooldown_clock_for_tests(self.started_at + self.started.elapsed().as_secs());
    }
}

impl std::fmt::Debug for PauseClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PauseClock").finish_non_exhaustive()
    }
}

/// How long the servers take, and how patient an attempt is with them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Timing {
    pub(super) upstream_delay: Duration,
    pub(super) token_delay: Duration,
    /// Attempts of one request on a model, each with this deadline and this
    /// wait before the next, all in milliseconds; none is the default.
    pub(super) attempts: Option<Attempts>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Attempts {
    pub(super) count: u32,
    pub(super) deadline_ms: u64,
    pub(super) backoff_ms: u64,
}

pub(super) const TIMING: Timing = Timing {
    upstream_delay: UPSTREAM_DELAY,
    token_delay: TOKEN_DELAY,
    attempts: None,
};

/// The requests that may be on a socket. Tokio takes a runtime that only
/// waits for a socket as idle and would move its paused clock to the next
/// timer, past an answer already on its way. While a request is here the
/// clock stands still: tokio never moves it while a blocking task runs.
///
/// A request comes here once it has its token and leaves when it reaches the
/// upstream; it is back with the answer, until it asks the credentials store
/// for something or ends. What it does outside needs no socket: the token
/// endpoint is in process and the wait before a retry is a timer.
#[derive(Debug, Default)]
pub(super) struct Wire(Mutex<WireState>);

#[derive(Debug, Default)]
pub(super) struct WireState {
    open: BTreeSet<usize>,
    on_wire: BTreeSet<usize>,
    /// Ends the blocking task once dropped.
    hold: Option<std::sync::mpsc::Sender<()>>,
    is_stuck: Arc<AtomicBool>,
}

/// Real time after which a held clock is a fault of the row, not a slow
/// machine.
pub(super) const HOLD_LIMIT: Duration = Duration::from_secs(30);

impl Wire {
    pub(super) fn is_stuck(&self) -> bool {
        self.0.lock().unwrap().is_stuck.load(Ordering::SeqCst)
    }

    fn change(&self, change: impl FnOnce(&mut WireState)) {
        let mut state = self.0.lock().unwrap();
        change(&mut state);
        if state.on_wire.is_empty() {
            state.hold = None;
        } else if state.hold.is_none() {
            let (hold, released) = std::sync::mpsc::channel::<()>();
            let is_stuck = state.is_stuck.clone();
            tokio::task::spawn_blocking(move || {
                if released.recv_timeout(HOLD_LIMIT) == Err(RecvTimeoutError::Timeout) {
                    is_stuck.store(true, Ordering::SeqCst);
                }
            });
            state.hold = Some(hold);
        }
    }

    fn left(&self, request: usize) {
        self.change(|state| {
            state.on_wire.remove(&request);
        });
    }

    /// A client that went away meanwhile stays off.
    fn back_on(&self, request: usize) {
        self.change(|state| {
            if state.open.contains(&request) {
                state.on_wire.insert(request);
            }
        });
    }

    fn open(self: &Arc<Self>, request: usize) -> OpenRequest {
        self.change(|state| {
            state.open.insert(request);
        });
        OpenRequest(self.clone(), request)
    }
}

/// Closes the request when it ends or its client leaves.
pub(super) struct OpenRequest(Arc<Wire>, usize);

impl Drop for OpenRequest {
    fn drop(&mut self) {
        self.0.change(|state| {
            state.open.remove(&self.1);
            state.on_wire.remove(&self.1);
        });
    }
}

/// The real store. It tells [`Wire`] where the calling request is, and moves
/// the clock of the refresh pause with tokio's.
pub(super) struct Store {
    store: Arc<routectl_auth::OAuthStore>,
    wire: Arc<Wire>,
    clock: PauseClock,
}

impl Store {
    fn with_its_token(&self) {
        let _ = REQUEST.try_with(|request| self.wire.back_on(*request));
    }

    async fn during<T>(&self, call: impl Future<Output = T>) -> T {
        let Ok(request) = REQUEST.try_with(|request| *request) else {
            return call.await;
        };
        self.wire.left(request);
        self.clock.advance();
        call.await
    }
}

#[async_trait::async_trait]
impl SecretStore for Store {
    async fn get(&self, login: &SecretRef) -> routectl_core::Result<String> {
        let token = self.during(self.store.get(login)).await;
        self.with_its_token();
        token
    }
    async fn credential(&self, login: &SecretRef) -> routectl_core::Result<Credential> {
        let token = self.during(self.store.credential(login)).await;
        self.with_its_token();
        token
    }
    async fn on_auth_failure(&self, login: &SecretRef) -> routectl_core::Result<AuthRecovery> {
        self.during(self.store.on_auth_failure(login)).await
    }
    async fn on_credential_rejected(
        &self,
        login: &SecretRef,
    ) -> routectl_core::Result<AuthRecovery> {
        self.during(self.store.on_credential_rejected(login)).await
    }
    async fn probe_credential(&self, login: &SecretRef) -> Result<(), CredentialProbeFailure> {
        self.store.probe_credential(login).await
    }
    async fn stored_login(&self, login: &SecretRef) -> routectl_core::Result<StoredLogin> {
        self.store.stored_login(login).await
    }
    async fn list_seats(&self, login: &SecretRef) -> routectl_core::Result<Vec<SecretRef>> {
        self.store.list_seats(login).await
    }
    async fn set(&self, login: &SecretRef, value: &str) -> routectl_core::Result<()> {
        self.store.set(login, value).await
    }
    async fn delete(&self, login: &SecretRef) -> routectl_core::Result<()> {
        self.store.delete(login).await
    }
}

/// A stored token issued for `lifetime` seconds with `left` of them to go.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stored {
    pub(super) lifetime: u64,
    pub(super) left: u64,
}

impl Stored {
    pub(super) const fn new(lifetime: u64) -> Self {
        Self {
            lifetime,
            left: lifetime,
        }
    }

    pub(super) fn write(self, creds: &Path) {
        let now = routectl_auth::oauth::unix_now();
        let record = |access: &str, refresh: &str, stored: Self| {
            serde_json::json!({
                "access_token": access,
                "refresh_token": refresh,
                "token_type": "Bearer",
                "expires_at_unix": now + stored.left,
                "scopes": ["user:inference"],
                "account": {"email": null, "account_id": null},
                "obtained_at_unix": now + stored.left - stored.lifetime
            })
        };
        let mut doc = serde_json::json!({"schema_version": 1, "providers": {
            "test-loopback#seat-a": record("acc-0", "rt-0", self),
            "test-loopback#seat-b": record("acc-b", "rt-b", Self::new(HOUR)),
        }});
        for seat in POOL {
            doc["providers"][format!("test-loopback#{seat}")] =
                record(&format!("acc-{seat}"), &format!("rt-{seat}"), self);
        }
        std::fs::write(creds, serde_json::to_vec(&doc).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
}

/// Five more logins, all of them rejected whenever login a is.
pub(super) const POOL: [&str; 5] = ["pool-1", "pool-2", "pool-3", "pool-4", "pool-5"];

/// Models `first` and `third` on login a and `second` on login b, and the
/// alias `chain` over the three; model `pooled` on a pool of [`POOL`], and the
/// alias `pair` over a model on its first login and one on its second.
pub(super) fn config_text(server: &str) -> String {
    let mut text =
        format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\njitter_ms = 0\n");
    for seat in ["seat-a", "seat-b"].into_iter().chain(POOL) {
        text.push_str(&format!(
            "[providers.{seat}]\nformat = \"anthropic-messages\"\nbase_url = \"{server}\"\n\
             credential = \"oauth://test-loopback#{seat}\"\nauth = \"bearer\"\n"
        ));
    }
    for (model, seat) in [
        ("first", "seat-a"),
        ("second", "seat-b"),
        ("third", "seat-a"),
        ("pooled", "five"),
        ("one", POOL[0]),
        ("two", POOL[1]),
    ] {
        text.push_str(&format!(
            "[models.{model}]\nprovider = \"{seat}\"\nupstream = \"claude-sonnet-4-6\"\n"
        ));
    }
    text.push_str(&format!("[pools.five]\nmembers = {POOL:?}\n"));
    text + "[aliases]\nchain = [\"first\", \"second\", \"third\"]\npair = [\"one\", \"two\"]\n"
}

/// The clock a row runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Clock {
    /// Tokio's paused clock: it moves to the next arrival, answer or reload
    /// only once nothing else can run, so the order of events decides the
    /// count and the speed of the machine does not.
    Held,
    /// Real time, with the real file watcher.
    Wall,
}

pub(super) struct Rig {
    pub(super) world: Arc<World>,
    pub(super) swap: Arc<ArcSwap<Router>>,
    oauth: Arc<routectl_auth::OAuthStore>,
    creds: PathBuf,
    reload: mpsc::Sender<file_watch::ReloadRequest>,
    _tasks: JoinSet<()>,
    _stop_watching: watch::Sender<()>,
    _dir: tempfile::TempDir,
    _usage_dir: tempfile::TempDir,
}

impl Rig {
    /// The router is built on a fresh login; `stored` replaces it before the
    /// first request, as when time has passed since the start.
    pub(super) async fn new(row: &Row, clock: Clock) -> Self {
        Self::timed(TIMING, row, clock).await
    }

    /// As [`Self::new`], with other delays and deadlines.
    pub(super) async fn timed(timing: Timing, row: &Row, clock: Clock) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("credentials.json");
        Stored::new(HOUR).write(&creds);
        let (tx, mut rx) = mpsc::channel(16);
        let world = Arc::new(World {
            endpoint: row.endpoint,
            rejects: row.rejects,
            lifetime: row.lifetime,
            is_reusable: row.is_reusable,
            minted: Mutex::new(0),
            unspent: Mutex::new("rt-0".into()),
            token_calls: AtomicUsize::new(0),
            calls_by_request: Mutex::default(),
            calls_by_token: Mutex::default(),
            timing,
            failing: OnceLock::new(),
            clock: OnceLock::new(),
            first_answer_after: Mutex::default(),
            wire: Arc::default(),
            written: (clock == Clock::Held && !matches!(row.endpoint, Endpoint::MintsUnsaved))
                .then(|| tx.clone()),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .fallback(upstream)
            .with_state(world.clone());
        let mut tasks = JoinSet::new();
        tasks.spawn(async move { axum::serve(listener, app).await.unwrap() });
        let flow = ScriptedRefreshFlow::answered_by(world.clone());
        let oauth = Arc::new(
            routectl_auth::OAuthStore::open_with_scripted_refresh_for_tests(&creds, Arc::new(flow))
                .await
                .unwrap(),
        );
        oauth.keep_running();
        let mut config = routectl_router::parse_config(&config_text(&server)).unwrap();
        let usage_dir = isolate_usage_db(&mut config);
        if let Some(attempts) = timing.attempts {
            config.retry.max_attempts = attempts.count;
            config.retry.initial_backoff_ms = attempts.backoff_ms;
            config.retry.request_timeout_ms = Some(attempts.deadline_ms);
            config.retry.stream_first_byte_timeout_ms = Some(attempts.deadline_ms);
        }
        let config = Arc::new(config);
        let pause_clock = PauseClock {
            store: oauth.clone(),
            started_at: routectl_auth::oauth::unix_now(),
            started: tokio::time::Instant::now(),
        };
        world.clock.set(pause_clock.clone()).unwrap();
        let secrets = Arc::new(Store {
            store: oauth.clone(),
            wire: world.wire.clone(),
            clock: pause_clock,
        });
        let router = build_router_from_config(config.clone(), secrets.clone())
            .await
            .unwrap();
        let swap = Arc::new(ArcSwap::from_pointee(router));
        row.stored.write(&creds);
        if matches!(row.endpoint, Endpoint::MintsUnsaved) {
            // The lock file of a write cannot be opened.
            std::fs::create_dir(creds.with_file_name("credentials.json.lock")).unwrap();
        }
        oauth.reload_from_disk().await.unwrap();
        oauth.require_request_record_for_tests();

        let (stop_watching, stopped) = watch::channel(());
        if clock == Clock::Wall {
            let target = WatchTarget::Credentials(creds.clone());
            file_watch::spawn_watcher(vec![target], tx.clone(), stopped).unwrap();
        }
        let live = swap.clone();
        let reloaded = oauth.clone();
        tasks.spawn(async move {
            let activation = Arc::new(ArcSwap::from_pointee(ActivationState::default()));
            let store = Some(reloaded.clone());
            while rx.recv().await.is_some() {
                handle_credentials_reload(
                    &store,
                    &config,
                    secrets.clone(),
                    &live,
                    &activation,
                    ReadCause::FileEvent,
                )
                .await;
            }
        });
        Self {
            world,
            swap,
            oauth,
            creds,
            reload: tx,
            _tasks: tasks,
            _stop_watching: stop_watching,
            _dir: dir,
            _usage_dir: usage_dir,
        }
    }

    /// Change login a's stored record.
    fn edit_login(&self, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&self.creds).unwrap()).unwrap();
        edit(&mut doc["providers"]["test-loopback#seat-a"]);
        std::fs::write(&self.creds, serde_json::to_vec(&doc).unwrap()).unwrap();
    }

    fn add_login(&self) {
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&self.creds).unwrap()).unwrap();
        let added = doc["providers"]["test-loopback#seat-b"].clone();
        doc["providers"]["test-loopback#seat-c"] = added;
        std::fs::write(&self.creds, serde_json::to_vec(&doc).unwrap()).unwrap();
    }

    /// Take `seconds` off the token's life, in the file and in memory. A
    /// token's expiry follows the wall clock, so this stands in for time that
    /// passes.
    async fn age(&self, seconds: u64) {
        self.edit_login(|login| {
            for field in ["expires_at_unix", "obtained_at_unix"] {
                login[field] = (login[field].as_u64().unwrap() - seconds).into();
            }
        });
        self.oauth
            .age_login_for_tests("test-loopback#seat-a", seconds)
            .await;
    }

    /// [`Self::age`] for every login.
    pub(super) async fn age_all(&self, seconds: u64) {
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&self.creds).unwrap()).unwrap();
        for (seat, login) in doc["providers"].as_object_mut().unwrap() {
            for field in ["expires_at_unix", "obtained_at_unix"] {
                login[field] = (login[field].as_u64().unwrap() - seconds).into();
            }
            self.oauth.age_login_for_tests(seat, seconds).await;
        }
        std::fs::write(&self.creds, serde_json::to_vec(&doc).unwrap()).unwrap();
    }

    pub(super) async fn happen(&self, event: Event) {
        match event {
            Event::Ages(seconds) => self.age(seconds).await,
            Event::RotatedElsewhere { .. } | Event::RotatedAndRebuilt => {
                *self.world.unspent.lock().unwrap() = "rt-shared".into();
                self.edit_login(|login| {
                    login["access_token"] = "acc-shared".into();
                    login["refresh_token"] = "rt-shared".into();
                });
                if let Event::RotatedElsewhere { reload_after } = event {
                    tokio::time::sleep(reload_after).await;
                } else {
                    self.add_login();
                }
                let request = file_watch::ReloadRequest::Credentials;
                self.reload.send(request).await.unwrap();
            }
        }
    }

    /// One pass of the background check over `logins`, each with a model on it,
    /// counted as `number`.
    pub(super) async fn check_in_background(
        &self,
        number: usize,
        logins: &[(&'static str, &'static str)],
    ) {
        self.world.clock.get().unwrap().advance();
        let job = Checked(RefreshJob::new(self.oauth.clone()), logins.to_vec());
        numbered(number, seat_driver::sweep(&job, &self.swap.load_full())).await;
    }

    /// The most token calls any one request made.
    pub(super) fn calls_per_request(&self) -> usize {
        let calls = self.world.calls_by_request.lock().unwrap();
        calls.values().copied().max().unwrap_or(0)
    }

    /// Token calls no request can be named for. A limit per request says
    /// nothing about them.
    pub(super) fn unattributed_calls(&self) -> usize {
        let calls = self.world.calls_by_request.lock().unwrap();
        self.world.token_calls.load(Ordering::SeqCst) - calls.values().sum::<usize>()
    }

    pub(super) fn end(&self, all_served: bool) -> End {
        let targets = self.swap.load().status_targets(Instant::now());
        let login_a = targets.into_iter().find(|t| t.nickname == "first").unwrap();
        match (
            login_a.gate.credential_unusable,
            login_a.gate.credential_park,
        ) {
            (Some(_), _) => End::NeedsLogin,
            (None, Some(_)) => End::Paused,
            (None, None) if all_served => End::Served,
            (None, None) => End::Failing,
        }
    }
}

/// The real refresh job, for logins it is given with a model on each: the
/// driver picks only the logins of real vendors.
struct Checked(RefreshJob, Vec<(&'static str, &'static str)>);

impl SeatJob for Checked {
    const KIND: &'static str = RefreshJob::KIND;
    type Outcome = <RefreshJob as SeatJob>::Outcome;

    /// As the real job, not a login that only a sign-in readmits.
    fn due(&self, router: &Router) -> Vec<ManagedSeat> {
        use routectl_router::runtime_state::UnusableCause::{NotLoggedIn, Revoked};
        let targets = router.status_targets(Instant::now());
        let is_out = |model: &str| {
            let target = targets.iter().find(|t| t.nickname == model).unwrap();
            let mark = target.gate.credential_unusable;
            mark.is_some_and(|mark| matches!(mark.cause, NotLoggedIn | Revoked))
        };
        let logins = self.1.iter().filter(|(model, _)| !is_out(model));
        logins
            .map(|(_, seat)| ManagedSeat {
                entry: (*seat).into(),
                provider: "test-loopback".into(),
                label: Some((*seat).into()),
                account: format!("test-loopback#{seat}"),
                user_agent: None,
            })
            .collect()
    }

    fn run(&self, seat: &ManagedSeat) -> impl Future<Output = Self::Outcome> + Send {
        self.0.run(seat)
    }

    fn apply(
        &self,
        router: &Router,
        seat: &ManagedSeat,
        generation: u64,
        outcome: Self::Outcome,
    ) -> SeatVerdict {
        self.0.apply(router, seat, generation, outcome)
    }
}

/// Send request `number` and name what came of it.
pub(super) async fn send(rig: &Rig, number: usize, model: &str, streamed: bool) -> String {
    let _open = rig.world.wire.open(number);
    let router = rig.swap.load_full();
    let request: ChatRequest = serde_json::from_value(serde_json::json!({
        "model": model, "max_tokens": 16, "messages": [{"role": "user", "content": number.to_string()}]
    }))
    .unwrap();
    let result = if streamed {
        match router
            .stream_with_options(request, RouterOptions::new())
            .await
            .result
        {
            Ok(chunks) => chunks.try_for_each(|_| async { Ok(()) }).await,
            Err(err) => Err(err),
        }
    } else {
        let dispatched = router.complete_with_options(request, RouterOptions::new());
        dispatched.await.result.map(drop)
    };
    match result {
        Ok(()) => "served".into(),
        Err(Error::LocallyUnavailable { reason, .. }) => reason.as_str().into(),
        Err(Error::Upstream { status, .. }) => format!("upstream {status}"),
        Err(Error::Auth(_) | Error::StoredLogin(_)) => "renewal failed".into(),
        Err(_) => "other".into(),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Traffic {
    InTurn(usize),
    Parallel(usize),
    /// 60 requests this far apart, answered or not. With `leaves`, every 4th
    /// client is gone after 130 ms, while the renewal it waits for runs.
    Paced {
        gap_ms: u64,
        leaves: bool,
    },
    /// This many requests, this far apart, answered or not.
    Spaced {
        requests: usize,
        gap_ms: u64,
    },
    /// This many requests, this far apart, answered or not. The client of
    /// every 4th, the first included, is gone after `patience_ms`.
    Leaving {
        requests: usize,
        gap_ms: u64,
        patience_ms: u64,
    },
    /// A request every 10 s and the background check every minute.
    WithBackgroundCheck {
        minutes: usize,
    },
}

impl Traffic {
    /// Run the traffic and return each answer; a client that left has none.
    pub(super) async fn run(self, rig: &Rig, model: &str, streamed: bool) -> Vec<Option<String>> {
        let one = |n| Box::pin(numbered(n, REQUEST.scope(n, send(rig, n, model, streamed))));
        match self {
            Self::InTurn(requests) => {
                let mut answers = Vec::new();
                for n in 0..requests {
                    answers.push(Some(one(n).await));
                }
                answers
            }
            Self::Parallel(requests) => {
                futures::future::join_all((0..requests).map(|n| async move { Some(one(n).await) }))
                    .await
            }
            Self::Paced { .. } | Self::Spaced { .. } | Self::Leaving { .. } => {
                let (requests, gap_ms, patience_ms) = match self {
                    Self::Paced { gap_ms, leaves } => (60, gap_ms, leaves.then_some(130)),
                    Self::Spaced { requests, gap_ms } => (requests, gap_ms, None),
                    Self::Leaving {
                        requests,
                        gap_ms,
                        patience_ms,
                    } => (requests, gap_ms, Some(patience_ms)),
                    _ => unreachable!("matched above"),
                };
                let client = |n: usize| async move {
                    tokio::time::sleep(Duration::from_millis(gap_ms * n as u64)).await;
                    match patience_ms {
                        Some(patience_ms) if n.is_multiple_of(4) => {
                            let patience = Duration::from_millis(patience_ms);
                            tokio::time::timeout(patience, one(n)).await.ok()
                        }
                        _ => Some(one(n).await),
                    }
                };
                futures::future::join_all((0..requests).map(client)).await
            }
            Self::WithBackgroundCheck { minutes } => {
                let mut answers = Vec::new();
                for n in 0..minutes * 6 {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    answers.push(Some(one(n).await));
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    rig.age(10).await;
                    if n % 6 == 5 {
                        rig.check_in_background(minutes * 6 + n, &[("first", "seat-a")])
                            .await;
                    }
                }
                answers
            }
        }
    }
}
