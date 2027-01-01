//! A reload that publishes a router in which a seat the live router held as a
//! placeholder is built readmits that seat at its commit point, whatever the
//! reload changed: the build mark lapses even when the seat's `[providers]`
//! entry and its stored credential are as they were. A placeholder whose token
//! routectl renewed itself asks for that rebuild once, however many reloads
//! follow.

use super::*;
use crate::server::router_build::test_build_options;
use crate::server::seat_driver::{RefreshJob, SeatJob as _, managed_seats, sweep};
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_router::runtime_state::UnusableCause;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

const KEY_ENV: &str = "ROUTECTL_PLACEHOLDER_LAPSE_TEST_KEY";

/// The unusable cause `router` reports on `state_key`.
fn unusable_cause(router: &Router, state_key: &str) -> Option<UnusableCause> {
    router
        .status_targets(Instant::now())
        .into_iter()
        .find(|target| target.state_key == state_key)
        .unwrap_or_else(|| panic!("no status target {state_key}"))
        .gate
        .credential_unusable
        .map(|mark| mark.cause)
}

/// The config reload rig: a config file, the secrets over one credentials
/// file, and the live router swap.
struct Rig {
    creds: PathBuf,
    cfg_path: PathBuf,
    oauth: Arc<routectl_auth::OAuthStore>,
    secrets: Arc<dyn SecretStore>,
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
    _usage_dir: tempfile::TempDir,
}

impl Rig {
    /// The rig over the composite store, with `seats` stored fresh.
    async fn new(dir: &Path, config_text: &str, seats: &[(&str, &str)]) -> Self {
        let creds = dir.join("routectl").join("credentials.json");
        write_pool_credentials(&creds, seats);
        let composite = CompositeStore::open_at(&creds)
            .await
            .expect("open composite store at temp creds path");
        let oauth = composite.oauth_store().expect("oauth arm present");
        Self::over(dir, config_text, creds, oauth, Arc::new(composite)).await
    }

    /// The rig over a store whose refreshes `flow` answers. The caller has written the
    /// credentials file.
    async fn scripted(dir: &Path, config_text: &str, flow: Arc<ScriptedRefreshFlow>) -> Self {
        let creds = dir.join("routectl").join("credentials.json");
        let oauth = Arc::new(
            routectl_auth::OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow)
                .await
                .expect("open the scripted credentials store"),
        );
        oauth.keep_running();
        let secrets: Arc<dyn SecretStore> = Arc::new(CompositeStore::with_oauth(
            MemoryStore::new(),
            (*oauth).clone(),
        ));
        Self::over(dir, config_text, creds, oauth, secrets).await
    }

    async fn over(
        dir: &Path,
        config_text: &str,
        creds: PathBuf,
        oauth: Arc<routectl_auth::OAuthStore>,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        let cfg_path = dir.join("config.toml");
        std::fs::write(&cfg_path, config_text).unwrap();
        let mut config = routectl_router::parse_config(config_text).expect("fixture parses");
        let usage_dir = isolate_usage_db(&mut config);
        let config = Arc::new(config);
        let router = build_router_from_config(config.clone(), secrets.clone())
            .await
            .expect("initial router build");
        Self {
            creds,
            cfg_path,
            oauth,
            secrets,
            config,
            swap: Arc::new(ArcSwap::from_pointee(router)),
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

    /// A SIGHUP with config.toml unchanged: a config reload, then, when it
    /// committed, a credentials reload.
    async fn sighup(&self) -> Result<(), ReloadFailure> {
        let (usage, writer) = build_usage_writer(&self.config);
        let outcome = self.reload_config(&usage).await;
        drop(usage);
        drain_usage_writer_strict(writer).await;
        if outcome.is_ok() {
            self.reload_credentials().await;
        }
        outcome.map(|_| ())
    }

    async fn reload_config(
        &self,
        usage: &routectl_usage::UsageHandle,
    ) -> Result<Option<Arc<Config>>, ReloadFailure> {
        Box::pin(handle_config_reload(
            Some(&self.cfg_path),
            &self.config,
            self.secrets.clone(),
            &self.swap,
            usage,
            &mut never_shutdown(),
        ))
        .await
    }

    /// Run the reload pipeline with its file watch, `during` beside it, until
    /// login a serves or 3 s have passed. Whether it serves.
    async fn is_a_back(&self, during: impl FnOnce()) -> bool {
        let (stop, stopped) = watch::channel(());
        let tasks = spawn_reload_pipeline(
            self.config.clone(),
            None,
            Some(self.oauth.clone()),
            self.secrets.clone(),
            self.swap.clone(),
            Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            routectl_usage::handle_with_closed_channel(),
            stopped,
            Arc::new(crate::handlers::status::DaemonMeta::new(
                "127.0.0.1:0".into(),
            )),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        during();
        let is_back = tokio::time::timeout(Duration::from_secs(3), async {
            while !self.seat("claude#seat_a").1 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let is_back = is_back.await.is_ok();
        stop.send(()).expect("tasks run");
        crate::server::reload_shutdown::await_reload_tasks(tasks).await;
        is_back
    }

    /// The seat's mark and whether it admits a client attempt, as the
    /// published router reports them.
    fn seat(&self, state_key: &str) -> (Option<UnusableCause>, bool) {
        let router = self.swap.load();
        (
            unusable_cause(&router, state_key),
            router.admit_for_credential_tests(state_key).is_some(),
        )
    }
}

/// Pool `the-pool` of OAuth seats `anthropic#a` and `anthropic#b` behind
/// model `claude`, plus direct model `glm` on an env key that alias `fast`
/// routes, so a rebuild without that key fails.
fn oauth_pool_config_text() -> String {
    let mut text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n"
    );
    for seat in ["a", "b"] {
        text.push_str(&format!(
            "[providers.seat_{seat}]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"oauth://anthropic#{seat}\"\nauth = \"bearer\"\n\n"
        ));
    }
    text.push_str(&format!(
        "[providers.compat]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1/v1\"\ncredential = \"env://{KEY_ENV}\"\nauth = \"bearer\"\n\n\
         [pools.the-pool]\nmembers = [\"seat_a\", \"seat_b\"]\n\n\
         [models.claude]\nprovider = \"the-pool\"\nupstream = \"claude-sonnet-4-6\"\n\n\
         [models.glm]\nprovider = \"compat\"\nupstream = \"glm-4.6\"\n\n\
         [aliases]\nfast = \"glm\"\n"
    ));
    text
}

/// Seat `a` is logged in while the env key is missing, so the credentials
/// reload loads its record but its rebuild fails and the live router keeps
/// seat `a` as a placeholder. The operator restores the key and sends SIGHUP:
/// config.toml and the credentials file are unchanged, so neither entry nor
/// record lift applies, and only the build readmits seat `a`.
#[tokio::test]
#[serial_test::serial]
async fn a_sighup_after_a_failed_credentials_rebuild_readmits_the_seat_it_builds() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let key = ScopedEnv::set(KEY_ENV, "test-key");
    let rig = Rig::new(
        dir.path(),
        &oauth_pool_config_text(),
        &[("anthropic#b", "tok-b")],
    )
    .await;
    assert_eq!(
        rig.seat("claude#seat_a"),
        (Some(UnusableCause::NotLoggedIn), false),
        "premise: seat a is a placeholder"
    );
    drop(key);
    write_pool_credentials(
        &rig.creds,
        &[("anthropic#a", "tok-a"), ("anthropic#b", "tok-b")],
    );
    let live = rig.swap.load_full();
    rig.reload_credentials().await;
    assert!(
        Arc::ptr_eq(&live, &rig.swap.load_full()),
        "premise: the credentials rebuild failed"
    );
    assert!(
        rig.swap.load().is_placeholder_account("anthropic#a"),
        "premise: seat a is still a placeholder"
    );
    let _key = ScopedEnv::set(KEY_ENV, "test-key");

    // Act
    let outcome = rig.sighup().await;

    // Assert
    assert_eq!(outcome, Ok(()));
    assert!(
        !rig.swap.load().is_placeholder_account("anthropic#a"),
        "the committed reload publishes the build of seat a"
    );
    assert_eq!(rig.seat("claude#seat_a"), (None, true));
    assert_eq!(
        rig.seat("claude#seat_b"),
        (None, true),
        "a seat built throughout is untouched"
    );
}

/// Pool `the-pool` of OAuth seats `seat_a` and `seat_b` behind model
/// `claude`, and nothing else, so a store holding only OAuth records serves
/// every credential the build reads.
fn pool_only_config_text() -> String {
    let mut text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n"
    );
    for seat in ["a", "b"] {
        text.push_str(&format!(
            "[providers.seat_{seat}]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"oauth://anthropic#{seat}\"\nauth = \"bearer\"\n\n"
        ));
    }
    text.push_str(
        "[pools.the-pool]\nmembers = [\"seat_a\", \"seat_b\"]\n\n\
         [models.claude]\nprovider = \"the-pool\"\nupstream = \"claude-sonnet-4-6\"\n",
    );
    text
}

/// Seat `a`'s stored access token has expired and its refresh fails in
/// transit at boot, so the build keeps it as a placeholder. The token
/// endpoint recovers, its refresh cooldown passes, and the operator sends SIGHUP with config.toml and the
/// stored record unchanged: no entry changed and no record changed, so only
/// the build, which now refreshes the record, readmits seat `a`.
#[tokio::test]
#[serial_test::serial]
async fn a_sighup_after_a_failed_boot_refresh_readmits_the_seat_it_builds() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let creds = dir.path().join("routectl").join("credentials.json");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    write_pool_credentials_at(&creds, &[("anthropic#b", "tok-b")], now);
    expire_seat_a(&creds, now);
    let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Transient));
    let rig = Rig::scripted(dir.path(), &pool_only_config_text(), Arc::clone(&flow)).await;
    rig.oauth.set_cooldown_clock_for_tests(now);
    assert_eq!(
        rig.seat("claude#seat_a"),
        (Some(UnusableCause::Unreadable), false),
        "premise: seat a is a placeholder"
    );
    assert!(
        flow.post_count() >= 1,
        "premise: the build tried to refresh seat a"
    );
    flow.set_script(ScriptedRefresh::Mint("tok-a-refreshed".into()));
    rig.oauth.set_cooldown_clock_for_tests(now + 3600);

    // Act
    let outcome = rig.sighup().await;

    // Assert
    assert_eq!(outcome, Ok(()));
    assert_eq!(rig.seat("claude#seat_a"), (None, true));
    assert_eq!(
        rig.seat("claude#seat_b"),
        (None, true),
        "a seat built throughout is untouched"
    );
}

/// Add seat `a` to the credentials file at `creds` with an access token that
/// expired an hour before `now`.
fn expire_seat_a(creds: &Path, now: u64) {
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(creds).expect("read creds")).expect("parse creds");
    doc["providers"]["anthropic#a"] = serde_json::json!({
        "access_token": "tok-a-expired",
        "refresh_token": "seeded-refresh-token",
        "token_type": "Bearer",
        "expires_at_unix": now - 3600,
        "scopes": ["user:inference"],
        "account": { "email": null, "account_id": null },
        "obtained_at_unix": now - 7200
    });
    std::fs::write(
        creds,
        serde_json::to_vec_pretty(&doc).expect("serialize creds"),
    )
    .expect("write creds");
}

/// Rewrite one stored login: a new access token, issued for an hour that ends
/// at `expires_at`.
fn rewrite_login(creds: &Path, seat: &str, token: &str, expires_at: u64) {
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(creds).expect("read creds")).expect("parse creds");
    doc["providers"][seat]["access_token"] = token.into();
    doc["providers"][seat]["expires_at_unix"] = expires_at.into();
    doc["providers"][seat]["obtained_at_unix"] = (expires_at - 3600).into();
    std::fs::write(creds, doc.to_string()).expect("write creds");
}

/// A rig that started while the token endpoint failed: seat `a`'s token has
/// expired and seat `a` is a placeholder, seat `b` is built.
struct OfflineStart {
    rig: Rig,
    flow: Arc<ScriptedRefreshFlow>,
    now: u64,
    /// The refresh-pause clock of [`Self::end_refresh_pauses`].
    clock: AtomicU64,
}

impl OfflineStart {
    async fn new(dir: &Path, config_text: &str, script: ScriptedRefresh) -> Self {
        Self::with_logins(dir, config_text, script, |_, _| {}).await
    }

    /// [`Self::new`], after `edit` changed the stored logins. It gets the
    /// file and the time now.
    async fn with_logins(
        dir: &Path,
        config_text: &str,
        script: ScriptedRefresh,
        edit: impl FnOnce(&Path, u64),
    ) -> Self {
        let creds = dir.join("routectl").join("credentials.json");
        let now = routectl_auth::oauth::unix_now();
        write_pool_credentials_at(&creds, &[("anthropic#b", "tok-b")], now);
        expire_seat_a(&creds, now);
        edit(&creds, now);
        let flow = Arc::new(ScriptedRefreshFlow::new(script));
        let rig = Rig::scripted(dir, config_text, Arc::clone(&flow)).await;
        assert_eq!(
            rig.seat("claude#seat_a"),
            (Some(UnusableCause::Unreadable), false),
            "premise: seat a is a placeholder"
        );
        let clock = AtomicU64::new(now + 10_000);
        Self {
            rig,
            flow,
            now,
            clock,
        }
    }

    /// The token endpoint works again and the background refresh renews
    /// `seat`, writing the credentials file itself.
    async fn renew(&self, label: &str) {
        self.flow
            .set_script(ScriptedRefresh::Mint(format!("tok-{label}-renewed")));
        self.rig.oauth.set_cooldown_clock_for_tests(self.now + 3600);
        let outcome = self
            .rig
            .oauth
            .refresh_if_due("anthropic", Some(label))
            .await;
        assert_eq!(
            outcome,
            routectl_auth::RefreshOutcome::Refreshed,
            "premise: the login is renewed"
        );
    }

    fn end_refresh_pauses(&self) {
        let now = self.clock.fetch_add(3600, Ordering::SeqCst);
        self.rig.oauth.set_cooldown_clock_for_tests(now);
    }

    fn job(&self) -> RefreshJob {
        RefreshJob::new(self.rig.oauth.clone())
    }

    /// The background refresh of one login, answered with `script`.
    async fn refresh_in_background(&self, account: &str, script: ScriptedRefresh) {
        self.end_refresh_pauses();
        self.flow.set_script(script);
        let router = self.rig.swap.load_full();
        let seat = managed_seats(&router.config)
            .into_iter()
            .find(|seat| seat.account == account)
            .expect("a managed login");
        let job = self.job();
        let generation = router.acquire_credential_generation(account);
        let outcome = job.run(&seat).await;
        job.apply(&router, &seat, generation, outcome);
    }

    /// One sweep of the background refresh over every login, then the reload
    /// its writes ask for.
    async fn sweep_and_reload(&self) {
        self.end_refresh_pauses();
        sweep(&self.job(), &self.rig.swap.load_full()).await;
        self.rig.reload_credentials().await;
    }

    /// How long before `at` the seat was marked, if it is.
    fn marked_before(&self, state_key: &str, at: Instant) -> Option<Duration> {
        let targets = self.rig.swap.load().status_targets(at);
        let seat = targets.into_iter().find(|t| t.state_key == state_key);
        let mark = seat.expect("a status target").gate.credential_unusable;
        mark.map(|mark| mark.since_elapsed)
    }

    /// Run a credentials reload, returning how many router builds it tried
    /// that failed.
    async fn failed_rebuilds_of_a_reload(&self) -> usize {
        let ((), events) =
            routectl_testkit::with_capture(Box::pin(self.rig.reload_credentials())).await;
        events
            .iter()
            .filter(|event| {
                event
                    .message
                    .contains("needed a router rebuild, but it failed")
            })
            .count()
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_renewed_placeholder_comes_back_whatever_life_its_new_token_has() {
    for (case, expires_in) in [
        ("an hour", Some(3600)),
        ("200 s", Some(200)),
        ("no stated life", None),
    ] {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let start = OfflineStart::new(
            dir.path(),
            &pool_only_config_text(),
            ScriptedRefresh::Transient,
        )
        .await;
        let renewed = ScriptedRefresh::MintPair {
            access: "tok-a-renewed".into(),
            refresh: "refresh-a-renewed".into(),
            expires_in,
        };
        let posts = start.flow.post_count();
        start.refresh_in_background("anthropic#a", renewed).await;

        // Act
        start.rig.reload_credentials().await;

        // Assert
        assert_eq!(start.rig.seat("claude#seat_a"), (None, true), "{case}");
        assert_eq!(start.flow.post_count() - posts, 1, "{case}: token calls");
    }
}

/// A placeholder has no provider: a check that finds its token renewed says
/// nothing the rebuild has not yet done.
#[tokio::test]
#[serial_test::serial]
async fn a_placeholder_keeps_its_expired_mark_until_the_rebuild_readmits_it() {
    // Arrange: a failed background refresh marks the placeholder expired,
    // then its token is renewed outside the background check.
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let start = OfflineStart::new(
        dir.path(),
        &pool_only_config_text(),
        ScriptedRefresh::Transient,
    )
    .await;
    start
        .refresh_in_background("anthropic#a", ScriptedRefresh::Transient)
        .await;
    start.end_refresh_pauses();
    start
        .flow
        .set_script(ScriptedRefresh::Mint("tok-a-renewed".into()));
    let renewed = start.rig.oauth.refresh_if_due("anthropic", Some("a")).await;
    assert_eq!(renewed, routectl_auth::RefreshOutcome::Refreshed, "premise");
    let posts = start.flow.post_count();

    // Act
    sweep(&start.job(), &start.rig.swap.load_full()).await;
    let before_the_rebuild = start.rig.seat("claude#seat_a");
    start.rig.reload_credentials().await;

    // Assert
    assert_eq!(before_the_rebuild, (Some(UnusableCause::Expired), false));
    assert_eq!(start.rig.seat("claude#seat_a"), (None, true));
    assert_eq!(start.flow.post_count(), posts, "premise: not due");
}

#[tokio::test]
#[serial_test::serial]
async fn a_renewed_placeholder_whose_rebuild_fails_is_tried_once_however_many_reloads_follow() {
    // The second row's sibling is due again at every reload: this rebuild
    // leaves it be.
    for (case, sibling_is_always_due) in [("sibling not due", false), ("sibling always due", true)]
    {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let key = ScopedEnv::set(KEY_ENV, "test-key");
        let start = OfflineStart::new(
            dir.path(),
            &oauth_pool_config_text(),
            ScriptedRefresh::Transient,
        )
        .await;
        drop(key);
        start.renew("a").await;
        let posts = start.flow.post_count();

        // Act
        let mut failed_rebuilds = 0;
        for reload in 0..4 {
            if sibling_is_always_due {
                let token = format!("tok-b-{reload}");
                rewrite_login(&start.rig.creds, "anthropic#b", &token, start.now + 60);
            }
            failed_rebuilds += start.failed_rebuilds_of_a_reload().await;
        }

        // Assert
        assert_eq!(failed_rebuilds, 1, "{case}");
        assert_eq!(start.flow.post_count(), posts, "{case}: no token call");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_placeholder_tried_in_vain_is_tried_again_once_its_changed_record_is_renewed() {
    // Arrange: the first try fails, then another process stores an expired
    // record for seat a, which cannot be refreshed either.
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let key = ScopedEnv::set(KEY_ENV, "test-key");
    let start = OfflineStart::new(
        dir.path(),
        &oauth_pool_config_text(),
        ScriptedRefresh::Transient,
    )
    .await;
    drop(key);
    start.renew("a").await;
    assert_eq!(start.failed_rebuilds_of_a_reload().await, 1, "premise");
    start.flow.set_script(ScriptedRefresh::Transient);
    rewrite_login(
        &start.rig.creds,
        "anthropic#a",
        "tok-a-other",
        start.now - 60,
    );
    assert_eq!(
        start.failed_rebuilds_of_a_reload().await,
        1,
        "premise: a changed record is tried whatever its token"
    );
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    start
        .rig
        .oauth
        .set_cooldown_clock_for_tests(start.now + 7200);
    start
        .flow
        .set_script(ScriptedRefresh::Mint("tok-a-2".into()));
    let renewed = start.rig.oauth.refresh_if_due("anthropic", Some("a")).await;
    assert_eq!(renewed, routectl_auth::RefreshOutcome::Refreshed, "premise");

    // Act
    start.rig.reload_credentials().await;

    // Assert
    assert_eq!(start.rig.seat("claude#seat_a"), (None, true));
}

/// Login b was refused for good and is signed in again. Its fresh attempt does
/// not wait for a rebuild that only the renewed login a asks for.
#[tokio::test]
#[serial_test::serial]
async fn a_new_sign_in_serves_at_once_whatever_becomes_of_a_renewed_logins_rebuild() {
    let out: Seat = (Some(UnusableCause::Unreadable), false);
    let in_service: Seat = (None, true);
    let rows = [
        ("login a not renewed", false, false, 0, [out, out]),
        (
            "login a renewed, the rebuild fails",
            true,
            false,
            1,
            [out, in_service],
        ),
        (
            "login a renewed, the rebuild works",
            true,
            true,
            0,
            [in_service, in_service],
        ),
    ];
    let mut mismatches = Vec::new();
    for (case, is_a_renewed, is_key_kept, failed_rebuilds, login_a) in rows {
        // Arrange: an attempt on login b is out when its login is refused.
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let key = ScopedEnv::set(KEY_ENV, "test-key");
        let start = OfflineStart::new(
            dir.path(),
            &oauth_pool_config_text(),
            ScriptedRefresh::Transient,
        )
        .await;
        let before = start.rig.swap.load_full();
        let generation = before
            .admit_for_credential_tests("claude#seat_b")
            .expect("premise: login b serves");
        assert!(
            before.mark_credential_unusable_for_tests("claude#seat_b", UnusableCause::Revoked),
            "{case}: premise"
        );
        if is_a_renewed {
            start.renew("a").await;
        }
        let expires_at = start.now + 3600;
        rewrite_login(&start.rig.creds, "anthropic#b", "tok-b-new", expires_at);
        let key = is_key_kept.then_some(key);
        let calls = start.flow.post_count();
        let seats = || ["claude#seat_a", "claude#seat_b"].map(|seat| start.rig.seat(seat));

        // Act
        let failed = start.failed_rebuilds_of_a_reload().await;
        before.mark_credential_unusable("anthropic#b", UnusableCause::Revoked, Some(generation));
        let after_the_reload = seats();
        let router = start.rig.swap.load_full();
        let generations = router.credential_generation_for_tests("claude#seat_b") - generation;
        let calls = start.flow.post_count() - calls;
        drop(key);
        let _key = ScopedEnv::set(KEY_ENV, "test-key");
        let repaired = start.rig.sighup().await;
        let after_the_repair = seats();

        // Assert
        assert_eq!(repaired, Ok(()), "{case}");
        let found = (
            failed,
            generations,
            calls,
            after_the_reload,
            after_the_repair,
        );
        let expected = (
            failed_rebuilds,
            1,
            0,
            [login_a[0], in_service],
            [login_a[1], in_service],
        );
        if found != expected {
            mismatches.push(format!("{case}: {found:?}, expected {expected:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// Refuses a build's read of one login, whatever the store holds for it.
struct RefusesOneLogin {
    store: Arc<dyn SecretStore>,
    refused: routectl_auth::SecretRef,
}

#[async_trait::async_trait]
impl SecretStore for RefusesOneLogin {
    async fn get(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<String> {
        self.store.get(r).await
    }
    async fn set(&self, r: &routectl_auth::SecretRef, v: &str) -> routectl_core::Result<()> {
        self.store.set(r, v).await
    }
    async fn delete(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<()> {
        self.store.delete(r).await
    }
    async fn probe_credential(
        &self,
        r: &routectl_auth::SecretRef,
    ) -> Result<(), routectl_auth::CredentialProbeFailure> {
        if *r == self.refused {
            return Err(routectl_auth::CredentialProbeFailure::Unreadable);
        }
        self.store.probe_credential(r).await
    }
}

/// The reload and the build it asks for each read the login. The double
/// stands for a login that changes between the two reads: its token falls due
/// and cannot be renewed at the build, and is usable again by the next reload.
#[tokio::test]
#[serial_test::serial]
async fn a_login_that_stays_a_placeholder_with_a_usable_token_rebuilds_the_router_once() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let mut start = OfflineStart::new(
        dir.path(),
        &pool_only_config_text(),
        ScriptedRefresh::Transient,
    )
    .await;
    start.renew("a").await;
    start.rig.secrets = Arc::new(RefusesOneLogin {
        store: start.rig.secrets.clone(),
        refused: routectl_auth::SecretRef::parse("oauth://anthropic#a").expect("a login ref"),
    });

    // Act
    let mut published = Vec::new();
    let mut live = start.rig.swap.load_full();
    for _ in 0..4 {
        start.rig.reload_credentials().await;
        let next = start.rig.swap.load_full();
        published.push(!Arc::ptr_eq(&live, &next));
        live = next;
    }

    // Assert
    assert!(live.is_placeholder_account("anthropic#a"));
    assert!(
        matches!(
            start.rig.oauth.peek_access_token("anthropic#a").await,
            routectl_auth::PeekedAccessToken::Ready(_)
        ),
        "premise: the stored token is usable"
    );
    assert_eq!(published, [true, false, false, false]);
}

/// A store in which login a comes due just before a build reads it.
struct FallsDueBeforeTheBuild {
    creds: PathBuf,
    oauth: Arc<routectl_auth::OAuthStore>,
}

#[async_trait::async_trait]
impl SecretStore for FallsDueBeforeTheBuild {
    async fn get(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<String> {
        self.oauth.get(r).await
    }
    async fn set(&self, r: &routectl_auth::SecretRef, v: &str) -> routectl_core::Result<()> {
        self.oauth.set(r, v).await
    }
    async fn delete(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<()> {
        self.oauth.delete(r).await
    }
    async fn probe_credential(
        &self,
        r: &routectl_auth::SecretRef,
    ) -> Result<(), routectl_auth::CredentialProbeFailure> {
        let four_minutes_left = routectl_auth::oauth::unix_now() + 240;
        rewrite_login(
            &self.creds,
            "anthropic#a",
            "tok-a-renewed",
            four_minutes_left,
        );
        self.oauth.reload_from_disk().await.expect("reload");
        self.oauth.probe_credential(r).await
    }
}

/// The reload finds the renewed token usable and asks for the build, which
/// finds it due while the token endpoint fails again.
#[tokio::test]
#[serial_test::serial]
async fn a_placeholder_whose_token_comes_due_before_the_build_comes_back_with_it() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let failing = ScriptedRefresh::TokenEndpoint(503);
    let mut start = OfflineStart::new(dir.path(), &pool_only_config_text(), failing.clone()).await;
    start.renew("a").await;
    start.flow.set_script(failing);
    start.rig.secrets = Arc::new(FallsDueBeforeTheBuild {
        creds: start.rig.creds.clone(),
        oauth: start.rig.oauth.clone(),
    });
    let calls = start.flow.post_count();

    // Act
    start.rig.reload_credentials().await;

    // Assert
    assert_eq!(start.rig.seat("claude#seat_a"), (None, true));
    assert_eq!(start.flow.post_count() - calls, 1, "premise: it was due");
    let login = routectl_auth::SecretRef::parse("oauth://anthropic#a").expect("a login ref");
    let token = start.rig.oauth.get(&login).await;
    assert_eq!(token.ok().as_deref(), Some("tok-a-renewed"));
}

/// What builds a router while the renewed login cannot be saved.
#[derive(Clone, Copy, Debug)]
enum Builds {
    Start,
    Reload,
}

/// Notes how often the lock of `creds` had been tried when the first attempt
/// to save ended. The store logs that before it begins the second one.
struct FirstAttempt {
    creds: PathBuf,
    tries: Arc<OnceLock<u32>>,
}

impl<S: tracing::Subscriber> Layer<S> for FirstAttempt {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                let has_ended =
                    format!("{value:?}").starts_with("renewed login is waiting to be saved");
                if field.name() == "message" && has_ended {
                    let tries = routectl_auth::oauth::testing::held_lock::attempts(&self.creds);
                    let _ = self.tries.set(tries);
                }
            },
        );
    }
}

/// Another process keeps the credentials file locked for longer than two
/// attempts to save. The build gives the login up after one, and the reload
/// that follows the save brings it back.
#[tokio::test]
#[serial_test::serial]
async fn a_build_waits_one_attempt_for_a_login_that_cannot_be_saved() {
    const ATTEMPT: Duration = Duration::from_millis(200);
    /// The most tries one [`ATTEMPT`] has time for: one at its start and one
    /// after each pause. A pause lasts 20 ms or what is left of the attempt,
    /// so ten of them use up its 200 ms, and the try after the tenth is the
    /// last. A slow machine makes it fewer.
    const TRIES: u32 = 1 + 200 / 20;
    /// A build that waited for an attempt of this length would never end.
    const ENDLESS: Duration = Duration::from_hours(1);
    /// How long a build that hangs goes on.
    const HANG: Duration = Duration::from_mins(1);
    for builds in [Builds::Start, Builds::Reload] {
        for (left, next_attempts) in [(0, ATTEMPT), (0, ENDLESS), (8, ATTEMPT), (8, ENDLESS)] {
            // Arrange
            let case = format!("{builds:?}, {left} s left, then {next_attempts:?}");
            let dir = tempfile::tempdir().unwrap();
            let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
            let creds = dir.path().join("routectl").join("credentials.json");
            let now = routectl_auth::oauth::unix_now();
            let logins = [("anthropic#a", "tok-a"), ("anthropic#b", "tok-b")];
            write_pool_credentials_at(&creds, &logins, now);
            let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Mint(
                "tok-a-renewed".into(),
            )));
            let oauth = Arc::new(
                routectl_auth::OAuthStore::open_with_scripted_refresh_for_tests(
                    &creds,
                    flow.clone(),
                )
                .await
                .expect("open the scripted store"),
            );
            oauth.keep_running();
            oauth.set_lock_wait_for_tests(ATTEMPT);
            let lock = std::fs::File::create(creds.with_file_name("credentials.json.lock"))
                .expect("the lock file");
            let rig = |oauth: &Arc<routectl_auth::OAuthStore>| {
                let secrets: Arc<dyn SecretStore> = oauth.clone();
                let text = pool_only_config_text();
                let (creds, oauth, dir) = (creds.clone(), oauth.clone(), dir.path());
                async move { Rig::over(dir, &text, creds, oauth, secrets).await }
            };
            // Counted from here, so the setup before it uses up none of it.
            let expires_soon = || {
                let expires_at = routectl_auth::oauth::unix_now() + left;
                rewrite_login(&creds, "anthropic#a", "tok-a", expires_at);
            };
            let tries = Arc::new(OnceLock::new());
            let first_attempt = FirstAttempt {
                creds: creds.clone(),
                tries: tries.clone(),
            };
            // A capture first, so that no other test can turn the line off.
            routectl_testkit::capture_events(|| {});
            let _log = tracing::subscriber::set_default(
                tracing_subscriber::registry().with(first_attempt),
            );
            // The runtime has one thread, and the token call and the start of
            // the first attempt are one step on it.
            let after_the_first_attempt_began = async {
                while flow.post_count() == 0 {
                    tokio::task::yield_now().await;
                }
                oauth.set_lock_wait_for_tests(next_attempts);
            };

            // Act
            let rig = match builds {
                Builds::Start => {
                    expires_soon();
                    oauth.reload_from_disk().await.expect("reload");
                    lock.lock().expect("lock");
                    let build =
                        async { tokio::join!(rig(&oauth), after_the_first_attempt_began).0 };
                    let built = tokio::time::timeout(HANG, build).await;
                    built.unwrap_or_else(|_| panic!("{case}: the start goes on"))
                }
                Builds::Reload => {
                    let rig = rig(&oauth).await;
                    expires_soon();
                    store_codex_login(&creds, "codex#new", now, None);
                    lock.lock().expect("lock");
                    let reload = async {
                        tokio::join!(rig.reload_credentials(), after_the_first_attempt_began)
                    };
                    let reloaded = tokio::time::timeout(HANG, reload).await;
                    assert!(reloaded.is_ok(), "{case}: the reload goes on");
                    rig
                }
            };
            let without_it = rig.seat("claude#seat_a");
            tokio::time::sleep(ATTEMPT * 2).await;
            drop(lock);
            let login = routectl_auth::SecretRef::parse("oauth://anthropic#a").expect("a ref");
            let request = routectl_auth::oauth::token_scope::per_request(oauth.get(&login));
            let renewed = request.await;
            rig.reload_credentials().await;

            // Assert
            let tries = tries.get().copied();
            assert!(
                tries.is_some_and(|tries| (1..=TRIES).contains(&tries)),
                "{case}: the first attempt made {tries:?} tries"
            );
            assert_eq!(
                without_it,
                (Some(UnusableCause::Unreadable), false),
                "{case}"
            );
            assert_eq!(renewed.ok().as_deref(), Some("tok-a-renewed"), "{case}");
            assert_eq!(rig.seat("claude#seat_a"), (None, true), "{case}");
            assert_eq!(flow.post_count(), 1, "{case}");
        }
    }
}

/// Mints for the refresh token of login a and fails for every other one.
#[derive(Debug, Default)]
struct RenewsOnlyA {
    calls: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl routectl_auth::oauth::testing::TokenEndpoint for RenewsOnlyA {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        self.calls.lock().unwrap().push(refresh_token.into());
        if refresh_token == "rt-a" {
            ScriptedRefresh::Mint("tok-a-renewed".into())
        } else {
            ScriptedRefresh::TokenEndpoint(503)
        }
    }
}

/// A start whose build met login a expired and the credentials file locked.
struct LockedStart {
    rig: Rig,
    endpoint: Arc<RenewsOnlyA>,
    lock: Option<std::fs::File>,
    _dir: tempfile::TempDir,
    _xdg: ScopedEnv,
}

impl LockedStart {
    /// Login b has `left_b` seconds to go. `release_after` lets go of the
    /// file during the build.
    async fn new(left_b: u64, release_after: Option<Duration>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let creds = dir.path().join("routectl").join("credentials.json");
        let now = routectl_auth::oauth::unix_now();
        let logins = [("anthropic#a", "tok-a"), ("anthropic#b", "tok-b")];
        write_pool_credentials_at(&creds, &logins, now);
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&creds).unwrap()).unwrap();
        for (seat, refresh, expires_at) in [
            ("anthropic#a", "rt-a", now - 60),
            ("anthropic#b", "rt-b", now + left_b),
        ] {
            let login = &mut doc["providers"][seat];
            login["refresh_token"] = refresh.into();
            login["expires_at_unix"] = expires_at.into();
            login["obtained_at_unix"] = (expires_at - 3600).into();
        }
        std::fs::write(&creds, doc.to_string()).unwrap();
        let endpoint = Arc::new(RenewsOnlyA::default());
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        let oauth = Arc::new(
            routectl_auth::OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow)
                .await
                .expect("open the scripted store"),
        );
        oauth.keep_running();
        oauth.set_cooldown_clock_for_tests(1_000);
        oauth.set_lock_wait_for_tests(Duration::from_millis(300));
        let lock = std::fs::File::create(creds.with_file_name("credentials.json.lock"))
            .expect("the lock file");
        lock.lock().expect("lock");
        let mut lock = Some(lock);
        if let Some(after) = release_after {
            let lock = lock.take();
            std::thread::spawn(move || {
                std::thread::sleep(after);
                drop(lock);
            });
        }
        let secrets: Arc<dyn SecretStore> = oauth.clone();
        let rig = Rig::over(dir.path(), &pool_only_config_text(), creds, oauth, secrets).await;
        Self {
            rig,
            endpoint,
            lock,
            _dir: dir,
            _xdg: xdg,
        }
    }

    async fn until_saved(&self) {
        let is_saved = || async {
            let logins = self.rig.oauth.list().await;
            let mut tokens = logins.iter().map(|(_, login)| login.access_token.expose());
            tokens.any(|token| token == "tok-a-renewed")
        };
        let saved = async {
            while !is_saved().await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let saved = tokio::time::timeout(Duration::from_secs(20), saved).await;
        saved.expect("login a is saved");
    }

    async fn is_a_back(&self, during: impl FnOnce()) -> bool {
        self.rig.is_a_back(during).await
    }

    fn calls_for(&self, refresh_token: &str) -> usize {
        let calls = self.endpoint.calls.lock().unwrap();
        calls.iter().filter(|call| *call == refresh_token).count()
    }
}

/// Login b cannot be renewed and is in its pause, with four minutes left on its
/// token, when the start brings login a back. That ends no pause: login b is
/// served with its stored token and makes no further call. The next reload
/// finds nothing left to do.
#[tokio::test]
#[serial_test::serial]
async fn a_start_that_brings_a_login_back_leaves_the_pause_of_another_one() {
    // Arrange
    let start = LockedStart::new(240, Some(Duration::from_millis(500))).await;
    start.until_saved().await;
    assert_eq!(start.calls_for("rt-b"), 1, "premise: the build asked");

    // Act
    let (is_back, events) = routectl_testkit::with_capture(start.is_a_back(|| {})).await;
    let login_b = routectl_auth::SecretRef::parse("oauth://anthropic#b").expect("a login ref");
    let token_b = start.rig.oauth.get(&login_b).await;
    let live = start.rig.swap.load_full();
    start.rig.reload_credentials().await;

    // Assert
    assert!(is_back);
    assert_eq!(token_b.ok().as_deref(), Some("tok-b"));
    assert_eq!([start.calls_for("rt-a"), start.calls_for("rt-b")], [1, 1]);
    let logged = |text: &str| events.iter().filter(|e| e.message.contains(text)).count();
    assert_eq!(logged("rebuilt the router"), 1, "{events:?}");
    assert_eq!(logged("reloaded from disk"), 0, "{events:?}");
    assert!(Arc::ptr_eq(&live, &start.rig.swap.load_full()));
}

/// Neither a file event nor a `SIGHUP` keeps the logins of a missing file.
#[tokio::test]
#[serial_test::serial]
async fn a_reload_asked_for_while_the_file_is_missing_drops_its_logins() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let logins = [("anthropic#a", "tok-a"), ("anthropic#b", "tok-b")];
    let rig = Rig::new(dir.path(), &pool_only_config_text(), &logins).await;
    std::fs::remove_file(&rig.creds).unwrap();

    // Act
    rig.reload_credentials().await;

    // Assert
    assert!(rig.oauth.credential_keys().await.is_empty());
    let out = (Some(UnusableCause::NotLoggedIn), false);
    assert_eq!(rig.seat("claude#seat_a"), out);
}

/// The build of a start gave login a up while the file was locked. Its save
/// lands before the file watch is set up, or right after.
#[tokio::test]
#[serial_test::serial]
async fn a_login_saved_after_the_build_of_a_start_comes_back_without_a_restart() {
    for is_saved_before_the_watch in [true, false] {
        // Arrange
        let mut start = LockedStart::new(3600, None).await;
        assert!(!start.rig.seat("claude#seat_a").1, "premise: given up");
        let mut lock = start.lock.take();
        if is_saved_before_the_watch {
            drop(lock.take());
            start.until_saved().await;
        }

        // Act
        let is_back = start.is_a_back(|| drop(lock)).await;

        // Assert
        assert!(
            is_back,
            "saved before the watch: {is_saved_before_the_watch}"
        );
        assert_eq!(start.calls_for("rt-a"), 1);
    }
}

/// The store read the file when it was opened, so it knows its logins without
/// it.
#[tokio::test]
#[serial_test::serial]
async fn a_start_brings_a_renewed_login_back_although_the_file_is_missing() {
    // Arrange
    let start = LockedStart::new(3600, Some(Duration::from_millis(500))).await;
    assert!(!start.rig.seat("claude#seat_a").1, "premise: given up");
    start.until_saved().await;
    std::fs::remove_file(&start.rig.creds).expect("remove the credentials file");

    // Act
    let is_back = start.is_a_back(|| {}).await;

    // Assert
    assert!(is_back);
    assert_eq!(start.calls_for("rt-a"), 1);
}

/// The login is stored in memory, whatever has become of its file since.
#[tokio::test]
#[serial_test::serial]
async fn a_start_brings_a_renewed_login_back_although_the_file_cannot_be_read() {
    use crate::commands::doctor::UnreadableFile;
    use routectl_auth::UnreadableLogins;

    type Spoil = fn(&Path);
    let rows: Vec<(UnreadableLogins, Spoil)> = vec![
        (UnreadableLogins::Damaged, |creds| {
            std::fs::write(creds, "{").expect("damage the credentials file");
        }),
        #[cfg(unix)]
        (UnreadableLogins::NotPermitted, |creds| {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(creds, mode).expect("chmod");
        }),
    ];
    let mut stays_out = Vec::new();
    for (cause, spoil) in rows {
        // Arrange
        let start = LockedStart::new(3600, Some(Duration::from_millis(500))).await;
        assert!(!start.rig.seat("claude#seat_a").1, "premise: given up");
        start.until_saved().await;
        spoil(&start.rig.creds);

        // Act
        let (is_back, events) = routectl_testkit::with_capture(start.is_a_back(|| {})).await;
        let login_a = routectl_auth::SecretRef::parse("oauth://anthropic#a").expect("a ref");
        let token_a = start.rig.oauth.get(&login_a).await;

        // Assert
        if !is_back {
            stays_out.push(cause);
            continue;
        }
        assert_eq!(token_a.ok().as_deref(), Some("tok-a-renewed"), "{cause:?}");
        assert_eq!(start.rig.seat("claude#seat_a"), (None, true), "{cause:?}");
        assert_eq!(start.rig.seat("claude#seat_b"), (None, true), "{cause:?}");
        assert_eq!([start.calls_for("rt-a"), start.calls_for("rt-b")], [1, 0]);
        let warnings: Vec<_> = events
            .iter()
            .filter(|e| e.level == tracing::Level::WARN && e.message.contains("credentials"))
            .map(|e| e.message.as_str())
            .collect();
        let failed = "credentials reload failed; keeping previous in-memory cache";
        assert_eq!(warnings, [failed], "{cause:?}");
        let reloaded = events.iter().any(|e| e.message.contains("from disk"));
        assert!(!reloaded, "{cause:?}: {events:?}");
        let file = UnreadableFile {
            cause: start.rig.oauth.unreadable_logins().expect("a failed read"),
            was_read_before: start.rig.oauth.has_read_its_file(),
        };
        assert_eq!(file.cause, cause);
        assert_eq!(file.advice(), cause.advice(), "{cause:?}: names no restart");
    }
    assert_eq!(stays_out, []);
}

/// A start with nothing to bring back says nothing and makes no token call.
#[tokio::test]
#[serial_test::serial]
async fn a_start_without_a_login_to_bring_back_logs_no_reload() {
    for is_held in [true, false] {
        // Arrange: login a stays out, or the build had it renewed.
        let release = (!is_held).then_some(Duration::from_millis(50));
        let start = LockedStart::new(3600, release).await;
        assert_eq!(start.rig.seat("claude#seat_a").1, !is_held, "premise");

        // Act
        let (is_back, events) = routectl_testkit::with_capture(start.is_a_back(|| {})).await;

        // Assert
        assert_eq!(is_back, !is_held);
        assert_eq!(start.calls_for("rt-a"), 1);
        let reloads = events
            .iter()
            .filter(|event| event.message.contains("credentials reload"))
            .count();
        assert_eq!(reloads, 0, "{events:?}");
    }
}

/// The reload here is the one the renewal of seat `b`, which was built,
/// triggers.
#[tokio::test]
#[serial_test::serial]
async fn a_routine_renewal_rebuilds_nothing_beside_a_placeholder_without_a_usable_token() {
    for (case, script, is_stored, cause) in [
        (
            "endpoint still failing",
            ScriptedRefresh::Transient,
            true,
            UnusableCause::Unreadable,
        ),
        (
            "refused for good",
            ScriptedRefresh::RefreshExpired,
            true,
            UnusableCause::Unreadable,
        ),
        (
            "not logged in",
            ScriptedRefresh::Transient,
            false,
            UnusableCause::NotLoggedIn,
        ),
    ] {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let start = OfflineStart::new(dir.path(), &pool_only_config_text(), script).await;
        if !is_stored {
            write_pool_credentials_at(&start.rig.creds, &[("anthropic#b", "tok-b")], start.now);
            start.rig.reload_credentials().await;
        }
        let live = start.rig.swap.load_full();
        rewrite_login(&start.rig.creds, "anthropic#b", "tok-b-due", start.now + 60);
        start.rig.reload_credentials().await;
        start.renew("b").await;

        // Act
        start.rig.reload_credentials().await;

        // Assert
        assert!(Arc::ptr_eq(&live, &start.rig.swap.load_full()), "{case}");
        assert_eq!(
            start.rig.seat("claude#seat_a"),
            (Some(cause), false),
            "{case}"
        );
        assert_eq!(start.rig.seat("claude#seat_b"), (None, true), "{case}");
    }
}

/// How login b, the renewed login's pool sibling, stood before the reload.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginB {
    /// Expired at the start, so a placeholder.
    Out,
    /// In service, with 200 s left on its token.
    Serving,
}

type Seat = (Option<UnusableCause>, bool);

/// Login b's seat and token calls right after the reload that readmits login
/// a, and after three background sweeps more.
#[tokio::test]
#[serial_test::serial]
async fn readmitting_a_renewed_login_leaves_its_sibling_and_its_token_calls_alone() {
    let refused: Seat = (Some(UnusableCause::Revoked), false);
    let failing: Seat = (Some(UnusableCause::Expired), false);
    let in_service: Seat = (None, true);
    let rows = [
        (
            "refused for good before",
            LoginB::Out,
            ScriptedRefresh::RefreshExpired,
            [(refused, 0), (refused, 0)],
        ),
        (
            "still failing",
            LoginB::Out,
            ScriptedRefresh::Transient,
            [(failing, 0), (failing, 3)],
        ),
        (
            "serving, then refused for good",
            LoginB::Serving,
            ScriptedRefresh::RefreshExpired,
            [(in_service, 0), (refused, 1)],
        ),
        (
            "serving, then failing",
            LoginB::Serving,
            ScriptedRefresh::TokenEndpoint(503),
            [(in_service, 0), (in_service, 3)],
        ),
    ];
    let mut mismatches = Vec::new();
    for (case, login_b, script, expected) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let start = OfflineStart::with_logins(
            dir.path(),
            &pool_only_config_text(),
            ScriptedRefresh::Transient,
            |creds, now| {
                if login_b == LoginB::Out {
                    rewrite_login(creds, "anthropic#b", "tok-b-expired", now - 60);
                }
            },
        )
        .await;
        match login_b {
            LoginB::Out => {
                start
                    .refresh_in_background("anthropic#b", script.clone())
                    .await;
            }
            LoginB::Serving => {
                let expires_at = start.now + 200;
                rewrite_login(&start.rig.creds, "anthropic#b", "tok-b-due", expires_at);
                start.rig.reload_credentials().await;
            }
        }
        let renewed = ScriptedRefresh::Mint("tok-a-renewed".into());
        start.refresh_in_background("anthropic#a", renewed).await;
        start.flow.set_script(script);
        let at = Instant::now();
        let marked_before = start.marked_before("claude#seat_b", at);
        let posts = start.flow.post_count();
        let login_b_now = || {
            let calls = start.flow.post_count() - posts;
            (start.rig.seat("claude#seat_b"), calls)
        };

        // Act
        start.rig.reload_credentials().await;
        let after_the_reload = login_b_now();
        let marked_after = start.marked_before("claude#seat_b", at);
        for _ in 0..3 {
            start.sweep_and_reload().await;
        }

        // Assert
        let seat_a = start.rig.seat("claude#seat_a");
        let login_b = [after_the_reload, login_b_now()];
        let is_mark_kept = marked_after == marked_before;
        if (seat_a, login_b, is_mark_kept) != (in_service, expected, true) {
            mismatches.push(format!(
                "{case}: login a {seat_a:?}, login b {login_b:?}, mark kept {is_mark_kept}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// Each reload below also finds login a renewed. What else changed asks for a
/// rebuild that reads every login, which brings the expired login b back.
#[tokio::test]
#[serial_test::serial]
async fn a_rebuild_something_else_asked_for_reads_every_login_beside_a_renewed_one() {
    type Change = fn(&Path, u64);
    let rows: [(&str, Change); 3] = [
        ("a login is added", |creds, now| {
            store_codex_login(creds, "codex#new", now, None);
        }),
        ("login b's record changes", |creds, now| {
            rewrite_login(creds, "anthropic#b", "tok-b-other", now - 30);
        }),
        ("a model that failed to load waits on it", |creds, now| {
            store_codex_login(creds, "codex", now, Some("acct-synthetic"));
        }),
    ];
    let text = pool_only_config_text()
        + "\n[providers.codex-one]\nformat = \"openai-responses\"\n\
           base_url = \"https://chatgpt.com/backend-api/codex\"\n\
           credential = \"oauth://codex\"\nauth = \"bearer\"\n\n\
           [models.failed]\nprovider = \"codex-one\"\nupstream = \"gpt-5\"\n";
    for (case, change) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let options = routectl_router::BuildOptions::new()
            .with_mint_installation_id(false)
            .with_persist_cookie_jar(false);
        let seat_b = Box::pin(test_build_options::OPTIONS.scope(options, async {
            let start = OfflineStart::with_logins(
                dir.path(),
                &text,
                ScriptedRefresh::Transient,
                |creds, now| {
                    rewrite_login(creds, "anthropic#b", "tok-b-expired", now - 60);
                    store_codex_login(creds, "codex", now, None);
                },
            )
            .await;
            assert_eq!(start.rig.swap.load().load_failures().len(), 1, "{case}");
            let minting = ScriptedRefresh::Mint("tok-renewed".into());
            start.refresh_in_background("anthropic#a", minting).await;
            change(&start.rig.creds, start.now);

            // Act
            start.rig.reload_credentials().await;
            start.rig.seat("claude#seat_b")
        }))
        .await;

        // Assert
        assert_eq!(seat_b, (None, true), "{case}");
    }
}

/// Store a login of the codex provider, far from expiry.
fn store_codex_login(creds: &Path, seat: &str, now: u64, account_id: Option<&str>) {
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(creds).expect("read creds")).expect("parse creds");
    let mut login = doc["providers"]["anthropic#b"].clone();
    login["expires_at_unix"] = (now + 7200).into();
    login["account"]["account_id"] = account_id.into();
    doc["providers"][seat] = login;
    std::fs::write(creds, doc.to_string()).expect("write creds");
}

#[tokio::test]
#[serial_test::serial]
async fn a_revoked_login_stays_out_whatever_its_token_until_a_new_record_or_a_config_reload() {
    for has_new_record in [true, false] {
        // Arrange: login a is renewed, then refused before the reload runs.
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let start = OfflineStart::new(
            dir.path(),
            &pool_only_config_text(),
            ScriptedRefresh::Transient,
        )
        .await;
        start.renew("a").await;
        let live = start.rig.swap.load_full();
        live.mark_credential_unusable("anthropic#a", UnusableCause::Revoked, None);

        // Act
        start.rig.reload_credentials().await;
        let is_rebuilt = !Arc::ptr_eq(&live, &start.rig.swap.load_full());
        let refused = start.rig.seat("claude#seat_a");
        if has_new_record {
            let expires_at = start.now + 3600;
            rewrite_login(&start.rig.creds, "anthropic#a", "tok-a-new", expires_at);
            start.rig.reload_credentials().await;
        } else {
            assert_eq!(start.rig.sighup().await, Ok(()));
        }

        // Assert
        let case = format!("new record: {has_new_record}");
        assert!(!is_rebuilt, "{case}");
        assert_eq!(refused, (Some(UnusableCause::Revoked), false), "{case}");
        assert_eq!(start.rig.seat("claude#seat_a"), (None, true), "{case}");
    }
}

/// [`oauth_pool_config_text`] on two logins of the codex provider, whose
/// entries cannot be built without a stored account id.
fn codex_pool_config_text() -> String {
    oauth_pool_config_text()
        .replace("anthropic-messages", "openai-responses")
        .replace(
            "https://api.anthropic.com",
            "https://chatgpt.com/backend-api/codex",
        )
        .replace("oauth://anthropic#", "oauth://codex#")
}

/// Edit the stored logins at `creds`.
fn edit_logins(creds: &Path, edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) {
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(creds).expect("read creds")).expect("parse creds");
    edit(doc["providers"].as_object_mut().expect("a providers table"));
    std::fs::write(creds, doc.to_string()).expect("write creds");
}

/// The rebuild for the logout fails, so the live router still holds login b as
/// it was when login a is renewed.
#[tokio::test]
#[serial_test::serial]
async fn a_renewed_login_comes_back_beside_one_logged_out_while_an_earlier_rebuild_failed() {
    let in_service = (None, true);
    let rows = [
        ("built", 3600, (Some(UnusableCause::NotLoggedIn), false)),
        (
            "a placeholder",
            -60,
            (Some(UnusableCause::Unreadable), false),
        ),
    ];
    for (case, seconds_left, login_b_before) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let options = routectl_router::BuildOptions::new()
            .with_mint_installation_id(false)
            .with_persist_cookie_jar(false);
        let outcome = Box::pin(test_build_options::OPTIONS.scope(options, async {
            let key = ScopedEnv::set(KEY_ENV, "test-key");
            let start = OfflineStart::with_logins(
                dir.path(),
                &codex_pool_config_text(),
                ScriptedRefresh::Transient,
                |creds, now| {
                    edit_logins(creds, |logins| {
                        for label in ["a", "b"] {
                            let mut login = logins
                                .remove(&format!("anthropic#{label}"))
                                .expect("a stored login");
                            login["account"]["account_id"] = "acct-synthetic".into();
                            logins.insert(format!("codex#{label}"), login);
                        }
                        let expires_at = now.saturating_add_signed(seconds_left);
                        logins["codex#b"]["expires_at_unix"] = expires_at.into();
                        logins["codex#b"]["obtained_at_unix"] = (expires_at - 3600).into();
                    });
                },
            )
            .await;
            drop(key);
            edit_logins(&start.rig.creds, |logins| {
                assert!(logins.remove("codex#b").is_some());
            });
            assert_eq!(start.failed_rebuilds_of_a_reload().await, 1, "{case}");
            assert_eq!(start.rig.seat("claude#seat_b"), login_b_before, "{case}");
            let _key = ScopedEnv::set(KEY_ENV, "test-key");
            let renewed =
                ScriptedRefresh::MintWithAccount("tok-a-renewed".into(), "acct-synthetic".into());
            start.refresh_in_background("codex#a", renewed).await;
            let posts = start.flow.post_count();

            // Act
            start.rig.reload_credentials().await;

            (
                start.rig.seat("claude#seat_a"),
                start.rig.seat("claude#seat_b"),
                start.flow.post_count() - posts,
            )
        }))
        .await;

        // Assert
        let logged_out = (Some(UnusableCause::NotLoggedIn), false);
        assert_eq!(outcome, (in_service, logged_out, 0), "{case}");
    }
}

/// Login a is stored and could not be renewed at the start. Model `alone` is on
/// it outside the pool; login b serves, or was set aside since.
#[tokio::test]
#[serial_test::serial]
async fn a_credentials_reload_leaves_the_cause_of_a_probe_and_of_an_unprobed_login() {
    let config = pool_only_config_text()
        + "\n[models.alone]\nprovider = \"seat_a\"\nupstream = \"claude-sonnet-4-6\"\n";
    for login_b in [
        None,
        Some(UnusableCause::Revoked),
        Some(UnusableCause::Expired),
    ] {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let start = OfflineStart::new(dir.path(), &config, ScriptedRefresh::Transient).await;
        if let Some(cause) = login_b {
            let live = start.rig.swap.load();
            let _ = live.mark_credential_unusable("anthropic#b", cause, None);
        }
        let posts = start.flow.post_count();

        // Act: one reload with nothing new, then one that rebuilds for login a.
        start.rig.reload_credentials().await;
        let unchanged = unusable_cause(&start.rig.swap.load(), "alone");
        let posts_of_the_reload = start.flow.post_count() - posts;
        let renewed = ScriptedRefresh::Mint("tok-a-renewed".into());
        start.refresh_in_background("anthropic#a", renewed).await;
        let before = start.rig.swap.load_full();
        start.rig.reload_credentials().await;

        // Assert
        assert_eq!(unchanged, Some(UnusableCause::Unreadable), "{login_b:?}");
        assert_eq!(posts_of_the_reload, 0, "{login_b:?}");
        let live = start.rig.swap.load_full();
        assert!(!Arc::ptr_eq(&before, &live), "premise: it rebuilt");
        assert_eq!(unusable_cause(&live, "alone"), None, "{login_b:?}");
        assert_eq!(unusable_cause(&live, "claude#seat_b"), login_b);
        assert_eq!(start.flow.post_count() - posts, 1, "{login_b:?}");
    }
}

/// Marks both pool logins of `swap` revoked when a build reads one of them.
struct RevokesDuringTheBuild {
    store: Arc<dyn SecretStore>,
    swap: Arc<ArcSwap<Router>>,
}

#[async_trait::async_trait]
impl SecretStore for RevokesDuringTheBuild {
    async fn get(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<String> {
        self.store.get(r).await
    }
    async fn set(&self, r: &routectl_auth::SecretRef, v: &str) -> routectl_core::Result<()> {
        self.store.set(r, v).await
    }
    async fn delete(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<()> {
        self.store.delete(r).await
    }
    async fn probe_credential(
        &self,
        r: &routectl_auth::SecretRef,
    ) -> Result<(), routectl_auth::CredentialProbeFailure> {
        for account in ["anthropic#a", "anthropic#b"] {
            self.swap
                .load()
                .mark_credential_unusable(account, UnusableCause::Revoked, None);
        }
        self.store.probe_credential(r).await
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_revoked_mark_set_while_a_renewed_login_is_rebuilt_survives_the_commit() {
    // Arrange: both logins are out, and login a is renewed.
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let mut start = OfflineStart::with_logins(
        dir.path(),
        &pool_only_config_text(),
        ScriptedRefresh::Transient,
        |creds, now| rewrite_login(creds, "anthropic#b", "tok-b-expired", now - 60),
    )
    .await;
    start.renew("a").await;
    start.rig.secrets = Arc::new(RevokesDuringTheBuild {
        store: start.rig.secrets.clone(),
        swap: start.rig.swap.clone(),
    });

    // Act
    start.rig.reload_credentials().await;

    // Assert
    assert!(
        !start.rig.swap.load().is_placeholder_account("anthropic#a"),
        "premise: login a was built"
    );
    for (login, seat) in [("renewed", "claude#seat_a"), ("kept", "claude#seat_b")] {
        assert_eq!(
            start.rig.seat(seat),
            (Some(UnusableCause::Revoked), false),
            "{login}"
        );
    }
}

/// Nothing renews an xAI login that a pool could not take in at the start, so
/// a config reload is what brings it back once the token endpoint answers.
#[tokio::test]
#[serial_test::serial]
async fn a_config_reload_brings_back_a_login_the_background_check_does_not_cover() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let text = pool_only_config_text()
        .replace("oauth://anthropic#", "oauth://xai#")
        .replace("anthropic-messages", "openai-chat")
        .replace("https://api.anthropic.com", "https://api.x.ai/v1");
    let start =
        OfflineStart::with_logins(dir.path(), &text, ScriptedRefresh::Transient, |creds, _| {
            let stored = std::fs::read_to_string(creds).expect("read creds");
            std::fs::write(creds, stored.replace("anthropic#", "xai#")).expect("write creds");
        })
        .await;
    start
        .flow
        .set_script(ScriptedRefresh::Mint("tok-a-renewed".into()));
    let calls = start.flow.post_count();

    // Act
    start.sweep_and_reload().await;
    let after_a_check = (start.rig.seat("claude#seat_a"), start.flow.post_count());
    let reloaded = start.rig.sighup().await;

    // Assert
    let out = (Some(UnusableCause::Unreadable), false);
    assert_eq!(after_a_check, (out, calls), "nothing tried it");
    assert_eq!(reloaded, Ok(()));
    assert_eq!(start.rig.seat("claude#seat_a"), (None, true));
}

impl OfflineStart {
    /// Renew login a, which the blocked lock file keeps from being saved, and
    /// bring the router in line as the daemon does then.
    async fn renew_unsaved(&self) {
        let lock = self.rig.creds.with_file_name("credentials.json.lock");
        if !lock.is_dir() {
            let _ = std::fs::remove_file(&lock);
            std::fs::create_dir(&lock).expect("block the lock file");
        }
        self.end_refresh_pauses();
        self.flow.set_script(ScriptedRefresh::MintPair {
            access: "tok-a-renewed".into(),
            refresh: "rt-a-renewed".into(),
            expires_in: Some(3600),
        });
        let outcome = self.rig.oauth.refresh_if_due("anthropic", Some("a")).await;
        assert_eq!(outcome, routectl_auth::RefreshOutcome::Refreshed, "premise");
        self.tell_unsaved().await;
    }

    async fn tell_unsaved(&self) {
        handle_credentials_reload(
            &Some(self.rig.oauth.clone()),
            &self.rig.config,
            self.rig.secrets.clone(),
            &self.rig.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            ReadCause::UnsavedRenewal,
        )
        .await;
    }
}

/// Between the failed rebuild and the next renewal the login may be seen
/// without a usable token. Only then is it new again.
#[tokio::test]
#[serial_test::serial]
async fn an_unsaved_login_whose_rebuild_failed_is_tried_again_once_it_was_seen_lapsed() {
    for is_lapse_seen in [false, true] {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let key = ScopedEnv::set(KEY_ENV, "test-key");
        let text = oauth_pool_config_text();
        let start = OfflineStart::new(dir.path(), &text, ScriptedRefresh::Transient).await;
        drop(key);
        start.renew_unsaved().await;
        assert!(!start.rig.seat("claude#seat_a").1, "premise: it failed");
        let _key = ScopedEnv::set(KEY_ENV, "test-key");

        // Act
        start
            .rig
            .oauth
            .age_login_for_tests("anthropic#a", 7200)
            .await;
        if is_lapse_seen {
            start.tell_unsaved().await;
        }
        start.renew_unsaved().await;

        // Assert
        let is_back = start.rig.seat("claude#seat_a").1;
        assert_eq!(is_back, is_lapse_seen, "lapse seen: {is_lapse_seen}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn bringing_an_unsaved_login_back_leaves_the_state_of_another_one() {
    for cause in [
        None,
        Some(UnusableCause::Revoked),
        Some(UnusableCause::Expired),
    ] {
        // Arrange: without a cause, login b is parked.
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let text = pool_only_config_text();
        let start = OfflineStart::new(dir.path(), &text, ScriptedRefresh::Transient).await;
        let router = start.rig.swap.load_full();
        if let Some(cause) = cause {
            let _ = router.mark_credential_unusable("anthropic#b", cause, None);
        } else {
            assert!(router.park_credential_for_tests(
                "claude#seat_b",
                routectl_core::UpstreamReason::CredentialInvalid,
                Instant::now() + Duration::from_mins(10),
            ));
        }
        let state = || {
            let router = start.rig.swap.load();
            let targets = router.status_targets(Instant::now());
            let seat = targets.into_iter().find(|t| t.state_key == "claude#seat_b");
            let gate = seat.expect("a status target").gate;
            (
                gate.credential_unusable.map(|mark| mark.cause),
                router.admit_for_credential_tests("claude#seat_b").is_some(),
                router.credential_generation_for_tests("claude#seat_b"),
            )
        };
        let before = state();
        assert!(!before.1, "{cause:?}: premise, login b is out");
        let calls = start.flow.post_count();

        // Act: the second time there is nothing left to bring back.
        start.renew_unsaved().await;
        let readmitting = start.rig.swap.load_full();
        let after = state();
        start.tell_unsaved().await;

        // Assert
        assert_eq!(start.rig.seat("claude#seat_a"), (None, true), "{cause:?}");
        assert_eq!([after, state()], [before; 2], "{cause:?}");
        let is_same_router = Arc::ptr_eq(&readmitting, &start.rig.swap.load_full());
        assert!(is_same_router, "{cause:?}: nothing to bring back");
        assert_eq!(start.flow.post_count(), calls + 1, "{cause:?}");
    }
}

/// Fails for login a until login b asks. While that call is answered, login a
/// is renewed.
#[derive(Default)]
struct RenewsADuringTheCallForB {
    store: std::sync::OnceLock<routectl_auth::OAuthStore>,
    has_recovered: std::sync::atomic::AtomicBool,
    calls: AtomicU64,
}

impl std::fmt::Debug for RenewsADuringTheCallForB {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RenewsADuringTheCallForB")
    }
}

#[async_trait::async_trait]
impl routectl_auth::oauth::testing::TokenEndpoint for RenewsADuringTheCallForB {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if refresh_token != "rt-b" {
            return if self.has_recovered.load(Ordering::SeqCst) {
                ScriptedRefresh::Mint("tok-a-renewed".into())
            } else {
                ScriptedRefresh::Transient
            };
        }
        self.has_recovered.store(true, Ordering::SeqCst);
        let store = self.store.get().expect("the store is open");
        store.set_cooldown_clock_for_tests(1_000_000);
        let login = routectl_auth::SecretRef::parse("oauth://anthropic#a").expect("a ref");
        store.get(&login).await.expect("login a is renewed");
        ScriptedRefresh::TokenEndpoint(503)
    }
}

/// The rebuild for a new login finds login a out, and login a is renewed before
/// that rebuild is over.
#[tokio::test]
#[serial_test::serial]
async fn a_login_renewed_unsaved_while_the_router_is_rebuilt_comes_back_after_it() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let creds = dir.path().join("routectl").join("credentials.json");
    let now = routectl_auth::oauth::unix_now();
    let logins = [("anthropic#a", "tok-a"), ("anthropic#b", "tok-b")];
    write_pool_credentials_at(&creds, &logins, now);
    expire_seat_a(&creds, now);
    let endpoint = Arc::new(RenewsADuringTheCallForB::default());
    let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
    let rig = Rig::scripted(dir.path(), &pool_only_config_text(), flow).await;
    rig.oauth.set_cooldown_clock_for_tests(1_000);
    let store = (*rig.oauth).clone();
    assert!(endpoint.store.set(store).is_ok(), "set once");
    assert!(!rig.seat("claude#seat_a").1, "premise: login a is out");
    std::fs::create_dir(creds.with_file_name("credentials.json.lock")).expect("block saves");

    // Act
    let is_back = rig
        .is_a_back(|| {
            edit_logins(&creds, |logins| {
                logins["anthropic#b"]["refresh_token"] = "rt-b".into();
                logins["anthropic#b"]["expires_at_unix"] = (now - 60).into();
                logins["anthropic#b"]["obtained_at_unix"] = (now - 3660).into();
                let added = logins["anthropic#a"].clone();
                logins.insert("anthropic#c".into(), added);
            });
        })
        .await;

    // Assert
    assert!(endpoint.has_recovered.load(Ordering::SeqCst), "premise");
    assert!(is_back);
    assert_eq!(endpoint.calls.load(Ordering::SeqCst), 4, "a, a, b, a");
}

/// A reload rebuilds the router during a stop, while login a is due. Its
/// renewal is held back, which says nothing about the login: it is in service
/// or out of it as before. The reload ends, so the next one takes in what
/// another process stored meanwhile, and a request still open uses that. The
/// next start renews login a.
#[tokio::test]
#[serial_test::serial]
async fn a_reload_during_a_stop_leaves_a_due_login_as_it_was_and_the_next_one_is_handled() {
    for failed_before in [false, true] {
        // Arrange
        let case = format!("failed before: {failed_before}");
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let creds = dir.path().join("routectl").join("credentials.json");
        let now = routectl_auth::oauth::unix_now();
        write_pool_credentials_at(
            &creds,
            &[("anthropic#a", "tok-a"), ("anthropic#b", "tok-b")],
            now,
        );
        if failed_before {
            expire_seat_a(&creds, now);
        }
        let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Transient));
        let rig = Rig::scripted(dir.path(), &pool_only_config_text(), flow.clone()).await;
        let before = rig.seat("claude#seat_a");
        assert_eq!(before.1, !failed_before, "{case}: premise");
        let calls = flow.post_count();
        rig.oauth.begin_stop();

        // Act
        expire_seat_a(&creds, now);
        edit_logins(&creds, |logins| {
            logins["anthropic#b"]["expires_at_unix"] = (now + 60).into();
            logins["anthropic#b"]["obtained_at_unix"] = (now - 3540).into();
            let added = logins["anthropic#b"].clone();
            logins.insert("anthropic#c".into(), added);
        });
        let live = rig.swap.load_full();
        rig.reload_credentials().await;
        let after = rig.seat("claude#seat_a");
        let has_rebuilt = !Arc::ptr_eq(&live, &rig.swap.load_full());
        rewrite_login(
            &creds,
            "anthropic#b",
            "tok-b-of-another-process",
            now + 3600,
        );
        rig.reload_credentials().await;
        let login_b = routectl_auth::SecretRef::parse("oauth://anthropic#b").unwrap();
        let sent = routectl_auth::oauth::token_scope::per_request(rig.oauth.get(&login_b)).await;

        // Assert
        assert!(has_rebuilt, "{case}: premise");
        assert_eq!(after.1, before.1, "{case}");
        assert_eq!(after.0, before.0, "{case}");
        assert_eq!(sent.unwrap(), "tok-b-of-another-process", "{case}");
        assert_eq!(flow.post_count(), calls, "{case}");

        // Act: the next start.
        let minted = ScriptedRefresh::Mint("tok-a-renewed".into());
        let next = Arc::new(ScriptedRefreshFlow::new(minted));
        let started = Rig::scripted(dir.path(), &pool_only_config_text(), next.clone()).await;

        // Assert
        assert_eq!(started.seat("claude#seat_a"), (None, true), "{case}");
        assert_eq!(next.post_count(), 1, "{case}");
    }
}

/// Refuses each call for good once it is let go.
#[derive(Debug)]
struct HeldRefusal(watch::Sender<bool>);

#[async_trait::async_trait]
impl routectl_auth::oauth::testing::TokenEndpoint for HeldRefusal {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        let mut is_open = self.0.subscribe();
        is_open.wait_for(|is_open| *is_open).await.expect("open");
        ScriptedRefresh::RefreshExpired
    }
}

/// Tells when a build asks for `login`. The build waits for its turn or its
/// call by the time anybody else runs on the one thread.
struct TellsOfTheBuild {
    store: Arc<dyn SecretStore>,
    login: routectl_auth::SecretRef,
    has_asked: watch::Sender<bool>,
}

#[async_trait::async_trait]
impl SecretStore for TellsOfTheBuild {
    async fn get(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<String> {
        self.store.get(r).await
    }
    async fn set(&self, r: &routectl_auth::SecretRef, v: &str) -> routectl_core::Result<()> {
        self.store.set(r, v).await
    }
    async fn delete(&self, r: &routectl_auth::SecretRef) -> routectl_core::Result<()> {
        self.store.delete(r).await
    }
    async fn probe_credential(
        &self,
        r: &routectl_auth::SecretRef,
    ) -> Result<(), routectl_auth::CredentialProbeFailure> {
        if *r == self.login {
            self.has_asked.send_replace(true);
        }
        self.store.probe_credential(r).await
    }
}

/// The token call of a login that is due, and still good for a request, is out
/// when the stop begins, and is refused for good after that. The router that a
/// reload builds meanwhile leaves the login out, so no request calls again.
#[tokio::test]
#[serial_test::serial]
async fn a_login_refused_while_a_router_is_built_is_out_of_service_during_a_stop_too() {
    for request_is_ahead in [false, true] {
        for stops in [false, true] {
            // Arrange
            let case = format!("request ahead: {request_is_ahead}, stops: {stops}");
            let dir = tempfile::tempdir().unwrap();
            let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
            let creds = dir.path().join("routectl").join("credentials.json");
            let now = routectl_auth::oauth::unix_now();
            let logins = [("anthropic#a", "tok-a"), ("anthropic#b", "tok-b")];
            write_pool_credentials_at(&creds, &logins, now);
            let endpoint = Arc::new(HeldRefusal(watch::Sender::new(false)));
            let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
            let mut rig = Rig::scripted(dir.path(), &pool_only_config_text(), flow.clone()).await;
            rewrite_login(&creds, "anthropic#a", "tok-a", now + 240);
            rig.oauth.reload_from_disk().await.unwrap();
            edit_logins(&creds, |logins| {
                let added = logins["anthropic#b"].clone();
                logins.insert("anthropic#c".into(), added);
            });
            let login = routectl_auth::SecretRef::parse("oauth://anthropic#a").unwrap();
            let build = Arc::new(TellsOfTheBuild {
                store: rig.secrets.clone(),
                login: login.clone(),
                has_asked: watch::Sender::new(false),
            });
            rig.secrets = build.clone();
            let ask = || routectl_auth::oauth::token_scope::per_request(rig.oauth.get(&login));
            let until_called = async || {
                tokio::time::timeout(Duration::from_secs(20), async {
                    while flow.post_count() == 0 {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                })
                .await
                .expect("the token call");
            };

            // Act
            let ahead = async {
                if request_is_ahead {
                    let _ = ask().await;
                }
            };
            let reload = async {
                if request_is_ahead {
                    until_called().await;
                }
                rig.reload_credentials().await;
            };
            let stop = async {
                let mut asked = build.has_asked.subscribe();
                asked.wait_for(|has_asked| *has_asked).await.expect("open");
                until_called().await;
                if stops {
                    rig.oauth.begin_stop();
                }
                endpoint.0.send_replace(true);
            };
            tokio::join!(ahead, reload, stop);

            // Assert
            let unusable = (Some(UnusableCause::Unreadable), false);
            assert_eq!(rig.seat("claude#seat_a"), unusable, "{case}");
            assert_eq!(flow.post_count(), 1, "{case}");
        }
    }
}
