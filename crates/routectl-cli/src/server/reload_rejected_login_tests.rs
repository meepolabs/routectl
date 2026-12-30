//! What the router does when an upstream answers 401 to a stored login, by
//! whether the stored record holds a refresh token. Each case runs the real
//! credentials store over a scratch file, the provider the factory builds and
//! the credentials-reload step, against a loopback upstream that serves a
//! fixed set of bearers, and a scripted token endpoint that counts the
//! refresh POSTs it receives. Every token is synthetic.

use super::*;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_core::{
    ChatRequest, EligibilityReason, Error, Message, MessageContent, Role, UpstreamReason,
};
use routectl_router::RouterOptions;
use routectl_router::runtime_state::UnusableCause;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncWriteExt as _, copy};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const SEAT_A: &str = "test-loopback#seat-a";
const SEAT_B: &str = "test-loopback#seat-b";
const REJECTED: &str = "tok-a-rejected";
const MINTED: &str = "tok-a-minted";
const ROTATED: &str = "tok-a-rotated";
const TOKEN_B: &str = "tok-b";
const REFRESH_TOKEN: &str = "rtok-synthetic";

const INVALID_CREDENTIAL: &str = "OAuth access token is invalid.";
const UNCLASSIFIED: &str = "unauthorized";

/// What one request came to for the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    ServedBy(&'static str),
    /// The upstream's own 401.
    UpstreamRejection,
    /// The token endpoint's failure, in place of the upstream's 401.
    RefreshFailure,
    /// Refused locally: the only account is parked.
    AccountParked,
    Other,
}

/// How an account stands with the router.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Account {
    InService,
    Parked(UpstreamReason),
    Unusable(UnusableCause),
}

/// Serves the bearers of a live login and answers any other 401 with
/// `message`.
struct BearerGate {
    message: &'static str,
}

impl Respond for BearerGate {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if [MINTED, ROTATED, TOKEN_B].contains(&bearer_of(request).as_str()) {
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "ok"}],
                "model": "claude-sonnet-4-6",
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }));
        }
        ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": self.message}
        }))
    }
}

fn bearer_of(request: &Request) -> String {
    request
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
        .to_string()
}

/// A loopback relay in front of an upstream. A connection opened while the
/// gate holds gets its answers only once it is let through, so a test decides
/// which of two requests in flight learns its outcome first.
struct AnswerGate {
    address: String,
    holds: Arc<AtomicBool>,
    let_through: Arc<Semaphore>,
}

impl AnswerGate {
    async fn in_front_of(upstream: std::net::SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = format!("http://{}", listener.local_addr().expect("local address"));
        let holds = Arc::new(AtomicBool::new(false));
        let let_through = Arc::new(Semaphore::new(0));
        let (is_holding, permits) = (Arc::clone(&holds), Arc::clone(&let_through));
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let held = is_holding.load(Ordering::SeqCst);
                let permits = Arc::clone(&permits);
                tokio::spawn(async move {
                    let server = TcpStream::connect(upstream).await.expect("dial upstream");
                    let (mut from_client, mut to_client) = client.into_split();
                    let (mut from_server, mut to_server) = server.into_split();
                    let requests = async {
                        let _ = copy(&mut from_client, &mut to_server).await;
                        let _ = to_server.shutdown().await;
                    };
                    let answers = async {
                        if held {
                            permits.acquire().await.expect("never closed").forget();
                        }
                        let _ = copy(&mut from_server, &mut to_client).await;
                        let _ = to_client.shutdown().await;
                    };
                    tokio::join!(requests, answers);
                });
            }
        });
        Self {
            address,
            holds,
            let_through,
        }
    }

    fn hold_new_connections(&self, held: bool) {
        self.holds.store(held, Ordering::SeqCst);
    }

    fn let_one_through(&self) {
        self.let_through.add_permits(1);
    }
}

/// Model `pooled` on a pool of `seat-a` then `seat-b`, and model `solo` on
/// `seat-a` alone.
fn config_text(upstream: &str) -> String {
    let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\n\n");
    for member in ["seat-a", "seat-b"] {
        text.push_str(&format!(
            "[providers.{member}]\nformat = \"anthropic-messages\"\nbase_url = \"{upstream}\"\n\
             credential = \"oauth://test-loopback#{member}\"\nauth = \"bearer\"\n\n"
        ));
    }
    text.push_str(
        "[pools.the-pool]\nmembers = [\"seat-a\", \"seat-b\"]\n\n\
         [models.pooled]\nprovider = \"the-pool\"\nupstream = \"claude-sonnet-4-6\"\n\n\
         [models.solo]\nprovider = \"seat-a\"\nupstream = \"claude-sonnet-4-6\"\n",
    );
    text
}

/// Write seat a's record as given and seat b's unchanged, both far from
/// expiry.
fn write_logins(creds: &Path, stamp: u64, token_a: &str, refresh_a: &str) {
    let record = |access: &str, refresh: &str| {
        serde_json::json!({
            "access_token": access,
            "refresh_token": refresh,
            "token_type": "Bearer",
            "expires_at_unix": stamp + 3600,
            "scopes": ["user:inference"],
            "account": { "email": null, "account_id": null },
            "obtained_at_unix": stamp
        })
    };
    let doc = serde_json::json!({
        "schema_version": 1,
        "providers": {
            SEAT_A: record(token_a, refresh_a),
            SEAT_B: record(TOKEN_B, REFRESH_TOKEN),
        }
    });
    std::fs::create_dir_all(creds.parent().expect("creds parent")).expect("mkdir creds parent");
    std::fs::write(creds, serde_json::to_vec_pretty(&doc).expect("json")).expect("write creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(creds, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

struct Rig {
    creds: PathBuf,
    stamp: u64,
    token_endpoint: Arc<ScriptedRefreshFlow>,
    oauth: Arc<routectl_auth::OAuthStore>,
    config: Arc<Config>,
    swap: Arc<ArcSwap<Router>>,
    upstream: MockServer,
    gate: AnswerGate,
    _usage_dir: tempfile::TempDir,
}

impl Rig {
    /// Seat a holds [`REJECTED`] and `refresh_a`; the upstream words its 401
    /// `message`; the token endpoint answers `script`.
    async fn new(
        dir: &Path,
        refresh_a: &str,
        message: &'static str,
        script: ScriptedRefresh,
    ) -> Self {
        let creds = dir.join("routectl").join("credentials.json");
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("a post-epoch clock")
            .as_secs();
        write_logins(&creds, stamp, REJECTED, refresh_a);
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(BearerGate { message })
            .mount(&upstream)
            .await;
        let gate = AnswerGate::in_front_of(*upstream.address()).await;
        let token_endpoint = Arc::new(ScriptedRefreshFlow::new(script));
        let oauth = Arc::new(
            routectl_auth::OAuthStore::open_with_scripted_refresh_for_tests(
                &creds,
                Arc::clone(&token_endpoint),
            )
            .await
            .expect("open the scripted store"),
        );
        let mut config = routectl_router::parse_config(&config_text(&gate.address))
            .expect("fixture config parses");
        let usage_dir = isolate_usage_db(&mut config);
        let config = Arc::new(config);
        let router = build_router_from_config(config.clone(), oauth.clone())
            .await
            .expect("initial router build");
        Self {
            creds,
            stamp,
            token_endpoint,
            oauth,
            config,
            swap: Arc::new(ArcSwap::from_pointee(router)),
            upstream,
            gate,
            _usage_dir: usage_dir,
        }
    }

    /// Two requests in flight together: both reach the upstream before either
    /// is answered, and the second is answered once the first has finished.
    async fn send_overlapping(&self, model: &str) -> [Answer; 2] {
        self.gate.hold_new_connections(true);
        let one = self.send(model);
        let other = self.send(model);
        tokio::pin!(one, other);
        let answer_one_once_both_are_dialed = async {
            while self.dialed().await.len() < 2 {
                tokio::task::yield_now().await;
            }
            self.gate.hold_new_connections(false);
            self.gate.let_one_through();
            std::future::pending::<()>().await;
        };
        tokio::select! {
            first = &mut one => {
                self.gate.let_one_through();
                [first, other.await]
            }
            first = &mut other => {
                self.gate.let_one_through();
                [first, one.await]
            }
            () = answer_one_once_both_are_dialed => unreachable!("never completes"),
        }
    }

    /// Have the upstream name `token` invalid from now on.
    async fn revoke(&self, token: &str) {
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("authorization", format!("Bearer {token}")))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "type": "error",
                "error": {"type": "authentication_error", "message": INVALID_CREDENTIAL}
            })))
            .with_priority(1)
            .mount(&self.upstream)
            .await;
    }

    async fn send(&self, model: &str) -> Answer {
        let request = ChatRequest {
            model: model.into(),
            max_tokens: Some(16),
            messages: vec![Message {
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        };
        let dispatched = self
            .swap
            .load_full()
            .complete_with_options(request, RouterOptions::new())
            .await;
        match dispatched.result {
            Ok(_) => match dispatched.meta.served_provider.as_deref() {
                Some("seat-a") => Answer::ServedBy("seat-a"),
                Some("seat-b") => Answer::ServedBy("seat-b"),
                _ => Answer::Other,
            },
            Err(Error::Upstream { status: 401, .. }) => Answer::UpstreamRejection,
            Err(Error::StoredLogin(text)) if text.starts_with("oauth refresh") => {
                Answer::RefreshFailure
            }
            Err(Error::LocallyUnavailable {
                reason: EligibilityReason::AccountParked,
                ..
            }) => Answer::AccountParked,
            Err(_) => Answer::Other,
        }
    }

    /// The bearer of every request the upstream received, in order.
    async fn dialed(&self) -> Vec<&'static str> {
        let received = self.upstream.received_requests().await;
        received
            .expect("recording on")
            .iter()
            .map(|request| {
                let sent = bearer_of(request);
                [REJECTED, MINTED, ROTATED, TOKEN_B]
                    .into_iter()
                    .find(|known| *known == sent)
                    .unwrap_or("unknown")
            })
            .collect()
    }

    fn account(&self, member: &str) -> Account {
        let state_key = format!("pooled#{member}");
        let gate = self
            .swap
            .load()
            .status_targets(Instant::now())
            .into_iter()
            .find(|target| target.state_key == state_key)
            .unwrap_or_else(|| panic!("no status target {state_key}"))
            .gate;
        match (gate.credential_unusable, gate.credential_park) {
            (Some(mark), _) => Account::Unusable(mark.cause),
            (None, Some(park)) => Account::Parked(park.reason),
            (None, None) => Account::InService,
        }
    }

    /// Bring a park on seat a, if it holds one, to the end of its time.
    fn lapse_park_of_seat_a(&self) {
        if let Account::Parked(reason) = self.account("seat-a") {
            let lapsed =
                self.swap
                    .load()
                    .park_credential_for_tests("pooled#seat-a", reason, Instant::now());
            assert!(lapsed, "seat a has an account");
        }
    }

    async fn reload_credentials(&self) {
        handle_credentials_reload(
            &Some(self.oauth.clone()),
            &self.config,
            self.oauth.clone(),
            &self.swap,
            &Arc::new(ArcSwap::from_pointee(ActivationState::default())),
        )
        .await;
    }
}

/// What two requests in a row, then a third once any park on seat a has
/// lapsed, did to the pool of seat a and seat b.
#[derive(Debug, PartialEq, Eq)]
struct PoolOutcome {
    answers: [Answer; 3],
    dialed: Vec<&'static str>,
    refresh_posts: u32,
    seat_a: Account,
    seat_b: Account,
}

struct PoolRow {
    case: &'static str,
    refresh_a: &'static str,
    message: &'static str,
    token_endpoint: ScriptedRefresh,
    expected: PoolOutcome,
}

#[tokio::test]
#[serial_test::serial]
async fn a_rejected_login_is_refreshed_only_when_it_can_be_and_is_otherwise_set_aside() {
    let parked_without_a_refresh = || PoolOutcome {
        answers: [Answer::ServedBy("seat-b"); 3],
        // Set aside until the park lapses, then tested once and parked again.
        dialed: vec![REJECTED, TOKEN_B, TOKEN_B, REJECTED, TOKEN_B],
        refresh_posts: 0,
        seat_a: Account::Parked(UpstreamReason::CredentialInvalid),
        seat_b: Account::InService,
    };
    let refresh_failure_surfaced = || PoolOutcome {
        answers: [Answer::RefreshFailure; 3],
        dialed: vec![REJECTED; 3],
        // The later requests fall inside the store's refresh cooldown.
        refresh_posts: 1,
        seat_a: Account::InService,
        seat_b: Account::InService,
    };
    let rows = [
        PoolRow {
            case: "no refresh token, token endpoint failing",
            refresh_a: "",
            message: INVALID_CREDENTIAL,
            token_endpoint: ScriptedRefresh::TokenEndpoint(503),
            expected: parked_without_a_refresh(),
        },
        PoolRow {
            case: "no refresh token, token endpoint refusing",
            refresh_a: "",
            message: INVALID_CREDENTIAL,
            token_endpoint: ScriptedRefresh::RefreshExpired,
            expected: parked_without_a_refresh(),
        },
        PoolRow {
            case: "no refresh token, token endpoint answering 400",
            refresh_a: "",
            message: INVALID_CREDENTIAL,
            token_endpoint: ScriptedRefresh::TokenEndpoint(400),
            expected: parked_without_a_refresh(),
        },
        PoolRow {
            case: "refresh succeeds",
            refresh_a: REFRESH_TOKEN,
            message: INVALID_CREDENTIAL,
            token_endpoint: ScriptedRefresh::Mint(MINTED.into()),
            expected: PoolOutcome {
                answers: [Answer::ServedBy("seat-a"); 3],
                dialed: vec![REJECTED, MINTED, MINTED, MINTED],
                refresh_posts: 1,
                seat_a: Account::InService,
                seat_b: Account::InService,
            },
        },
        PoolRow {
            case: "refresh refused",
            refresh_a: REFRESH_TOKEN,
            message: INVALID_CREDENTIAL,
            token_endpoint: ScriptedRefresh::RefreshExpired,
            expected: PoolOutcome {
                answers: [Answer::ServedBy("seat-b"); 3],
                dialed: vec![REJECTED, TOKEN_B, TOKEN_B, TOKEN_B],
                refresh_posts: 1,
                seat_a: Account::Unusable(UnusableCause::Revoked),
                seat_b: Account::InService,
            },
        },
        PoolRow {
            case: "refresh fails with a 503",
            refresh_a: REFRESH_TOKEN,
            message: INVALID_CREDENTIAL,
            token_endpoint: ScriptedRefresh::TokenEndpoint(503),
            expected: refresh_failure_surfaced(),
        },
        PoolRow {
            case: "no refresh token, unclassified 401",
            refresh_a: "",
            message: UNCLASSIFIED,
            token_endpoint: ScriptedRefresh::TokenEndpoint(503),
            expected: refresh_failure_surfaced(),
        },
    ];
    let mut mismatches = Vec::new();
    for row in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let rig = Rig::new(dir.path(), row.refresh_a, row.message, row.token_endpoint).await;

        // Act
        let first = rig.send("pooled").await;
        let second = rig.send("pooled").await;
        rig.lapse_park_of_seat_a();
        let answers = [first, second, rig.send("pooled").await];

        // Assert
        let outcome = PoolOutcome {
            answers,
            dialed: rig.dialed().await,
            refresh_posts: rig.token_endpoint.post_count(),
            seat_a: rig.account("seat-a"),
            seat_b: rig.account("seat-b"),
        };
        if outcome != row.expected {
            mismatches.push(format!(
                "{}:\n  got      {outcome:?}\n  expected {:?}",
                row.case, row.expected
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[tokio::test]
#[serial_test::serial]
async fn a_rejected_login_with_no_refresh_token_and_no_sibling_answers_the_rejection_then_parked() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let failing = ScriptedRefresh::TokenEndpoint(503);
    let rig = Rig::new(dir.path(), "", INVALID_CREDENTIAL, failing).await;

    // Act
    let answers = [rig.send("solo").await, rig.send("solo").await];

    // Assert
    assert_eq!(answers, [Answer::UpstreamRejection, Answer::AccountParked]);
    assert_eq!(rig.dialed().await, [REJECTED], "a parked login is not sent");
    assert_eq!(rig.token_endpoint.post_count(), 0);
}

#[tokio::test]
#[serial_test::serial]
async fn a_newer_stored_login_is_picked_up_and_dialed_once_when_the_old_one_cannot_be_refreshed() {
    for (case, new_refresh) in [
        ("replaced without a refresh token", ""),
        ("replaced with a refresh token", REFRESH_TOKEN),
    ] {
        // Arrange: another process replaced seat a's login in the file and
        // no reload has read it yet.
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let failing = ScriptedRefresh::TokenEndpoint(503);
        let rig = Rig::new(dir.path(), "", INVALID_CREDENTIAL, failing).await;
        write_logins(&rig.creds, rig.stamp, ROTATED, new_refresh);
        let before = rig
            .swap
            .load()
            .credential_generation_for_tests("pooled#seat-a");

        // Act
        let picked_up = rig.send("pooled").await;
        rig.reload_credentials().await;
        let after_the_reload = rig.send("pooled").await;

        // Assert
        assert_eq!(
            [picked_up, after_the_reload],
            [Answer::ServedBy("seat-a"); 2],
            "{case}"
        );
        assert_eq!(rig.dialed().await, [REJECTED, ROTATED, ROTATED], "{case}");
        assert_eq!(rig.token_endpoint.post_count(), 0, "{case}");
        assert_eq!(rig.account("seat-a"), Account::InService, "{case}");
        assert!(
            rig.swap
                .load()
                .credential_generation_for_tests("pooled#seat-a")
                > before,
            "{case}: the reload still treats the login as replaced"
        );
    }
}

#[tokio::test]
#[serial_test::serial]
async fn requests_rejected_with_a_replaced_login_each_retry_with_the_new_one_and_leave_it_alone() {
    let mut mismatches = Vec::new();
    for token_endpoint in [
        ScriptedRefresh::Mint(MINTED.into()),
        ScriptedRefresh::RefreshExpired,
        ScriptedRefresh::TokenEndpoint(503),
    ] {
        // Arrange: another process replaced seat a's login with one that can
        // be refreshed, and no reload has read it yet.
        let case = format!("{token_endpoint:?}");
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let rig = Rig::new(dir.path(), "", INVALID_CREDENTIAL, token_endpoint).await;
        write_logins(&rig.creds, rig.stamp, ROTATED, REFRESH_TOKEN);

        // Act
        let answers = rig.send_overlapping("pooled").await;

        // Assert
        let outcome = (
            answers,
            rig.dialed().await,
            rig.token_endpoint.post_count(),
            rig.account("seat-a"),
        );
        let expected = (
            [Answer::ServedBy("seat-a"); 2],
            vec![REJECTED, REJECTED, ROTATED, ROTATED],
            0,
            Account::InService,
        );
        if outcome != expected {
            mismatches.push(format!("{case}: {outcome:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[tokio::test]
#[serial_test::serial]
async fn a_login_taken_from_the_file_and_then_rejected_is_parked_until_the_reload_then_refreshed() {
    // Arrange: a request took seat a's new login from the file and was served
    // with it, then the upstream stopped accepting that login too.
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let minting = ScriptedRefresh::Mint(MINTED.into());
    let rig = Rig::new(dir.path(), "", INVALID_CREDENTIAL, minting).await;
    write_logins(&rig.creds, rig.stamp, ROTATED, REFRESH_TOKEN);
    let taken = rig.send("pooled").await;
    rig.revoke(ROTATED).await;

    // Act
    let before_the_reload = rig.send("pooled").await;
    let account_before = rig.account("seat-a");
    let posts_before = rig.token_endpoint.post_count();
    rig.reload_credentials().await;
    let account_after = rig.account("seat-a");
    let after_the_reload = rig.send("pooled").await;

    // Assert
    assert_eq!(
        [taken, before_the_reload, after_the_reload],
        [
            Answer::ServedBy("seat-a"),
            Answer::ServedBy("seat-b"),
            Answer::ServedBy("seat-a"),
        ]
    );
    assert_eq!(
        rig.dialed().await,
        [
            REJECTED, ROTATED, // taken from the file
            ROTATED, ROTATED, TOKEN_B, // retried once, then parked
            ROTATED, MINTED, // refreshed after the reload
        ]
    );
    assert_eq!(
        [account_before, account_after],
        [
            Account::Parked(UpstreamReason::CredentialInvalid),
            Account::InService,
        ]
    );
    assert_eq!([posts_before, rig.token_endpoint.post_count()], [0, 1]);
}

#[tokio::test]
#[serial_test::serial]
async fn with_no_reload_a_rejected_new_login_is_parked_once_then_refreshed_at_its_first_test() {
    // Arrange: no reload ever reads the file, and the upstream stops
    // accepting the login a request took from it.
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let minting = ScriptedRefresh::Mint(MINTED.into());
    let rig = Rig::new(dir.path(), "", INVALID_CREDENTIAL, minting).await;
    write_logins(&rig.creds, rig.stamp, ROTATED, REFRESH_TOKEN);
    rig.oauth.set_cooldown_clock_for_tests(rig.stamp);
    let taken = rig.send("solo").await;
    rig.revoke(ROTATED).await;

    // Act
    let rejected = rig.send("solo").await;
    let parked = rig.send("solo").await;
    let posts_while_parked = rig.token_endpoint.post_count();
    rig.oauth.set_cooldown_clock_for_tests(rig.stamp + 3600);
    rig.lapse_park_of_seat_a();
    let first_test = rig.send("solo").await;

    // Assert
    assert_eq!(
        [taken, rejected, parked, first_test],
        [
            Answer::ServedBy("seat-a"),
            Answer::UpstreamRejection,
            Answer::AccountParked,
            Answer::ServedBy("seat-a"),
        ]
    );
    assert_eq!(
        rig.dialed().await,
        [REJECTED, ROTATED, ROTATED, ROTATED, ROTATED, MINTED]
    );
    assert_eq!(
        [posts_while_parked, rig.token_endpoint.post_count()],
        [0, 1]
    );
    assert_eq!(rig.account("seat-a"), Account::InService);
}
