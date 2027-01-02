//! A login that is out of its pool since the start is renewed and cannot be
//! saved, so no change of the file tells of it.

use super::*;
use std::collections::BTreeSet;
use wiremock::matchers::path;

/// The background check covers no login of this provider.
const LOOPBACK: &str = "test-loopback#a";
const DIRECT_MODEL: &str =
    "[models.direct]\nprovider = \"login-a\"\nupstream = \"gpt-5-codex\"\n\n";

/// Answers nobody until [`Self::recover`], and then each refresh token once.
#[derive(Debug)]
struct WorksOnce {
    /// `None` during the outage.
    unspent: Mutex<Option<BTreeSet<String>>>,
    calls: Mutex<Vec<String>>,
}

impl WorksOnce {
    fn recover(&self) {
        let unspent = ["rt-codex#a", "rt-test-loopback#a"].map(String::from);
        *self.unspent.lock().unwrap() = Some(unspent.into());
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl TokenEndpoint for WorksOnce {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        self.calls.lock().unwrap().push(refresh_token.into());
        match self.unspent.lock().unwrap().as_mut() {
            None => ScriptedRefresh::Transient,
            Some(_) if refresh_token == "rt-codex#b" => FAILS,
            Some(unspent) => {
                if unspent.remove(refresh_token) {
                    renews()
                } else {
                    ScriptedRefresh::RefreshExpired
                }
            }
        }
    }
}

/// An upstream that serves the renewed token alone.
async fn messages_upstream() -> MockServer {
    let server = MockServer::start().await;
    let bearer = format!("Bearer {RENEWED}");
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(wiremock::matchers::header("authorization", bearer.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant",
            "content": [{"type": "text", "text": "served"}], "model": "m",
            "stop_reason": "end_turn", "usage": {"input_tokens": 1, "output_tokens": 1}
        })))
        .mount(&server)
        .await;
    server
}

/// Who renews the login once the token endpoint answers again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenewedBy {
    Check,
    /// One that was admitted before the login went out: a later one skips it.
    /// It reads the token as a request does.
    Request,
}

#[tokio::test]
async fn a_login_out_since_the_start_comes_back_once_renewed_although_it_cannot_be_saved() {
    let messages = messages_upstream().await;
    let config_text = |seat: &str, models: &[&str]| {
        let mut text = Layout::PoolAndDirect.config_text();
        assert!(text.contains(DIRECT_MODEL), "premise");
        if models == ["pooled"] {
            text = text.replace(DIRECT_MODEL, "");
        }
        if seat == LOOPBACK {
            text = text
                .replace("oauth://codex#a", "oauth://test-loopback#a")
                .replace("https://chatgpt.com/backend-api/codex", &messages.uri())
                .replace("openai-responses", "anthropic-messages");
        }
        text
    };
    let both: &[&str] = &["pooled", "direct"];
    let rows = [
        ("codex#a", both, RenewedBy::Check),
        ("codex#a", &both[..1], RenewedBy::Check),
        ("codex#a", both, RenewedBy::Request),
        ("codex#a", &both[..1], RenewedBy::Request),
        (LOOPBACK, both, RenewedBy::Request),
        (LOOPBACK, &both[..1], RenewedBy::Request),
    ];
    let mut mismatches = Vec::new();
    for (seat, models, renewed_by) in rows {
        // Arrange
        let case = format!("{seat}, {models:?}, {renewed_by:?}");
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials.json");
        write_logins(&creds, &[(seat, STORED, EXPIRED)], unix_now());
        let endpoint = Arc::new(WorksOnce {
            unspent: Mutex::default(),
            calls: Mutex::default(),
        });
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
            .await
            .expect("open the store");
        let text = config_text(seat, models);
        let daemon = Daemon::start_on(&text, dir, store, flow, |_| {}).await;
        assert!(daemon.router.load().is_placeholder_account(seat), "{case}");
        let before = std::fs::read(&creds).expect("read");
        std::fs::create_dir(creds.with_file_name("credentials.json.lock")).expect("block saves");
        let calls = endpoint.call_count();

        // Act
        endpoint.recover();
        match renewed_by {
            RenewedBy::Check => daemon.sweep(1).await,
            RenewedBy::Request => {
                daemon.end_refresh_pause();
                let login = SecretRef::parse(&format!("oauth://{seat}")).expect("a reference");
                daemon
                    .store
                    .get(&login)
                    .await
                    .expect("the login is renewed");
            }
        }
        let mut answers = Vec::new();
        for model in models {
            answers.push(daemon.settled_answer(model, false).await);
        }

        let readmitting = Arc::downgrade(&daemon.router.load_full());
        let is_unsaved = std::fs::read(&creds).expect("read") == before;
        std::fs::remove_dir(creds.with_file_name("credentials.json.lock")).expect("free saves");
        let reloads = daemon.store.reload_generation();
        daemon.end_refresh_pause();
        daemon.send("pooled", false).await;
        await_reloads(&daemon.store, reloads + 1).await;
        // The reload task takes one event after the other: with the second, the
        // reload of the save is over.
        let copy = creds.with_file_name("copy");
        std::fs::copy(&creds, &copy).expect("copy");
        std::fs::rename(&copy, &creds).expect("an event");
        await_reloads(&daemon.store, reloads + 2).await;
        let is_rebuilt_again = !std::ptr::eq(
            readmitting.as_ptr(),
            Arc::as_ptr(&daemon.router.load_full()),
        );

        // Assert
        let calls = endpoint.call_count() - calls;
        let is_saved = std::fs::read(&creds).expect("read") != before;
        let outcome = (calls, is_unsaved, is_saved, is_rebuilt_again);
        if outcome != (1, true, true, false) || answers.iter().any(|a| *a != Answer::Served) {
            mismatches.push(format!(
                "{case}: {answers:?}, (calls, unsaved, saved then, rebuilt again): {outcome:?}"
            ));
        }
        daemon.stop().await;
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// Login b is due and its renewal fails, beside login a that comes back. While
/// the pause of login b runs, requests on it make no call either.
#[tokio::test]
async fn a_login_that_comes_back_unsaved_costs_another_one_that_fails_no_token_call() {
    for is_pause_over in [false, true] {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials.json");
        File::Holds(&[A_EXPIRED, B_DUE]).put(&creds, unix_now());
        let endpoint = Arc::new(WorksOnce {
            unspent: Mutex::default(),
            calls: Mutex::default(),
        });
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
            .await
            .expect("open the store");
        let daemon = Daemon::start_on(&config_text(false, true), dir, store, flow, |_| {}).await;
        await_reloads(&daemon.store, 1).await;
        let calls_for_b = || {
            let calls = endpoint.calls.lock().unwrap();
            calls.iter().filter(|call| *call == "rt-codex#b").count()
        };
        let after_the_start = calls_for_b();
        std::fs::create_dir(creds.with_file_name("credentials.json.lock")).expect("block saves");
        endpoint.recover();
        daemon.end_refresh_pause();
        assert_eq!(daemon.send("b-direct", false).await, Answer::Served);
        let paused = calls_for_b();
        if is_pause_over {
            daemon.end_refresh_pause();
        }

        // Act
        let login = SecretRef::parse("oauth://codex#a").expect("a reference");
        let renewed = daemon.store.get(&login).await;
        renewed.expect("login a is renewed");
        // Login b is in the same pool, so an answer does not tell.
        let is_back = async {
            while daemon.router.load().is_placeholder_account("codex#a") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let is_back = tokio::time::timeout(WAIT, is_back).await.is_ok();
        if !is_pause_over {
            for model in ["b", "b-direct"] {
                assert_eq!(daemon.send(model, false).await, Answer::Served, "{model}");
            }
        }

        // Assert
        assert!(is_back, "pause over: {is_pause_over}");
        let calls = [after_the_start, paused, calls_for_b()];
        assert_eq!(calls, [1, 2, 2], "pause over: {is_pause_over}");
        daemon.stop().await;
    }
}
