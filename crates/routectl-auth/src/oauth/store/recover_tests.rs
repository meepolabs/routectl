//! What a rejected token costs: which token the rejection is about, the trial
//! of a token obtained because of one, and the one token call of a request.

use std::sync::atomic::{AtomicUsize, Ordering};

use routectl_core::AuthRecovery::{self, NotRenewable, Renewed};

use crate::oauth::store::scripted::{ScriptedRefreshFlow, TokenEndpoint};
use crate::oauth::store::test_support::*;
use crate::oauth::token_scope::{is_token_replaced, mark_token_served, per_request};

const SEAT: &str = "anthropic";
const START: u64 = 1_000_000;
const TRIAL: u64 = 60;

/// Mints `minted-1`, `minted-2` and so on, each after a pause in which other
/// requests can arrive.
#[derive(Debug, Default)]
struct Minting(AtomicUsize);

#[async_trait::async_trait]
impl TokenEndpoint for Minting {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        let number = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        tokio::task::yield_now().await;
        ScriptedRefresh::MintPair {
            access: format!("minted-{number}"),
            refresh: format!("rt-{number}"),
            expires_in: Some(3600),
        }
    }
}

/// A store holding `stored` on a pinned clock, and a second store that stands
/// for another process on the same file.
struct Fixture {
    store: OAuthStore,
    other: OAuthStore,
    endpoint: Arc<Minting>,
    dir: tempfile::TempDir,
}

impl Fixture {
    async fn new(record: TokenRecord) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let other = OAuthStore::open(&path).await.unwrap();
        other.write_record(SEAT, record).await.unwrap();
        let endpoint = Arc::new(Minting::default());
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        let store = open_with_flow(&path, flow).await;
        store.set_cooldown_clock_for_tests(START);
        Self {
            store,
            other,
            endpoint,
            dir,
        }
    }

    async fn stored() -> Self {
        Self::new(rec_named("stored", unix_now() + 3600)).await
    }

    fn calls(&self) -> usize {
        self.endpoint.0.load(Ordering::SeqCst)
    }

    async fn rotate_elsewhere(&self, access: &str) {
        let record = rec_named(access, unix_now() + 3600);
        self.other.write_record(SEAT, record).await.unwrap();
    }

    async fn token(&self) -> String {
        self.store.get(&anthropic_ref()).await.unwrap()
    }

    async fn reject(&self) -> AuthRecovery {
        self.store
            .on_credential_rejected(&anthropic_ref())
            .await
            .unwrap()
    }

    /// One request whose token is rejected at `now`.
    async fn request_rejected_at(&self, now: u64) -> AuthRecovery {
        per_request(async {
            self.token().await;
            self.store.set_cooldown_clock_for_tests(now);
            self.reject().await
        })
        .await
    }

    async fn request_served(&self) {
        per_request(async {
            self.token().await;
            mark_token_served(SEAT);
        })
        .await;
    }
}

/// What replaces a token while a request is out with it.
#[derive(Clone, Copy, Debug)]
enum Replacement {
    AnotherRequestsRenewal,
    Reload,
    LoginInThisProcess,
}

#[tokio::test]
async fn a_rejection_of_a_replaced_token_costs_no_call_and_is_retried() {
    for replacement in [
        Replacement::AnotherRequestsRenewal,
        Replacement::Reload,
        Replacement::LoginInThisProcess,
    ] {
        for is_named in [true, false] {
            // Arrange
            let fixture = Fixture::stored().await;
            let store = &fixture.store;

            // Act
            let (was_current, recovery, calls, retried_with) = per_request(async {
                fixture.token().await;
                let was_current = !is_token_replaced(SEAT);
                match replacement {
                    Replacement::AnotherRequestsRenewal => {
                        assert_eq!(fixture.request_rejected_at(START).await, Renewed);
                    }
                    Replacement::Reload => {
                        fixture.rotate_elsewhere("elsewhere").await;
                        store.reload_from_disk().await.unwrap();
                    }
                    Replacement::LoginInThisProcess => {
                        let record = rec_named("logged-in", unix_now() + 3600);
                        store.write_record(SEAT, record).await.unwrap();
                    }
                }
                let before = fixture.calls();
                let is_replaced = is_token_replaced(SEAT);
                assert!(is_replaced, "{replacement:?}: the request can tell");
                let recovery = if is_named {
                    fixture.reject().await
                } else {
                    store.on_auth_failure(&anthropic_ref()).await.unwrap()
                };
                let calls = fixture.calls() - before;
                (was_current, recovery, calls, fixture.token().await)
            })
            .await;

            // Assert
            let case = format!("{replacement:?}, named {is_named}");
            assert!(was_current, "{case}");
            assert_eq!((recovery, calls), (Renewed, 0), "{case}");
            assert_ne!(retried_with, "stored", "{case}");
        }
    }
}

/// How the token on trial was obtained.
#[derive(Clone, Copy, Debug)]
enum Obtained {
    Minted,
    FromTheFile,
}

async fn on_trial(obtained: Obtained) -> Fixture {
    let fixture = Fixture::stored().await;
    if matches!(obtained, Obtained::FromTheFile) {
        fixture.rotate_elsewhere("elsewhere").await;
    }
    assert_eq!(fixture.request_rejected_at(START).await, Renewed);
    fixture
}

#[tokio::test]
async fn a_token_obtained_because_of_a_rejection_is_not_renewed_while_on_trial() {
    let rows = [
        ("at once", vec![START], (NotRenewable, 0)),
        (
            "just before the end",
            vec![START + TRIAL - 1],
            (NotRenewable, 0),
        ),
        ("at the end", vec![START + TRIAL], (Renewed, 1)),
        (
            "at the end, after rejections during the trial",
            vec![START + TRIAL / 2, START + TRIAL - 1, START + TRIAL],
            (Renewed, 1),
        ),
        (
            "clock set back to before the trial",
            vec![START - 1],
            (Renewed, 1),
        ),
    ];
    for obtained in [Obtained::Minted, Obtained::FromTheFile] {
        for (case, rejected_at, expected) in &rows {
            // Arrange
            let fixture = on_trial(obtained).await;
            let before = fixture.calls();

            // Act
            let mut last = None;
            for now in rejected_at {
                last = Some(fixture.request_rejected_at(*now).await);
            }

            // Assert
            assert_eq!(
                (last.unwrap(), fixture.calls() - before),
                *expected,
                "{obtained:?}, {case}"
            );
        }
    }
}

#[tokio::test]
async fn a_second_newer_login_from_the_file_starts_a_trial_of_its_own() {
    // Arrange
    let fixture = on_trial(Obtained::FromTheFile).await;
    fixture.rotate_elsewhere("elsewhere-again").await;
    let taken_at = START + TRIAL / 2;

    // Act
    let taken = fixture.request_rejected_at(taken_at).await;
    let served_next = fixture.token().await;
    let in_its_trial = fixture.request_rejected_at(taken_at + TRIAL - 1).await;
    let calls_in_its_trial = fixture.calls();
    let after_it = fixture.request_rejected_at(taken_at + TRIAL).await;

    // Assert
    assert_eq!((taken, served_next.as_str()), (Renewed, "elsewhere-again"));
    assert_eq!((in_its_trial, calls_in_its_trial), (NotRenewable, 0));
    assert_eq!((after_it, fixture.calls()), (Renewed, 1));
}

/// Eight requests are rejected together with a token that has served, within
/// a minute of its being taken from the file: one token call for the login. A
/// store that held renewals back for that minute made none and paused it.
#[tokio::test]
async fn a_served_token_from_the_file_is_renewed_once_for_eight_rejections_and_not_again() {
    // Arrange
    let fixture = on_trial(Obtained::FromTheFile).await;
    fixture.request_served().await;
    assert_eq!(fixture.calls(), 0, "premise: taken without a call");

    // Act
    let all_out = tokio::sync::Barrier::new(8);
    let recoveries = futures_join(8, || {
        per_request(async {
            fixture.token().await;
            all_out.wait().await;
            fixture.reject().await
        })
    })
    .await;
    let calls = fixture.calls();
    let renewed_token = fixture.token().await;
    let of_the_renewed = fixture.request_rejected_at(START + 1).await;

    // Assert
    assert_eq!((recoveries, calls), (vec![Renewed; 8], 1));
    assert_eq!(renewed_token, "minted-1");
    assert_eq!((of_the_renewed, fixture.calls()), (NotRenewable, 1));
}

/// Run `count` futures on this task at once.
async fn futures_join<F, T>(count: usize, make: impl Fn() -> F) -> Vec<T>
where
    F: Future<Output = T>,
{
    let mut running: Vec<_> = (0..count).map(|_| Box::pin(make())).collect();
    let mut done: Vec<Option<T>> = (0..count).map(|_| None).collect();
    std::future::poll_fn(move |cx| {
        for (future, slot) in running.iter_mut().zip(&mut done) {
            if slot.is_none()
                && let std::task::Poll::Ready(value) = future.as_mut().poll(cx)
            {
                *slot = Some(value);
            }
        }
        if done.iter().all(Option::is_some) {
            std::task::Poll::Ready(done.iter_mut().filter_map(Option::take).collect())
        } else {
            std::task::Poll::Pending
        }
    })
    .await
}

#[tokio::test]
async fn a_token_that_served_or_was_renewed_ahead_of_expiry_is_not_on_trial() {
    // Arrange
    let served = on_trial(Obtained::Minted).await;
    served.request_served().await;
    let ahead_of_expiry = Fixture::new(rec_named("due", unix_now() + 10)).await;
    assert_eq!(ahead_of_expiry.token().await, "minted-1", "premise");

    for (case, fixture) in [("served", served), ("ahead of expiry", ahead_of_expiry)] {
        // Act
        let recovery = fixture.request_rejected_at(START).await;

        // Assert
        assert_eq!((recovery, fixture.calls()), (Renewed, 2), "{case}");
    }
}

/// A login that never served is no better known after a renewal nobody asked
/// for: the new token takes the trial over and starts its minute again.
#[tokio::test]
async fn renewing_an_unproven_token_ahead_of_expiry_starts_a_new_trial() {
    // Arrange: the token on trial is due.
    let fixture = Fixture::stored().await;
    let due = rec_named("elsewhere", unix_now() + 10);
    fixture.other.write_record(SEAT, due).await.unwrap();
    assert_eq!(fixture.request_rejected_at(START).await, Renewed);
    let renewed_at = START + TRIAL + 5;
    fixture.store.set_cooldown_clock_for_tests(renewed_at);

    // Act
    let outcome = fixture.store.refresh_if_due(SEAT, None).await;
    let recovery = fixture.request_rejected_at(renewed_at + TRIAL - 1).await;

    // Assert
    assert_eq!(outcome, super::RefreshOutcome::Refreshed);
    assert_eq!((recovery, fixture.calls()), (NotRenewable, 1));
}

#[tokio::test]
async fn a_request_makes_one_token_call_for_a_login_and_the_next_request_its_own() {
    // Arrange: the token is due, so resolving it is the request's call.
    let fixture = Fixture::new(rec_named("due", unix_now() + 10)).await;

    // Act
    let second = per_request(async {
        fixture.token().await;
        fixture.store.on_auth_failure(&anthropic_ref()).await
    })
    .await;
    let calls_of_one = fixture.calls();
    let next = fixture.request_rejected_at(START).await;

    // Assert
    let err = second.expect_err("the second call is refused");
    assert!(
        matches!(err, routectl_core::Error::StoredLogin(_)),
        "a passing failure: {err:?}"
    );
    assert_eq!(err.upstream_reason(), None);
    assert_eq!(calls_of_one, 1);
    assert_eq!((next, fixture.calls()), (Renewed, 2));
}

#[tokio::test]
async fn a_due_token_taken_from_the_file_is_renewed_as_the_requests_one_call() {
    // Arrange
    let fixture = Fixture::stored().await;
    let due = rec_named("elsewhere", unix_now() + 10);
    fixture.other.write_record(SEAT, due).await.unwrap();

    // Act
    let (taken, retried_with, of_the_retry) = per_request(async {
        fixture.token().await;
        let taken = fixture.reject().await;
        (taken, fixture.token().await, fixture.reject().await)
    })
    .await;

    // Assert
    assert_eq!((taken, retried_with.as_str()), (Renewed, "minted-1"));
    assert_eq!((of_the_retry, fixture.calls()), (NotRenewable, 1));
}

#[tokio::test]
async fn an_unreadable_file_does_not_keep_a_rejected_login_from_being_asked_for() {
    // Arrange
    let fixture = Fixture::stored().await;
    write_creds_0600(&fixture.dir.path().join("creds.json"), b"{ not json");

    // Act
    let recovery = per_request(async {
        fixture.token().await;
        fixture.store.on_auth_failure(&anthropic_ref()).await
    })
    .await;

    // Assert: the call is made as before; its result is used from memory.
    assert_eq!(fixture.calls(), 1);
    assert_eq!(recovery.ok(), Some(Renewed));
}

/// A write that leaves the access token as it is leaves the refresh cooldown
/// and the trial; one that brings another ends both.
#[tokio::test]
async fn only_another_access_token_ends_the_cooldown_and_the_trial() {
    for (access, is_kept) in [("minted-1", true), ("elsewhere", false)] {
        // Arrange
        let fixture = on_trial(Obtained::Minted).await;
        fixture.store.record_transient_failure(
            SEAT,
            SEAT,
            &OAuthError::Network("synthetic".into()),
        );
        let mut on_disk = rec_named(access, unix_now() + 3600);
        on_disk.cloud_project_id = Some("p-old".into());
        fixture.other.write_record(SEAT, on_disk).await.unwrap();

        // Act
        fixture
            .store
            .set_cloud_project_id(SEAT, "p-new")
            .await
            .unwrap();
        let has_cooldown = fixture.store.cooldown_snapshot(SEAT).is_some();
        fixture.store.clear_cooldown(SEAT);
        let recovery = fixture.request_rejected_at(START + 1).await;

        // Assert
        let expected = if is_kept { NotRenewable } else { Renewed };
        assert_eq!((has_cooldown, recovery), (is_kept, expected), "{access}");
    }
}

#[test]
fn the_debug_output_of_a_token_tag_names_no_token() {
    let cache = TokenCache::new(CredentialsFile {
        providers: BTreeMap::from([(SEAT.to_string(), rec_named("synthetic-value", 1))]),
        ..CredentialsFile::empty()
    });

    let (_, tag) = cache.login(SEAT).unwrap();

    let shown = format!("{tag:?}");
    assert!(shown.contains("is_replaced"), "{shown}");
    assert!(!shown.contains("synthetic"), "{shown}");
}

#[tokio::test]
#[should_panic(expected = "carries no token record")]
async fn a_token_used_without_a_request_record_fails_where_one_is_required() {
    let fixture = Fixture::stored().await;
    fixture.store.require_request_record_for_tests();
    per_request(fixture.token()).await;

    fixture.token().await;
}

/// The reload that reports a token taken from the file ends its trial. A
/// renewed one keeps its own, also when the login was taken from the file
/// before, and when the renewal returned the very token that was taken.
#[tokio::test]
async fn a_reload_ends_the_trial_of_a_token_from_the_file_and_not_of_a_renewed_one() {
    #[derive(Clone, Copy, Debug)]
    enum OnTrial {
        FromTheFile,
        Renewed,
        RenewedAfterTakingADueLogin,
        TakenThenRenewedToTheSameToken,
    }
    for (on_trial_as, expected) in [
        (OnTrial::FromTheFile, (Renewed, 1)),
        (OnTrial::Renewed, (NotRenewable, 0)),
        (OnTrial::RenewedAfterTakingADueLogin, (NotRenewable, 0)),
        (OnTrial::TakenThenRenewedToTheSameToken, (NotRenewable, 0)),
    ] {
        for requests in [1, 8] {
            // Arrange
            let mut rejected_at = START + 1;
            let fixture = match on_trial_as {
                OnTrial::FromTheFile => on_trial(Obtained::FromTheFile).await,
                OnTrial::Renewed => on_trial(Obtained::Minted).await,
                OnTrial::RenewedAfterTakingADueLogin => {
                    let fixture = Fixture::stored().await;
                    let due = rec_named("elsewhere", unix_now() + 10);
                    fixture.other.write_record(SEAT, due).await.unwrap();
                    assert_eq!(fixture.request_rejected_at(START).await, Renewed);
                    assert_eq!(fixture.token().await, "minted-1", "premise");
                    fixture
                }
                OnTrial::TakenThenRenewedToTheSameToken => {
                    let fixture = Fixture::stored().await;
                    fixture.rotate_elsewhere("minted-1").await;
                    assert_eq!(fixture.request_rejected_at(START).await, Renewed);
                    assert_eq!(fixture.calls(), 0, "premise: taken");
                    let renewed = fixture.request_rejected_at(START + TRIAL).await;
                    assert_eq!((renewed, fixture.calls()), (Renewed, 1), "premise");
                    assert_eq!(fixture.token().await, "minted-1", "premise");
                    rejected_at = START + TRIAL + 1;
                    fixture
                }
            };
            fixture.store.reload_from_disk().await.unwrap();
            fixture.store.set_cooldown_clock_for_tests(rejected_at);
            let before = fixture.calls();

            // Act
            let all_out = tokio::sync::Barrier::new(requests);
            let recoveries = futures_join(requests, || {
                per_request(async {
                    fixture.token().await;
                    all_out.wait().await;
                    fixture.reject().await
                })
            })
            .await;

            // Assert
            assert_eq!(
                (recoveries, fixture.calls() - before),
                (vec![expected.0; requests], expected.1),
                "{on_trial_as:?}, {requests} requests"
            );
        }
    }
}

/// Only the refresh token changes in the file while the token is on trial:
/// the trial goes on, and the reload ends it only for a token from the file.
#[tokio::test]
async fn another_refresh_token_in_the_file_leaves_the_trial_as_it_is() {
    for (obtained, after_the_reload) in [
        (Obtained::FromTheFile, (Renewed, 1)),
        (Obtained::Minted, (NotRenewable, 0)),
    ] {
        // Arrange
        let fixture = on_trial(obtained).await;
        let token = fixture.token().await;
        let same_access = seat_rec(&token, "rt-elsewhere", unix_now() + 3600);
        fixture.other.write_record(SEAT, same_access).await.unwrap();
        let before = fixture.calls();

        // Act
        let on_trial = fixture.request_rejected_at(START + 1).await;
        let calls_on_trial = fixture.calls() - before;
        fixture.store.reload_from_disk().await.unwrap();
        let recovery = fixture.request_rejected_at(START + 2).await;

        // Assert
        assert_eq!(
            (on_trial, calls_on_trial),
            (NotRenewable, 0),
            "{obtained:?}"
        );
        assert_eq!(
            (recovery, fixture.calls() - before),
            after_the_reload,
            "{obtained:?}"
        );
    }
}
