//! What a stop waits for and what it holds back.

use std::sync::Barrier;
use std::time::Duration;

use routectl_testkit::with_capture;

use super::*;
use crate::oauth::store::scripted::{ScriptedRefresh, ScriptedRefreshFlow, TokenEndpoint};
use crate::oauth::store::test_support::*;
use crate::oauth::store::{RefreshOutcome, SeatCooldown};
use crate::oauth::token_scope::per_request;
use crate::oauth::unix_now;
use crate::{CredentialProbeFailure, SecretStore as _};

const SEAT: &str = "anthropic";
const CALL: Duration = Duration::from_secs(8);
/// Due for renewal, and still good for a request.
const DUE: u64 = 100;
const EXPIRED: u64 = 0;

/// Answers after [`CALL`], or panics then.
#[derive(Debug)]
struct Endpoint {
    panics: bool,
}

#[async_trait::async_trait]
impl TokenEndpoint for Endpoint {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        tokio::time::sleep(CALL).await;
        assert!(!self.panics, "scripted panic");
        ScriptedRefresh::Mint("minted".into())
    }
}

struct Rig {
    store: OAuthStore,
    flow: Arc<ScriptedRefreshFlow>,
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new(left: u64, panics: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let record = seat_rec("stored", "rt-0", unix_now() + left);
        let elsewhere = OAuthStore::open(&path).await.unwrap();
        elsewhere.write_record(SEAT, record).await.unwrap();
        let endpoint = Arc::new(Endpoint { panics });
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint));
        let store = open_with_flow(&path, flow.clone()).await;
        Self {
            store,
            flow,
            path,
            _dir: dir,
        }
    }

    async fn request(&self) -> Option<String> {
        per_request(self.store.get(&anthropic_ref())).await.ok()
    }

    /// The background check.
    async fn check(&self) -> RefreshOutcome {
        self.store.refresh_if_due(SEAT, None).await
    }

    /// How long a stop waits from now.
    async fn stop_waits(&self) -> Duration {
        let started = tokio::time::Instant::now();
        self.store.renewals_ended().await;
        started.elapsed()
    }

    async fn until_called(&self, calls: u32) {
        while self.flow.post_count() < calls {
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_waits_for_the_call_that_began_before_it_and_the_check_starts_none_after() {
    for (stops_first, outcome, calls, waits) in [
        (false, RefreshOutcome::Refreshed, 1, CALL),
        (true, RefreshOutcome::HeldBack, 0, Duration::ZERO),
    ] {
        // Arrange
        let rig = Rig::new(DUE, false).await;
        if stops_first {
            rig.store.begin_stop();
        }

        // Act
        let stop = async {
            rig.until_called(calls).await;
            rig.store.begin_stop();
            rig.stop_waits().await
        };
        let (checked, waited) = tokio::join!(rig.check(), stop);

        // Assert
        assert_eq!(checked, outcome, "stops first: {stops_first}");
        assert_eq!(rig.flow.post_count(), calls, "stops first: {stops_first}");
        assert_eq!(waited, waits, "stops first: {stops_first}");
    }
}

/// Whoever begins and whoever stops at the same moment agree on who was first:
/// a renewal that begins is one the stop sees.
#[test]
fn a_renewal_that_begins_beside_the_stop_is_seen_by_it() {
    for round in 0..5_000 {
        let under_way = UnderWay::default();
        let (start, looked) = (Barrier::new(2), Barrier::new(2));
        let (has_begun, is_seen) = std::thread::scope(|scope| {
            let check = scope.spawn(|| {
                start.wait();
                let running = under_way.begin(SEAT, false);
                looked.wait();
                running.is_some()
            });
            start.wait();
            under_way.0.send_modify(|state| state.is_stopping = true);
            let is_seen = !under_way.0.borrow().seats.is_empty();
            looked.wait();
            (check.join().unwrap(), is_seen)
        });
        assert_eq!(has_begun, is_seen, "round {round}");
    }
}

/// The check waits for its turn when the stop begins. That is no renewal under
/// way, and it starts none when the turn comes. A pause that runs meanwhile
/// does not count it.
#[tokio::test(start_paused = true)]
async fn a_check_held_back_by_the_stop_leaves_no_trace_of_a_failure() {
    for (left, is_paused) in [(DUE, false), (EXPIRED, false), (DUE, true)] {
        // Arrange
        let case = format!("{left} s left, paused: {is_paused}");
        let rig = Rig::new(left, false).await;
        if is_paused {
            let pause = SeatCooldown {
                next_allowed_unix: u64::MAX,
                ..SeatCooldown::default()
            };
            let pauses = &rig.store.inner.refresh_cooldowns;
            pauses.lock().unwrap().insert(SEAT.into(), pause);
        }
        let before = std::fs::read(&rig.path).unwrap();
        let turn = rig.store.refresh_of(SEAT).lock.clone().lock_owned().await;

        // Act
        let stop = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            rig.store.begin_stop();
            let waited = rig.stop_waits().await;
            drop(turn);
            waited
        };
        let both = Box::pin(async { tokio::join!(rig.check(), stop) });
        let ((checked, waited), events) = with_capture(both).await;

        // Assert
        assert_eq!(checked, RefreshOutcome::HeldBack, "{case}");
        assert_eq!(waited, Duration::ZERO, "{case}");
        assert_eq!(rig.flow.post_count(), 0, "{case}");
        assert!(rig.store.renewal_failures().is_empty(), "{case}");
        let pauses = rig.store.inner.refresh_cooldowns.lock().unwrap();
        assert_eq!(pauses.contains_key(SEAT), is_paused, "{case}");
        let counted: u64 = pauses.values().map(|pause| pause.suppressed).sum();
        assert_eq!(counted, 0, "{case}");
        assert_eq!(std::fs::read(&rig.path).unwrap(), before, "{case}");
        let warnings = events.iter().filter(|e| e.level <= tracing::Level::WARN);
        assert_eq!(warnings.count(), 0, "{case}: {events:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_still_starts_a_renewal_during_the_stop_which_waits_for_it() {
    let rig = Rig::new(EXPIRED, false).await;
    rig.store.begin_stop();
    assert_eq!(rig.check().await, RefreshOutcome::HeldBack, "premise");

    let (token, waited) = tokio::join!(rig.request(), async {
        rig.until_called(1).await;
        assert_eq!(rig.store.renewals_under_way(), [SEAT]);
        rig.stop_waits().await
    });

    assert_eq!(token.as_deref(), Some("minted"));
    assert_eq!(rig.flow.post_count(), 1);
    assert_eq!(waited, CALL);
}

/// What a router that is built now is told about the login. Without a stop the
/// renewal that fails says it; a stop adds nothing and takes nothing away.
#[tokio::test(start_paused = true)]
async fn a_login_whose_renewal_is_held_back_counts_as_it_did_before() {
    let unusable = Err(CredentialProbeFailure::Unreadable);
    for (stops, has_failed, is_damaged, expected, calls) in [
        (false, false, false, unusable, 1),
        (true, false, false, Ok(()), 0),
        (true, true, false, unusable, 1),
        (true, false, true, unusable, 0),
    ] {
        // Arrange
        let case = format!("stops: {stops}, failed: {has_failed}, damaged: {is_damaged}");
        let rig = Rig::new(EXPIRED, true).await;
        let fails = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Transient));
        if is_damaged {
            write_creds_0600(&rig.path, b"{");
        }
        let store =
            OAuthStore::open_or_degraded_with_scripted_refresh_for_tests(&rig.path, fails.clone())
                .await
                .unwrap();
        if has_failed {
            assert!(store.probe_credential(&anthropic_ref()).await.is_err());
        }
        if stops {
            store.begin_stop();
        }

        // Act
        let probed = store.probe_credential(&anthropic_ref()).await;

        // Assert
        assert_eq!(probed, expected, "{case}");
        assert_eq!(fails.post_count(), calls, "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_renewal_that_panics_is_not_waited_for_any_more() {
    let rig = Rig::new(EXPIRED, true).await;

    let (token, waited) = tokio::join!(rig.request(), async {
        rig.until_called(1).await;
        rig.stop_waits().await
    });

    assert_eq!(token, None);
    assert_eq!(waited, CALL);
    assert!(rig.store.renewals_under_way().is_empty());
}
