//! What a stop waits for and what it holds back.

use std::sync::Barrier;
use std::time::Duration;

use routectl_core::Error;
use routectl_testkit::with_capture;

use super::*;
use crate::oauth::file_io::write_fault::{self, WriteFault};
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

/// Gives its answer after [`CALL`], or panics then without one.
#[derive(Debug)]
struct Endpoint(Option<ScriptedRefresh>);

#[async_trait::async_trait]
impl TokenEndpoint for Endpoint {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        tokio::time::sleep(CALL).await;
        self.0.clone().expect("scripted panic")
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
        let minted = ScriptedRefresh::Mint("minted".into());
        Self::with_endpoint(left, Endpoint((!panics).then_some(minted))).await
    }

    async fn with_endpoint(left: u64, endpoint: Endpoint) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let record = seat_rec("stored", "rt-0", unix_now() + left);
        let elsewhere = OAuthStore::open(&path).await.unwrap();
        elsewhere.write_record(SEAT, record).await.unwrap();
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(Arc::new(endpoint)));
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
        let ended = tokio::time::timeout(CALL * 10, self.store.renewals_ended()).await;
        ended.expect("the renewal ends");
        started.elapsed()
    }

    async fn until_called(&self, calls: u32) {
        for _ in 0..10_000 {
            if self.flow.post_count() >= calls {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("fewer than {calls} token calls");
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
/// a renewal that begins is one the stop sees. The same holds for a request and
/// the moment at which the stop gives it up.
#[test]
fn a_renewal_that_begins_beside_the_stop_is_seen_by_it() {
    type Look = fn(&UnderWay) -> bool;
    let stop: Look = |under_way| {
        under_way.0.send_modify(|state| state.is_stopping = true);
        !under_way.0.borrow().seats.is_empty()
    };
    let give_up: Look = |under_way| !under_way.give_up_requests().is_empty();
    let rounds = (0..5_000).flat_map(|round| [(round, false, stop), (round, true, give_up)]);
    for (round, is_for_request, look) in rounds {
        let under_way = UnderWay::default();
        if is_for_request {
            under_way.0.send_modify(|state| state.is_stopping = true);
        }
        let (start, looked) = (Barrier::new(2), Barrier::new(2));
        let (has_begun, is_seen) = std::thread::scope(|scope| {
            let check = scope.spawn(|| {
                start.wait();
                let running = under_way.begin(SEAT, is_for_request);
                looked.wait();
                running.is_some()
            });
            start.wait();
            let is_seen = look(&under_way);
            looked.wait();
            (check.join().unwrap(), is_seen)
        });
        assert_eq!(has_begun, is_seen, "{round}, request: {is_for_request}");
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
        rig.stop_waits().await
    });

    assert_eq!(token.as_deref(), Some("minted"));
    assert_eq!(rig.flow.post_count(), 1);
    assert_eq!(waited, CALL);
}

/// A request that the stop has given up gets the stored token while that can
/// still be sent, and otherwise an error that may pass. Neither that nor a
/// rejected token leaves a mark on the login.
#[tokio::test(start_paused = true)]
async fn a_request_given_up_by_the_stop_leaves_no_trace_of_a_failure() {
    for (left, is_rejected) in [(DUE, false), (EXPIRED, false), (3600, true)] {
        // Arrange
        let case = format!("{left} s left, rejected: {is_rejected}");
        let rig = Rig::new(left, false).await;
        let before = std::fs::read(&rig.path).unwrap();
        rig.store.begin_stop();
        assert!(rig.store.give_up_requests().is_empty(), "{case}: premise");

        // Act
        let login = anthropic_ref();
        let request = Box::pin(per_request(async {
            let token = rig.store.get(&login).await;
            if is_rejected {
                rig.store.on_auth_failure(&login).await?;
            }
            token
        }));
        let (sent, events) = with_capture(request).await;

        // Assert
        match sent {
            Ok(token) => assert_eq!((left, token.as_str()), (DUE, "stored"), "{case}"),
            Err(Error::StoredLogin(_)) => assert_ne!(left, DUE, "{case}"),
            Err(other) => panic!("{case}: {other:?}"),
        }
        assert_eq!(rig.flow.post_count(), 0, "{case}");
        assert!(rig.store.renewal_failures().is_empty(), "{case}");
        let pauses = rig.store.inner.refresh_cooldowns.lock().unwrap();
        assert!(pauses.is_empty(), "{case}");
        assert_eq!(std::fs::read(&rig.path).unwrap(), before, "{case}");
        let warnings = events.iter().filter(|e| e.level <= tracing::Level::WARN);
        assert_eq!(warnings.count(), 0, "{case}: {events:?}");
    }
}

/// When the probe and the request ask.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
    WithoutAStop,
    DuringTheStop,
    /// The stop has given the open requests up.
    AfterTheDeadline,
}

/// Where the probe finds the login.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Beside {
    Nothing,
    DamagedFile,
    /// An open request is next in turn, so that during a stop the renewal is
    /// the request's.
    Request,
    /// The same, and the new token cannot be saved.
    RequestOnAFullDisk,
}

/// What a router that is built now is told about a login, the token calls of
/// that and of a request, and whether the request gets a token.
type Found = (Result<(), CredentialProbeFailure>, u32, bool);

/// The login has `left` seconds and, if `is_renewable`, a refresh token. Its
/// renewal ended in `before`, if there was one, and would end in `answer` now.
async fn probe_and_request(
    (is_renewable, left): (bool, u64),
    before: Option<&ScriptedRefresh>,
    answer: &ScriptedRefresh,
    beside: Beside,
    asked: Asked,
) -> Found {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let refresh = if is_renewable { "rt-0" } else { "" };
    let record = seat_rec("stored", refresh, unix_now() + left);
    let elsewhere = OAuthStore::open(&path).await.unwrap();
    elsewhere.write_record(SEAT, record).await.unwrap();
    if beside == Beside::DamagedFile {
        write_creds_0600(&path, b"{");
    }
    let flow = Arc::new(ScriptedRefreshFlow::new(answer.clone()));
    let store = OAuthStore::open_or_degraded_with_scripted_refresh_for_tests(&path, flow.clone())
        .await
        .unwrap();
    store.keep_running();
    if let Some(before) = before {
        flow.set_script(before.clone());
        store.refresh_if_due(SEAT, None).await;
        flow.set_script(answer.clone());
        // Past the pause of the failure.
        store.set_cooldown_clock_for_tests(unix_now() + 60);
    }
    let made = flow.post_count();
    if beside == Beside::RequestOnAFullDisk {
        write_fault::set(&path, Some(WriteFault::DiskFull));
    }
    if asked != Asked::WithoutAStop {
        store.begin_stop();
    }
    if asked == Asked::AfterTheDeadline {
        let _ = store.give_up_requests();
    }
    let login = anthropic_ref();
    let (probe, request) = (
        store.probe_credential(&login),
        per_request(store.get(&login)),
    );
    let (probed, sent) = match beside {
        Beside::Nothing | Beside::DamagedFile => (probe.await, request.await),
        Beside::Request | Beside::RequestOnAFullDisk => {
            let turn = store.refresh_of(SEAT).lock.clone().lock_owned().await;
            let release = async { drop(turn) };
            let (probed, sent, ()) = tokio::join!(biased; probe, request, release);
            (probed, sent)
        }
    };
    write_fault::set(&path, None);
    (probed, flow.post_count() - made, sent.is_ok())
}

/// A stop changes what a router build is told only where the call that it holds
/// back is the whole difference, and never adds a token call.
#[tokio::test(start_paused = true)]
async fn a_login_counts_during_a_stop_as_it_did_before() {
    use Beside::{DamagedFile, Nothing, Request, RequestOnAFullDisk};
    const NO: Result<(), CredentialProbeFailure> = Err(CredentialProbeFailure::Unreadable);
    const FAILS: ScriptedRefresh = ScriptedRefresh::Transient;
    const REFUSES: ScriptedRefresh = ScriptedRefresh::RefreshExpired;
    let mints = ScriptedRefresh::Mint("minted".into());
    let same = |found: Found| [found, found];
    let rows = [
        // The renewal that would have failed is not made.
        (
            "held back",
            (true, EXPIRED),
            None,
            &FAILS,
            Nothing,
            [(NO, 1, false), (Ok(()), 1, false)],
        ),
        (
            "failed before",
            (true, EXPIRED),
            Some(&FAILS),
            &FAILS,
            Nothing,
            same((NO, 1, false)),
        ),
        (
            "failed before, token still good",
            (true, DUE),
            Some(&FAILS),
            &FAILS,
            Nothing,
            same((Ok(()), 1, true)),
        ),
        (
            "refused before, token still good",
            (true, DUE),
            Some(&REFUSES),
            &REFUSES,
            Nothing,
            [(NO, 2, false), (NO, 1, false)],
        ),
        // The renewal that would have worked is not made.
        (
            "refused before, endpoint works again",
            (true, DUE),
            Some(&REFUSES),
            &mints,
            Nothing,
            [(Ok(()), 1, true), (NO, 1, true)],
        ),
        (
            "expired, not renewable",
            (false, EXPIRED),
            None,
            &FAILS,
            Nothing,
            same((NO, 1, false)),
        ),
        (
            "too short for a send, not renewable",
            (false, 6),
            None,
            &FAILS,
            Nothing,
            same((NO, 1, false)),
        ),
        (
            "due, not renewable",
            (false, DUE),
            None,
            &FAILS,
            Nothing,
            same((Ok(()), 1, true)),
        ),
        (
            "unreadable",
            (true, EXPIRED),
            None,
            &FAILS,
            DamagedFile,
            same((NO, 0, false)),
        ),
        (
            "renewed by a request",
            (true, EXPIRED),
            None,
            &mints,
            Request,
            same((Ok(()), 1, true)),
        ),
        (
            "renewed and not saved",
            (true, EXPIRED),
            None,
            &mints,
            RequestOnAFullDisk,
            same((Ok(()), 1, true)),
        ),
        (
            "fails for a request",
            (true, EXPIRED),
            None,
            &FAILS,
            Request,
            same((NO, 1, false)),
        ),
        (
            "refused to a request",
            (true, EXPIRED),
            None,
            &REFUSES,
            Request,
            same((NO, 1, false)),
        ),
    ];
    let mut mismatches = Vec::new();
    for (name, login, before, answer, beside, expected) in rows {
        let found = [
            probe_and_request(login, before, answer, beside, Asked::WithoutAStop).await,
            probe_and_request(login, before, answer, beside, Asked::DuringTheStop).await,
        ];
        if found != expected {
            mismatches.push(format!("{name}: {found:?}, expected {expected:?}"));
        }
        if found[1].1 > found[0].1 {
            mismatches.push(format!("{name}: a stop adds a token call: {found:?}"));
        }
        // A probe beside a request is told what that one's renewal brings.
        if matches!(beside, Nothing | DamagedFile) {
            let after = Asked::AfterTheDeadline;
            let late = probe_and_request(login, before, answer, beside, after).await;
            if (late.0, late.1) != (found[1].0, 0) {
                mismatches.push(format!("{name}: after the deadline {late:?}"));
            }
        }
    }
    assert!(mismatches.is_empty(), "\n{}", mismatches.join("\n"));
}

/// What ends a final refusal of the login, noted before the stop.
#[derive(Clone, Copy, Debug)]
enum Ends {
    SignIn,
    AnotherProcess,
    RenewalForARequest,
}

#[tokio::test(start_paused = true)]
async fn a_refusal_that_is_over_does_not_count_during_a_stop() {
    for ends in [Ends::SignIn, Ends::AnotherProcess, Ends::RenewalForARequest] {
        // Arrange
        let rig = Rig::new(DUE, false).await;
        rig.flow.answer_next_with(ScriptedRefresh::RefreshExpired);
        let refused = rig.check().await;
        assert!(matches!(refused, RefreshOutcome::Definitive(_)), "premise");
        rig.store.begin_stop();
        let login = anthropic_ref();
        let probe = || rig.store.probe_credential(&login);
        let unusable = Err(CredentialProbeFailure::Unreadable);
        assert_eq!(probe().await, unusable, "{ends:?}: premise");

        // Act: the new login is due as well.
        let next = seat_rec("another", "rt-1", unix_now() + DUE);
        match ends {
            Ends::SignIn => rig.store.write_record(SEAT, next).await.unwrap(),
            Ends::AnotherProcess => {
                let elsewhere = OAuthStore::open(&rig.path).await.unwrap();
                elsewhere.write_record(SEAT, next).await.unwrap();
                rig.store.reload_from_disk().await.unwrap();
            }
            Ends::RenewalForARequest => {
                assert_eq!(rig.request().await.as_deref(), Some("minted"));
            }
        }
        let calls = rig.flow.post_count();

        // Assert
        assert_eq!(probe().await, Ok(()), "{ends:?}");
        assert_eq!(rig.flow.post_count(), calls, "{ends:?}");
    }
}

/// An upstream rejected a token that is not due, and its renewal was refused.
/// No build renews such a login, so a stop holds nothing back.
#[tokio::test(start_paused = true)]
async fn a_login_refused_while_its_token_is_not_due_counts_alike_with_and_without_a_stop() {
    let mut found = Vec::new();
    for stops in [false, true] {
        let refuses = Endpoint(Some(ScriptedRefresh::RefreshExpired));
        let rig = Rig::with_endpoint(3600, refuses).await;
        let login = anthropic_ref();
        let recovered = per_request(async {
            rig.store.get(&login).await.unwrap();
            rig.store.on_auth_failure(&login).await
        });
        assert!(recovered.await.is_err(), "premise");
        assert_eq!(rig.store.renewal_failures().len(), 1, "premise");
        if stops {
            rig.store.begin_stop();
        }
        let probed = rig.store.probe_credential(&login).await;
        let sent = rig.request().await;
        found.push((probed, sent, rig.flow.post_count()));
    }
    let as_before = (Ok(()), Some("stored".to_string()), 1);
    assert_eq!(found, [as_before.clone(), as_before]);
}

/// Another token comes in between the two looks of a probe, and it cannot be
/// renewed: only the token itself says that the login is usable.
#[tokio::test(start_paused = true)]
async fn a_token_that_comes_in_while_a_probe_is_held_back_counts() {
    // Arrange
    let rig = Rig::new(EXPIRED, false).await;
    rig.store.begin_stop();
    let turn = rig.store.refresh_of(SEAT).lock.clone().lock_owned().await;

    // Act: the probe reads the login in its turn and after the renewal was
    // held back. A writer waits behind each read, the last ahead of the
    // second look.
    let login = anthropic_ref();
    let replace = async {
        let mut cache = rig.store.inner.file.clone().write_owned().await;
        drop(turn);
        for _ in 0..2 {
            tokio::task::yield_now().await;
            let mut next = Box::pin(rig.store.inner.file.clone().write_owned());
            let queued = tokio::time::timeout(Duration::ZERO, &mut next).await;
            assert!(queued.is_err(), "premise: it waits");
            drop(cache);
            cache = next.await;
        }
        let good = seat_rec("another", "", unix_now() + 3600);
        rig.store.adopt(&mut cache, SEAT, good, false);
    };
    let (probed, ()) = tokio::join!(biased; rig.store.probe_credential(&login), replace);

    // Assert
    assert_eq!(probed, Ok(()));
    assert_eq!(rig.flow.post_count(), 0);
}

/// The client of the refused call left, so nobody has heard of the refusal. The
/// probe hears it, and the next request asks for itself, with and without a
/// stop, also while the token would still be good for a request.
#[tokio::test(start_paused = true)]
async fn a_refusal_nobody_heard_is_taken_once_by_a_probe_during_a_stop_too() {
    for left in [EXPIRED, DUE] {
        for stops in [false, true] {
            // Arrange
            let case = format!("{left} s left, stops: {stops}");
            let refuses = Endpoint(Some(ScriptedRefresh::RefreshExpired));
            let rig = Rig::with_endpoint(left, refuses).await;
            let gone = tokio::time::timeout(Duration::from_secs(1), rig.request()).await;
            assert!(gone.is_err(), "premise: the client left");
            rig.store.renewals_ended().await;
            if stops {
                rig.store.begin_stop();
            }

            // Act
            let probed = rig.store.probe_credential(&anthropic_ref()).await;
            let after_the_probe = rig.flow.post_count();
            let sent = rig.request().await;

            // Assert
            let unusable = Err(CredentialProbeFailure::Unreadable);
            assert_eq!(probed, unusable, "{case}");
            assert_eq!(after_the_probe, 1, "{case}");
            assert_eq!(sent, None, "{case}");
            assert_eq!(rig.flow.post_count(), 2, "{case}");
        }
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
    assert!(rig.store.give_up_requests().is_empty());
}
