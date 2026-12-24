//! The generic 401 refresh-and-retry spends its one redial only where a
//! refresh could help: an untyped 401 or one typed as an expired credential
//! is refreshed and redialed once, while a 401 typed as an invalid credential
//! parks a static key after its single dial, since no refresh can fix a key
//! the upstream says was never valid. An OAuth seat's invalid access token is
//! refreshed and redialed once, and parks only when the redial is refused the
//! same way. A seat whose stored login cannot be renewed parks on the first
//! rejection. Driven through every dispatch surface.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use routectl_core::UpstreamReason;

use super::credential_park_dispatch_tests::{
    Hold, INVALID, RefreshErr, ScriptedProvider, Step, Surface, chain_router, dispatch,
    oauth_chain_router, park_reason, request,
};

const SURFACES: [Surface; 3] = [Surface::Complete, Surface::Stream, Surface::CountTokens];
/// Whether a request whose seat was just rejected goes on to the sibling. A
/// token count answers the rejection; only later counts skip the parked seat.
const fn rejection_walks(surface: Surface) -> bool {
    !matches!(surface, Surface::CountTokens)
}
const EXPIRED: Option<UpstreamReason> = Some(UpstreamReason::CredentialExpired);

/// What one request did to the first seat.
#[derive(Debug, PartialEq, Eq)]
struct SeatOutcome {
    dials: usize,
    refreshes: usize,
    park: Option<UpstreamReason>,
}

#[tokio::test]
async fn a_401_is_refreshed_and_redialed_once_unless_it_names_an_invalid_credential() {
    let cases = [
        (
            "untyped 401 then success",
            vec![Step::Reject(401, None), Step::Ok],
            SeatOutcome {
                dials: 2,
                refreshes: 1,
                park: None,
            },
        ),
        (
            "401 expired",
            vec![Step::Reject(401, EXPIRED)],
            SeatOutcome {
                dials: 2,
                refreshes: 1,
                park: EXPIRED,
            },
        ),
        (
            "401 invalid",
            vec![Step::Reject(401, INVALID)],
            SeatOutcome {
                dials: 1,
                refreshes: 0,
                park: INVALID,
            },
        ),
    ];
    for surface in SURFACES {
        for (name, script, expected) in &cases {
            // Arrange
            let primary = ScriptedProvider::new("p-a", script);
            let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
            let router = chain_router(primary.clone(), sibling, false);

            // Act
            dispatch(&router, surface, request(None, false)).await;

            // Assert
            let outcome = SeatOutcome {
                dials: primary.calls.load(Ordering::SeqCst),
                refreshes: primary.refreshes.load(Ordering::SeqCst),
                park: park_reason(&router, "m-a"),
            };
            assert_eq!(&outcome, expected, "{surface:?} {name}");
        }
    }
}

#[tokio::test]
async fn an_invalid_oauth_access_token_is_refreshed_and_redialed_once_before_it_parks() {
    let refused: Option<RefreshErr> = Some(INVALID);
    let transient: Option<RefreshErr> = Some(None);
    let cases = [
        (
            "invalid, refreshed, then success",
            vec![Step::Reject(401, INVALID), Step::Ok],
            None,
            SeatOutcome {
                dials: 2,
                refreshes: 1,
                park: None,
            },
        ),
        (
            "invalid, refreshed, invalid again",
            vec![Step::Reject(401, INVALID)],
            None,
            SeatOutcome {
                dials: 2,
                refreshes: 1,
                park: INVALID,
            },
        ),
        (
            "invalid, refresh fails transiently",
            vec![Step::Reject(401, INVALID)],
            transient,
            SeatOutcome {
                dials: 1,
                refreshes: 1,
                park: None,
            },
        ),
        (
            "invalid, refresh token refused",
            vec![Step::Reject(401, INVALID)],
            refused,
            SeatOutcome {
                dials: 1,
                refreshes: 1,
                park: None,
            },
        ),
    ];
    for surface in SURFACES {
        for (name, script, refresh_err, expected) in &cases {
            // Arrange
            let primary = ScriptedProvider::with_refresh("p-a", script, *refresh_err);
            let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
            let router = oauth_chain_router(primary.clone(), sibling);

            // Act
            dispatch(&router, surface, request(None, false)).await;

            // Assert
            let outcome = SeatOutcome {
                dials: primary.calls.load(Ordering::SeqCst),
                refreshes: primary.refreshes.load(Ordering::SeqCst),
                park: park_reason(&router, "m-a"),
            };
            assert_eq!(&outcome, expected, "{surface:?} {name}");
        }
    }
}

/// Each re-test dials the seat once more: a half-open claim left held by the
/// rejection before it would refuse the seat instead.
#[tokio::test]
async fn an_invalid_login_that_cannot_be_renewed_parks_after_one_dial_on_every_test() {
    for surface in SURFACES {
        // Arrange
        let primary = ScriptedProvider::not_renewable("p-a", &[Step::Reject(401, INVALID)], None);
        let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
        let router = oauth_chain_router(primary.clone(), sibling.clone());

        for tested in 1..=3 {
            // Act: the request that tests the seat, then one more.
            let served = [
                dispatch(&router, surface, request(None, false)).await,
                dispatch(&router, surface, request(None, false)).await,
            ];

            // Assert
            let label = format!("{surface:?} test {tested}");
            assert_eq!(served, [rejection_walks(surface), true], "{label}");
            assert_eq!(primary.calls.load(Ordering::SeqCst), tested, "{label}");
            let served_per_test = 1 + usize::from(rejection_walks(surface));
            assert_eq!(
                sibling.calls.load(Ordering::SeqCst),
                served_per_test * tested,
                "{label}"
            );
            assert_eq!(park_reason(&router, "m-a"), INVALID, "{label}");
            assert!(router.park_credential_for_tests(
                "m-a",
                UpstreamReason::CredentialInvalid,
                Instant::now()
            ));
        }
        assert_eq!(primary.refreshes.load(Ordering::SeqCst), 0, "{surface:?}");
    }
}

#[tokio::test]
async fn a_401_that_names_no_invalid_credential_still_asks_a_login_for_a_refresh() {
    for surface in SURFACES {
        for (name, reason) in [("unclassified", None), ("expired", EXPIRED)] {
            // Arrange
            let primary =
                ScriptedProvider::not_renewable("p-a", &[Step::Reject(401, reason)], None);
            let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
            let router = oauth_chain_router(primary.clone(), sibling);

            // Act
            let served = dispatch(&router, surface, request(None, false)).await;

            // Assert
            assert!(
                !served,
                "{surface:?} {name}: the refresh failure is surfaced"
            );
            assert_eq!(
                primary.refreshes.load(Ordering::SeqCst),
                1,
                "{surface:?} {name}"
            );
            assert_eq!(park_reason(&router, "m-a"), None, "{surface:?} {name}");
        }
    }
}

#[tokio::test]
async fn a_login_replaced_while_its_attempt_was_in_flight_is_dialed_once_more() {
    for surface in SURFACES {
        for (reset, dials, park) in [(true, 2, None), (false, 1, INVALID)] {
            // Arrange: the attempt is held inside the upstream call.
            let hold = Arc::new(Hold::default());
            let primary = ScriptedProvider::not_renewable(
                "p-a",
                &[Step::Reject(401, INVALID), Step::Ok],
                Some(hold.clone()),
            );
            let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
            let router = oauth_chain_router(primary.clone(), sibling);

            // Act: a credentials reload resets the account, then the old
            // token's rejection comes back.
            let in_flight = dispatch(&router, surface, request(None, false));
            let reloader = async {
                hold.entered.notified().await;
                if reset {
                    assert!(router.reset_credential_for_tests("m-a"));
                }
                hold.release.notify_one();
            };
            let (served, ()) = tokio::join!(in_flight, reloader);

            // Assert
            let label = format!("{surface:?} reset={reset}");
            assert_eq!(served, reset || rejection_walks(surface), "{label}");
            assert_eq!(primary.calls.load(Ordering::SeqCst), dials, "{label}");
            assert_eq!(park_reason(&router, "m-a"), park, "{label}");
        }
    }
}
