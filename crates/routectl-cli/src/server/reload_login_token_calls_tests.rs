//! How many calls to the token endpoint a stored login costs, and how the
//! login ends, under traffic. Each row runs the real router, credentials
//! store and credentials-reload step against a loopback upstream and an
//! in-process token endpoint. Every token is synthetic.
//!
//! The limit of a row is the lowest count measured so far: a change to the
//! rules about renewing a stored login may lower it, never raise it.
//!
//! What does not follow the held clock: the account pause and the breaker
//! read `std::time::Instant`, and a token's expiry the wall clock. A row takes
//! milliseconds of real time, so no pause ends in it and no token comes due.

use super::*;
use futures::StreamExt as _;
use std::collections::BTreeMap;

#[path = "reload_login_token_calls_rig_tests.rs"]
mod rig;

#[path = "reload_login_token_calls_events_tests.rs"]
mod events;

use rig::{Clock, End, Endpoint, HOUR, NO_EXPIRY, Rejects, Rig, SHORT, Stored, Traffic};

#[derive(Clone, Copy, Debug)]
struct Row {
    stored: Stored,
    endpoint: Endpoint,
    rejects: Rejects,
    lifetime: u64,
    is_reusable: bool,
    model: &'static str,
    streamed: bool,
    traffic: Traffic,
    /// The most token calls on the held clock.
    calls: usize,
    /// The most token calls in real time, where the order of events varies.
    calls_in_real_time: usize,
    end: End,
}

impl Row {
    /// The token calls of one run, and what it did beyond its limit, if
    /// anything.
    async fn fault(self, clock: Clock) -> (usize, Option<String>) {
        let rig = Rig::new(&self, clock).await;
        let answers = self.traffic.run(&rig, self.model, self.streamed).await;
        assert!(!rig.world.wire.is_stuck(), "the clock was held: {self:?}");
        let calls = rig.world.token_calls.load(Ordering::SeqCst);
        let end = rig.end(answers.iter().flatten().all(|answer| answer == "served"));
        let limit = match clock {
            Clock::Held => self.calls,
            Clock::Wall => self.calls_in_real_time,
        };
        let mut tally = BTreeMap::<_, usize>::new();
        for answer in answers {
            *tally.entry(answer).or_default() += 1;
        }
        let fault = (calls > limit || end != self.end)
            .then(|| format!("{calls} token calls, {end:?}, {tally:?}: {self:?}"));
        (calls, fault)
    }
}

/// The token calls of four rows: whole and streamed under the first traffic,
/// then under the second.
#[derive(Clone, Copy)]
struct Calls {
    held: [usize; 4],
    real: [usize; 4],
}

const fn calls(held: [usize; 4]) -> Calls {
    Calls { held, real: held }
}

/// `row` under each traffic, whole and streamed.
fn four(row: Row, traffic: [Traffic; 2], calls: Calls) -> impl Iterator<Item = Row> {
    let shapes = [
        (traffic[0], false),
        (traffic[0], true),
        (traffic[1], false),
        (traffic[1], true),
    ];
    (0..4).map(move |i| Row {
        traffic: shapes[i].0,
        streamed: shapes[i].1,
        calls: calls.held[i],
        calls_in_real_time: calls.real[i],
        ..row
    })
}

const ROW: Row = Row {
    stored: Stored::new(HOUR),
    endpoint: Endpoint::Mints,
    rejects: Rejects::EveryToken,
    lifetime: HOUR,
    is_reusable: false,
    model: "first",
    streamed: false,
    traffic: Traffic::InTurn(8),
    calls: 0,
    calls_in_real_time: 0,
    end: End::Paused,
};

const EIGHT: [Traffic; 2] = [Traffic::InTurn(8), Traffic::Parallel(8)];

/// Every token is accepted, and none is due while the row runs: a token is
/// renewed five minutes before its expiry, one of 200 s at half its life, and
/// one without an expiry as if it lived an hour.
fn healthy_rows() -> Vec<Row> {
    [HOUR, SHORT, NO_EXPIRY]
        .into_iter()
        .flat_map(|lifetime| {
            let row = Row {
                stored: Stored::new(lifetime),
                rejects: Rejects::Nothing,
                lifetime,
                end: End::Served,
                ..ROW
            };
            four(row, EIGHT, calls([0; 4]))
        })
        .collect()
}

/// Every token is rejected, 60 requests 50 ms and then 100 ms apart. When
/// each refresh token works once, a client that leaves during the renewal
/// loses the new one, and the login with it.
fn rejected_rows() -> Vec<Row> {
    use End::{NeedsLogin, Paused};
    //  lifetime, leaves, is_reusable, held, real, end
    #[rustfmt::skip]
    let table = [
        (HOUR, false, true, [6, 3, 6, 3], [6, 3, 6, 3], Paused),
        (HOUR, false, false, [6, 3, 6, 3], [6, 4, 6, 3], Paused),
        (HOUR, true, true, [7, 4, 7, 4], [7, 4, 7, 4], Paused),
        (HOUR, true, false, [4, 4, 3, 3], [4, 4, 3, 3], NeedsLogin),
        (SHORT, false, true, [6, 3, 6, 3], [6, 3, 6, 3], Paused),
        (SHORT, false, false, [6, 3, 6, 3], [6, 4, 6, 3], Paused),
        (SHORT, true, true, [7, 4, 7, 4], [7, 4, 7, 4], Paused),
        (SHORT, true, false, [4, 4, 3, 3], [4, 4, 3, 3], NeedsLogin),
        (NO_EXPIRY, false, true, [6, 3, 6, 3], [6, 3, 6, 3], Paused),
        (NO_EXPIRY, false, false, [6, 3, 6, 3], [6, 4, 6, 3], Paused),
        (NO_EXPIRY, true, true, [7, 4, 7, 4], [7, 4, 7, 4], Paused),
        (NO_EXPIRY, true, false, [4, 4, 3, 3], [4, 4, 3, 3], NeedsLogin),
    ];
    table
        .into_iter()
        .flat_map(|(lifetime, leaves, is_reusable, held, real, end)| {
            let row = Row {
                lifetime,
                is_reusable,
                end,
                ..ROW
            };
            let paced = [50, 100].map(|gap_ms| Traffic::Paced { gap_ms, leaves });
            four(row, paced, Calls { held, real })
        })
        .collect()
}

/// The token endpoint fails. While it does, a login is not served even with a
/// stored token that is still accepted; a 400 starts no pause between calls;
/// and each request that waited for a refused renewal makes its own.
fn failing_endpoint_rows() -> Vec<Row> {
    use Rejects::{EveryToken, Nothing};
    let endpoints = [
        (Endpoint::Answers(503), [1, 1, 1, 1], End::Failing),
        (Endpoint::Answers(400), [8, 8, 8, 8], End::Failing),
        (Endpoint::Refuses, [1, 1, 8, 8], End::Paused),
    ];
    let stored = [
        (240, Nothing),
        (240, EveryToken),
        (0, EveryToken),
        (HOUR, EveryToken),
    ];
    endpoints
        .into_iter()
        .flat_map(|(endpoint, held, end)| {
            stored.into_iter().flat_map(move |(left, rejects)| {
                let is_dead = left == HOUR && matches!(endpoint, Endpoint::Refuses);
                let row = Row {
                    stored: Stored {
                        lifetime: HOUR,
                        left,
                    },
                    endpoint,
                    rejects,
                    end: if is_dead { End::NeedsLogin } else { end },
                    ..ROW
                };
                four(row, EIGHT, calls(held))
            })
        })
        .collect()
}

/// A chain over login a, login b and login a again: one request, then 8
/// parallel. A request that spent a token call on login a can spend more when
/// it comes back to it.
fn chain_rows() -> Vec<Row> {
    use Endpoint::{Answers, Mints, Refuses};
    use Rejects::{EveryToken, EveryTokenUnnamed, Nothing};
    #[rustfmt::skip]
    let table = [
        (Mints, EveryToken, HOUR, HOUR, calls([1, 1, 1, 1]), End::Paused),
        (Mints, EveryToken, HOUR, SHORT, calls([1, 1, 1, 1]), End::Paused),
        (Mints, EveryTokenUnnamed, HOUR, HOUR, calls([2, 2, 2, 2]), End::Failing),
        (Mints, EveryTokenUnnamed, HOUR, SHORT, calls([2, 2, 2, 2]), End::Failing),
        (Mints, EveryToken, 240, HOUR, calls([2, 2, 2, 2]), End::Paused),
        (Mints, EveryToken, 240, SHORT, calls([2, 2, 2, 2]), End::Paused),
        (Mints, EveryTokenUnnamed, 240, HOUR, calls([3, 3, 3, 3]), End::Failing),
        (Mints, EveryTokenUnnamed, 240, SHORT, calls([3, 3, 3, 3]), End::Failing),
        (Answers(503), Nothing, 240, HOUR, calls([1, 1, 1, 1]), End::Failing),
        (Answers(400), Nothing, 240, HOUR, calls([2, 2, 16, 16]), End::Failing),
        (Refuses, Nothing, 240, HOUR, calls([1, 1, 8, 8]), End::Paused),
        (Answers(503), EveryToken, HOUR, HOUR, calls([1, 1, 1, 1]), End::Failing),
        (Answers(400), EveryToken, HOUR, HOUR, calls([1, 1, 8, 8]), End::Failing),
        (Refuses, EveryToken, HOUR, HOUR, calls([1, 1, 8, 8]), End::NeedsLogin),
    ];
    table
        .into_iter()
        .flat_map(|(endpoint, rejects, left, lifetime, calls, end)| {
            let row = Row {
                stored: Stored {
                    lifetime: HOUR,
                    left,
                },
                endpoint,
                rejects,
                lifetime,
                model: "chain",
                end,
                ..ROW
            };
            four(row, [Traffic::InTurn(1), Traffic::Parallel(8)], calls)
        })
        .collect()
}

/// Run every row and fail on those over their limits. In real time a count
/// varies and now and then doubles, so each row runs five times there and is
/// over when most of its runs are: that shows a shift of the usual count, not
/// a rare high one. All five counts are printed with a failure.
async fn assert_no_faults<T, F>(rows: Vec<T>, clock: Clock, fault: impl Fn(T) -> F + Send + Sync)
where
    T: Copy + Send + Sync,
    F: Future<Output = (usize, Option<String>)> + Send,
{
    let (rounds, at_once) = match clock {
        Clock::Held => (1, 1),
        Clock::Wall => (5, 8),
    };
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let runs = (0..rounds).flat_map(|_| rows.iter().copied().enumerate());
    let results: Vec<_> = futures::stream::iter(runs)
        .map(|(row, input)| {
            let run = Box::pin(fault(input));
            async move { (row, run.await) }
        })
        .buffer_unordered(at_once)
        .collect()
        .await;
    let mut by_row = BTreeMap::<usize, (Vec<usize>, Vec<String>)>::new();
    for (row, (calls, fault)) in results {
        let (counts, faults) = by_row.entry(row).or_default();
        counts.push(calls);
        faults.extend(fault);
    }
    let over: Vec<String> = by_row
        .into_values()
        .filter(|(_, faults)| faults.len() > rounds / 2)
        .map(|(counts, faults)| format!("token calls {counts:?}\n  {}", faults.join("\n  ")))
        .collect();
    assert!(over.is_empty(), "\n{}", over.join("\n"));
}

async fn assert_within_limits(rows: Vec<Row>, clock: Clock) {
    assert_no_faults(rows, clock, |row| row.fault(clock)).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_login_whose_tokens_are_accepted_is_served_within_its_token_calls() {
    assert_within_limits(healthy_rows(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_login_whose_every_token_is_rejected_is_set_aside_within_its_token_calls() {
    assert_within_limits(rejected_rows(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_failing_token_endpoint_is_called_within_the_limit() {
    assert_within_limits(failing_endpoint_rows(), Clock::Held).await;
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_chain_that_comes_back_to_a_login_stays_within_its_token_calls() {
    assert_within_limits(chain_rows(), Clock::Held).await;
}

/// The whole table in real time with the real file watcher. The limits here
/// are the largest counts of 12 rounds on an idle machine. It can show that
/// the usual count of a row went up, not that a rare high count became more
/// likely; the limits that hold are those on the held clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
#[ignore = "real time, needs a quiet machine; see docs/DEVELOPMENT.md \"Explicit runs\""]
async fn every_row_stays_within_its_token_calls_in_real_time() {
    let rows = [
        healthy_rows(),
        rejected_rows(),
        failing_endpoint_rows(),
        chain_rows(),
    ];
    assert_within_limits(rows.concat(), Clock::Wall).await;
}
