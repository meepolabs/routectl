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

/// A request a second for 20 s, and a renewed login that cannot be saved. The
/// refresh token may be spent then, so it is not tried again while the stored
/// token is accepted. In two rows the token has 5 s left after 10 s and the
/// file can be written again: a refresh token that works again renews the
/// login, one that works once is refused for good and sets it aside.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_login_whose_renewal_was_not_saved_serves_until_its_token_runs_out() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let fresh = Stored::new(HOUR);
    let runs_out = Some(Event::AgesAndCanBeSaved(235));
    let accepted = Rejects::Nothing;
    let rejected = Rejects::EveryToken;
    let rows = [
        (DUE, accepted, true, None, 20, 1, End::Served),
        (DUE, accepted, false, None, 20, 1, End::Served),
        (DUE, accepted, true, runs_out, 20, 2, End::Served),
        (DUE, accepted, false, runs_out, 11, 2, End::Paused),
        (fresh, rejected, true, None, 0, 3, End::Failing),
        (fresh, rejected, false, None, 0, 2, End::NeedsLogin),
    ];
    let mut faults = Vec::new();
    for (stored, rejects, is_reusable, event, served_first, calls, end) in rows {
        for streamed in [false, true] {
            // Arrange
            let row = Row {
                stored,
                endpoint: Endpoint::MintsUnsaved,
                rejects,
                is_reusable,
                traffic: Traffic::Spaced {
                    requests: 20,
                    gap_ms: 1000,
                },
                ..ROW
            };
            let rig = Rig::new(&row, Clock::Held).await;

            // Act
            let answers = row.traffic.run(&rig, row.model, streamed);
            let (answers, ()) = tokio::join!(answers, async {
                if let Some(event) = event {
                    tokio::time::sleep(Duration::from_millis(10_500)).await;
                    rig.happen(event).await;
                }
            });

            // Assert
            assert!(!rig.world.wire.is_stuck(), "the clock was held");
            let served: Vec<usize> = (0..answers.len())
                .filter(|n| answers[*n].as_deref() == Some("served"))
                .collect();
            let outcome = (
                served,
                rig.world.token_calls.load(Ordering::SeqCst),
                rig.end(answers.iter().flatten().all(|answer| answer == "served")),
            );
            if outcome != ((0..served_first).collect(), calls, end) {
                faults.push(format!(
                    "streamed {streamed}, {event:?}, {row:?}: {outcome:?}"
                ));
            }
        }
    }
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
}
