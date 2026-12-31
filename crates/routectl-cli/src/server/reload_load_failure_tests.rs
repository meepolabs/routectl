//! A configured model whose provider could not be built is recorded on the
//! router with a typed cause, after a start and after a reload; a request for
//! it by name says that it failed to load; and a credentials reload that can
//! end the failure rebuilds the router.
//!
//! Every case runs the real composite credentials store, the real router
//! build and the real reload steps over synthetic logins in a scratch folder.
//! No case sends a request to a provider other than a loopback stub.

use super::*;
use crate::server::AppState;
use crate::server::router_build::test_build_options;
use crate::server::secrets::CompositeStore;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::routing::post;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_auth::{OAuthStore, SecretRef};
use routectl_router::{BuildOptions, LoadFailureCause, ModelLoadFailure};
use serde_json::{Value, json};
use std::time::Instant;
use tower::ServiceExt as _;

const FAILED: &str = "m-codex";
const HEALTHY: &str = "m-a";
const UNSET: &str = "ROUTECTL_LOAD_FAILURE_TEST_UNSET";

/// One stored login: its seat key and the account id recorded with it.
type Login = (&'static str, Option<&'static str>);

const HEALTHY_LOGIN: Login = ("anthropic#a", None);
const WITH_ID: Option<&str> = Some("acct-synthetic");

fn credentials_text(logins: &[Login], token: &str) -> String {
    let now = routectl_auth::oauth::unix_now();
    let records: serde_json::Map<String, Value> = logins
        .iter()
        .map(|(seat, account)| {
            let record = json!({
                "access_token": token,
                "refresh_token": "seeded-refresh-token",
                "token_type": "Bearer",
                "expires_at_unix": now + 7200,
                "scopes": ["user:inference"],
                "account": { "email": null, "account_id": account },
                "obtained_at_unix": now
            });
            ((*seat).to_string(), record)
        })
        .collect();
    json!({ "schema_version": 1, "providers": records }).to_string()
}

fn write_private(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
    set_mode(path, 0o600);
}

fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// An `openai-responses` entry on the Codex host, with `lines` added.
fn codex_entry(name: &str, lines: &str) -> String {
    format!(
        "[providers.{name}]\nformat = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\nauth = \"bearer\"\n{lines}\n\n"
    )
}

fn model(name: &str, provider: &str) -> String {
    format!("[models.{name}]\nprovider = \"{provider}\"\nupstream = \"gpt-5\"\n\n")
}

/// The codex entry `codex-one` with `lines` and the model [`FAILED`] on it.
fn one_codex_model(lines: &str) -> String {
    codex_entry("codex-one", lines) + &model(FAILED, "codex-one")
}

/// A daemon's shared state over one scratch config folder: the config file,
/// the credentials file and the published router.
struct Rig {
    dir: tempfile::TempDir,
    store: CompositeStore,
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
    _xdg: ScopedEnv,
}

impl Rig {
    /// Start over `extra` config text beside one healthy login and its model,
    /// with `credentials` as the credentials file.
    async fn start(extra: &str, credentials: impl FnOnce(&Path)) -> routectl_core::Result<Self> {
        let dir = tempfile::tempdir().expect("tempdir");
        let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        credentials(&credentials_path(&dir));
        let store = CompositeStore::open_default().await.expect("open");
        let config = Arc::new(parse(&dir, extra));
        let router = quiet(build_router_from_config(
            config.clone(),
            Arc::new(store.clone()),
        ))
        .await?;
        Ok(Self {
            dir,
            store,
            config,
            swap: Arc::new(ArcSwap::from_pointee(router)),
            _xdg: xdg,
        })
    }

    async fn with_logins(extra: &str, logins: &[Login]) -> routectl_core::Result<Self> {
        Self::start(extra, |path| {
            write_private(path, &credentials_text(logins, "tok-1"));
        })
        .await
    }

    fn credentials(&self) -> PathBuf {
        credentials_path(&self.dir)
    }

    /// Replace the config file's extra text and run the config reload step,
    /// which must accept it.
    async fn reload_config(&mut self, extra: &str) {
        self.config = self
            .try_reload_config(extra)
            .await
            .expect("the reload is accepted")
            .expect("a config path is registered");
    }

    async fn try_reload_config(
        &self,
        extra: &str,
    ) -> std::result::Result<Option<Arc<Config>>, ReloadFailure> {
        let path = self.dir.path().join("config.toml");
        std::fs::write(&path, config_text(&self.dir, extra)).expect("write config");
        let (usage, writer) = build_usage_writer(&self.config);
        let reloaded = quiet(handle_config_reload(
            Some(&path),
            &self.config,
            Arc::new(self.store.clone()),
            &self.swap,
            &usage,
            &mut never_shutdown(),
        ))
        .await;
        drop(usage);
        drain_usage_writer_strict(writer).await;
        reloaded
    }

    async fn reload_credentials(&self) {
        quiet(handle_credentials_reload(
            &self.store.oauth_store(),
            &self.config,
            Arc::new(self.store.clone()),
            &self.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            ReadCause::FileEvent,
        ))
        .await;
    }

    /// The models the published router has a dispatch target for.
    fn loaded(&self) -> Vec<String> {
        loaded_models(&self.swap.load())
    }

    fn failures(&self) -> Vec<ModelLoadFailure> {
        self.swap.load().load_failures().to_vec()
    }

    async fn send(&self, client: Client, model: &str, is_streamed: bool) -> (StatusCode, Value) {
        let state = AppState::for_test(Arc::clone(&self.swap));
        Self::send_through(state, client, model, is_streamed).await
    }

    async fn send_through(
        state: Arc<AppState>,
        client: Client,
        model: &str,
        is_streamed: bool,
    ) -> (StatusCode, Value) {
        let app = axum::Router::new()
            .route("/v1/messages", post(crate::handlers::messages::messages))
            .route(
                "/v1/messages/count_tokens",
                post(crate::handlers::messages_count_tokens::count_tokens),
            )
            .route(
                "/v1/chat/completions",
                post(crate::handlers::chat_completions::chat_completions),
            )
            .route("/v1/responses", post(crate::handlers::responses::responses))
            .layer(axum::middleware::from_fn(
                crate::server::request_id::middleware,
            ))
            .with_state(state);
        let request = Request::post(client.route())
            .header("content-type", "application/json")
            .body(Body::from(client.body(model, is_streamed).to_string()))
            .expect("a request");
        let reply = app.oneshot(request).await.expect("infallible");
        let status = reply.status();
        let bytes = to_bytes(reply.into_body(), usize::MAX).await.expect("body");
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

fn loaded_models(router: &Router) -> Vec<String> {
    router
        .status_targets(Instant::now())
        .into_iter()
        .map(|target| target.nickname)
        .collect()
}

fn credentials_path(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("routectl").join("credentials.json")
}

fn config_text(dir: &tempfile::TempDir, extra: &str) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\ndb_path = \"{}\"\n\n\
         [providers.seat-a]\nformat = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\nauth = \"bearer\"\n\
         credential = \"oauth://anthropic#a\"\n\n\
         [models.{HEALTHY}]\nprovider = \"seat-a\"\nupstream = \"claude-sonnet-4-6\"\n\n{extra}",
        dir.path().join("usage.db").display(),
    )
}

fn parse(dir: &tempfile::TempDir, extra: &str) -> Config {
    routectl_router::parse_config(&config_text(dir, extra)).expect("the fixture parses")
}

/// Run `build` with every router built inside it writing no cookie jar.
fn quiet<F: Future>(build: F) -> std::pin::Pin<Box<impl Future<Output = F::Output>>> {
    let options = BuildOptions::new().with_persist_cookie_jar(false);
    Box::pin(test_build_options::OPTIONS.scope(options, build))
}

#[derive(Clone, Copy, Debug)]
enum Client {
    Messages,
    CountTokens,
    Chat,
    Responses,
}

impl Client {
    const ALL: [Self; 4] = [
        Self::Messages,
        Self::CountTokens,
        Self::Chat,
        Self::Responses,
    ];

    const fn route(self) -> &'static str {
        match self {
            Self::Messages => "/v1/messages",
            Self::CountTokens => "/v1/messages/count_tokens",
            Self::Chat => "/v1/chat/completions",
            Self::Responses => "/v1/responses",
        }
    }

    fn body(self, model: &str, is_streamed: bool) -> Value {
        let messages = json!([{"role": "user", "content": "hi"}]);
        match self {
            Self::Messages => {
                json!({"model": model, "max_tokens": 16, "stream": is_streamed, "messages": messages})
            }
            Self::CountTokens => json!({"model": model, "messages": messages}),
            Self::Chat => json!({"model": model, "stream": is_streamed, "messages": messages}),
            Self::Responses => json!({"model": model, "stream": is_streamed, "input": "hi"}),
        }
    }

    /// The error object a name with no route is answered with.
    fn no_route(self, message: &str) -> Value {
        match self {
            Self::Messages | Self::CountTokens => {
                json!({"type": "not_found_error", "message": message})
            }
            Self::Chat | Self::Responses => json!({
                "type": "unknown_alias", "message": message, "code": "unknown_alias", "param": null
            }),
        }
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_request_for_a_failed_model_says_it_failed_to_load_and_another_name_stays_unconfigured() {
    // Arrange
    let extra = one_codex_model("credential = \"oauth://codex#nologin\"");
    let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
        .await
        .expect("a failed model no route names does not refuse the start");
    let failed = format!(
        "model `{FAILED}` is configured but failed to load; run `routectl doctor` to see why"
    );
    let rows = [
        (FAILED, failed.as_str()),
        ("m-nowhere", "alias `m-nowhere` not configured"),
    ];

    for client in Client::ALL {
        for is_streamed in [false, true] {
            for (name, message) in rows {
                // Act
                let (status, body) = rig.send(client, name, is_streamed).await;

                // Assert
                let case = format!("{client:?} streamed={is_streamed} {name}");
                assert_eq!(status, StatusCode::NOT_FOUND, "{case}: {body}");
                assert_eq!(body["error"], client.no_route(message), "{case}");
            }
        }
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_request_for_a_failed_model_is_recorded_like_one_for_an_unconfigured_name() {
    // Arrange
    let extra = one_codex_model("credential = \"oauth://codex#nologin\"");
    let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
        .await
        .expect("starts");
    let (usage, writer) = build_usage_writer(&rig.config);
    let mut expected = Vec::new();

    // Act
    for name in [FAILED, "m-nowhere"] {
        for client in Client::ALL {
            for is_streamed in [false, true] {
                let state = AppState::for_test_with_usage(Arc::clone(&rig.swap), usage.clone());
                Rig::send_through(state, client, name, is_streamed).await;
                expected.push((
                    name.to_string(),
                    "gate_blocked".to_string(),
                    Some("unknown_alias".to_string()),
                    0,
                ));
            }
        }
    }
    drop(usage);
    drain_usage_writer_strict(writer).await;

    // Assert
    let db = routectl_usage::open_readonly(&rig.config.usage.db_path).expect("read-only open");
    let rows: Vec<(String, String, Option<String>, i64)> = db
        .conn()
        .prepare(
            "SELECT requested_model, outcome, error_class, attempt_count FROM requests \
             ORDER BY rowid",
        )
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(rows, expected);
}

#[tokio::test]
#[serial_test::serial]
async fn a_login_a_failed_model_waits_on_loads_the_model_when_it_changes() {
    let own = "credential = \"oauth://codex\"";
    let explicit = "credential = \"oauth://codex\"\naccount_id_ref = \"oauth://codex#other\"";
    let rows: [(&str, &str, &[Login], &[Login]); 4] = [
        (
            "its own login gains an account id",
            own,
            &[HEALTHY_LOGIN, ("codex", None)],
            &[HEALTHY_LOGIN, ("codex", WITH_ID)],
        ),
        (
            "its own login is stored",
            own,
            &[HEALTHY_LOGIN],
            &[HEALTHY_LOGIN, ("codex", WITH_ID)],
        ),
        (
            "the login its account_id_ref names gains an account id",
            explicit,
            &[HEALTHY_LOGIN, ("codex", None), ("codex#other", None)],
            &[HEALTHY_LOGIN, ("codex", None), ("codex#other", WITH_ID)],
        ),
        (
            "the login its account_id_ref names is stored",
            explicit,
            &[HEALTHY_LOGIN, ("codex", None)],
            &[HEALTHY_LOGIN, ("codex", None), ("codex#other", WITH_ID)],
        ),
    ];
    for (case, lines, before, after) in rows {
        // Arrange
        let rig = Rig::with_logins(&one_codex_model(lines), before)
            .await
            .expect("starts");
        assert_eq!(rig.loaded(), [HEALTHY], "{case}: premise: the model failed");

        // Act
        write_private(&rig.credentials(), &credentials_text(after, "tok-2"));
        rig.reload_credentials().await;

        // Assert
        assert_eq!(rig.loaded(), [HEALTHY, FAILED], "{case}");
    }
}

fn failure(model: &str, provider_entry: &str, cause: LoadFailureCause) -> ModelLoadFailure {
    ModelLoadFailure {
        model: model.into(),
        provider_entry: provider_entry.into(),
        cause,
    }
}

fn not_stored(label: Option<&str>) -> LoadFailureCause {
    LoadFailureCause::LoginNotStored {
        provider: "codex".into(),
        label: label.map(Into::into),
    }
}

fn no_account_id(label: Option<&str>) -> LoadFailureCause {
    LoadFailureCause::NoAccountId {
        provider: "codex".into(),
        label: label.map(Into::into),
    }
}

fn env_not_set(name: Option<&str>) -> LoadFailureCause {
    LoadFailureCause::EnvNotSet {
        name: name.map(Into::into),
    }
}

/// An entry `one` of `format` reached through the AWS cloud, and the model
/// [`FAILED`] on it.
fn cloud_model(format: &str, credential: &str, auth: &str) -> String {
    format!(
        "[providers.one]\nformat = \"{format}\"\n\
         cloud = {{ name = \"aws\", region = \"us-east-1\" }}\n\
         credential = \"{credential}\"\nauth = \"{auth}\"\n\n"
    ) + &model(FAILED, "one")
}

fn chat_entry(name: &str, credential: &str) -> String {
    format!(
        "[providers.{name}]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:9\"\n\
         auth = \"bearer\"\ncredential = \"{credential}\"\n\n"
    )
}

struct CauseCase {
    name: &'static str,
    extra: String,
    failures: Vec<ModelLoadFailure>,
    loaded: Vec<&'static str>,
}

fn one_failure(
    name: &'static str,
    extra: String,
    entry: &str,
    cause: LoadFailureCause,
) -> CauseCase {
    CauseCase {
        name,
        extra,
        failures: vec![failure(FAILED, entry, cause)],
        loaded: vec![HEALTHY],
    }
}

/// Every case beside the logins `anthropic#a`, `codex` with no account id and
/// `codex#good` with one.
fn cause_cases() -> Vec<CauseCase> {
    let codex =
        |name, lines: &str, cause| one_failure(name, one_codex_model(lines), "codex-one", cause);
    let unset = format!("env://{UNSET}");
    let good = "credential = \"oauth://codex#good\"\naccount_id_ref = ";
    let aws = LoadFailureCause::AwsCredentialsUnavailable;
    let no_profile = "aws://profile/routectl-no-such-profile";
    let siblings = codex_entry("codex-one", "credential = \"oauth://codex\"")
        + &model("m-z", "codex-one")
        + &model("m-b", "codex-one");
    let mixed = one_codex_model("credential = \"oauth://codex\"")
        + &codex_entry(
            "codex-two",
            "credential = \"oauth://codex\"\naccount_id_ref = \"oauth://codex#good\"",
        )
        + &model("m-ok", "codex-two");
    vec![
        codex(
            "a login that is not stored",
            "credential = \"oauth://codex#nologin\"",
            not_stored(Some("nologin")),
        ),
        codex(
            "a login with no account id",
            "credential = \"oauth://codex\"",
            no_account_id(None),
        ),
        codex(
            "account_id_ref names a login that is not stored",
            &format!("{good}\"oauth://codex#other\""),
            not_stored(Some("other")),
        ),
        codex(
            "account_id_ref names an unset variable",
            &format!("{good}\"{unset}\""),
            env_not_set(Some(UNSET)),
        ),
        one_failure(
            "a key whose variable is unset",
            chat_entry("one", &unset) + &model(FAILED, "one"),
            "one",
            env_not_set(Some(UNSET)),
        ),
        one_failure(
            "a key whose env text is no variable name",
            chat_entry("one", "env://not-a-name") + &model(FAILED, "one"),
            "one",
            env_not_set(None),
        ),
        one_failure(
            "a key file that is absent",
            chat_entry("one", "file:///nonexistent/routectl-key") + &model(FAILED, "one"),
            "one",
            LoadFailureCause::SecretFileUnreadable,
        ),
        one_failure(
            "a native aws entry with no such profile",
            cloud_model("bedrock-converse", no_profile, "aws-sigv4"),
            "one",
            aws.clone(),
        ),
        one_failure(
            "a managed aws entry with no such profile",
            cloud_model("openai-chat", no_profile, "aws-sigv4"),
            "one",
            aws,
        ),
        one_failure(
            "an aws bearer key whose variable is unset",
            cloud_model("bedrock-converse", &unset, "bearer"),
            "one",
            env_not_set(Some(UNSET)),
        ),
        CauseCase {
            name: "two models on one entry, sorted by model",
            extra: siblings,
            failures: vec![
                failure("m-b", "codex-one", no_account_id(None)),
                failure("m-z", "codex-one", no_account_id(None)),
            ],
            loaded: vec![HEALTHY],
        },
        CauseCase {
            name: "one of two entries on one login fails",
            extra: mixed,
            failures: vec![failure(FAILED, "codex-one", no_account_id(None))],
            loaded: vec![HEALTHY, "m-ok"],
        },
        CauseCase {
            name: "an entry no model uses",
            extra: chat_entry("one", &unset),
            failures: vec![],
            loaded: vec![HEALTHY],
        },
    ]
}

#[tokio::test]
#[serial_test::serial]
async fn each_failed_model_is_recorded_with_its_cause_after_a_start_and_a_reload() {
    let logins = [HEALTHY_LOGIN, ("codex", None), ("codex#good", WITH_ID)];
    for case in cause_cases() {
        // Arrange
        let name = case.name;

        // Act
        let started = Rig::with_logins(&case.extra, &logins).await.expect(name);
        let at_start = (started.failures(), started.loaded());
        drop(started);
        let mut reloaded = Rig::with_logins("", &logins).await.expect(name);
        assert_eq!(reloaded.failures(), [], "{name}: premise: none before");
        reloaded.reload_config(&case.extra).await;
        let after_reload = (reloaded.failures(), reloaded.loaded());
        reloaded.reload_config("").await;

        // Assert
        assert_eq!(at_start.0, case.failures, "{name}: start");
        assert_eq!(at_start.1, case.loaded, "{name}: start");
        assert_eq!(after_reload.0, case.failures, "{name}: reload");
        assert_eq!(after_reload.1, case.loaded, "{name}: reload");
        assert_eq!(reloaded.failures(), [], "{name}: cleared by a reload");
    }
}

#[cfg(unix)]
/// `credentials_text` cut short, so it does not parse.
fn damaged(text: &str) -> String {
    text[..text.len() / 2].to_string()
}

#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn a_login_file_unreadable_at_start_is_the_cause_until_a_readable_one_is_reloaded() {
    type Repair<'a> = &'a dyn Fn(&Path);
    type Row<'a> = (
        &'a str,
        String,
        u32,
        Repair<'a>,
        (Vec<ModelLoadFailure>, Vec<&'a str>),
    );
    let extra = one_codex_model("credential = \"oauth://codex\"");
    let good = credentials_text(&[HEALTHY_LOGIN, ("codex", WITH_ID)], "tok-1");
    let only_codex = credentials_text(&[("codex", WITH_ID)], "tok-2");
    let no_login = credentials_text(&[], "tok-3");
    let loads = || (vec![], vec![HEALTHY, FAILED]);
    let still_fails = failure(FAILED, "codex-one", not_stored(None));
    let rows: [Row<'_>; 4] = [
        (
            "damaged, then repaired",
            damaged(&good),
            0o600,
            &|path| {
                write_private(path, &good);
            },
            loads(),
        ),
        (
            "damaged, then readable with no login",
            damaged(&good),
            0o600,
            &|path| {
                write_private(path, &no_login);
            },
            (vec![still_fails], vec![HEALTHY]),
        ),
        (
            "damaged, then moved aside for a new login",
            damaged(&good),
            0o600,
            &|path| {
                std::fs::rename(path, path.with_extension("old")).expect("move aside");
                write_private(path, &only_codex);
            },
            loads(),
        ),
        (
            "open permissions, then repaired",
            good.clone(),
            0o644,
            &|path| {
                set_mode(path, 0o600);
            },
            loads(),
        ),
    ];
    for (case, text, mode, repair, (failures, loaded)) in rows {
        // Arrange
        let rig = Rig::start(&extra, |path| {
            write_private(path, &text);
            set_mode(path, mode);
        })
        .await
        .expect(case);
        let expected = failure(FAILED, "codex-one", LoadFailureCause::LoginsUnreadable);
        assert_eq!(rig.failures(), [expected], "{case}");

        // Act
        repair(&rig.credentials());
        rig.reload_credentials().await;

        // Assert
        assert_eq!(rig.failures(), failures, "{case}");
        assert_eq!(rig.loaded(), loaded, "{case}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_token_refresh_does_not_rebuild_the_router_while_a_model_waits_on_a_login() {
    // Arrange
    let extra = one_codex_model("credential = \"oauth://codex\"");
    let logins = [HEALTHY_LOGIN, ("codex", None)];
    let rig = Rig::with_logins(&extra, &logins).await.expect("starts");
    let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Mint(
        "tok-refreshed".into(),
    )));
    let store = Arc::new(
        OAuthStore::open_with_scripted_refresh_for_tests(rig.credentials(), Arc::clone(&flow))
            .await
            .expect("open"),
    );
    let secrets: Arc<dyn SecretStore> = Arc::new((*store).clone());
    let reload = || async {
        quiet(handle_credentials_reload(
            &Some(store.clone()),
            &rig.config,
            secrets.clone(),
            &rig.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            ReadCause::FileEvent,
        ))
        .await;
    };
    let before = rig.swap.load_full();

    // Act: this process refreshes both logins, the waiting one included.
    for login in ["oauth://anthropic#a", "oauth://codex"] {
        let login = SecretRef::parse(login).expect("a ref");
        store.on_auth_failure(&login).await.expect("refreshed");
    }
    reload().await;

    // Assert
    assert_eq!(flow.post_count(), 2, "premise: both logins were refreshed");
    assert!(
        Arc::ptr_eq(&before, &rig.swap.load_full()),
        "own token refresh"
    );

    // Act: another process refreshes only the login of the loaded model.
    let mut file: Value =
        serde_json::from_str(&std::fs::read_to_string(rig.credentials()).expect("read"))
            .expect("json");
    file["providers"]["anthropic#a"]["access_token"] = json!("tok-elsewhere");
    write_private(&rig.credentials(), &file.to_string());
    reload().await;

    // Assert
    assert!(
        Arc::ptr_eq(&before, &rig.swap.load_full()),
        "a changed login no failed model waits on"
    );

    // Act: the waiting login changes.
    file["providers"]["codex"]["account"]["account_id"] = json!("acct-synthetic");
    write_private(&rig.credentials(), &file.to_string());
    reload().await;

    // Assert
    assert_eq!(rig.loaded(), [HEALTHY, FAILED], "control: it does rebuild");
}

#[tokio::test]
#[serial_test::serial]
async fn planted_paths_addresses_and_keys_stay_out_of_the_record_and_the_client_error() {
    const PLANTED: [&str; 4] = [
        "planted-folder",
        "planted-host",
        "sk-planted-key",
        "sk-planted-provider",
    ];
    let entry = |name: &str, credential: &str| {
        chat_entry(name, credential).replace("http://127.0.0.1:9", "https://planted-host.invalid")
    };
    let extra = entry("one", "file:///nonexistent/planted-folder/key")
        + &model("m-file", "one")
        + &entry("two", "env://sk-planted-key")
        + &model("m-env", "two")
        + &codex_entry(
            "three",
            "credential = \"oauth://codex#good\"\n\
             account_id_ref = \"sk-planted-provider\"",
        )
        + &model("m-login", "three");
    // Control: the config holds each planted text, and the log the path.
    assert!(PLANTED.iter().all(|planted| extra.contains(planted)));

    // Act
    let logins = [HEALTHY_LOGIN, ("codex#good", WITH_ID)];
    let (rig, lines) = routectl_testkit::capture_lines(Rig::with_logins(&extra, &logins)).await;
    let rig = rig.expect("starts");
    let mut shown = vec![format!("{:?}", rig.failures())];
    for name in ["m-file", "m-env", "m-login"] {
        for client in Client::ALL {
            let (_, body) = rig.send(client, name, false).await;
            assert!(body.to_string().contains("failed to load"), "{body}");
            shown.push(body.to_string());
        }
    }

    // Assert
    assert!(
        lines.iter().any(|line| line.contains(PLANTED[0])),
        "control: the log names the path"
    );
    let expected = [
        failure("m-env", "two", env_not_set(None)),
        failure("m-file", "one", LoadFailureCause::SecretFileUnreadable),
        failure("m-login", "three", LoadFailureCause::Other),
    ];
    assert_eq!(rig.failures(), expected);
    for text in shown {
        for planted in PLANTED {
            assert!(!text.contains(planted), "{planted}: {text}");
        }
    }
}

#[tokio::test]
#[serial_test::serial]
async fn an_alias_or_default_still_answers_for_a_failed_model() {
    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "id": "c1", "object": "chat.completion", "created": 1, "model": "gpt-5",
            "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })))
        .mount(&upstream)
        .await;
    let _key = ScopedEnv::set("ROUTECTL_LOAD_FAILURE_TEST_KEY", "test-key");
    let ok = chat_entry("up", "env://ROUTECTL_LOAD_FAILURE_TEST_KEY")
        .replace("http://127.0.0.1:9", &upstream.uri())
        + &model("m-ok", "up");
    for alias in [FAILED, "default"] {
        // Arrange
        let extra = one_codex_model("credential = \"oauth://codex\"")
            + &ok
            + &format!("[aliases]\n{alias} = \"m-ok\"\n");
        let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
            .await
            .expect(alias);

        // Act
        let (status, body) = rig.send(Client::Chat, FAILED, false).await;

        // Assert
        assert_eq!(status, StatusCode::OK, "{alias}: {body}");
        let recorded = failure(FAILED, "codex-one", not_stored(None));
        assert_eq!(rig.failures(), [recorded], "{alias}: still recorded");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn an_alias_to_a_failed_model_refuses_the_start_with_the_reason() {
    let own = "credential = \"oauth://codex\"";
    let explicit = "credential = \"oauth://codex\"\naccount_id_ref = \"oauth://codex#work\"";
    let stored = credentials_text(&[HEALTHY_LOGIN], "tok-1");
    let without_id = credentials_text(&[HEALTHY_LOGIN, ("codex", None)], "tok-1");
    let rows = [
        (
            "no account id",
            own,
            without_id.as_str(),
            "no ChatGPT account id is recorded for this seat of `oauth://codex`. \
             Run `routectl login codex` first, or set `account_id_ref` explicitly.",
        ),
        (
            "not stored",
            own,
            stored.as_str(),
            "the login `oauth://codex` is not stored. Run `routectl login codex` first.",
        ),
        (
            "labeled login not stored",
            "credential = \"oauth://codex#work\"",
            stored.as_str(),
            "the login `oauth://codex#work` is not stored. \
             Run `routectl login codex --label work` first.",
        ),
        (
            "account_id_ref names a login that is not stored",
            explicit,
            stored.as_str(),
            "the login `oauth://codex#work` is not stored. \
             Run `routectl login codex --label work` first, \
             or change `account_id_ref` to a login that is.",
        ),
        (
            "a label of two words",
            "credential = \"oauth://codex#my seat\"",
            stored.as_str(),
            "the login `oauth://codex` is not stored. \
             Run `routectl login codex --label` with that seat's label first.",
        ),
        (
            "a label that reads as an option",
            "credential = \"oauth://codex#-work\"",
            stored.as_str(),
            "the login `oauth://codex` is not stored. \
             Run `routectl login codex --label` with that seat's label first.",
        ),
        (
            "a damaged login file",
            own,
            "{\"providers\": {",
            "the file with the stored logins (credentials.json) could not be read: repair \
             credentials.json, then start routectl again; if you remove it instead, every stored \
             login is gone and each needs a new `routectl login`",
        ),
    ];
    for (case, lines, credentials, reason) in rows {
        // Arrange
        let extra = one_codex_model(lines) + &format!("[aliases]\nfast = \"{FAILED}\"\n");

        // Act
        let started = Rig::start(&extra, |path| write_private(path, credentials)).await;

        // Assert
        let Err(refused) = started else {
            panic!("{case}: the start must be refused");
        };
        assert_eq!(
            refused.to_string(),
            format!(
                "config: 1 model(s) failed to build AND are referenced by routes:\n  \
                 - {FAILED}: config: openai-responses provider `codex-one`: {reason}\n\
                 affected routes:\n  alias `fast` -> model `{FAILED}`"
            ),
            "{case}"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_reload_naming_an_unknown_login_provider_keeps_the_previous_config_serving() {
    // Arrange
    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "id": "c1", "object": "chat.completion", "created": 1, "model": "gpt-5",
            "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })))
        .mount(&upstream)
        .await;
    let _key = ScopedEnv::set("ROUTECTL_LOAD_FAILURE_TEST_KEY", "test-key");
    let good = chat_entry("up", "env://ROUTECTL_LOAD_FAILURE_TEST_KEY")
        .replace("http://127.0.0.1:9", &upstream.uri())
        + &model("m-ok", "up");
    let rows = [
        (
            "credential",
            one_codex_model("credential = \"oauth://stray-text#stray-label\""),
            "provider `codex-one`: the login provider named in `credential` is unknown",
        ),
        (
            "account_id_ref",
            one_codex_model(
                "credential = \"oauth://codex\"\naccount_id_ref = \"oauth://stray-text\"",
            ),
            "provider `codex-one`: the login provider named in `account_id_ref` is unknown",
        ),
        (
            "listener token",
            "[server.auth]\ntokens = [\"oauth://stray-text#stray-label\"]\n".to_string(),
            "[server.auth].tokens entry #1: the login provider it names is unknown",
        ),
    ];
    for (row, bad, reason) in rows {
        let rig = Rig::with_logins(&good, &[HEALTHY_LOGIN]).await.expect(row);
        let served = rig.swap.load_full();

        // Act
        let reloaded = rig.try_reload_config(&(good.clone() + &bad)).await;
        let (status, body) = rig.send(Client::Chat, "m-ok", false).await;

        // Assert: the loader runs on a blocking thread, so its line is
        // captured from a second read of the same file.
        let path = rig.dir.path().join("config.toml");
        let ((), log) = routectl_testkit::capture_lines(async {
            assert!(read_parse_validate_config(&path).is_err(), "{row}");
        })
        .await;
        assert!(
            matches!(reloaded, Err(ReloadFailure::ConfigLoadFailed)),
            "{row}: {reloaded:?}"
        );
        assert!(Arc::ptr_eq(&served, &rig.swap.load_full()), "{row}");
        assert_eq!(status, StatusCode::OK, "{row}: {body}");
        assert!(log.iter().any(|l| l.contains(reason)), "{row}: {log:#?}");
        assert!(!log.iter().any(|l| l.contains("stray")), "{row}: {log:#?}");
    }
}

#[path = "reload_load_failure_status_tests.rs"]
mod status;
