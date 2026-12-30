//! The background seat driver: which seats it sweeps, how each refresh
//! outcome lands on the router under the generation acquired before the
//! refresh, its cadence across a long gap, its shutdown bound, and the
//! health it keeps. Token-endpoint answers come from the auth store's
//! scripted refresh seam; nothing dials a vendor.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use routectl_auth::SecretStore;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_router::{ActivationState, CURRENT_CONFIG_VERSION};
use routectl_testkit::{ScopedEnv, with_capture};
use tokio::sync::oneshot;

use super::*;
use crate::server::reload::{handle_credentials_reload, spawn_reload_pipeline};
use crate::server::reload_shutdown::{RELOAD_TASK_SHUTDOWN_DEADLINE, await_reload_tasks};
use crate::server::router_build::build_router_from_config;
use crate::server::test_support::drain_usage_writer_strict;
use crate::server::test_support::isolate_usage_db;
use routectl_usage::test_support::start_writer;

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Due for renewal, still valid.
fn due_soon() -> u64 {
    unix_now() + 60
}

/// Not due for renewal.
fn far_off() -> u64 {
    unix_now() + 3600
}

/// Already past its expiry.
fn expired() -> u64 {
    unix_now() - 10
}

/// Write a credentials file holding one record per `(seat key, access
/// token, expires_at_unix)`.
fn write_credentials(path: &Path, seats: &[(&str, &str, u64)]) {
    let mut providers = serde_json::Map::new();
    for (key, token, expires_at) in seats {
        providers.insert(
            (*key).to_string(),
            serde_json::json!({
                "access_token": token,
                "refresh_token": "seeded-refresh-token",
                "token_type": "Bearer",
                "expires_at_unix": expires_at,
                "scopes": ["user:inference"],
                "account": { "email": null, "account_id": null },
                "obtained_at_unix": 0
            }),
        );
    }
    let doc = serde_json::json!({ "schema_version": 1, "providers": providers });
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// Two models on managed seat `anthropic#a` and one on an xAI login: the
/// driver must refresh the first seat once and never the second.
fn rig_config_text() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
         [providers.seat_a]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic#a\"\n\
         auth = \"bearer\"\n\n\
         [providers.grok]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://api.x.ai/v1\"\n\
         credential = \"oauth://xai\"\n\
         auth = \"bearer\"\n\n\
         [models.claude-a]\nprovider = \"seat_a\"\nupstream = \"claude-sonnet-4-6\"\n\n\
         [models.claude-a2]\nprovider = \"seat_a\"\nupstream = \"claude-opus-4-8\"\n\n\
         [models.grok]\nprovider = \"grok\"\nupstream = \"grok-4\"\n"
    )
}

const SEAT_A: &str = "anthropic#a";
const SEAT_A_MODELS: [&str; 2] = ["claude-a", "claude-a2"];

/// A live router over [`rig_config_text`] whose credential store answers
/// every refresh POST from a script.
struct Rig {
    creds: PathBuf,
    flow: Arc<ScriptedRefreshFlow>,
    store: Arc<OAuthStore>,
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
    health: SeatDriverHealth,
    failures: Arc<RefreshFailures>,
    _usage_dir: tempfile::TempDir,
    _xdg: ScopedEnv,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new(seats: &[(&str, &str, u64)], script: ScriptedRefresh) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let creds = dir.path().join("routectl").join("credentials.json");
        write_credentials(&creds, seats);
        let flow = Arc::new(ScriptedRefreshFlow::new(script));
        let store = Arc::new(
            OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
                .await
                .expect("open the scripted store"),
        );
        let mut config = routectl_router::parse_config(&rig_config_text()).expect("fixture parses");
        let usage_dir = isolate_usage_db(&mut config);
        let config = Arc::new(config);
        let secrets: Arc<dyn SecretStore> = store.clone();
        let router = build_router_from_config(config.clone(), secrets)
            .await
            .expect("router builds");
        Self {
            creds,
            flow,
            store,
            config,
            swap: Arc::new(ArcSwap::from_pointee(router)),
            health: SeatDriverHealth::default(),
            failures: Arc::default(),
            _usage_dir: usage_dir,
            _xdg: xdg,
            _dir: dir,
        }
    }

    fn job(&self) -> RefreshJob {
        RefreshJob::new(self.store.clone(), self.failures.clone())
    }

    async fn sweep_with(&self, job: &impl SeatJob) {
        let router = self.swap.load_full();
        self.health.record_sweep(sweep(job, &router).await);
    }

    async fn sweep(&self) {
        self.sweep_with(&self.job()).await;
    }

    async fn reload_credentials(&self) {
        let secrets: Arc<dyn SecretStore> = self.store.clone();
        handle_credentials_reload(
            &Some(self.store.clone()),
            &self.config,
            secrets,
            &self.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
        )
        .await;
    }

    fn unusable(&self, state_key: &str) -> Option<UnusableCause> {
        self.swap
            .load()
            .status_targets(Instant::now())
            .into_iter()
            .find(|target| target.state_key == state_key)
            .unwrap_or_else(|| panic!("no status target {state_key}"))
            .gate
            .credential_unusable
            .map(|mark| mark.cause)
    }

    fn seat_a_marks(&self) -> Vec<Option<UnusableCause>> {
        SEAT_A_MODELS
            .iter()
            .map(|model| self.unusable(model))
            .collect()
    }

    fn seat_a_admits(&self) -> Vec<bool> {
        SEAT_A_MODELS
            .iter()
            .map(|model| self.swap.load().admit_for_credential_tests(model).is_some())
            .collect()
    }
}

fn driver_warnings(events: &[routectl_testkit::CapturedEvent]) -> usize {
    events
        .iter()
        .filter(|event| {
            event.level == tracing::Level::WARN && event.field("event") == Some("seat_unusable")
        })
        .count()
}

#[test]
fn the_seat_list_is_the_configured_anthropic_and_codex_logins_once_each() {
    // Arrange: seat a behind two models, a codex pool of two members, an
    // xAI and an antigravity login, an env key, a forwarded entry, and a
    // managed seat no model routes to.
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [providers.seat_a]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"oauth://anthropic#a\"\nauth = \"bearer\"\n\n\
         [providers.seat_unrouted]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"oauth://anthropic#unrouted\"\nauth = \"bearer\"\n\n\
         [providers.codex_default]\nformat = \"openai-responses\"\nbase_url = \"https://chatgpt.com/backend-api/codex\"\ncredential = \"oauth://codex\"\nauth = \"bearer\"\n\n\
         [providers.codex_b]\nformat = \"openai-responses\"\nbase_url = \"https://chatgpt.com/backend-api/codex\"\ncredential = \"oauth://codex#b\"\nauth = \"bearer\"\n\n\
         [pools.codex]\nmembers = [\"codex_default\", \"codex_b\"]\n\n\
         [providers.grok]\nformat = \"openai-chat\"\nbase_url = \"https://api.x.ai/v1\"\ncredential = \"oauth://xai\"\nauth = \"bearer\"\n\n\
         [providers.gem]\nformat = \"gemini-cloud-code\"\nbase_url = \"https://daily-cloudcode-pa.googleapis.com\"\ncredential = \"oauth://antigravity\"\nauth = \"bearer\"\n\n\
         [providers.compat]\nformat = \"openai-chat\"\nbase_url = \"https://example.invalid/v1\"\ncredential = \"env://SEAT_DRIVER_UNUSED_KEY\"\nauth = \"bearer\"\n\n\
         [providers.fwd]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"forwarded\"\nauth = \"bearer\"\n\n\
         [models.m1]\nprovider = \"seat_a\"\nupstream = \"u\"\n\
         [models.m2]\nprovider = \"seat_a\"\nupstream = \"u2\"\n\
         [models.m3]\nprovider = \"codex\"\nupstream = \"u\"\n\
         [models.m4]\nprovider = \"grok\"\nupstream = \"u\"\n\
         [models.m5]\nprovider = \"gem\"\nupstream = \"u\"\n\
         [models.m6]\nprovider = \"compat\"\nupstream = \"u\"\n\
         [models.m7]\nprovider = \"fwd\"\nupstream = \"u\"\n"
    );
    let config = routectl_router::parse_config(&text).expect("fixture parses");

    // Act
    let seats = managed_seats(&config);

    // Assert
    let listed: Vec<(&str, Option<&str>, &str)> = seats
        .iter()
        .map(|seat| {
            (
                seat.provider.as_str(),
                seat.label.as_deref(),
                seat.account.as_str(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("anthropic", Some("a"), "anthropic#a"),
            ("codex", None, "codex"),
            ("codex", Some("b"), "codex#b"),
        ]
    );
}

/// A config whose models `models` (name, provider) route over the given
/// `[providers]` entries (name, credential) and the pool `team` of
/// `pool_members`.
fn entry_config(
    entries: &[(&str, &str)],
    pool_members: &[&str],
    models: &[(&str, &str)],
) -> Config {
    let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n");
    for (name, credential) in entries {
        text.push_str(&format!(
            "[providers.{name}]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"{credential}\"\nauth = \"bearer\"\n\n"
        ));
    }
    if !pool_members.is_empty() {
        let members: Vec<String> = pool_members.iter().map(|m| format!("\"{m}\"")).collect();
        text.push_str(&format!(
            "[pools.team]\nmembers = [{}]\n\n",
            members.join(", ")
        ));
    }
    for (name, provider) in models {
        text.push_str(&format!(
            "[models.{name}]\nprovider = \"{provider}\"\nupstream = \"u\"\n"
        ));
    }
    routectl_router::parse_config(&text).expect("fixture parses")
}

fn seat_entries(config: &Config) -> Vec<(String, String)> {
    managed_seats(config)
        .into_iter()
        .map(|seat| (seat.account, seat.entry))
        .collect()
}

#[test]
fn each_seat_carries_the_provider_entry_it_is_reached_through_directly_or_pooled() {
    // Arrange: seat a reached directly, seats b and c through a pool.
    let config = entry_config(
        &[
            ("direct_a", "oauth://anthropic#a"),
            ("pooled_b", "oauth://anthropic#b"),
            ("pooled_c", "oauth://anthropic#c"),
        ],
        &["pooled_b", "pooled_c"],
        &[("m_direct", "direct_a"), ("m_pool", "team")],
    );

    // Act
    let seats = seat_entries(&config);

    // Assert
    assert_eq!(
        seats,
        [
            ("anthropic#a".to_string(), "direct_a".to_string()),
            ("anthropic#b".to_string(), "pooled_b".to_string()),
            ("anthropic#c".to_string(), "pooled_c".to_string()),
        ]
    );
}

#[test]
fn one_login_under_two_entries_is_one_seat_under_the_smallest_entry_name() {
    // The model names sort so that the first model met reaches the larger
    // entry in one row and the smaller entry in the other.
    type Row<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [&'a str]);
    let rows: [Row; 4] = [
        (
            "direct, larger entry met first",
            &[("a_model", "zeta"), ("b_model", "alpha")],
            &[],
        ),
        (
            "direct, smaller entry met first",
            &[("a_model", "alpha"), ("b_model", "zeta")],
            &[],
        ),
        (
            "pool lists the larger entry first",
            &[("a_model", "team")],
            &["zeta", "alpha"],
        ),
        (
            "pooled larger entry met before the direct smaller one",
            &[("a_model", "team"), ("b_model", "alpha")],
            &["zeta"],
        ),
    ];
    for (name, models, pool_members) in rows {
        // Arrange
        let config = entry_config(
            &[
                ("zeta", "oauth://anthropic#shared"),
                ("alpha", "oauth://anthropic#shared"),
            ],
            pool_members,
            models,
        );

        // Act
        let seats = seat_entries(&config);

        // Assert
        assert_eq!(
            seats,
            [("anthropic#shared".to_string(), "alpha".to_string())],
            "{name}"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn the_refresh_driver_stop_error_names_the_refresh_job() {
    // Arrange
    let rig = Rig::new(&[], ScriptedRefresh::Mint("unused".into())).await;
    let health = Arc::new(SeatDriverHealth::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(());

    // Act: the shutdown channel closes without a signal.
    let ((), events) = with_capture(async {
        drop(shutdown_tx);
        run_seat_driver(rig.job(), rig.swap.clone(), shutdown_rx, health).await;
    })
    .await;

    // Assert
    let stops: Vec<(&str, Option<&str>)> = events
        .iter()
        .filter(|event| {
            event.level == tracing::Level::ERROR && event.target.ends_with("seat_driver")
        })
        .map(|event| (event.message.as_str(), event.field("job")))
        .collect();
    assert_eq!(
        stops,
        [(
            "refresh seat driver stopped before shutdown; the job no longer runs in the background",
            Some("refresh"),
        )]
    );
}

#[tokio::test]
#[serial_test::serial]
async fn one_sweep_refreshes_each_due_managed_seat_once_and_no_other_login() {
    // Arrange: the router builds while no login is due (building the xAI
    // entry reads its token), then a token-only reload makes every stored
    // login due: seat a, the xAI login a model uses, and an anthropic seat
    // no entry names.
    let rig = Rig::new(
        &[
            (SEAT_A, "tok-a", far_off()),
            ("anthropic#orphan", "tok-o", far_off()),
            ("xai", "tok-x", far_off()),
        ],
        ScriptedRefresh::Mint("tok-minted".into()),
    )
    .await;
    write_credentials(
        &rig.creds,
        &[
            (SEAT_A, "tok-a", due_soon()),
            ("anthropic#orphan", "tok-o", due_soon()),
            ("xai", "tok-x", due_soon()),
        ],
    );
    rig.reload_credentials().await;

    // Act
    rig.sweep().await;

    // Assert
    let tokens: Vec<(String, String)> = rig
        .store
        .list()
        .await
        .into_iter()
        .map(|(seat, record)| (seat, record.access_token.expose().to_string()))
        .collect();
    assert_eq!(rig.flow.post_count(), 1, "one refresh in total");
    assert_eq!(
        tokens,
        [
            (SEAT_A.to_string(), "tok-minted".to_string()),
            ("anthropic#orphan".to_string(), "tok-o".to_string()),
            ("xai".to_string(), "tok-x".to_string()),
        ],
        "the refresh was seat a's"
    );
    assert_eq!(rig.seat_a_marks(), [None, None]);
    let health = rig.health.snapshot();
    assert_eq!(
        (health.sweeps, health.transient, health.definitive),
        (1, 0, 0)
    );
    assert!(health.last_good_sweep_ms.is_some());
}

#[tokio::test]
#[serial_test::serial]
async fn a_refused_refresh_token_marks_the_seat_revoked_once_and_a_relogin_readmits_it() {
    // Arrange: an idle seat near expiry whose refresh token is refused.
    let rig = Rig::new(
        &[(SEAT_A, "tok-a", due_soon())],
        ScriptedRefresh::RefreshExpired,
    )
    .await;

    // Act: two sweeps, no request ever dispatched.
    let ((), events) = with_capture(async {
        rig.sweep().await;
        rig.sweep().await;
    })
    .await;

    // Assert: unusable on every model of the account, one POST, one WARN.
    let revoked = Some(UnusableCause::Revoked);
    assert_eq!(rig.seat_a_marks(), [revoked, revoked]);
    assert_eq!(rig.seat_a_admits(), [false, false]);
    assert_eq!(
        rig.flow.post_count(),
        1,
        "a revoked seat is not re-posted until a login"
    );
    assert_eq!(driver_warnings(&events), 1);
    let health = rig.health.snapshot();
    assert_eq!((health.sweeps, health.definitive), (2, 1));
    assert!(
        health.last_good_sweep_ms.is_some(),
        "the second sweep found nothing wrong"
    );

    // Act: a fresh login lands on disk and the watcher reloads it.
    write_credentials(&rig.creds, &[(SEAT_A, "tok-relogin", far_off())]);
    let before = rig.swap.load_full();
    rig.reload_credentials().await;

    // Assert: the same router serves the seat again.
    assert!(Arc::ptr_eq(&before, &rig.swap.load_full()), "no rebuild");
    assert_eq!(rig.seat_a_marks(), [None, None]);
    assert_eq!(rig.seat_a_admits(), [true, true]);
}

#[tokio::test]
#[serial_test::serial]
async fn a_seat_with_no_stored_login_is_marked_not_logged_in() {
    // Arrange
    let rig = Rig::new(&[], ScriptedRefresh::Mint("unused".into())).await;

    // Act: two sweeps; the second finds the seat still awaiting a login.
    rig.sweep().await;
    rig.sweep().await;

    // Assert
    let missing = Some(UnusableCause::NotLoggedIn);
    assert_eq!(rig.seat_a_marks(), [missing, missing]);
    assert_eq!(rig.flow.post_count(), 0);
    let health = rig.health.snapshot();
    assert_eq!((health.sweeps, health.definitive), (2, 1));
    assert!(
        health.last_good_sweep_ms.is_some(),
        "a seat awaiting login is not re-counted"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn a_failing_token_endpoint_keeps_a_valid_seat_and_marks_an_expired_one_until_a_refresh() {
    // Arrange: one 503 while the access token is still valid.
    let rig = Rig::new(
        &[(SEAT_A, "tok-a", due_soon())],
        ScriptedRefresh::TokenEndpoint(503),
    )
    .await;

    // Act
    rig.sweep().await;

    // Assert: still usable.
    assert_eq!(rig.seat_a_marks(), [None, None]);
    assert_eq!(rig.health.snapshot().transient, 1);

    // Act: the access token is now past its expiry; two failing sweeps,
    // the second inside the cooldown the first armed.
    write_credentials(&rig.creds, &[(SEAT_A, "tok-a", expired())]);
    rig.reload_credentials().await;
    let ((), events) = with_capture(async {
        rig.sweep().await;
        rig.sweep().await;
    })
    .await;

    // Assert: expired on every model of the account, one WARN.
    let gone = Some(UnusableCause::Expired);
    assert_eq!(rig.seat_a_marks(), [gone, gone]);
    assert_eq!(rig.seat_a_admits(), [false, false]);
    assert_eq!(driver_warnings(&events), 1);
    assert_eq!(rig.health.snapshot().transient, 3);

    // Act: the endpoint recovers once the cooldown has passed.
    rig.flow.set_script(ScriptedRefresh::Mint("tok-a2".into()));
    rig.store.set_cooldown_clock_for_tests(far_off());
    rig.sweep().await;

    // Assert
    assert_eq!(rig.seat_a_marks(), [None, None]);
    assert_eq!(rig.seat_a_admits(), [true, true]);
}

/// Resets the seat's account and re-marks it expired while the wrapped
/// job's refresh is in flight: a newer credential generation, then an
/// expired mark the in-flight refresh knows nothing about.
struct ResetDuringRun {
    inner: RefreshJob,
    router: Arc<Router>,
}

impl SeatJob for ResetDuringRun {
    const KIND: &'static str = RefreshJob::KIND;

    type Outcome = RefreshOutcome;

    fn due(&self, router: &Router) -> Vec<ManagedSeat> {
        self.inner.due(router)
    }

    fn run(&self, seat: &ManagedSeat) -> impl Future<Output = RefreshOutcome> + Send {
        self.router
            .lift_oauth_credential_parks([seat.account.as_str()]);
        self.router
            .mark_credential_unusable(&seat.account, UnusableCause::Expired, None);
        self.inner.run(seat)
    }

    fn apply(
        &self,
        router: &Router,
        seat: &ManagedSeat,
        generation: u64,
        outcome: RefreshOutcome,
    ) -> SeatVerdict {
        self.inner.apply(router, seat, generation, outcome)
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_refresh_clears_an_expired_mark_only_under_the_generation_it_started_in() {
    let rows: [(&str, bool, Option<UnusableCause>); 2] = [
        ("no reset in between", false, None),
        ("reset in between", true, Some(UnusableCause::Expired)),
    ];
    for (name, reset_in_between, expected) in rows {
        // Arrange: seat a marked expired, its refresh about to succeed.
        let rig = Rig::new(
            &[(SEAT_A, "tok-a", due_soon())],
            ScriptedRefresh::Mint("tok-a2".into()),
        )
        .await;
        if !reset_in_between {
            rig.swap
                .load()
                .mark_credential_unusable(SEAT_A, UnusableCause::Expired, None);
        }

        // Act
        if reset_in_between {
            let job = ResetDuringRun {
                inner: rig.job(),
                router: rig.swap.load_full(),
            };
            rig.sweep_with(&job).await;
        } else {
            rig.sweep().await;
        }

        // Assert
        assert_eq!(rig.flow.post_count(), 1, "{name}: premise, refreshed");
        assert_eq!(rig.seat_a_marks(), [expected, expected], "{name}");
    }
}

fn seat_a_ref() -> SecretRef {
    SecretRef::OAuth {
        provider: "anthropic".into(),
        label: Some("a".into()),
    }
}

fn seat_recoveries(events: &[routectl_testkit::CapturedEvent]) -> usize {
    events
        .iter()
        .filter(|event| event.field("event") == Some("seat_recovered"))
        .count()
}

#[tokio::test]
#[serial_test::serial]
async fn a_check_readmits_an_expired_seat_whose_token_a_request_renewed() {
    for (name, expires_in) in [
        ("no stated life", None),
        ("200 s", Some(200)),
        ("an hour", Some(3600)),
    ] {
        // Arrange: a failed refresh marks the seat, then a request renews it.
        let rig = Rig::new(
            &[(SEAT_A, "tok-a", expired())],
            ScriptedRefresh::TokenEndpoint(503),
        )
        .await;
        rig.sweep().await;
        assert_eq!(rig.seat_a_admits(), [false, false], "{name}: premise");
        rig.flow.set_script(ScriptedRefresh::MintPair {
            access: "tok-a2".into(),
            refresh: "refresh-a2".into(),
            expires_in,
        });
        rig.store.set_cooldown_clock_for_tests(far_off());
        rig.store.get(&seat_a_ref()).await.expect("renewed");
        let posts = rig.flow.post_count();
        let generation = rig.swap.load().acquire_credential_generation(SEAT_A);

        // Act
        let ((), events) = with_capture(async {
            rig.sweep().await;
            rig.sweep().await;
        })
        .await;

        // Assert
        assert_eq!(rig.seat_a_marks(), [None, None], "{name}");
        assert_eq!(rig.seat_a_admits(), [true, true], "{name}");
        assert_eq!(seat_recoveries(&events), 1, "{name}");
        assert_eq!(rig.flow.post_count(), posts, "{name}: token calls");
        assert_eq!(
            rig.swap.load().acquire_credential_generation(SEAT_A),
            generation,
            "{name}: requests in flight stay current"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_check_of_a_token_that_is_not_due_changes_nothing_but_an_expired_mark() {
    for (name, mark) in [
        ("healthy", None),
        ("unreadable", Some(UnusableCause::Unreadable)),
    ] {
        // Arrange
        let rig = Rig::new(
            &[(SEAT_A, "tok-a", far_off())],
            ScriptedRefresh::RefreshExpired,
        )
        .await;
        let router = rig.swap.load_full();
        if let Some(cause) = mark {
            router.mark_credential_unusable(SEAT_A, cause, None);
        }
        let generation = router.acquire_credential_generation(SEAT_A);

        // Act
        rig.sweep().await;

        // Assert
        assert_eq!(rig.flow.post_count(), 0, "{name}: premise, not due");
        assert_eq!(rig.seat_a_marks(), [mark, mark], "{name}");
        assert_eq!(
            router.acquire_credential_generation(SEAT_A),
            generation,
            "{name}"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_check_of_a_token_that_is_not_due_leaves_a_mark_set_after_it_began() {
    // Arrange
    let rig = Rig::new(
        &[(SEAT_A, "tok-a", far_off())],
        ScriptedRefresh::RefreshExpired,
    )
    .await;
    let job = ResetDuringRun {
        inner: rig.job(),
        router: rig.swap.load_full(),
    };

    // Act
    rig.sweep_with(&job).await;

    // Assert
    let expired = Some(UnusableCause::Expired);
    assert_eq!(rig.flow.post_count(), 0, "premise: not due");
    assert_eq!(rig.seat_a_marks(), [expired, expired]);
}

impl Rig {
    fn failures(&self) -> BTreeMap<String, RefreshFailure> {
        self.failures.snapshot()
    }

    fn seat_a_failure(&self) -> Option<RefreshFailure> {
        self.failures().get(SEAT_A).copied()
    }

    fn plant_seat_a_failure(&self) {
        let generation = self.swap.load().acquire_credential_generation(SEAT_A);
        self.failures
            .record_failure_for_tests(SEAT_A, generation, "transient");
        assert!(self.seat_a_failure().is_some(), "premise: planted");
    }

    async fn swap_config(&self, text: &str) {
        let mut config = routectl_router::parse_config(text).expect("fixture parses");
        let _usage_dir = isolate_usage_db(&mut config);
        let secrets: Arc<dyn SecretStore> = self.store.clone();
        let mut next = build_router_from_config(Arc::new(config), secrets)
            .await
            .expect("router builds");
        next.carry_over_runtime_state_from(&self.swap.load());
        self.swap.store(Arc::new(next));
    }
}

/// [`rig_config_text`] without seat a: only the xAI login is left.
fn config_without_seat_a() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
         [providers.grok]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://api.x.ai/v1\"\n\
         credential = \"oauth://xai\"\n\
         auth = \"bearer\"\n\n\
         [models.grok]\nprovider = \"grok\"\nupstream = \"grok-4\"\n"
    )
}

/// One stored credential: `(seat key, access token, expires_at_unix)`.
type StoredSeat<'a> = (&'a str, &'a str, u64);

#[tokio::test]
#[serial_test::serial]
async fn each_failing_refresh_result_records_its_token_for_the_account() {
    let rows: [(&str, &[StoredSeat], ScriptedRefresh, &str); 4] = [
        (
            "endpoint down, token still valid",
            &[(SEAT_A, "tok-a", due_soon())],
            ScriptedRefresh::TokenEndpoint(503),
            "transient",
        ),
        (
            "endpoint down, token expired",
            &[(SEAT_A, "tok-a", expired())],
            ScriptedRefresh::Transient,
            "transient_access_expired",
        ),
        (
            "refresh token refused",
            &[(SEAT_A, "tok-a", due_soon())],
            ScriptedRefresh::RefreshExpired,
            "revoked",
        ),
        (
            "no stored login",
            &[],
            ScriptedRefresh::Mint("unused".into()),
            "not_logged_in",
        ),
    ];
    for (name, seats, script, token) in rows {
        // Arrange
        let rig = Rig::new(seats, script).await;
        let before = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());

        // Act
        rig.sweep().await;

        // Assert
        let after = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());
        let failure = rig
            .seat_a_failure()
            .unwrap_or_else(|| panic!("{name}: recorded"));
        assert_eq!(failure.token, token, "{name}");
        assert!(
            (before..=after).contains(&failure.first_failure_ms),
            "{name}: first failure stamped during the sweep"
        );
        assert_eq!(rig.failures().len(), 1, "{name}: only the managed seat");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_failure_that_persists_across_sweeps_keeps_its_first_failure_time() {
    // Arrange: one failing sweep, then the clock moves on.
    let rig = Rig::new(
        &[(SEAT_A, "tok-a", due_soon())],
        ScriptedRefresh::TokenEndpoint(503),
    )
    .await;
    rig.sweep().await;
    let first = rig.seat_a_failure().expect("the first failure is recorded");
    std::thread::sleep(Duration::from_millis(5));

    // Act: a second failing sweep, inside the cooldown the first armed.
    rig.sweep().await;

    // Assert
    assert_eq!(rig.health.snapshot().transient, 2, "premise: failed again");
    let second = rig.seat_a_failure().expect("still failing");
    assert_eq!(second.first_failure_ms, first.first_failure_ms);
    assert_eq!(second.token, "transient");
}

#[tokio::test]
#[serial_test::serial]
async fn a_quiet_refresh_result_clears_the_accounts_failure() {
    let rows: [(&str, u64, ScriptedRefresh, bool); 3] = [
        (
            "refreshed",
            due_soon(),
            ScriptedRefresh::Mint("tok-a2".into()),
            false,
        ),
        (
            "not due",
            far_off(),
            ScriptedRefresh::TokenEndpoint(503),
            false,
        ),
        (
            "failing again",
            due_soon(),
            ScriptedRefresh::TokenEndpoint(503),
            true,
        ),
    ];
    for (name, expires_at, script, still_failing) in rows {
        // Arrange: seat a carries a failure under its current credential.
        let rig = Rig::new(&[(SEAT_A, "tok-a", expires_at)], script).await;
        rig.plant_seat_a_failure();

        // Act
        rig.sweep().await;

        // Assert
        assert_eq!(rig.seat_a_failure().is_some(), still_failing, "{name}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_relogin_between_sweeps_clears_the_accounts_failure() {
    let rows: [(&str, bool, bool); 2] = [
        ("credential replaced", true, false),
        ("credential kept", false, true),
    ];
    for (name, relogin, still_failing) in rows {
        // Arrange: seat a failing to refresh.
        let rig = Rig::new(
            &[(SEAT_A, "tok-a", due_soon())],
            ScriptedRefresh::TokenEndpoint(503),
        )
        .await;
        rig.sweep().await;
        assert!(rig.seat_a_failure().is_some(), "{name}: premise, failing");
        if relogin {
            write_credentials(&rig.creds, &[(SEAT_A, "tok-relogin", due_soon())]);
            rig.reload_credentials().await;
        }

        // Act: the next sweep starts by listing its due seats.
        let _ = rig.job().due(&rig.swap.load());

        // Assert
        assert_eq!(rig.seat_a_failure().is_some(), still_failing, "{name}");
    }
}

/// Resets the seat's account while the wrapped job's refresh is in flight.
struct ReloginDuringRefresh {
    inner: RefreshJob,
    router: Arc<Router>,
}

impl SeatJob for ReloginDuringRefresh {
    const KIND: &'static str = RefreshJob::KIND;

    type Outcome = RefreshOutcome;

    fn due(&self, router: &Router) -> Vec<ManagedSeat> {
        self.inner.due(router)
    }

    fn run(&self, seat: &ManagedSeat) -> impl Future<Output = RefreshOutcome> + Send {
        self.router
            .lift_oauth_credential_parks([seat.account.as_str()]);
        self.inner.run(seat)
    }

    fn apply(
        &self,
        router: &Router,
        seat: &ManagedSeat,
        generation: u64,
        outcome: RefreshOutcome,
    ) -> SeatVerdict {
        self.inner.apply(router, seat, generation, outcome)
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_failure_observed_under_a_replaced_credential_is_not_recorded() {
    // Arrange: seat a already failing, its refresh about to fail again.
    let rig = Rig::new(
        &[(SEAT_A, "tok-a", due_soon())],
        ScriptedRefresh::TokenEndpoint(503),
    )
    .await;
    rig.plant_seat_a_failure();
    let job = ReloginDuringRefresh {
        inner: rig.job(),
        router: rig.swap.load_full(),
    };

    // Act
    rig.sweep_with(&job).await;

    // Assert
    assert_eq!(rig.health.snapshot().transient, 1, "premise: it failed");
    assert_eq!(rig.seat_a_failure(), None);
}

#[tokio::test]
#[serial_test::serial]
async fn each_sweep_prunes_failures_to_the_configured_managed_seats() {
    // Arrange: seat a failing, plus failures for accounts no entry names.
    let rig = Rig::new(
        &[(SEAT_A, "tok-a", due_soon())],
        ScriptedRefresh::TokenEndpoint(503),
    )
    .await;
    rig.sweep().await;
    rig.failures
        .record_failure_for_tests("anthropic#gone", 0, "transient");
    rig.failures
        .record_failure_for_tests("codex#old", 0, "revoked");
    assert_eq!(rig.failures().len(), 3, "premise: planted");

    // Act
    rig.sweep().await;

    // Assert: only the configured seat is left.
    assert_eq!(
        rig.failures()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [SEAT_A]
    );
    assert!(rig.failures().len() <= managed_seats(&rig.swap.load().config).len());

    // Act: a config reload drops seat a.
    rig.swap_config(&config_without_seat_a()).await;
    rig.sweep().await;

    // Assert
    assert!(managed_seats(&rig.swap.load().config).is_empty(), "premise");
    assert_eq!(rig.failures(), BTreeMap::new());
}

/// A job that counts its sweeps and has nothing due.
struct CountingJob {
    sweeps: Arc<AtomicUsize>,
}

impl SeatJob for CountingJob {
    const KIND: &'static str = "counting";

    type Outcome = ();

    fn due(&self, _router: &Router) -> Vec<ManagedSeat> {
        self.sweeps.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    }

    async fn run(&self, _seat: &ManagedSeat) {}

    fn apply(&self, _: &Router, _: &ManagedSeat, _: u64, (): ()) -> SeatVerdict {
        SeatVerdict::Quiet
    }
}

fn empty_router() -> Arc<ArcSwap<Router>> {
    Arc::new(ArcSwap::from_pointee(Router::new(Arc::new(
        Config::default(),
    ))))
}

/// Let every ready task run without letting the paused clock move.
async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_long_gap_coalesces_into_one_sweep_then_the_cadence_resumes() {
    // Arrange
    let sweeps = Arc::new(AtomicUsize::new(0));
    let health = Arc::new(SeatDriverHealth::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(());
    let driver = tokio::spawn(run_seat_driver(
        CountingJob {
            sweeps: sweeps.clone(),
        },
        empty_router(),
        shutdown_rx,
        health.clone(),
    ));
    settle().await;

    // Act
    tokio::time::advance(Duration::from_mins(10)).await;
    settle().await;
    let after_gap = sweeps.load(Ordering::SeqCst);
    tokio::time::advance(SEAT_DRIVER_INTERVAL).await;
    settle().await;
    let after_one_more_interval = sweeps.load(Ordering::SeqCst);

    // Assert
    assert_eq!(after_gap, 1, "ten missed intervals are one sweep");
    assert_eq!(after_one_more_interval, 2);
    assert!(health.snapshot().running);
    shutdown_tx.send(()).unwrap();
    driver.await.unwrap();
    assert!(!health.snapshot().running);
}

/// Reports when it is dropped.
struct DropSignal(Option<oneshot::Sender<()>>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// A job with one due seat whose run never finishes.
struct HangingJob {
    started: Mutex<Option<oneshot::Sender<()>>>,
    dropped: Mutex<Option<DropSignal>>,
}

impl SeatJob for HangingJob {
    const KIND: &'static str = "hanging";

    type Outcome = ();

    fn due(&self, _router: &Router) -> Vec<ManagedSeat> {
        vec![ManagedSeat {
            entry: "seat_a".into(),
            provider: "anthropic".into(),
            label: Some("a".into()),
            account: SEAT_A.into(),
            user_agent: None,
        }]
    }

    fn run(&self, _seat: &ManagedSeat) -> impl Future<Output = ()> + Send {
        let started = self.started.lock().unwrap().take();
        let held = self.dropped.lock().unwrap().take();
        async move {
            let _held = held;
            if let Some(started) = started {
                let _ = started.send(());
            }
            std::future::pending::<()>().await;
        }
    }

    fn apply(&self, _: &Router, _: &ManagedSeat, _: u64, (): ()) -> SeatVerdict {
        SeatVerdict::Quiet
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_during_a_sweep_stops_the_driver_within_the_shutdown_bound() {
    // Arrange: a sweep in flight on a refresh that never answers.
    let (started_tx, started_rx) = oneshot::channel();
    let (dropped_tx, dropped_rx) = oneshot::channel();
    let health = Arc::new(SeatDriverHealth::default());
    let (shutdown_tx, shutdown_rx) = watch::channel(());
    let driver = tokio::spawn(run_seat_driver(
        HangingJob {
            started: Mutex::new(Some(started_tx)),
            dropped: Mutex::new(Some(DropSignal(Some(dropped_tx)))),
        },
        empty_router(),
        shutdown_rx,
        health.clone(),
    ));
    settle().await;
    tokio::time::advance(SEAT_DRIVER_INTERVAL).await;
    started_rx.await.expect("the sweep started");

    // Act
    let (joined, events) = with_capture(async {
        shutdown_tx.send(()).unwrap();
        tokio::time::timeout(
            RELOAD_TASK_SHUTDOWN_DEADLINE * 4,
            await_reload_tasks(vec![driver]),
        )
        .await
    })
    .await;

    // Assert
    joined.expect("the join returns within the bound");
    assert!(
        !events
            .iter()
            .any(|event| event.field("event") == Some("reload_task_deadline_exceeded")),
        "the driver stopped on its own, not by abort"
    );
    dropped_rx.await.expect("the in-flight refresh was dropped");
    assert!(!health.snapshot().running);
    assert_eq!(
        health.snapshot().sweeps,
        0,
        "a dropped sweep is not counted"
    );
}

#[tokio::test]
async fn the_driver_logs_one_error_only_when_it_stops_without_a_shutdown_signal() {
    let rows: [(&str, bool, usize); 2] = [
        ("shutdown signalled", true, 0),
        ("shutdown channel closed unsignalled", false, 1),
    ];
    for (name, signalled, expected_errors) in rows {
        // Arrange
        let health = Arc::new(SeatDriverHealth::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(());
        let driver = tokio::spawn(run_seat_driver(
            CountingJob {
                sweeps: Arc::default(),
            },
            empty_router(),
            shutdown_rx,
            health.clone(),
        ));

        // Act
        let ((), events) = with_capture(async {
            settle().await;
            if signalled {
                shutdown_tx.send(()).unwrap();
            }
            drop(shutdown_tx);
            driver.await.unwrap();
        })
        .await;

        // Assert
        let errors = events
            .iter()
            .filter(|event| {
                event.level == tracing::Level::ERROR && event.target.ends_with("seat_driver")
            })
            .count();
        assert_eq!(errors, expected_errors, "{name}");
        assert!(!health.snapshot().running, "{name}");
    }
}

/// How the reload pipeline under test meets the usage poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollWiring {
    /// No credential store: neither driver is spawned.
    NoStore,
    /// A credential store: both drivers run.
    Store,
    /// A credential store, but the poll's HTTP client cannot be built.
    StoreClientBuildFails,
    /// A credential store, then a second poll spawn on the same daemon.
    StoreSecondPollSpawn,
}

/// What one row of the reload-pipeline lifecycle test observed.
struct PipelineRun {
    extra_handles: usize,
    refresh_running: bool,
    poll_running: bool,
    poll_state_published: bool,
    second_spawn_started: bool,
    poll_errors: usize,
}

/// Run the reload pipeline as `wiring` says over a real usage writer, read
/// both drivers while it runs, then stop it and drain the writer.
/// `baseline_handles` is the pipeline's task count without a store.
async fn run_pipeline(wiring: PollWiring, baseline_handles: usize) -> PipelineRun {
    let rig = Rig::new(&[], ScriptedRefresh::Mint("unused".into())).await;
    let meta = Arc::new(crate::handlers::status::DaemonMeta::new(
        "127.0.0.1:0".into(),
    ));
    let secrets: Arc<dyn SecretStore> = rig.store.clone();
    let (shutdown_tx, shutdown_rx) = watch::channel(());
    let (usage, writer) = start_writer(
        rig.config.usage.db_path.clone(),
        routectl_usage::CHANNEL_CAPACITY,
        0,
    );
    let with_store = wiring != PollWiring::NoStore;

    let (run, events) = with_capture(async {
        let client_fails = (wiring == PollWiring::StoreClientBuildFails)
            .then(crate::server::usage_poll::client_build_failure::arm);
        let mut handles = spawn_reload_pipeline(
            rig.config.clone(),
            None,
            with_store.then(|| rig.store.clone()),
            secrets,
            rig.swap.clone(),
            Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            usage.clone(),
            shutdown_rx.clone(),
            meta.clone(),
        );
        drop(client_fails);
        let extra_handles = handles.len().saturating_sub(baseline_handles);
        let second = (wiring == PollWiring::StoreSecondPollSpawn)
            .then(|| {
                crate::server::usage_poll::spawn_usage_poll_driver(
                    &rig.store,
                    &usage,
                    &rig.swap,
                    &shutdown_rx,
                    &meta,
                )
            })
            .flatten();
        let second_spawn_started = second.is_some();
        handles.extend(second);
        drop(usage);
        settle().await;
        let refresh_running = meta.seat_driver_health().snapshot().running;
        let poll_running = meta.usage_poll_driver_health().snapshot().running;
        let status = crate::handlers::status::StatusState::from_app(
            &crate::server::AppState::for_test(rig.swap.clone()),
            None,
            meta.clone(),
        );
        let poll_state_published = status.daemon_meta.usage_poll_state().is_some();
        shutdown_tx.send(()).unwrap();
        await_reload_tasks(handles).await;
        (
            extra_handles,
            refresh_running,
            poll_running,
            poll_state_published,
            second_spawn_started,
        )
    })
    .await;
    drain_usage_writer_strict(writer).await;
    let (extra_handles, refresh_running, poll_running, poll_state_published, second_spawn_started) =
        run;
    assert!(
        !meta.seat_driver_health().snapshot().running
            && !meta.usage_poll_driver_health().snapshot().running,
        "{wiring:?}: both drivers stopped once the pipeline is joined"
    );
    PipelineRun {
        extra_handles,
        refresh_running,
        poll_running,
        poll_state_published,
        second_spawn_started,
        poll_errors: events
            .iter()
            .filter(|event| {
                event.level == tracing::Level::ERROR && event.target.ends_with("usage_poll")
            })
            .count(),
    }
}

/// Both background drivers (the refresh and the usage poll) run only with a
/// credential store, each reporting into its own health, and the poll's
/// state is published only when it runs. A poll whose client cannot be
/// built, or a second poll on a daemon that already runs one, is refused
/// with one ERROR and no task, the refresh unaffected. Every row stops its
/// drivers and drains a real usage writer, so no refused poll keeps a usage
/// handle alive. The seat has no stored login, so the poll has no token to
/// send whatever it finds due.
#[tokio::test]
#[serial_test::serial]
async fn the_reload_pipeline_runs_both_drivers_only_with_a_credential_store_and_joins_them() {
    // (wiring, extra tasks, refresh, poll, poll state, poll ERRORs)
    let rows = [
        (PollWiring::NoStore, 0, false, false, false, 0),
        (PollWiring::Store, 2, true, true, true, 0),
        (PollWiring::StoreClientBuildFails, 1, true, false, false, 1),
        (PollWiring::StoreSecondPollSpawn, 2, true, true, true, 1),
    ];
    let baseline_handles = {
        let rig = Rig::new(&[], ScriptedRefresh::Mint("unused".into())).await;
        let (shutdown_tx, shutdown_rx) = watch::channel(());
        let handles = spawn_reload_pipeline(
            rig.config.clone(),
            None,
            None,
            rig.store.clone(),
            rig.swap.clone(),
            Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            routectl_usage::handle_with_closed_channel(),
            shutdown_rx,
            Arc::new(crate::handlers::status::DaemonMeta::new(
                "127.0.0.1:0".into(),
            )),
        );
        let count = handles.len();
        shutdown_tx.send(()).unwrap();
        await_reload_tasks(handles).await;
        count
    };
    for (wiring, extra_handles, refresh, poll, poll_state, poll_errors) in rows {
        // Act
        let run = run_pipeline(wiring, baseline_handles).await;

        // Assert
        assert_eq!(
            run.extra_handles, extra_handles,
            "{wiring:?}: tasks spawned"
        );
        assert_eq!(run.refresh_running, refresh, "{wiring:?}: refresh driver");
        assert_eq!(run.poll_running, poll, "{wiring:?}: usage poll driver");
        assert_eq!(
            run.poll_state_published, poll_state,
            "{wiring:?}: poll state"
        );
        assert!(!run.second_spawn_started, "{wiring:?}: a second poll task");
        assert_eq!(run.poll_errors, poll_errors, "{wiring:?}: poll ERRORs");
    }
}

/// Each driver writes only its own health: a sweep recorded by the refresh
/// driver leaves the poll driver's health untouched, and the reverse.
#[test]
fn each_driver_health_is_its_own() {
    let meta = crate::handlers::status::DaemonMeta::new("127.0.0.1:0".into());

    meta.seat_driver_health().record_two_sweeps_for_tests(1, 0);

    assert_eq!(meta.seat_driver_health().snapshot().sweeps, 2);
    assert_eq!(
        meta.usage_poll_driver_health().snapshot(),
        SeatDriverHealth::default().snapshot()
    );
    meta.usage_poll_driver_health()
        .record_two_sweeps_for_tests(3, 0);
    assert_eq!(meta.usage_poll_driver_health().snapshot().transient, 3);
    assert_eq!(meta.seat_driver_health().snapshot().transient, 1);
}

#[tokio::test]
#[serial_test::serial]
async fn the_driver_renews_a_pool_login_whose_router_was_built_during_an_outage() {
    // Arrange: building a pool reads each member's credential.
    let failing = ScriptedRefresh::TokenEndpoint(503);
    let rig = Rig::new(&[(SEAT_A, "tok-a", due_soon())], failing).await;
    rig.store.set_cooldown_clock_for_tests(1_000);
    let pooled = rig_config_text().replace("provider = \"seat_a\"", "provider = \"the-pool\"")
        + "\n[pools.the-pool]\nmembers = [\"seat_a\"]\n";
    rig.swap_config(&pooled).await;
    let login = SecretRef::parse("oauth://anthropic#a").expect("ref");
    let is_placeholder = rig.swap.load().is_placeholder_account(SEAT_A);
    let during = rig.store.get(&login).await.ok();
    rig.sweep().await;
    let failure = rig.seat_a_failure().map(|failure| failure.token);

    // Act
    rig.flow
        .set_script(ScriptedRefresh::Mint("tok-a-new".into()));
    rig.store.set_cooldown_clock_for_tests(1_005);
    rig.sweep().await;

    // Assert
    assert!(!is_placeholder);
    assert_eq!(during.as_deref(), Some("tok-a"));
    assert_eq!(failure, Some("transient"), "the failure stays on record");
    assert!(rig.seat_a_failure().is_none());
    assert_eq!(rig.flow.post_count(), 2);
    let renewed = rig.store.get(&login).await.ok();
    assert_eq!(renewed.as_deref(), Some("tok-a-new"));
}

/// Longer than two attempts to save, and an attempt.
const HELD_FOR: Duration = Duration::from_millis(900);
const ATTEMPT: Duration = Duration::from_millis(300);
const SEAT_B: &str = "anthropic#b";

/// Another process keeps the credentials file locked. No login can be saved
/// meanwhile, so the check of each ends with its token call made and the new
/// token waiting, in one attempt or at once, and none is marked: the renewed
/// tokens exist and are used once the file is free.
#[tokio::test]
#[serial_test::serial]
async fn a_login_that_waits_to_be_saved_does_not_stop_the_check_of_the_next() {
    for (case, expires_at, attempts) in [("due", due_soon(), 0), ("expired", expired(), 1)] {
        // Arrange
        let mints = ScriptedRefresh::Mint("tok-new".into());
        let seats = [(SEAT_A, "tok-a", expires_at), (SEAT_B, "tok-b", due_soon())];
        let rig = Rig::new(&seats, mints).await;
        let text = rig_config_text()
            + "\n[providers.seat_b]\nformat = \"anthropic-messages\"\n\
               base_url = \"https://api.anthropic.com\"\n\
               credential = \"oauth://anthropic#b\"\nauth = \"bearer\"\n\n\
               [models.claude-b]\nprovider = \"seat_b\"\nupstream = \"claude-sonnet-4-6\"\n";
        rig.swap_config(&text).await;
        rig.store.set_lock_wait_for_tests(ATTEMPT);
        let lock = std::fs::File::create(rig.creds.with_file_name("credentials.json.lock"))
            .expect("the lock file");
        lock.lock().expect("lock");
        let started = Instant::now();

        // Act
        let mut sweeps = Vec::new();
        for _ in 0..2 {
            let at = Instant::now();
            let sweep = tokio::time::timeout(HELD_FOR * 3, rig.sweep()).await;
            assert!(sweep.is_ok(), "{case}: the check waits for the holder");
            sweeps.push(at.elapsed());
        }
        let marks = [rig.unusable("claude-a"), rig.unusable("claude-b")];
        let failures: Vec<_> = rig.failures().values().map(|f| f.token).collect();
        let calls = rig.flow.post_count();
        tokio::time::sleep(HELD_FOR.saturating_sub(started.elapsed())).await;
        drop(lock);
        let is_saved = || async {
            let stored = rig.store.list().await;
            stored
                .iter()
                .all(|(_, login)| login.access_token.expose() == "tok-new")
        };
        tokio::time::timeout(HELD_FOR * 5, async {
            while !is_saved().await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("both are saved");
        rig.sweep().await;

        // Assert
        assert!(
            sweeps[0] < ATTEMPT * attempts + ATTEMPT / 2,
            "{case}: {sweeps:?}"
        );
        assert!(sweeps[1] < ATTEMPT / 2, "{case}: {sweeps:?}");
        assert_eq!(calls, 2, "{case}: one for each login");
        assert_eq!(marks, [None, None], "{case}");
        assert_eq!(failures, ["transient"; 2], "{case}");
        assert!(rig.failures().is_empty(), "{case}: nothing is left behind");
        assert_eq!(rig.flow.post_count(), 2, "{case}");
    }
}
