//! A login whose token is due while it cannot be renewed: the token endpoint
//! fails, or the renewed login cannot be saved. The stored token still works,
//! and it goes out.

use super::events::{Case, DUE, assert_cases, limits, whole_and_streamed};
use super::rig::{Event, TIMING, Timing};
use super::*;
use std::time::Duration;

const FAILURES: [Endpoint; 5] = [
    Endpoint::Answers(503),
    Endpoint::Answers(400),
    Endpoint::Answers(429),
    Endpoint::AnswersWithoutToken,
    Endpoint::Unreachable,
];
const ONE: Traffic = Traffic::InTurn(1);
const PARALLEL: Traffic = Traffic::Parallel(8);
const SIXTY: Traffic = Traffic::Paced {
    gap_ms: 50,
    leaves: false,
};
/// A request a second, past the pauses of 5, 10 and 20 s.
const FORTY_SECONDS: Traffic = Traffic::Spaced {
    requests: 40,
    gap_ms: 1000,
};

/// Every request is served, for one token call in each pause.
fn accepted_cases() -> Vec<Case> {
    let row = Row {
        rejects: Rejects::Nothing,
        end: End::Served,
        ..ROW
    };
    let short = Stored {
        lifetime: SHORT,
        left: 60,
    };
    let mut cases = Vec::new();
    for endpoint in FAILURES {
        for (stored, traffic, calls) in [
            (DUE, ONE, 1),
            (DUE, PARALLEL, 1),
            (DUE, SIXTY, 1),
            (DUE, FORTY_SECONDS, 4),
            (short, SIXTY, 1),
        ] {
            let row = Row {
                stored,
                endpoint,
                traffic,
                ..row
            };
            cases.extend(whole_and_streamed(row, &limits([calls; 2], 1)));
        }
        // Taken to live an hour, the token comes due a second into the row.
        let unknown_life = Row {
            stored: Stored::new(NO_EXPIRY),
            endpoint,
            traffic: SIXTY,
            ..row
        };
        let comes_due = (Duration::from_secs(1), Event::Ages(HOUR - 60));
        cases.extend(
            whole_and_streamed(unknown_life, &limits([1, 1], 1)).map(|case| Case {
                event: Some(comes_due),
                ..case
            }),
        );
    }
    for traffic in [ONE, PARALLEL, SIXTY] {
        let row = Row {
            stored: DUE,
            endpoint: Endpoint::Unreachable,
            traffic,
            ..row
        };
        cases.extend(
            whole_and_streamed(row, &limits([1, 1], 1)).map(|case| Case {
                timing: Timing {
                    token_delay: Duration::from_secs(30),
                    ..TIMING
                },
                ..case
            }),
        );
    }
    cases
}

/// The stored token goes out and is rejected: no further token call, and the
/// login is neither paused nor marked for the endpoint's failure.
fn rejected_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for endpoint in FAILURES {
        for traffic in [ONE, PARALLEL, SIXTY] {
            let row = Row {
                stored: DUE,
                endpoint,
                traffic,
                end: End::Failing,
                ..ROW
            };
            cases.extend(whole_and_streamed(row, &limits([1, 1], 1)));
        }
    }
    cases
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_token_that_still_works_serves_every_request_while_it_cannot_be_renewed() {
    assert_cases(accepted_cases(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_rejected_token_makes_no_second_token_call_while_it_cannot_be_renewed() {
    assert_cases(rejected_cases(), Clock::Held).await;
}

/// A renewed login cannot be saved and serves from memory. For each lifetime of
/// the stored and the new token: one request, 8 parallel and 60 requests on a
/// login that is due, or whose token is rejected, and five minutes with the
/// background check, whose requests come 10 s apart.
///
/// Such a login is renewed as often as one that is saved, never more.
fn unsaved_cases() -> Vec<Case> {
    const FIVE_MINUTES: Traffic = Traffic::WithBackgroundCheck { minutes: 5 };
    let unsaved = Row {
        endpoint: Endpoint::MintsUnsaved,
        ..ROW
    };
    let mut cases = Vec::new();
    for (lifetime, left) in [(HOUR, 240), (SHORT, 60), (70, 30), (NO_EXPIRY, 0)] {
        for is_reusable in [false, true] {
            let row = Row {
                lifetime,
                is_reusable,
                ..unsaved
            };
            let due = Row {
                stored: Stored { lifetime, left },
                rejects: Rejects::Nothing,
                end: End::Served,
                ..row
            };
            for traffic in [ONE, PARALLEL, SIXTY] {
                let is_due = usize::from(lifetime != NO_EXPIRY);
                let row = Row { traffic, ..due };
                cases.extend(whole_and_streamed(row, &limits([is_due; 2], is_due)));
                let rejected = Row {
                    stored: Stored::new(lifetime),
                    traffic,
                    end: End::Paused,
                    ..row
                };
                let rejected = Row {
                    rejects: Rejects::EveryToken,
                    ..rejected
                };
                cases.extend(whole_and_streamed(rejected, &limits([1, 1], 1)));
            }
            let calls = match lifetime {
                HOUR => 1,
                SHORT => 4,
                NO_EXPIRY => 0,
                _ => 8,
            };
            let row = Row {
                traffic: FIVE_MINUTES,
                ..due
            };
            cases.extend(whole_and_streamed(row, &limits([calls; 2], 1)));
        }
    }
    cases
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_login_that_cannot_be_saved_serves_and_is_renewed_no_more_often_than_one_that_can() {
    let no_more_than_saved = |case: Case| async move {
        let saved = Case {
            row: Row {
                endpoint: Endpoint::Mints,
                ..case.row
            },
            ..case
        };
        let (calls_when_saved, _) = saved.fault(Clock::Held).await;
        let (calls, fault) = case.fault(Clock::Held).await;
        let is_over = calls > calls_when_saved;
        let over = || format!("{calls} token calls, {calls_when_saved} when saved: {case:?}");
        (calls, fault.or_else(|| is_over.then(over)))
    };
    assert_no_faults(unsaved_cases(), Clock::Held, no_more_than_saved).await;
}
