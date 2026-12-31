//! A stored login whose token refresh fails, end to end: what the client is
//! told, and what doctor reads from the daemon at that moment and prints.

use super::*;
use crate::commands::doctor::daemon_attention::{fetch, render};

const MINUTES_LEFT: i64 = 240;
const ATTEMPT: Duration = Duration::from_millis(300);
/// What a client reads when a stored login is why its request failed.
const LOGIN_FAILED: &str =
    "auth error: server-side credential resolution failed; run `routectl doctor` to see why";
const LOGIN_REFUSED: &str = "auth error: server-side credential resolution failed (reason: \
     credential-invalid); run `routectl doctor` to see why";
const LOGIN_UNUSABLE: &str = "no eligible target for this request (reason: \
     credential_unusable); run `routectl doctor` to see why";

const NO_ANSWER: &str = "no answer from the provider's login server";
const NOT_RENEWED: &str = "the provider's login server did not renew it";
const COMMAND: &str = "fix: routectl login codex --label a";
const CHECK_NETWORK: &str =
    "remediation: check the network connection; routectl tries again by itself";
const TRIES_AGAIN: &str = "remediation: routectl tries again by itself; if this goes on, run \
     `routectl login codex --label a`";

/// Login `codex#a`, with `left` seconds of its hour to go.
fn write_login(creds: &Path, left: i64) {
    write_expired_login(creds);
    edit_login(creds, "codex#a", |login| {
        let expires_at = unix_now().saturating_add_signed(left);
        login["expires_at_unix"] = expires_at.into();
        login["obtained_at_unix"] = (expires_at - 3600).into();
    });
}

fn edit_login(creds: &Path, seat: &str, edit: impl FnOnce(&mut Value)) {
    let text = std::fs::read(creds).expect("read the credentials file");
    let mut doc: Value = serde_json::from_slice(&text).expect("credentials are JSON");
    edit(&mut doc["providers"][seat]);
    std::fs::write(creds, doc.to_string()).expect("write the credentials file");
}

/// One expired login of `provider`, unlabeled.
fn write_expired_login_of(provider: &'static str) -> impl FnOnce(&Path) {
    move |creds| {
        write_expired_login(creds);
        let text = std::fs::read_to_string(creds).expect("read the credentials file");
        std::fs::write(creds, text.replace("codex#a", provider)).expect("write");
    }
}

/// Model `m` on `provider`'s unlabeled login, through a pool or not.
fn other_provider_config(provider: &str, is_pooled: bool) -> String {
    let (format, base_url) = match provider {
        "xai" => ("openai-chat", "https://api.x.ai/v1"),
        _ => ("anthropic-messages", "https://api.anthropic.com"),
    };
    let (target, pool) = if is_pooled {
        ("team", "[pools.team]\nmembers = [\"login-o\"]\n\n")
    } else {
        ("login-o", "")
    };
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\npoll = false\n\n\
         [providers.login-o]\nformat = \"{format}\"\nbase_url = \"{base_url}\"\n\
         credential = \"oauth://{provider}\"\nauth = \"bearer\"\n\n{pool}\
         [models.m]\nprovider = \"{target}\"\nupstream = \"model-synthetic\"\n"
    )
}

impl Daemon {
    async fn with_login(left: i64, answers: ScriptedRefresh) -> Self {
        Self::start_prepared(
            &Layout::DirectOnly.config_text(),
            |creds| write_login(creds, left),
            |_, endpoint| endpoint.set_script(answers),
        )
        .await
    }

    /// The status and the message a client gets for `model`, empty when it is
    /// served.
    pub(super) async fn ask(&self, model: &str) -> (u16, String) {
        let reply = reqwest::Client::new()
            .post(format!("{}/v1/messages", self.base_url))
            .header("anthropic-version", "2023-06-01")
            .json(&json!({"model": model, "max_tokens": 16,
                          "messages": [{"role": "user", "content": "hi"}]}))
            .send()
            .await
            .expect("the daemon answers");
        let status = reply.status().as_u16();
        let body: Value = reply.json().await.expect("JSON");
        let message = body["error"]["message"].as_str().unwrap_or_default();
        (status, message.to_string())
    }

    /// The items doctor prints for this daemon now, each as its cause, raw
    /// form and advice.
    pub(super) async fn printed(&self) -> Vec<[String; 3]> {
        let mut config = parse_config(&Layout::DirectOnly.config_text()).expect("parses");
        config.server.host = "127.0.0.1".into();
        config.server.port = self.base_url.rsplit(':').next().unwrap().parse().unwrap();
        let list = fetch(&config).await.expect("doctor reads the list");
        let lines = render(&list);
        let mut items: Vec<[String; 3]> = Vec::new();
        let mut at = 0;
        for line in &lines[4..] {
            if line.starts_with("      ") {
                at += 1;
                items.last_mut().expect("an item")[at] = line.trim().to_string();
            } else {
                at = 0;
                items.push([line.trim().to_string(), String::new(), String::new()]);
            }
        }
        items.retain(|item| !item[0].contains(" pool_empty: "));
        items
    }

    /// Whether doctor lists a failing refresh that holds now.
    async fn is_failing(&self) -> bool {
        let items = self.printed().await;
        items.iter().any(|[cause, raw, _]| {
            !cause.contains("(recovered)") && raw.contains("refresh_failing (")
        })
    }

    async fn until(&self, what: &str, is_failing: bool) {
        let settled = async {
            while self.is_failing().await != is_failing {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(WAIT, settled).await.expect(what);
    }

    fn lock_file(&self) -> std::path::PathBuf {
        self.store.path().with_file_name("credentials.json.lock")
    }
}

fn failing(entry: &str, reason: &str, token: &str, advice: &str) -> Vec<[String; 3]> {
    vec![[
        format!(
            "degraded account_refresh_failing: {entry}: Token refresh failing, for under 1 min \
             ({reason})"
        ),
        format!("raw: refresh_failing ({token})"),
        advice.to_string(),
    ]]
}

fn unusable(entry: &str, cause: &str, raw: &str, advice: &str) -> Vec<[String; 3]> {
    vec![[
        format!("degraded account_unusable: {entry}: {cause}"),
        format!("raw: credential_unusable {raw}"),
        advice.to_string(),
    ]]
}

const LOGIN: &str = "login-a (a)";

#[tokio::test]
async fn a_failed_request_and_doctor_agree_at_once_on_the_login() {
    let status = ScriptedRefresh::TokenEndpoint;
    let served = (200, "");
    let refused = [[
        format!(
            "degraded account_parked: {LOGIN}: Credential refused by the provider, retried in 59 \
             min"
        ),
        "raw: account_parked (credential-invalid); refresh_failing (refresh_expired)".to_string(),
        COMMAND.to_string(),
    ]];
    let rows = [
        (
            "no connection, token expired",
            -60,
            ScriptedRefresh::Transient,
            (503, LOGIN_FAILED),
            failing(LOGIN, NO_ANSWER, "network", CHECK_NETWORK),
        ),
        (
            "no connection",
            MINUTES_LEFT,
            ScriptedRefresh::Transient,
            served,
            failing(LOGIN, NO_ANSWER, "network", CHECK_NETWORK),
        ),
        (
            "503",
            MINUTES_LEFT,
            status(503),
            served,
            failing(LOGIN, NOT_RENEWED, "token_endpoint", TRIES_AGAIN),
        ),
        (
            "400",
            MINUTES_LEFT,
            status(400),
            served,
            failing(LOGIN, NOT_RENEWED, "token_endpoint", TRIES_AGAIN),
        ),
        (
            "no token in the answer",
            MINUTES_LEFT,
            ScriptedRefresh::NoToken,
            served,
            failing(LOGIN, NOT_RENEWED, "token_endpoint", TRIES_AGAIN),
        ),
        (
            "refused",
            -60,
            ScriptedRefresh::RefreshExpired,
            (503, LOGIN_REFUSED),
            refused.to_vec(),
        ),
    ];
    for (name, left, answers, client, printed) in rows {
        // Arrange
        let daemon = Daemon::with_login(left, answers).await;
        let before = daemon.printed().await;

        // Act
        let answer = daemon.ask("direct").await;
        let after = daemon.printed().await;

        // Assert
        assert_eq!(before, Vec::<[String; 3]>::new(), "{name}: a fresh start");
        assert_eq!((answer.0, answer.1.as_str()), client, "{name}");
        assert_eq!(after, printed, "{name}");
        daemon.stop().await;
    }
}

#[tokio::test]
async fn a_failed_background_check_is_listed_with_its_reason() {
    let expired = format!("Login expired, for under 1 min ({NO_ANSWER})");
    let revoked = "Login revoked by the provider, for under 1 min";
    let rows = [
        (
            "503",
            MINUTES_LEFT,
            ScriptedRefresh::TokenEndpoint(503),
            failing(LOGIN, NOT_RENEWED, "token_endpoint", TRIES_AGAIN),
        ),
        (
            "no connection, token expired",
            -60,
            ScriptedRefresh::Transient,
            unusable(
                LOGIN,
                &expired,
                "(expired); refresh_failing (network)",
                CHECK_NETWORK,
            ),
        ),
        (
            "refused",
            -60,
            ScriptedRefresh::RefreshExpired,
            unusable(
                LOGIN,
                revoked,
                "(revoked); refresh_failing (refresh_expired)",
                COMMAND,
            ),
        ),
    ];
    for (name, left, answers, printed) in rows {
        // Arrange
        let daemon = Daemon::with_login(left, answers).await;

        // Act
        daemon.sweep(1).await;

        // Assert
        assert_eq!(daemon.printed().await, printed, "{name}");
        daemon.stop().await;
    }
}

const SAVED_LATER: &str = "remediation: make sure credentials.json can be written (free disk space, \
     write permission); routectl then saves the login by itself, usually within a minute. Do not \
     restart routectl before that";

/// The access token the credentials file holds for the login.
fn token_in(creds: &Path) -> String {
    let text = std::fs::read(creds).expect("read the credentials file");
    let doc: Value = serde_json::from_slice(&text).expect("credentials are JSON");
    let token = &doc["providers"]["codex#a"]["access_token"];
    token.as_str().expect("a token").to_string()
}

impl Daemon {
    fn in_file(&self) -> String {
        token_in(self.store.path())
    }

    /// A daemon that has renewed the login and cannot write the file.
    async fn with_unsaved_login() -> Self {
        let renews = ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into());
        let daemon = Self::with_login(MINUTES_LEFT, renews).await;
        std::fs::create_dir(daemon.lock_file()).expect("block the lock file");
        assert_eq!(daemon.ask("direct").await, (200, String::new()));
        assert_ne!(daemon.in_file(), RENEWED, "premise: not saved");
        daemon
    }
}

/// The renewed login serves from memory and is listed until it is saved, which
/// the next background check does: no request comes for it.
#[tokio::test]
async fn a_renewed_login_that_cannot_be_saved_serves_and_is_saved_by_the_next_check() {
    // Arrange
    let daemon = Daemon::with_unsaved_login().await;

    // Act
    let printed = daemon.printed().await;
    daemon.sweep(1).await;
    let after_a_check = daemon.printed().await;
    std::fs::remove_dir(daemon.lock_file()).expect("free the lock file");
    let requests = daemon.upstream.received_requests().await.map(|r| r.len());
    daemon.sweep(2).await;

    // Assert
    let expected = failing(
        LOGIN,
        "the renewed login could not be saved",
        "credentials_file",
        SAVED_LATER,
    );
    assert_eq!(printed, expected);
    assert_eq!(after_a_check, expected);
    assert_eq!(daemon.in_file(), RENEWED);
    assert!(!daemon.is_failing().await);
    let requests_since = daemon.upstream.received_requests().await.map(|r| r.len());
    assert_eq!(requests_since, requests, "premise: no request came");
    assert!(daemon.only_the_renewed_token_was_sent().await);
    assert_eq!(daemon.token_endpoint.post_count(), 1);
    daemon.stop().await;
}

/// No check and no request comes between the cure and the stop. A file that
/// another process keeps locked holds the stop up for less than an update of
/// the file waits otherwise.
#[tokio::test]
async fn a_stop_saves_a_renewed_login_once_more_and_waits_for_no_locked_file() {
    for is_locked in [false, true] {
        // Arrange
        let daemon = Daemon::with_unsaved_login().await;
        daemon.store.set_lock_wait_for_tests(WAIT * 6);
        std::fs::remove_dir(daemon.lock_file()).expect("free the lock file");
        let lock = std::fs::File::create(daemon.lock_file()).expect("the lock file");
        if is_locked {
            lock.lock().expect("lock");
        }

        // Act
        let dir = daemon.stop().await;

        // Assert
        let saved = token_in(&dir.path().join("credentials.json")) == RENEWED;
        assert_eq!(saved, !is_locked, "locked: {is_locked}");
    }
}

/// The error of a daemon that does not start with `config_text` on `address`,
/// over the logins of `store`.
async fn refused_start(config_text: &str, address: &str, store: &OAuthStore) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = parse_config(config_text).expect("fixture parses");
    let _usage_dir = isolate_usage_db(&mut config);
    let options = BuildOptions::new()
        .with_mint_installation_id(false)
        .with_cookie_path_for_tests(dir.path().join("cookies.json"))
        .with_persist_cookie_jar(false);
    let seams = DaemonTestSeams {
        managed_store: Some(CompositeStore::with_oauth(
            MemoryStore::new(),
            store.clone(),
        )),
        ..DaemonTestSeams::default()
    };
    let listener = TcpListener::bind(address).await.expect("bind");
    let serve = Box::pin(serve_on_listener_with_injected_router(
        Arc::new(config),
        listener,
        None,
        None,
        seams,
    ));
    let start = test_build_options::OPTIONS.scope(options, serve);
    let ended = tokio::time::timeout(WAIT, start).await;
    let refused = ended.expect("the start ends");
    refused.expect_err("the start is refused").to_string()
}

async fn store_that_renews(creds: &Path) -> (OAuthStore, Arc<ScriptedRefreshFlow>) {
    write_login(creds, MINUTES_LEFT);
    let renews = ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into());
    let endpoint = Arc::new(ScriptedRefreshFlow::new(renews));
    let store = OAuthStore::open_with_scripted_refresh_for_tests(creds, endpoint.clone());
    (store.await.expect("open the scripted store"), endpoint)
}

/// The pool login is due, and building the router would renew it.
#[tokio::test]
async fn a_start_refused_for_its_listener_renews_no_login() {
    let tokens = "[server.auth]\ntokens = [\"env://ROUTECTL_TEST_UNSET_LISTENER_TOKEN\"]\n";
    for (address, extra, refusal) in [
        ("0.0.0.0:0", "", "without [server.auth].tokens"),
        ("127.0.0.1:0", tokens, "[server.auth].tokens entry #1"),
    ] {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials.json");
        let (store, endpoint) = store_that_renews(&creds).await;
        let before = std::fs::read(&creds).expect("read the credentials file");
        let text = Layout::PoolAndDirect.config_text() + extra;

        // Act
        let error = refused_start(&text, address, &store).await;

        // Assert
        assert!(error.contains(refusal), "{address}: {error}");
        assert_eq!(endpoint.post_count(), 0, "{address}");
        let after = std::fs::read(&creds).expect("read the credentials file");
        assert!(after == before, "{address}: the file is unchanged");
    }
}

/// An alias names a model that cannot load, which only the build finds out: a
/// login renewed by then can be unsaved.
#[tokio::test]
async fn a_start_whose_router_cannot_be_built_saves_a_renewed_login_once_more() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials.json");
    let (store, endpoint) = store_that_renews(&creds).await;
    store.keep_running();
    let lock = creds.with_file_name("credentials.json.lock");
    std::fs::create_dir(&lock).expect("block the lock file");
    store.refresh_if_due("codex", Some("a")).await;
    std::fs::remove_dir(&lock).expect("free the lock file");
    assert_ne!(token_in(&creds), RENEWED, "premise: not saved");
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\npoll = false\n\n\
         [providers.p]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1\"\n\
         credential = \"env://ROUTECTL_TEST_UNSET_KEY\"\nauth = \"bearer\"\n\n\
         [models.m]\nprovider = \"p\"\nupstream = \"model-synthetic\"\n\n\
         [aliases]\ndefault = \"m\"\n"
    );

    // Act
    let error = refused_start(&text, "127.0.0.1:0", &store).await;

    // Assert
    assert!(error.contains("failed to build"), "{error}");
    assert_eq!(token_in(&creds), RENEWED);
    assert_eq!(endpoint.post_count(), 1);
}

#[tokio::test]
async fn a_renewed_login_that_meets_a_damaged_file_is_saved_once_the_file_is_repaired() {
    // Arrange
    let renews = ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into());
    let daemon = Daemon::with_login(MINUTES_LEFT, renews).await;
    let intact = std::fs::read(daemon.store.path()).expect("read the credentials file");
    std::fs::write(daemon.store.path(), "not json").expect("damage the credentials file");

    // Act
    let answer = daemon.ask("direct").await;
    let printed = daemon.printed().await;
    std::fs::write(daemon.store.path(), intact).expect("repair the credentials file");
    daemon.sweep(1).await;

    // Assert
    let expected = failing(
        LOGIN,
        "the renewed login could not be saved: credentials.json is damaged or from another \
         routectl version",
        "credentials_damaged",
        "remediation: repair credentials.json; routectl then saves the login by itself, usually \
         within a minute. Do not restart routectl before that",
    );
    assert_eq!(answer, (200, String::new()));
    assert_eq!(printed, expected);
    assert_eq!(daemon.in_file(), RENEWED);
    assert!(!daemon.is_failing().await);
    daemon.stop().await;
}

/// The daemon started with a file it could read. Nothing says to restart it
/// now: the renewed login is in its memory alone.
#[cfg(unix)]
#[tokio::test]
async fn a_login_renewed_while_the_file_is_unreadable_is_saved_once_it_can_be_read() {
    use std::os::unix::fs::PermissionsExt;
    for (mode, is_noticed) in [(0o644, false), (0o644, true), (0o000, false), (0o000, true)] {
        // Arrange
        let case = format!("mode {mode:o}, noticed by a reload: {is_noticed}");
        let renews = ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into());
        let daemon = Daemon::with_login(MINUTES_LEFT, renews).await;
        let creds = daemon.store.path().to_path_buf();
        let set_mode = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&creds, mode).expect("change the mode");
        };
        set_mode(mode);
        if mode == 0 && std::fs::read(&creds).is_ok() {
            daemon.stop().await;
            continue;
        }
        if is_noticed {
            daemon.store.reload_from_disk().await.expect_err("a read");
        }

        // Act
        let answer = daemon.ask("direct").await;
        let printed = daemon.printed().await;
        let accounts = daemon.get("/status/accounts").await;
        daemon.sweep(1).await;
        let after_a_check = daemon.printed().await;
        set_mode(0o600);
        daemon.sweep(2).await;

        // Assert
        let expected = failing(
            LOGIN,
            "the renewed login could not be saved: credentials.json cannot be read by routectl or \
             is open to other users",
            "credentials_unreadable",
            "remediation: make credentials.json readable for the user routectl runs as and no one \
             else (mode 0600); routectl then saves the login by itself, usually within a minute. \
             Do not restart routectl before that",
        );
        assert_eq!(answer, (200, String::new()), "{case}");
        assert_eq!([&printed, &after_a_check], [&expected; 2], "{case}");
        let credential = &accounts["data"]["accounts"][0]["credential"];
        assert_eq!(credential["state"], "usable", "{case}: {accounts}");
        let accounts = accounts.to_string();
        let names_a_restart = accounts
            .replace("Do not restart routectl", "")
            .contains("restart routectl");
        assert!(!names_a_restart, "{case}: {accounts}");
        assert_eq!(daemon.in_file(), RENEWED, "{case}");
        assert!(!daemon.is_failing().await, "{case}");
        assert_eq!(daemon.token_endpoint.post_count(), 1, "{case}");
        daemon.stop().await;
    }
}

#[tokio::test]
async fn a_renewed_login_that_waits_for_the_locked_file_is_listed_until_it_is_saved() {
    // Arrange
    let renews = ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into());
    let daemon = Daemon::with_login(MINUTES_LEFT, renews).await;
    daemon.store.set_lock_wait_for_tests(ATTEMPT);
    let lock = std::fs::File::create(daemon.lock_file()).expect("the lock file");
    lock.lock().expect("lock");

    // Act
    let answer = tokio::time::timeout(Duration::from_secs(30), daemon.ask("direct"));
    let answer = answer.await.expect("no request waits for the lock");
    let at_first = daemon.printed().await;
    daemon.until("the save is overdue", true).await;
    let overdue = daemon.printed().await;
    drop(lock);
    daemon.until("the login is saved", false).await;

    // Assert
    assert_eq!(answer, (200, String::new()));
    assert_eq!(at_first, Vec::<[String; 3]>::new());
    let expected = failing(
        LOGIN,
        "the renewed login waits to be saved: another routectl process has locked the \
         credentials file",
        "credentials_locked",
        "remediation: end the other routectl process that is suspended or hangs; the login is \
         then saved by itself",
    );
    assert_eq!(overdue, expected);
    assert_eq!(daemon.ask("direct").await, (200, String::new()));
    daemon.stop().await;
}

/// A login that a pool could not take in at the start. Requests skip it, so
/// only the background check can renew it, which covers no xAI login.
#[tokio::test]
async fn a_login_whose_refresh_failed_at_the_start_names_that_and_not_an_unreadable_one() {
    let restart = "remediation: check the network connection, then restart routectl";
    let config = |provider| other_provider_config(provider, true);
    for (provider, advice) in [("anthropic", CHECK_NETWORK), ("xai", restart)] {
        // Arrange
        let daemon = Daemon::start_over(&config(provider), write_expired_login_of(provider)).await;

        // Act
        let answer = daemon.ask("m").await;
        let printed = daemon.printed().await;

        // Assert
        let cause = format!("Token refresh failing, for under 1 min ({NO_ANSWER})");
        let raw = "(unreadable); refresh_failing (network)";
        assert_eq!(answer, (503, LOGIN_UNUSABLE.to_string()), "{provider}");
        assert_eq!(
            printed,
            unusable("login-o", &cause, raw, advice),
            "{provider}"
        );
        daemon.stop().await;
    }
}

/// The background check does not cover the login, and the next request tries
/// again.
#[tokio::test]
async fn an_xai_login_whose_refresh_fails_for_a_request_is_listed_at_once() {
    // Arrange
    let config = other_provider_config("xai", false);
    let daemon = Daemon::start_over(&config, write_expired_login_of("xai")).await;

    // Act
    let answer = daemon.ask("m").await;

    // Assert
    assert_eq!(answer, (503, LOGIN_FAILED.to_string()));
    let expected = failing("login-o", NO_ANSWER, "network", CHECK_NETWORK);
    assert_eq!(daemon.printed().await, expected);
    daemon.stop().await;
}

/// No refresh was tried, so no reason is named.
#[tokio::test]
async fn a_missing_login_is_not_logged_in_and_no_failing_refresh() {
    // Arrange
    let config = other_provider_config("anthropic", false);
    let daemon = Daemon::start_over(&config, write_expired_login_of("codex")).await;

    // Act
    let answer = daemon.ask("m").await;
    daemon.sweep(1).await;

    // Assert
    assert_eq!(answer, (503, LOGIN_UNUSABLE.to_string()));
    let expected = unusable(
        "login-o",
        "Not logged in, for under 1 min",
        "(not_logged_in)",
        "fix: routectl login anthropic",
    );
    assert_eq!(daemon.printed().await, expected);
    daemon.stop().await;
}

/// How a failing refresh ends.
#[derive(Clone, Copy, Debug)]
enum End {
    NextRequest,
    NewLogin,
    Logout,
}

#[tokio::test]
async fn a_failing_refresh_leaves_the_list_once_it_is_over() {
    for end in [End::NextRequest, End::NewLogin, End::Logout] {
        // Arrange
        let daemon = Daemon::with_login(MINUTES_LEFT, ScriptedRefresh::Transient).await;
        daemon.ask("direct").await;
        let creds = daemon.store.path().to_path_buf();
        assert!(daemon.is_failing().await, "{end:?}: premise");

        // Act
        match end {
            End::NextRequest => {
                let renews = ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into());
                daemon.token_endpoint.set_script(renews);
                daemon.end_refresh_pause();
                assert_eq!(daemon.ask("direct").await.0, 200, "{end:?}");
            }
            End::NewLogin => {
                write_login(&creds, 3600);
                edit_login(&creds, "codex#a", |login| {
                    login["access_token"] = "tok-synthetic-new-login".into();
                });
            }
            End::Logout => {
                let none = json!({"schema_version": 1, "providers": {}});
                std::fs::write(&creds, none.to_string()).expect("write");
            }
        }

        // Assert
        daemon.until(&format!("{end:?}"), false).await;
        daemon.stop().await;
    }
}

#[tokio::test]
async fn a_failure_that_the_next_call_cures_leaves_nothing_behind() {
    // Arrange
    let daemon = Daemon::with_login(MINUTES_LEFT, ScriptedRefresh::Transient).await;
    daemon.ask("direct").await;

    // Act
    let renews = ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into());
    daemon.token_endpoint.set_script(renews);
    daemon.end_refresh_pause();
    daemon.ask("direct").await;

    // Assert
    assert_eq!(daemon.token_endpoint.post_count(), 2, "premise: it failed");
    assert_eq!(daemon.printed().await, Vec::<[String; 3]>::new());
    daemon.stop().await;
}

#[path = "unstored_login_daemon_tests.rs"]
mod unstored_login;
