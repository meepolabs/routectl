//! A stored login whose token is about to expire while the token endpoint
//! fails: what requests through the served daemon and the router come to.

use super::*;
use crate::server::serve::{DaemonTestSeams, serve_on_listener_with_injected_router};
use wiremock::matchers::body_partial_json;

/// Inside the refresh lead window, with four minutes left.
const MINUTES_LEFT: i64 = 240;

/// Change the logins in the credentials file.
fn edit_logins(creds: &Path, edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) {
    let text = std::fs::read(creds).expect("read creds");
    let mut doc: serde_json::Value = serde_json::from_slice(&text).expect("creds json");
    edit(doc["providers"].as_object_mut().expect("a providers table"));
    std::fs::write(creds, serde_json::to_vec_pretty(&doc).expect("json")).expect("write creds");
}

/// Give seat a's stored record `access` and `seconds_left` of life.
async fn store_due_login_a(rig: &Rig, access: &str, seconds_left: i64) {
    let expires_at = routectl_auth::oauth::unix_now().saturating_add_signed(seconds_left);
    edit_logins(&rig.creds, |logins| {
        logins[SEAT_A]["access_token"] = access.into();
        logins[SEAT_A]["expires_at_unix"] = expires_at.into();
        logins[SEAT_A]["obtained_at_unix"] = (expires_at - 3600).into();
    });
    rig.oauth.reload_from_disk().await.expect("reload");
}

/// Serve `rig`'s config and credentials store on loopback.
async fn spawn_daemon(rig: &Rig) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("local address"));
    let (config, secrets) = (Arc::clone(&rig.config), rig.oauth.clone());
    let daemon = tokio::spawn(async move {
        serve_on_listener_with_injected_router(
            config,
            listener,
            None,
            Some(secrets),
            DaemonTestSeams::default(),
        )
        .await
        .expect("the daemon serves");
    });
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while !reqwest::get(format!("{base}/health"))
            .await
            .is_ok_and(|answer| answer.status().is_success())
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon answers /health");
    (base, daemon)
}

/// Building a pool reads each member's credential, so a daemon that starts
/// during the outage meets the failure before its first request.
#[tokio::test]
#[serial_test::serial]
async fn the_daemon_answers_with_a_token_that_still_works_while_the_token_endpoint_fails() {
    let mut mismatches = Vec::new();
    for starts_during_the_outage in [false, true] {
        for streamed in [false, true] {
            // Arrange
            let dir = tempfile::tempdir().expect("tempdir");
            let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
            let failing = ScriptedRefresh::TokenEndpoint(503);
            let rig = Rig::new(dir.path(), REFRESH_TOKEN, INVALID_CREDENTIAL, failing).await;
            Mock::given(header("authorization", format!("Bearer {MINTED}")))
                .and(body_partial_json(serde_json::json!({"stream": true})))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_raw(client_left::sse_reply(), "text/event-stream"),
                )
                .with_priority(1)
                .mount(&rig.upstream)
                .await;
            if starts_during_the_outage {
                store_due_login_a(&rig, MINTED, MINUTES_LEFT).await;
            }
            let (base, daemon) = spawn_daemon(&rig).await;
            if !starts_during_the_outage {
                store_due_login_a(&rig, MINTED, MINUTES_LEFT).await;
            }

            // Act
            let answer = reqwest::Client::new()
                .post(format!("{base}/v1/messages"))
                .header("anthropic-version", "2023-06-01")
                .json(&serde_json::json!({
                    "model": "solo",
                    "max_tokens": 16,
                    "stream": streamed,
                    "messages": [{"role": "user", "content": "hi"}]
                }))
                .send()
                .await
                .expect("the daemon answers");
            let status = answer.status().as_u16();
            let body = answer.text().await.expect("a body");
            daemon.abort();

            // Assert
            let outcome = (
                status,
                body.contains("\"ok\""),
                body.contains("message_stop"),
                rig.dialed().await,
                rig.token_endpoint.post_count(),
            );
            if outcome != (200, true, streamed, vec![MINTED], 1) {
                mismatches.push(format!(
                    "starts during the outage: {starts_during_the_outage}, \
                     streamed: {streamed}: {outcome:?}, {body}"
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// The rejected request asks for a new token, which the pause refuses, and goes
/// on to the pool's other login where there is one. The rejected login stays in service: neither parked nor marked.
#[tokio::test]
#[serial_test::serial]
async fn a_rejection_of_that_token_during_the_pause_makes_no_second_token_call() {
    let mut mismatches = Vec::new();
    for message in [INVALID_CREDENTIAL, UNCLASSIFIED] {
        for (model, answer, dialed) in [
            (
                "pooled",
                Answer::ServedBy("seat-b"),
                &[REJECTED, TOKEN_B][..],
            ),
            ("solo", Answer::RefreshFailure, &[REJECTED]),
        ] {
            // Arrange
            let dir = tempfile::tempdir().expect("tempdir");
            let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
            let failing = ScriptedRefresh::TokenEndpoint(503);
            let rig = Rig::new(dir.path(), REFRESH_TOKEN, message, failing).await;
            rig.oauth.set_cooldown_clock_for_tests(1_000);
            store_due_login_a(&rig, REJECTED, MINUTES_LEFT).await;

            // Act
            let answers = [rig.send(model).await, rig.send(model).await];

            // Assert
            let outcome = (
                answers,
                rig.dialed().await,
                rig.token_endpoint.post_count(),
                rig.account("seat-a"),
            );
            let expected = ([answer; 2], dialed.repeat(2), 1, Account::InService);
            if outcome != expected {
                mismatches.push(format!("{message}, {model}: {outcome:?}"));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// What builds a router while the token endpoint fails.
#[derive(Clone, Copy, Debug)]
enum Build {
    Start,
    ConfigReload,
    /// A reload that finds seat b logged out, so the set of logins changed.
    CredentialsReload,
}

impl Rig {
    async fn build(&self, dir: &Path, build: Build) {
        match build {
            Build::Start => {
                let router = build_router_from_config(self.config.clone(), self.oauth.clone())
                    .await
                    .expect("the router builds");
                self.swap.store(Arc::new(router));
            }
            Build::ConfigReload => {
                let path = dir.join("config.toml");
                std::fs::write(&path, config_text(&self.gate.address)).expect("write config");
                let (usage, writer) = build_usage_writer(&self.config);
                let reloaded = Box::pin(handle_config_reload(
                    Some(&path),
                    &self.config,
                    self.oauth.clone(),
                    &self.swap,
                    &usage,
                    &mut never_shutdown(),
                ))
                .await;
                assert!(reloaded.is_ok_and(|config| config.is_some()));
                drop(usage);
                drain_usage_writer_strict(writer).await;
            }
            Build::CredentialsReload => {
                edit_logins(&self.creds, |logins| {
                    assert!(logins.remove(SEAT_B).is_some(), "seat b was stored");
                });
                self.reload_credentials().await;
            }
        }
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_router_built_during_the_outage_keeps_a_login_whose_token_still_works() {
    let failing = ScriptedRefresh::TokenEndpoint(503);
    let unusable = |cause| (Account::Unusable(cause), Answer::Other);
    let rows = [
        (
            "four minutes left",
            Some(MINUTES_LEFT),
            failing.clone(),
            (Account::InService, Answer::ServedBy("seat-a")),
        ),
        (
            "expired",
            Some(-5),
            failing.clone(),
            unusable(UnusableCause::Unreadable),
        ),
        (
            "refused for good",
            Some(MINUTES_LEFT),
            ScriptedRefresh::RefreshExpired,
            unusable(UnusableCause::Unreadable),
        ),
        (
            "no login",
            None,
            failing,
            unusable(UnusableCause::NotLoggedIn),
        ),
    ];
    let mut mismatches = Vec::new();
    for (login, seconds_left, script, expected) in rows {
        for build in [Build::Start, Build::ConfigReload, Build::CredentialsReload] {
            // Arrange
            let dir = tempfile::tempdir().expect("tempdir");
            let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
            let rig = Rig::new(
                dir.path(),
                REFRESH_TOKEN,
                INVALID_CREDENTIAL,
                script.clone(),
            )
            .await;
            match seconds_left {
                Some(seconds_left) => store_due_login_a(&rig, MINTED, seconds_left).await,
                None => {
                    edit_logins(&rig.creds, |logins| {
                        assert!(logins.remove(SEAT_A).is_some(), "seat a was stored");
                    });
                    rig.oauth.reload_from_disk().await.expect("reload");
                }
            }
            let before = rig.swap.load_full();

            // Act
            rig.build(dir.path(), build).await;

            // Assert
            assert!(
                !Arc::ptr_eq(&before, &rig.swap.load_full()),
                "{login}, {build:?}: a new router is live"
            );
            let outcome = (rig.account("seat-a"), rig.send("solo").await);
            if outcome != expected {
                mismatches.push(format!("{login}, {build:?}: {outcome:?}"));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
