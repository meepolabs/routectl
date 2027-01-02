//! A model outside any pool on a login that is not stored, or whose file
//! cannot be read: what the page says and what a request gets after a start
//! and after each kind of reload, and how many token calls that costs.

use super::*;
use crate::server::seat_driver::SeatJob as _;
use crate::server::usage_poll::UsagePollJob;
use routectl_router::runtime_state::UnusableCause;

fn pool_on_the_healthy_login() -> String {
    "[pools.team]\nmembers = [\"seat-a\"]\n\n".to_string() + &model("m-pool", "team")
}

const DAMAGED: &str = "{\"schema_version\": 1,";
const XAI: &str = "xai";
const KEY_ENV: &str = "ROUTECTL_UNSTORED_LOGIN_TEST_KEY";
const NOT_LOGGED_IN: &str = "Not logged in, for under 1 min";
const UNREADABLE: &str = "Credential cannot be read, for under 1 min";

/// An entry on the xAI login and the models `names` on it.
fn xai_models(names: &[&str]) -> String {
    let entry = "[providers.login-x]\nformat = \"openai-chat\"\n\
                 base_url = \"https://api.x.ai/v1\"\nauth = \"bearer\"\n\
                 credential = \"oauth://xai\"\n\n";
    names.iter().fold(entry.to_string(), |text, name| {
        text + &model(name, "login-x")
    })
}

fn save(rig: &Rig, logins: &[Login]) {
    write_private(&rig.credentials(), &credentials_text(logins, "tok-2"));
}

impl Surface {
    /// The credential state and cause Accounts gives `account`.
    async fn login(&self, account: &str) -> (String, String) {
        let accounts = self.get("/status/accounts").await;
        let rows = accounts["data"]["accounts"].as_array().expect("accounts");
        let row = rows
            .iter()
            .find(|row| row["account"] == account)
            .unwrap_or_else(|| panic!("no row for {account}: {accounts}"));
        let credential = &row["credential"];
        let cause = credential["cause"].as_str().unwrap_or_default();
        (text(&credential["state"]), cause.to_string())
    }
}

impl Surface {
    /// How the usage poll treats `account`, and whether it has a due time.
    async fn poll_of(&self, account: &str) -> (String, bool) {
        let accounts = self.get("/status/accounts").await;
        let rows = accounts["data"]["accounts"].as_array().expect("accounts");
        let row = rows
            .iter()
            .find(|row| row["account"] == account)
            .unwrap_or_else(|| panic!("no row for {account}: {accounts}"));
        let poll = &row["poll"];
        (text(&poll["applicability"]), poll["next_due_ms"].is_i64())
    }
}

fn unusable(cause: &str) -> (String, String) {
    ("unusable".to_string(), cause.to_string())
}

fn usable() -> (String, String) {
    ("usable".to_string(), String::new())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_config_reload_lists_the_missing_login_of_a_new_model_until_the_sign_in() {
    // Arrange
    let mut rig = Rig::with_logins("", &[HEALTHY_LOGIN])
        .await
        .expect("starts");
    let surface = Surface::over(&rig);
    assert_eq!(surface.verdict().await, HEALTHY_VERDICT, "premise");

    // Act
    rig.reload_config(&xai_models(&["m-x", "m-y"])).await;
    let after_reload = (surface.login(XAI).await, surface.verdict().await);
    let since = surface.items().await.first().map(|i| i["since_ms"].clone());
    rig.reload_config(&xai_models(&["m-x"])).await;
    let since_later = surface.items().await.first().map(|i| i["since_ms"].clone());
    save(&rig, &[HEALTHY_LOGIN, (XAI, None)]);
    rig.reload_credentials().await;

    // Assert
    let verdict = format!("login-x: {NOT_LOGGED_IN}");
    assert_eq!(after_reload, (unusable(NOT_LOGGED_IN), verdict));
    let ms = |since: Option<Value>| since.and_then(|since| since.as_i64()).expect("a time");
    let moved = ms(since_later) - ms(since);
    assert!(moved.abs() < 5, "the mark keeps its time: {moved} ms");
    assert_eq!(surface.login(XAI).await, usable());
    assert_eq!(surface.verdict().await, HEALTHY_VERDICT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_logout_lists_the_login_and_the_next_sign_in_ends_it() {
    // Arrange
    let logins = [HEALTHY_LOGIN, (XAI, None)];
    let rig = Rig::with_logins(&xai_models(&["m-x"]), &logins)
        .await
        .expect("starts");
    let surface = Surface::over(&rig);
    assert_eq!(surface.login(XAI).await, usable(), "premise");

    // Act
    save(&rig, &[HEALTHY_LOGIN]);
    rig.reload_credentials().await;
    let logged_out = surface.login(XAI).await;
    save(&rig, &logins);
    rig.reload_credentials().await;

    // Assert
    assert_eq!(logged_out, unusable(NOT_LOGGED_IN));
    assert_eq!(surface.login(XAI).await, usable());
}

/// The file holds the healthy login's model outside any pool, and, where the
/// row says so, a pool on the same login.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_damaged_file_lists_its_logins_until_the_repair_says_what_it_holds() {
    let pooled = pool_on_the_healthy_login();
    let repairs: [(&str, &[Login], (String, String)); 3] = [
        ("with the login", &[HEALTHY_LOGIN], usable()),
        (
            "with another login",
            &[(XAI, None)],
            unusable(NOT_LOGGED_IN),
        ),
        ("with no login", &[], unusable(NOT_LOGGED_IN)),
    ];
    for (layout, extra) in [("direct", String::new()), ("and in a pool", pooled)] {
        for (repair, logins, expected) in &repairs {
            // Arrange
            let case = format!("{layout}, repaired {repair}");
            let rig = Rig::start(&extra, |path| write_private(path, DAMAGED))
                .await
                .expect("starts");
            let surface = Surface::over(&rig);

            // Act
            let damaged = (surface.login("anthropic#a").await, surface.verdict().await);
            save(&rig, logins);
            rig.reload_credentials().await;

            // Assert
            assert_eq!(damaged.0, unusable(UNREADABLE), "{case}");
            assert_ne!(damaged.1, HEALTHY_VERDICT, "{case}");
            assert_eq!(surface.login("anthropic#a").await, *expected, "{case}");
        }
    }
}

/// The login in memory goes on answering requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_file_damaged_after_the_start_leaves_the_login_in_memory_usable() {
    // Arrange
    let mut rig = Rig::with_logins("", &[HEALTHY_LOGIN])
        .await
        .expect("starts");
    let surface = Surface::over(&rig);

    // Act
    write_private(&rig.credentials(), DAMAGED);
    rig.reload_credentials().await;
    let after_damage = surface.login("anthropic#a").await;
    rig.reload_config("").await;

    // Assert
    assert_eq!(after_damage, usable());
    assert_eq!(surface.login("anthropic#a").await, usable());
}

/// A model whose key comes from [`KEY_ENV`], and an alias that needs it: the
/// router does not build while the variable is unset.
fn needs_the_key() -> String {
    chat_entry("keyed", &format!("env://{KEY_ENV}"))
        + &model("m-key", "keyed")
        + "[aliases]\nfast = \"m-key\"\n"
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_rejected_config_reload_marks_nothing_on_the_live_router() {
    // Arrange
    let rig = Rig::with_logins("", &[HEALTHY_LOGIN])
        .await
        .expect("starts");
    let served = rig.swap.load_full();

    // Act
    let extra = xai_models(&["m-x"]) + &needs_the_key();
    let reloaded = rig.try_reload_config(&extra).await;

    // Assert
    assert!(matches!(reloaded, Err(ReloadFailure::RouterBuildFailed)));
    assert!(Arc::ptr_eq(&served, &rig.swap.load_full()));
    assert!(!served.has_credential_record_for_tests(XAI));
}

/// The router that serves reads its token per request, so it can use the new
/// login although no router with it could be built.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_sign_in_ends_the_mark_although_the_rebuild_fails() {
    // Arrange
    let key = ScopedEnv::set(KEY_ENV, "test-key");
    let extra = xai_models(&["m-x"]) + &needs_the_key();
    let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
        .await
        .expect("starts");
    drop(key);
    let served = rig.swap.load_full();
    let surface = Surface::over(&rig);
    let before = surface.login(XAI).await;

    // Act
    save(&rig, &[HEALTHY_LOGIN, (XAI, None)]);
    rig.reload_credentials().await;

    // Assert
    assert_eq!(before, unusable(NOT_LOGGED_IN));
    assert!(
        Arc::ptr_eq(&served, &rig.swap.load_full()),
        "premise: the rebuild failed"
    );
    assert_eq!(surface.login(XAI).await, usable());
}

/// A stored record says nothing about a refused or an expired login, whether
/// the login is in a pool or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_reload_keeps_a_mark_that_a_stored_login_does_not_disprove() {
    let rows = [
        (UnusableCause::Revoked, "Login revoked by the provider"),
        (UnusableCause::Expired, "Login expired"),
    ];
    for extra in [String::new(), pool_on_the_healthy_login()] {
        for (cause, words) in rows {
            // Arrange
            let mut rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
                .await
                .expect("starts");
            let surface = Surface::over(&rig);
            let router = rig.swap.load_full();
            let _ = router.mark_credential_unusable("anthropic#a", cause, None);
            let marked = unusable(&format!("{words}, for under 1 min"));

            // Act
            rig.reload_credentials().await;
            let after_credentials = surface.login("anthropic#a").await;
            rig.reload_config(&extra).await;

            // Assert
            assert_eq!(after_credentials, marked, "{extra}");
            assert_eq!(surface.login("anthropic#a").await, marked, "{extra}");
        }
    }
}

/// The router goes on serving with what it was built from, except for the
/// login that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_logout_whose_rebuild_fails_marks_that_login_alone() {
    const LEAVING: &str = "anthropic#b";
    let entry = "[providers.seat-b]\nformat = \"anthropic-messages\"\n\
                 base_url = \"https://api.anthropic.com\"\nauth = \"bearer\"\n\
                 credential = \"oauth://anthropic#b\"\n\n"
        .to_string();
    let in_a_pool = "[pools.team]\nmembers = [\"seat-b\", \"seat-a\"]\n\n".to_string()
        + &model("m-pool", "team");
    for layout in [String::new(), in_a_pool] {
        // Arrange
        let key = ScopedEnv::set(KEY_ENV, "test-key");
        let extra = entry.clone() + &model("m-b", "seat-b") + &layout + &needs_the_key();
        let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN, (LEAVING, None)])
            .await
            .expect("starts");
        drop(key);
        let served = rig.swap.load_full();
        assert!(served.park_credential_for_tests(
            HEALTHY,
            routectl_core::UpstreamReason::CredentialInvalid,
            Instant::now() + std::time::Duration::from_mins(10),
        ));
        let surface = Surface::over(&rig);
        assert_eq!(surface.login("anthropic#a").await.0, "parked", "premise");

        // Act: the other login's record stays as it is.
        let text = std::fs::read_to_string(rig.credentials()).expect("read");
        let mut doc: Value = serde_json::from_str(&text).expect("JSON");
        let logins = doc["providers"].as_object_mut().expect("logins");
        logins.remove(LEAVING).expect("a stored login");
        write_private(&rig.credentials(), &doc.to_string());
        rig.reload_credentials().await;

        // Assert
        assert!(
            Arc::ptr_eq(&served, &rig.swap.load_full()),
            "premise: the rebuild failed"
        );
        assert_eq!(surface.login(LEAVING).await, unusable(NOT_LOGGED_IN));
        assert_eq!(surface.login("anthropic#a").await.0, "parked");
    }
}

/// `m-x` and `m-y` are on the missing login, which is also in a pool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_request_goes_past_a_missing_login_to_the_target_that_can_serve() {
    // Arrange
    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "id": "c1", "object": "chat.completion", "created": 1, "model": "gpt-5",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "served"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })))
        .mount(&upstream)
        .await;
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    let extra = xai_models(&["m-x", "m-y"])
        + "[pools.team]\nmembers = [\"login-x\"]\n\n"
        + &model("m-pool", "team")
        + &chat_entry("keyed", &format!("env://{KEY_ENV}"))
            .replace("http://127.0.0.1:9", &upstream.uri())
        + &model("m-ok", "keyed")
        + "[aliases]\nchain = [\"m-x\", \"m-pool\", \"m-y\", \"m-ok\"]\n\
           dead = [\"m-x\", \"m-pool\", \"m-y\"]\n";
    let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
        .await
        .expect("starts");

    // Act
    let (served, body) = rig.send(Client::Chat, "chain", false).await;
    let (refused, refusal) = rig.send(Client::Chat, "dead", false).await;

    // Assert
    assert_eq!(served, StatusCode::OK, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], "served");
    assert_eq!(refused, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refusal["error"]["type"], "credential_unusable", "{refusal}");
}

/// The rebuild after the repair failed, so the model still waits for one. A
/// change of the file asks for it again, the renewal of a login does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_unsaved_renewal_asks_for_no_rebuild_for_a_model_that_did_not_load() {
    for (cause, expected) in [(ReadCause::UnsavedRenewal, 0), (ReadCause::FileEvent, 1)] {
        // Arrange
        let key = ScopedEnv::set(KEY_ENV, "test-key");
        let extra = one_codex_model("credential = \"oauth://codex\"") + &needs_the_key();
        let rig = Rig::start(&extra, |path| write_private(path, DAMAGED))
            .await
            .expect("starts");
        drop(key);
        save(&rig, &[HEALTHY_LOGIN, ("codex", WITH_ID)]);
        rig.reload_credentials().await;
        let failures = rig.failures();
        assert_eq!(failures.len(), 1, "premise: {failures:?}");
        assert_eq!(failures[0].cause, LoadFailureCause::LoginsUnreadable);

        // Act
        let ((), events) = routectl_testkit::with_capture(quiet(handle_credentials_reload(
            &rig.store.oauth_store(),
            &rig.config,
            Arc::new(rig.store.clone()),
            &rig.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            cause,
        )))
        .await;

        // Assert
        let is_failed_rebuild = "needed a router rebuild, but it failed";
        let rebuilds = events
            .iter()
            .filter(|event| event.message.contains(is_failed_rebuild))
            .count();
        assert_eq!(rebuilds, expected, "{cause:?}");
    }
}

/// An expired login that can be renewed is stored: nothing is wrong with it
/// before a renewal fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_expired_login_is_not_listed_before_anything_renews_it() {
    let missing = (
        unusable(NOT_LOGGED_IN),
        format!("login-x: {NOT_LOGGED_IN}"),
        1,
    );
    let rows: [(&str, &[Login], _); 2] = [
        (
            "expired",
            &[HEALTHY_LOGIN, (XAI, None)],
            (usable(), HEALTHY_VERDICT.to_string(), 0),
        ),
        ("missing", &[HEALTHY_LOGIN], missing),
    ];
    for (case, logins, expected) in rows {
        // Arrange
        let mut doc: Value =
            serde_json::from_str(&credentials_text(logins, "tok-1")).expect("JSON");
        if let Some(login) = doc["providers"].get_mut(XAI) {
            let now = routectl_auth::oauth::unix_now();
            login["expires_at_unix"] = (now - 60).into();
            login["obtained_at_unix"] = (now - 7260).into();
        }
        let stored = doc.to_string();
        let rig = Rig::start(&xai_models(&["m-x"]), |path| write_private(path, &stored))
            .await
            .expect("starts");
        let surface = Surface::over(&rig);

        // Act
        let shown = (
            surface.login(XAI).await,
            surface.verdict().await,
            surface.items().await.len(),
        );

        // Assert
        assert_eq!(shown, expected, "{case}");
        let file = std::fs::read_to_string(rig.credentials()).expect("read");
        assert_eq!(file, stored, "{case}: premise, not renewed");
    }
}

/// Seconds the stored login has left, `None` when it is not stored.
type Left = Option<i64>;

/// Token calls of a start, a config reload and a credentials reload over
/// login `anthropic#a`.
async fn token_calls(left: Left, extra: &str, answers: ScriptedRefresh) -> [u32; 3] {
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let logins: &[Login] = if left.is_some() {
        &[HEALTHY_LOGIN]
    } else {
        &[]
    };
    let mut doc: Value = serde_json::from_str(&credentials_text(logins, "tok-1")).unwrap();
    if let Some(left) = left {
        let expires_at = routectl_auth::oauth::unix_now().saturating_add_signed(left);
        let login = &mut doc["providers"]["anthropic#a"];
        login["expires_at_unix"] = expires_at.into();
        login["obtained_at_unix"] = (expires_at - 7200).into();
    }
    write_private(&credentials_path(&dir), &doc.to_string());
    let flow = Arc::new(ScriptedRefreshFlow::new(answers));
    let store =
        OAuthStore::open_with_scripted_refresh_for_tests(credentials_path(&dir), Arc::clone(&flow))
            .await
            .expect("open");
    let store = Arc::new(store);
    let secrets: Arc<dyn SecretStore> = Arc::new((*store).clone());
    let path = dir.path().join("config.toml");
    std::fs::write(&path, config_text(&dir, extra)).expect("write config");
    let config = Arc::new(parse(&dir, extra));

    let built = quiet(build_router_from_config(config.clone(), secrets.clone())).await;
    let swap = Arc::new(ArcSwap::from_pointee(built.expect("builds")));
    let start = flow.post_count();
    let (usage, writer) = build_usage_writer(&config);
    quiet(handle_config_reload(
        Some(&path),
        &config,
        secrets.clone(),
        &swap,
        &usage,
        &mut never_shutdown(),
    ))
    .await
    .expect("the reload is accepted");
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let config_reload = flow.post_count() - start;
    quiet(handle_credentials_reload(
        &Some(store),
        &config,
        secrets,
        &swap,
        &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
        ReadCause::FileEvent,
    ))
    .await;
    let all = flow.post_count();
    [start, config_reload, all - start - config_reload]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_start_and_a_reload_make_a_token_call_only_for_an_expired_login_in_a_pool() {
    // Arrange
    let pooled = pool_on_the_healthy_login();
    let mints = || ScriptedRefresh::Mint("tok-renewed".into());
    let rows = [
        ("missing", None, mints(), [0, 0, 0]),
        ("valid", Some(3600), mints(), [0, 0, 0]),
        ("expired", Some(-60), mints(), [1, 0, 0]),
        (
            "expired, endpoint down",
            Some(-60),
            ScriptedRefresh::Transient,
            [1, 0, 0],
        ),
    ];
    let mut measured = Vec::new();
    let mut expected = Vec::new();
    for (case, left, answers, calls_in_a_pool) in rows {
        // Act
        let direct = token_calls(left, "", answers.clone()).await;
        let in_a_pool = token_calls(left, &pooled, answers).await;

        measured.push((case, direct, in_a_pool));
        expected.push((case, [0, 0, 0], calls_in_a_pool));
    }

    // Assert
    assert_eq!(measured, expected);
}

/// Each chain has a model on a missing login and one that fails for another
/// reason. The client reads the other reason, wherever it stands in the chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_chain_whose_every_target_fails_answers_with_more_than_the_missing_login() {
    // Arrange
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    let mut extra = xai_models(&["m-x", "m-y"])
        + "[providers.relayed]\nformat = \"anthropic-messages\"\n\
           base_url = \"https://api.anthropic.com\"\nauth = \"bearer\"\n\
           credential = \"forwarded\"\n\n"
        + &model("m-relayed", "relayed");
    let mut aliases =
        "[aliases]\nlogins = [\"m-x\", \"m-y\"]\nrelay-last = [\"m-x\", \"m-relayed\"]\n\
         relay-first = [\"m-relayed\", \"m-x\"]\n"
            .to_string();
    let mut upstreams = Vec::new();
    for status in [400, 429, 503] {
        let upstream = wiremock::MockServer::start().await;
        let refusal = json!({"error": {"message": format!("planted {status}"), "type": "t"}});
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(status).set_body_json(refusal))
            .mount(&upstream)
            .await;
        let entry = format!("up-{status}");
        extra += &chat_entry(&entry, &format!("env://{KEY_ENV}"))
            .replace("http://127.0.0.1:9", &upstream.uri());
        extra += &model(&format!("m-{status}"), &entry);
        aliases += &format!(
            "last-{status} = [\"m-x\", \"m-{status}\"]\n\
             first-{status} = [\"m-{status}\", \"m-x\"]\n"
        );
        upstreams.push(upstream);
    }
    extra = format!("[retry]\nmax_attempts = 1\n\n{extra}{aliases}");
    let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
        .await
        .expect("starts");

    // Act
    let mut answers = Vec::new();
    for chain in [
        "m-x",
        "logins",
        "last-400",
        "first-400",
        "last-429",
        "first-429",
        "last-503",
        "first-503",
        "relay-last",
        "relay-first",
    ] {
        let (status, body) = rig.send(Client::Messages, chain, false).await;
        let error = &body["error"];
        answers.push(format!(
            "{chain}: {} {} {}",
            status.as_u16(),
            text(&error["type"]),
            text(&error["message"])
        ));
    }

    // Assert
    assert_eq!(answers, EXPECTED_ANSWERS, "{answers:#?}");
    for upstream in &upstreams {
        let requests = upstream.received_requests().await.expect("recorded");
        assert_eq!(requests.len(), 2, "one for each of its chains");
    }
}

const EXPECTED_ANSWERS: [&str; 10] = [
    "m-x: 503 credential_unusable no eligible target for this request (reason: \
     credential_unusable); run `routectl doctor` to see why",
    "logins: 503 credential_unusable no eligible target for this request (reason: \
     credential_unusable); run `routectl doctor` to see why",
    "last-400: 400 api_error upstream error (HTTP 400): planted 400",
    "first-400: 400 api_error upstream error (HTTP 400): planted 400",
    "last-429: 429 rate_limit_error upstream error (HTTP 429): planted 429",
    "first-429: 429 rate_limit_error upstream error (HTTP 429): planted 429",
    "last-503: 503 overloaded_error upstream error (HTTP 503): planted 503",
    "first-503: 503 overloaded_error upstream error (HTTP 503): planted 503",
    "relay-last: 400 invalid_request_error validation: forwarded target has no captured client \
     bearer to authenticate this request (reason=missing_forwarded_bearer)",
    "relay-first: 400 invalid_request_error validation: forwarded target has no captured client \
     bearer to authenticate this request (reason=missing_forwarded_bearer)",
];

const REFUSED_BEFORE_EGRESS: &str =
    "forwarded target has no captured client bearer; refusing before egress";

/// The fields of the one line that says why the client got its 400.
#[tokio::test]
#[serial_test::serial]
async fn the_line_of_a_refused_request_names_the_login_passed_over_and_no_healthy_one() {
    let relayed = "[providers.relayed]\nformat = \"anthropic-messages\"\n\
                   base_url = \"https://api.anthropic.com\"\nauth = \"bearer\"\n\
                   credential = \"forwarded\"\n\n"
        .to_string()
        + &model("m-relayed", "relayed");
    let plain = [
        ("reason", "missing_forwarded_bearer"),
        ("credential_source", "forwarded"),
        ("provider_kind", "anthropic-api"),
    ];
    let named = [plain.as_slice(), &[("unusable_login", XAI)]].concat();
    let pooled = "[pools.team]\nmembers = [\"login-x\"]\n\n".to_string() + &model("m-pool", "team");
    let rows = [
        (
            "a missing login first",
            "[\"m-x\", \"m-relayed\"]",
            named.clone(),
        ),
        ("in a pool", "[\"m-pool\", \"m-relayed\"]", named),
        (
            "no login before it",
            "[\"m-relayed\", \"m-x\"]",
            plain.to_vec(),
        ),
    ];
    for (case, chain, expected) in rows {
        for is_streamed in [false, true] {
            // Arrange
            let extra = xai_models(&["m-x"])
                + &pooled
                + &relayed
                + &format!("[aliases]\nchain = {chain}\n");
            let rig = Rig::with_logins(&extra, &[HEALTHY_LOGIN])
                .await
                .expect("starts");

            // Act
            let ((status, _), events) =
                routectl_testkit::with_capture(rig.send(Client::Messages, "chain", is_streamed))
                    .await;

            // Assert
            let at = format!("{case}, streamed: {is_streamed}");
            assert_eq!(status, StatusCode::BAD_REQUEST, "{at}");
            let lines: Vec<_> = events
                .iter()
                .filter(|event| event.message == REFUSED_BEFORE_EGRESS)
                .collect();
            assert_eq!(lines.len(), 1, "{at}: {events:#?}");
            let fields: Vec<_> = lines[0]
                .fields
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            assert_eq!(fields, expected, "{at}");
            assert_eq!(lines[0].level, tracing::Level::WARN, "{at}");
        }
    }
}

/// The start of a daemon logs what its build marked; a reload that finds the
/// same login still missing has nothing new to say.
#[tokio::test]
#[serial_test::serial]
async fn a_missing_login_is_logged_once_at_the_start_and_not_at_each_reload() {
    // Arrange
    let extra = xai_models(&["m-x", "m-y"]);
    let (rig, built) =
        routectl_testkit::with_capture(Rig::with_logins(&extra, &[HEALTHY_LOGIN])).await;
    let mut rig = rig.expect("starts");
    let unusable_seats = |events: &[routectl_testkit::CapturedEvent]| -> Vec<String> {
        events
            .iter()
            .filter(|event| event.field("event") == Some("seat_unusable"))
            .map(|event| {
                format!(
                    "{} {} {}",
                    event.level,
                    event.field("account").unwrap_or_default(),
                    event.field("cause").unwrap_or_default()
                )
            })
            .collect()
    };

    // Act
    let announced = routectl_testkit::capture_events(|| rig.swap.load().log_unusable_seats());
    let ((), reloaded) = routectl_testkit::with_capture(async {
        rig.reload_credentials().await;
        rig.reload_config(&extra).await;
        rig.reload_credentials().await;
    })
    .await;

    // Assert
    assert_eq!(unusable_seats(&built), Vec::<String>::new());
    assert_eq!(unusable_seats(&announced), ["WARN xai not_logged_in"]);
    assert_eq!(unusable_seats(&reloaded), Vec::<String>::new());
}

/// Only the poll's own sweep schedules a login; nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn the_usage_poll_schedules_a_missing_login_once_a_sign_in_is_reloaded() {
    for rebuild_fails in [false, true] {
        // Arrange
        let key = ScopedEnv::set(KEY_ENV, "test-key");
        let rig = Rig::with_logins(&needs_the_key(), &[])
            .await
            .expect("starts");
        let surface = Surface::over(&rig);
        let job = UsagePollJob::new(
            rig.store.oauth_store().expect("a store"),
            Arc::clone(&rig.swap),
        )
        .expect("job");
        assert!(surface.meta.install_usage_poll_state(job.state()).is_ok());
        let _ = job.due(&rig.swap.load_full());
        let missing = surface.poll_of(HEALTHY_LOGIN.0).await;
        let before = rig.swap.load_full();
        let key = (!rebuild_fails).then_some(key);

        // Act
        save(&rig, &[HEALTHY_LOGIN]);
        rig.reload_credentials().await;
        let _ = job.due(&rig.swap.load_full());

        // Assert
        let case = format!("the rebuild fails: {rebuild_fails}");
        let is_same = Arc::ptr_eq(&before, &rig.swap.load_full());
        assert_eq!(is_same, rebuild_fails, "{case}: premise");
        assert_eq!(missing, ("awaiting_login".to_string(), false), "{case}");
        let signed_in = surface.poll_of(HEALTHY_LOGIN.0).await;
        assert_eq!(signed_in, ("polled".to_string(), true), "{case}");
        drop(key);
    }
}

/// The repaired file holds an expired login, which only a build that asks every
/// login of a pool would renew.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn repairing_a_file_damaged_while_routectl_ran_makes_no_token_call() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let stored = credentials_text(&[HEALTHY_LOGIN], "tok-1");
    write_private(&credentials_path(&dir), &stored);
    let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Mint(
        "tok-renewed".into(),
    )));
    let store =
        OAuthStore::open_with_scripted_refresh_for_tests(credentials_path(&dir), Arc::clone(&flow))
            .await
            .expect("open");
    let store = Arc::new(store);
    let secrets: Arc<dyn SecretStore> = Arc::new((*store).clone());
    let config = Arc::new(parse(&dir, &pool_on_the_healthy_login()));
    let built = quiet(build_router_from_config(config.clone(), secrets.clone())).await;
    let swap = Arc::new(ArcSwap::from_pointee(built.expect("builds")));
    let mut repaired: Value = serde_json::from_str(&stored).expect("JSON");
    let login = &mut repaired["providers"]["anthropic#a"];
    let expired_at = routectl_auth::oauth::unix_now() - 60;
    login["expires_at_unix"] = expired_at.into();
    login["obtained_at_unix"] = (expired_at - 7200).into();

    // Act
    for text in [DAMAGED.to_string(), repaired.to_string()] {
        write_private(&credentials_path(&dir), &text);
        quiet(handle_credentials_reload(
            &Some(Arc::clone(&store)),
            &config,
            secrets.clone(),
            &swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            ReadCause::FileEvent,
        ))
        .await;
    }

    // Assert
    let peeked = store.peek_access_token("anthropic#a").await;
    assert_eq!(peeked, routectl_auth::oauth::PeekedAccessToken::NotReady);
    assert_eq!(flow.post_count(), 0);
}
