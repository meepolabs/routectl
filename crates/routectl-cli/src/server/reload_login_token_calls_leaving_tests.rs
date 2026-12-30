//! Clients that leave while the login of their request is renewed, and
//! attempts whose deadline is shorter than the token call: the call is
//! finished without them, and it stays the only one.

use super::events::{Case, DUE, assert_cases, limits, whole_and_streamed};
use super::rig::{Attempts, Event, TIMING, Timing};
use super::*;
use std::time::Duration;

/// Less than a token call takes.
const LEAVES_DURING_THE_CALL: u64 = 30;

/// A healthy login comes due and is renewed by a request whose client leaves
/// during the call. The next one comes during the call or after it.
fn healthy_cases() -> Vec<Case> {
    let leaving = |requests, gap_ms| Traffic::Leaving {
        requests,
        gap_ms,
        patience_ms: LEAVES_DURING_THE_CALL,
    };
    let row = Row {
        rejects: Rejects::Nothing,
        end: End::Served,
        ..ROW
    };
    let due_before = [leaving(2, 40), leaving(2, 200), leaving(8, 0)]
        .into_iter()
        .flat_map(|traffic| {
            let row = Row {
                stored: DUE,
                traffic,
                ..row
            };
            whole_and_streamed(row, &limits([1, 1], 1))
        });
    // Request 20 is the first after this and leaves.
    let comes_due = (Duration::from_millis(990), Event::Ages(HOUR - DUE.left));
    let sixty = Row {
        traffic: leaving(60, 50),
        ..row
    };
    let due_meanwhile = whole_and_streamed(sixty, &limits([1, 1], 1)).map(|case| Case {
        event: Some(comes_due),
        ..case
    });
    due_before.chain(due_meanwhile).collect()
}

/// The endpoint finally refuses, and the request that asked has left. The
/// requests that held the token take the refusal; each later one would ask
/// for itself, but the first refusal it meets sets the login aside.
fn refused_cases() -> Vec<Case> {
    let traffic = Traffic::Paced {
        gap_ms: 50,
        leaves: true,
    };
    let fresh = Row {
        endpoint: Endpoint::Refuses,
        traffic,
        end: End::NeedsLogin,
        ..ROW
    };
    let due = Row {
        stored: DUE,
        traffic: Traffic::Leaving {
            requests: 60,
            gap_ms: 50,
            patience_ms: LEAVES_DURING_THE_CALL,
        },
        end: End::Paused,
        ..fresh
    };
    [(fresh, limits([1, 1], 1)), (due, limits([2, 2], 1))]
        .into_iter()
        .flat_map(|(row, limits)| whole_and_streamed(row, &limits))
        .collect()
}

/// The first attempt ends before the token call does. A whole request is
/// retried on the same model, during the call or after it, and is served. A
/// stream is not; it is served when its chain comes back to the login.
fn answered_after_the_deadline_cases() -> Vec<Case> {
    [0, 100]
        .into_iter()
        .flat_map(|backoff_ms| {
            let row = Row {
                stored: DUE,
                rejects: Rejects::Nothing,
                traffic: Traffic::InTurn(1),
                end: End::Served,
                ..ROW
            };
            whole_and_streamed(row, &limits([1, 1], 1)).map(|case| Case {
                row: Row {
                    model: if case.row.streamed { "chain" } else { "first" },
                    ..case.row
                },
                timing: Timing {
                    upstream_delay: Duration::from_millis(5),
                    attempts: Some(Attempts {
                        count: 2,
                        deadline_ms: 40,
                        backoff_ms,
                    }),
                    ..TIMING
                },
                ..case
            })
        })
        .collect()
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_healthy_login_serves_everyone_who_stays_when_clients_leave_its_renewal() {
    assert_cases(healthy_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_final_refusal_is_shared_when_the_client_that_asked_has_left() {
    assert_cases(refused_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_retry_is_served_by_the_token_call_its_first_attempt_did_not_wait_for() {
    assert_cases(answered_after_the_deadline_cases(), Clock::Held).await;
}

/// The token call gets no answer within its own 30 s. Two requests come
/// meanwhile and end at their deadline, too few to open the breaker. The third
/// comes during the pause that the call leaves behind and is served with the
/// stored token.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_token_call_without_an_answer_leaves_a_pause_in_which_the_stored_token_serves() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    for streamed in [false, true] {
        // Arrange
        let row = Row {
            stored: DUE,
            endpoint: Endpoint::Answers(503),
            rejects: Rejects::Nothing,
            ..ROW
        };
        let timing = Timing {
            token_delay: Duration::from_secs(30),
            attempts: Some(Attempts {
                count: 2,
                deadline_ms: 300,
                backoff_ms: 10,
            }),
            ..TIMING
        };
        let rig = Rig::timed(timing, &row, Clock::Held).await;
        let traffic = Traffic::Spaced {
            requests: 3,
            gap_ms: 15_500,
        };

        // Act
        let answers = traffic.run(&rig, row.model, streamed).await;

        // Assert
        assert!(!rig.world.wire.is_stuck(), "the clock was held");
        let served: Vec<_> = answers
            .iter()
            .map(|answer| answer.as_deref() == Some("served"))
            .collect();
        assert_eq!(served, [false, false, true], "{answers:?}");
        let calls = rig.world.token_calls.load(Ordering::SeqCst);
        assert_eq!(calls, 1, "streamed {streamed}");
    }
}
