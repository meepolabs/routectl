//! What a daemon does with the credentials file as it stands when its file
//! watch starts: a login written after the router was built is applied, and a
//! file nobody touched changes nothing and costs no token call.

use super::*;
use routectl_auth::{SecretRef, SecretStore as _};
use routectl_testkit::{CapturedEvent, with_capture};

const STORED: &str = "tok-synthetic-stored";
const HOUR: i64 = 3600;
const LOCAL: &str = "local-synthetic";
/// Due for renewal, with four minutes left.
const DUE: i64 = 240;
const EXPIRED: i64 = -60;

/// The seat of a login stored without the account id its model needs to load.
const NO_ACCOUNT: &str = "codex#c";

/// A stored login: its seat, its access token and the seconds it has left.
type Login = (&'static str, &'static str, i64);

/// Write `logins` as of `now`: a login written twice is the same record only
/// with the same `now`.
fn write_logins(creds: &Path, logins: &[Login], now: u64) {
    let providers: serde_json::Map<String, Value> = logins
        .iter()
        .map(|(seat, token, seconds_left)| {
            let expires_at = now.saturating_add_signed(*seconds_left);
            let record = json!({
                "access_token": token,
                "refresh_token": format!("rt-{seat}"),
                "token_type": "Bearer",
                "expires_at_unix": expires_at,
                "scopes": ["openid"],
                "account": {"email": null, "account_id": (*seat != NO_ACCOUNT).then_some(ACCOUNT)},
                "obtained_at_unix": expires_at - 3600
            });
            ((*seat).to_string(), record)
        })
        .collect();
    let doc = json!({"schema_version": 1, "providers": providers});
    write_file(creds, &doc.to_string());
}

fn write_file(creds: &Path, text: &str) {
    std::fs::write(creds, text).expect("write the credentials file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

/// The credentials file at some moment of the start.
#[derive(Clone, Copy, Debug)]
enum File {
    Missing,
    Damaged,
    /// Good logins in a file that other users can read, which is refused.
    #[cfg(unix)]
    Open(&'static [Login]),
    Holds(&'static [Login]),
    /// The logins, with this field of login a set, which no token endpoint
    /// decides.
    HoldsWithLocal(&'static [Login], &'static str),
}

impl File {
    fn put(self, creds: &Path, now: u64) {
        match self {
            Self::Missing => {
                if creds.exists() {
                    std::fs::remove_file(creds).expect("remove the credentials file");
                }
            }
            Self::Damaged => write_file(creds, "{"),
            #[cfg(unix)]
            Self::Open(logins) => {
                use std::os::unix::fs::PermissionsExt;
                write_logins(creds, logins, now);
                let mode = std::fs::Permissions::from_mode(0o644);
                std::fs::set_permissions(creds, mode).expect("chmod");
            }
            Self::Holds(logins) => write_logins(creds, logins, now),
            Self::HoldsWithLocal(logins, field) => {
                write_logins(creds, logins, now);
                let text = std::fs::read(creds).expect("read the credentials file");
                let mut doc: Value = serde_json::from_slice(&text).expect("JSON");
                doc["providers"]["codex#a"][field] = LOCAL.into();
                write_file(creds, &doc.to_string());
            }
        }
    }
}

/// Start over `at_open`, with the file as `before_watch` when its watch starts
/// if that is given.
async fn start(
    config_text: &str,
    at_open: File,
    script: ScriptedRefresh,
    before_watch: Option<File>,
) -> Daemon {
    start_with(config_text, at_open, script, move |creds, now| {
        if let Some(file) = before_watch {
            file.put(creds, now);
        }
    })
    .await
}

/// [`start`] with a gate that gets the path of the file and the time to write
/// logins for.
async fn start_with(
    config_text: &str,
    at_open: File,
    script: ScriptedRefresh,
    before_watch: impl FnOnce(&Path, u64) + Send + 'static,
) -> Daemon {
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials.json");
    let now = unix_now();
    at_open.put(&creds, now);
    let token_endpoint = Arc::new(ScriptedRefreshFlow::new(script));
    let flow = token_endpoint.clone();
    let store = OAuthStore::open_or_degraded_with_scripted_refresh_for_tests(&creds, flow)
        .await
        .expect("open the store");
    Daemon::start_on(config_text, dir, store, token_endpoint, move |_| {
        before_watch(&creds, now);
    })
    .await
}

fn renews() -> ScriptedRefresh {
    ScriptedRefresh::MintWithAccount(RENEWED.into(), ACCOUNT.into())
}

/// Wait until the store has taken over a file since it was opened.
async fn await_reload(store: &OAuthStore) {
    await_reloads(store, 1).await;
}

async fn await_reloads(store: &OAuthStore, count: u64) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while store.reload_generation() < count {
        assert!(tokio::time::Instant::now() < deadline, "no reload came");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn count(events: &[CapturedEvent], text: &str) -> usize {
    events.iter().filter(|e| e.message.contains(text)).count()
}

const VALID: File = File::Holds(&[("codex#a", STORED, HOUR)]);
const SAVED: File = File::Holds(&[("codex#a", RENEWED, HOUR)]);

#[tokio::test]
async fn a_login_saved_after_the_router_is_built_serves_without_a_restart() {
    let mut mismatches = Vec::new();
    for (case, at_open) in [
        ("no file", File::Missing),
        ("no login", File::Holds(&[])),
        ("another token", VALID),
        (
            "refused login",
            File::Holds(&[("codex#a", STORED, EXPIRED)]),
        ),
        ("damaged file", File::Damaged),
    ] {
        for layout in [Layout::PoolAndDirect, Layout::DirectOnly] {
            // Arrange
            let refused = ScriptedRefresh::RefreshExpired;
            let daemon = start(&layout.config_text(), at_open, refused, Some(SAVED)).await;

            for model in layout.models() {
                // Act
                let answer = daemon.settled_answer(model, false).await;

                // Assert
                let is_new_login = daemon.only_the_renewed_token_was_sent().await;
                if (answer, is_new_login) != (Answer::Served, true) {
                    mismatches.push(format!(
                        "{case}, {layout:?}, {model}: {answer:?}, new login: {is_new_login}"
                    ));
                }
            }
            daemon.stop().await;
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// `routectl logout` leaves a file without the login, also for the last one.
#[tokio::test]
async fn a_login_logged_out_after_the_router_is_built_is_not_used() {
    // Arrange
    let config_text = Layout::PoolAndDirect.config_text();
    let daemon = start(&config_text, VALID, renews(), Some(File::Holds(&[]))).await;
    await_reload(&daemon.store).await;

    // Act
    let answers = [
        daemon.send("pooled", false).await,
        daemon.send("direct", false).await,
    ];

    // Assert
    assert!(
        answers.iter().all(|answer| *answer != Answer::Served),
        "{answers:?}"
    );
    let received = daemon.upstream.received_requests().await;
    assert_eq!(received.expect("recording on").len(), 0);
    daemon.stop().await;
}

#[tokio::test]
async fn a_file_deleted_after_the_router_is_built_leaves_its_logins_in_use() {
    // Arrange
    let config_text = Layout::PoolAndDirect.config_text();

    // Act
    let run = async {
        let daemon = start(&config_text, VALID, renews(), Some(File::Missing)).await;
        let answers = [
            daemon.send("pooled", false).await,
            daemon.send("direct", false).await,
        ];
        let is_token_right = daemon.only_sent(STORED).await;
        let store = daemon.store.clone();
        // Stopping waits for the reload task, which reads the file first.
        daemon.stop().await;
        (answers, is_token_right, store.credential_keys().await)
    };
    let ((answers, is_token_right, logins), events) = with_capture(Box::pin(run)).await;

    // Assert
    assert_eq!((answers, is_token_right), ([Answer::Served; 2], true));
    assert_eq!(logins.into_iter().collect::<Vec<_>>(), ["codex#a"]);
    assert_eq!(count(&events, "credentials reload"), 0, "{events:?}");
}

#[tokio::test]
async fn a_file_that_comes_back_after_its_watch_started_is_applied() {
    for at_open in [VALID, File::Damaged] {
        // Arrange
        let config_text = Layout::PoolAndDirect.config_text();
        let daemon = start(&config_text, at_open, renews(), Some(File::Missing)).await;

        // Act
        SAVED.put(daemon.store.path(), unix_now());
        await_reload(&daemon.store).await;
        let answer = daemon.settled_answer("pooled", false).await;

        // Assert
        assert_eq!(answer, Answer::Served, "{at_open:?}");
        assert!(
            daemon.only_the_renewed_token_was_sent().await,
            "{at_open:?}"
        );
        daemon.stop().await;
    }
}

/// `(login, seconds left, does the token endpoint renew, model's answer, the
/// token it is served with, token calls)`. The calls are those of the build:
/// a request after it makes none, because the login is renewed or paused.
type UntouchedRow = (&'static str, File, bool, Answer, &'static str, u32);

/// Nothing is rebuilt or logged, a login renewed by the build is not taken for
/// a changed one, and a pause goes on.
#[tokio::test]
async fn a_file_nobody_touched_during_the_start_changes_nothing() {
    const IS_DUE: File = File::Holds(&[("codex#a", STORED, DUE)]);
    const IS_EXPIRED: File = File::Holds(&[("codex#a", STORED, EXPIRED)]);
    let rows: [UntouchedRow; 6] = [
        ("valid", VALID, true, Answer::Served, STORED, 0),
        ("due", IS_DUE, true, Answer::Served, RENEWED, 1),
        ("due, paused", IS_DUE, false, Answer::Served, STORED, 1),
        ("expired", IS_EXPIRED, true, Answer::Served, RENEWED, 1),
        (
            "expired, paused",
            IS_EXPIRED,
            false,
            Answer::Refused(503),
            "",
            1,
        ),
        ("no file", File::Missing, true, Answer::Refused(503), "", 0),
    ];
    let mut mismatches = Vec::new();
    for (case, file, renewal_works, answer, token, token_calls) in rows {
        // Arrange
        let script = if renewal_works {
            renews()
        } else {
            ScriptedRefresh::TokenEndpoint(503)
        };
        let config_text = Layout::PoolAndDirect.config_text();

        // Act
        let run = async {
            let daemon = start(&config_text, file, script, None).await;
            if !matches!(file, File::Missing) {
                await_reload(&daemon.store).await;
            }
            let answers = [
                daemon.send("pooled", false).await,
                daemon.send("pooled", true).await,
            ];
            let is_token_right = daemon.only_sent(token).await;
            let token_endpoint = daemon.token_endpoint.clone();
            // Stopping waits for the reload task, so all it did is done.
            daemon.stop().await;
            (answers, is_token_right, token_endpoint.post_count())
        };
        let (outcome, events) = with_capture(Box::pin(run)).await;

        // Assert
        let logged = count(&events, "credentials reload");
        if (outcome, logged) != (([answer; 2], true, token_calls), 0) {
            mismatches.push(format!("{case}: {outcome:?}, {logged} reload lines"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// Login a's renewal failed during the build. Login b, saved after it, is taken
/// up by a rebuild, which reads login a as well.
#[tokio::test]
async fn a_login_saved_during_the_start_leaves_the_pause_of_another_one() {
    const A: Login = ("codex#a", STORED, DUE);
    // Arrange
    let config_text = format!(
        "{}\n[providers.login-b]\nformat = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"oauth://codex#b\"\nauth = \"bearer\"\n\n\
         [models.b]\nprovider = \"login-b\"\nupstream = \"gpt-5-codex\"\n",
        Layout::PoolAndDirect.config_text()
    );
    let at_open = File::Holds(&[A]);
    let with_b = File::Holds(&[A, ("codex#b", RENEWED, HOUR)]);
    let failing = ScriptedRefresh::TokenEndpoint(503);
    let daemon = start(&config_text, at_open, failing, Some(with_b)).await;

    // Act
    let answer_b = daemon.settled_answer("b", false).await;
    let answer_a = daemon.send("pooled", false).await;

    // Assert
    assert_eq!((answer_b, answer_a), (Answer::Served, Answer::Served));
    assert_eq!(daemon.token_endpoint.post_count(), 1);
    daemon.stop().await;
}

#[tokio::test]
async fn a_file_still_damaged_when_its_watch_starts_is_reported_once() {
    // Arrange
    let config_text = Layout::PoolAndDirect.config_text();

    // Act
    let run = async {
        let daemon = start(&config_text, File::Damaged, renews(), None).await;
        let answer = daemon.send("pooled", false).await;
        daemon.stop().await;
        answer
    };
    let (answer, events) = with_capture(Box::pin(run)).await;

    // Assert
    assert_ne!(answer, Answer::Served);
    let lines: Vec<_> = events
        .iter()
        .filter(|event| event.message.contains("credentials reload"))
        .map(|event| (event.level, event.message.as_str()))
        .collect();
    let failed = "credentials reload failed; keeping previous in-memory cache";
    assert_eq!(lines, [(tracing::Level::WARN, failed)]);
}

#[path = "offline_start_login_state_tests.rs"]
mod login_state;

#[path = "offline_start_other_login_tests.rs"]
mod other_login;
