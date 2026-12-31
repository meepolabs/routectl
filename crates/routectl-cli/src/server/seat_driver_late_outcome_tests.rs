//! A renewal still under way when its login is logged out. What it ends in
//! says nothing about the login stored next, also when no router can be
//! rebuilt for either change.

use super::*;
use crate::server::secrets::CompositeStore;
use routectl_auth::oauth::testing::TokenEndpoint;
use tokio::sync::Notify;

/// The key of a model an alias needs: no router builds while it is unset.
const KEY_ENV: &str = "ROUTECTL_LATE_OUTCOME_TEST_KEY";
const LOGGED_OUT: [Option<UnusableCause>; 2] = [Some(UnusableCause::NotLoggedIn); 2];

/// Gives its answer once it is let go.
#[derive(Debug)]
struct HeldAnswer {
    answer: ScriptedRefresh,
    asked: Notify,
    let_go: Notify,
}

#[async_trait::async_trait]
impl TokenEndpoint for HeldAnswer {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        self.asked.notify_one();
        self.let_go.notified().await;
        self.answer.clone()
    }
}

fn secrets_of(store: &OAuthStore) -> Arc<dyn SecretStore> {
    Arc::new(CompositeStore::with_oauth(
        routectl_auth::MemoryStore::new(),
        store.clone(),
    ))
}

async fn rig_over(flow: ScriptedRefreshFlow, expires_at: u64) -> Rig {
    rig_with(flow, expires_at, "").await
}

/// [`rig_over`] with `extra` config text.
async fn rig_with(flow: ScriptedRefreshFlow, expires_at: u64, extra: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let creds = dir.path().join("routectl").join("credentials.json");
    write_credentials(&creds, &[(SEAT_A, "tok-old", expires_at)]);
    let flow = Arc::new(flow);
    let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
        .await
        .expect("open the scripted store");
    let text = rig_config_text()
        + extra
        + &format!(
            "\n[providers.keyed]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:9\"\n\
             credential = \"env://{KEY_ENV}\"\nauth = \"bearer\"\n\n\
             [models.m-key]\nprovider = \"keyed\"\nupstream = \"u\"\n\n\
             [aliases]\nfast = \"m-key\"\n"
        );
    let mut config = routectl_router::parse_config(&text).expect("fixture parses");
    let usage_dir = isolate_usage_db(&mut config);
    let config = Arc::new(config);
    let router = build_router_from_config(config.clone(), secrets_of(&store))
        .await
        .expect("router builds");
    Rig {
        creds,
        flow,
        store: Arc::new(store),
        config,
        swap: Arc::new(ArcSwap::from_pointee(router)),
        health: SeatDriverHealth::default(),
        _usage_dir: usage_dir,
        _xdg: xdg,
        _dir: dir,
    }
}

impl Rig {
    /// Store `logins` and reload; the rebuild fails if `fails`.
    async fn store_and_reload(&self, logins: &[(&str, &str, u64)], fails: bool) {
        let _key = (!fails).then(|| ScopedEnv::set(KEY_ENV, "test-key"));
        write_credentials(&self.creds, logins);
        let before = self.swap.load_full();
        handle_credentials_reload(
            &Some(self.store.clone()),
            &self.config,
            secrets_of(&self.store),
            &self.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            ReadCause::FileEvent,
        )
        .await;
        let is_same = Arc::ptr_eq(&before, &self.swap.load_full());
        assert_eq!(is_same, fails, "premise: whether the rebuild fails");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_renewal_that_outlives_its_login_changes_neither_the_logout_nor_the_next_login() {
    let refused = ScriptedRefresh::RefreshExpired;
    let renewed = ScriptedRefresh::Mint("tok-late".into());
    let mut mismatches = Vec::new();
    for answer in [&refused, &renewed] {
        for logout_fails in [false, true] {
            // Arrange
            let endpoint = Arc::new(HeldAnswer {
                answer: answer.clone(),
                asked: Notify::new(),
                let_go: Notify::new(),
            });
            let key = ScopedEnv::set(KEY_ENV, "test-key");
            let flow = ScriptedRefreshFlow::answered_by(endpoint.clone());
            let rig = Arc::new(rig_over(flow, expired()).await);
            drop(key);
            let sweeping = tokio::spawn({
                let rig = rig.clone();
                async move { rig.sweep().await }
            });
            endpoint.asked.notified().await;

            // Act
            rig.store_and_reload(&[], logout_fails).await;
            endpoint.let_go.notify_one();
            sweeping.await.expect("ends");
            let after_the_answer = rig.seat_a_marks();
            rig.store_and_reload(&[(SEAT_A, "tok-new", far_off())], true)
                .await;

            // Assert
            let seen = (after_the_answer, rig.seat_a_marks(), rig.seat_a_admits());
            if seen != (LOGGED_OUT.to_vec(), vec![None; 2], vec![true; 2]) {
                mismatches.push(format!(
                    "{answer:?}, the rebuild at the logout fails: {logout_fails}: {seen:?}"
                ));
            }
            assert_eq!(rig.flow.post_count(), 1, "{answer:?}: premise");
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// The logout is found by the read at the start of the file's watch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_renewal_that_outlives_a_login_logged_out_during_the_start_changes_nothing() {
    let renewed = ScriptedRefresh::Mint("tok-late".into());
    for answer in [ScriptedRefresh::RefreshExpired, renewed] {
        for rebuild_fails in [false, true] {
            // Arrange
            let endpoint = Arc::new(HeldAnswer {
                answer: answer.clone(),
                asked: Notify::new(),
                let_go: Notify::new(),
            });
            let key = ScopedEnv::set(KEY_ENV, "test-key");
            let flow = ScriptedRefreshFlow::answered_by(endpoint.clone());
            let rig = Arc::new(rig_over(flow, expired()).await);
            assert_eq!(rig.seat_a_marks(), [None; 2], "premise: it is stored");
            let sweeping = tokio::spawn({
                let rig = rig.clone();
                async move { rig.sweep().await }
            });
            endpoint.asked.notified().await;
            write_credentials(&rig.creds, &[]);
            let key = (!rebuild_fails).then_some(key);
            let before = rig.swap.load_full();

            // Act
            let (stop, stopped) = watch::channel(());
            let tasks = spawn_reload_pipeline(
                rig.config.clone(),
                None,
                Some(rig.store.clone()),
                secrets_of(&rig.store),
                rig.swap.clone(),
                Arc::new(ArcSwap::from_pointee(ActivationState::default())),
                routectl_usage::handle_with_closed_channel(),
                stopped,
                Arc::new(crate::handlers::status::DaemonMeta::new(
                    "127.0.0.1:0".into(),
                )),
            );
            let is_applied = async {
                while rig.seat_a_marks() != LOGGED_OUT
                    || Arc::ptr_eq(&before, &rig.swap.load_full()) != rebuild_fails
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(10), is_applied)
                .await
                .expect("the start read finds the logout");
            endpoint.let_go.notify_one();
            sweeping.await.expect("ends");
            stop.send(()).expect("tasks run");
            await_reload_tasks(tasks).await;

            // Assert
            let case = format!("{answer:?}, the rebuild fails: {rebuild_fails}");
            assert_eq!(rig.seat_a_marks(), LOGGED_OUT, "{case}");
            assert_eq!(rig.flow.post_count(), 1, "{case}: the held call alone");
            drop(key);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_new_login_ends_the_revoked_mark_of_the_one_logged_out_before_it() {
    // Arrange
    let key = ScopedEnv::set(KEY_ENV, "test-key");
    let rig = rig_over(
        ScriptedRefreshFlow::new(ScriptedRefresh::RefreshExpired),
        expired(),
    )
    .await;
    drop(key);
    rig.sweep().await;
    let revoked = rig.seat_a_marks();

    // Act
    rig.store_and_reload(&[], false).await;
    let logged_out = rig.seat_a_marks();
    rig.store_and_reload(&[(SEAT_A, "tok-new", far_off())], true)
        .await;

    // Assert
    assert_eq!(revoked, [Some(UnusableCause::Revoked); 2], "premise");
    assert_eq!(logged_out, LOGGED_OUT);
    assert_eq!(rig.seat_a_marks(), [None, None]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_logout_voids_what_is_under_way_for_a_login_already_found_missing() {
    // Arrange
    let key = ScopedEnv::set(KEY_ENV, "test-key");
    let rig = rig_over(
        ScriptedRefreshFlow::new(ScriptedRefresh::RefreshExpired),
        far_off(),
    )
    .await;
    drop(key);
    let live = rig.swap.load_full();
    let before = live.acquire_credential_generation(SEAT_A);
    let _ = live.mark_credential_unusable(SEAT_A, UnusableCause::NotLoggedIn, Some(before));

    // Act
    rig.store_and_reload(&[], true).await;
    let late = live.mark_credential_unusable(SEAT_A, UnusableCause::Revoked, Some(before));

    // Assert
    assert_eq!(late, MarkOutcome::Stale);
    assert_eq!(rig.seat_a_marks(), LOGGED_OUT);
}

/// Fails the first renewal, the one of the start, and holds the next one.
#[derive(Debug)]
struct DownThenHeld {
    calls: AtomicUsize,
    held: HeldAnswer,
}

#[async_trait::async_trait]
impl TokenEndpoint for DownThenHeld {
    async fn answer(&self, token: &str) -> ScriptedRefresh {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return ScriptedRefresh::Transient;
        }
        self.held.answer(token).await
    }
}

const POOL_ON_SEAT_A: &str = "\n[pools.team]\nmembers = [\"seat_a\"]\n\n\
     [models.m-pool]\nprovider = \"team\"\nupstream = \"u\"\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_renewal_that_outlives_the_login_of_a_placeholder_marks_nothing() {
    let refused = ScriptedRefresh::RefreshExpired;
    let renewed = ScriptedRefresh::Mint("tok-late".into());
    let mut mismatches = Vec::new();
    for (answer, logout_fails, sign_in_fails) in [
        (&refused, false, false),
        (&refused, false, true),
        (&refused, true, false),
        (&refused, true, true),
        (&renewed, true, true),
    ] {
        // Arrange
        let endpoint = Arc::new(DownThenHeld {
            calls: AtomicUsize::new(0),
            held: HeldAnswer {
                answer: answer.clone(),
                asked: Notify::new(),
                let_go: Notify::new(),
            },
        });
        let key = ScopedEnv::set(KEY_ENV, "test-key");
        let flow = ScriptedRefreshFlow::answered_by(endpoint.clone());
        let rig = Arc::new(rig_with(flow, expired(), POOL_ON_SEAT_A).await);
        drop(key);
        assert!(rig.swap.load().is_placeholder_account(SEAT_A), "premise");
        rig.store.set_cooldown_clock_for_tests(unix_now() + 100);
        let sweeping = tokio::spawn({
            let rig = rig.clone();
            async move { rig.sweep().await }
        });
        endpoint.held.asked.notified().await;

        // Act
        rig.store_and_reload(&[], logout_fails).await;
        let logged_out = rig.seat_a_marks();
        endpoint.held.let_go.notify_one();
        sweeping.await.expect("ends");
        let after_the_answer = rig.seat_a_marks();
        rig.store_and_reload(&[(SEAT_A, "tok-new", far_off())], sign_in_fails)
            .await;
        let signed_in = rig.seat_a_marks();

        // Assert: a login only a rebuild takes in is not a refused one.
        let cause = if logout_fails {
            UnusableCause::Unreadable
        } else {
            UnusableCause::NotLoggedIn
        };
        let until_a_rebuild = sign_in_fails.then_some(cause);
        let seen = (logged_out, after_the_answer, signed_in);
        let expected = (
            vec![Some(cause); 2],
            vec![Some(cause); 2],
            vec![until_a_rebuild; 2],
        );
        if seen != expected {
            mismatches.push(format!(
                "{answer:?}, logout fails: {logout_fails}, sign-in fails: {sign_in_fails}: {seen:?}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
