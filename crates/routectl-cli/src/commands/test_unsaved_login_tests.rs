//! `routectl test` over a login that is renewed and cannot be saved at once.
//! The refresh token in the file is spent then, and the end of the command
//! loses the new one, so the command waits for a locked file and fails when
//! the login is not saved, also when another login answered.

use std::cell::Cell;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_auth::oauth::unix_now;
use routectl_auth::{MemoryStore, OAuthStore};
use routectl_router::{CURRENT_CONFIG_VERSION, parse_config};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::run_with;
use crate::server::CompositeStore;

const NOT_SAVED: &str = "auth: the renewed login could not be saved";
/// How long one attempt to save waits for the lock.
const ATTEMPT: Duration = Duration::from_millis(50);

/// Login a with four minutes left and login b with an hour, model `m` on login
/// a, and the alias `chain` over it and a model on login b.
struct Rig {
    upstream: MockServer,
    flow: Arc<ScriptedRefreshFlow>,
    store: OAuthStore,
    creds: PathBuf,
    _xdg: routectl_testkit::ScopedEnv,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new() -> Self {
        let upstream = MockServer::start().await;
        let answer = ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "model": "claude-sonnet-4-6", "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }));
        Mock::given(method("POST"))
            .respond_with(answer)
            .mount(&upstream)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let creds = dir.path().join("credentials.json");
        let now = unix_now();
        let login = |name: &str, left: u64| {
            json!({"access_token": format!("tok-{name}"), "refresh_token": format!("rtok-{name}"),
                   "token_type": "Bearer", "expires_at_unix": now + left, "scopes": [],
                   "account": {"email": null, "account_id": null},
                   "obtained_at_unix": now + left - 3600})
        };
        let stored = json!({"schema_version": 1, "providers": {
            "test-loopback#a": login("a", 240), "test-loopback#b": login("b", 3600)}});
        std::fs::write(&creds, stored.to_string()).expect("write the credentials file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let renews = ScriptedRefresh::Mint("tok-renewed".into());
        let flow = Arc::new(ScriptedRefreshFlow::new(renews));
        let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
            .await
            .expect("open the store");
        store.set_lock_wait_for_tests(ATTEMPT);
        Self {
            upstream,
            flow,
            store,
            creds,
            _xdg: xdg,
            _dir: dir,
        }
    }

    fn lock_file(&self) -> PathBuf {
        self.creds.with_file_name("credentials.json.lock")
    }

    /// Run `routectl test <target>` and return its failure, if any.
    async fn test(&self, target: &str, attempt_ms: Option<u64>) -> Option<String> {
        let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\n");
        if let Some(ms) = attempt_ms {
            text.push_str(&format!("request_timeout_ms = {ms}\n"));
        }
        for (login, model) in [("a", "m"), ("b", "other")] {
            text.push_str(&format!(
                "[providers.{login}]\nformat = \"anthropic-messages\"\nbase_url = \"{}\"\n\
                 credential = \"oauth://test-loopback#{login}\"\nauth = \"bearer\"\n\
                 [models.{model}]\nprovider = \"{login}\"\nupstream = \"claude-sonnet-4-6\"\n",
                self.upstream.uri()
            ));
        }
        text.push_str("[aliases]\nchain = [\"m\", \"other\"]\n");
        let config = parse_config(&text).expect("the config parses");
        let store = CompositeStore::with_oauth(MemoryStore::new(), self.store.clone());
        let result = run_with(config, store, target, "Hi.").await;
        result.err().map(|err| err.to_string())
    }

    /// The tokens the upstream was sent.
    async fn sent(&self) -> Vec<String> {
        let requests = self
            .upstream
            .received_requests()
            .await
            .expect("recording on");
        let bearer = |request: &wiremock::Request| {
            let sent = request.headers["authorization"].to_str().expect("ASCII");
            sent.strip_prefix("Bearer ").expect("a bearer").to_string()
        };
        requests.iter().map(bearer).collect()
    }

    fn is_saved(&self) -> bool {
        let file = std::fs::read_to_string(&self.creds).expect("read the credentials file");
        file.contains("tok-renewed")
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_renewed_login_that_cannot_be_saved_fails_the_command_whoever_answers() {
    for (target, can_be_saved, failure, sent) in [
        ("m", true, None, vec!["tok-renewed"]),
        ("m", false, Some(NOT_SAVED), vec![]),
        ("chain", false, Some(NOT_SAVED), vec!["tok-b"]),
    ] {
        // Arrange
        let rig = Rig::new().await;
        if !can_be_saved {
            std::fs::create_dir(rig.lock_file()).expect("block the save");
        }

        // Act
        let result = rig.test(target, None).await;

        // Assert
        let case = format!("{target}, can be saved: {can_be_saved}");
        assert_eq!(result.as_deref(), failure, "{case}");
        assert_eq!(rig.sent().await, sent, "{case}");
        assert_eq!(rig.is_saved(), can_be_saved, "{case}");
        assert_eq!(rig.flow.post_count(), 1, "{case}");
    }
}

/// In the last row the request gives login a up at its deadline and login b
/// answers it, long before the lock is free.
#[tokio::test]
#[serial_test::serial]
async fn the_command_ends_only_once_a_locked_file_is_free_and_the_login_saved() {
    for (target, attempt_ms, sent) in [
        ("m", None, "tok-renewed"),
        ("chain", None, "tok-renewed"),
        ("chain", Some(300), "tok-b"),
    ] {
        // Arrange
        let case = format!("{target}, {attempt_ms:?}");
        let rig = Rig::new().await;
        let lock = File::create(rig.lock_file()).expect("the lock file");
        lock.lock().expect("lock");
        let has_ended = Cell::new(false);

        // Act
        let command = async {
            let result = rig.test(target, attempt_ms).await;
            has_ended.set(true);
            result
        };
        let (result, ended_while_locked) = tokio::join!(command, async {
            let is_ready = async {
                while rig.store.renewal_failures().is_empty()
                    || (attempt_ms.is_some() && rig.sent().await.is_empty())
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let in_time = tokio::time::timeout(Duration::from_secs(20), is_ready).await;
            in_time.expect("the save is overdue");
            tokio::time::sleep(ATTEMPT * 2).await;
            let ended = has_ended.get();
            drop(lock);
            ended
        });

        // Assert
        assert!(!ended_while_locked, "{case}");
        assert_eq!(result, None, "{case}");
        assert!(rig.is_saved(), "{case}");
        assert_eq!(rig.sent().await, [sent], "{case}");
        assert_eq!(rig.flow.post_count(), 1, "{case}");
    }
}
