//! A daemon that starts with an expired stored login while the token endpoint
//! fails, end to end: the real boot build, the real background refresh, the
//! real credentials file watch and the reload it asks for. Once the background
//! refresh has renewed the login, requests are served by it again with no
//! signal, no new login and no restart.
//!
//! Token-endpoint answers come from the credential store's scripted refresh
//! seam. The provider keeps its vendor host; only the address it dials is a
//! loopback TLS front, so nothing leaves the machine. Every token is synthetic.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use arc_swap::ArcSwap;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_auth::oauth::unix_now;
use routectl_auth::{MemoryStore, OAuthStore};
use routectl_router::{BuildOptions, CURRENT_CONFIG_VERSION, Router, parse_config};
use routectl_testkit::tls_front::TlsFront;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::CompositeStore;
use super::router_build::test_build_options;
use super::seat_driver::SEAT_DRIVER_INTERVAL;
use super::serve::{DaemonTestSeams, serve_on_listener_with_injected_router};
use super::test_support::isolate_usage_db;

const WAIT: Duration = Duration::from_secs(10);
const RENEWED: &str = "tok-synthetic-renewed";
const ACCOUNT: &str = "acct-synthetic";
/// Past the longest refresh pause.
const PAUSE_OVER_SECS: u64 = 3600;

/// Which models dispatch through the one stored login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// Model `pooled` on a pool of the login, and model `direct` on it.
    PoolAndDirect,
    /// Model `direct` alone.
    DirectOnly,
}

impl Layout {
    const fn models(self) -> &'static [&'static str] {
        match self {
            Self::PoolAndDirect => &["pooled", "direct"],
            Self::DirectOnly => &["direct"],
        }
    }

    fn config_text(self) -> String {
        let mut text = format!(
            "version = {CURRENT_CONFIG_VERSION}\n[usage]\npoll = false\n\n\
             [providers.login-a]\nformat = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex#a\"\nauth = \"bearer\"\n\n\
             [models.direct]\nprovider = \"login-a\"\nupstream = \"gpt-5-codex\"\n\n"
        );
        if self == Self::PoolAndDirect {
            text.push_str(
                "[pools.team]\nmembers = [\"login-a\"]\n\n\
                 [models.pooled]\nprovider = \"team\"\nupstream = \"gpt-5-codex\"\n",
            );
        }
        text
    }
}

fn write_expired_login(creds: &Path) {
    let now = unix_now();
    let doc = json!({"schema_version": 1, "providers": {"codex#a": {
        "access_token": "tok-synthetic-expired",
        "refresh_token": "rtok-synthetic",
        "token_type": "Bearer",
        "expires_at_unix": now - 3600,
        "scopes": ["openid"],
        "account": {"email": null, "account_id": ACCOUNT},
        "obtained_at_unix": now - 7200
    }}});
    std::fs::write(creds, doc.to_string()).expect("write the credentials file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

async fn upstream() -> MockServer {
    let done = json!({
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": "completed", "model": "gpt-5-codex",
        "output": [{"type": "message", "id": "m1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "served", "annotations": []}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let events: String = [
        json!({"type": "response.created", "response": created}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"type": "message", "id": "m1", "role": "assistant",
                        "status": "in_progress", "content": []}}),
        json!({"type": "response.content_part.added", "output_index": 0, "content_index": 0,
               "part": {"type": "output_text", "text": "", "annotations": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
               "delta": "served"}),
        json!({"type": "response.completed", "response": done}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/backend-api/codex/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(events),
        )
        .mount(&server)
        .await;
    server
}

/// A daemon over one expired login whose token endpoint is scripted.
struct Daemon {
    base_url: String,
    store: OAuthStore,
    token_endpoint: Arc<ScriptedRefreshFlow>,
    /// The store's refresh-pause clock, which only [`Self::end_refresh_pause`]
    /// moves.
    pause_clock: AtomicU64,
    upstream: MockServer,
    /// The router the daemon serves from.
    router: Arc<ArcSwap<Router>>,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<routectl_core::Result<()>>,
    _front: TlsFront,
    _usage_dir: tempfile::TempDir,
    _dir: tempfile::TempDir,
}

impl Daemon {
    async fn start_during_an_outage(layout: Layout) -> Self {
        Self::start_over(&layout.config_text(), write_expired_login).await
    }

    /// Start over `config_text` and the credentials file `write_logins` writes.
    async fn start_over(config_text: &str, write_logins: impl FnOnce(&Path)) -> Self {
        Self::start_prepared(config_text, write_logins, |_, _| {}).await
    }

    /// [`Self::start_over`], once `prepare` has set up the store and its token
    /// endpoint.
    async fn start_prepared(
        config_text: &str,
        write_logins: impl FnOnce(&Path),
        prepare: impl FnOnce(&OAuthStore, &ScriptedRefreshFlow),
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials.json");
        write_logins(&creds);
        let token_endpoint = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Transient));
        let store =
            OAuthStore::open_with_scripted_refresh_for_tests(&creds, token_endpoint.clone())
                .await
                .expect("open the scripted store");
        prepare(&store, &token_endpoint);
        Self::start_on(config_text, dir, store, token_endpoint, |_| {}).await
    }

    /// Start on `store`, whose credentials file is in `dir`. `before_watch`
    /// runs between the build of the router and the start of the file watch,
    /// with the address the daemon will serve on.
    async fn start_on(
        config_text: &str,
        dir: tempfile::TempDir,
        store: OAuthStore,
        token_endpoint: Arc<ScriptedRefreshFlow>,
        before_watch: impl FnOnce(SocketAddr) + Send + 'static,
    ) -> Self {
        let pause_clock = unix_now();
        store.set_cooldown_clock_for_tests(pause_clock);
        let mut config = parse_config(config_text).expect("fixture parses");
        let usage_dir = isolate_usage_db(&mut config);
        let upstream = upstream().await;
        let front = TlsFront::start("chatgpt.com", *upstream.address()).await;
        let options = BuildOptions::new()
            .with_mint_installation_id(false)
            .with_cookie_path_for_tests(dir.path().join("cookies.json"))
            .with_persist_cookie_jar(false)
            .with_host_resolved_to_and_root_ca_for_tests(front.addr, &front.ca_pem);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("local address");
        let base_url = format!("http://{address}");
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let (observer, observed) = tokio::sync::oneshot::channel();
        let serve = Box::pin(serve_on_listener_with_injected_router(
            Arc::new(config),
            listener,
            None,
            None,
            DaemonTestSeams {
                managed_store: Some(CompositeStore::with_oauth(
                    MemoryStore::new(),
                    store.clone(),
                )),
                router_observer: Some(observer),
                shutdown: Some(shutdown),
                before_watch: Some(Box::new(move || before_watch(address))),
                ..DaemonTestSeams::default()
            },
        ));
        let task = tokio::spawn(test_build_options::OPTIONS.scope(options, serve));
        let router = tokio::time::timeout(WAIT, observed)
            .await
            .expect("the daemon publishes its router or stops");
        let Ok(router) = router else {
            panic!("the daemon did not start: {:?}", task.await);
        };
        let daemon = Self {
            base_url,
            store,
            token_endpoint,
            pause_clock: AtomicU64::new(pause_clock),
            upstream,
            router,
            stop,
            task,
            _front: front,
            _usage_dir: usage_dir,
            _dir: dir,
        };
        daemon.await_sweeps(0).await;
        daemon
    }

    /// Wait until the background refresh has finished `count` sweeps.
    async fn await_sweeps(&self, count: u64) {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Ok(reply) = reqwest::get(format!("{}/status/health", self.base_url)).await
                && let Ok(health) = reply.json::<Value>().await
                && health["data"]["seat_driver"]["running"] == true
                && health["data"]["seat_driver"]["sweeps"] == count
            {
                return;
            }
            assert!(!self.task.is_finished(), "the daemon stopped");
            assert!(
                tokio::time::Instant::now() < deadline,
                "the background refresh never finished sweep {count}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn end_refresh_pause(&self) {
        let now = self
            .pause_clock
            .fetch_add(PAUSE_OVER_SECS, Ordering::SeqCst)
            + PAUSE_OVER_SECS;
        self.store.set_cooldown_clock_for_tests(now);
    }

    /// Let the background refresh run its next sweep, the `count`th.
    async fn sweep(&self, count: u64) {
        self.end_refresh_pause();
        tokio::time::pause();
        tokio::time::advance(SEAT_DRIVER_INTERVAL).await;
        tokio::time::resume();
        self.await_sweeps(count).await;
    }

    async fn send(&self, model: &str, is_streamed: bool) -> Answer {
        let reply = reqwest::Client::new()
            .post(format!("{}/v1/messages", self.base_url))
            .header("anthropic-version", "2023-06-01")
            .json(
                &json!({"model": model, "max_tokens": 16, "stream": is_streamed,
                          "messages": [{"role": "user", "content": "hi"}]}),
            )
            .send()
            .await
            .expect("the daemon answers");
        let status = reply.status().as_u16();
        let body = reply.text().await.expect("a body");
        if status == 200
            && body.contains("served")
            && body.contains("event: message_stop") == is_streamed
        {
            Answer::Served
        } else {
            Answer::Refused(status)
        }
    }

    /// The answer to `model`, once it is served or [`WAIT`] has passed.
    async fn settled_answer(&self, model: &str, is_streamed: bool) -> Answer {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let answer = self.send(model, is_streamed).await;
            if answer == Answer::Served || tokio::time::Instant::now() >= deadline {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Whether every request the upstream received carried the renewed token.
    async fn only_the_renewed_token_was_sent(&self) -> bool {
        self.only_sent(RENEWED).await
    }

    /// Whether every request the upstream received carried `token`.
    async fn only_sent(&self, token: &str) -> bool {
        let received = self.upstream.received_requests().await;
        let bearer = format!("Bearer {token}");
        received.expect("recording on").iter().all(|request| {
            request
                .headers
                .get("authorization")
                .is_some_and(|sent| sent.as_bytes() == bearer.as_bytes())
        })
    }

    /// Stop the daemon and return the folder of its credentials file.
    async fn stop(self) -> tempfile::TempDir {
        // It holds a usage handle, for which the stop would wait.
        drop(self.router);
        self.stop.send(()).expect("the daemon holds the trigger");
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("the daemon stops")
            .expect("the daemon does not panic")
            .expect("the daemon stops cleanly");
        self._dir
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Served,
    Refused(u16),
}

/// The file is locked for longer than the build of the start waits for the
/// login it renews, and is free soon after.
#[tokio::test]
async fn a_login_the_start_gave_up_for_a_locked_file_serves_without_a_restart() {
    const ATTEMPT: Duration = Duration::from_millis(300);
    for is_streamed in [false, true] {
        // Arrange
        let text = Layout::PoolAndDirect.config_text();
        let daemon = Daemon::start_prepared(&text, write_expired_login, |store, endpoint| {
            endpoint.set_script(ScriptedRefresh::MintWithAccount(
                RENEWED.into(),
                ACCOUNT.into(),
            ));
            store.set_lock_wait_for_tests(ATTEMPT);
            let lock = store.path().with_file_name("credentials.json.lock");
            let lock = std::fs::File::create(lock).expect("the lock file");
            lock.lock().expect("lock");
            std::thread::spawn(move || {
                std::thread::sleep(ATTEMPT * 2);
                drop(lock);
            });
        })
        .await;

        // Act
        let answer = daemon.settled_answer("pooled", is_streamed).await;

        // Assert
        assert_eq!(answer, Answer::Served, "streamed: {is_streamed}");
        assert_eq!(daemon.token_endpoint.post_count(), 1);
        assert!(daemon.only_the_renewed_token_was_sent().await);
        daemon.stop().await;
    }
}

#[tokio::test]
async fn a_login_expired_at_an_offline_start_serves_again_once_the_background_refresh_renews_it() {
    let mut mismatches = Vec::new();
    for layout in [Layout::PoolAndDirect, Layout::DirectOnly] {
        for failed_sweeps in [0, 1] {
            // Arrange
            let daemon = Daemon::start_during_an_outage(layout).await;
            for sweep in 1..=failed_sweeps {
                daemon.sweep(sweep).await;
            }
            for model in layout.models() {
                assert_eq!(
                    daemon.send(model, false).await,
                    Answer::Refused(503),
                    "{layout:?}, {model}: premise, out during the outage"
                );
            }
            let posts_during_the_outage = daemon.token_endpoint.post_count();

            // Act
            daemon
                .token_endpoint
                .set_script(ScriptedRefresh::MintWithAccount(
                    RENEWED.into(),
                    ACCOUNT.into(),
                ));
            daemon.sweep(failed_sweeps + 1).await;

            // Assert
            for model in layout.models() {
                for is_streamed in [false, true] {
                    let answer = daemon.settled_answer(model, is_streamed).await;
                    if answer != Answer::Served {
                        mismatches.push(format!(
                            "{layout:?}, {failed_sweeps} failed sweeps, {model}, \
                             streamed: {is_streamed}: {answer:?}"
                        ));
                    }
                }
            }
            assert_eq!(
                daemon.token_endpoint.post_count(),
                posts_during_the_outage + 1,
                "{layout:?}: the renewal is the only token call after the outage"
            );
            assert!(daemon.only_the_renewed_token_was_sent().await, "{layout:?}");
            daemon.stop().await;
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[path = "offline_start_file_change_tests.rs"]
mod file_change;

#[path = "offline_start_sibling_tests.rs"]
mod sibling;

#[path = "failed_refresh_daemon_tests.rs"]
mod failed_refresh;
