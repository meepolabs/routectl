//! The router, credentials store and loopback servers behind
//! `reload_login_token_calls_tests.rs`, and the clock its rows run on.

use super::super::*;
use super::Row;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use futures::TryStreamExt as _;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow, TokenEndpoint};
use routectl_auth::{SecretRef, StoredLogin};
use routectl_core::{AuthRecovery, ChatRequest, Credential, Error};
use routectl_router::RouterOptions;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};
use tokio::task::JoinSet;

pub(super) const HOUR: u64 = 3600;
/// Shorter than the five minutes before expiry at which a token is renewed.
pub(super) const SHORT: u64 = 200;
/// The token endpoint names no lifetime.
pub(super) const NO_EXPIRY: u64 = 0;

#[derive(Clone, Copy, Debug)]
pub(super) enum Endpoint {
    Mints,
    Answers(u16),
    /// Refuses the refresh token itself.
    Refuses,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejects {
    Nothing,
    EveryToken,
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

/// The loopback server. Login a holds `acc-<n>` and `rt-<n>`, counted up by
/// each renewal from the stored 0; login b holds `acc-b` and gets a 503.
#[derive(Debug)]
pub(super) struct World {
    pub(super) endpoint: Endpoint,
    pub(super) rejects: Rejects,
    /// The lifetime of a new token, in seconds.
    pub(super) lifetime: u64,
    /// A refresh token works again after it was spent.
    pub(super) is_reusable: bool,
    pub(super) minted: Mutex<u64>,
    pub(super) token_calls: AtomicUsize,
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
        match self.endpoint {
            Endpoint::Answers(status) => return ScriptedRefresh::TokenEndpoint(status),
            Endpoint::Refuses => return ScriptedRefresh::RefreshExpired,
            Endpoint::Mints => {}
        }
        let mut minted = self.minted.lock().unwrap();
        if !self.is_reusable && spent != format!("rt-{minted}") {
            return ScriptedRefresh::RefreshExpired;
        }
        *minted += 1;
        ScriptedRefresh::MintPair {
            access: format!("acc-{minted}"),
            refresh: format!("rt-{minted}"),
            expires_in: (self.lifetime != NO_EXPIRY).then_some(self.lifetime),
        }
    }

    fn serve(&self, bearer: &str, streamed: bool) -> Response {
        if bearer == "acc-b" {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let rejection = match self.rejects {
            Rejects::Nothing => None,
            Rejects::EveryToken => Some("OAuth access token is invalid."),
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
        let answer = self.renew(refresh_token);
        tokio::time::sleep(TOKEN_DELAY).await;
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
    tokio::time::sleep(UPSTREAM_DELAY).await;
    world.wire.back_on(request);
    answer
}

tokio::task_local! {
    /// The number of the request this task sends.
    static REQUEST: usize;
}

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
    started_at: u64,
    started: tokio::time::Instant,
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
        self.store
            .set_cooldown_clock_for_tests(self.started_at + self.started.elapsed().as_secs());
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
    async fn on_auth_failure(&self, login: &SecretRef) -> routectl_core::Result<()> {
        self.during(self.store.on_auth_failure(login)).await
    }
    async fn on_credential_rejected(
        &self,
        login: &SecretRef,
    ) -> routectl_core::Result<AuthRecovery> {
        self.during(self.store.on_credential_rejected(login)).await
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

    fn write(self, creds: &Path) {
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
        let doc = serde_json::json!({"schema_version": 1, "providers": {
            "test-loopback#seat-a": record("acc-0", "rt-0", self),
            "test-loopback#seat-b": record("acc-b", "rt-b", Self::new(HOUR)),
        }});
        std::fs::write(creds, serde_json::to_vec(&doc).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
}

/// Models `first` and `third` on login a and `second` on login b, and the
/// alias `chain` over the three.
pub(super) fn config_text(server: &str) -> String {
    let mut text =
        format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\njitter_ms = 0\n");
    for seat in ["seat-a", "seat-b"] {
        text.push_str(&format!(
            "[providers.{seat}]\nformat = \"anthropic-messages\"\nbase_url = \"{server}\"\n\
             credential = \"oauth://test-loopback#{seat}\"\nauth = \"bearer\"\n"
        ));
    }
    for (model, seat) in [
        ("first", "seat-a"),
        ("second", "seat-b"),
        ("third", "seat-a"),
    ] {
        text.push_str(&format!(
            "[models.{model}]\nprovider = \"{seat}\"\nupstream = \"claude-sonnet-4-6\"\n"
        ));
    }
    text + "[aliases]\nchain = [\"first\", \"second\", \"third\"]\n"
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
    _tasks: JoinSet<()>,
    _stop_watching: watch::Sender<()>,
    _dir: tempfile::TempDir,
    _usage_dir: tempfile::TempDir,
}

impl Rig {
    /// The router is built on a fresh login; `stored` replaces it before the
    /// first request, as when time has passed since the start.
    pub(super) async fn new(row: &Row, clock: Clock) -> Self {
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
            token_calls: AtomicUsize::new(0),
            wire: Arc::default(),
            written: (clock == Clock::Held).then(|| tx.clone()),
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
        let mut config = routectl_router::parse_config(&config_text(&server)).unwrap();
        let usage_dir = isolate_usage_db(&mut config);
        let config = Arc::new(config);
        let secrets = Arc::new(Store {
            store: oauth.clone(),
            wire: world.wire.clone(),
            started_at: routectl_auth::oauth::unix_now(),
            started: tokio::time::Instant::now(),
        });
        let router = build_router_from_config(config.clone(), secrets.clone())
            .await
            .unwrap();
        let swap = Arc::new(ArcSwap::from_pointee(router));
        row.stored.write(&creds);
        oauth.reload_from_disk().await.unwrap();

        let (stop_watching, stopped) = watch::channel(());
        if clock == Clock::Wall {
            file_watch::spawn_watcher(vec![WatchTarget::Credentials(creds)], tx, stopped).unwrap();
        }
        let live = swap.clone();
        tasks.spawn(async move {
            let activation = Arc::new(ArcSwap::from_pointee(ActivationState::default()));
            let store = Some(oauth.clone());
            while rx.recv().await.is_some() {
                handle_credentials_reload(&store, &config, secrets.clone(), &live, &activation)
                    .await;
            }
        });
        Self {
            world,
            swap,
            _tasks: tasks,
            _stop_watching: stop_watching,
            _dir: dir,
            _usage_dir: usage_dir,
        }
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
        Err(Error::Auth(_)) => "renewal failed".into(),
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
}

impl Traffic {
    /// Run the traffic and return each answer; a client that left has none.
    pub(super) async fn run(self, rig: &Rig, model: &str, streamed: bool) -> Vec<Option<String>> {
        let one = |n| Box::pin(REQUEST.scope(n, send(rig, n, model, streamed)));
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
            Self::Paced { gap_ms, leaves } => {
                let client = |n: usize| async move {
                    tokio::time::sleep(Duration::from_millis(gap_ms * n as u64)).await;
                    if leaves && n.is_multiple_of(4) {
                        let patience = Duration::from_millis(130);
                        return tokio::time::timeout(patience, one(n)).await.ok();
                    }
                    Some(one(n).await)
                };
                futures::future::join_all((0..60).map(client)).await
            }
        }
    }
}
