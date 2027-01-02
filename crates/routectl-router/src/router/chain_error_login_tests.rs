//! Which error the client gets when a target's login is dialed, answers 401
//! and has its refresh token refused: the unusable-credential refusal ranks
//! above every refusal raised before dialing and below every error another
//! dialed target answered. A login refused at the gate ranks as a gate
//! refusal.

use routectl_core::ChatRequest;

use super::exit_tests::{
    Entry, Leg, MESSAGE_SURFACES, OUTAGE, Step, Surface, TIMES_OUT, UNREPRESENTABLE, dialed,
    ending_refusals, expired, forced_tool_request, plain_request, refused_by_router,
    unrepresentable, walk, walking_refusals,
};

const LOGIN: Leg = Leg {
    entry: Entry::RefusedLogin,
    script: &[Step::Fails(expired)],
};
const UNUSABLE: Leg = refused_by_router(Entry::UnusableLogin);
const PARKED: Leg = refused_by_router(Entry::ParkedLogin);
/// Dialed with a 401, refreshed, then refuses to build the second attempt.
const HELD_401: Leg = dialed(&[Step::Fails(expired), Step::Fails(unrepresentable)]);

const SURFACES: [Surface; 3] = [Surface::Complete, Surface::Stream, Surface::Count];
const LOGIN_REFUSED: &str = "gate credential_unusable";

/// A target that refuses, the request that draws the refusal, and its token.
type Refusal = (Leg, fn() -> ChatRequest, &'static str);

/// The refusals a message request walks past.
fn walked_past() -> Vec<Refusal> {
    let mut rows: Vec<_> = walking_refusals()
        .into_iter()
        .map(|(entry, request, token)| (refused_by_router(entry), request, token))
        .collect();
    rows.push((UNREPRESENTABLE, plain_request, "unrepresentable"));
    rows
}

#[tokio::test]
async fn a_dialed_login_outranks_a_later_refusal_and_the_warn_predicts_it() {
    let mut rows: Vec<(Surface, Refusal)> = ending_refusals()
        .into_iter()
        .map(|(surface, leg, token)| (surface, (leg, plain_request as fn() -> _, token)))
        .collect();
    for surface in MESSAGE_SURFACES {
        rows.extend(walked_past().into_iter().map(|refusal| (surface, refusal)));
    }
    for (surface, (refusing, request, token)) in rows {
        let out = walk(&[LOGIN, refusing], surface, request(), 1, false).await;

        let case = format!("{surface:?} {token}");
        assert_eq!(out.returned, LOGIN_REFUSED, "{case}");
        assert_eq!(out.calls[0], 1, "{case}: the login was dialed once");
        assert_eq!(
            out.exhausted(),
            [("t1", "earlier_attempt", token)],
            "{case}"
        );
        assert_eq!(out.predicted_class(), Some("auth"), "{case}");
        assert_eq!(out.predicted_status(), Some("None"), "{case}");
    }
}

/// A refused strip is the one refusal a token count walks past; any other
/// ends it before a later login is dialed.
#[tokio::test]
async fn a_token_count_returns_a_dialed_login_on_either_side_of_a_refused_strip() {
    let stripped = refused_by_router(Entry::Stripped);
    for (legs, calls) in [([LOGIN, stripped], [1, 0]), ([stripped, LOGIN], [0, 1])] {
        let out = walk(&legs, Surface::Count, forced_tool_request(), 1, false).await;

        assert_eq!(out.returned, LOGIN_REFUSED, "calls {calls:?}");
        assert_eq!(out.calls, calls);
    }
}

#[tokio::test]
async fn a_dialed_login_outranks_an_earlier_refusal() {
    for surface in MESSAGE_SURFACES {
        for (refusing, request, token) in walked_past() {
            let out = walk(&[refusing, LOGIN], surface, request(), 1, false).await;

            let case = format!("{surface:?} {token}");
            assert_eq!(out.returned, LOGIN_REFUSED, "{case}");
            assert_eq!(out.calls[1], 1, "{case}: the login was dialed once");
        }
    }
}

#[tokio::test]
async fn a_dialed_login_that_outranks_a_refusal_keeps_the_wait_of_a_parked_one() {
    for surface in SURFACES {
        for legs in [
            [LOGIN, PARKED, UNREPRESENTABLE],
            [PARKED, LOGIN, UNREPRESENTABLE],
        ] {
            let out = walk(&legs, surface, plain_request(), 1, false).await;

            assert_eq!(
                out.returned, "gate credential_unusable with wait",
                "{surface:?}"
            );
        }
    }
}

/// `(name, chain, returned error)`, the same on every surface.
type Row = (&'static str, &'static [Leg], &'static str);

#[tokio::test(start_paused = true)]
async fn another_dialed_error_outranks_a_dialed_login() {
    let rows: [Row; 4] = [
        ("login, 503", &[LOGIN, OUTAGE], "upstream 503"),
        ("503, login", &[OUTAGE, LOGIN], "upstream 503"),
        ("login, timeout", &[LOGIN, TIMES_OUT], "upstream 0"),
        ("timeout, login", &[TIMES_OUT, LOGIN], "upstream 0"),
    ];
    for surface in SURFACES {
        for (name, legs, expected) in rows {
            let out = walk(legs, surface, plain_request(), 1, false).await;

            assert_eq!(out.returned, expected, "{surface:?} {name}");
        }
    }
}

/// A token count holds no error across a refresh, so it has none to rank.
#[tokio::test]
async fn a_held_error_outranks_a_dialed_login_and_the_warn_predicts_it() {
    for surface in MESSAGE_SURFACES {
        let out = walk(&[LOGIN, HELD_401], surface, plain_request(), 1, false).await;

        assert_eq!(out.returned, "upstream 401", "{surface:?}");
        assert_eq!(out.predicted_class(), Some("auth"), "{surface:?}");
        assert_eq!(out.predicted_status(), Some("Some(401)"), "{surface:?}");
    }
}

#[tokio::test]
async fn a_dialed_login_without_a_recorded_error_folds_with_the_gate_refusals() {
    let rows: [Row; 4] = [
        ("alone", &[LOGIN], LOGIN_REFUSED),
        ("then unusable", &[LOGIN, UNUSABLE], LOGIN_REFUSED),
        (
            "then parked",
            &[LOGIN, PARKED],
            "gate credential_unusable with wait",
        ),
        (
            "after parked",
            &[PARKED, LOGIN],
            "gate credential_unusable with wait",
        ),
    ];
    for surface in SURFACES {
        for (name, legs, expected) in rows {
            let out = walk(legs, surface, plain_request(), 1, false).await;

            assert_eq!(out.returned, expected, "{surface:?} {name}");
        }
    }
}

#[tokio::test]
async fn a_login_refused_at_the_gate_ranks_below_a_pre_dial_refusal() {
    for surface in SURFACES {
        for legs in [[UNUSABLE, UNREPRESENTABLE], [UNREPRESENTABLE, UNUSABLE]] {
            let out = walk(&legs, surface, plain_request(), 1, false).await;

            assert_eq!(out.returned, "refusal unrepresentable", "{surface:?}");
        }
    }
}
