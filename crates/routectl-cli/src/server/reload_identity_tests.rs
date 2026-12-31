//! A Codex seat re-logged under the same seat key replaces its whole record:
//! bearer, ChatGPT account id and session id. Every request after the
//! store holds the new record sends the three from that one record, whether
//! the router serving it was rebuilt, is still the one published before the
//! reload, or failed to rebuild. A token-only refresh keeps account and
//! session, sends the new bearer with them, and rebuilds nothing.
//!
//! Each case runs the real shared `OAuthStore`, the real reload coordinator
//! step and the real openai-responses provider the factory builds. The base
//! keeps the `chatgpt.com` host; only the address dialed is a loopback TLS
//! front relaying to a mock, so nothing leaves the machine. Every token,
//! account and session value is a synthetic marker compared by equality; an
//! assertion message names only which login a header matched.

use super::*;
use crate::server::router_build::test_build_options;
use futures::StreamExt as _;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_core::{ChatRequest, Message, MessageContent, Role};
use routectl_router::RouterOptions;
use routectl_router::runtime_state::CircuitPhase;
use routectl_testkit::ScopedEnv;
use routectl_testkit::tls_front::TlsFront;
use std::time::Instant;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SEAT_A: &str = "codex#seat-a";
const SEAT_B: &str = "codex#seat-b";
const SEAT_D: &str = "codex#seat-d";
const SEAT_E: &str = "codex#seat-e";
const SEAT_P: &str = "codex#seat-p";

/// One stored login: the values a request presents together.
#[derive(Clone, Copy)]
struct Login {
    label: &'static str,
    token: &'static str,
    account: Option<&'static str>,
    session: &'static str,
}

const fn login(
    label: &'static str,
    token: &'static str,
    account: Option<&'static str>,
    session: &'static str,
) -> Login {
    Login {
        label,
        token,
        account,
        session,
    }
}

const A1: Login = login(
    "seat a, first login",
    "tok-synthetic-a1",
    Some("acct-synthetic-a1"),
    "sess-synthetic-a1",
);
const A2: Login = login(
    "seat a, second login",
    "tok-synthetic-a2",
    Some("acct-synthetic-a2"),
    "sess-synthetic-a2",
);
/// Seat a's first login after a routine refresh: a new bearer, the same
/// account and session.
const A1_REFRESHED: Login = login(
    "seat a, first login refreshed",
    "tok-synthetic-a1-refreshed",
    A1.account,
    A1.session,
);
/// A re-login of seat a whose record carries no account id.
const A3_NO_ACCOUNT: Login = login(
    "seat a, login without an account id",
    "tok-synthetic-a3",
    None,
    "sess-synthetic-a3",
);
const B1: Login = login(
    "seat b, first login",
    "tok-synthetic-b1",
    Some("acct-synthetic-b1"),
    "sess-synthetic-b1",
);
const B2: Login = login(
    "seat b, second login",
    "tok-synthetic-b2",
    Some("acct-synthetic-b2"),
    "sess-synthetic-b2",
);
const D1: Login = login(
    "seat d, first login",
    "tok-synthetic-d1",
    Some("acct-synthetic-d1"),
    "sess-synthetic-d1",
);
/// A re-login of seat d whose record carries no account id: its model can
/// no longer be built.
const D2_NO_ACCOUNT: Login = login(
    "seat d, login without an account id",
    "tok-synthetic-d2",
    None,
    "sess-synthetic-d2",
);
const E1: Login = login(
    "seat e, first login",
    "tok-synthetic-e1",
    Some("acct-synthetic-e1"),
    "sess-synthetic-e1",
);
/// Seat a's first login after a refresh this process ran itself: the token
/// endpoint minted a new bearer carrying its own account claim and no
/// session id.
const A1_REFRESHED_IN_PROCESS: Login = login(
    "seat a, first login refreshed in process",
    "tok-synthetic-a1-in-process",
    Some("acct-synthetic-a1-claim"),
    A1.session,
);
/// Seat p's record before its re-login: dead, so the boot build keeps seat
/// p as a placeholder.
const P1: Login = login(
    "seat p, dead login",
    "tok-synthetic-p1",
    Some("acct-synthetic-p1"),
    "sess-synthetic-p1",
);
const P2: Login = login(
    "seat p, second login",
    "tok-synthetic-p2",
    Some("acct-synthetic-p2"),
    "sess-synthetic-p2",
);
const STATIC_ACCOUNT: &str = "acct-synthetic-static";

const KNOWN: [Login; 12] = [
    A1_REFRESHED_IN_PROCESS,
    P1,
    P2,
    A1,
    A2,
    A1_REFRESHED,
    A3_NO_ACCOUNT,
    B1,
    B2,
    D1,
    D2_NO_ACCOUNT,
    E1,
];

/// Every synthetic value a test writes, for the no-leak checks.
fn every_value() -> Vec<&'static str> {
    let mut values = vec![STATIC_ACCOUNT];
    for known in KNOWN {
        values.extend([known.token, known.session]);
        values.extend(known.account);
    }
    values
}

/// Which known login `value` belongs to in the field `pick` selects, as a
/// label safe to print.
fn login_of(value: Option<&str>, pick: fn(&Login) -> Option<&'static str>) -> &'static str {
    match value {
        None => "absent",
        Some(STATIC_ACCOUNT) => "static override",
        Some(v) => KNOWN
            .iter()
            .find(|known| pick(known) == Some(v))
            .map_or("unknown", |known| known.label),
    }
}

/// When a seeded access token expires.
#[derive(Clone, Copy)]
enum Expiry {
    /// Far in the future: no read is due for refresh.
    Far,
    /// Due for renewal: the next read refreshes it.
    Near,
    /// An hour ago.
    Past,
}

impl Expiry {
    fn at(self) -> u64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a post-epoch clock")
            .as_secs();
        match self {
            Self::Far => 9_999_999_999,
            Self::Near => now + 60,
            Self::Past => now - 3600,
        }
    }
}

/// The credentials file with seats a, b and d as given, plus `extra` seats.
fn write_logins(creds: &Path, a: Login, b: Login, d: Login, extra: &[(&str, Login)]) {
    let seats: Vec<(&str, Login, Expiry)> = [(SEAT_A, a), (SEAT_B, b), (SEAT_D, d)]
        .iter()
        .chain(extra)
        .map(|(key, l)| (*key, *l, Expiry::Far))
        .collect();
    write_seats(creds, &seats);
}

/// The credentials file holding exactly `seats`.
fn write_seats(creds: &Path, seats: &[(&str, Login, Expiry)]) {
    let record = |l: Login, expiry: Expiry| {
        serde_json::json!({
            "access_token": l.token,
            "refresh_token": "rtok-synthetic",
            "token_type": "Bearer",
            "expires_at_unix": expiry.at(),
            "scopes": ["openid"],
            "account": { "email": null, "account_id": l.account },
            "obtained_at_unix": 0,
            "session_id": l.session
        })
    };
    let mut providers = serde_json::Map::new();
    for (key, l, expiry) in seats {
        providers.insert((*key).to_string(), record(*l, *expiry));
    }
    let doc = serde_json::json!({ "schema_version": 1, "providers": providers });
    std::fs::create_dir_all(creds.parent().expect("creds parent")).expect("mkdir");
    std::fs::write(creds, serde_json::to_vec_pretty(&doc).expect("json")).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

/// One openai-responses provider on the Codex host with `extra` keys.
fn codex_provider(name: &str, seat: &str, extra: &str) -> String {
    format!(
        "[providers.{name}]\nformat = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"oauth://codex#{seat}\"\nauth = \"bearer\"\n{extra}\n"
    )
}

/// Models, each on its own provider:
/// - `gpt_a`: seat a's bearer, its own account (breaker trips on one
///   debit, so a debit is visible);
/// - `gpt_b`: seat b;
/// - `gpt_d`: seat d, required by alias `needs_d`;
/// - `gpt_same`: seat a's bearer, `account_id_ref` naming seat a itself;
/// - `gpt_x`: seat a's bearer, `account_id_ref` naming seat b;
/// - `gpt_static`: seat a's bearer, a static `account_id_ref`;
/// - `gpt_pool`: pool `codex-pool`, whose one member `codex-p` is seat p.
///
/// Alias `chain` walks `gpt_a` then `gpt_b`.
fn config_text(static_ref: &str) -> String {
    let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 2\n\n");
    text.push_str(&codex_provider(
        "codex-a",
        "seat-a",
        "circuit_failures = 1\n",
    ));
    text.push_str(&codex_provider("codex-b", "seat-b", ""));
    text.push_str(&codex_provider("codex-d", "seat-d", ""));
    text.push_str(&codex_provider(
        "codex-same",
        "seat-a",
        "account_id_ref = \"oauth://codex#seat-a\"\n",
    ));
    text.push_str(&codex_provider(
        "codex-x",
        "seat-a",
        "account_id_ref = \"oauth://codex#seat-b\"\n",
    ));
    text.push_str(&codex_provider(
        "codex-static",
        "seat-a",
        &format!("account_id_ref = \"{static_ref}\"\n"),
    ));
    text.push_str(&codex_provider("codex-p", "seat-p", ""));
    text.push_str("[pools.codex-pool]\nmembers = [\"codex-p\"]\n\n");
    for (model, provider) in [
        ("gpt_pool", "codex-pool"),
        ("gpt_a", "codex-a"),
        ("gpt_b", "codex-b"),
        ("gpt_d", "codex-d"),
        ("gpt_same", "codex-same"),
        ("gpt_x", "codex-x"),
        ("gpt_static", "codex-static"),
    ] {
        text.push_str(&format!(
            "[models.{model}]\nprovider = \"{provider}\"\nupstream = \"gpt-5-codex\"\n\n"
        ));
    }
    text.push_str("[aliases]\nchain = [\"gpt_a\", \"gpt_b\"]\nneeds_d = \"gpt_d\"\n");
    text
}

/// The upstream's answer, read as a stream by both modes: created, one text
/// delta, completed.
pub(super) fn responses_stream() -> String {
    let done = serde_json::json!({
        "id": "resp_identity", "object": "response", "created_at": 1_700_000_000_i64,
        "status": "completed", "model": "gpt-5-codex",
        "output": [{"type": "message", "id": "m1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    let mut created = done.clone();
    created["status"] = serde_json::json!("in_progress");
    created["output"] = serde_json::json!([]);
    let frames = [
        serde_json::json!({"type": "response.created", "response": created}),
        serde_json::json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"type": "message", "id": "m1", "role": "assistant",
                        "status": "completed", "content": []}}),
        serde_json::json!({"type": "response.content_part.added", "output_index": 0,
               "content_index": 0, "part": {"type": "output_text", "text": "", "annotations": []}}),
        serde_json::json!({"type": "response.output_text.delta", "output_index": 0,
               "content_index": 0, "delta": "ok"}),
        serde_json::json!({"type": "response.completed", "response": done}),
    ];
    frames
        .iter()
        .map(|data| {
            format!(
                "event: {}\ndata: {data}\n\n",
                data["type"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

fn request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        max_tokens: Some(16),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("ping".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Complete,
    Stream,
}

const MODES: [Mode; 2] = [Mode::Complete, Mode::Stream];

/// What one dispatch did: its error text when it failed, and its metadata.
struct Outcome {
    error: Option<String>,
    attempts: u32,
    fallbacks: u32,
    served_by: Option<String>,
}

async fn dispatch(router: &Router, model: &str, mode: Mode) -> Outcome {
    let (result, meta) = match mode {
        Mode::Complete => {
            let d = router
                .complete_with_options(request(model), RouterOptions::new())
                .await;
            (d.result.map(|_| ()), d.meta)
        }
        Mode::Stream => {
            let d = router
                .stream_with_options(request(model), RouterOptions::new())
                .await;
            let result = match d.result {
                Ok(mut chunks) => {
                    let mut drained = Ok(());
                    while let Some(chunk) = chunks.next().await {
                        if let Err(e) = chunk {
                            drained = Err(e);
                        }
                    }
                    drained
                }
                Err(e) => Err(e),
            };
            (result, d.meta)
        }
    };
    Outcome {
        error: result.err().map(|e| e.to_string()),
        attempts: meta.attempt_count,
        fallbacks: meta.fallback_count,
        served_by: meta.served_provider,
    }
}

/// The identity fields one request put on the wire.
struct Sent {
    bearer: Option<String>,
    account: Option<String>,
    session: Option<String>,
}

impl Sent {
    /// Assert the request sent `bearer`'s token, `account` and `session`'s
    /// session id, naming on failure only which login each field matched.
    fn assert_fields(&self, case: &str, bearer: Login, account: Option<&str>, session: Login) {
        let matched = format!(
            "bearer={}, account={}, session={}",
            login_of(self.bearer.as_deref(), |l| Some(l.token)),
            login_of(self.account.as_deref(), |l| l.account),
            login_of(self.session.as_deref(), |l| Some(l.session)),
        );
        let expected = format!(
            "bearer={}, account={}, session={}",
            bearer.label,
            login_of(account, |l| l.account),
            session.label
        );
        assert!(
            self.bearer.as_deref() == Some(bearer.token)
                && self.account.as_deref() == account
                && self.session.as_deref() == Some(session.session),
            "{case}: expected {expected}, sent {matched}"
        );
    }

    /// Assert every field came from `login`.
    fn assert_is(&self, case: &str, login: Login) {
        self.assert_fields(case, login, login.account, login);
    }
}

/// The live reload rig: one credentials file, the shared store the reload
/// and every build read, the published router, and the loopback upstream.
struct Rig {
    creds: PathBuf,
    oauth: Arc<routectl_auth::OAuthStore>,
    secrets: Arc<dyn SecretStore>,
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
    upstream: MockServer,
    refresh: Option<Arc<ScriptedRefreshFlow>>,
    _usage_dir: tempfile::TempDir,
}

/// How a rig starts: the seats stored at boot, the token endpoint, if any, a
/// refresh is answered by, and the config for a static account reference.
#[derive(Clone)]
struct Start {
    seats: Vec<(&'static str, Login, Expiry)>,
    refresh: Option<Arc<ScriptedRefreshFlow>>,
    config: fn(&str) -> String,
}

impl Default for Start {
    fn default() -> Self {
        Self {
            seats: vec![
                (SEAT_A, A1, Expiry::Far),
                (SEAT_B, B1, Expiry::Far),
                (SEAT_D, D1, Expiry::Far),
            ],
            refresh: None,
            config: config_text,
        }
    }
}

impl Rig {
    /// Must run inside [`for_each_mode`], so the boot build and every
    /// rebuild dial the loopback front relaying to `upstream`. A start
    /// with a scripted token endpoint serves every reference from the
    /// scripted store alone, so `gpt_static` (a `file://` reference) does
    /// not build there; no alias needs it.
    async fn new(dir: &Path, upstream: MockServer, start: &Start) -> Self {
        let creds = dir.join("routectl").join("credentials.json");
        write_seats(&creds, &start.seats);
        let (oauth, secrets): (Arc<routectl_auth::OAuthStore>, Arc<dyn SecretStore>) =
            match &start.refresh {
                None => {
                    let composite = CompositeStore::open_at(&creds)
                        .await
                        .expect("open the scratch store");
                    let oauth = composite.oauth_store().expect("oauth arm present");
                    (oauth, Arc::new(composite))
                }
                Some(flow) => {
                    let oauth = routectl_auth::OAuthStore::open_with_scripted_refresh_for_tests(
                        &creds,
                        Arc::clone(flow),
                    )
                    .await
                    .expect("open the scripted store");
                    (Arc::new(oauth.clone()), Arc::new(oauth))
                }
            };
        let static_ref = routectl_testkit::secret_file_ref(STATIC_ACCOUNT);
        let mut config =
            routectl_router::parse_config(&(start.config)(&static_ref)).expect("fixture parses");
        let usage_dir = crate::server::test_support::isolate_usage_db(&mut config);
        let config = Arc::new(config);
        let router = build_router_from_config(config.clone(), secrets.clone())
            .await
            .expect("initial router build");
        Self {
            creds,
            oauth,
            secrets,
            config,
            swap: Arc::new(ArcSwap::from_pointee(router)),
            upstream,
            refresh: start.refresh.clone(),
            _usage_dir: usage_dir,
        }
    }

    async fn reload_credentials(&self) {
        handle_credentials_reload(
            &Some(self.oauth.clone()),
            &self.config,
            self.secrets.clone(),
            &self.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            ReadCause::FileEvent,
        )
        .await;
    }

    async fn received(&self) -> usize {
        self.upstream
            .received_requests()
            .await
            .expect("recording on")
            .len()
    }

    /// Send one request for `model` through `router` and return the
    /// identity fields of the request that reached the upstream.
    async fn send_on(&self, router: &Router, model: &str, mode: Mode) -> Sent {
        let seen = self.received().await;
        let outcome = dispatch(router, model, mode).await;
        assert!(
            outcome.error.is_none(),
            "{model} {mode:?}: the request is served"
        );
        let received = self
            .upstream
            .received_requests()
            .await
            .expect("recording on");
        assert_eq!(
            received.len(),
            seen + 1,
            "{model} {mode:?}: exactly one request reaches the upstream"
        );
        let header = |name: &str| {
            received[seen]
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        Sent {
            bearer: header("authorization")
                .and_then(|v| v.strip_prefix("Bearer ").map(str::to_string)),
            account: header("chatgpt-account-id"),
            session: header("session-id"),
        }
    }

    /// Refresh POSTs the scripted token endpoint has answered.
    fn refresh_posts(&self) -> u32 {
        self.refresh
            .as_ref()
            .expect("a rig with a scripted token endpoint")
            .post_count()
    }

    /// [`Self::send_on`] the published router.
    async fn send(&self, model: &str, mode: Mode) -> Sent {
        self.send_on(&self.swap.load_full(), model, mode).await
    }

    fn circuit_of(&self, state_key: &str) -> CircuitPhase {
        self.swap
            .load()
            .status_targets(Instant::now())
            .into_iter()
            .find(|target| target.state_key == state_key)
            .unwrap_or_else(|| panic!("no status target {state_key}"))
            .gate
            .circuit
    }
}

/// Run `body` once per mode, each on a fresh scratch folder with a loopback
/// upstream answering the Codex responses path and every router build in
/// the task dialing it through a TLS front.
async fn for_each_mode<F, Fut>(body: F)
where
    F: Fn(Mode, Rig) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = ()> + Send,
{
    for_each_mode_from(Start::default, body).await;
}

/// [`for_each_mode`] with each mode's rig started from `start()`.
async fn for_each_mode_from<S, F, Fut>(start: S, body: F)
where
    S: Fn() -> Start + Send + Sync,
    F: Fn(Mode, Rig) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = ()> + Send,
{
    for mode in MODES {
        let start = start();
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/backend-api/codex/responses"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(responses_stream()),
            )
            .mount(&upstream)
            .await;
        let front = TlsFront::start("chatgpt.com", *upstream.address()).await;
        let opts = routectl_router::BuildOptions::new()
            .with_mint_installation_id(false)
            .with_cookie_path_for_tests(dir.path().join("chatgpt-cookies.json"))
            .with_persist_cookie_jar(false)
            .with_host_resolved_to_and_root_ca_for_tests(front.addr, &front.ca_pem);
        test_build_options::OPTIONS
            .scope(opts, async {
                let rig = Rig::new(dir.path(), upstream, &start).await;
                body(mode, rig).await;
            })
            .await;
    }
}

#[tokio::test]
#[serial_test::serial]
async fn same_key_relogin_updates_request_identity() {
    for_each_mode(|mode, rig| async move {
        // Arrange: seat a serves its first login.
        rig.send("gpt_a", mode)
            .await
            .assert_is(&format!("{mode:?} premise"), A1);

        // Act: `routectl login codex --label seat-a` with another account.
        write_logins(&rig.creds, A2, B1, D1, &[]);
        rig.reload_credentials().await;
        let sent = rig.send("gpt_a", mode).await;

        // Assert
        sent.assert_is(&format!("{mode:?} after the re-login"), A2);
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn same_key_relogin_updates_request_identity_before_the_router_is_republished() {
    for_each_mode(|mode, rig| async move {
        // Arrange: a re-login plus a new seat, so the reload will rebuild.
        let published = rig.swap.load_full();
        write_logins(&rig.creds, A2, B1, D1, &[(SEAT_E, E1)]);

        // Act: the store holds the new record; no router is published yet.
        rig.oauth
            .reload_from_disk()
            .await
            .expect("reload the scratch store");
        let sent = rig.send_on(&published, "gpt_a", mode).await;

        // Assert
        sent.assert_is(&format!("{mode:?} before republication"), A2);
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn same_key_relogin_updates_request_identity_when_the_rebuild_fails() {
    for_each_mode(|mode, rig| async move {
        // Arrange: a re-login of seat a, a new seat forcing a rebuild, and
        // seat d re-logged without an account id, so the rebuild refuses
        // the model alias `needs_d` requires.
        let before = rig.swap.load_full();
        write_logins(&rig.creds, A2, B1, D2_NO_ACCOUNT, &[(SEAT_E, E1)]);

        // Act
        rig.reload_credentials().await;
        let sent = rig.send("gpt_a", mode).await;

        // Assert
        assert!(
            Arc::ptr_eq(&before, &rig.swap.load_full()),
            "{mode:?}: premise: the failed rebuild keeps the previous router"
        );
        sent.assert_is(&format!("{mode:?} after a failed rebuild"), A2);
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn same_key_relogin_updates_request_identity_on_a_router_held_across_the_reload() {
    for_each_mode(|mode, rig| async move {
        // Arrange: a request holds the router published before the reload.
        let held = rig.swap.load_full();
        write_logins(&rig.creds, A2, B1, D1, &[(SEAT_E, E1)]);

        // Act: the reload rebuilds and publishes; the held router sends.
        rig.reload_credentials().await;
        let sent = rig.send_on(&held, "gpt_a", mode).await;

        // Assert
        assert!(
            !Arc::ptr_eq(&held, &rig.swap.load_full()),
            "{mode:?}: premise: the reload published a new router"
        );
        sent.assert_is(&format!("{mode:?} on the held router"), A2);
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn a_token_only_refresh_keeps_identity_and_does_not_rebuild() {
    for_each_mode(|mode, rig| async move {
        // Arrange
        let before = rig.swap.load_full();

        // Act: a refresh rewrote seat a's bearer only.
        write_logins(&rig.creds, A1_REFRESHED, B1, D1, &[]);
        rig.reload_credentials().await;
        let sent = rig.send("gpt_a", mode).await;

        // Assert
        assert!(
            Arc::ptr_eq(&before, &rig.swap.load_full()),
            "{mode:?}: a token-only refresh must not rebuild the router"
        );
        sent.assert_is(&format!("{mode:?} token-only refresh"), A1_REFRESHED);
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn a_relogin_leaves_an_unchanged_sibling_seat_identity_as_it_was() {
    for_each_mode(|mode, rig| async move {
        // Arrange
        write_logins(&rig.creds, A2, B1, D1, &[]);

        // Act
        rig.reload_credentials().await;
        let sent = rig.send("gpt_b", mode).await;

        // Assert
        sent.assert_is(&format!("{mode:?} sibling seat b"), B1);
    })
    .await;
}

/// One explicit `account_id_ref` shape: the model on it, the seats
/// re-logged, and the fields its request must send afterwards.
struct ExplicitRow {
    case: &'static str,
    model: &'static str,
    a: Login,
    b: Login,
    bearer: Login,
    account: Option<&'static str>,
    session: Login,
}

#[tokio::test]
#[serial_test::serial]
async fn an_explicit_account_ref_keeps_its_precedence_across_a_relogin() {
    let rows = [
        ExplicitRow {
            case: "ref naming the bearer's own seat follows its re-login",
            model: "gpt_same",
            a: A2,
            b: B1,
            bearer: A2,
            account: A2.account,
            session: A2,
        },
        ExplicitRow {
            case: "ref naming another seat keeps that seat's account",
            model: "gpt_x",
            a: A2,
            b: B1,
            bearer: A2,
            account: B1.account,
            session: A2,
        },
        ExplicitRow {
            case: "static ref keeps its own value",
            model: "gpt_static",
            a: A2,
            b: B1,
            bearer: A2,
            account: Some(STATIC_ACCOUNT),
            session: A2,
        },
        ExplicitRow {
            case: "ref naming another seat keeps the account built before that seat's re-login",
            model: "gpt_x",
            a: A1,
            b: B2,
            bearer: A1,
            account: B1.account,
            session: A1,
        },
    ];
    for row in rows {
        let row = &row;
        for_each_mode(|mode, rig| async move {
            // Arrange
            write_logins(&rig.creds, row.a, row.b, D1, &[]);

            // Act
            rig.reload_credentials().await;
            let sent = rig.send(row.model, mode).await;

            // Assert
            sent.assert_fields(
                &format!("{mode:?} {}", row.case),
                row.bearer,
                row.account,
                row.session,
            );
        })
        .await;
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_relogin_without_an_account_id_refuses_the_request_until_a_valid_login() {
    for_each_mode(|mode, rig| async move {
        // Arrange: seat a re-logged under the same key with no account id.
        write_logins(&rig.creds, A3_NO_ACCOUNT, B1, D1, &[]);
        rig.reload_credentials().await;
        let seen = rig.received().await;

        // Act
        let (refused, lines) =
            routectl_testkit::capture_lines(dispatch(&rig.swap.load_full(), "chain", mode)).await;

        // Assert: refused before any send, no retry, no fallback, no debit.
        let error = refused.error.as_deref();
        assert!(
            error.is_some_and(|e| e.contains("no ChatGPT account id is recorded")),
            "{mode:?}: the request is refused with the missing-account error"
        );
        assert_eq!(rig.received().await, seen, "{mode:?}: nothing is sent");
        assert_eq!(refused.attempts, 0, "{mode:?}: no call is counted");
        let decisions = lines.iter().filter(|l| l.contains("retry decision"));
        assert_eq!(decisions.count(), 1, "{mode:?}: tried once, no retry");
        assert_eq!(refused.fallbacks, 0, "{mode:?}: no fallback to seat b");
        assert_eq!(
            refused.served_by.as_deref(),
            Some("codex-a"),
            "{mode:?}: the refusal is seat a's"
        );
        assert_eq!(
            rig.circuit_of("gpt_a"),
            CircuitPhase::Closed,
            "{mode:?}: the refusal does not debit seat a's breaker"
        );
        let leaked = every_value().into_iter().any(|value| {
            error.is_some_and(|e| e.contains(value)) || lines.iter().any(|l| l.contains(value))
        });
        assert!(
            !leaked,
            "{mode:?}: the error or a log line carries a credential value"
        );

        // Act: a valid login under the same key.
        write_logins(&rig.creds, A2, B1, D1, &[]);
        rig.reload_credentials().await;
        let sent = rig.send("chain", mode).await;

        // Assert
        sent.assert_is(&format!("{mode:?} after a valid re-login"), A2);
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn a_readmitted_placeholder_sends_its_recovered_identity() {
    let start = || {
        let mut start = Start::default();
        start.seats.push((SEAT_P, P1, Expiry::Past));
        start.refresh = Some(Arc::new(ScriptedRefreshFlow::new(
            ScriptedRefresh::RefreshExpired,
        )));
        start
    };
    for_each_mode_from(start, |mode, rig| async move {
        // Arrange: seat p's dead record left it a placeholder, which no
        // request reaches.
        assert!(
            rig.swap.load().is_placeholder_account(SEAT_P),
            "{mode:?}: premise: seat p is a placeholder"
        );
        let seen = rig.received().await;
        let refused = dispatch(&rig.swap.load_full(), "gpt_pool", mode).await;
        assert!(
            refused.error.is_some(),
            "{mode:?}: a placeholder serves nothing"
        );
        assert_eq!(
            rig.received().await,
            seen,
            "{mode:?}: no request reached the upstream from the placeholder"
        );
        let before = rig.swap.load_full();

        // Act: `routectl login codex --label seat-p` under the same key.
        write_seats(
            &rig.creds,
            &[
                (SEAT_A, A1, Expiry::Far),
                (SEAT_B, B1, Expiry::Far),
                (SEAT_D, D1, Expiry::Far),
                (SEAT_P, P2, Expiry::Far),
            ],
        );
        rig.reload_credentials().await;
        let sent = rig.send("gpt_pool", mode).await;

        // Assert
        assert!(
            !Arc::ptr_eq(&before, &rig.swap.load_full()),
            "{mode:?}: the placeholder is readmitted by a rebuild"
        );
        assert!(
            !rig.swap.load().is_placeholder_account(SEAT_P),
            "{mode:?}: the rebuild built seat p"
        );
        sent.assert_is(&format!("{mode:?} readmitted placeholder"), P2);
    })
    .await;
}

/// A rig whose seat a is due for renewal, on a token endpoint that
/// answers `refresh`.
fn near_expiry_start(refresh: ScriptedRefresh) -> Start {
    let mut start = Start::default();
    start.seats[0] = (SEAT_A, A1, Expiry::Near);
    start.refresh = Some(Arc::new(ScriptedRefreshFlow::new(refresh)));
    start
}

#[tokio::test]
#[serial_test::serial]
async fn an_in_process_refresh_sends_the_refreshed_bearer_and_account_with_the_kept_session() {
    let start = || {
        near_expiry_start(ScriptedRefresh::MintWithAccount(
            A1_REFRESHED_IN_PROCESS.token.into(),
            A1_REFRESHED_IN_PROCESS.account.expect("an account").into(),
        ))
    };
    for_each_mode_from(start, |mode, rig| async move {
        // Arrange
        let before = rig.swap.load_full();
        let posts = rig.refresh_posts();

        // Act: the request's own credential read refreshes seat a.
        let sent = rig.send("gpt_a", mode).await;

        // Assert
        assert_eq!(
            rig.refresh_posts(),
            posts + 1,
            "{mode:?}: the request refreshed seat a once"
        );
        assert!(
            Arc::ptr_eq(&before, &rig.swap.load_full()),
            "{mode:?}: an in-process refresh does not rebuild the router"
        );
        sent.assert_is(
            &format!("{mode:?} in-process refresh"),
            A1_REFRESHED_IN_PROCESS,
        );
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn an_in_process_refresh_without_an_account_claim_refuses_the_request() {
    let start = || near_expiry_start(ScriptedRefresh::Mint("tok-synthetic-a1-no-claim".into()));
    for_each_mode_from(start, |mode, rig| async move {
        // Arrange
        let seen = rig.received().await;
        let posts = rig.refresh_posts();

        // Act
        let refused = dispatch(&rig.swap.load_full(), "gpt_a", mode).await;

        // Assert
        assert_eq!(
            rig.refresh_posts(),
            posts + 1,
            "{mode:?}: the request refreshed seat a once"
        );
        assert!(
            refused
                .error
                .as_deref()
                .is_some_and(|e| e.contains("no ChatGPT account id is recorded")),
            "{mode:?}: the request is refused with the missing-account error"
        );
        assert_eq!(rig.received().await, seen, "{mode:?}: nothing is sent");
    })
    .await;
}

#[path = "reload_identity_region_tests.rs"]
mod reload_identity_region_tests;
