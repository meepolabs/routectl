//! What a request gets when the renewal ahead of its token's expiry fails or
//! cannot be saved yet: the stored token while it can still be sent, or the
//! failure. And which login the pause after a failed call is about.

use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

use routectl_core::{Credential, Error, UpstreamReason};
use routectl_testkit::with_capture;

use super::RefreshOutcome;
use crate::CredentialProbeFailure;
use crate::oauth::store::scripted::{ScriptedRefreshFlow, TokenEndpoint};
use crate::oauth::store::test_support::*;
use crate::oauth::token_scope::{mark_token_served, per_request};

const SEAT: &str = "anthropic";
const STORED: &str = "tok-stored";
const NEW_LOGIN: &str = "tok-new-login";
const MINTED: &str = "tok-minted";
const START: u64 = 1_000;
/// Due for renewal, with four minutes left.
const MINUTES_LEFT: u64 = 240;
/// Less than a token must have left to be sent.
const TOO_LITTLE: u64 = 8;

/// A login issued for `life` seconds, 0 for one whose life is unknown, with
/// `left` of them to go.
fn issued_for(access: &str, life: u64, left: u64) -> TokenRecord {
    let assumed = if life == 0 { 3600 } else { life };
    let obtained_at_unix = unix_now() + left - assumed;
    let mut record = seat_rec(access, &format!("rt of {access}"), obtained_at_unix + life);
    record.obtained_at_unix = obtained_at_unix;
    record.account.account_id = Some(format!("account of {access}"));
    record
}

fn login(access: &str, left: u64) -> TokenRecord {
    issued_for(access, 3600, left)
}

/// Answers each call once it is let go.
#[derive(Debug)]
struct Held {
    answer: ScriptedRefresh,
    is_open: tokio::sync::watch::Sender<bool>,
}

#[async_trait::async_trait]
impl TokenEndpoint for Held {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        let mut is_open = self.is_open.subscribe();
        is_open.wait_for(|is_open| *is_open).await.expect("open");
        self.answer.clone()
    }
}

struct Rig {
    path: std::path::PathBuf,
    /// Another process on the same credentials file.
    elsewhere: OAuthStore,
    flow: Arc<ScriptedRefreshFlow>,
    held: Option<Arc<Held>>,
    store: OAuthStore,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// One stored login, and a token endpoint that answers `script`. The pause
    /// after a failed call runs on a clock pinned to [`START`].
    async fn new(stored: TokenRecord, script: ScriptedRefresh) -> Self {
        Self::over(stored, ScriptedRefreshFlow::new(script), None).await
    }

    /// [`Self::new`] whose token endpoint keeps every call waiting.
    async fn held(stored: TokenRecord, answer: ScriptedRefresh) -> Self {
        let held = Arc::new(Held {
            answer,
            is_open: tokio::sync::watch::Sender::new(false),
        });
        let flow = ScriptedRefreshFlow::answered_by(held.clone());
        Self::over(stored, flow, Some(held)).await
    }

    async fn over(stored: TokenRecord, flow: ScriptedRefreshFlow, held: Option<Arc<Held>>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let elsewhere = OAuthStore::open(&path).await.unwrap();
        elsewhere.write_record(SEAT, stored).await.unwrap();
        let flow = Arc::new(flow);
        let store = open_with_flow(&path, flow.clone()).await;
        store.set_cooldown_clock_for_tests(START);
        Self {
            path,
            elsewhere,
            flow,
            held,
            store,
            _dir: dir,
        }
    }

    async fn credential(&self) -> Result<Credential, Error> {
        per_request(self.store.credential(&anthropic_ref())).await
    }

    async fn token(&self) -> Result<String, Error> {
        self.credential().await.map(|credential| credential.token)
    }

    /// `count` requests that all wait for one token call, which is answered
    /// once `during_the_call` has run.
    async fn requests_around(
        &self,
        count: usize,
        during_the_call: impl Future<Output = ()>,
    ) -> Vec<Result<Credential, Error>> {
        let requests = futures_join((0..count).map(|_| self.credential()));
        let (answers, ()) = tokio::join!(requests, async {
            until("the token call", || self.flow.post_count() > 0).await;
            during_the_call.await;
            self.held.as_ref().unwrap().is_open.send_replace(true);
        });
        answers
    }

    fn save_waits(&self) -> bool {
        let refresh = self.store.refresh_of(SEAT);
        refresh.waiting_save.borrow().is_some()
    }

    fn is_paused(&self) -> bool {
        self.store.cooldown_snapshot(SEAT).is_some()
    }

    /// Have every save fail: the lock file cannot be opened for writing.
    fn break_saves(&self) {
        let lock = self.path.with_file_name("creds.json.lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
    }

    fn repair_saves(&self) {
        std::fs::remove_dir(self.path.with_file_name("creds.json.lock")).unwrap();
    }

    fn hold_the_file(&self) -> std::fs::File {
        let lock = std::fs::File::options()
            .write(true)
            .open(self.path.with_file_name("creds.json.lock"))
            .unwrap();
        lock.lock().unwrap();
        lock
    }
}

/// Wait until `check` holds, and fail naming `what` when it does not in time.
async fn until(what: &str, check: impl Fn() -> bool + Send + Sync) {
    let holds = async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let in_time = tokio::time::timeout(Duration::from_secs(20), holds).await;
    assert!(in_time.is_ok(), "never: {what}");
}

/// Run every future to its end on this task, in order of arrival.
async fn futures_join<F: Future>(futures: impl Iterator<Item = F>) -> Vec<F::Output> {
    let mut running: Vec<_> = futures.map(|future| Some(Box::pin(future))).collect();
    let mut done: Vec<_> = running.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        for (slot, output) in running.iter_mut().zip(&mut done) {
            if let Some(future) = slot
                && let std::task::Poll::Ready(ready) = future.as_mut().poll(cx)
            {
                *output = Some(ready);
                *slot = None;
            }
        }
        if done.iter().all(Option::is_some) {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    done.into_iter().map(Option::unwrap).collect()
}

fn is_passing_failure<T: std::fmt::Debug>(answer: &Result<T, Error>, text: &str) -> bool {
    matches!(answer, Err(Error::StoredLogin(detail)) if detail.contains(text))
}

#[tokio::test]
async fn a_passing_failure_leaves_the_stored_token_in_use_and_starts_the_pause() {
    let minutes_left = || login(STORED, MINUTES_LEFT);
    let status = ScriptedRefresh::TokenEndpoint;
    let rows = [
        ("no answer", minutes_left(), ScriptedRefresh::Transient),
        ("429", minutes_left(), status(429)),
        ("500", minutes_left(), status(500)),
        ("503", minutes_left(), status(503)),
        ("400, no refusal", minutes_left(), status(400)),
        ("401, no refusal", minutes_left(), status(401)),
        ("403, no refusal", minutes_left(), status(403)),
        ("no token", minutes_left(), ScriptedRefresh::NoToken),
        ("200 s life", issued_for(STORED, 200, 60), status(503)),
        ("unknown life", issued_for(STORED, 0, 60), status(400)),
        ("just enough left", login(STORED, 30), status(503)),
    ];
    for (name, stored, script) in rows {
        // Arrange
        let rig = Rig::new(stored, script).await;

        // Act
        let failed_call = rig.token().await;
        let during_the_pause = rig.token().await;

        // Assert
        assert_eq!(failed_call.ok().as_deref(), Some(STORED), "{name}");
        assert_eq!(during_the_pause.ok().as_deref(), Some(STORED), "{name}");
        assert_eq!(rig.flow.post_count(), 1, "{name}");
        let probed = rig.store.probe_credential(&anthropic_ref()).await;
        assert_eq!(probed, Ok(()), "{name}: the build's probe");
    }
}

#[tokio::test]
async fn a_token_that_cannot_be_sent_any_more_is_answered_with_the_failure() {
    for (name, left) in [("expired", 0), ("too little left", TOO_LITTLE)] {
        for status in [503, 400] {
            // Arrange
            let script = ScriptedRefresh::TokenEndpoint(status);
            let rig = Rig::new(login(STORED, left), script).await;

            // Act
            let failed_call = rig.token().await;
            let during_the_pause = rig.token().await;

            // Assert
            let case = format!("{name}, {status}");
            assert!(
                is_passing_failure(&failed_call, "oauth refresh failed for"),
                "{case}: {failed_call:?}"
            );
            assert!(
                is_passing_failure(&during_the_pause, "temporarily unavailable"),
                "{case}: {during_the_pause:?}"
            );
            assert_eq!(rig.flow.post_count(), 1, "{case}");
            let probed = rig.store.probe_credential(&anthropic_ref()).await;
            assert_eq!(probed, Err(CredentialProbeFailure::Unreadable), "{case}");
        }
    }
}

#[tokio::test]
async fn a_final_refusal_is_reported_although_the_token_has_minutes_left() {
    // Arrange
    let refuses = ScriptedRefresh::RefreshExpired;
    let rig = Rig::new(login(STORED, MINUTES_LEFT), refuses).await;

    // Act
    let answer = rig.token().await;

    // Assert
    let reason = answer.err().and_then(|err| err.upstream_reason());
    assert_eq!(reason, Some(UpstreamReason::CredentialInvalid));
    assert!(!rig.is_paused());
}

/// The time left counts when the call has failed, not when it was made.
#[tokio::test]
async fn a_token_that_runs_out_during_the_call_is_not_sent() {
    // Arrange
    let stored = login(STORED, 11);
    let expires_at = stored.expiry();
    let rig = Rig::held(stored, ScriptedRefresh::TokenEndpoint(503)).await;

    // Act
    let answers = rig
        .requests_around(1, async {
            until("the token runs low", || {
                expires_at.saturating_sub(unix_now()) < 10
            })
            .await;
        })
        .await;

    // Assert
    assert!(
        is_passing_failure(&answers[0], "oauth refresh failed for"),
        "{answers:?}"
    );
}

/// How the login changes while its token call is open.
#[derive(Clone, Copy, Debug)]
enum Change {
    LoginElsewhere { left: u64 },
    LoginHere,
    LogoutElsewhere,
    LogoutHere,
}

impl Rig {
    async fn apply(&self, change: Change) {
        match change {
            Change::LoginElsewhere { left } => {
                let record = login(NEW_LOGIN, left);
                self.elsewhere.write_record(SEAT, record).await.unwrap();
                self.store.reload_from_disk().await.unwrap();
            }
            Change::LoginHere => {
                let record = login(NEW_LOGIN, 3600);
                self.store.write_record(SEAT, record).await.unwrap();
            }
            Change::LogoutElsewhere => {
                assert!(self.elsewhere.logout(SEAT).await.unwrap());
                self.store.reload_from_disk().await.unwrap();
            }
            Change::LogoutHere => assert!(self.store.logout(SEAT).await.unwrap()),
        }
    }
}

/// The request takes the login as it is after the failure, whole: token and
/// account of one record. The failure pauses a new login only when that one
/// would call the failing endpoint at once.
#[tokio::test]
async fn a_login_that_changes_during_the_failed_call_is_taken_as_it_is_afterwards() {
    let rows = [
        (
            Change::LoginElsewhere { left: 3600 },
            Some(NEW_LOGIN),
            false,
        ),
        (
            Change::LoginElsewhere { left: MINUTES_LEFT },
            Some(NEW_LOGIN),
            true,
        ),
        (Change::LoginElsewhere { left: TOO_LITTLE }, None, true),
        (Change::LoginHere, Some(NEW_LOGIN), false),
        (Change::LogoutElsewhere, None, false),
        (Change::LogoutHere, None, false),
    ];
    for (change, expected, is_paused) in rows {
        for status in [503, 400] {
            // Arrange
            let case = format!("{change:?}, {status}");
            let script = ScriptedRefresh::TokenEndpoint(status);
            let rig = Rig::held(login(STORED, MINUTES_LEFT), script).await;

            // Act
            let answers = rig.requests_around(1, rig.apply(change)).await;
            let next = rig.token().await.ok();

            // Assert
            let sent = answers[0].as_ref().ok().map(|credential| {
                let identity = credential.identity.as_ref().expect("an identity");
                (credential.token.clone(), identity.account_id.clone())
            });
            let whole = expected.map(|token| (token.into(), Some(format!("account of {token}"))));
            assert_eq!(sent, whole, "{case}");
            assert_eq!(rig.is_paused(), is_paused, "{case}");
            assert_eq!(next.as_deref(), expected, "{case}: the next request");
            assert_eq!(rig.flow.post_count(), 1, "{case}");
        }
    }
}

impl Rig {
    /// `count` requests at once whose token is rejected.
    async fn rejections(&self, count: usize) {
        futures_join((0..count).map(|_| {
            per_request(async {
                self.store.get(&anthropic_ref()).await.unwrap();
                let _ = self.store.on_auth_failure(&anthropic_ref()).await;
            })
        }))
        .await;
    }

    async fn log_in_elsewhere(&self, access: &str) {
        let record = login(access, 3600);
        self.elsewhere.write_record(SEAT, record).await.unwrap();
        self.store.reload_from_disk().await.unwrap();
    }
}

/// A login stored during a failed call is not paused for it. Rejected itself,
/// it makes one call, whatever the number of requests, and the pause after that
/// one is its own.
#[tokio::test]
async fn a_login_stored_during_a_failed_call_makes_one_call_of_its_own_when_it_is_rejected() {
    for count in [1, 8] {
        // Arrange
        let failing = ScriptedRefresh::TokenEndpoint(503);
        let rig = Rig::held(login(STORED, MINUTES_LEFT), failing).await;
        rig.requests_around(1, rig.apply(Change::LoginElsewhere { left: 3600 }))
            .await;

        // Act
        let mut calls = vec![rig.flow.post_count()];
        for (at, count) in [(START, count), (START + 4, count), (START + 6, 1)] {
            rig.store.set_cooldown_clock_for_tests(at);
            rig.rejections(count).await;
            calls.push(rig.flow.post_count());
        }

        // Assert
        assert_eq!(calls, [1, 2, 2, 3], "{count} at once");
    }
}

/// The same without a rejection: such a login comes due while the pause it is
/// not under still runs. Its requests are served all along.
#[tokio::test]
async fn a_login_stored_during_a_failed_call_makes_one_call_of_its_own_when_it_comes_due() {
    for count in [1, 8] {
        // Arrange
        let failing = ScriptedRefresh::TokenEndpoint(503);
        let rig = Rig::held(login(STORED, MINUTES_LEFT), failing).await;
        let waited = rig
            .requests_around(1, rig.apply(Change::LoginElsewhere { left: 3600 }))
            .await;
        // Not through a reload, which ends every pause.
        let due = login(NEW_LOGIN, MINUTES_LEFT);
        let mut cache = rig.store.inner.file.write().await;
        rig.store.cache_login(&mut cache, SEAT, due);
        drop(cache);

        // Act
        let mut calls = vec![rig.flow.post_count()];
        let mut answers = waited;
        for (at, count) in [(START, count), (START + 4, count), (START + 6, 1)] {
            rig.store.set_cooldown_clock_for_tests(at);
            answers.extend(futures_join((0..count).map(|_| rig.credential())).await);
            calls.push(rig.flow.post_count());
        }

        // Assert
        assert_eq!(calls, [1, 2, 2, 3], "{count} at once");
        for answer in answers {
            assert_eq!(answer.unwrap().token, NEW_LOGIN, "{count} at once");
        }
    }
}

#[tokio::test]
async fn logins_stored_one_after_another_during_an_outage_make_one_call_each_when_rejected() {
    // Arrange
    let failing = ScriptedRefresh::TokenEndpoint(503);
    let rig = Rig::held(login(STORED, MINUTES_LEFT), failing).await;
    rig.requests_around(1, rig.log_in_elsewhere("tok-new-1"))
        .await;

    // Act
    let mut calls = Vec::new();
    for number in 1..=4 {
        if number > 1 {
            rig.log_in_elsewhere(&format!("tok-new-{number}")).await;
        }
        rig.rejections(8).await;
        rig.rejections(1).await;
        calls.push(rig.flow.post_count());
    }

    // Assert
    assert_eq!(calls, [2, 3, 4, 5]);
}

/// The request that asked fails with the refusal; the login stored meanwhile
/// is used by the next one and can be renewed at once.
#[tokio::test]
async fn a_final_refusal_says_nothing_about_a_login_stored_during_the_call() {
    // Arrange
    let refuses = ScriptedRefresh::RefreshExpired;
    let rig = Rig::held(login(STORED, MINUTES_LEFT), refuses).await;

    // Act
    let answers = rig.requests_around(1, rig.apply(Change::LoginHere)).await;
    let next = rig.token().await;

    // Assert
    let reason = answers[0]
        .as_ref()
        .err()
        .and_then(routectl_core::Error::upstream_reason);
    assert_eq!(reason, Some(UpstreamReason::CredentialInvalid));
    assert_eq!(next.ok().as_deref(), Some(NEW_LOGIN));
    assert!(!rig.is_paused());
    assert_eq!(rig.flow.post_count(), 1);
}

#[tokio::test]
async fn requests_in_parallel_share_one_failed_call_and_all_get_the_stored_token() {
    for status in [503, 400] {
        // Arrange
        let script = ScriptedRefresh::TokenEndpoint(status);
        let rig = Rig::held(login(STORED, MINUTES_LEFT), script).await;

        // Act
        let answers = rig.requests_around(8, async {}).await;

        // Assert
        let sent: Vec<_> = answers
            .into_iter()
            .map(|answer| answer.map(|credential| credential.token).ok())
            .collect();
        assert_eq!(sent, vec![Some(STORED.to_string()); 8], "{status}");
        assert_eq!(rig.flow.post_count(), 1, "{status}");
    }
}

#[tokio::test]
async fn the_renewal_is_tried_again_after_the_pause_and_its_token_is_used_at_once() {
    // Arrange
    let failing = ScriptedRefresh::TokenEndpoint(400);
    let rig = Rig::new(login(STORED, MINUTES_LEFT), failing).await;
    let mut sent = Vec::new();

    // Act: the pause of 5 s, then the one of 10 s.
    for (at, script) in [
        (START, None),
        (START + 4, None),
        (START + 5, None),
        (START + 14, Some(ScriptedRefresh::Mint(MINTED.into()))),
        (START + 15, None),
    ] {
        if let Some(script) = script {
            rig.flow.set_script(script);
        }
        rig.store.set_cooldown_clock_for_tests(at);
        sent.push((rig.token().await.ok(), rig.flow.post_count()));
    }

    // Assert
    let stored = |calls| (Some(STORED.to_string()), calls);
    assert_eq!(
        sent,
        [
            stored(1),
            stored(1),
            stored(2),
            stored(2),
            (Some(MINTED.to_string()), 3)
        ]
    );
}

/// The stored token is rejected although it has minutes left.
#[tokio::test]
async fn a_rejection_during_the_pause_makes_no_token_call() {
    for is_named in [true, false] {
        for status in [503, 400] {
            // Arrange
            let failing = ScriptedRefresh::TokenEndpoint(status);
            let rig = Rig::new(login(STORED, MINUTES_LEFT), failing).await;

            // Act: the request that made the call, then another one.
            let mut recoveries = Vec::new();
            for _ in 0..2 {
                recoveries.push(
                    per_request(async {
                        rig.store.get(&anthropic_ref()).await.unwrap();
                        if is_named {
                            rig.store.on_credential_rejected(&anthropic_ref()).await
                        } else {
                            rig.store.on_auth_failure(&anthropic_ref()).await
                        }
                    })
                    .await,
                );
            }

            // Assert
            for recovery in recoveries {
                assert!(
                    is_passing_failure(&recovery, "temporarily unavailable"),
                    "{recovery:?}"
                );
            }
            assert_eq!(rig.flow.post_count(), 1);
        }
    }
}

/// Why the token was renewed whose save fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Renewal {
    AheadOfExpiry { left: u64 },
    AfterARejection,
    ByTheOperator,
}

const NOT_SAVED: &str = "renewed login could not be saved; its new token is dropped";
const NOT_SAVED_BUT_USED: &str =
    "renewed login could not be saved; its new token is dropped, the stored one is still used";

#[tokio::test]
async fn a_failed_save_pauses_the_login_and_makes_one_warning() {
    let rows = [
        (Renewal::AheadOfExpiry { left: MINUTES_LEFT }, true),
        (Renewal::AheadOfExpiry { left: TOO_LITTLE }, false),
        (Renewal::AfterARejection, false),
        (Renewal::ByTheOperator, false),
    ];
    for (renewal, is_still_used) in rows {
        // Arrange
        let left = match renewal {
            Renewal::AheadOfExpiry { left } => left,
            _ => 3600,
        };
        let stored = login(STORED, left);
        let expires_at = stored.expiry().to_string();
        let rig = Rig::new(stored, ScriptedRefresh::Mint(MINTED.into())).await;
        rig.break_saves();
        let ask = || {
            per_request(async {
                match renewal {
                    Renewal::AheadOfExpiry { .. } => rig.store.get(&anthropic_ref()).await,
                    Renewal::AfterARejection => {
                        rig.store.get(&anthropic_ref()).await?;
                        rig.store.on_auth_failure(&anthropic_ref()).await?;
                        unreachable!("nothing replaced the token")
                    }
                    Renewal::ByTheOperator => {
                        let forced = rig.store.force_refresh(SEAT, None).await;
                        Err(forced.expect_err("nothing was saved").error)
                    }
                }
            })
        };

        // Act
        let (first, events) = with_capture(ask()).await;
        let calls = rig.flow.post_count();
        let (next, later_events) = with_capture(ask()).await;

        // Assert
        let expected = is_still_used.then_some(STORED);
        assert_eq!(first.ok().as_deref(), expected, "{renewal:?}");
        assert_eq!(calls, 1, "{renewal:?}");
        if renewal != Renewal::ByTheOperator {
            assert_eq!(next.ok().as_deref(), expected, "{renewal:?}: the next");
            assert_eq!(rig.flow.post_count(), 1, "{renewal:?}: no second call");
            assert!(later_events.iter().all(|e| e.level > tracing::Level::WARN));
        }
        let warnings: Vec<_> = events
            .iter()
            .filter(|event| event.level <= tracing::Level::WARN)
            .collect();
        assert_eq!(warnings.len(), 1, "{renewal:?}: {warnings:?}");
        let warning = warnings[0];
        let text = if is_still_used {
            NOT_SAVED_BUT_USED
        } else {
            NOT_SAVED
        };
        assert_eq!(warning.message, text, "{renewal:?}");
        let fields = [
            "provider",
            "seat",
            "failure_class",
            "consecutive_failures",
            "cooldown_ms",
            "stored_token_expires_at",
        ]
        .map(|name| warning.field(name));
        let expires_at = is_still_used.then_some(expires_at.as_str());
        assert_eq!(
            fields,
            [
                Some(SEAT),
                Some(SEAT),
                Some("credentials_file"),
                Some("1"),
                Some("5000"),
                expires_at
            ],
            "{renewal:?}"
        );
        let logged = format!("{events:?}");
        for secret in [STORED, MINTED, "creds.json"] {
            assert!(!logged.contains(secret), "{renewal:?}: a value in the log");
        }
    }
}

/// What happens after the first renewal could not be saved.
#[derive(Clone, Copy, Debug)]
enum Then {
    Nothing,
    /// The same token has `left` seconds to go.
    RunsLow {
        left: u64,
    },
    Rejected,
    AnotherRefreshToken,
    AnotherLogin,
}

/// The refresh token may be spent, so it is tried again only once the stored
/// token is of no use, or when the login holds another one.
#[tokio::test]
async fn a_login_whose_new_token_was_lost_is_renewed_only_when_it_has_to_be() {
    let rows = [
        (Then::Nothing, STORED, 1),
        (Then::RunsLow { left: 60 }, STORED, 1),
        (Then::RunsLow { left: TOO_LITTLE }, MINTED, 2),
        (Then::RunsLow { left: 0 }, MINTED, 2),
        (Then::Rejected, MINTED, 2),
        (Then::AnotherRefreshToken, MINTED, 2),
        (Then::AnotherLogin, MINTED, 2),
    ];
    for (then, expected, calls) in rows {
        // Arrange
        let mints = ScriptedRefresh::Mint(MINTED.into());
        let rig = Rig::new(login(STORED, MINUTES_LEFT), mints).await;
        rig.break_saves();
        let unsaved = rig.token().await;
        rig.repair_saves();
        let stored_anew = match then {
            Then::Nothing | Then::Rejected => None,
            Then::RunsLow { left } => Some(login(STORED, left)),
            Then::AnotherRefreshToken => Some(TokenRecord {
                refresh_token: login(NEW_LOGIN, 0).refresh_token,
                ..login(STORED, MINUTES_LEFT)
            }),
            Then::AnotherLogin => Some(login(NEW_LOGIN, MINUTES_LEFT)),
        };
        if let Some(record) = stored_anew {
            rig.elsewhere.write_record(SEAT, record).await.unwrap();
            rig.store.reload_from_disk().await.unwrap();
        }
        rig.store.set_cooldown_clock_for_tests(START + 60);

        // Act
        let (next, events) = with_capture(per_request(async {
            let token = rig.store.get(&anthropic_ref()).await?;
            if matches!(then, Then::Rejected) {
                rig.store.on_auth_failure(&anthropic_ref()).await?;
                return rig.store.get(&anthropic_ref()).await;
            }
            Ok(token)
        }))
        .await;

        // Assert
        assert_eq!(unsaved.ok().as_deref(), Some(STORED), "{then:?}");
        assert_eq!(next.ok().as_deref(), Some(expected), "{then:?}");
        assert_eq!(rig.flow.post_count(), calls, "{then:?}");
        assert!(events.iter().all(|e| e.level > tracing::Level::WARN));
    }
}

/// The endpoint renews the login with the tokens it was asked with and a new
/// expiry. The refresh token works, so what was noted about it is over.
#[tokio::test]
async fn a_renewal_that_returns_the_same_tokens_ends_the_note_of_a_lost_one() {
    // Arrange
    let same_pair = ScriptedRefresh::MintPair {
        access: STORED.into(),
        refresh: format!("rt of {STORED}"),
        expires_in: Some(3600),
    };
    let rig = Rig::new(login(STORED, MINUTES_LEFT), same_pair).await;
    rig.break_saves();
    rig.token().await.unwrap();
    rig.repair_saves();
    let comes_to = async |left| {
        let record = login(STORED, left);
        rig.elsewhere.write_record(SEAT, record).await.unwrap();
        rig.store.reload_from_disk().await.unwrap();
    };
    comes_to(TOO_LITTLE).await;
    assert_eq!(rig.token().await.ok().as_deref(), Some(STORED));
    assert_eq!(rig.flow.post_count(), 2, "premise: renewed");

    // Act
    comes_to(MINUTES_LEFT).await;
    let checked = rig.store.refresh_if_due(SEAT, None).await;

    // Assert
    assert_eq!(checked, RefreshOutcome::Refreshed);
    assert_eq!(rig.flow.post_count(), 3);
}

/// The background check makes no call for such a login and does not take it for
/// one that works again; the operator's command always calls.
#[tokio::test]
async fn a_login_whose_new_token_was_lost_stays_a_passing_failure_until_the_operator_asks() {
    // Arrange
    let mints = ScriptedRefresh::Mint(MINTED.into());
    let rig = Rig::new(login(STORED, MINUTES_LEFT), mints).await;
    rig.break_saves();
    rig.token().await.unwrap();
    rig.repair_saves();
    rig.store.set_cooldown_clock_for_tests(START + 60);

    // Act
    let checked = rig.store.refresh_if_due(SEAT, None).await;
    let probed = rig.store.probe_credential(&anthropic_ref()).await;
    let calls = rig.flow.post_count();
    let forced = rig.store.force_refresh(SEAT, None).await;

    // Assert
    let access_expired = false;
    assert_eq!(checked, RefreshOutcome::Transient { access_expired });
    assert_eq!(probed, Ok(()));
    assert_eq!(calls, 1);
    assert_eq!(forced.unwrap().access_token.expose(), MINTED);
    assert_eq!(rig.flow.post_count(), 2);
}

/// How long one attempt waits for the file in the tests below.
const ATTEMPT: Duration = Duration::from_millis(400);
/// Well below [`ATTEMPT`], and above what a request takes on a busy machine.
const AT_ONCE: Duration = Duration::from_millis(200);

/// The new token waits for the locked credentials file. In the first attempt
/// and in a later one, a request goes out with a stored token that can still
/// be sent and waits otherwise. Once the file is free everyone has the new one.
#[tokio::test]
async fn only_a_request_without_a_usable_token_waits_for_the_file() {
    for (left, is_served_at_once) in [(MINUTES_LEFT, true), (TOO_LITTLE, false), (0, false)] {
        for requests in [1, 8] {
            // Arrange
            let case = format!("{left} s left, {requests} requests");
            let mints = ScriptedRefresh::Mint(MINTED.into());
            let rig = Rig::new(login(STORED, left), mints).await;
            rig.store.set_lock_wait_for_tests(ATTEMPT);
            let lock = rig.hold_the_file();
            let started = Instant::now();
            let wave = || {
                futures_join((0..requests).map(|_| async {
                    let token = rig.token().await.ok();
                    (token, Instant::now())
                }))
            };

            // Act: a wave that causes the renewal, one during the second attempt.
            let (first, (second, asked_second), released_at) = tokio::join!(
                wave(),
                async {
                    tokio::time::sleep(ATTEMPT + ATTEMPT / 4).await;
                    let asked = Instant::now();
                    (wave().await, asked)
                },
                async {
                    tokio::time::sleep(ATTEMPT * 2).await;
                    drop(lock);
                    Instant::now()
                }
            );
            let saved = async {
                while rig
                    .store
                    .read_record(SEAT)
                    .await
                    .unwrap()
                    .access_token
                    .expose()
                    != MINTED
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            tokio::time::timeout(ATTEMPT * 10, saved)
                .await
                .expect("saved");
            let after = wave().await;

            // Assert
            for (asked, wave) in [(started, first), (asked_second, second)] {
                for (token, answered) in wave {
                    if is_served_at_once {
                        assert_eq!(token.as_deref(), Some(STORED), "{case}");
                        assert!(answered - asked < AT_ONCE, "{case}: {:?}", answered - asked);
                    } else {
                        assert_eq!(token.as_deref(), Some(MINTED), "{case}");
                        assert!(answered >= released_at, "{case}");
                    }
                }
            }
            assert!(
                after
                    .iter()
                    .all(|(token, _)| token.as_deref() == Some(MINTED))
            );
            assert_eq!(rig.flow.post_count(), 1, "{case}");
        }
    }
}

/// A wait for the file that is over says nothing about the next renewal, which
/// is waited for again.
#[tokio::test]
async fn the_renewal_after_a_waiting_one_is_waited_for() {
    // Arrange
    let mints = ScriptedRefresh::Mint(MINTED.into());
    let rig = Rig::new(login(STORED, 0), mints).await;
    rig.store.set_lock_wait_for_tests(ATTEMPT);
    let lock = rig.hold_the_file();
    let (waited, ()) = tokio::join!(rig.token(), async {
        tokio::time::sleep(ATTEMPT + ATTEMPT / 4).await;
        drop(lock);
    });
    assert_eq!(waited.ok().as_deref(), Some(MINTED), "premise");
    let due_again = login(MINTED, MINUTES_LEFT);
    rig.elsewhere.write_record(SEAT, due_again).await.unwrap();
    rig.store.reload_from_disk().await.unwrap();
    rig.flow.set_script(ScriptedRefresh::Mint(NEW_LOGIN.into()));

    // Act
    let checked = rig.store.refresh_if_due(SEAT, None).await;

    // Assert
    assert_eq!(checked, RefreshOutcome::Refreshed);
    assert_eq!(rig.token().await.ok().as_deref(), Some(NEW_LOGIN));
}

/// The token whose successor waits for the file was rejected, before the
/// renewal or while the new token waits. No request goes out with it any more,
/// whatever it has left.
#[tokio::test]
async fn no_request_gets_a_rejected_token_while_the_one_that_replaces_it_waits_for_the_file() {
    for (left, is_renewed_ahead) in [(MINUTES_LEFT, false), (3600, false), (MINUTES_LEFT, true)] {
        // Arrange: the token gets `left` once the request that is rejected has it.
        let case = format!("{left} s left, renewed ahead of expiry: {is_renewed_ahead}");
        let mints = ScriptedRefresh::Mint(MINTED.into());
        let rig = Rig::new(login(STORED, 3600), mints).await;
        rig.store.set_lock_wait_for_tests(ATTEMPT);
        let lock = std::sync::Mutex::new(None);
        let waits = || rig.save_waits();
        let is_rejection_out = std::sync::atomic::AtomicBool::new(false);

        // Act
        let (rejected, others) = tokio::join!(
            per_request(async {
                rig.store.get(&anthropic_ref()).await?;
                let aged = login(STORED, left);
                rig.elsewhere.write_record(SEAT, aged).await.unwrap();
                rig.store.reload_from_disk().await.unwrap();
                *lock.lock().unwrap() = Some(rig.hold_the_file());
                if is_renewed_ahead {
                    assert_eq!(rig.token().await?, STORED, "{case}: premise");
                }
                is_rejection_out.store(true, SeqCst);
                rig.store.on_auth_failure(&anthropic_ref()).await?;
                rig.store.get(&anthropic_ref()).await
            }),
            async {
                until("a rejected token's successor waits", || {
                    is_rejection_out.load(SeqCst) && waits()
                })
                .await;
                tokio::task::yield_now().await;
                let (others, ()) = tokio::join!(futures_join((0..8).map(|_| rig.token())), async {
                    tokio::time::sleep(ATTEMPT / 2).await;
                    *lock.lock().unwrap() = None;
                });
                others
            }
        );

        // Assert
        assert_eq!(rejected.ok().as_deref(), Some(MINTED), "{case}");
        for other in others {
            assert_eq!(other.ok().as_deref(), Some(MINTED), "{case}");
        }
        assert_eq!(rig.flow.post_count(), 1, "{case}");
    }
}

/// The rejection arrives while the call ahead of expiry still runs, before any
/// save waits.
#[tokio::test]
async fn a_rejection_during_the_call_keeps_the_token_from_requests_once_the_save_waits() {
    // Arrange
    let mints = ScriptedRefresh::Mint(MINTED.into());
    let rig = Rig::held(login(STORED, 3600), mints).await;
    rig.store.set_lock_wait_for_tests(ATTEMPT);

    // Act
    let rejected = per_request(async {
        rig.store.get(&anthropic_ref()).await?;
        let due = login(STORED, MINUTES_LEFT);
        rig.elsewhere.write_record(SEAT, due).await.unwrap();
        rig.store.reload_from_disk().await.unwrap();
        until("the call ahead of expiry", || rig.flow.post_count() > 0).await;
        rig.store.on_auth_failure(&anthropic_ref()).await?;
        rig.store.get(&anthropic_ref()).await
    });
    let ahead = async {
        until("the token is due", || {
            let held = rig.store.inner.file.try_read();
            held.is_ok_and(|held| held.get(SEAT).unwrap().is_due(unix_now()))
        })
        .await;
        rig.token().await
    };
    let later = async {
        until("the call ahead of expiry", || rig.flow.post_count() > 0).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let lock = rig.hold_the_file();
        rig.held.as_ref().unwrap().is_open.send_replace(true);
        until("the save waits", || rig.save_waits()).await;
        let (later, ()) = tokio::join!(rig.token(), async {
            tokio::time::sleep(ATTEMPT / 2).await;
            drop(lock);
        });
        later
    };
    let (rejected, _, later) = tokio::join!(rejected, ahead, later);

    // Assert
    assert_eq!(rejected.ok().as_deref(), Some(MINTED));
    assert_eq!(later.ok().as_deref(), Some(MINTED));
    assert_eq!(rig.flow.post_count(), 1);
}

impl Rig {
    /// A login whose token was rejected and could not be renewed then, served
    /// the next request if `has_served_since`, and is due for renewal by now.
    async fn rejected_once(has_served_since: bool) -> Self {
        let failing = ScriptedRefresh::TokenEndpoint(503);
        let rig = Self::new(login(STORED, 3600), failing).await;
        rig.rejections(1).await;
        if has_served_since {
            per_request(async {
                rig.store.get(&anthropic_ref()).await.unwrap();
                mark_token_served(SEAT);
            })
            .await;
        }
        let due = login(STORED, MINUTES_LEFT);
        rig.elsewhere.write_record(SEAT, due).await.unwrap();
        rig.store.reload_from_disk().await.unwrap();
        rig.store.set_cooldown_clock_for_tests(START + 60);
        rig.flow.set_script(ScriptedRefresh::Mint(MINTED.into()));
        rig
    }
}

#[tokio::test]
async fn requests_go_out_with_a_token_that_served_after_its_rejection_while_the_new_one_waits() {
    for (has_served_since, expected) in [(true, Some(STORED)), (false, None)] {
        // Arrange
        let case = format!("served since: {has_served_since}");
        let rig = Rig::rejected_once(has_served_since).await;
        let lock = rig.hold_the_file();

        // Act
        let requests = futures_join((0..8).map(|_| async {
            let answer = tokio::time::timeout(TOO_LONG, rig.token()).await;
            answer.ok().map(Result::unwrap)
        }))
        .await;
        drop(lock);
        until("the new token is saved", || !rig.save_waits()).await;

        // Assert
        assert_eq!(requests, vec![expected.map(String::from); 8], "{case}");
        assert_eq!(rig.token().await.ok().as_deref(), Some(MINTED), "{case}");
        assert_eq!(rig.flow.post_count(), 2, "{case}");
    }
}

#[tokio::test]
async fn a_failed_save_says_a_token_is_still_used_when_it_served_after_its_rejection() {
    for (has_served_since, text) in [(true, NOT_SAVED_BUT_USED), (false, NOT_SAVED)] {
        // Arrange
        let rig = Rig::rejected_once(has_served_since).await;
        rig.break_saves();

        // Act
        let (token, events) = with_capture(rig.token()).await;

        // Assert
        let case = format!("served since: {has_served_since}");
        assert_eq!(token.ok().as_deref(), Some(STORED), "{case}");
        let warnings: Vec<_> = events
            .iter()
            .filter(|event| event.level <= tracing::Level::WARN)
            .map(|event| event.message.as_str())
            .collect();
        assert_eq!(warnings, [text], "{case}");
    }
}

/// The save has ended and the cache holds the new login, but the task that
/// renewed it still holds the refresh lock and the note of the waiting save.
/// Whoever looks then gets the login, and a due one is used as any other.
#[tokio::test]
async fn a_caller_that_meets_the_end_of_a_save_takes_the_login_it_stored() {
    for was_rejected in [false, true] {
        for is_overdue in [false, true] {
            for (left, checked) in [
                (3600, RefreshOutcome::Refreshed),
                (
                    MINUTES_LEFT,
                    RefreshOutcome::Transient {
                        access_expired: false,
                    },
                ),
            ] {
                // Arrange
                let rig = Rig::new(login(STORED, 0), ScriptedRefresh::Transient).await;
                let (_, spent) = rig.store.read_login(SEAT).await.unwrap();
                let turn = rig.store.lock_refresh(SEAT).await;
                let refresh = rig.store.refresh_of(SEAT);

                // Act: both callers read the old login and wait, then the save ends.
                let callers =
                    async { tokio::join!(rig.store.refresh_if_due(SEAT, None), rig.token()) };
                let ((check, token), waiting) = tokio::join!(
                    biased;
                    async {
                        let limit = tokio::time::timeout(Duration::from_secs(20), callers);
                        limit.await.expect("nobody waits for the lock")
                    },
                    async {
                        {
                            let mut cache = rig.store.inner.file.write().await;
                            rig.store.cache_login(&mut cache, SEAT, login(MINTED, left));
                        }
                        if was_rejected {
                            spent.note_rejection();
                        }
                        let waiting = super::SaveWait::new(refresh, &spent);
                        waiting.on_locked()();
                        if is_overdue {
                            waiting.note_overdue();
                        }
                        waiting
                    },
                );

                // Assert
                let case = format!("overdue: {is_overdue}, {left} s left");
                assert_eq!(check, checked, "{case}");
                assert_eq!(token.ok().as_deref(), Some(MINTED), "{case}");
                assert_eq!(rig.flow.post_count(), 0, "{case}");
                drop((waiting, turn));
            }
        }
    }
}

/// A call that has no answer yet is waited for, whatever the stored token has
/// left.
#[tokio::test]
async fn a_request_waits_for_a_token_call_that_is_running() {
    // Arrange
    let mints = ScriptedRefresh::Mint(MINTED.into());
    let rig = Rig::held(login(STORED, MINUTES_LEFT), mints).await;

    // Act
    let answers = rig
        .requests_around(2, tokio::time::sleep(Duration::from_millis(100)))
        .await;

    // Assert
    for answer in answers {
        assert_eq!(answer.unwrap().token, MINTED);
    }
}

/// A caller that waits this long waits for the holder of the file.
const TOO_LONG: Duration = ATTEMPT.saturating_mul(5);

/// Who renews a login with no request behind it.
#[derive(Clone, Copy, Debug)]
enum Unattended {
    BackgroundCheck,
    BuildProbe,
}

impl Rig {
    /// What `caller` comes to, `true` when it finds the login usable, and how
    /// long it took.
    async fn unattended(&self, caller: Unattended) -> (bool, Duration) {
        let asked = Instant::now();
        let is_usable = match caller {
            Unattended::BackgroundCheck => {
                let check = self.store.refresh_if_due(SEAT, None);
                let outcome = tokio::time::timeout(TOO_LONG, check).await;
                let outcome = outcome.expect("the check goes on");
                let access_expired = false;
                assert!(
                    [
                        RefreshOutcome::Refreshed,
                        RefreshOutcome::Transient { access_expired }
                    ]
                    .contains(&outcome),
                    "a waiting token leaves no login expired: {outcome:?}"
                );
                outcome == RefreshOutcome::Refreshed
            }
            Unattended::BuildProbe => {
                let login = anthropic_ref();
                let probe = self.store.probe_credential(&login);
                let probed = tokio::time::timeout(TOO_LONG, probe).await;
                probed.expect("the build goes on").is_ok()
            }
        };
        (is_usable, asked.elapsed())
    }

    /// A request whose token is rejected, and is then found to have `left`
    /// seconds to go. `hold` runs before it asks for the renewal.
    async fn rejected_request(&self, left: u64, hold: impl FnOnce()) {
        per_request(async {
            self.store.get(&anthropic_ref()).await.unwrap();
            let same_token = login(STORED, left);
            self.elsewhere.write_record(SEAT, same_token).await.unwrap();
            self.store.reload_from_disk().await.unwrap();
            hold();
            let _ = self.store.on_auth_failure(&anthropic_ref()).await;
        })
        .await;
    }
}

/// The background check and a router build have other logins to look at. They
/// do not wait while the stored token can be sent, and for one attempt
/// otherwise, whether they renew the login themselves or queue behind the
/// renewal of a rejected token. When they come again they do not wait at all.
#[tokio::test]
async fn a_caller_without_a_request_waits_for_one_attempt_at_most() {
    for caller in [Unattended::BackgroundCheck, Unattended::BuildProbe] {
        for is_rejected in [false, true] {
            for (left, waits) in [(MINUTES_LEFT, false), (TOO_LITTLE, true), (0, true)] {
                // Arrange
                let case = format!("{caller:?}, rejected: {is_rejected}, {left} s left");
                let stored = login(STORED, if is_rejected { 3600 } else { left });
                let rig = Rig::new(stored, ScriptedRefresh::Mint(MINTED.into())).await;
                rig.store.set_lock_wait_for_tests(ATTEMPT);
                let lock = std::sync::Mutex::new(None);
                let hold = || {
                    *lock.lock().unwrap() = Some(rig.hold_the_file());
                };
                let rejected = async {
                    if is_rejected {
                        rig.rejected_request(left, hold).await;
                    } else {
                        hold();
                    }
                };

                // Act
                let ((), (first, second)) = tokio::join!(rejected, async {
                    until("the file is held and the token call made", || {
                        lock.lock().unwrap().is_some()
                            && (!is_rejected || rig.flow.post_count() > 0)
                    })
                    .await;
                    let first = rig.unattended(caller).await;
                    let second = rig.unattended(caller).await;
                    tokio::time::sleep(ATTEMPT * 2).await;
                    *lock.lock().unwrap() = None;
                    (first, second)
                });
                let saved = async {
                    while rig.unattended(Unattended::BuildProbe).await.0
                        && rig.token().await.ok().as_deref() != Some(MINTED)
                    {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                };
                tokio::time::timeout(ATTEMPT * 10, saved)
                    .await
                    .expect(&case);

                // Assert
                let is_usable = !waits && matches!(caller, Unattended::BuildProbe);
                assert_eq!((first.0, second.0), (is_usable, is_usable), "{case}");
                if waits {
                    let one_attempt = ATTEMPT / 2..ATTEMPT + AT_ONCE;
                    assert!(one_attempt.contains(&first.1), "{case}: {:?}", first.1);
                } else {
                    assert!(first.1 < AT_ONCE, "{case}: {:?}", first.1);
                }
                assert!(second.1 < AT_ONCE, "{case}: again {:?}", second.1);
                assert_eq!(rig.token().await.ok().as_deref(), Some(MINTED), "{case}");
                assert_eq!(rig.flow.post_count(), 1, "{case}");
            }
        }
    }
}

/// A file that is locked for a moment keeps no login out.
#[tokio::test]
async fn a_caller_without_a_request_finds_the_login_renewed_when_the_file_is_free_in_time() {
    for caller in [Unattended::BackgroundCheck, Unattended::BuildProbe] {
        // Arrange
        let mints = ScriptedRefresh::Mint(MINTED.into());
        let rig = Rig::new(login(STORED, 0), mints).await;
        rig.store.set_lock_wait_for_tests(ATTEMPT * 5);
        let lock = rig.hold_the_file();

        // Act
        let ((is_usable, _), ()) = tokio::join!(rig.unattended(caller), async {
            tokio::time::sleep(ATTEMPT / 4).await;
            drop(lock);
        });

        // Assert
        assert!(is_usable, "{caller:?}");
        assert_eq!(rig.token().await.ok().as_deref(), Some(MINTED));
        assert_eq!(rig.flow.post_count(), 1);
    }
}

#[path = "renewal_failure_tests.rs"]
mod renewal_failure_tests;
