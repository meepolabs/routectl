//! Further rows of `reload_login_token_calls_tests.rs`: a login that comes
//! due, is renewed by another client or is watched by the background check
//! while requests run, and the token calls a single request makes.

use super::rig::{Attempts, Event, TIMING, Timing};
use super::*;
use std::time::Duration;

/// A row with something else going on, or with a limit for each request.
#[derive(Clone, Copy, Debug)]
pub(super) struct Case {
    pub(super) row: Row,
    /// What happens this long after the first request.
    pub(super) event: Option<(Duration, Event)>,
    pub(super) timing: Timing,
    /// The most token calls any one request makes on the held clock.
    pub(super) calls_per_request: usize,
}

impl Case {
    /// The token calls of one run, and what it did beyond its limits, if
    /// anything.
    pub(super) async fn fault(self, clock: Clock) -> (usize, Option<String>) {
        let row = self.row;
        let rig = Rig::timed(self.timing, &row, clock).await;
        let event = async {
            if let Some((after, event)) = self.event {
                tokio::time::sleep(after).await;
                rig.happen(event).await;
            }
        };
        let traffic = row.traffic.run(&rig, row.model, row.streamed);
        let (answers, ()) = tokio::join!(traffic, event);
        assert!(!rig.world.wire.is_stuck(), "the clock was held: {self:?}");
        let calls = rig.world.token_calls.load(Ordering::SeqCst);
        let per_request = rig.calls_per_request();
        let unattributed = rig.unattributed_calls();
        let end = rig.end(answers.iter().flatten().all(|answer| answer == "served"));
        let is_over = match clock {
            Clock::Held => {
                calls > row.calls || per_request > self.calls_per_request || unattributed > 0
            }
            Clock::Wall => calls > row.calls_in_real_time,
        };
        let mut tally = BTreeMap::<_, usize>::new();
        for answer in answers {
            *tally.entry(answer).or_default() += 1;
        }
        let fault = (is_over || end != row.end).then(|| {
            format!(
                "{calls} token calls, {per_request} by one request, {unattributed} by none, \
                 {end:?}, {tally:?}: {self:?}"
            )
        });
        (calls, fault)
    }
}

/// The limits of a case, whole and then streamed.
pub(super) struct Limits {
    calls: [usize; 2],
    per_request: usize,
}

pub(super) const fn limits(calls: [usize; 2], per_request: usize) -> Limits {
    Limits { calls, per_request }
}

pub(super) fn whole_and_streamed(row: Row, limits: &Limits) -> [Case; 2] {
    [false, true].map(|streamed| Case {
        row: Row {
            streamed,
            calls: limits.calls[usize::from(streamed)],
            calls_in_real_time: limits.calls[usize::from(streamed)],
            ..row
        },
        event: None,
        timing: TIMING,
        calls_per_request: limits.per_request,
    })
}

const ONE: Traffic = Traffic::InTurn(1);
const PARALLEL: Traffic = Traffic::Parallel(8);
const SIXTY: Traffic = Traffic::Paced {
    gap_ms: 50,
    leaves: false,
};

/// Issued for an hour and due for renewal.
pub(super) const DUE: Stored = Stored {
    lifetime: HOUR,
    left: 240,
};

/// Every token is accepted, lives an hour and comes due: before the request
/// or the 8 parallel ones, and one second into the 60.
fn renewed_healthy_cases() -> Vec<Case> {
    let row = Row {
        rejects: Rejects::Nothing,
        end: End::Served,
        ..ROW
    };
    let due_before = [ONE, PARALLEL].map(|traffic| Row {
        stored: DUE,
        traffic,
        ..row
    });
    let sixty = Row {
        traffic: SIXTY,
        ..row
    };
    let comes_due = (Duration::from_secs(1), Event::Ages(HOUR - DUE.left));
    let due_meanwhile = whole_and_streamed(sixty, &limits([1, 1], 1)).map(|case| Case {
        event: Some(comes_due),
        ..case
    });
    due_before
        .into_iter()
        .flat_map(|row| whole_and_streamed(row, &limits([1, 1], 1)))
        .chain(due_meanwhile)
        .collect()
}

/// The stored token is due and every token is rejected. The request that
/// renews ahead of time has made its one token call and fails without pausing
/// the login; the next request renews.
fn due_and_rejected_cases() -> Vec<Case> {
    [
        (ONE, limits([1, 1], 1), End::Failing),
        (PARALLEL, limits([2, 2], 1), End::Paused),
        (SIXTY, limits([2, 2], 1), End::Paused),
    ]
    .into_iter()
    .flat_map(|(traffic, limits, end)| {
        let row = Row {
            stored: DUE,
            traffic,
            end,
            ..ROW
        };
        whole_and_streamed(row, &limits)
    })
    .collect()
}

/// Tokens without an expiry are accepted, and every 4th client leaves. Such a
/// token is taken to live an hour, so none is renewed here and no client can
/// leave during a renewal.
fn no_expiry_and_leaving_cases() -> Vec<Case> {
    [(50, true), (100, true), (50, false), (100, false)]
        .into_iter()
        .flat_map(|(gap_ms, is_reusable)| {
            let row = Row {
                stored: Stored::new(NO_EXPIRY),
                rejects: Rejects::Nothing,
                lifetime: NO_EXPIRY,
                is_reusable,
                traffic: Traffic::Paced {
                    gap_ms,
                    leaves: true,
                },
                end: End::Served,
                ..ROW
            };
            whole_and_streamed(row, &limits([0, 0], 0))
        })
        .collect()
}

/// A renewal returns the stored access token again. Rejected, it is not
/// renewed a second time.
fn same_token_cases() -> Vec<Case> {
    [
        (Rejects::Nothing, ONE, limits([1, 1], 1)),
        (Rejects::Nothing, PARALLEL, limits([1, 1], 1)),
        (Rejects::Nothing, SIXTY, limits([1, 1], 1)),
        (Rejects::EveryToken, ONE, limits([1, 1], 1)),
        (Rejects::EveryToken, PARALLEL, limits([1, 1], 1)),
        (Rejects::EveryToken, SIXTY, limits([1, 1], 1)),
    ]
    .into_iter()
    .flat_map(|(rejects, traffic, limits)| {
        let is_accepted = rejects == Rejects::Nothing;
        let row = Row {
            stored: if is_accepted { DUE } else { ROW.stored },
            endpoint: Endpoint::MintsTheSameToken,
            rejects,
            traffic,
            end: if is_accepted {
                End::Served
            } else {
                End::Paused
            },
            ..ROW
        };
        whole_and_streamed(row, &limits)
    })
    .collect()
}

/// Another client renews the shared login after request 0 renewed it and
/// before any request was served, at 300 or 450 ms. The retry of request 0
/// goes out at 415 ms whole and at 165 ms streamed; sent with the token that
/// was replaced, it fails. The reload comes at once or 257 ms later.
fn rotated_elsewhere_cases() -> Vec<Case> {
    [
        (300, 0, [End::Served, End::Failing]),
        (450, 0, [End::Served, End::Failing]),
        (450, 257, [End::Failing, End::Failing]),
    ]
    .into_iter()
    .flat_map(|(rotated_ms, reload_ms, ends)| {
        let event = Event::RotatedElsewhere {
            reload_after: Duration::from_millis(reload_ms),
        };
        let row = Row {
            rejects: Rejects::EveryTokenButTheSharedOne,
            traffic: Traffic::Spaced {
                requests: 3,
                gap_ms: 600,
            },
            ..ROW
        };
        whole_and_streamed(row, &limits([1, 1], 1)).map(|case| Case {
            event: Some((Duration::from_millis(rotated_ms), event)),
            row: Row {
                end: ends[usize::from(case.row.streamed)],
                ..case.row
            },
            ..case
        })
    })
    .collect()
}

/// The login is replaced while a request waits for its renewal after a
/// rejection. The request is served with the new login: once the token call
/// has ended, or, when it gave up the wait before, where its chain comes back
/// to the login. The new login is neither paused nor marked.
fn replaced_during_the_wait_cases() -> Vec<Case> {
    let at_once = Event::RotatedElsewhere {
        reload_after: Duration::ZERO,
    };
    let gives_up = Some(Attempts {
        count: 1,
        deadline_ms: 150,
        backoff_ms: 10,
    });
    let mut cases = Vec::new();
    for event in [at_once, Event::RotatedAndRebuilt] {
        for traffic in [ONE, PARALLEL] {
            for (model, attempts) in [("first", None), ("chain", gives_up)] {
                let row = Row {
                    rejects: Rejects::EveryTokenButTheSharedOne,
                    traffic,
                    model,
                    end: End::Served,
                    ..ROW
                };
                cases.extend(
                    whole_and_streamed(row, &limits([1, 1], 1)).map(|case| Case {
                        event: Some((Duration::from_millis(200), event)),
                        timing: Timing {
                            token_delay: Duration::from_millis(400),
                            attempts,
                            ..TIMING
                        },
                        ..case
                    }),
                );
            }
        }
    }
    cases
}

/// 240 requests 5 ms apart whose answers take a second: the last one arrives
/// before the second token is rejected, so none finds the login paused.
fn heavy_cases() -> Vec<Case> {
    let row = Row {
        lifetime: SHORT,
        is_reusable: true,
        traffic: Traffic::Spaced {
            requests: 240,
            gap_ms: 5,
        },
        ..ROW
    };
    whole_and_streamed(row, &limits([1, 1], 1))
        .map(|case| Case {
            timing: Timing {
                upstream_delay: Duration::from_secs(1),
                ..TIMING
            },
            ..case
        })
        .to_vec()
}

/// Tokens of 70 s over five minutes, accepted and rejected. The background
/// check renews a login that is paused as well. The stored expiry is moved
/// back as the held clock advances; the account pause and the breaker see no
/// time pass, and the pause is longer than the five minutes.
fn background_check_cases() -> Vec<Case> {
    [
        (Rejects::Nothing, limits([7, 7], 1), End::Served),
        (Rejects::EveryToken, limits([6, 6], 1), End::Paused),
    ]
    .into_iter()
    .flat_map(|(rejects, limits, end)| {
        let row = Row {
            stored: Stored::new(70),
            lifetime: 70,
            rejects,
            traffic: Traffic::WithBackgroundCheck { minutes: 5 },
            end,
            ..ROW
        };
        whole_and_streamed(row, &limits)
    })
    .collect()
}

/// The rows of the chain that comes back to a login, limited per request.
fn chain_cases() -> Vec<Case> {
    let calls_per_request = [1; 14];
    let rows = chain_rows();
    assert_eq!(rows.len(), calls_per_request.len() * 4);
    rows.chunks(4)
        .zip(calls_per_request)
        .flat_map(|(rows, calls_per_request)| {
            rows.iter().map(move |row| Case {
                row: *row,
                event: None,
                timing: TIMING,
                calls_per_request,
            })
        })
        .collect()
}

pub(super) async fn assert_cases(cases: Vec<Case>, clock: Clock) {
    assert_no_faults(cases, clock, |case| case.fault(clock)).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_healthy_login_is_renewed_once_and_serves_every_request() {
    assert_cases(renewed_healthy_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_due_login_whose_tokens_are_rejected_is_paused_within_its_token_calls() {
    assert_cases(due_and_rejected_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn tokens_without_an_expiry_stay_within_their_calls_when_clients_leave() {
    assert_cases(no_expiry_and_leaving_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_renewal_that_returns_the_same_token_stays_within_its_token_calls() {
    assert_cases(same_token_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_shared_login_renewed_by_another_client_costs_no_further_token_call() {
    assert_cases(rotated_elsewhere_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_login_replaced_while_its_renewal_is_waited_for_serves_the_request() {
    assert_cases(replaced_during_the_wait_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn requests_that_all_arrive_before_the_first_answers_stay_within_their_token_calls() {
    assert_cases(heavy_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_request_on_a_chain_stays_within_its_own_token_calls() {
    assert_cases(chain_cases(), Clock::Held).await;
}

/// Five minutes of simulated time in each case.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
#[ignore = "simulates minutes of traffic; see docs/DEVELOPMENT.md \"Explicit runs\""]
async fn short_tokens_under_the_background_check_stay_within_their_token_calls() {
    assert_cases(background_check_cases(), Clock::Held).await;
}

/// The cases in real time with the real file watcher. As for the other rows,
/// this shows a shift of the usual count, not a rare high one, and the limits
/// that hold are those on the held clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
#[ignore = "real time, needs a quiet machine; see docs/DEVELOPMENT.md \"Explicit runs\""]
async fn every_case_stays_within_its_token_calls_in_real_time() {
    let cases = [
        renewed_healthy_cases(),
        due_and_rejected_cases(),
        no_expiry_and_leaving_cases(),
        same_token_cases(),
        rotated_elsewhere_cases(),
        heavy_cases(),
    ];
    assert_cases(cases.concat(), Clock::Wall).await;
}
