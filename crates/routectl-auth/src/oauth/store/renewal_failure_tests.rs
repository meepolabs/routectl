//! What the store says about a login whose renewal fails: since when and why,
//! and when it says nothing any more.

use super::*;
use crate::RenewalFailureReason::{
    self, CredentialsDamaged, CredentialsLocked, Network, NotSaved, Refused, TokenEndpoint,
};
use crate::oauth::token_scope::{mark_probe, mark_token_served};

fn now_ms() -> i64 {
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(since_epoch.as_millis()).unwrap()
}

impl Rig {
    fn failure(&self) -> Option<RenewalFailureReason> {
        self.store
            .renewal_failures()
            .get(SEAT)
            .map(|failure| failure.reason)
    }

    fn since_ms(&self) -> Option<i64> {
        self.store
            .renewal_failures()
            .get(SEAT)
            .map(|failure| failure.since_ms)
    }

    async fn failing(left: u64) -> Self {
        let rig = Self::new(login(STORED, left), ScriptedRefresh::Transient).await;
        let _ = rig.token().await;
        assert_eq!(rig.failure(), Some(Network), "premise: the renewal fails");
        rig
    }

    /// Store `record` as another process does, and see the file change.
    async fn store_elsewhere(&self, record: TokenRecord) {
        self.elsewhere.write_record(SEAT, record).await.unwrap();
        self.store.reload_from_disk().await.unwrap();
    }

    /// A request whose token is rejected, and which asks for a new one.
    async fn rejected(&self) {
        per_request(async {
            self.store.get(&anthropic_ref()).await.unwrap();
            let _ = self.store.on_auth_failure(&anthropic_ref()).await;
        })
        .await;
    }

    /// Wait until token call number `call` has begun.
    async fn until_token_call(&self, call: u32) {
        let begun = async {
            while self.flow.post_count() < call {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let begun = tokio::time::timeout(Duration::from_secs(20), begun).await;
        begun.unwrap_or_else(|_| panic!("token call {call} did not begin"));
    }

    async fn served(&self) {
        per_request(async {
            self.store.get(&anthropic_ref()).await.unwrap();
            mark_token_served(SEAT);
        })
        .await;
    }
}

#[tokio::test]
async fn a_failed_call_is_known_at_once_with_its_reason() {
    let status = ScriptedRefresh::TokenEndpoint;
    let rows = [
        ("no connection", ScriptedRefresh::Transient, Network),
        ("503", status(503), TokenEndpoint),
        ("400, no refusal", status(400), TokenEndpoint),
        ("no token", ScriptedRefresh::NoToken, TokenEndpoint),
        ("refused", ScriptedRefresh::RefreshExpired, Refused),
    ];
    for (name, script, reason) in rows {
        for left in [MINUTES_LEFT, 0] {
            for is_request in [true, false] {
                // Arrange
                let case = format!("{name}, {left} s left, request: {is_request}");
                let rig = Rig::new(login(STORED, left), script.clone()).await;
                let before = now_ms();
                assert_eq!(rig.failure(), None, "{case}: premise");

                // Act
                if is_request {
                    let _ = rig.token().await;
                } else {
                    let _ = rig.store.refresh_if_due(SEAT, None).await;
                }

                // Assert
                assert_eq!(rig.failure(), Some(reason), "{case}");
                let since = rig.since_ms().unwrap();
                assert!((before..=now_ms()).contains(&since), "{case}");
            }
        }
    }
}

#[tokio::test]
async fn every_login_provider_is_covered_each_login_for_itself() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Transient));
    let store = open_with_flow(&path, flow.clone()).await;
    let providers = ["anthropic", "codex", "xai", "antigravity"];
    for provider in providers {
        let record = login(provider, MINUTES_LEFT);
        store.write_record(provider, record).await.unwrap();
    }
    let healthy = login("healthy", 3600);
    store.write_record("xai#work", healthy).await.unwrap();
    let mut failing = Vec::new();

    // Act
    for provider in providers {
        per_request(store.get(&oauth_ref(provider))).await.unwrap();
        failing.push(store.renewal_failures().into_keys().collect::<Vec<_>>());
    }
    flow.set_script(ScriptedRefresh::Mint(MINTED.into()));
    store.force_refresh("codex", None).await.unwrap();

    // Assert
    assert_eq!(
        failing,
        [
            vec!["anthropic"],
            vec!["anthropic", "codex"],
            vec!["anthropic", "codex", "xai"],
            vec!["anthropic", "antigravity", "codex", "xai"],
        ]
    );
    let left: Vec<_> = store.renewal_failures().into_keys().collect();
    assert_eq!(left, ["anthropic", "antigravity", "xai"]);
}

#[tokio::test]
async fn a_run_of_failures_dates_from_its_first_and_names_its_latest_reason() {
    // Arrange
    let rig = Rig::failing(MINUTES_LEFT).await;
    let first = rig.since_ms();
    tokio::time::sleep(Duration::from_millis(5)).await;

    // Act: during the pause, then a second failure, then a cure and a new run.
    let _ = rig.token().await;
    let paused = (rig.since_ms(), rig.failure());
    rig.flow.set_script(ScriptedRefresh::TokenEndpoint(503));
    rig.store.set_cooldown_clock_for_tests(START + 60);
    let _ = rig.token().await;
    let second = (rig.since_ms(), rig.failure());
    rig.store_elsewhere(login(NEW_LOGIN, MINUTES_LEFT)).await;
    let _ = rig.token().await;
    let new_run = rig.since_ms();

    // Assert
    assert_eq!(rig.flow.post_count(), 3, "premise");
    assert_eq!(paused, (first, Some(Network)));
    assert_eq!(second, (first, Some(TokenEndpoint)));
    assert!(new_run > first);
}

/// What ends a run of failures, or does not.
#[derive(Clone, Copy, Debug)]
enum Event {
    Renewed,
    /// The endpoint names the same access token again.
    RenewedWithTheSameToken,
    NewLoginHere,
    NewLoginElsewhere,
    LogoutHere,
    LogoutElsewhere,
    AnotherRefreshToken,
    /// Another client renewed the login and got the same access token.
    LaterExpiry,
    ReloadOfTheSameFile,
    AnotherLoginStored,
    ProjectIdStored,
    Served,
}

#[tokio::test]
async fn a_failure_is_known_until_the_login_is_renewed_replaced_or_removed() {
    let rows = [
        (Event::Renewed, None),
        (Event::RenewedWithTheSameToken, None),
        (Event::NewLoginHere, None),
        (Event::NewLoginElsewhere, None),
        (Event::LogoutHere, None),
        (Event::LogoutElsewhere, None),
        (Event::AnotherRefreshToken, None),
        (Event::LaterExpiry, None),
        (Event::ReloadOfTheSameFile, Some(Network)),
        (Event::AnotherLoginStored, Some(Network)),
        (Event::ProjectIdStored, Some(Network)),
        (Event::Served, Some(Network)),
    ];
    for (event, expected) in rows {
        // Arrange
        let rig = Rig::failing(MINUTES_LEFT).await;
        rig.store.set_cooldown_clock_for_tests(START + 60);

        // Act
        match event {
            Event::Renewed => {
                rig.flow.set_script(ScriptedRefresh::Mint(MINTED.into()));
                rig.token().await.unwrap();
            }
            Event::RenewedWithTheSameToken => {
                rig.flow.set_script(ScriptedRefresh::MintPair {
                    access: STORED.into(),
                    refresh: format!("rt of {STORED}"),
                    expires_in: Some(3600),
                });
                rig.token().await.unwrap();
            }
            Event::NewLoginHere => rig.apply(Change::LoginHere).await,
            Event::NewLoginElsewhere => rig.store_elsewhere(login(NEW_LOGIN, 3600)).await,
            Event::LogoutHere => rig.apply(Change::LogoutHere).await,
            Event::LogoutElsewhere => rig.apply(Change::LogoutElsewhere).await,
            Event::AnotherRefreshToken => {
                let refresh_token = login(NEW_LOGIN, 0).refresh_token;
                let same_access = login(STORED, MINUTES_LEFT);
                rig.store_elsewhere(TokenRecord {
                    refresh_token,
                    ..same_access
                })
                .await;
            }
            Event::LaterExpiry => rig.store_elsewhere(login(STORED, 3600)).await,
            Event::ReloadOfTheSameFile => {
                rig.store.reload_from_disk().await.unwrap();
            }
            Event::AnotherLoginStored => {
                let other = login(NEW_LOGIN, 3600);
                rig.elsewhere.write_record("codex", other).await.unwrap();
                rig.store.reload_from_disk().await.unwrap();
            }
            Event::ProjectIdStored => {
                let stored = rig.store.set_cloud_project_id(SEAT, "project").await;
                stored.unwrap();
            }
            Event::Served => rig.served().await,
        }

        // Assert
        assert_eq!(rig.failure(), expected, "{event:?}");
    }
}

/// The failure of a call is one of the login stored while it ran only when it
/// holds up that login's own renewal.
#[tokio::test]
async fn a_failed_call_is_known_for_a_login_stored_meanwhile_only_when_it_pauses_it() {
    let rows = [
        (Change::LoginHere, None),
        (Change::LoginElsewhere { left: 3600 }, None),
        (
            Change::LoginElsewhere { left: MINUTES_LEFT },
            Some(TokenEndpoint),
        ),
        (Change::LogoutHere, None),
        (Change::LogoutElsewhere, None),
    ];
    for (change, while_failing) in rows {
        for (script, expected) in [
            (ScriptedRefresh::TokenEndpoint(503), while_failing),
            (ScriptedRefresh::RefreshExpired, None),
        ] {
            // Arrange
            let rig = Rig::held(login(STORED, MINUTES_LEFT), script.clone()).await;

            // Act
            rig.requests_around(1, rig.apply(change)).await;

            // Assert
            assert_eq!(rig.failure(), expected, "{script:?}, {change:?}");
            assert_eq!(rig.is_paused(), expected.is_some(), "{change:?}");
        }
    }
}

/// The token was rejected with an hour to go. It is a failing login until an
/// upstream takes that token after all, unless its new token was lost: the
/// refresh token may be spent, which another one ends.
#[tokio::test]
async fn a_failure_after_a_rejection_ends_once_the_token_serves_unless_the_new_one_was_lost() {
    let mints = ScriptedRefresh::Mint(MINTED.into());
    let rows = [
        ("no connection", ScriptedRefresh::Transient, Network, None),
        ("refused", ScriptedRefresh::RefreshExpired, Refused, None),
        ("not saved", mints, NotSaved, Some(NotSaved)),
    ];
    for (name, script, reason, once_served) in rows {
        // Arrange
        let rig = Rig::new(login(STORED, 3600), script).await;
        rig.break_saves();

        // Act
        rig.rejected().await;
        let after_the_failure = rig.failure();
        rig.served().await;
        let served = rig.failure();
        rig.repair_saves();
        let refresh_token = login(NEW_LOGIN, 0).refresh_token;
        let same_access = login(STORED, 3600);
        rig.store_elsewhere(TokenRecord {
            refresh_token,
            ..same_access
        })
        .await;

        // Assert
        assert_eq!(after_the_failure, Some(reason), "{name}");
        assert_eq!(served, once_served, "{name}: it serves");
        assert_eq!(rig.failure(), None, "{name}: another refresh token");
    }
}

/// The new token is lost and the stored one goes on serving, without another
/// call before its last seconds.
#[tokio::test]
async fn a_failed_save_is_known_for_as_long_as_the_stored_token_is_used() {
    // Arrange
    let mints = ScriptedRefresh::Mint(MINTED.into());
    let rig = Rig::new(login(STORED, MINUTES_LEFT), mints).await;
    rig.break_saves();

    // Act
    rig.token().await.unwrap();
    let at_once = (rig.failure(), rig.since_ms());
    rig.repair_saves();
    rig.store.set_cooldown_clock_for_tests(START + 60);
    rig.served().await;
    let _ = rig.store.refresh_if_due(SEAT, None).await;
    let later = (rig.failure(), rig.since_ms());
    let calls = rig.flow.post_count();
    rig.store_elsewhere(login(NEW_LOGIN, 3600)).await;

    // Assert
    assert_eq!(at_once.0, Some(NotSaved));
    assert_eq!(later, at_once);
    assert_eq!(calls, 1);
    assert_eq!(rig.failure(), None);
}

/// A file that cannot be parsed is not cured by making it writable. One that
/// is not read at all, here for its permissions, is told apart from neither a
/// full disk nor a read-only folder.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_save_names_a_damaged_file_apart_from_one_that_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let rows = [
        ("damaged", "not json", 0o600, CredentialsDamaged),
        (
            "another version",
            r#"{"schema_version":99,"providers":{}}"#,
            0o600,
            CredentialsDamaged,
        ),
        ("open to others", "not json", 0o644, NotSaved),
    ];
    for (name, text, mode, reason) in rows {
        // Arrange
        let mints = ScriptedRefresh::Mint(MINTED.into());
        let rig = Rig::new(login(STORED, MINUTES_LEFT), mints).await;
        std::fs::write(&rig.path, text).unwrap();
        std::fs::set_permissions(&rig.path, std::fs::Permissions::from_mode(mode)).unwrap();

        // Act
        let sent = rig.token().await;

        // Assert
        assert_eq!(sent.ok().as_deref(), Some(STORED), "{name}");
        assert_eq!(rig.failure(), Some(reason), "{name}");
    }
}

/// How the wait for the file ends.
#[derive(Clone, Copy, Debug)]
enum WaitEnd {
    Saved,
    CannotBeSaved,
    LoggedOutElsewhere,
}

#[tokio::test]
async fn a_save_that_waits_for_the_file_is_known_once_overdue_and_while_it_waits() {
    let rows = [
        (WaitEnd::Saved, None),
        (WaitEnd::CannotBeSaved, Some(CredentialsDamaged)),
        (WaitEnd::LoggedOutElsewhere, None),
    ];
    for (end, expected) in rows {
        for is_rejected in [false, true] {
            // Arrange
            let case = format!("{end:?}, rejected: {is_rejected}");
            let left = if is_rejected { 3600 } else { MINUTES_LEFT };
            let mints = ScriptedRefresh::Mint(MINTED.into());
            let rig = Rig::new(login(STORED, left), mints).await;
            rig.store.set_lock_wait_for_tests(ATTEMPT);
            let lock = rig.hold_the_file();
            let started = now_ms();
            let ask = async {
                if is_rejected {
                    rig.rejected().await;
                } else {
                    let _ = rig.store.refresh_if_due(SEAT, None).await;
                }
            };

            // Act
            let ((), (in_time, overdue, since)) = tokio::join!(ask, async {
                rig.until_token_call(1).await;
                tokio::time::sleep(ATTEMPT / 4).await;
                let in_time = rig.failure();
                tokio::time::sleep(ATTEMPT).await;
                let (overdue, since) = {
                    let _cache = rig.store.inner.file.write().await;
                    (rig.failure(), rig.since_ms())
                };
                match end {
                    WaitEnd::Saved => {}
                    WaitEnd::CannotBeSaved => {
                        std::fs::write(&rig.path, "not json").unwrap();
                    }
                    WaitEnd::LoggedOutElsewhere => {
                        let empty = r#"{"schema_version":1,"providers":{}}"#;
                        std::fs::write(&rig.path, empty).unwrap();
                    }
                }
                drop(lock);
                (in_time, overdue, since)
            });
            let _done = rig.store.lock_refresh(SEAT).await;

            // Assert
            assert_eq!(in_time, None, "{case}: a short wait is no failure");
            assert_eq!(overdue, Some(CredentialsLocked), "{case}");
            let first_attempt = started..started + ATTEMPT.as_millis() as i64;
            assert!(
                since.is_some_and(|since| first_attempt.contains(&since)),
                "{case}: since the wait began"
            );
            assert_eq!(rig.failure(), expected, "{case}: afterwards");
            let since_afterwards = expected.and(since);
            assert_eq!(rig.since_ms(), since_afterwards, "{case}: one run");
        }
    }
}

/// A token that served has ended the run of failures before it. Rejected
/// again, it is failing again at once: during the pause for the reason that
/// started it, and with a call of its own from that call on.
#[tokio::test]
async fn a_token_rejected_again_after_it_served_starts_a_new_run() {
    // Arrange
    let rig = Rig::held(login(STORED, 3600), ScriptedRefresh::Transient).await;
    let open = &rig.held.as_ref().unwrap().is_open;
    open.send_replace(true);
    rig.rejected().await;
    let first = rig.since_ms();
    rig.served().await;
    tokio::time::sleep(Duration::from_millis(5)).await;

    // Act
    rig.rejected().await;
    let during_the_pause = rig.failure();
    rig.served().await;
    rig.store.set_cooldown_clock_for_tests(START + 60);
    open.send_replace(false);
    let ((), during_the_call) = tokio::join!(rig.rejected(), async {
        rig.until_token_call(2).await;
        let failure = rig.failure();
        open.send_replace(true);
        failure
    });

    // Assert
    assert_eq!(during_the_pause, Some(Network));
    assert_eq!(during_the_call, None);
    assert_eq!(rig.failure(), Some(Network));
    assert!(rig.since_ms() > first);
}

/// Only a login that is due or rejected is failing: a renewal nobody needed,
/// or one that failed before the token served, is none, also once the token
/// is due and nobody has tried yet.
#[tokio::test]
async fn a_healthy_login_has_no_failure_and_an_old_one_does_not_return() {
    for is_rejected in [true, false] {
        // Arrange
        let rig = Rig::new(login(STORED, 301), ScriptedRefresh::Transient).await;
        if is_rejected {
            rig.rejected().await;
            rig.served().await;
        } else {
            assert!(rig.store.force_refresh(SEAT, None).await.is_err());
        }
        assert_eq!(rig.flow.post_count(), 1, "premise: a renewal failed");
        let while_healthy = rig.failure();

        // Act
        rig.store.inner.file.write().await.age_for_tests(SEAT, 60);
        let once_due = rig.failure();
        let before = now_ms();
        rig.store.set_cooldown_clock_for_tests(START + 60);
        let _ = rig.token().await;

        // Assert
        assert_eq!(while_healthy, None, "rejected: {is_rejected}");
        assert_eq!(once_due, None, "rejected: {is_rejected}");
        assert_eq!(rig.failure(), Some(Network), "rejected: {is_rejected}");
        assert!(rig.since_ms() >= Some(before), "a run of its own");
    }
}

/// The endpoint answers with the pair it was asked with, issued in the same
/// second: nothing in the record changes, and the login is renewed.
#[tokio::test]
async fn a_renewal_that_changes_nothing_ends_the_failure() {
    // Arrange
    let same_pair = ScriptedRefresh::MintPair {
        access: STORED.into(),
        refresh: "rt-synthetic".into(),
        expires_in: Some(3600),
    };
    let stored = same_pair.to_result().unwrap();
    let rig = Rig::new(stored, ScriptedRefresh::Transient).await;
    rig.rejected().await;
    let before = rig.failure();
    rig.flow.set_script(same_pair);
    rig.store.set_cooldown_clock_for_tests(START + 60);

    // Act
    rig.rejected().await;

    // Assert
    assert_eq!(before, Some(Network));
    assert_eq!(rig.flow.post_count(), 2, "premise: it was renewed");
    assert_eq!(rig.failure(), None);
}

/// Has no answer for its first call, and holds the later ones until they are
/// let go.
#[derive(Debug)]
struct FailsOnce {
    calls: std::sync::atomic::AtomicU32,
    then: ScriptedRefresh,
    is_open: tokio::sync::watch::Sender<bool>,
}

#[async_trait::async_trait]
impl crate::oauth::store::scripted::TokenEndpoint for FailsOnce {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        let calls = &self.calls;
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            return ScriptedRefresh::Transient;
        }
        let mut is_open = self.is_open.subscribe();
        is_open.wait_for(|is_open| *is_open).await.expect("open");
        self.then.clone()
    }
}

/// The token served after its renewal failed, and is rejected again much
/// later. Whatever the renewal comes to then, the old failure is not shown.
#[tokio::test]
async fn a_failure_from_before_the_token_served_never_shows_at_a_later_rejection() {
    let rows = [
        ("renewed", ScriptedRefresh::Mint(MINTED.into()), None),
        ("refused", ScriptedRefresh::RefreshExpired, Some(Refused)),
    ];
    for (name, then, expected) in rows {
        // Arrange
        let endpoint = Arc::new(FailsOnce {
            calls: std::sync::atomic::AtomicU32::new(0),
            then,
            is_open: tokio::sync::watch::Sender::new(false),
        });
        let flow = ScriptedRefreshFlow::answered_by(endpoint.clone());
        let rig = Rig::over(login(STORED, 3600), flow, None).await;
        rig.rejected().await;
        assert_eq!(rig.failure(), Some(Network), "{name}: premise");
        rig.served().await;
        rig.store.set_cooldown_clock_for_tests(START + 1_800);
        tokio::time::sleep(Duration::from_millis(5)).await;
        let rejected_again = now_ms();

        // Act
        let ((), during_the_call) = tokio::join!(rig.rejected(), async {
            rig.until_token_call(2).await;
            let failure = rig.failure();
            endpoint.is_open.send_replace(true);
            failure
        });

        // Assert
        assert_eq!(during_the_call, None, "{name}: during the call");
        assert_eq!(rig.failure(), expected, "{name}");
        let is_new_run = rig.since_ms().is_none_or(|since| since >= rejected_again);
        assert!(is_new_run, "{name}: since the new failure");
    }
}

impl Rig {
    /// A request that was given the token, was busy during `meanwhile`, and
    /// is then told that the token was rejected.
    async fn rejected_after<T>(
        &self,
        meanwhile: impl Future<Output = T>,
    ) -> (T, routectl_core::Result<routectl_core::AuthRecovery>) {
        per_request(async {
            self.store.get(&anthropic_ref()).await.unwrap();
            let seen = meanwhile.await;
            (seen, self.store.on_auth_failure(&anthropic_ref()).await)
        })
        .await
    }

    /// A request asks for a renewal, stops waiting while the token call runs,
    /// and the call ends without it.
    async fn renewal_nobody_waits_for(&self, is_rejected: bool) {
        let ask = async {
            if is_rejected {
                self.rejected().await;
            } else {
                let _ = self.token().await;
            }
        };
        tokio::select! {
            () = ask => panic!("premise: the call is held"),
            () = self.until_token_call(1) => {}
        }
        let is_open = &self.held.as_ref().expect("a held endpoint").is_open;
        is_open.send_replace(true);
        let _done = self.store.lock_refresh(SEAT).await;
    }
}

#[tokio::test]
async fn a_failure_is_known_although_the_request_that_asked_stopped_waiting() {
    let rows = [
        (ScriptedRefresh::Transient, Network),
        (ScriptedRefresh::RefreshExpired, Refused),
    ];
    for (script, reason) in rows {
        for is_rejected in [false, true] {
            // Arrange
            let left = if is_rejected { 3600 } else { MINUTES_LEFT };
            let rig = Rig::held(login(STORED, left), script.clone()).await;

            // Act
            rig.renewal_nobody_waits_for(is_rejected).await;

            // Assert
            let case = format!("{script:?}, rejected: {is_rejected}");
            assert_eq!(rig.failure(), Some(reason), "{case}");
            assert_eq!(rig.flow.post_count(), 1, "{case}");
        }
    }
}

/// Who takes the refusal without a call of its own.
#[derive(Clone, Copy, Debug)]
enum Taker {
    /// It held the token before the refusal, which another request heard.
    HeldTheToken,
    /// It comes after a refusal nobody heard.
    ComesLater,
    /// As [`Self::ComesLater`], and leaves the refusal to the next one.
    Probe,
}

/// The refusal still answers a request that takes it, so the login is failing
/// again from then on, however healthy it looked in between.
#[tokio::test]
async fn a_refusal_taken_without_a_call_is_a_failure_from_then_on() {
    let rows = [
        (Taker::HeldTheToken, Event::Served),
        (Taker::HeldTheToken, Event::LaterExpiry),
        (Taker::ComesLater, Event::Served),
        (Taker::ComesLater, Event::LaterExpiry),
        (Taker::Probe, Event::Served),
    ];
    for (taker, looks_healthy) in rows {
        // Arrange
        let case = format!("{taker:?}, {looks_healthy:?}");
        let refused = ScriptedRefresh::RefreshExpired;
        let rig = Rig::held(login(STORED, 3600), refused).await;
        let refused_then_healthy = async {
            if matches!(taker, Taker::HeldTheToken) {
                let is_open = &rig.held.as_ref().unwrap().is_open;
                is_open.send_replace(true);
                rig.rejected().await;
            } else {
                rig.renewal_nobody_waits_for(true).await;
            }
            assert_eq!(rig.failure(), Some(Refused), "{case}: premise");
            if matches!(looks_healthy, Event::Served) {
                rig.served().await;
            } else {
                rig.store_elsewhere(login(STORED, 7200)).await;
            }
            assert_eq!(rig.failure(), None, "{case}: premise");
            tokio::time::sleep(Duration::from_millis(5)).await;
            now_ms()
        };

        // Act
        let (healthy_at, taken) = match taker {
            Taker::HeldTheToken => rig.rejected_after(refused_then_healthy).await,
            Taker::ComesLater => {
                let healthy_at = refused_then_healthy.await;
                rig.rejected_after(async { healthy_at }).await
            }
            Taker::Probe => {
                let healthy_at = refused_then_healthy.await;
                let probes = async {
                    mark_probe();
                    healthy_at
                };
                rig.rejected_after(probes).await
            }
        };

        // Assert
        assert!(taken.is_err(), "{case}: {taken:?}");
        assert_eq!(rig.flow.post_count(), 1, "{case}: no call of its own");
        assert_eq!(rig.failure(), Some(Refused), "{case}");
        assert!(rig.since_ms() >= Some(healthy_at), "{case}: a new run");
    }
}

/// A login, a reload and a logout do not wait for the refresh lock, so one can
/// land between the read of a login and the note that its refusal was taken.
#[tokio::test]
async fn a_refusal_noted_after_its_login_was_replaced_is_no_failure() {
    let rows = [
        (None, Some(Refused)),
        (Some(Change::LoginHere), None),
        (Some(Change::LoginElsewhere { left: 3600 }), None),
        (Some(Change::LogoutHere), None),
        (Some(Change::LogoutElsewhere), None),
    ];
    for (change, expected) in rows {
        // Arrange
        let refused = ScriptedRefresh::RefreshExpired;
        let rig = Rig::new(login(STORED, 3600), refused).await;
        rig.rejected().await;
        let turn = rig.store.lock_refresh(SEAT).await;
        let read = rig.store.read_login(SEAT).await.unwrap();
        if let Some(change) = change {
            rig.apply(change).await;
            assert_eq!(rig.failure(), None, "{change:?}: premise");
        }

        // Act
        let _ = rig.store.take_refusal(SEAT, &read).await;
        drop(turn);

        // Assert
        assert_eq!(rig.failure(), expected, "{change:?}");
        if matches!(
            change,
            Some(Change::LoginHere | Change::LoginElsewhere { .. })
        ) {
            tokio::time::sleep(Duration::from_millis(5)).await;
            let rejected_at = now_ms();
            rig.rejected().await;
            assert_eq!(rig.failure(), Some(Refused), "{change:?}: its own failure");
            assert!(rig.since_ms() >= Some(rejected_at), "{change:?}: a new run");
        }
    }
}

/// One of the two tokens changes alone. The login is due, so a failure noted
/// for it would show.
#[tokio::test]
async fn a_refusal_noted_after_one_of_its_tokens_changed_is_no_failure() {
    for (access_of, refresh_of) in [(STORED, NEW_LOGIN), (NEW_LOGIN, STORED)] {
        // Arrange
        let refused = ScriptedRefresh::RefreshExpired;
        let rig = Rig::new(login(STORED, MINUTES_LEFT), refused).await;
        let _ = rig.token().await;
        assert_eq!(rig.failure(), Some(Refused), "premise");
        let read = rig.store.read_login(SEAT).await.unwrap();
        let refresh_token = login(refresh_of, 0).refresh_token;
        let access = login(access_of, MINUTES_LEFT);
        rig.store_elsewhere(TokenRecord {
            refresh_token,
            ..access
        })
        .await;

        // Act
        let _ = rig.store.take_refusal(SEAT, &read).await;

        // Assert
        assert_eq!(rig.failure(), None, "{access_of} beside {refresh_of}");
    }
}

/// Another process stored another access token beside the refresh token that
/// the call spends. The refusal is about that login too, which is due.
#[tokio::test]
async fn a_refusal_is_a_failure_of_a_due_login_that_shares_the_refresh_token() {
    // Arrange
    let refused = ScriptedRefresh::RefreshExpired;
    let rig = Rig::held(login(STORED, MINUTES_LEFT), refused).await;
    let refresh_token = login(STORED, 0).refresh_token;
    let other_access = login(NEW_LOGIN, MINUTES_LEFT);

    // Act
    rig.requests_around(
        1,
        rig.store_elsewhere(TokenRecord {
            refresh_token,
            ..other_access
        }),
    )
    .await;

    // Assert
    assert_eq!(rig.failure(), Some(Refused));
    assert_eq!(rig.flow.post_count(), 1);
}
