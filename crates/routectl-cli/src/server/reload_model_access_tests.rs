//! A learned model restriction against the parts a daemon runs: the real
//! credentials store and reload steps, the real openai-responses provider on
//! the `chatgpt.com` host (dialed at a loopback TLS front), the production
//! usage capture over a real ledger, and the status panels. Every token and
//! account value is synthetic.

use super::*;
use crate::handlers::status::{DaemonMeta, StatusState, status_router};
use crate::handlers::usage_capture::{UsageCapture, build_usage_draft};
use crate::server::AppState;
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::router_build::test_build_options;
use axum::body::{Body, to_bytes};
use futures::StreamExt as _;
use parking_lot::Mutex;
use routectl_auth::SecretRef;
use routectl_core::capability::{MODEL_ACCESS, WEB_SEARCH};
use routectl_core::{ChatRequest, Message, MessageContent, Role};
use routectl_router::{CURRENT_VOCAB_VERSION, RouterOptions};
use routectl_testkit::ScopedEnv;
use routectl_testkit::tls_front::TlsFront;
use routectl_usage::Outcome;
use routectl_usage::test_support::start_writer;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Account A's login, the login replacing it, and account B's.
const A1: &str = "tok-synthetic-a1";
const A2: &str = "tok-synthetic-a2";
const B1: &str = "tok-synthetic-b1";
/// A login only a second provider entry names.
const OTHER: &str = "tok-synthetic-other";
const LANE_A: &str = "codex-a#gpt-x";
const FAILING_KEY: &str = "ROUTECTL_MODEL_ACCESS_TEST_KEY";

const REFUSAL_FIXTURE: &str = include_str!(
    "../../../routectl-router/tests/fixtures/rejections/openai-responses/model-not-supported-chatgpt-account-codex.json"
);
const REJECTED_FIXTURE: &str = include_str!(
    "../../../routectl-router/tests/fixtures/rejections/openai-responses/oauth-token-invalid-issuer-codex.json"
);

fn fixture_body(text: &str) -> String {
    let fixture: Value = serde_json::from_str(text).expect("fixture json");
    fixture["body"].as_str().expect("a body").to_string()
}

fn account_of(token: &str) -> String {
    format!("acct-of-{token}")
}

type Hold = (
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);

/// What the Codex endpoint does with each login.
#[derive(Default)]
struct Endpoint {
    /// Logins refused every model.
    restricted: Mutex<Vec<&'static str>>,
    /// Logins answered with a 401.
    rejected: Mutex<Vec<&'static str>>,
    /// Holds the next answer: told when the request arrived, then waits for
    /// the release.
    hold: Mutex<Option<Hold>>,
    /// The login of every request, in order.
    dialed: Mutex<Vec<String>>,
}

impl Endpoint {
    fn take_dialed(&self) -> Vec<String> {
        std::mem::take(&mut *self.dialed.lock())
    }
}

struct Codex(Arc<Endpoint>);

impl Respond for Codex {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let bearer = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or_default()
            .to_string();
        self.0.dialed.lock().push(bearer.clone());
        let body: Value = serde_json::from_slice(&request.body).expect("a json body");
        let model = body["model"].as_str().expect("a model");
        let hold = self.0.hold.lock().take();
        if let Some((arrived, release)) = hold {
            arrived.send(()).expect("the test awaits the arrival");
            release.recv().expect("the test releases the answer");
        }
        if self.0.rejected.lock().contains(&bearer.as_str()) {
            return ResponseTemplate::new(401).set_body_string(fixture_body(REJECTED_FIXTURE));
        }
        if self.0.restricted.lock().contains(&bearer.as_str()) {
            let mut refusal: Value =
                serde_json::from_str(&fixture_body(REFUSAL_FIXTURE).replace("gpt-4o", model))
                    .expect("body json");
            refusal["note"] = json!("body-planted");
            return ResponseTemplate::new(400).set_body_json(refusal);
        }
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(super::identity::responses_stream())
    }
}

/// The credentials file with each `(label, token)`; no record can refresh.
fn write_logins(creds: &Path, logins: &[(&str, &str)]) {
    let providers: serde_json::Map<String, Value> = logins
        .iter()
        .map(|(label, token)| {
            let record = json!({
                "access_token": token,
                "refresh_token": "",
                "token_type": "Bearer",
                "expires_at_unix": 9_999_999_999_u64,
                "scopes": ["openid"],
                "account": { "email": null, "account_id": account_of(token) },
                "obtained_at_unix": 0,
                "session_id": "sess-synthetic"
            });
            (format!("codex#{label}"), record)
        })
        .collect();
    let doc = json!({ "schema_version": 1, "providers": providers });
    std::fs::create_dir_all(creds.parent().expect("a parent")).expect("mkdir");
    std::fs::write(creds, serde_json::to_vec_pretty(&doc).expect("json")).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

/// What a test varies in the config.
#[derive(Clone, Copy)]
struct Layout {
    /// Account A's `[providers]` entry name.
    entry_a: &'static str,
    /// The login label entry A names.
    login_a: &'static str,
    upstream: &'static str,
    /// Whether an alias needs a model on an `env://` key.
    needs_key: bool,
}

const LAYOUT: Layout = Layout {
    entry_a: "codex-a",
    login_a: "seat-a",
    upstream: "gpt-x",
    needs_key: false,
};

/// Alias `x` walks account A then account B on one upstream model.
fn config_text(layout: Layout, dir: &Path) -> String {
    let Layout {
        entry_a,
        login_a,
        upstream,
        needs_key,
    } = layout;
    let mut text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\ndb_path = \"{}\"\n\n",
        dir.join("usage.db").display()
    );
    for (entry, login, model) in [(entry_a, login_a, "x-a"), ("codex-b", "seat-b", "x-b")] {
        text.push_str(&format!(
            "[providers.{entry}]\nformat = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex#{login}\"\nauth = \"bearer\"\n\n\
             [models.{model}]\nprovider = \"{entry}\"\nupstream = \"{upstream}\"\n\n"
        ));
    }
    if needs_key {
        text.push_str(&format!(
            "[providers.compat]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             credential = \"env://{FAILING_KEY}\"\nauth = \"bearer\"\n\n\
             [models.glm]\nprovider = \"compat\"\nupstream = \"glm\"\n\n"
        ));
    }
    text.push_str("[aliases]\nx = [\"x-a\", \"x-b\"]\n");
    if needs_key {
        text.push_str("fast = \"glm\"\n");
    }
    text
}

struct Rig {
    dir: PathBuf,
    config_path: PathBuf,
    creds: PathBuf,
    layout: Layout,
    endpoint: Arc<Endpoint>,
    oauth: Arc<routectl_auth::OAuthStore>,
    secrets: Arc<dyn SecretStore>,
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
}

impl Rig {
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

    /// Write `layout` and run the config reload; whether it was accepted.
    async fn reload_config(&self, layout: Layout) -> bool {
        std::fs::write(&self.config_path, config_text(layout, &self.dir)).expect("write config");
        let (usage, _writer) = start_writer(self.dir.join("reload.db"), 8, 0);
        handle_config_reload(
            Some(&self.config_path),
            &self.config,
            self.secrets.clone(),
            &self.swap,
            &usage,
            &mut never_shutdown(),
        )
        .await
        .is_ok()
    }

    async fn send(&self, model: &str, mode: Mode) -> bool {
        send_on(&self.swap.load_full(), request(model), mode)
            .await
            .0
    }

    /// The learned restrictions' lanes.
    fn restricted(&self) -> Vec<String> {
        self.swap
            .load()
            .learned_capability_snapshot()
            .into_iter()
            .filter(|entry| entry.feature_key == MODEL_ACCESS)
            .map(|entry| entry.state_key)
            .collect()
    }

    /// Learn that account A may not use the model.
    async fn learn(&self, mode: Mode) {
        self.endpoint.restricted.lock().push(A1);
        assert!(self.send("x", mode).await, "premise: b serves");
        assert_eq!(self.restricted().len(), 1, "premise: learned");
        assert_eq!(self.endpoint.take_dialed(), [A1, B1], "premise: dialed");
    }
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
    Whole,
    Stream,
}

async fn send_on(
    router: &Router,
    req: ChatRequest,
    mode: Mode,
) -> (bool, routectl_router::DispatchMeta) {
    match mode {
        Mode::Whole => {
            let done = router
                .complete_with_options(req, RouterOptions::new())
                .await;
            (done.result.is_ok(), done.meta)
        }
        Mode::Stream => {
            let done = router.stream_with_options(req, RouterOptions::new()).await;
            let served = match done.result {
                Ok(mut chunks) => {
                    let mut clean = true;
                    while let Some(chunk) = chunks.next().await {
                        clean &= chunk.is_ok();
                    }
                    clean
                }
                Err(_) => false,
            };
            (served, done.meta)
        }
    }
}

/// Run `body` on a fresh rig with every router build dialing the loopback
/// endpoint.
async fn with_rig<F, Fut>(layout: Layout, body: F)
where
    F: FnOnce(Rig) -> Fut + Send,
    Fut: std::future::Future<Output = ()> + Send,
{
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let endpoint = Arc::new(Endpoint::default());
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/backend-api/codex/responses"))
        .respond_with(Codex(Arc::clone(&endpoint)))
        .mount(&upstream)
        .await;
    let front = TlsFront::start("chatgpt.com", *upstream.address()).await;
    let opts = routectl_router::BuildOptions::new()
        .with_mint_installation_id(false)
        .with_cookie_path_for_tests(dir.path().join("cookies.json"))
        .with_persist_cookie_jar(false)
        .with_host_resolved_to_and_root_ca_for_tests(front.addr, &front.ca_pem);
    test_build_options::OPTIONS
        .scope(opts, async {
            let creds = dir.path().join("routectl").join("credentials.json");
            write_logins(
                &creds,
                &[(layout.login_a, A1), ("seat-b", B1), ("seat-other", OTHER)],
            );
            let store = CompositeStore::open_at(&creds)
                .await
                .expect("the store opens");
            let config_path = dir.path().join("config.toml");
            std::fs::write(&config_path, config_text(layout, dir.path())).expect("write config");
            let config = Arc::new(
                routectl_router::parse_config(&config_text(layout, dir.path()))
                    .expect("fixture parses"),
            );
            let oauth = store.oauth_store().expect("the oauth arm");
            let secrets: Arc<dyn SecretStore> = Arc::new(store);
            let router = build_router_from_config(config.clone(), secrets.clone())
                .await
                .expect("the router builds");
            body(Rig {
                dir: dir.path().to_path_buf(),
                config_path,
                creds,
                layout,
                endpoint,
                oauth,
                secrets,
                config,
                swap: Arc::new(ArcSwap::from_pointee(router)),
            })
            .await;
        })
        .await;
}

/// How account A's login changes before the credentials reload.
#[derive(Clone, Copy, Debug)]
enum Relogin {
    /// Nothing changed.
    No,
    /// A new login under the same reference; no rebuild.
    SameSeats,
    /// The same, beside a new seat, which rebuilds the router.
    WithNewSeat,
    /// The same, and the rebuild fails.
    FailedRebuild,
}

#[tokio::test]
#[serial_test::serial]
async fn a_new_login_under_the_same_reference_is_not_held_back_by_the_old_ones_restriction() {
    for mode in [Mode::Whole, Mode::Stream] {
        for (relogin, dialed) in [
            (Relogin::No, vec![B1]),
            (Relogin::SameSeats, vec![A2]),
            (Relogin::WithNewSeat, vec![A2]),
            (Relogin::FailedRebuild, vec![A2]),
        ] {
            let key = ScopedEnv::set(FAILING_KEY, "key");
            let layout = Layout {
                needs_key: matches!(relogin, Relogin::FailedRebuild),
                ..LAYOUT
            };
            with_rig(layout, |rig| async move {
                // Arrange
                rig.learn(mode).await;
                let live = rig.swap.load_full();
                let mut logins = vec![("seat-a", A2), ("seat-b", B1), ("seat-other", OTHER)];
                match relogin {
                    Relogin::No => logins[0].1 = A1,
                    Relogin::SameSeats => {}
                    Relogin::WithNewSeat | Relogin::FailedRebuild => {
                        logins.push(("seat-new", "tok-synthetic-new"));
                    }
                }
                write_logins(&rig.creds, &logins);
                drop(key);

                // Act
                rig.reload_credentials().await;
                let served = rig.send("x", mode).await;

                // Assert
                assert!(served, "{mode:?} {relogin:?}");
                assert_eq!(rig.endpoint.take_dialed(), dialed, "{mode:?} {relogin:?}");
                assert_eq!(
                    Arc::ptr_eq(&live, &rig.swap.load_full()),
                    !matches!(relogin, Relogin::WithNewSeat),
                    "{mode:?} {relogin:?}: premise, which reload rebuilds"
                );
            })
            .await;
        }
    }
}

/// The other way it ends before that reload: the picked-up login serves.
#[tokio::test]
#[serial_test::serial]
async fn a_picked_up_login_that_serves_the_model_ends_the_restriction_before_any_reload() {
    for mode in [Mode::Whole, Mode::Stream] {
        with_rig(LAYOUT, |rig| async move {
            // Arrange
            rig.learn(mode).await;
            rig.endpoint.rejected.lock().push(A1);
            write_logins(
                &rig.creds,
                &[("seat-a", A2), ("seat-b", B1), ("seat-other", OTHER)],
            );

            // Act
            let served = rig.send("x-a", mode).await;
            let picked_up_dials = rig.endpoint.take_dialed();
            let restricted = rig.restricted();
            rig.send("x", mode).await;

            // Assert
            assert!(served, "{mode:?}");
            assert_eq!(picked_up_dials, [A1, A2], "{mode:?}: picked up");
            assert!(restricted.is_empty(), "{mode:?}: {restricted:?}");
            assert_eq!(rig.endpoint.take_dialed(), [A2], "{mode:?}: first again");
        })
        .await;
    }
}

/// The login store, running one step at the first read a rebuild makes.
struct AtFirstRead {
    inner: Arc<dyn SecretStore>,
    step: Mutex<Option<futures::future::BoxFuture<'static, ()>>>,
}

impl AtFirstRead {
    async fn run_step(&self) {
        let step = self.step.lock().take();
        if let Some(step) = step {
            step.await;
        }
    }
}

#[async_trait::async_trait]
impl SecretStore for AtFirstRead {
    async fn get(&self, login: &SecretRef) -> routectl_core::Result<String> {
        self.run_step().await;
        self.inner.get(login).await
    }
    async fn set(&self, login: &SecretRef, value: &str) -> routectl_core::Result<()> {
        self.inner.set(login, value).await
    }
    async fn delete(&self, login: &SecretRef) -> routectl_core::Result<()> {
        self.inner.delete(login).await
    }
    async fn account_id(&self, login: &SecretRef) -> routectl_core::Result<Option<String>> {
        self.run_step().await;
        self.inner.account_id(login).await
    }
    async fn credential(
        &self,
        login: &SecretRef,
    ) -> routectl_core::Result<routectl_core::Credential> {
        self.run_step().await;
        self.inner.credential(login).await
    }
    async fn list_seats(&self, login: &SecretRef) -> routectl_core::Result<Vec<SecretRef>> {
        self.run_step().await;
        self.inner.list_seats(login).await
    }
}

/// The old login's refusal lands while the reload rebuilds the router: after
/// the stored login was replaced, before its next credential generation.
#[tokio::test]
#[serial_test::serial]
async fn a_refusal_of_the_old_login_landing_during_the_rebuild_is_forgotten() {
    for mode in [Mode::Whole, Mode::Stream] {
        with_rig(LAYOUT, |rig| async move {
            // Arrange
            rig.endpoint.restricted.lock().push(A1);
            let (arrived, has_arrived) = tokio::sync::oneshot::channel();
            let (release, released) = std::sync::mpsc::channel();
            *rig.endpoint.hold.lock() = Some((arrived, released));
            let live = rig.swap.load_full();
            let dispatched = {
                let live = Arc::clone(&live);
                tokio::spawn(async move { send_on(&live, request("x-a"), mode).await.0 })
            };
            has_arrived.await.expect("the request is in flight");
            write_logins(
                &rig.creds,
                &[
                    ("seat-a", A2),
                    ("seat-b", B1),
                    ("seat-other", OTHER),
                    ("seat-new", "tok-synthetic-new"),
                ],
            );
            let learned_meanwhile = Arc::new(Mutex::new(Vec::new()));
            let step = {
                let (live, seen) = (Arc::clone(&live), Arc::clone(&learned_meanwhile));
                async move {
                    release.send(()).expect("the answer is held");
                    assert!(!dispatched.await.expect("the request ends"), "refused");
                    seen.lock().extend(
                        live.learned_capability_snapshot()
                            .into_iter()
                            .map(|entry| entry.state_key),
                    );
                }
            };
            let secrets: Arc<dyn SecretStore> = Arc::new(AtFirstRead {
                inner: rig.secrets.clone(),
                step: Mutex::new(Some(Box::pin(step))),
            });

            // Act
            handle_credentials_reload(
                &Some(rig.oauth.clone()),
                &rig.config,
                secrets,
                &rig.swap,
                &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
                ReadCause::FileEvent,
            )
            .await;

            // Assert
            assert_eq!(
                *learned_meanwhile.lock(),
                [LANE_A],
                "{mode:?}: premise, learned during the rebuild"
            );
            assert!(
                !Arc::ptr_eq(&live, &rig.swap.load_full()),
                "{mode:?}: rebuilt"
            );
            assert!(rig.restricted().is_empty(), "{mode:?}: forgotten");
        })
        .await;
    }
}

#[tokio::test]
#[serial_test::serial]
async fn an_entry_pointed_at_another_login_starts_without_the_restriction() {
    for (case, layout, accepted, dialed) in [
        ("unchanged", LAYOUT, true, B1),
        (
            "another login",
            Layout {
                login_a: "seat-other",
                ..LAYOUT
            },
            true,
            OTHER,
        ),
        (
            "rejected reload",
            Layout {
                login_a: "seat-other",
                needs_key: true,
                ..LAYOUT
            },
            false,
            B1,
        ),
    ] {
        with_rig(LAYOUT, |rig| async move {
            // Arrange
            rig.learn(Mode::Whole).await;

            // Act
            let is_accepted = rig.reload_config(layout).await;
            rig.send("x", Mode::Whole).await;

            // Assert
            assert_eq!(is_accepted, accepted, "{case}");
            assert_eq!(rig.endpoint.take_dialed(), [dialed], "{case}");
        })
        .await;
    }
}

/// A login replaced on disk can be picked up by a rejected request before any
/// reload reads the file. Until that reload the restriction stands: the
/// account is dialed last, and what the new login is refused or served still
/// counts. The reload then forgets it.
#[tokio::test]
#[serial_test::serial]
async fn a_login_picked_up_after_a_rejection_keeps_the_restriction_until_the_next_reload() {
    with_rig(LAYOUT, |rig| async move {
        // Arrange
        rig.learn(Mode::Whole).await;
        rig.endpoint.rejected.lock().push(A1);
        rig.endpoint.restricted.lock().push(A2);
        write_logins(
            &rig.creds,
            &[("seat-a", A2), ("seat-b", B1), ("seat-other", OTHER)],
        );

        // Act
        let picked_up = rig.send("x-a", Mode::Whole).await;
        let picked_up_dials = rig.endpoint.take_dialed();
        rig.send("x", Mode::Whole).await;
        let before_reload = rig.endpoint.take_dialed();
        rig.reload_credentials().await;
        let after_reload = rig.restricted();
        rig.endpoint.restricted.lock().clear();
        rig.send("x", Mode::Whole).await;

        // Assert
        assert!(!picked_up, "the new login is refused the model too");
        assert_eq!(picked_up_dials, [A1, A2], "the new login was picked up");
        assert_eq!(before_reload, [B1], "still tried last");
        assert!(after_reload.is_empty(), "{after_reload:?}");
        assert_eq!(rig.endpoint.take_dialed(), [A2], "dialed first again");
    })
    .await;
}

async fn status(rig: &Rig, route: &str) -> Value {
    let app = AppState::for_test(Arc::clone(&rig.swap));
    let state = Arc::new(StatusState::from_app(
        &app,
        Some(rig.config_path.clone()),
        DaemonMeta::for_test(),
    ));
    let response = status_router()
        .with_state(state)
        .oneshot(
            axum::http::Request::builder()
                .uri(route)
                .body(Body::empty())
                .expect("a request"),
        )
        .await
        .expect("an answer");
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    serde_json::from_slice(&bytes).expect("json")
}

fn find<'v>(list: &'v Value, field: &str, wanted: &str) -> &'v Value {
    list.as_array()
        .expect("a list")
        .iter()
        .find(|item| item[field] == wanted)
        .unwrap_or_else(|| panic!("no {field} {wanted}: {list:#}"))
}

/// The plain run finds no planted value in what the panels show of the
/// restriction. The control names the entry and the model after the planted
/// values, so the same scan must find each one.
#[tokio::test]
#[serial_test::serial]
async fn the_status_panels_show_the_restriction_and_no_login_or_body_text() {
    for (case, entry_a, upstream, found) in [
        ("plain", "codex-a", "gpt-x", false),
        (
            "control",
            "acct-of-tok-synthetic-a1_login-planted",
            "gpt-body-planted",
            true,
        ),
    ] {
        let layout = Layout {
            entry_a,
            login_a: "login-planted",
            upstream,
            needs_key: false,
        };
        with_rig(layout, |rig| async move {
            // Arrange
            rig.learn(Mode::Whole).await;
            let lane = format!("{}#{}", rig.layout.entry_a, rig.layout.upstream);

            // Act
            let health = status(&rig, "/status/health").await;
            let models = status(&rig, "/status/models").await;
            let doctor = status(&rig, "/status/doctor").await;

            // Assert
            let learned = find(
                &health["data"]["learned_negatives"],
                "capability_key",
                MODEL_ACCESS,
            );
            assert_eq!(learned["state_key"], json!(lane), "{case}");
            assert_eq!(learned["action"], "route_away", "{case}");
            assert!(learned["age_ms"].is_i64(), "{case}: {learned}");
            assert!(learned["expires_at_ms"].is_i64(), "{case}: {learned}");

            let row = find(&models["data"]["rows"], "lane", &lane);
            let cell = find(&row["capabilities"], "capability", MODEL_ACCESS);
            assert_eq!(cell["label"], "Model access", "{case}");
            assert_eq!(cell["action"], "route_away", "{case}");

            let matrix = &doctor["data"]["report"]["panels"]["capability_matrix"];
            let column = matrix["columns"]
                .as_array()
                .expect("columns")
                .iter()
                .position(|key| key == MODEL_ACCESS)
                .unwrap_or_else(|| panic!("{case}: no column: {doctor:#}"));
            let matrix_row = find(&matrix["lanes"], "lane", &lane);
            let matrix_cell = &matrix_row["cells"][column];
            assert_eq!(matrix_cell["action"], "route_away", "{case}");
            assert!(matrix_cell["age_ms"].is_i64(), "{case}: {matrix_cell}");
            assert!(
                matrix_cell["expires_at_ms"].is_i64(),
                "{case}: {matrix_cell}"
            );

            let shown = format!("{lane} {learned} {cell} {matrix_cell}");
            for planted in ["acct-of-tok-synthetic-a1", "login-planted", "body-planted"] {
                assert_eq!(shown.contains(planted), found, "{case}: {planted}");
            }
        })
        .await;
    }
}

/// Run the blocking startup warm off the runtime thread, as `serve` does.
fn warm(db_path: &Path, router: &Router, usage: &UsageHandle) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| warm_capability_registry_from_ledger(db_path, router, usage))
            .join()
            .expect("the warm thread");
    });
}

/// Dispatch one request through the production usage capture.
async fn captured(router: &Router, usage: &UsageHandle, id: &str, model: &str) -> bool {
    let mut req = request(model);
    let mut capture = UsageCapture::for_request(
        build_usage_draft("openai", &req, id.into(), routectl_usage::Harness::Other),
        usage.clone(),
        "ingress".to_string(),
        &mut req,
        Arc::default(),
        Arc::default(),
    );
    let (served, meta) = send_on(router, req, Mode::Whole).await;
    capture.observe_meta(&meta, router.catalog_version(), router.overlay_revision());
    capture.finalize(if served {
        Outcome::Ok
    } else {
        Outcome::UpstreamError
    });
    served
}

/// Which of `needles` any text cell of any ledger table contains.
fn in_ledger(db_path: &Path, needles: &[&'static str]) -> Vec<&'static str> {
    let conn = rusqlite::Connection::open(db_path).expect("open the ledger");
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .expect("prepare")
        .query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("table names");
    let mut text = String::new();
    for table in tables {
        let mut rows = conn
            .prepare(&format!("SELECT * FROM \"{table}\""))
            .expect("prepare");
        let width = rows.column_count();
        let mut cursor = rows.query([]).expect("query");
        while let Some(row) = cursor.next().expect("a row") {
            for index in 0..width {
                if let Ok(cell) = row.get::<_, String>(index) {
                    text.push_str(&cell);
                    text.push('\n');
                }
            }
        }
    }
    needles
        .iter()
        .filter(|needle| text.contains(**needle))
        .copied()
        .collect()
}

/// Plant a refusal row under each of `capabilities` on account A's lane, the
/// shape an earlier build wrote for a client tool of that name.
fn plant_rows(db_path: &Path, router: &Router, capabilities: &[&str]) {
    let conn = rusqlite::Connection::open(db_path).expect("open the ledger");
    for capability in capabilities {
        conn.execute(
            "INSERT INTO capability_events (ts, lane_key, capability, verdict, phase, source, \
             tier, catalog_version, overlay_revision, provider_kind, vocab_version) \
             VALUES (?1, ?2, ?3, 'broken', 'f1', 'live', 'self-identifying', ?4, ?5, \
             'openai-responses', ?6)",
            rusqlite::params![
                crate::local_time::unix_ms(time::OffsetDateTime::now_utc()),
                LANE_A,
                capability,
                router.catalog_version(),
                i64::try_from(router.overlay_revision()).expect("i64"),
                CURRENT_VOCAB_VERSION,
            ],
        )
        .expect("insert");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_restart_starts_clean_and_the_ledger_never_held_the_restriction() {
    with_rig(LAYOUT, |rig| async move {
        const NEEDLES: [&str; 4] = [
            MODEL_ACCESS,
            "acct-of-tok-synthetic-a1",
            "tok-synthetic-a1",
            "ChatGPT account",
        ];
        // Arrange: learn, clear on success, learn again, refuse a recheck.
        let db_path = rig.dir.join("usage.db");
        let (usage, writer) = start_writer(db_path.clone(), 64, 0);
        let live = rig.swap.load_full();
        warm(&db_path, &live, &usage);
        rig.endpoint.restricted.lock().push(A1);
        assert!(!captured(&live, &usage, "refused", "x-a").await);
        assert_eq!(rig.restricted(), [LANE_A], "premise: learned");
        rig.endpoint.restricted.lock().clear();
        assert!(captured(&live, &usage, "served", "x-a").await);
        assert!(rig.restricted().is_empty(), "premise: cleared");
        rig.endpoint.restricted.lock().push(A1);
        assert!(captured(&live, &usage, "again", "x").await);
        assert_eq!(rig.restricted(), [LANE_A], "premise: learned again");
        assert!(live.learned_registry().expire_keyed(
            LANE_A,
            MODEL_ACCESS,
            "openai-responses",
            std::time::Instant::now(),
        ));
        assert!(captured(&live, &usage, "rechecked", "x").await);
        assert_eq!(
            live.learned_capability_snapshot()[0].observations,
            2,
            "premise: the recheck was refused"
        );
        drop(usage);
        crate::server::test_support::drain_usage_writer_strict(writer).await;
        rig.endpoint.take_dialed();

        // Act
        let after_session = in_ledger(&db_path, &NEEDLES);
        let recorded = in_ledger(&db_path, &["refused", "served", "again", "rechecked"]);
        plant_rows(&db_path, &live, &[MODEL_ACCESS, WEB_SEARCH]);
        let with_control = in_ledger(&db_path, &NEEDLES);
        let (usage, writer) = start_writer(db_path.clone(), 64, 0);
        let restarted = build_router_from_config(rig.config.clone(), rig.secrets.clone())
            .await
            .expect("the router builds");
        warm(&db_path, &restarted, &usage);
        let replayed: Vec<String> = restarted
            .learned_capability_snapshot()
            .into_iter()
            .map(|entry| entry.feature_key)
            .collect();
        let served = send_on(&restarted, request("x"), Mode::Whole).await.0;
        drop(usage);
        crate::server::test_support::drain_usage_writer_strict(writer).await;

        // Assert
        assert_eq!(
            recorded.len(),
            4,
            "premise: every request reached the ledger"
        );
        assert_eq!(after_session, Vec::<&str>::new());
        assert_eq!(
            with_control,
            [MODEL_ACCESS],
            "control: the scan finds a row"
        );
        assert_eq!(replayed, [WEB_SEARCH], "only the control row is replayed");
        assert!(served);
        assert_eq!(
            rig.endpoint.take_dialed(),
            [A1, B1],
            "a restart dials the account in its place and learns again"
        );
    })
    .await;
}
