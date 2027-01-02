//! Which error a token count returns when routectl refuses an attempt after a
//! target was dialed: the dialed target's own error, as for a message
//! request, while the count still ends at the refusal that ends it. A refusal
//! that follows no dialed error is returned itself.

use routectl_core::{ChatRequest, Error};
use serde_json::json;

use super::super::field_repair::{TEST_UNSUPPORTED_PATH, TEST_UNSUPPORTED_SENTINEL};
use super::exit_tests::{
    Entry, FIELD_TYPE, Leg, MESSAGE_SURFACES, SERVES, Step, Surface, TIMES_OUT, UNREPRESENTABLE,
    dialed, expired, plain_request, refused_by_router, unrepresentable, walk,
};

/// Its upstream cannot count tokens.
const CANNOT_COUNT: Leg = dialed(&[Step::Fails(cannot_count)]);
/// Refuses to count without calling its upstream.
const NOT_IMPLEMENTED: Leg = dialed(&[Step::Fails(|| {
    Error::NotImplemented("scripted".into(), "count_tokens".into())
})]);
const OPEN_BREAKER: Leg = refused_by_router(Entry::OpenBreaker);
const NO_REQUESTS: Leg = refused_by_router(Entry::Rpm(0));
const PARKED: Leg = refused_by_router(Entry::ParkedLogin);
const UNUSABLE: Leg = refused_by_router(Entry::UnusableLogin);
const NO_CLIENT_CREDENTIAL: Leg = refused_by_router(Entry::Forwarded);
const NO_PROVIDER: Leg = refused_by_router(Entry::Providerless);
const REFUSED_LOGIN: Leg = Leg {
    entry: Entry::RefusedLogin,
    script: &[Step::Fails(expired)],
};

/// A target that admits one request a minute, so its second attempt is
/// refused by the gate.
const fn one_request(script: &'static [Step]) -> Leg {
    Leg {
        entry: Entry::Rpm(1),
        script,
    }
}

fn cannot_count() -> Error {
    Error::upstream("scripted", 501, "cannot count")
}

/// A 400 refusing the field [`repairable_request`] carries.
fn refused_field() -> Error {
    let message = format!("{TEST_UNSUPPORTED_PATH}: Extra inputs are not permitted");
    let error = json!({"type": "invalid_request_error", "message": message});
    Error::upstream_full(
        "scripted",
        400,
        json!({"type": "error", "error": error}).to_string(),
        None,
        Some("invalid_request_error".into()),
        None,
    )
}

fn repairable_request() -> ChatRequest {
    ChatRequest {
        user: Some(TEST_UNSUPPORTED_SENTINEL.into()),
        ..plain_request()
    }
}

/// `(name, chain, returned error, calls per target)`.
type Row = (&'static str, &'static [Leg], &'static str, &'static [usize]);

/// Chains a refusal ends on a count.
const ENDED_BY_A_REFUSAL: &[Row] = &[
    (
        "timeout, breaker",
        &[TIMES_OUT, OPEN_BREAKER],
        "upstream 0",
        &[1, 0],
    ),
    (
        "timeout, rate limit",
        &[TIMES_OUT, NO_REQUESTS],
        "upstream 0",
        &[1, 0],
    ),
    (
        "refreshed 401, rate limit",
        &[one_request(&[Step::Fails(expired)])],
        "upstream 401",
        &[1],
    ),
    (
        "refreshed 401, refused while built",
        &[dialed(&[
            Step::Fails(expired),
            Step::Fails(unrepresentable),
        ])],
        "upstream 401",
        &[2],
    ),
    (
        "refreshed 401, parked, later refusal",
        &[
            dialed(&[Step::FailsAndBlocks(expired, Entry::ParkedLogin)]),
            NO_CLIENT_CREDENTIAL,
        ],
        "upstream 401",
        &[1, 0],
    ),
    (
        "repaired 400, rate limit",
        &[one_request(&[Step::Fails(refused_field)])],
        "upstream 400",
        &[1],
    ),
    (
        "repaired 400, refused while built",
        &[dialed(&[
            Step::Fails(refused_field),
            Step::Fails(unrepresentable),
        ])],
        "upstream 400",
        &[2],
    ),
    (
        "501, breaker",
        &[CANNOT_COUNT, OPEN_BREAKER],
        "upstream 501",
        &[1, 0],
    ),
    (
        "501, rate limit",
        &[CANNOT_COUNT, NO_REQUESTS],
        "upstream 501",
        &[1, 0],
    ),
    (
        "501, no client credential",
        &[CANNOT_COUNT, NO_CLIENT_CREDENTIAL],
        "upstream 501",
        &[1, 0],
    ),
    (
        "501, no provider",
        &[CANNOT_COUNT, NO_PROVIDER],
        "upstream 501",
        &[1, 0],
    ),
    (
        "501, field type",
        &[CANNOT_COUNT, FIELD_TYPE],
        "upstream 501",
        &[1, 1],
    ),
    (
        "501, refused while built",
        &[CANNOT_COUNT, UNREPRESENTABLE],
        "upstream 501",
        &[1, 1],
    ),
    (
        "refused login, breaker",
        &[REFUSED_LOGIN, OPEN_BREAKER],
        "gate credential_unusable with wait",
        &[1, 0],
    ),
];

/// Chains whose last refusal is a blocked login, which a count walks past.
const ENDED_BY_A_BLOCKED_LOGIN: &[Row] = &[
    (
        "501, parked",
        &[CANNOT_COUNT, PARKED],
        "upstream 501",
        &[1, 0],
    ),
    (
        "501, unusable",
        &[CANNOT_COUNT, UNUSABLE],
        "upstream 501",
        &[1, 0],
    ),
    (
        "refreshed 401, parked",
        &[dialed(&[Step::FailsAndBlocks(expired, Entry::ParkedLogin)])],
        "upstream 401",
        &[1],
    ),
    (
        "refreshed 401, unusable",
        &[dialed(&[Step::FailsAndBlocks(
            expired,
            Entry::UnusableLogin,
        )])],
        "upstream 401",
        &[1],
    ),
    (
        "repaired 400, parked",
        &[dialed(&[Step::FailsAndBlocks(
            refused_field,
            Entry::ParkedLogin,
        )])],
        "upstream 400",
        &[1],
    ),
    (
        "repaired 400, unusable",
        &[dialed(&[Step::FailsAndBlocks(
            refused_field,
            Entry::UnusableLogin,
        )])],
        "upstream 400",
        &[1],
    ),
    (
        "repaired 400, refused login",
        &[Leg {
            entry: Entry::RefusedLogin,
            script: &[Step::Fails(refused_field), Step::Fails(expired)],
        }],
        "upstream 400",
        &[2],
    ),
];

/// `(row, returned error, calls per target)` as observed or expected.
type Seen = (String, String, Vec<usize>);

async fn observe(name: &str, legs: &[Leg], surface: Surface) -> Seen {
    let out = walk(legs, surface, repairable_request(), 1, false).await;
    (format!("{surface:?} {name}"), out.returned, out.calls)
}

fn expect(name: &str, surface: Surface, returned: &str, calls: &[usize]) -> Seen {
    (format!("{surface:?} {name}"), returned.into(), calls.into())
}

#[tokio::test(start_paused = true)]
async fn a_count_ended_by_a_refusal_returns_the_dialed_error_and_dials_no_later_target() {
    let (mut seen, mut expected) = (Vec::new(), Vec::new());
    for (name, legs, returned, calls) in ENDED_BY_A_REFUSAL {
        seen.push(observe(name, &[*legs, &[SERVES]].concat(), Surface::Count).await);
        let calls = [*calls, &[0]].concat();
        expected.push(expect(name, Surface::Count, returned, &calls));
    }
    assert_eq!(seen, expected);
}

#[tokio::test(start_paused = true)]
async fn a_count_whose_last_login_is_blocked_returns_the_dialed_error() {
    let (mut seen, mut expected) = (Vec::new(), Vec::new());
    for (name, legs, returned, calls) in ENDED_BY_A_BLOCKED_LOGIN {
        seen.push(observe(name, legs, Surface::Count).await);
        expected.push(expect(name, Surface::Count, returned, calls));
    }
    assert_eq!(seen, expected);
}

#[tokio::test(start_paused = true)]
async fn a_message_request_returns_the_same_error_as_the_count() {
    let (mut seen, mut expected) = (Vec::new(), Vec::new());
    for surface in MESSAGE_SURFACES {
        for (name, legs, returned, calls) in
            ENDED_BY_A_REFUSAL.iter().chain(ENDED_BY_A_BLOCKED_LOGIN)
        {
            seen.push(observe(name, legs, surface).await);
            expected.push(expect(name, surface, returned, calls));
        }
    }
    assert_eq!(seen, expected);
}

#[tokio::test(start_paused = true)]
async fn a_gate_refusal_with_no_earlier_dialed_error_ends_the_count_as_itself() {
    const ROWS: &[Row] = &[
        (
            "breaker",
            &[OPEN_BREAKER, SERVES],
            "gate breaker_open with wait",
            &[0, 0],
        ),
        (
            "rate limit",
            &[NO_REQUESTS, SERVES],
            "gate rate_limited",
            &[0, 0],
        ),
        (
            "not implemented locally, breaker",
            &[NOT_IMPLEMENTED, OPEN_BREAKER, SERVES],
            "gate breaker_open with wait",
            &[1, 0, 0],
        ),
        (
            "parked, breaker",
            &[PARKED, OPEN_BREAKER, SERVES],
            "gate breaker_open with wait",
            &[0, 0, 0],
        ),
        (
            "parked, rate limit",
            &[PARKED, NO_REQUESTS, SERVES],
            "gate rate_limited",
            &[0, 0, 0],
        ),
    ];
    let (mut seen, mut expected) = (Vec::new(), Vec::new());
    for (name, legs, returned, calls) in ROWS {
        seen.push(observe(name, legs, Surface::Count).await);
        expected.push(expect(name, Surface::Count, returned, calls));
    }
    assert_eq!(seen, expected);
}

/// A 501 speaks only for the target that answered it, and a dialed second
/// attempt replaces the error it recovered from.
#[tokio::test(start_paused = true)]
async fn a_501_yields_to_other_dialed_errors_and_replaces_a_recovered_one() {
    const ROWS: &[Row] = &[
        (
            "timeout, 501, breaker",
            &[TIMES_OUT, CANNOT_COUNT, OPEN_BREAKER],
            "upstream 0",
            &[1, 1, 0],
        ),
        (
            "refused login, 501, parked",
            &[REFUSED_LOGIN, CANNOT_COUNT, PARKED],
            "gate credential_unusable with wait",
            &[1, 1, 0],
        ),
        (
            "refreshed 401, 501",
            &[dialed(&[Step::Fails(expired), Step::Fails(cannot_count)])],
            "not implemented",
            &[2],
        ),
        (
            "repaired 400, 501",
            &[dialed(&[
                Step::Fails(refused_field),
                Step::Fails(cannot_count),
            ])],
            "not implemented",
            &[2],
        ),
    ];
    let (mut seen, mut expected) = (Vec::new(), Vec::new());
    for (name, legs, returned, calls) in ROWS {
        seen.push(observe(name, legs, Surface::Count).await);
        expected.push(expect(name, Surface::Count, returned, calls));
    }
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn the_warn_of_a_refusal_that_ends_a_count_names_the_dialed_error_returned() {
    const REFRESHED: Leg = dialed(&[Step::Fails(expired), Step::Fails(unrepresentable)]);
    let rows: [(&[Leg], &str, &str, &str); 3] = [
        (
            &[CANNOT_COUNT, NO_CLIENT_CREDENTIAL],
            "t1",
            "forwarded-bearer-missing",
            "Some(501)",
        ),
        (
            &[CANNOT_COUNT, UNREPRESENTABLE],
            "t1",
            "unrepresentable",
            "Some(501)",
        ),
        (&[REFRESHED], "t0", "unrepresentable", "Some(401)"),
    ];
    for (legs, provider, token, status) in rows {
        let out = walk(legs, Surface::Count, plain_request(), 1, false).await;

        let case = format!("{token} {status}");
        assert_eq!(
            out.exhausted(),
            [(provider, "earlier_attempt", token)],
            "{case}"
        );
        assert_eq!(out.predicted_status(), Some(status), "{case}");
    }
}
