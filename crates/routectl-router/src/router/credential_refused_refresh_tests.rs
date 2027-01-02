//! A request whose seat draws a 401 and then has its refresh token refused
//! marks the seat unusable under the admission's credential generation and
//! walks on to the next target. A probe, and a refusal a reload has overtaken,
//! get the refresh error at once and mark nothing. Driven through every
//! dispatch surface, because each walks its own chain.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use routectl_core::{EligibilityReason, Error, UpstreamReason};

use super::super::credential_park_dispatch_tests::{
    Hold, INVALID, RefreshErr, ScriptedProvider, Step, Surface, chain_router, chain_router_with,
    dispatch, dispatch_err, oauth_chain_router, park_reason, request,
};
use super::super::{AliasValue, Router, RouterOptions};
use crate::runtime_state::UnusableCause;

const SURFACES: [Surface; 3] = [Surface::Complete, Surface::Stream, Surface::CountTokens];
const REFUSED: Option<RefreshErr> = Some(INVALID);
const MARK_EVENT: &str = "seat_unusable";

fn unusable_cause(router: &Router, state_key: &str) -> Option<UnusableCause> {
    router
        .gate_status_for_tests(state_key)
        .credential_unusable
        .map(|mark| mark.cause)
}

fn refused_seat(id: &str, refresh: Option<RefreshErr>) -> Arc<ScriptedProvider> {
    ScriptedProvider::with_refresh(id, &[Step::Reject(401, None)], refresh)
}

fn is_unusable_refusal(err: Option<&Error>) -> bool {
    matches!(
        err,
        Some(Error::LocallyUnavailable {
            reason: EligibilityReason::CredentialUnusable,
            retry_after: None,
            ..
        })
    )
}

#[tokio::test]
async fn a_refused_refresh_marks_the_seat_unusable_and_the_next_seat_serves() {
    for surface in SURFACES {
        // Arrange
        let primary = refused_seat("p-a", REFUSED);
        let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
        let router = chain_router(primary.clone(), sibling.clone(), false);

        // Act
        let (served, events) = routectl_testkit::with_capture(Box::pin(dispatch(
            &router,
            surface,
            request(None, false),
        )))
        .await;
        let served_again = dispatch(&router, surface, request(None, false)).await;

        // Assert
        let label = format!("{surface:?}");
        assert!(served, "{label}: the sibling serves the first request");
        assert!(served_again, "{label}: the sibling serves the next request");
        assert_eq!(
            unusable_cause(&router, "m-a"),
            Some(UnusableCause::Revoked),
            "{label}"
        );
        assert_eq!(park_reason(&router, "m-a"), None, "{label}: no park");
        assert_eq!(primary.calls.load(Ordering::SeqCst), 1, "{label}");
        assert_eq!(primary.refreshes.load(Ordering::SeqCst), 1, "{label}");
        assert_eq!(sibling.calls.load(Ordering::SeqCst), 2, "{label}");
        let warns: Vec<(Option<&str>, Option<&str>, Option<&str>)> = events
            .iter()
            .filter(|e| e.level == tracing::Level::WARN)
            .map(|e| (e.field("event"), e.field("account"), e.field("cause")))
            .collect();
        assert_eq!(
            warns,
            [(Some(MARK_EVENT), Some("#p-a"), Some("revoked"))],
            "{label}: one WARN at the transition"
        );
    }
}

#[tokio::test]
async fn a_refused_refresh_on_the_only_seat_answers_credential_unusable() {
    for surface in SURFACES {
        // Arrange
        let primary = refused_seat("p-a", REFUSED);
        let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
        let router = chain_router_with(primary, sibling.clone(), false, |config| {
            config
                .aliases
                .insert("alias".into(), AliasValue::Chain(vec!["m-a".into()]));
        });

        // Act
        let err = dispatch_err(&router, surface, request(None, false)).await;

        // Assert
        assert!(is_unusable_refusal(err.as_ref()), "{surface:?}: {err:?}");
        assert_eq!(sibling.calls.load(Ordering::SeqCst), 0, "{surface:?}");
    }
}

#[tokio::test]
async fn a_refused_refresh_is_about_a_login_only_on_a_login_seat() {
    for surface in SURFACES {
        for (is_login, build) in [
            (true, oauth_chain_router as fn(_, _) -> Router),
            (false, |primary, sibling| {
                chain_router(primary, sibling, false)
            }),
        ] {
            // Arrange
            let primary = refused_seat("p-a", REFUSED);
            let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
            let router = build(primary, sibling);
            let mut only_primary = request(None, false);
            only_primary.model = "m-a".into();

            // Act
            let err = dispatch_err(&router, surface, only_primary).await;

            // Assert
            assert!(is_unusable_refusal(err.as_ref()), "{surface:?}: {err:?}");
            assert_eq!(
                err.is_some_and(|err| err.is_stored_login_failure()),
                is_login,
                "{surface:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_refused_refresh_with_fallbacks_disabled_stops_the_walk() {
    // Arrange
    let primary = refused_seat("p-a", REFUSED);
    let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
    let router = chain_router(primary, sibling.clone(), false);
    let mut opts = RouterOptions::new();
    opts.disable_fallbacks = true;

    // Act
    let dispatched = router
        .complete_with_options(request(None, false), opts)
        .await;

    // Assert
    let err = dispatched.result.err();
    assert!(is_unusable_refusal(err.as_ref()), "{err:?}");
    assert_eq!(sibling.calls.load(Ordering::SeqCst), 0);
    assert_eq!(unusable_cause(&router, "m-a"), Some(UnusableCause::Revoked));
}

#[tokio::test]
async fn a_probe_with_a_refused_refresh_gets_the_refresh_error_and_marks_nothing() {
    for surface in SURFACES {
        // Arrange
        let primary = refused_seat("p-a", REFUSED);
        let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
        let router = chain_router(primary.clone(), sibling.clone(), false);

        // Act
        let err = dispatch_err(&router, surface, request(Some(1), false)).await;

        // Assert
        assert_eq!(primary.refreshes.load(Ordering::SeqCst), 1, "{surface:?}");
        let is_refresh_error = matches!(
            err,
            Some(Error::Credential {
                reason: UpstreamReason::CredentialInvalid,
                ..
            })
        );
        assert!(is_refresh_error, "{surface:?}: {err:?}");
        assert_eq!(unusable_cause(&router, "m-a"), None, "{surface:?}");
        assert_eq!(park_reason(&router, "m-a"), None, "{surface:?}");
        assert_eq!(sibling.calls.load(Ordering::SeqCst), 0, "{surface:?}");
    }
}

/// What ends the credential an attempt was admitted under.
#[derive(Clone, Copy, Debug)]
enum Overtaker {
    Reset,
    LoginFoundMissing,
}

#[tokio::test]
async fn a_refused_refresh_admitted_before_a_reset_or_a_logout_marks_nothing() {
    for surface in SURFACES {
        for (overtaken_by, expected) in [
            (Some(Overtaker::Reset), None),
            (
                Some(Overtaker::LoginFoundMissing),
                Some(UnusableCause::NotLoggedIn),
            ),
            (None, Some(UnusableCause::Revoked)),
        ] {
            // Arrange: the seat is usable at admission; the attempt is held
            // inside the upstream call.
            let hold = Arc::new(Hold::default());
            let primary =
                ScriptedProvider::held("p-a", &[Step::Reject(401, None)], REFUSED, hold.clone());
            let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
            let router = chain_router(primary, sibling.clone(), false);
            let account = router
                .account_for_state_key_in_tests("m-a")
                .expect("an account");

            // Act: a reset, or a logout, lands while the attempt is in flight, then the
            // attempt's 401 comes back and its refresh is refused.
            let in_flight = dispatch(&router, surface, request(None, false));
            let resetter = async {
                hold.entered.notified().await;
                match overtaken_by {
                    Some(Overtaker::Reset) => {
                        router.lift_parks_for_entry_change_for_tests("p-a");
                    }
                    Some(Overtaker::LoginFoundMissing) => router.settle_login_marks(
                        &BTreeMap::from([(account, Some(UnusableCause::NotLoggedIn))]),
                        &BTreeSet::new(),
                    ),
                    None => {}
                }
                hold.release.notify_one();
            };
            let (served, ()) = tokio::join!(in_flight, resetter);

            // Assert
            let label = format!("{surface:?} {overtaken_by:?}");
            let is_overtaken = overtaken_by.is_some();
            assert_eq!(unusable_cause(&router, "m-a"), expected, "{label}");
            assert_eq!(served, !is_overtaken, "{label}: only a mark walks on");
            let expected_sibling = usize::from(!is_overtaken);
            assert_eq!(
                sibling.calls.load(Ordering::SeqCst),
                expected_sibling,
                "{label}"
            );
        }
    }
}

#[tokio::test]
async fn count_tokens_walks_past_an_unusable_seat_and_refuses_when_every_seat_is_unusable() {
    // (case, mark the sibling too)
    let rows = [
        ("first seat unusable", false),
        ("every seat unusable", true),
    ];
    for (case, both) in rows {
        // Arrange
        let primary = ScriptedProvider::new("p-a", &[Step::Ok]);
        let sibling = ScriptedProvider::new("p-b", &[Step::Ok]);
        let router = chain_router(primary.clone(), sibling.clone(), false);
        let mut marked = vec!["m-a"];
        if both {
            marked.push("m-b");
        }
        for key in marked {
            assert!(router.mark_credential_unusable_for_tests(key, UnusableCause::Revoked));
        }

        // Act
        let counted = router.count_tokens(request(None, false)).await;

        // Assert
        assert_eq!(primary.calls.load(Ordering::SeqCst), 0, "{case}");
        if both {
            let err = counted.err();
            assert!(is_unusable_refusal(err.as_ref()), "{case}: {err:?}");
            assert_eq!(sibling.calls.load(Ordering::SeqCst), 0, "{case}");
        } else {
            assert_eq!(counted.ok().map(|c| c.input_tokens), Some(7), "{case}");
            assert_eq!(sibling.calls.load(Ordering::SeqCst), 1, "{case}");
        }
    }
}
