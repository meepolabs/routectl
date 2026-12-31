//! A renewal whose requester stops waiting: once the token call has begun it
//! is finished and stored without the requester, and before that nothing is
//! started.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use routectl_core::AuthRecovery::{NotRenewable, Renewed};
use routectl_core::{Error, UpstreamReason};
use routectl_testkit::with_capture;

use super::{DefinitiveCause, RefreshOutcome};
use crate::oauth::store::LoadError;
use crate::oauth::store::scripted::{ScriptedRefreshFlow, TokenEndpoint};
use crate::oauth::store::test_support::*;
use crate::oauth::token_scope::{mark_token_served, per_request};

const SEAT: &str = "anthropic";
const STORED: &str = "tok-stored";
const MINTED: &str = "tok-minted";
const NEW_LOGIN: &str = "tok-new-login";
const SPENT_ONCE: &str = "rt-0";

/// How long a token call takes.
const CALL: Duration = Duration::from_secs(20);
/// When a requester that leaves during the call does so.
const DURING: Duration = Duration::from_secs(10);
/// When everything a test started has ended.
const SETTLED: Duration = Duration::from_mins(1);

#[derive(Clone, Debug)]
enum Answer {
    /// [`MINTED`] for each refresh token once; a spent one is refused.
    MintsOnce,
    Is(ScriptedRefresh),
    Panics,
}

/// Takes each call when it arrives and answers it after [`CALL`].
#[derive(Debug)]
struct Endpoint {
    answer: Mutex<Answer>,
    spent: Mutex<BTreeSet<String>>,
    calls: AtomicUsize,
    answered: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl TokenEndpoint for Endpoint {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let is_unspent = self.spent.lock().unwrap().insert(refresh_token.into());
        let answer = self.answer.lock().unwrap().clone();
        tokio::time::sleep(CALL).await;
        self.answered.notify_one();
        match answer {
            Answer::MintsOnce if is_unspent => ScriptedRefresh::MintPair {
                access: MINTED.into(),
                refresh: format!("{refresh_token}-next"),
                expires_in: Some(3600),
            },
            Answer::MintsOnce => ScriptedRefresh::RefreshExpired,
            Answer::Is(answer) => answer,
            Answer::Panics => panic!("scripted panic about {refresh_token}"),
        }
    }
}

/// Who asks for the renewal.
#[derive(Clone, Copy, Debug)]
enum Caller {
    AheadOfExpiry,
    AfterA401,
    AfterANamedRejection,
    BackgroundCheck,
    Operator,
}

const EVERY_CALLER: [Caller; 5] = [
    Caller::AheadOfExpiry,
    Caller::AfterA401,
    Caller::AfterANamedRejection,
    Caller::BackgroundCheck,
    Caller::Operator,
];
const REQUESTS: [Caller; 2] = [Caller::AheadOfExpiry, Caller::AfterA401];

struct Rig {
    store: OAuthStore,
    path: std::path::PathBuf,
    endpoint: Arc<Endpoint>,
    /// Parks a reload while it holds the cache.
    reload_gate: Arc<ParkGate>,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// A login that is due only when `caller` renews ahead of expiry.
    async fn new(caller: Caller, answer: Answer) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let left = match caller {
            Caller::AheadOfExpiry | Caller::BackgroundCheck => 100,
            _ => 3600,
        };
        OAuthStore::open(&path)
            .await
            .unwrap()
            .write_record(SEAT, seat_rec(STORED, SPENT_ONCE, unix_now() + left))
            .await
            .unwrap();
        let endpoint = Arc::new(Endpoint {
            answer: Mutex::new(answer),
            spent: Mutex::default(),
            calls: AtomicUsize::new(0),
            answered: tokio::sync::Notify::new(),
        });
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        let reload_gate = Arc::new(ParkGate::default());
        let store = open_with_flow_and_reload_gate(&path, flow, Some(reload_gate.clone())).await;
        store.set_cooldown_clock_for_tests(1_000);
        Self {
            store,
            path,
            endpoint,
            reload_gate,
            _dir: dir,
        }
    }

    fn calls(&self) -> usize {
        self.endpoint.calls.load(Ordering::SeqCst)
    }

    /// What `caller` comes to; for a request the token it can go out with.
    async fn ask(&self, caller: Caller) -> routectl_core::Result<String> {
        let (store, login) = (&self.store, anthropic_ref());
        match caller {
            Caller::AheadOfExpiry => per_request(store.get(&login)).await,
            Caller::AfterA401 | Caller::AfterANamedRejection => {
                per_request(async {
                    store.get(&login).await?;
                    let recovery = if matches!(caller, Caller::AfterA401) {
                        store.on_auth_failure(&login).await?
                    } else {
                        store.on_credential_rejected(&login).await?
                    };
                    assert_eq!(recovery, Renewed);
                    store.get(&login).await
                })
                .await
            }
            Caller::BackgroundCheck => {
                store.refresh_if_due(SEAT, None).await;
                Ok(String::new())
            }
            Caller::Operator => store
                .force_refresh(SEAT, None)
                .await
                .map(|record| record.access_token.expose().to_string())
                .map_err(|failure| failure.error),
        }
    }

    /// `caller` asks and is dropped `after` that.
    async fn ask_and_leave(&self, caller: Caller, after: Duration) {
        let left = tokio::time::timeout(after, self.ask(caller)).await;
        assert!(left.is_err(), "premise: {caller:?} was waiting: {left:?}");
    }

    /// `caller` asks and is dropped once the endpoint has answered, while a
    /// reload keeps the new record from being stored. The clock stands still
    /// then, because a thread waits for the reload.
    async fn ask_and_leave_after_the_answer(&self, caller: Caller) {
        let reload = async {
            tokio::time::sleep(DURING).await;
            self.store.reload_from_disk().await.unwrap();
        };
        let leave = async {
            tokio::select! {
                answer = self.ask(caller) => panic!("{caller:?} was waiting: {answer:?}"),
                () = async {
                    let answered = self.endpoint.answered.notified();
                    let answered = tokio::time::timeout(SETTLED, answered).await;
                    answered.expect("the endpoint answers");
                    for _ in 0..20 {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
            self.reload_gate.release();
        };
        tokio::join!(reload, leave);
    }

    /// The access token in the file and in memory.
    async fn held(&self) -> [Option<String>; 2] {
        let on_disk = OAuthStore::open(&self.path).await.unwrap();
        let mut held = [None, None];
        for (place, store) in held.iter_mut().zip([&on_disk, &self.store]) {
            *place = store
                .read_record(SEAT)
                .await
                .ok()
                .map(|record| record.access_token.expose().to_string());
        }
        held
    }
}

#[tokio::test(start_paused = true)]
async fn a_renewal_whose_requester_left_is_stored_and_serves_the_next_request() {
    let mut mismatches = Vec::new();
    for caller in EVERY_CALLER {
        for leaves_after_the_answer in [false, true] {
            // Arrange
            let rig = Rig::new(caller, Answer::MintsOnce).await;

            // Act
            if leaves_after_the_answer {
                rig.ask_and_leave_after_the_answer(caller).await;
            } else {
                rig.ask_and_leave(caller, DURING).await;
            }
            tokio::time::sleep(SETTLED).await;
            let held = rig.held().await;
            let next = rig.ask(Caller::AheadOfExpiry).await.ok();

            // Assert
            let minted = || Some(MINTED.to_string());
            let outcome = (held, next, rig.calls());
            if outcome != ([minted(), minted()], minted(), 1) {
                mismatches.push(format!(
                    "{caller:?}, left after the answer: {leaves_after_the_answer}: {outcome:?}"
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "\n{}", mismatches.join("\n"));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_comes_when_every_other_left_waits_for_the_running_call() {
    for caller in REQUESTS {
        // Arrange
        let rig = Rig::new(caller, Answer::MintsOnce).await;
        let started = tokio::time::Instant::now();

        // Act
        tokio::join!(
            rig.ask_and_leave(caller, DURING),
            rig.ask_and_leave(caller, DURING),
            rig.ask_and_leave(caller, DURING),
        );
        let answer = rig.ask(caller).await;

        // Assert
        assert_eq!(answer.as_deref().ok(), Some(MINTED), "{caller:?}");
        assert_eq!(started.elapsed().as_secs(), CALL.as_secs(), "{caller:?}");
        assert_eq!(rig.calls(), 1, "{caller:?}");
    }
}

/// The call panics, which starts no pause and is no shared refusal, so nothing
/// else would stop a second one.
#[tokio::test(start_paused = true)]
async fn a_request_that_leaves_while_it_waits_for_the_lock_starts_no_call() {
    for caller in REQUESTS {
        // Arrange
        let rig = Rig::new(caller, Answer::Panics).await;

        // Act
        let (_first, ()) = tokio::join!(rig.ask(caller), rig.ask_and_leave(caller, DURING));
        tokio::time::sleep(SETTLED).await;

        // Assert
        assert_eq!(rig.calls(), 1, "{caller:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_that_fails_after_its_requester_left_starts_the_pause_and_is_logged_once() {
    for caller in REQUESTS {
        // Arrange
        let rig = Rig::new(caller, Answer::Is(ScriptedRefresh::TokenEndpoint(503))).await;

        // Act
        let (next, events) = with_capture(async {
            rig.ask_and_leave(caller, DURING).await;
            tokio::time::sleep(SETTLED).await;
            rig.ask(caller).await
        })
        .await;

        // Assert
        if matches!(caller, Caller::AheadOfExpiry) {
            assert_eq!(next.as_deref().ok(), Some(STORED));
        } else {
            let error = next.expect_err("the pause refuses a new call").to_string();
            assert!(error.contains("temporarily unavailable"), "{error}");
        }
        assert_eq!(rig.calls(), 1, "{caller:?}");
        let lines: Vec<_> = warnings(&events)
            .into_iter()
            .map(|event| (event.message.as_str(), event.field("reason")))
            .collect();
        assert_eq!(
            lines,
            [("oauth_refresh_cooldown_entered", Some("token_endpoint 503"))]
        );
        assert!(!format!("{events:?}").contains(STORED));
    }
}

fn warnings(events: &[routectl_testkit::CapturedEvent]) -> Vec<&routectl_testkit::CapturedEvent> {
    let is_warning = |event: &&_| {
        let event: &routectl_testkit::CapturedEvent = event;
        event.level <= tracing::Level::WARN
    };
    events.iter().filter(is_warning).collect()
}

#[tokio::test(start_paused = true)]
async fn a_login_or_a_logout_during_a_call_whose_requester_left_wins_without_a_warning() {
    for relogin in [true, false] {
        // Arrange
        let rig = Rig::new(Caller::AheadOfExpiry, Answer::MintsOnce).await;

        // Act
        let ((), events) = with_capture(async {
            rig.ask_and_leave(Caller::AheadOfExpiry, DURING).await;
            if relogin {
                let record = seat_rec(NEW_LOGIN, "rt-new-login", unix_now() + 7200);
                rig.store.write_record(SEAT, record).await.unwrap();
            } else {
                assert!(rig.store.logout(SEAT).await.unwrap());
            }
            tokio::time::sleep(SETTLED).await;
        })
        .await;

        // Assert
        let expected = relogin.then(|| NEW_LOGIN.to_string());
        assert_eq!(rig.held().await, [expected.clone(), expected]);
        assert_eq!(rig.calls(), 1);
        assert!(warnings(&events).is_empty(), "{events:?}");
    }
}

/// The trial of a token follows from why it was renewed, whoever is left to
/// use it: rejected before it served, it is not renewed again.
#[tokio::test(start_paused = true)]
async fn a_token_renewed_for_a_requester_that_left_is_on_trial_only_after_a_rejection() {
    for (caller, recovery, calls) in [
        (Caller::AfterA401, NotRenewable, 1),
        (Caller::AheadOfExpiry, Renewed, 2),
    ] {
        // Arrange
        let rig = Rig::new(caller, Answer::MintsOnce).await;
        rig.ask_and_leave(caller, DURING).await;
        tokio::time::sleep(SETTLED).await;

        // Act
        let answer = per_request(async {
            rig.store.get(&anthropic_ref()).await.unwrap();
            rig.store.on_auth_failure(&anthropic_ref()).await.unwrap()
        })
        .await;

        // Assert
        assert_eq!(answer, recovery, "{caller:?}");
        assert_eq!(rig.calls(), calls, "{caller:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_token_renewed_for_a_requester_that_left_ends_its_trial_when_it_serves() {
    // Arrange
    let rig = Rig::new(Caller::AfterA401, Answer::MintsOnce).await;
    rig.ask_and_leave(Caller::AfterA401, DURING).await;
    tokio::time::sleep(SETTLED).await;

    // Act
    per_request(async {
        rig.store.get(&anthropic_ref()).await.unwrap();
        mark_token_served(SEAT);
    })
    .await;
    let rejected_later = rig.ask(Caller::AfterA401).await;

    // Assert
    assert_eq!(rejected_later.as_deref().ok(), Some(MINTED));
    assert_eq!(rig.calls(), 2);
}

/// The lock file cannot be opened, so the new record is not saved. It is kept,
/// and the next request goes out with it.
#[tokio::test(start_paused = true)]
async fn a_renewed_token_that_cannot_be_saved_is_kept_and_logged_once() {
    for leaves in [true, false] {
        // Arrange
        let rig = Rig::new(Caller::AheadOfExpiry, Answer::MintsOnce).await;
        let lock = rig.path.with_file_name("creds.json.lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();

        // Act
        let ((), events) = with_capture(async {
            if leaves {
                rig.ask_and_leave(Caller::AheadOfExpiry, DURING).await;
            } else {
                let answer = rig.ask(Caller::AheadOfExpiry).await;
                assert_eq!(answer.as_deref().ok(), Some(MINTED));
            }
            tokio::time::sleep(SETTLED).await;
        })
        .await;
        let held = rig.held().await;
        let next = rig.ask(Caller::AheadOfExpiry).await;

        // Assert
        assert_eq!(held, [Some(STORED.to_string()), Some(MINTED.to_string())]);
        assert_eq!(next.as_deref().ok(), Some(MINTED));
        assert_eq!(rig.calls(), 1);
        let lines: Vec<_> = warnings(&events)
            .into_iter()
            .map(|event| (event.message.as_str(), event.field("seat")))
            .collect();
        assert_eq!(
            lines,
            [(
                "renewed login could not be saved; it is used from memory and saved once \
                 credentials.json can be written",
                Some(SEAT)
            )],
            "leaves: {leaves}"
        );
        for secret in [STORED, MINTED, SPENT_ONCE, "creds.json"] {
            assert!(!format!("{events:?}").contains(secret));
        }
    }
}

/// A store that could not read its file asks for nothing, and saves nothing
/// that was asked for before.
#[tokio::test(start_paused = true)]
async fn a_store_that_could_not_read_its_file_logs_no_failed_save() {
    for (unreadable_after, calls) in [(Duration::ZERO, 0), (DURING, 1)] {
        // Arrange
        let rig = Rig::new(Caller::AheadOfExpiry, Answer::MintsOnce).await;
        let becomes_unreadable = async {
            if !unreadable_after.is_zero() {
                tokio::time::sleep(unreadable_after).await;
            }
            *rig.store.inner.load_error.write().unwrap() =
                Some(LoadError::of(&OAuthError::Internal("planted".into())));
        };

        // Act
        let ((), (answer, events)) = tokio::join!(biased; becomes_unreadable, with_capture(async {
            tokio::task::yield_now().await;
            rig.ask(Caller::AheadOfExpiry).await
        }));

        // Assert
        assert!(answer.is_err());
        assert_eq!(rig.calls(), calls);
        assert!(warnings(&events).is_empty(), "{events:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_that_panics_is_a_passing_failure_and_leaves_the_login_usable() {
    for caller in REQUESTS {
        // Arrange
        let rig = Rig::new(caller, Answer::Panics).await;

        // Act
        let failed = rig.ask(caller).await;
        *rig.endpoint.answer.lock().unwrap() = Answer::Is(ScriptedRefresh::Mint(MINTED.into()));
        let next = rig.ask(caller).await;

        // Assert
        if matches!(caller, Caller::AheadOfExpiry) {
            assert_eq!(failed.as_deref().ok(), Some(STORED));
        } else {
            let error = failed.expect_err("no token was minted");
            assert!(matches!(error, Error::StoredLogin(_)), "{error:?}");
            assert_eq!(
                error.to_string(),
                "auth: internal: the token refresh was interrupted"
            );
        }
        assert_eq!(next.as_deref().ok(), Some(MINTED), "{caller:?}");
    }
}

/// The renewal's runtime ends during the call, with a requester waiting on
/// another one.
#[test]
fn a_runtime_that_ends_during_the_call_ends_it_with_an_error() {
    // Arrange
    let runtime = || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap()
    };
    let (ending, lasting) = (runtime(), runtime());
    let rig = lasting.block_on(Rig::new(Caller::Operator, Answer::MintsOnce));
    let mut request = Box::pin(rig.ask(Caller::Operator));
    ending.block_on(async {
        tokio::select! {
            biased;
            answer = &mut request => panic!("the call takes longer: {answer:?}"),
            called = tokio::time::timeout(CALL / 2, async {
                while rig.calls() == 0 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }) => called.expect("the token call begins"),
        }
    });

    // Act
    drop(ending);
    let ended = lasting.block_on(async { tokio::time::timeout(CALL / 2, request).await });
    let lock_is_free = lasting.block_on(async {
        let turn = rig.store.lock_refresh(SEAT);
        tokio::time::timeout(CALL / 2, turn).await.is_ok()
    });

    // Assert
    let error = ended.expect("the request ends").expect_err("no token");
    assert!(matches!(error, Error::StoredLogin(_)), "{error:?}");
    assert!(lock_is_free);
}

fn is_refusal(answer: &routectl_core::Result<String>) -> bool {
    matches!(
        answer,
        Err(Error::Credential {
            reason: UpstreamReason::CredentialInvalid,
            ..
        })
    )
}

/// Nobody was left to hear the refusal. The next caller that would renew the
/// token takes it without a call, and so do the 7 requests that had begun by
/// then, whether or not they had read the token. Each later one asks
/// for itself.
#[tokio::test(start_paused = true)]
async fn a_final_refusal_nobody_heard_is_taken_by_the_next_callers() {
    for caller in REQUESTS {
        // Arrange
        let rig = Rig::new(caller, Answer::Is(ScriptedRefresh::RefreshExpired)).await;
        rig.ask_and_leave(caller, DURING).await;
        tokio::time::sleep(SETTLED).await;

        // Act
        let (store, login) = (&rig.store, anthropic_ref());
        let ask = || {
            per_request(async {
                tokio::task::yield_now().await;
                let token = store.get(&login).await?;
                if matches!(caller, Caller::AfterA401) {
                    store.on_auth_failure(&login).await?;
                }
                Ok(token)
            })
        };
        let answers: [_; 8] =
            tokio::join!(ask(), ask(), ask(), ask(), ask(), ask(), ask(), ask()).into();
        let calls_of_those = rig.calls();
        let mut later = Vec::new();
        for _ in 0..2 {
            later.push((is_refusal(&rig.ask(caller).await), rig.calls()));
        }

        // Assert
        assert!(answers.iter().all(is_refusal), "{caller:?}: {answers:?}");
        assert_eq!(calls_of_those, 1, "{caller:?}");
        assert_eq!(later, [(true, 2), (true, 3)], "{caller:?}");
    }
}

/// It is not held against a login stored afterwards, which is renewed when due.
#[tokio::test(start_paused = true)]
async fn the_background_check_takes_a_final_refusal_nobody_heard() {
    // Arrange
    let refuses = Answer::Is(ScriptedRefresh::RefreshExpired);
    let rig = Rig::new(Caller::BackgroundCheck, refuses).await;
    rig.ask_and_leave(Caller::AheadOfExpiry, DURING).await;
    tokio::time::sleep(SETTLED).await;

    // Act
    let first = (rig.store.refresh_if_due(SEAT, None).await, rig.calls());
    *rig.endpoint.answer.lock().unwrap() = Answer::Is(ScriptedRefresh::Mint(MINTED.into()));
    let mut with_a_new_login = Vec::new();
    for left in [3600, 100] {
        let record = seat_rec(
            &format!("{NEW_LOGIN}-{left}"),
            "rt-new-login",
            unix_now() + left,
        );
        rig.store.write_record(SEAT, record).await.unwrap();
        with_a_new_login.push((rig.store.refresh_if_due(SEAT, None).await, rig.calls()));
    }

    // Assert
    let revoked = RefreshOutcome::Definitive(DefinitiveCause::Revoked);
    assert_eq!(first, (revoked, 1));
    assert_eq!(
        with_a_new_login,
        [(RefreshOutcome::NotDue, 1), (RefreshOutcome::Refreshed, 2)]
    );
}

#[tokio::test(start_paused = true)]
async fn the_operator_asks_again_after_a_final_refusal_nobody_heard() {
    for caller in REQUESTS {
        // Arrange
        let rig = Rig::new(caller, Answer::Is(ScriptedRefresh::RefreshExpired)).await;
        rig.ask_and_leave(caller, DURING).await;
        tokio::time::sleep(SETTLED).await;

        // Act: the operator hears the second refusal, so the third call is the
        // next request's own.
        let operator = rig.ask(Caller::Operator).await;
        let calls_of_the_operator = rig.calls();
        let later = rig.ask(caller).await;

        // Assert
        assert!(is_refusal(&operator) && is_refusal(&later), "{caller:?}");
        assert_eq!([calls_of_the_operator, rig.calls()], [2, 3], "{caller:?}");
    }
}

/// Another login, or another refresh token beside the same access token, is
/// not what was refused.
#[tokio::test(start_paused = true)]
async fn a_final_refusal_nobody_heard_ends_with_the_tokens_it_was_about() {
    for caller in REQUESTS {
        for access in [NEW_LOGIN, STORED] {
            // Arrange
            let rig = Rig::new(caller, Answer::Is(ScriptedRefresh::RefreshExpired)).await;
            rig.ask_and_leave(caller, DURING).await;
            tokio::time::sleep(SETTLED).await;
            let left = if matches!(caller, Caller::AheadOfExpiry) {
                100
            } else {
                3600
            };
            let record = seat_rec(access, "rt-new-login", unix_now() + left);
            rig.store.write_record(SEAT, record).await.unwrap();
            *rig.endpoint.answer.lock().unwrap() = Answer::Is(ScriptedRefresh::Mint(MINTED.into()));

            // Act
            let next = rig.ask(caller).await;

            // Assert
            assert_eq!(next.as_deref().ok(), Some(MINTED), "{caller:?} {access}");
            assert_eq!(rig.calls(), 2, "{caller:?} {access}: its own call");
        }
    }
}

/// The credentials file cannot be read when a command saves the renewed login.
/// Its path names the home directory: the operator's own refresh shows it, a
/// request does not.
#[tokio::test(start_paused = true)]
async fn only_the_operator_is_told_which_file_could_not_be_written() {
    for (caller, is_told) in [(Caller::AfterA401, false), (Caller::Operator, true)] {
        // Arrange
        let rig = Rig::new(caller, Answer::MintsOnce).await;
        rig.store.inner.unsaved.end_soon_for_tests();
        std::fs::write(&rig.path, "{").unwrap();

        // Act
        let error = rig.ask(caller).await.expect_err("nothing was saved");

        // Assert
        let path = rig.path.display().to_string();
        assert_eq!(error.to_string().contains(&path), is_told, "{caller:?}");
        if !is_told {
            assert_eq!(
                error.to_string(),
                "auth: the renewed login could not be saved"
            );
        }
    }
}

/// The refusal is noted as if the requester were there: whoever held the
/// token before it takes it, and a request that comes later asks for itself.
#[tokio::test(start_paused = true)]
async fn a_final_refusal_after_its_requester_left_is_shared_like_any_other() {
    for caller in REQUESTS {
        // Arrange
        let rig = Rig::new(caller, Answer::Is(ScriptedRefresh::RefreshExpired)).await;

        // Act
        let ((), held_the_token) = tokio::join!(rig.ask_and_leave(caller, DURING), rig.ask(caller));
        let calls_of_those = rig.calls();
        let later = rig.ask(caller).await;

        // Assert
        assert!(is_refusal(&held_the_token), "{caller:?}");
        assert!(is_refusal(&later), "{caller:?}");
        assert_eq!([calls_of_those, rig.calls()], [1, 2], "{caller:?}");
    }
}
