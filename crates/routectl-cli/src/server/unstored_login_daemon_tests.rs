//! A daemon whose configured login is not stored, or whose credentials file
//! cannot be read, outside any pool: the first request, and what the status
//! page and doctor say before any background check has run.

use super::*;

/// Model `m` on `provider`'s unlabeled login, outside any pool. A Codex entry
/// takes its account id from another login, so it loads without its own.
fn direct_config(provider: &str) -> String {
    if provider != "codex" {
        return other_provider_config(provider, false);
    }
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\npoll = false\n\n\
         [providers.login-o]\nformat = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"oauth://codex\"\naccount_id_ref = \"oauth://codex#a\"\n\
         auth = \"bearer\"\n\n\
         [models.m]\nprovider = \"login-o\"\nupstream = \"gpt-5-codex\"\n"
    )
}

/// Store a valid login of `provider` beside what is stored.
fn sign_in(creds: &Path, provider: &str) {
    write_login(creds, 3600);
    let text = std::fs::read(creds).expect("read the credentials file");
    let mut doc: Value = serde_json::from_slice(&text).expect("credentials are JSON");
    doc["providers"][provider] = doc["providers"]["codex#a"].clone();
    std::fs::write(creds, doc.to_string()).expect("write the credentials file");
}

impl Daemon {
    /// The verdict line doctor prints for this daemon now.
    async fn verdict(&self) -> String {
        let list = self.get("/status/attention").await;
        list["data"]["verdict"]["text"]
            .as_str()
            .expect("a verdict")
            .to_string()
    }

    pub(super) async fn get(&self, route: &str) -> Value {
        let reply = reqwest::get(format!("{}{route}", self.base_url))
            .await
            .expect("the daemon answers");
        reply.json().await.expect("JSON")
    }

    /// The credential state and cause Accounts shows for `account`.
    async fn account(&self, account: &str) -> (String, String) {
        let accounts = self.get("/status/accounts").await;
        let rows = accounts["data"]["accounts"].as_array().expect("accounts");
        let row = rows
            .iter()
            .find(|row| row["account"] == account)
            .unwrap_or_else(|| panic!("no row for {account}: {accounts}"));
        let text = |key: &str| {
            let value = row["credential"][key].as_str();
            value.unwrap_or_default().to_string()
        };
        (text("state"), text("cause"))
    }

    async fn until_nothing_is_listed(&self, what: &str) {
        let settled = async {
            while self.verdict().await != "All routes healthy" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(WAIT, settled).await.expect(what);
    }
}

#[tokio::test]
async fn a_login_that_is_not_stored_is_listed_from_the_start_until_the_sign_in() {
    let mut mismatches = Vec::new();
    for provider in ["anthropic", "codex", "xai"] {
        // Arrange
        let daemon = Daemon::start_over(&direct_config(provider), |creds| {
            write_login(creds, 3600);
        })
        .await;

        // Act
        let verdict = daemon.verdict().await;
        let account = daemon.account(provider).await;
        let printed = daemon.printed().await;
        let answer = daemon.ask("m").await;

        // Assert
        let cause = "Not logged in, for under 1 min".to_string();
        let fix = format!("fix: routectl login {provider}");
        let seen = (verdict, account, printed, answer);
        let expected = (
            format!("login-o: {cause}"),
            ("unusable".to_string(), cause.clone()),
            unusable("login-o", &cause, "(not_logged_in)", &fix),
            (503, LOGIN_UNUSABLE.to_string()),
        );
        if seen != expected {
            mismatches.push(format!("{provider}: {seen:#?}"));
            daemon.stop().await;
            continue;
        }
        sign_in(daemon.store.path(), provider);
        daemon.until_nothing_is_listed("the sign-in ends it").await;
        assert_eq!(daemon.account(provider).await.0, "usable", "{provider}");
        if provider == "codex" {
            assert_eq!(daemon.ask("m").await, (200, String::new()));
        }
        assert_eq!(daemon.token_endpoint.post_count(), 0, "{provider}");
        daemon.stop().await;
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// The second target refuses the request itself, before anything is sent. Its
/// reason reaches the client, and the page and doctor name the login.
#[tokio::test]
async fn a_later_target_s_own_refusal_is_answered_while_doctor_names_the_missing_login() {
    // Arrange
    let config = direct_config("anthropic")
        + "\n[providers.relayed]\nformat = \"anthropic-messages\"\n\
           base_url = \"https://api.anthropic.com\"\nauth = \"bearer\"\n\
           credential = \"forwarded\"\n\n\
           [models.m-relayed]\nprovider = \"relayed\"\nupstream = \"model-synthetic\"\n\n\
           [aliases]\nchain = [\"m\", \"m-relayed\"]\n";
    let daemon = Daemon::start_over(&config, |creds| write_login(creds, 3600)).await;

    // Act
    let first = (daemon.ask("chain").await, daemon.printed().await);
    daemon.sweep(1).await;
    let after_a_check = (daemon.ask("chain").await, daemon.printed().await);

    // Assert
    let refusal = "validation: forwarded target has no captured client bearer to authenticate \
                   this request (reason=missing_forwarded_bearer)";
    let listed = unusable(
        "login-o",
        "Not logged in, for under 1 min",
        "(not_logged_in)",
        "fix: routectl login anthropic",
    );
    let expected = ((400, refusal.to_string()), listed);
    assert_eq!([&first, &after_a_check], [&expected, &expected]);
    assert_eq!(
        daemon.verdict().await,
        "login-o: Not logged in, for under 1 min"
    );
    daemon.stop().await;
}

/// Whether the missing login stands behind a target that answers with an
/// error of its own, the client reads that error.
#[tokio::test]
async fn an_earlier_target_s_error_is_answered_while_doctor_names_the_missing_login() {
    for (status, kind) in [(429, "rate_limit_error"), (503, "overloaded_error")] {
        // Arrange
        let upstream = MockServer::start().await;
        let refusal = json!({"error": {"message": "planted refusal", "type": "t"}});
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_json(refusal))
            .mount(&upstream)
            .await;
        let config = direct_config("anthropic")
            + &format!(
                "\n[retry]\nmax_attempts = 1\n\n\
                 [providers.other]\nformat = \"anthropic-messages\"\nbase_url = \"{}\"\n\
                 auth = \"bearer\"\ncredential = \"oauth://test-loopback#seat-a\"\n\n\
                 [models.m-other]\nprovider = \"other\"\nupstream = \"model-synthetic\"\n\n\
                 [aliases]\nchain = [\"m-other\", \"m\"]\n",
                upstream.uri()
            );
        let daemon =
            Daemon::start_over(&config, |creds| sign_in(creds, "test-loopback#seat-a")).await;

        // Act
        let first = (daemon.ask("chain").await, daemon.printed().await);
        daemon.sweep(1).await;
        let after_a_check = (daemon.ask("chain").await, daemon.printed().await);

        // Assert
        let answer = format!("upstream error (HTTP {status}): planted refusal");
        let listed = unusable(
            "login-o",
            "Not logged in, for under 1 min",
            "(not_logged_in)",
            "fix: routectl login anthropic",
        );
        let expected = ((status, answer), listed);
        assert_eq!([&first, &after_a_check], [&expected, &expected], "{kind}");
        daemon.stop().await;
    }
}
