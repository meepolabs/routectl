//! A client that drops its connection to the daemon while the login of its
//! request is renewed, and a daemon that stops meanwhile. The token endpoint
//! accepts each refresh token once.

use super::*;
use crate::server::serve::{DaemonTestSeams, serve_on_listener_with_injected_router};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;
use wiremock::matchers::body_partial_json;

/// Inside the time before expiry in which an hour-long token is renewed.
const MINUTES_LEFT: u64 = 240;

#[derive(Clone, Copy, Debug)]
enum Reply {
    Mints,
    Answers(u16),
    Panics,
}

/// Takes a call when it arrives, which spends the refresh token, and answers
/// it once the endpoint is let go.
#[derive(Debug)]
struct HeldEndpoint {
    reply: Reply,
    unspent: Mutex<String>,
    calls: AtomicUsize,
    answers: AtomicUsize,
    is_held: watch::Sender<bool>,
}

impl HeldEndpoint {
    fn new(reply: Reply) -> Arc<Self> {
        Arc::new(Self {
            reply,
            unspent: Mutex::new(REFRESH_TOKEN.into()),
            calls: AtomicUsize::new(0),
            answers: AtomicUsize::new(0),
            is_held: watch::Sender::new(true),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn let_go(&self) {
        self.is_held.send_replace(false);
    }

    async fn until_called(&self) {
        eventually("the token call", || self.calls() == 1).await;
    }
}

#[async_trait::async_trait]
impl TokenEndpoint for HeldEndpoint {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = format!("{refresh_token}-next");
        let is_unspent = {
            let mut unspent = self.unspent.lock().expect("unspent");
            let is_unspent = *unspent == refresh_token;
            if is_unspent {
                unspent.clone_from(&next);
            }
            is_unspent
        };
        let mut is_held = self.is_held.subscribe();
        is_held.wait_for(|is_held| !is_held).await.expect("open");
        self.answers.fetch_add(1, Ordering::SeqCst);
        match self.reply {
            Reply::Mints if is_unspent => ScriptedRefresh::MintPair {
                access: MINTED.into(),
                refresh: next,
                expires_in: Some(3600),
            },
            Reply::Mints => ScriptedRefresh::RefreshExpired,
            Reply::Answers(status) => ScriptedRefresh::TokenEndpoint(status),
            Reply::Panics => panic!("scripted panic about {refresh_token}"),
        }
    }
}

async fn eventually(what: &str, check: impl Fn() -> bool + Send + Sync) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("never: {what}"));
}

#[derive(Clone, Copy, Debug)]
enum Renewal {
    AheadOfExpiry,
    AfterA401,
}

/// The daemon over the router and servers of a [`Rig`], with one login that is
/// renewed for the first request.
struct Daemon {
    creds: PathBuf,
    oauth: Arc<routectl_auth::OAuthStore>,
    config: Arc<Config>,
    upstream: MockServer,
    gate: AnswerGate,
    _usage_dir: tempfile::TempDir,
    endpoint: Arc<HeldEndpoint>,
    base: String,
    stop: Option<oneshot::Sender<()>>,
    serving: tokio::task::JoinHandle<()>,
}

impl Daemon {
    async fn start(dir: &Path, renewal: Renewal, reply: Reply) -> Self {
        let endpoint = HeldEndpoint::new(reply);
        let flow = ScriptedRefreshFlow::answered_by(endpoint.clone());
        let rig = Rig::with_token_endpoint(dir, REFRESH_TOKEN, INVALID_CREDENTIAL, flow).await;
        rig.oauth.keep_running();
        Mock::given(header("authorization", format!("Bearer {MINTED}")))
            .and(body_partial_json(serde_json::json!({"stream": true})))
            .respond_with(ResponseTemplate::new(200).set_body_raw(sse_reply(), "text/event-stream"))
            .with_priority(1)
            .mount(&rig.upstream)
            .await;
        if matches!(renewal, Renewal::AheadOfExpiry) {
            write_logins_expiring(&rig.creds, rig.stamp, REJECTED, REFRESH_TOKEN, MINUTES_LEFT);
            rig.oauth.reload_from_disk().await.expect("reload");
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("local address"));
        let Rig {
            creds,
            oauth,
            config,
            swap,
            upstream,
            gate,
            _usage_dir,
            ..
        } = rig;
        let router = Arc::into_inner(swap).expect("one owner").into_inner();
        let serving_config = config.clone();
        let store = CompositeStore::with_oauth(MemoryStore::new(), (*oauth).clone());
        let (stop, stopped) = oneshot::channel();
        let seams = DaemonTestSeams {
            injected_router: Arc::into_inner(router),
            shutdown: Some(stopped),
            managed_store: Some(store),
            must_drain_usage: true,
            ..DaemonTestSeams::default()
        };
        let serving = tokio::spawn(async move {
            serve_on_listener_with_injected_router(serving_config, listener, None, None, seams)
                .await
                .expect("the daemon serves");
        });
        let health = format!("{base}/health");
        tokio::time::timeout(Duration::from_secs(20), async {
            while !reqwest::get(&health)
                .await
                .is_ok_and(|answer| answer.status().is_success())
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the daemon answers /health");
        Self {
            creds,
            oauth,
            config,
            upstream,
            gate,
            _usage_dir,
            endpoint,
            base,
            stop: Some(stop),
            serving,
        }
    }

    fn message(&self, streamed: bool) -> reqwest::RequestBuilder {
        self.message_to("solo", streamed)
    }

    fn message_to(&self, model: &str, streamed: bool) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("{}/v1/messages", self.base))
            .header("anthropic-version", "2023-06-01")
            .json(&serde_json::json!({
                "model": model,
                "max_tokens": 16,
                "stream": streamed,
                "messages": [{"role": "user", "content": "hi"}]
            }))
    }

    /// Drop `client`'s connection, and return once the daemon has recorded
    /// the end of its request.
    async fn leaves(&self, client: WaitingClient) {
        client.0.abort();
        assert!(client.0.await.is_err(), "the client was waiting");
        eventually("the daemon sees the client leave", || {
            self.recorded_requests() == 1
        })
        .await;
    }

    fn recorded_requests(&self) -> i64 {
        routectl_usage::open_readonly(&self.config.usage.db_path)
            .expect("read-only open")
            .conn()
            .query_row("SELECT COUNT(*) FROM requests", [], |row| row.get(0))
            .expect("count")
    }

    fn stored_token(&self) -> String {
        let text = std::fs::read(&self.creds).expect("read creds");
        let doc: serde_json::Value = serde_json::from_slice(&text).expect("json");
        let token = &doc["providers"][SEAT_A]["access_token"];
        token.as_str().expect("a stored token").to_string()
    }
}

/// A client whose request waits for the token call. The client of a stream
/// has its response head by then.
struct WaitingClient(tokio::task::JoinHandle<()>);

impl WaitingClient {
    async fn send(request: reqwest::RequestBuilder, streamed: bool) -> Self {
        let has_head = Arc::new(AtomicBool::new(false));
        let head_arrived = has_head.clone();
        let connection = tokio::spawn(async move {
            let response = request.send().await.expect("a response head");
            head_arrived.store(true, Ordering::SeqCst);
            let _ = response.bytes().await;
        });
        if streamed {
            eventually("the head of the stream", || has_head.load(Ordering::SeqCst)).await;
        }
        Self(connection)
    }
}

pub(super) fn sse_reply() -> String {
    [
        serde_json::json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "content": [],
            "model": "claude-sonnet-4-6", "stop_reason": null,
            "usage": {"input_tokens": 1, "output_tokens": 1}}}),
        serde_json::json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        serde_json::json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "ok"}}),
        serde_json::json!({"type": "content_block_stop", "index": 0}),
        serde_json::json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 1}}),
        serde_json::json!({"type": "message_stop"}),
    ]
    .iter()
    .map(|event| {
        let kind = event["type"].as_str().expect("a type");
        format!("event: {kind}\ndata: {event}\n\n")
    })
    .collect()
}

/// The lock of the credentials file, which keeps the renewed login from being
/// saved until it is let go.
struct BusyFile {
    _lock: std::fs::File,
}

impl BusyFile {
    fn occupy(daemon: &Daemon) -> Self {
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(daemon.creds.with_file_name("credentials.json.lock"))
            .expect("open the lock file");
        lock.lock().expect("lock");
        Self { _lock: lock }
    }
}

#[derive(Clone, Copy, Debug)]
enum Leaves {
    DuringTheCall,
    AfterTheAnswer,
}

/// One client leaves while its login is renewed, then another one asks:
/// status, whether the reply is whole, the token calls and the stored token.
async fn next_client_after(
    renewal: Renewal,
    streamed: bool,
    leaves: Leaves,
) -> (u16, bool, usize, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let daemon = Daemon::start(dir.path(), renewal, Reply::Mints).await;
    let endpoint = &daemon.endpoint;

    let client = WaitingClient::send(daemon.message(streamed), streamed).await;
    endpoint.until_called().await;
    let next = daemon.message(streamed).send();
    let next = match leaves {
        Leaves::DuringTheCall => {
            daemon.leaves(client).await;
            let let_go_later = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                endpoint.let_go();
            };
            tokio::join!(next, let_go_later).0
        }
        Leaves::AfterTheAnswer => {
            let busy = BusyFile::occupy(&daemon);
            endpoint.let_go();
            eventually("the answer", || {
                endpoint.answers.load(Ordering::SeqCst) == 1
            })
            .await;
            daemon.leaves(client).await;
            drop(busy);
            next.await
        }
    }
    .expect("the daemon answers");

    let status = next.status().as_u16();
    let body = next.text().await.expect("a body");
    daemon.serving.abort();
    let is_whole = body.contains("\"ok\"") && body.contains("message_stop") == streamed;
    (status, is_whole, endpoint.calls(), daemon.stored_token())
}

#[tokio::test]
#[serial_test::serial]
async fn the_next_client_is_served_without_a_new_login_after_one_left_during_the_renewal() {
    let mut mismatches = Vec::new();
    for renewal in [Renewal::AheadOfExpiry, Renewal::AfterA401] {
        for streamed in [false, true] {
            for leaves in [Leaves::DuringTheCall, Leaves::AfterTheAnswer] {
                // Act
                let outcome = Box::pin(next_client_after(renewal, streamed, leaves)).await;

                // Assert
                if outcome != (200, true, 1, MINTED.to_string()) {
                    mismatches.push(format!(
                        "{renewal:?}, streamed: {streamed}, {leaves:?}: {outcome:?}"
                    ));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "\n{}", mismatches.join("\n"));
}

/// The token call for the stored login fails after another login was stored.
#[tokio::test]
#[serial_test::serial]
async fn a_client_that_waited_for_a_failed_renewal_is_served_with_the_login_stored_meanwhile() {
    for streamed in [false, true] {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let daemon = Daemon::start(dir.path(), Renewal::AheadOfExpiry, Reply::Answers(503)).await;
        let client = async {
            let answer = daemon.message(streamed).send().await.expect("an answer");
            (
                answer.status().as_u16(),
                answer.text().await.expect("a body"),
            )
        };

        // Act
        let ((status, body), ()) = tokio::join!(client, async {
            daemon.endpoint.until_called().await;
            let now = routectl_auth::oauth::unix_now();
            write_logins(&daemon.creds, now, MINTED, "rtok-of-the-new-login");
            daemon.oauth.reload_from_disk().await.expect("reload");
            daemon.endpoint.let_go();
        });
        daemon.serving.abort();

        // Assert
        let is_whole = body.contains("\"ok\"") && body.contains("message_stop") == streamed;
        assert_eq!(
            (status, is_whole),
            (200, true),
            "streamed {streamed}: {body}"
        );
        assert_eq!(daemon.endpoint.calls(), 1);
    }
}

/// Run `test` with everything the process logs in a file.
fn logged(name: &str, test: impl AsyncFnOnce(&Path, &(dyn Fn() -> String + Sync))) {
    crate::test_child::in_child(module_path!(), name, &[], |home| {
        let log = home.join("test.log");
        let file = std::fs::File::create(&log).expect("log file");
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(Arc::new(file))
            .init();
        let read = || std::fs::read_to_string(&log).expect("the log");
        crate::test_child::current_thread(test(home, &read));
    });
}

#[test]
fn a_call_that_fails_after_the_client_left_is_logged_under_its_request() {
    const REQUEST_ID: &str = "the-client-that-left";
    logged(
        "a_call_that_fails_after_the_client_left_is_logged_under_its_request",
        async |home, log| {
            // Arrange
            let daemon = Daemon::start(home, Renewal::AfterA401, Reply::Answers(503)).await;
            let request = daemon.message(false).header("x-request-id", REQUEST_ID);

            // Act
            let client = WaitingClient::send(request, false).await;
            daemon.endpoint.until_called().await;
            daemon.leaves(client).await;
            daemon.endpoint.let_go();
            let lines = |text: &str| -> Vec<String> {
                let log = log();
                let lines = log.lines().filter(|line| line.contains(text));
                lines.map(str::to_string).collect()
            };
            eventually("the failure in the log", || {
                !lines("oauth_refresh_cooldown_entered").is_empty()
            })
            .await;
            daemon.serving.abort();

            // Assert
            let failures = lines("oauth_refresh_cooldown_entered");
            assert_eq!(failures.len(), 1, "{failures:?}");
            assert!(failures[0].contains(REQUEST_ID), "{failures:?}");
            let ends: Vec<String> = ["request finished", "request ended", "request refused"]
                .into_iter()
                .flat_map(lines)
                .filter(|line| line.contains(REQUEST_ID))
                .collect();
            assert_eq!(ends.len(), 1, "{ends:?}");
            for token in [REJECTED, REFRESH_TOKEN] {
                assert!(!log().contains(token), "a token is in the log");
            }
        },
    );
}

/// The detail stays in the log, where only a whole request writes one, and the
/// panic's own text in neither.
#[test]
fn a_client_whose_renewal_panics_reads_the_words_of_any_login_failure() {
    logged(
        "a_client_whose_renewal_panics_reads_the_words_of_any_login_failure",
        async |home, log| {
            for (streamed, words) in [
                (
                    false,
                    "auth error: server-side credential resolution failed; \
                     run `routectl doctor` to see why",
                ),
                (
                    true,
                    "upstream stream error; run `routectl doctor` to see why",
                ),
            ] {
                // Arrange
                let dir = home.join(format!("streamed-{streamed}"));
                let daemon = Daemon::start(&dir, Renewal::AfterA401, Reply::Panics).await;
                if !streamed {
                    daemon.endpoint.let_go();
                }

                // Act: the head of a stream is there before the panic.
                let answer = daemon.message(streamed).send().await.expect("an answer");
                daemon.endpoint.let_go();
                let body = answer.text().await.expect("a body");
                daemon.serving.abort();

                // Assert
                assert!(body.contains(words), "streamed {streamed}: {body}");
                assert!(!body.contains("interrupted"), "{body}");
            }
            let log = log();
            let lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("auth: internal: the token refresh was interrupted"))
                .collect();
            assert_eq!(lines.len(), 1, "of the whole request: {lines:?}");
            assert!(!log.contains("scripted panic"), "{log}");
        },
    );
}

/// What a stop came to while a token call was out.
struct Stop {
    /// From the word to stop to the end of the runtime.
    took: Duration,
    stored_token: String,
    /// Usage rows of requests, read once the process would be gone.
    recorded: i64,
}

/// The endpoint answers this long after the word to stop, or never. A daemon
/// that has ended by then takes its runtime, and so the call, with it.
fn stop_during_the_call(client_left: bool, answers_after: Option<Duration>) -> Stop {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let (daemon, started) = runtime.block_on(async {
        let mut daemon = Daemon::start(dir.path(), Renewal::AheadOfExpiry, Reply::Mints).await;
        let client = WaitingClient::send(daemon.message(false), false).await;
        daemon.endpoint.until_called().await;
        if client_left {
            daemon.leaves(client).await;
        }
        let started = Instant::now();
        let stop = daemon.stop.take().expect("not stopped");
        stop.send(()).expect("the daemon runs");
        let answer = async {
            match answers_after {
                Some(after) => tokio::time::sleep(after).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            ended = &mut daemon.serving => ended.expect("the daemon ends"),
            () = answer => {
                daemon.endpoint.let_go();
                (&mut daemon.serving).await.expect("the daemon ends");
            }
        }
        (daemon, started)
    });
    drop(runtime);
    Stop {
        took: started.elapsed(),
        stored_token: daemon.stored_token(),
        recorded: daemon.recorded_requests(),
    }
}

/// The endpoint has the call and never answers: the stop gives it up at the
/// deadline of the drain, and what the answer would have brought is not stored.
/// The daemon ends well only when no usage producer is left, so the call that
/// is still out holds none.
#[test]
#[serial_test::serial]
fn a_stop_gives_up_a_token_call_whose_client_left_at_its_deadline() {
    let stop = stop_during_the_call(true, None);

    let deadline = crate::server::serve::DRAIN_DEADLINE;
    assert!(stop.took >= deadline, "{:?}", stop.took);
    assert_eq!(stop.stored_token, REJECTED);
    assert_eq!(stop.recorded, 1);
}

#[test]
#[serial_test::serial]
fn a_stop_stores_the_token_renewed_for_a_client_that_waits_or_has_left() {
    for client_left in [false, true] {
        let stop = stop_during_the_call(client_left, Some(Duration::from_millis(300)));

        assert_eq!(stop.stored_token, MINTED, "client left: {client_left}");
        assert_eq!(stop.recorded, 1, "client left: {client_left}");
    }
}

/// The upstream rejects the login of a request after the deadline of the drain.
/// The request goes on to the other login of its pool, as after any failure that
/// may pass.
#[test]
fn a_request_given_up_by_the_stop_goes_on_without_a_token_call() {
    logged(
        "a_request_given_up_by_the_stop_goes_on_without_a_token_call",
        async |home, log| {
            // Arrange
            let mut daemon = Daemon::start(home, Renewal::AfterA401, Reply::Mints).await;
            daemon.endpoint.let_go();
            daemon.gate.hold_new_connections(true);
            let request = daemon.message_to("pooled", false).send();
            let client = tokio::spawn(async move {
                let answer = request.await.expect("an answer");
                (answer.status(), answer.text().await.expect("a body"))
            });
            tokio::time::timeout(Duration::from_secs(20), async {
                let received = || daemon.upstream.received_requests();
                while received().await.expect("recording on").is_empty() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("the request reaches the upstream");

            // Act
            daemon
                .stop
                .take()
                .expect("not stopped")
                .send(())
                .expect("it runs");
            let limit = crate::server::serve::DRAIN_DEADLINE * 3;
            tokio::time::timeout(limit, async {
                while !log().contains("graceful drain deadline elapsed") {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the deadline of the drain");
            daemon.gate.hold_new_connections(false);
            daemon.gate.let_one_through();
            let (status, body) = client.await.expect("the client");
            (&mut daemon.serving).await.expect("the daemon ends");

            // Assert
            assert_eq!(daemon.endpoint.calls(), 0);
            assert_eq!(daemon.stored_token(), REJECTED);
            assert!(
                status.is_success() && body.contains("\"ok\""),
                "{status}: {body}"
            );
            let log = log();
            for line in [
                "stopping while a stored login",
                "oauth_refresh_cooldown_entered",
                "parking the seat",
                "routectl login",
            ] {
                assert!(!log.contains(line), "{line}: {log}");
            }
        },
    );
}
