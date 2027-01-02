//! Several logins that are all rejected while none can be renewed. A request
//! walks through all of them, so each login is asked for once and none twice,
//! and the client waits for one token call after the other.

use super::rig::{POOL, TIMING, Timing};
use super::*;
use std::time::Duration;

const ALL_FIVE: [usize; 5] = [1; 5];
const NONE: [usize; 5] = [0; 5];
const FRESH: Stored = Stored::new(HOUR);
const EXPIRED: Stored = Stored {
    lifetime: HOUR,
    left: 0,
};
/// When a token call that gets no answer ends.
const LIMIT: Duration = Duration::from_secs(30);

/// The token calls of each login of [`POOL`] since the last look, and how long
/// the traffic took on the held clock.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    calls: [usize; 5],
    waited: Duration,
}

async fn send(rig: &Rig, traffic: Traffic, model: &str, streamed: bool) -> Seen {
    rig.world.calls_by_token.lock().unwrap().clear();
    let started = tokio::time::Instant::now();
    let answers = traffic.run(rig, model, streamed).await;
    let waited = started.elapsed();
    assert!(!rig.world.wire.is_stuck(), "the clock was held");
    let failed = answers
        .iter()
        .all(|answer| answer.as_deref() == Some("renewal failed"));
    assert!(failed, "{answers:?}");
    let calls = rig.world.calls_by_token.lock().unwrap();
    Seen {
        calls: POOL.map(|seat| calls.get(&format!("rt-{seat}")).copied().unwrap_or(0)),
        waited,
    }
}

async fn failing_rig(token_delay: Duration, stored: Stored) -> Rig {
    let row = Row {
        stored,
        endpoint: Endpoint::Unreachable,
        ..ROW
    };
    let timing = Timing {
        token_delay,
        ..TIMING
    };
    Rig::timed(timing, &row, Clock::Held).await
}

/// One request or 8 parallel ones, then one more within the pauses that the
/// failed calls left behind.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn each_login_of_a_rejected_pool_makes_one_token_call_and_none_during_its_pause() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    for streamed in [false, true] {
        for traffic in [Traffic::InTurn(1), Traffic::Parallel(8)] {
            // Arrange
            let rig = failing_rig(Duration::ZERO, FRESH).await;

            // Act
            let first = send(&rig, traffic, "pooled", streamed).await;
            let next = send(&rig, Traffic::InTurn(1), "pooled", streamed).await;

            // Assert
            let case = format!("streamed {streamed}, {traffic:?}");
            assert_eq!((first.calls, next.calls), (ALL_FIVE, NONE), "{case}");
        }
    }
}

/// Two models on two logins, 8 parallel requests and 8 more within the pauses.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn two_rejected_logins_make_one_token_call_each_however_many_requests_come() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    for streamed in [false, true] {
        // Arrange
        let rig = failing_rig(TIMING.token_delay, FRESH).await;

        // Act
        let first = send(&rig, Traffic::Parallel(8), "pair", streamed).await;
        let next = send(&rig, Traffic::Parallel(8), "pair", streamed).await;

        // Assert
        let calls = (first.calls, next.calls);
        assert_eq!(calls, ([1, 1, 0, 0, 0], NONE), "streamed {streamed}");
    }
}

/// A token call that gets no answer ends at its own limit, well before the
/// attempt's default deadline, and the walk then asks the next login: after a
/// rejection, and also when the token had expired before the request.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_client_waits_for_one_hanging_token_call_per_login() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    for (stored, upstream) in [(FRESH, TIMING.upstream_delay), (EXPIRED, Duration::ZERO)] {
        for streamed in [false, true] {
            for traffic in [Traffic::InTurn(1), Traffic::Parallel(8)] {
                // Arrange
                let rig = failing_rig(LIMIT, stored).await;

                // Act
                let seen = send(&rig, traffic, "pooled", streamed).await;

                // Assert
                let case = format!("{stored:?}, streamed {streamed}, {traffic:?}");
                assert_eq!(seen.calls, ALL_FIVE, "{case}");
                let waited = (LIMIT + upstream) * 5;
                let slack = Duration::from_millis(50);
                assert!(
                    seen.waited >= waited && seen.waited <= waited + slack,
                    "{case}: {seen:?}"
                );
            }
        }
    }
}

/// A second request while the first login's pause lasts makes no further call
/// for any login. One that comes once every login has been asked finds the
/// first pauses over and asks again.
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_second_request_asks_a_hanging_endpoint_again_only_after_the_pause() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    for streamed in [false, true] {
        for (gap_ms, calls) in [(30_200, ALL_FIVE), (150_600, [2; 5])] {
            // Arrange
            let rig = failing_rig(LIMIT, FRESH).await;
            let traffic = Traffic::Spaced {
                requests: 2,
                gap_ms,
            };

            // Act
            let seen = send(&rig, traffic, "pooled", streamed).await;

            // Assert
            assert_eq!(seen.calls, calls, "after {gap_ms} ms, streamed {streamed}");
        }
    }
}
