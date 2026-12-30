//! A stored login that cannot be renewed for a passing reason, after a 401 or
//! before the request could be sent: the walk goes on to the pool's next
//! login, then to the next model, on every surface. The login stays in
//! service, the failure is ranked like any other error of a dialed target, and
//! the log names it and the next step once per target.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use routectl_core::{Error, UpstreamReason};
use routectl_testkit::{CapturedEvent, with_capture};

use super::super::credential_park_dispatch_tests::{
    self as seats, INVALID, RefreshErr, ScriptedProvider, chain_router, chain_router_with,
    dispatch, dispatch_err, oauth_chain_router, park_reason, pool_then_sibling_router, request,
};
use super::super::{AliasValue, Router, RouterOptions};
use super::exit_tests::{
    Entry, Leg, MESSAGE_SURFACES, OUTAGE, SERVES, Step, Surface, UNREPRESENTABLE, dialed, expired,
    plain_request, refused_by_router, walk,
};
use crate::class_policy::ConfigFailureClass;
use crate::config::ProviderRuntimePolicy;

const SURFACES: [Surface; 3] = [Surface::Complete, Surface::Stream, Surface::Count];
const SEAT_SURFACES: [seats::Surface; 3] = [
    seats::Surface::Complete,
    seats::Surface::Stream,
    seats::Surface::CountTokens,
];
const PASSING: Option<RefreshErr> = Some(None);
const EXPIRED: RefreshErr = Some(UpstreamReason::CredentialExpired);

fn outage() -> Error {
    Error::StoredLogin("renewal outage".into())
}

const fn rejected(entry: Entry) -> Leg {
    Leg {
        entry,
        script: &[Step::Fails(expired)],
    }
}

/// Dialed with a 401, and its renewal fails.
const LOGIN: Leg = rejected(Entry::FailedRenewal(outage));
/// Its token is due and cannot be renewed, so nothing is sent.
const DUE_LOGIN: Leg = dialed(&[Step::Fails(outage)]);
const HANGING_LOGIN: Leg = rejected(Entry::HangingRenewal);
const REFUSED_LOGIN: Leg = rejected(Entry::RefusedLogin);
const PARKED: Leg = refused_by_router(Entry::ParkedLogin);
const BAD_REQUEST: Leg = dialed(&[Step::Fails(|| Error::upstream("scripted", 400, "bad"))]);
const LIMITED: Leg = dialed(&[Step::Fails(|| Error::upstream("scripted", 429, "slow"))]);
const REJECTED: Leg = dialed(&[Step::Fails(expired)]);

const RENEWAL_ERROR: &str = r#"StoredLogin("renewal outage")"#;
const RETURNED_RENEWAL_ERROR: &str = r#"other StoredLogin("renewal outage")"#;

#[tokio::test]
async fn a_login_that_cannot_be_renewed_leaves_the_request_to_the_next_target() {
    for surface in SURFACES {
        for (case, login, renewals) in [
            ("after a 401", LOGIN, 1),
            ("before the request was sent", DUE_LOGIN, 0),
        ] {
            let out = walk(&[login, SERVES], surface, plain_request(), 1, false).await;

            let case = format!("{surface:?} {case}");
            assert_eq!(out.returned, "served", "{case}");
            assert_eq!(out.calls, [1, 1], "{case}");
            assert_eq!(out.renewals, [renewals, 0], "{case}");
            assert_eq!(out.walked_past(), [("t0", RENEWAL_ERROR)], "{case}");
            assert_eq!(out.exhausted(), [], "{case}");
        }
    }
}

/// The attempt went out, so it counts as sent, and what is observed of it is the
/// login's failure and not the upstream's 401.
#[tokio::test]
async fn the_observed_failure_is_the_logins_and_not_the_upstream_401() {
    // Arrange
    let router = oauth_chain_router(failing_login("p-a"), serving("p-b"));

    // Act
    let request = router.complete_with_options(request(None, false), RouterOptions::new());
    let (dispatched, events) = with_capture(Box::pin(request)).await;

    // Assert
    assert!(dispatched.result.is_ok());
    assert_eq!(dispatched.meta.attempt_count, 2);
    let decisions: Vec<_> = events
        .iter()
        .filter(|event| event.message == "router failure class decision")
        .map(|event| {
            let field = |name| event.field(name).unwrap_or("absent");
            (field("provider"), field("original_class"), field("status"))
        })
        .collect();
    assert_eq!(decisions, [("p-a", "auth", "None")]);
}

/// `(name, chain, returned error, its status, returned_from, refusal)`.
type RankRow = (
    &'static str,
    &'static [Leg],
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

#[tokio::test]
async fn with_no_target_left_the_ranking_picks_and_the_warn_predicts_it() {
    const THIS: &str = "this_attempt";
    const EARLIER: &str = "earlier_attempt";
    const LOGIN_ERROR: &str = RETURNED_RENEWAL_ERROR;
    #[rustfmt::skip]
    let rows: [RankRow; 11] = [
        ("alone", &[LOGIN], LOGIN_ERROR, "None", THIS, "absent"),
        ("before a 400", &[LOGIN, BAD_REQUEST], "upstream 400", "Some(400)", THIS, "absent"),
        ("after a 400", &[BAD_REQUEST, LOGIN], "upstream 400", "Some(400)", EARLIER, "absent"),
        ("before a 429", &[LOGIN, LIMITED], "upstream 429", "Some(429)", THIS, "absent"),
        ("after a 429", &[LIMITED, LOGIN], LOGIN_ERROR, "None", THIS, "absent"),
        ("before a 503", &[LOGIN, OUTAGE], "upstream 503", "Some(503)", THIS, "absent"),
        ("after a 503", &[OUTAGE, LOGIN], LOGIN_ERROR, "None", THIS, "absent"),
        ("before a refusal", &[LOGIN, UNREPRESENTABLE], LOGIN_ERROR, "None", EARLIER, "unrepresentable"),
        ("after a refusal", &[UNREPRESENTABLE, LOGIN], LOGIN_ERROR, "None", THIS, "unrepresentable"),
        ("due, before a 429", &[DUE_LOGIN, LIMITED], "upstream 429", "Some(429)", THIS, "absent"),
        ("every login", &[LOGIN, DUE_LOGIN, LOGIN], LOGIN_ERROR, "None", THIS, "absent"),
    ];
    for surface in MESSAGE_SURFACES {
        for (name, legs, returned, status, from, refusal) in rows {
            let out = walk(legs, surface, plain_request(), 1, false).await;

            let case = format!("{surface:?} {name}");
            let last = ["t0", "t1", "t2"][legs.len() - 1];
            assert_eq!(out.returned, returned, "{case}");
            assert_eq!(out.calls, vec![1; legs.len()], "{case}");
            assert_eq!(out.exhausted(), [(last, from, refusal)], "{case}");
            assert_eq!(out.predicted_status(), Some(status), "{case}");
        }
    }
}

/// A token count ends on the later target's own error, except a refusal and a
/// parked login, which never replace the login's error.
#[tokio::test]
async fn a_token_count_past_a_failed_renewal_returns_what_the_ranking_picks() {
    let rows: [(&str, &[Leg], &str, &[usize]); 6] = [
        ("alone", &[LOGIN], RETURNED_RENEWAL_ERROR, &[1]),
        ("then 429", &[LOGIN, LIMITED], "upstream 429", &[1, 1]),
        ("then 503", &[LOGIN, OUTAGE], "upstream 503", &[1, 1]),
        (
            "due, then 503",
            &[DUE_LOGIN, OUTAGE],
            "upstream 503",
            &[1, 1],
        ),
        (
            "then a refusal",
            &[LOGIN, UNREPRESENTABLE],
            RETURNED_RENEWAL_ERROR,
            &[1, 1],
        ),
        (
            "then a parked login",
            &[LOGIN, PARKED],
            RETURNED_RENEWAL_ERROR,
            &[1, 0],
        ),
    ];
    for (name, legs, returned, calls) in rows {
        let out = walk(legs, Surface::Count, plain_request(), 1, false).await;

        assert_eq!(out.returned, returned, "{name}");
        assert_eq!(out.calls, calls, "{name}");
    }
}

/// `REJECTED` is renewed and rejected again, so it is dialed twice.
#[tokio::test]
async fn a_later_401_is_returned_and_a_parked_login_is_not() {
    for surface in MESSAGE_SURFACES {
        for (legs, returned, calls) in [
            ([LOGIN, REJECTED], "upstream 401", [1, 2]),
            ([LOGIN, PARKED], RETURNED_RENEWAL_ERROR, [1, 0]),
        ] {
            let out = walk(&legs, surface, plain_request(), 1, false).await;

            assert_eq!(out.returned, returned, "{surface:?}");
            assert_eq!(out.calls, calls, "{surface:?} {returned}");
        }
    }
}

/// Both outcomes of a renewal in one chain: the one that merely failed is a
/// dialed target's error, so it outranks the refused login.
#[tokio::test]
async fn a_failed_renewal_outranks_a_refused_one_in_either_order() {
    for surface in SURFACES {
        for legs in [[LOGIN, REFUSED_LOGIN], [REFUSED_LOGIN, LOGIN]] {
            let out = walk(&legs, surface, plain_request(), 1, false).await;

            assert_eq!(out.returned, RETURNED_RENEWAL_ERROR, "{surface:?}");
            assert_eq!(out.calls, [1, 1], "{surface:?}");
        }
    }
}

#[tokio::test]
async fn a_failed_renewal_with_fallbacks_disabled_ends_the_request() {
    for surface in MESSAGE_SURFACES {
        for login in [LOGIN, DUE_LOGIN] {
            let out = walk(&[login, SERVES], surface, plain_request(), 1, true).await;

            assert_eq!(out.returned, RETURNED_RENEWAL_ERROR, "{surface:?}");
            assert_eq!(out.calls, [1, 0], "{surface:?}");
            assert_eq!(out.walked_past(), [], "{surface:?}");
        }
    }
}

/// Only a stored login's own failure passes. An error of another kind from the
/// renewal is a fault of the config or of routectl and ends the request.
#[tokio::test]
async fn an_error_of_another_kind_from_the_renewal_ends_the_request() {
    type Row = (fn() -> Error, &'static str);
    let rows: [Row; 3] = [
        (
            || Error::Config("broken".into()),
            r#"other Config("broken")"#,
        ),
        (
            || Error::Internal("broken".into()),
            r#"other Internal("broken")"#,
        ),
        (|| Error::Auth("broken".into()), r#"other Auth("broken")"#),
    ];
    for surface in SURFACES {
        for (make, returned) in rows {
            let legs = [LOGIN, rejected(Entry::FailedRenewal(make)), SERVES];

            let out = walk(&legs, surface, plain_request(), 1, false).await;

            assert_eq!(out.returned, returned, "{surface:?}");
            assert_eq!(out.calls, [1, 1, 0], "{surface:?} {returned}");
        }
    }
}

/// The renewal never answers. The wait takes a deadline of the attempt's
/// length, and the walk goes on.
#[tokio::test(start_paused = true)]
async fn a_renewal_that_hangs_is_waited_for_until_the_deadline() {
    for surface in SURFACES {
        let started = tokio::time::Instant::now();
        let request = Box::pin(walk(
            &[HANGING_LOGIN, SERVES],
            surface,
            plain_request(),
            1,
            false,
        ));

        let out = tokio::time::timeout(Duration::from_mins(1), request).await;

        let out = out.unwrap_or_else(|_| panic!("{surface:?}: the wait has no end"));
        assert_eq!(out.returned, "served", "{surface:?}");
        assert_eq!(out.calls, [1, 1], "{surface:?}");
        assert_eq!(out.renewals, [1, 0], "{surface:?}");
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(200) && waited < Duration::from_millis(400),
            "{surface:?}: one deadline of 200 ms, waited {waited:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Logins, pools, repeated seats and probes
// ---------------------------------------------------------------------------

fn failing_login(id: &str) -> Arc<ScriptedProvider> {
    ScriptedProvider::with_refresh(id, &[seats::Step::Reject(401, None)], PASSING)
}

fn serving(id: &str) -> Arc<ScriptedProvider> {
    ScriptedProvider::new(id, &[seats::Step::Ok])
}

fn calls(provider: &ScriptedProvider) -> usize {
    provider.calls.load(Ordering::SeqCst)
}

fn renewals(provider: &ScriptedProvider) -> usize {
    provider.refreshes.load(Ordering::SeqCst)
}

fn is_in_service(router: &Router, state_key: &str) -> bool {
    park_reason(router, state_key).is_none()
        && router
            .gate_status_for_tests(state_key)
            .credential_unusable
            .is_none()
}

/// The provider and the message of each walk-on line, in order.
fn walk_on_lines(events: &[CapturedEvent]) -> Vec<(&str, &str)> {
    events
        .iter()
        .filter_map(|event| {
            let step = match event.message.as_str() {
                "fallback to next" => "next",
                message if message.starts_with("chain exhausted") => "exhausted",
                _ => return None,
            };
            Some((event.field("provider").unwrap_or("absent"), step))
        })
        .collect()
}

#[tokio::test]
async fn the_login_stays_in_service_and_the_next_request_tries_it_again() {
    for surface in SEAT_SURFACES {
        // Arrange
        let steps = [seats::Step::Reject(401, INVALID), seats::Step::Ok];
        let primary = ScriptedProvider::with_refresh("p-a", &steps, PASSING);
        let sibling = serving("p-b");
        let router = oauth_chain_router(primary.clone(), sibling.clone());

        // Act
        let first = dispatch(&router, surface, request(None, false)).await;
        let in_service = is_in_service(&router, "m-a");
        let second = dispatch(&router, surface, request(None, false)).await;

        // Assert
        assert!(first && second, "{surface:?}");
        assert!(in_service, "{surface:?}: neither parked nor marked");
        assert_eq!(
            (calls(&primary), calls(&sibling)),
            (2, 1),
            "{surface:?}: the login itself serves the second request"
        );
    }
}

/// A breaker that opens after one failure stays closed.
#[tokio::test]
async fn a_failed_renewal_is_no_debit_at_the_breaker() {
    for surface in SEAT_SURFACES {
        // Arrange
        let primary = failing_login("p-a");
        let router = chain_router_with(primary.clone(), serving("p-b"), false, |config| {
            let entry = config.providers["p-a"].clone();
            let runtime = ProviderRuntimePolicy {
                circuit_failures: Some(1),
                ..Default::default()
            };
            config
                .providers
                .insert("p-a".into(), entry.with_runtime(runtime));
        });

        // Act
        for _ in 0..3 {
            dispatch(&router, surface, request(None, false)).await;
        }

        // Assert
        assert_eq!(calls(&primary), 3, "{surface:?}: never held back");
    }
}

/// The renewal was tried and failed, so the rejected token is all a retry
/// could send, however many retries the class allows.
#[tokio::test]
async fn a_failed_renewal_is_not_followed_by_a_retry_with_the_rejected_token() {
    for surface in SEAT_SURFACES {
        // Arrange
        let primary = failing_login("p-a");
        let router = chain_router_with(primary.clone(), serving("p-b"), false, |config| {
            config.retry.classes.insert(ConfigFailureClass::Auth, 3);
        });

        // Act
        let served = dispatch(&router, surface, request(None, false)).await;

        // Assert
        assert!(served, "{surface:?}");
        assert_eq!((calls(&primary), renewals(&primary)), (1, 1), "{surface:?}");
    }
}

/// How many of the pool's logins cannot be renewed, whether the request is an
/// availability probe, and what that comes to.
struct PoolRow {
    failing: usize,
    is_probe: bool,
    served: bool,
    sibling_calls: usize,
    lines: &'static [(&'static str, &'static str)],
}

#[tokio::test]
async fn a_pool_offers_its_next_login_then_the_next_model_and_a_probe_never_the_model() {
    #[rustfmt::skip]
    let rows = [
        PoolRow { failing: 1, is_probe: false, served: true, sibling_calls: 0, lines: &[("pool-a", "next")] },
        PoolRow { failing: 2, is_probe: false, served: true, sibling_calls: 1, lines: &[("pool-a", "next"), ("pool-b", "next")] },
        PoolRow { failing: 1, is_probe: true, served: true, sibling_calls: 0, lines: &[("pool-a", "next")] },
        PoolRow { failing: 2, is_probe: true, served: false, sibling_calls: 0, lines: &[("pool-a", "next"), ("pool-b", "exhausted")] },
    ];
    for surface in SEAT_SURFACES {
        for row in &rows {
            // Arrange
            let second = if row.failing == 2 {
                failing_login("pool-b")
            } else {
                serving("pool-b")
            };
            let pool = [failing_login("pool-a"), second];
            let sibling = serving("p-b");
            let router = pool_then_sibling_router(pool.clone(), sibling.clone());
            let max_tokens = row.is_probe.then_some(1);

            // Act
            let request = Box::pin(dispatch(&router, surface, request(max_tokens, false)));
            let (served, events) = with_capture(request).await;

            // Assert
            let case = format!("{surface:?} failing={} probe={}", row.failing, row.is_probe);
            assert_eq!(served, row.served, "{case}");
            assert_eq!([calls(&pool[0]), calls(&pool[1])], [1, 1], "{case}");
            assert_eq!(calls(&sibling), row.sibling_calls, "{case}");
            assert_eq!(walk_on_lines(&events), row.lines, "{case}");
        }
    }
}

#[tokio::test]
async fn a_probe_whose_model_has_no_other_login_gets_the_login_error() {
    for surface in SEAT_SURFACES {
        // Arrange
        let sibling = serving("p-b");
        let router = chain_router(failing_login("p-a"), sibling.clone(), false);

        // Act
        let request = Box::pin(dispatch_err(&router, surface, request(Some(1), false)));
        let (err, events) = with_capture(request).await;

        // Assert
        assert!(
            matches!(err, Some(Error::StoredLogin(_))),
            "{surface:?}: {err:?}"
        );
        assert_eq!(calls(&sibling), 0, "{surface:?}");
        let lines = walk_on_lines(&events);
        assert_eq!(lines, [("p-a", "exhausted")], "{surface:?}");
    }
}

#[tokio::test]
async fn a_chain_that_names_the_same_target_twice_dials_it_once() {
    for surface in SEAT_SURFACES {
        // Arrange
        let logins = [failing_login("p-a"), failing_login("p-b")];
        let [primary, sibling] = logins.clone();
        let router = chain_router_with(primary, sibling, false, |config| {
            let chain = ["m-a", "m-b", "m-a"].map(String::from).to_vec();
            config
                .aliases
                .insert("alias".into(), AliasValue::Chain(chain));
        });

        // Act
        let request = Box::pin(dispatch(&router, surface, request(None, false)));
        let (served, events) = with_capture(request).await;

        // Assert
        assert!(!served, "{surface:?}");
        for login in &logins {
            assert_eq!((calls(login), renewals(login)), (1, 1), "{surface:?}");
        }
        assert_eq!(
            walk_on_lines(&events),
            [("p-a", "next"), ("p-b", "exhausted")],
            "{surface:?}: the repeated target is no next one"
        );
    }
}

/// `(renewal failure, whether the walk goes on)`, one for each exit.
const EXITS: [(RefreshErr, bool); 3] = [(None, true), (INVALID, true), (EXPIRED, false)];

#[tokio::test]
async fn every_failed_renewal_frees_the_half_open_slot_it_held() {
    for surface in SEAT_SURFACES {
        for (failure, walks_on) in EXITS {
            // Arrange
            let unauthorized = [seats::Step::Reject(401, None)];
            let primary = ScriptedProvider::with_refresh("p-a", &unauthorized, Some(failure));
            let router = chain_router(primary.clone(), serving("p-b"), false);
            assert!(router.force_open_breaker("m-a", Duration::ZERO));

            // Act
            let served = dispatch(&router, surface, request(None, false)).await;

            // Assert
            let case = format!("{surface:?} {failure:?}");
            assert_eq!(served, walks_on, "{case}");
            assert_eq!(calls(&primary), 1, "{case}: the test request ran");
            let slot = router.state.get("m-a").expect("a state slot");
            assert!(!slot.lock().half_open_probe_in_flight(), "{case}");
        }
    }
}
