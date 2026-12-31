//! What the dispatch walk does with a stored login's rejected token: how many
//! retries it makes, when it sets the login aside, and when a token counts as
//! having served. A scripted provider reads the real credentials store on
//! every surface; the token endpoint is scripted.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::StreamExt as _;
use futures::stream::BoxStream;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_auth::{OAuthStore, SecretRef, SecretStore as _};
use routectl_core::{
    AuthRecovery, ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, Error, Provider,
    Result, TokenCount, UpstreamReason,
};
use routectl_router::runtime_state::UnusableCause;
use routectl_router::{ResolvedModel, Router};
use serde_json::json;

const LOGIN: &str = "oauth://test-loopback";

#[derive(Clone, Copy, Debug)]
enum Step {
    Serve,
    /// This status, naming the credential invalid.
    Reject(u16),
    /// The same, after a reload replaced the token the attempt went out with.
    ReplaceThenReject(u16),
    /// A 401, and the file takes a newer login once the token endpoint has
    /// refused the one the attempt went out with.
    RejectThenReplaceAfterTheRefusal,
}

struct ScriptedLogin {
    store: Arc<OAuthStore>,
    login: SecretRef,
    creds: PathBuf,
    script: Mutex<VecDeque<Step>>,
    /// The token of each attempt.
    sent: Mutex<Vec<String>>,
    replaces_after_refusal: Mutex<bool>,
}

impl ScriptedLogin {
    async fn replace_if_asked(&self) {
        if std::mem::take(&mut *self.replaces_after_refusal.lock().unwrap()) {
            write_login(&self.creds, "elsewhere");
            self.store.reload_from_disk().await.unwrap();
        }
    }

    async fn attempt(&self) -> Result<()> {
        let token = match self.store.get(&self.login).await {
            Ok(token) => token,
            Err(err) => {
                self.replace_if_asked().await;
                return Err(err);
            }
        };
        let number = {
            let mut sent = self.sent.lock().unwrap();
            sent.push(token);
            sent.len()
        };
        let step = self.script.lock().unwrap().pop_front().expect("a step");
        let status = match step {
            Step::Serve => return Ok(()),
            Step::Reject(status) => status,
            Step::RejectThenReplaceAfterTheRefusal => {
                *self.replaces_after_refusal.lock().unwrap() = true;
                401
            }
            Step::ReplaceThenReject(status) => {
                write_login(&self.creds, &format!("elsewhere-{number}"));
                self.store.reload_from_disk().await.unwrap();
                status
            }
        };
        Err(Error::upstream("scripted", status, "rejected")
            .with_upstream_reason(Some(UpstreamReason::CredentialInvalid)))
    }
}

#[async_trait::async_trait]
impl Provider for ScriptedLogin {
    fn id(&self) -> &'static str {
        "scripted"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("scripted", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.attempt().await?;
        Ok(ChatResponse::default())
    }
    /// One content chunk, then nothing: the stream stays open.
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.attempt().await?;
        let content = ChatChunk {
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("ok".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            ..Default::default()
        };
        Ok(futures::stream::iter([Ok(content)])
            .chain(futures::stream::pending())
            .boxed())
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        self.attempt().await?;
        Ok(TokenCount {
            input_tokens: 1,
            extras: Default::default(),
        })
    }
    async fn on_auth_failure(&self) -> Result<AuthRecovery> {
        self.store.on_auth_failure(&self.login).await
    }
    async fn on_credential_rejected(&self) -> Result<AuthRecovery> {
        let recovery = self.store.on_credential_rejected(&self.login).await;
        self.replace_if_asked().await;
        recovery
    }
}

fn write_login(path: &std::path::Path, access: &str) {
    write_login_with(path, access, 3600);
}

/// A login issued for an hour with `left` seconds of it to go.
fn write_login_with(path: &std::path::Path, access: &str, left: u64) {
    let now = routectl_auth::oauth::unix_now();
    let file = json!({"schema_version": 1, "providers": {"test-loopback": {
        "access_token": access, "refresh_token": "rt-synthetic", "token_type": "Bearer",
        "expires_at_unix": now + left, "scopes": [], "obtained_at_unix": now + left - 3600,
        "account": {"email": null, "account_id": null}}}});
    std::fs::write(path, serde_json::to_vec(&file).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[derive(Clone, Copy, Debug)]
enum Surface {
    Complete,
    Stream,
    CountTokens,
}

const SURFACES: [Surface; 3] = [Surface::Complete, Surface::Stream, Surface::CountTokens];

struct Rig {
    provider: Arc<ScriptedLogin>,
    router: Router,
    token_endpoint: Arc<ScriptedRefreshFlow>,
    /// Streams the clients still hold.
    open: Mutex<Vec<BoxStream<'static, Result<ChatChunk>>>>,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("credentials.json");
        write_login(&creds, "stored");
        let token_endpoint = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Transient));
        let store = Arc::new(
            OAuthStore::open_with_scripted_refresh_for_tests(&creds, token_endpoint.clone())
                .await
                .unwrap(),
        );
        store.keep_running();
        store.require_request_record_for_tests();
        let login = SecretRef::parse(LOGIN).unwrap();
        let provider = Arc::new(ScriptedLogin {
            store,
            login: login.clone(),
            creds,
            script: Mutex::default(),
            sent: Mutex::default(),
            replaces_after_refusal: Mutex::default(),
        });
        let config = routectl_router::parse_config(&format!(
            "version = {}\n[retry]\nmax_attempts = 1\n\
             [providers.p]\nformat = \"anthropic-messages\"\nbase_url = \"http://127.0.0.1:1\"\n\
             credential = \"{LOGIN}\"\nauth = \"bearer\"\n\
             [models.m]\nprovider = \"p\"\nupstream = \"claude-sonnet-4-6\"\n",
            routectl_router::CURRENT_CONFIG_VERSION
        ))
        .unwrap();
        let model = ResolvedModel::new("m", "p", provider.clone(), "claude-sonnet-4-6")
            .with_auth_secret_ref(login);
        let mut router = Router::new(Arc::new(config));
        router.install_resolved_models(BTreeMap::from([("m".to_string(), Arc::new(model))]));
        Self {
            provider,
            router,
            token_endpoint,
            open: Mutex::default(),
            _dir: dir,
        }
    }

    /// One request whose attempts go by `steps`, the token endpoint minting
    /// `minted`. Whether it was served.
    async fn send(&self, surface: Surface, steps: &[Step], minted: &str) -> bool {
        self.provider.script.lock().unwrap().extend(steps);
        self.token_endpoint
            .set_script(ScriptedRefresh::Mint(minted.into()));
        self.dispatch(surface).await
    }

    /// One request whose attempt goes by `step`, its renewal finally refused.
    async fn send_refused(&self, surface: Surface, step: Step) -> bool {
        self.provider.script.lock().unwrap().push_back(step);
        self.token_endpoint
            .set_script(ScriptedRefresh::RefreshExpired);
        self.dispatch(surface).await
    }

    /// The last request of a test, which uses up the steps.
    async fn dispatch(&self, surface: Surface) -> bool {
        let is_served = self.dispatch_one(surface).await;
        assert!(
            self.provider.script.lock().unwrap().is_empty(),
            "every step was used"
        );
        is_served
    }

    async fn dispatch_one(&self, surface: Surface) -> bool {
        let request = ChatRequest {
            model: "m".into(),
            ..Default::default()
        };
        match surface {
            Surface::Complete => self.router.complete(request).await.is_ok(),
            Surface::CountTokens => self.router.count_tokens(request).await.is_ok(),
            Surface::Stream => match self.router.stream(request).await {
                Ok(stream) => {
                    self.open.lock().unwrap().push(stream);
                    true
                }
                Err(_) => false,
            },
        }
    }

    fn needs_login(&self) -> bool {
        let targets = self.router.status_targets(Instant::now());
        targets[0].gate.credential_unusable.is_some()
    }

    fn is_paused(&self) -> bool {
        let targets = self.router.status_targets(Instant::now());
        targets[0].gate.credential_park.is_some()
    }
}

/// Served, token calls, paused.
type Outcome = (bool, u32, bool);

#[tokio::test]
async fn a_rejection_costs_one_renewal_and_only_that_of_the_current_token_pauses_the_login() {
    use Step::{Reject, ReplaceThenReject, Serve};
    let rows: [(&str, &[Step], Outcome); 6] = [
        (
            "renewed, then served",
            &[Reject(401), Serve],
            (true, 1, false),
        ),
        (
            "renewed, then rejected again",
            &[Reject(401), Reject(401)],
            (false, 1, true),
        ),
        (
            "replaced, then the current one rejected and renewed",
            &[ReplaceThenReject(401), Reject(401), Serve],
            (true, 1, false),
        ),
        (
            "replaced on both attempts",
            &[ReplaceThenReject(401), ReplaceThenReject(401)],
            (false, 0, false),
        ),
        (
            "403 for the current token",
            &[Reject(403)],
            (false, 0, true),
        ),
        (
            "403 for a replaced token",
            &[ReplaceThenReject(403)],
            (false, 0, false),
        ),
    ];
    for surface in SURFACES {
        for (case, steps, expected) in rows {
            // Arrange
            let rig = Rig::new().await;

            // Act
            let is_served = rig.send(surface, steps, "minted").await;

            // Assert
            let outcome = (is_served, rig.token_endpoint.post_count(), rig.is_paused());
            assert_eq!(outcome, expected, "{surface:?}: {case}");
        }
    }
}

/// A token that has served is renewed when it is rejected later; one that has
/// not is on trial. A stream's token has served at its first content, while
/// the client still reads.
#[tokio::test]
async fn a_token_has_served_once_the_reply_is_committed_on_every_surface() {
    for surface in SURFACES {
        // Arrange: the renewed token serves.
        let rig = Rig::new().await;
        let steps = [Step::Reject(401), Step::Serve];
        assert!(rig.send(surface, &steps, "minted-1").await, "{surface:?}");

        // Act: it is rejected right after.
        let is_served = rig.send(surface, &steps, "minted-2").await;

        // Assert
        assert_eq!(
            (is_served, rig.token_endpoint.post_count()),
            (true, 2),
            "{surface:?}"
        );
        let sent = rig.provider.sent.lock().unwrap().clone();
        assert_eq!(
            sent,
            ["stored", "minted-1", "minted-1", "minted-2"],
            "{surface:?}"
        );
    }
}

/// The store holds a newer login by the time the walk settles the refused
/// renewal of the old one, and the router was not told: the refusal must not
/// mark the newer login.
#[tokio::test]
async fn a_refused_renewal_marks_the_login_only_while_its_token_is_the_stored_one() {
    for surface in SURFACES {
        for (step, needs_login) in [
            (Step::Reject(401), true),
            (Step::RejectThenReplaceAfterTheRefusal, false),
        ] {
            // Arrange
            let rig = Rig::new().await;

            // Act
            let is_served = rig.send_refused(surface, step).await;

            // Assert
            assert_eq!(
                (is_served, rig.needs_login(), rig.is_paused()),
                (false, needs_login, false),
                "{surface:?}: {step:?}"
            );
        }
    }
}

/// The background check clears an expired mark without starting a new
/// credential generation. A rejection of the expired token that arrives
/// after that pauses nothing; one of the current token does.
#[tokio::test]
async fn after_an_expired_mark_is_cleared_only_the_current_token_can_pause_the_login() {
    for surface in SURFACES {
        for (step, is_paused) in [
            (Step::ReplaceThenReject(403), false),
            (Step::Reject(403), true),
        ] {
            // Arrange
            let rig = Rig::new().await;
            let generation = rig.router.acquire_credential_generation("test-loopback");
            rig.router.mark_credential_unusable(
                "test-loopback",
                UnusableCause::Expired,
                Some(generation),
            );
            rig.router
                .credential_valid_in_generation("test-loopback", generation);
            assert!(!rig.needs_login(), "premise: cleared");

            // Act
            rig.send(surface, &[step], "minted").await;

            // Assert
            let state = (rig.is_paused(), rig.needs_login());
            assert_eq!(state, (is_paused, false), "{surface:?}: {step:?}");
            assert_eq!(
                rig.router.acquire_credential_generation("test-loopback"),
                generation,
                "premise: no new generation"
            );
        }
    }
}

/// A request counts as sent once a provider was called with it, and not when
/// the renewal it needed first failed.
#[tokio::test]
async fn only_an_attempt_that_went_out_is_counted() {
    for (answer, steps, attempts) in [
        (ScriptedRefresh::TokenEndpoint(503), &[][..], 0),
        (ScriptedRefresh::RefreshExpired, &[], 0),
        (ScriptedRefresh::TokenEndpoint(503), &[Step::Reject(401)], 1),
        (ScriptedRefresh::RefreshExpired, &[Step::Reject(401)], 1),
    ] {
        // Arrange: a login too close to its expiry to be sent fails before that.
        let rig = Rig::new().await;
        if steps.is_empty() {
            write_login_with(&rig.provider.creds, "due", 5);
            rig.provider.store.reload_from_disk().await.unwrap();
        }
        rig.provider.script.lock().unwrap().extend(steps);
        rig.token_endpoint.set_script(answer.clone());
        let request = ChatRequest {
            model: "m".into(),
            ..Default::default()
        };

        // Act
        let options = routectl_router::RouterOptions::new();
        let dispatched = rig.router.complete_with_options(request, options).await;

        // Assert
        assert!(dispatched.result.is_err(), "{answer:?}");
        assert_eq!(
            (
                dispatched.meta.attempt_count,
                rig.token_endpoint.post_count()
            ),
            (attempts, 1),
            "{answer:?}, {steps:?}"
        );
    }
}

/// A renewal ahead of expiry is finally refused. The refusal was about the
/// token that was due: it pauses the login only while that token is stored.
#[tokio::test]
async fn a_refused_renewal_ahead_of_expiry_pauses_only_the_login_it_was_about() {
    for surface in SURFACES {
        for (is_replaced, is_paused) in [(false, true), (true, false)] {
            // Arrange
            let rig = Rig::new().await;
            write_login_with(&rig.provider.creds, "due", 100);
            rig.provider.store.reload_from_disk().await.unwrap();
            *rig.provider.replaces_after_refusal.lock().unwrap() = is_replaced;
            rig.token_endpoint
                .set_script(ScriptedRefresh::RefreshExpired);

            // Act
            let is_served = rig.dispatch(surface).await;

            // Assert
            assert_eq!(
                (is_served, rig.is_paused(), rig.token_endpoint.post_count()),
                (false, is_paused, 1),
                "{surface:?}, replaced {is_replaced}"
            );
        }
    }
}

/// The token is due with four minutes left and cannot be renewed. It serves on
/// every surface; rejected, it costs no second token call and the rejection
/// neither pauses nor marks the login.
#[tokio::test]
async fn a_due_token_that_cannot_be_renewed_goes_out_on_every_surface() {
    for surface in SURFACES {
        for failure in [
            ScriptedRefresh::TokenEndpoint(503),
            ScriptedRefresh::TokenEndpoint(400),
        ] {
            for (step, is_served) in [(Step::Serve, true), (Step::Reject(401), false)] {
                // Arrange
                let rig = Rig::new().await;
                write_login_with(&rig.provider.creds, "due", 240);
                rig.provider.store.reload_from_disk().await.unwrap();
                rig.token_endpoint.set_script(failure.clone());
                rig.provider.script.lock().unwrap().extend([step, step]);

                // Act
                let served = [rig.dispatch_one(surface).await, rig.dispatch(surface).await];

                // Assert
                let case = format!("{surface:?}, {failure:?}, {step:?}");
                assert_eq!(served, [is_served; 2], "{case}");
                assert_eq!(rig.token_endpoint.post_count(), 1, "{case}");
                assert_eq!(
                    (rig.is_paused(), rig.needs_login()),
                    (false, false),
                    "{case}"
                );
                assert_eq!(*rig.provider.sent.lock().unwrap(), ["due", "due"], "{case}");
            }
        }
    }
}

/// The renewed token waits for the locked credentials file, longer than a
/// caller without a request would. A request whose stored token has expired
/// waits on and is served with the new one.
#[tokio::test]
async fn a_request_with_an_expired_token_waits_for_the_file_on_every_surface() {
    const ATTEMPT: std::time::Duration = std::time::Duration::from_millis(100);
    for surface in SURFACES {
        // Arrange
        let rig = Rig::new().await;
        write_login_with(&rig.provider.creds, "expired", 0);
        rig.provider.store.reload_from_disk().await.unwrap();
        rig.provider.store.set_lock_wait_for_tests(ATTEMPT);
        let lock_path = rig.provider.creds.with_file_name("credentials.json.lock");
        let lock = std::fs::File::create(lock_path).unwrap();
        lock.lock().unwrap();

        // Act
        let (is_served, ()) = tokio::join!(rig.send(surface, &[Step::Serve], "minted"), async {
            tokio::time::sleep(ATTEMPT * 4).await;
            drop(lock);
        });

        // Assert
        assert!(is_served, "{surface:?}");
        assert_eq!(
            *rig.provider.sent.lock().unwrap(),
            ["minted"],
            "{surface:?}"
        );
        assert_eq!(rig.token_endpoint.post_count(), 1, "{surface:?}");
    }
}
