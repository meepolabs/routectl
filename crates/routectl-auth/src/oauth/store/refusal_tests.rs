//! Who takes a final refusal of a renewal without a call of its own: the
//! callers that held the token before the refusal, and no one later.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use routectl_core::AuthRecovery::{self, Renewed};
use routectl_core::{Error, UpstreamReason};

use super::{DefinitiveCause, RefreshOutcome};
use crate::oauth::store::scripted::{ScriptedRefreshFlow, TokenEndpoint};
use crate::oauth::store::test_support::*;
use crate::oauth::token_scope::per_request;

const SEAT: &str = "anthropic";
const REQUESTS: usize = 8;
const SLOW: Duration = Duration::from_secs(20);

/// Decides each call as it arrives and answers it after [`SLOW`].
#[derive(Debug)]
struct Slow {
    answer: Mutex<ScriptedRefresh>,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl TokenEndpoint for Slow {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.answer.lock().unwrap().clone();
        tokio::time::sleep(SLOW).await;
        answer
    }
}

struct Fixture {
    store: OAuthStore,
    other: OAuthStore,
    endpoint: Arc<Slow>,
    _dir: tempfile::TempDir,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Due,
    Rejected,
}

const BOTH: [Token; 2] = [Token::Due, Token::Rejected];

impl Fixture {
    async fn new(token: Token, answer: ScriptedRefresh) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let other = OAuthStore::open(&path).await.unwrap();
        let left = if token == Token::Due { 100 } else { 3600 };
        other
            .write_record(SEAT, seat_rec("stored", "rt-0", unix_now() + left))
            .await
            .unwrap();
        let endpoint = Arc::new(Slow {
            answer: Mutex::new(answer),
            calls: AtomicUsize::new(0),
        });
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        Self {
            store: open_with_flow(&path, flow).await,
            other,
            endpoint,
            _dir: dir,
        }
    }

    fn calls(&self) -> usize {
        self.endpoint.calls.load(Ordering::SeqCst)
    }

    /// What one request comes to: the token it can go out with, resolved
    /// ahead of expiry or after its stored token was rejected at `after`.
    async fn request(&self, token: Token, after: Duration) -> routectl_core::Result<String> {
        per_request(async {
            if token == Token::Due {
                tokio::time::sleep(after).await;
                return self.store.get(&anthropic_ref()).await;
            }
            self.store.get(&anthropic_ref()).await?;
            tokio::time::sleep(after).await;
            let recovery: AuthRecovery =
                self.store.on_credential_rejected(&anthropic_ref()).await?;
            assert_eq!(recovery, Renewed);
            self.store.get(&anthropic_ref()).await
        })
        .await
    }

    /// [`REQUESTS`] requests a second apart, all before the first answer of
    /// the endpoint, with `meanwhile` run while they wait.
    async fn requests_waiting(
        &self,
        token: Token,
        meanwhile: impl Future<Output = ()>,
    ) -> Vec<routectl_core::Result<String>> {
        let requests = (0..REQUESTS as u64).map(|n| self.request(token, Duration::from_secs(n)));
        let mut running: Vec<_> = requests.map(Box::pin).collect();
        let mut done: Vec<_> = running.iter().map(|_| None).collect();
        let all = std::future::poll_fn(|cx| {
            for (request, slot) in running.iter_mut().zip(&mut done) {
                if slot.is_none()
                    && let std::task::Poll::Ready(answer) = request.as_mut().poll(cx)
                {
                    *slot = Some(answer);
                }
            }
            if done.iter().all(Option::is_some) {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        });
        tokio::join!(all, async {
            tokio::time::sleep(SLOW / 2).await;
            meanwhile.await;
        });
        done.into_iter().map(Option::unwrap).collect()
    }
}

fn is_refusal(answer: &routectl_core::Result<String>) -> bool {
    matches!(answer, Err(Error::Credential { reason: UpstreamReason::CredentialInvalid, detail, .. })
        if detail == "oauth refresh failed: refresh token for `anthropic` expired or revoked")
}

#[tokio::test(start_paused = true)]
async fn requests_that_held_the_token_share_one_slow_refusal() {
    for token in BOTH {
        // Arrange
        let fixture = Fixture::new(token, ScriptedRefresh::RefreshExpired).await;
        let started = tokio::time::Instant::now();

        // Act
        let answers = fixture.requests_waiting(token, async {}).await;

        // Assert
        assert!(answers.iter().all(is_refusal), "{token:?}: {answers:?}");
        assert_eq!(fixture.calls(), 1, "{token:?}");
        assert_eq!(started.elapsed().as_secs(), SLOW.as_secs(), "{token:?}");
    }
}

/// A 400 starts no cooldown, so every request asks for itself; after a 503 or
/// a lost connection the cooldown answers the others, as a passing failure.
#[tokio::test(start_paused = true)]
async fn a_failure_that_is_not_a_final_refusal_is_not_shared() {
    let rows = [
        (ScriptedRefresh::TokenEndpoint(400), REQUESTS),
        (ScriptedRefresh::TokenEndpoint(503), 1),
        (ScriptedRefresh::Transient, 1),
    ];
    for token in BOTH {
        for (answer, calls) in &rows {
            // Arrange
            let fixture = Fixture::new(token, answer.clone()).await;
            fixture.store.set_cooldown_clock_for_tests(1_000);

            // Act
            let answers = fixture.requests_waiting(token, async {}).await;
            fixture.store.set_cooldown_clock_for_tests(1_100);
            let later = fixture.request(token, Duration::ZERO).await;

            // Assert
            let case = format!("{token:?} {answer:?}");
            assert_eq!(fixture.calls(), calls + 1, "{case}: a later request asks");
            for answer in answers.iter().chain([&later]) {
                assert!(matches!(answer, Err(Error::StoredLogin(_))), "{case}");
            }
        }
    }
}

/// How the login changes while the refused call is out.
#[derive(Clone, Copy, Debug)]
enum Change {
    LoginInThisProcess,
    Reload,
    OnlyInTheFile,
}

#[tokio::test(start_paused = true)]
async fn requests_waiting_for_a_refusal_take_a_newer_token_instead() {
    for token in BOTH {
        for change in [
            Change::LoginInThisProcess,
            Change::Reload,
            Change::OnlyInTheFile,
        ] {
            // Arrange
            let fixture = Fixture::new(token, ScriptedRefresh::RefreshExpired).await;
            let newer = seat_rec("newer", "rt-newer", unix_now() + 3600);

            // Act
            let answers = fixture
                .requests_waiting(token, async {
                    if matches!(change, Change::LoginInThisProcess) {
                        fixture.store.write_record(SEAT, newer).await.unwrap();
                        return;
                    }
                    fixture.other.write_record(SEAT, newer).await.unwrap();
                    if matches!(change, Change::Reload) {
                        fixture.store.reload_from_disk().await.unwrap();
                    }
                })
                .await;

            // Assert: the request that made the call has its own refusal.
            let case = format!("{token:?} {change:?}");
            assert!(is_refusal(&answers[0]), "{case}: {:?}", answers[0]);
            for answer in &answers[1..] {
                assert_eq!(answer.as_deref().ok(), Some("newer"), "{case}");
            }
            assert_eq!(fixture.calls(), 1, "{case}");
        }
    }
}

/// The refused refresh token is replaced and the access token stays, before
/// the refusal arrives or after: the next caller asks with the new one.
#[tokio::test(start_paused = true)]
async fn another_refresh_token_for_the_same_access_token_ends_the_refusal() {
    for is_after_the_refusal in [false, true] {
        // Arrange
        let fixture = Fixture::new(Token::Rejected, ScriptedRefresh::RefreshExpired).await;
        let store = &fixture.store;
        let same_access = seat_rec("stored", "rt-new", unix_now() + 3600);
        let change_at = if is_after_the_refusal {
            SLOW + Duration::from_secs(1)
        } else {
            SLOW / 2
        };

        // Act: both requests held the token before the refusal; the second is
        // rejected after it and after the change.
        let (first, second, ()) = tokio::join!(
            fixture.request(Token::Rejected, Duration::ZERO),
            fixture.request(Token::Rejected, SLOW + Duration::from_secs(2)),
            async {
                tokio::time::sleep(change_at).await;
                fixture.other.write_record(SEAT, same_access).await.unwrap();
                store.reload_from_disk().await.unwrap();
                *fixture.endpoint.answer.lock().unwrap() = ScriptedRefresh::Mint("minted".into());
            }
        );

        // Assert
        let case = format!("after the refusal: {is_after_the_refusal}");
        assert!(is_refusal(&first), "{case}: {first:?}");
        assert_eq!(second.as_deref().ok(), Some("minted"), "{case}");
        assert_eq!(fixture.calls(), 2, "{case}");
    }
}

/// The same change, only in the credentials file and with no reload: the next
/// request in line finds it there and asks with the new refresh token.
#[tokio::test(start_paused = true)]
async fn a_refresh_token_replaced_only_in_the_file_is_asked_with_after_a_refusal() {
    for token in BOTH {
        // Arrange
        let fixture = Fixture::new(token, ScriptedRefresh::RefreshExpired).await;
        let left = if token == Token::Due { 100 } else { 3600 };
        let same_access = seat_rec("stored", "rt-new", unix_now() + left);

        // Act
        let answers = fixture
            .requests_waiting(token, async {
                fixture.other.write_record(SEAT, same_access).await.unwrap();
                *fixture.endpoint.answer.lock().unwrap() = ScriptedRefresh::Mint("minted".into());
            })
            .await;

        // Assert: the request that made the refused call keeps its refusal.
        assert!(is_refusal(&answers[0]), "{token:?}: {:?}", answers[0]);
        for answer in &answers[1..] {
            assert_eq!(answer.as_deref().ok(), Some("minted"), "{token:?}");
        }
        assert_eq!(fixture.calls(), 2, "{token:?}");
    }
}

/// Nothing marked the login: the callers that saw the refusal are gone. Each
/// later caller asks for itself, as before refusals were shared: 3 calls.
#[tokio::test(start_paused = true)]
async fn a_caller_that_comes_after_the_refusal_asks_for_itself() {
    for token in BOTH {
        // Arrange
        let fixture = Fixture::new(token, ScriptedRefresh::RefreshExpired).await;

        for call in 1..=3 {
            // Act
            let answer = fixture.request(token, Duration::ZERO).await;

            // Assert
            assert!(is_refusal(&answer), "{token:?}: {answer:?}");
            assert_eq!(fixture.calls(), call, "{token:?}");
        }
    }
}

/// The client whose request made the call leaves before the answer: nothing is
/// noted, and the next request asks. The base makes the same 2 calls.
#[tokio::test(start_paused = true)]
async fn a_call_whose_client_left_leaves_no_refusal_behind() {
    // Arrange
    let fixture = Fixture::new(Token::Rejected, ScriptedRefresh::RefreshExpired).await;
    let left = fixture.request(Token::Rejected, Duration::ZERO);

    // Act
    let (left, stayed) = tokio::join!(
        tokio::time::timeout(SLOW / 2, left),
        fixture.request(Token::Rejected, Duration::from_secs(1))
    );

    // Assert
    assert!(left.is_err(), "premise: the client left");
    assert!(is_refusal(&stayed), "{stayed:?}");
    assert_eq!(fixture.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_background_check_and_the_operator_each_make_their_own_call() {
    // Arrange
    let fixture = Fixture::new(Token::Due, ScriptedRefresh::RefreshExpired).await;
    let refused = RefreshOutcome::Definitive(DefinitiveCause::Revoked);

    // Act: two checks alone, then an operator who waits behind a request.
    let first = fixture.store.refresh_if_due(SEAT, None).await;
    let second = fixture.store.refresh_if_due(SEAT, None).await;
    let calls_of_the_checks = fixture.calls();
    let (_, operator) = tokio::join!(
        fixture.request(Token::Due, Duration::ZERO),
        fixture.store.force_refresh(SEAT, None)
    );

    // Assert
    assert_eq!([first, second], [refused; 2]);
    assert_eq!(calls_of_the_checks, 2);
    assert_eq!(
        operator.unwrap_err().relogin,
        Some(DefinitiveCause::Revoked)
    );
    assert_eq!(fixture.calls(), 4);
}

#[tokio::test(start_paused = true)]
async fn a_shared_refusal_leaves_the_request_its_own_call() {
    // Arrange: the second request takes the refusal of the first.
    let fixture = Fixture::new(Token::Rejected, ScriptedRefresh::RefreshExpired).await;
    let store = &fixture.store;
    let seat = anthropic_ref();

    // Act
    let (_, (shared, own)) = tokio::join!(
        fixture.request(Token::Rejected, Duration::ZERO),
        per_request(async {
            store.get(&seat).await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            let shared = store.on_credential_rejected(&seat).await;
            let calls = fixture.calls();
            store.get(&seat).await.unwrap();
            let own = store.on_credential_rejected(&seat).await;
            assert_eq!((calls, fixture.calls()), (1, 2));
            (shared, own)
        })
    );

    // Assert
    assert!(is_refusal(&shared.map(|_| String::new())));
    assert!(is_refusal(&own.map(|_| String::new())));
}

#[tokio::test(start_paused = true)]
async fn a_noted_refusal_shows_a_count_and_nothing_of_the_answer_or_the_login() {
    let fixture = Fixture::new(Token::Due, ScriptedRefresh::RefreshExpired).await;
    let _ = fixture.request(Token::Due, Duration::ZERO).await;

    let (_, tag) = fixture.store.inner.file.read().await.login(SEAT).unwrap();

    assert_eq!(
        format!("{tag:?}").split("data: ").nth(1),
        Some("Standing { trial: None, is_replaced: false, refusals: 1 }, poisoned: false, .. })")
    );
}
