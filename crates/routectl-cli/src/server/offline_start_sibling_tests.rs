//! A login that is in service with four minutes left on its token, while the
//! router is rebuilt because another login came back and the token endpoint
//! fails for this one.

use super::*;
use routectl_auth::{PeekedAccessToken, RefreshOutcome};

const STORED_B: &str = "tok-synthetic-b";
const RENEWED_B: &str = "tok-synthetic-b-renewed";
/// Inside the refresh lead, with four minutes left.
const MINUTES_LEFT: u64 = 240;

/// The answers of login b while its own refresh fails and its token still has
/// [`MINUTES_LEFT`]: a request renews the token first and goes no further.
const DURING_THE_OUTAGE: (Answer, &[&str]) = (Answer::Refused(503), &[]);

/// How model `b`, which only login b can answer, reaches login b.
const LAYOUTS: [(&str, &str); 3] = [
    (
        "in the pool of login a",
        "[pools.team]\nmembers = [\"login-a\", \"login-b\"]\n\n\
         [models.b]\nprovider = \"login-b\"\nupstream = \"gpt-5-codex\"\n",
    ),
    (
        "in a pool of its own",
        "[pools.team]\nmembers = [\"login-a\"]\n\n[pools.solo]\nmembers = [\"login-b\"]\n\n\
         [models.b]\nprovider = \"solo\"\nupstream = \"gpt-5-codex\"\n",
    ),
    (
        "in no pool",
        "[pools.team]\nmembers = [\"login-a\"]\n\n\
         [models.b]\nprovider = \"login-b\"\nupstream = \"gpt-5-codex\"\n",
    ),
];

fn config_text(layout: &str) -> String {
    let login = |name: &str| {
        format!(
            "[providers.login-{name}]\nformat = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex#{name}\"\nauth = \"bearer\"\n\n"
        )
    };
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\npoll = false\n\n{}{}\
         [models.pooled]\nprovider = \"team\"\nupstream = \"gpt-5-codex\"\n\n\
         [models.a]\nprovider = \"login-a\"\nupstream = \"gpt-5-codex\"\n\n{layout}",
        login("a"),
        login("b"),
    )
}

/// Store login b with `seconds_left` on its token beside what is stored.
fn store_login_b(creds: &Path, seconds_left: u64) {
    let text = std::fs::read(creds).expect("read the credentials file");
    let mut doc: Value = serde_json::from_slice(&text).expect("credentials are JSON");
    let mut login = doc["providers"]["codex#a"].clone();
    login["access_token"] = STORED_B.into();
    login["expires_at_unix"] = (unix_now() + seconds_left).into();
    doc["providers"]["codex#b"] = login;
    std::fs::write(creds, doc.to_string()).expect("write the credentials file");
}

/// What followed the renewal of login a.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    is_a_back: bool,
    /// The answers to a whole and a streamed request for model `b`.
    answers: [Answer; 2],
    /// Bearers the upstream got for model `b`.
    sent: Vec<&'static str>,
    token_calls: u32,
}

/// Login b serves and comes to its last minutes; login a, out since the start,
/// is renewed; then the token endpoint fails again and login a's return
/// rebuilds the router. `before_b_is_asked` runs after that.
async fn ask_b_after_a_came_back(layout: &str, before_b_is_asked: impl FnOnce(&Daemon)) -> Outcome {
    let daemon = Daemon::start_over(&config_text(layout), |creds| {
        write_expired_login(creds);
        store_login_b(creds, 3600);
    })
    .await;
    assert_eq!(
        daemon.send("b", false).await,
        Answer::Served,
        "premise: login b is in service"
    );
    store_login_b(daemon.store.path(), MINUTES_LEFT);
    let deadline = tokio::time::Instant::now() + WAIT;
    while daemon.store.peek_access_token("codex#b").await != PeekedAccessToken::NotReady {
        assert!(tokio::time::Instant::now() < deadline, "no reload came");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    daemon.end_refresh_pause();
    daemon
        .token_endpoint
        .set_script(ScriptedRefresh::MintWithAccount(
            RENEWED.into(),
            ACCOUNT.into(),
        ));
    assert_eq!(
        daemon.store.refresh_if_due("codex", Some("a")).await,
        RefreshOutcome::Refreshed,
        "premise: login a is renewed"
    );
    daemon
        .token_endpoint
        .set_script(ScriptedRefresh::TokenEndpoint(503));
    let token_calls = daemon.token_endpoint.post_count();
    let is_a_back = daemon.settled_answer("a", false).await == Answer::Served;
    let received = daemon.bearers().await.len();

    before_b_is_asked(&daemon);
    let answers = [daemon.send("b", false).await, daemon.send("b", true).await];

    let outcome = Outcome {
        is_a_back,
        answers,
        sent: daemon.bearers().await.split_off(received),
        token_calls: daemon.token_endpoint.post_count() - token_calls,
    };
    daemon.stop().await;
    outcome
}

impl Daemon {
    /// The bearer of every request the upstream received, in order.
    async fn bearers(&self) -> Vec<&'static str> {
        let received = self.upstream.received_requests().await;
        received
            .expect("recording on")
            .iter()
            .map(|request| {
                let sent = request.headers.get("authorization");
                [RENEWED, STORED_B, RENEWED_B]
                    .into_iter()
                    .find(|token| {
                        sent.is_some_and(|sent| {
                            sent.as_bytes() == format!("Bearer {token}").as_bytes()
                        })
                    })
                    .unwrap_or("another token")
            })
            .collect()
    }
}

#[tokio::test]
async fn a_login_whose_refresh_fails_is_not_read_when_another_login_comes_back() {
    let (answer, sent) = DURING_THE_OUTAGE;
    let mut mismatches = Vec::new();
    for (case, layout) in LAYOUTS {
        let outcome = ask_b_after_a_came_back(layout, |_| {}).await;

        let expected = Outcome {
            is_a_back: true,
            answers: [answer; 2],
            sent: sent.to_vec(),
            // The first request's; the second meets the pause after it.
            token_calls: 1,
        };
        if outcome != expected {
            mismatches.push(format!("{case}: {outcome:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// No background refresh, reload or login runs between the outage and the
/// requests: the renewal is the first request's own token call.
#[tokio::test]
async fn that_login_serves_at_its_first_request_after_the_outage() {
    let mut mismatches = Vec::new();
    for (case, layout) in LAYOUTS {
        let outcome = ask_b_after_a_came_back(layout, |daemon| {
            daemon.end_refresh_pause();
            daemon
                .token_endpoint
                .set_script(ScriptedRefresh::MintWithAccount(
                    RENEWED_B.into(),
                    ACCOUNT.into(),
                ));
        })
        .await;

        let expected = Outcome {
            is_a_back: true,
            answers: [Answer::Served; 2],
            sent: vec![RENEWED_B; 2],
            token_calls: 1,
        };
        if outcome != expected {
            mismatches.push(format!("{case}: {outcome:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
