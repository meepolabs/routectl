use routectl_core::failure_class::FailureClass;
use routectl_core::{EligibilityReason, Error, RefusalReason};

use super::{ChainError, rank_failure};

fn upstream(status: u16) -> Error {
    Error::upstream("p", status, "body")
}

fn status_of(err: Option<Error>) -> Option<u16> {
    match err {
        Some(Error::Upstream { status, .. }) => Some(status),
        other => panic!("expected an upstream error, got {other:?}"),
    }
}

fn refusal() -> Error {
    Error::LocallyUnavailable {
        reason: EligibilityReason::BreakerOpen,
        retry_after: None,
    }
}

#[test]
fn rank_table_tiers_every_class() {
    let rows = [
        (FailureClass::ContextWindow, 3),
        (FailureClass::BadRequest, 2),
        (FailureClass::ContentPolicy, 2),
        (
            FailureClass::FeatureUnsupported {
                capability: "reasoning_replay".into(),
            },
            1,
        ),
        (FailureClass::Auth, 1),
        (FailureClass::RateLimited, 1),
        (FailureClass::Overloaded, 1),
        (FailureClass::ServerError, 1),
        (FailureClass::NetworkError, 1),
        (FailureClass::Timeout, 1),
        (FailureClass::Unknown, 1),
    ];
    for (class, tier) in rows {
        assert_eq!(rank_failure(&class), tier, "{class:?}");
    }
}

#[test]
fn a_higher_tier_wins_in_either_order() {
    let rows = [
        (
            "context window first",
            400,
            FailureClass::ContextWindow,
            503,
            FailureClass::ServerError,
            400,
        ),
        (
            "context window last",
            503,
            FailureClass::ServerError,
            400,
            FailureClass::ContextWindow,
            400,
        ),
        (
            "bad request first",
            422,
            FailureClass::BadRequest,
            429,
            FailureClass::RateLimited,
            422,
        ),
        (
            "context window over bad request",
            413,
            FailureClass::ContextWindow,
            400,
            FailureClass::BadRequest,
            413,
        ),
    ];
    for (name, first, first_class, second, second_class, expected) in rows {
        let mut chain = ChainError::default();
        chain.record(upstream(first), &first_class);
        chain.record(upstream(second), &second_class);
        assert_eq!(status_of(chain.into_error()), Some(expected), "{name}");
    }
}

#[test]
fn an_equal_tier_keeps_the_later_error() {
    let rows = [
        (
            "two outages",
            503,
            FailureClass::ServerError,
            502,
            FailureClass::ServerError,
        ),
        (
            "outage then timeout",
            500,
            FailureClass::ServerError,
            504,
            FailureClass::Timeout,
        ),
        (
            "timeout then outage",
            504,
            FailureClass::Timeout,
            500,
            FailureClass::ServerError,
        ),
        (
            "two request faults",
            400,
            FailureClass::BadRequest,
            451,
            FailureClass::ContentPolicy,
        ),
    ];
    for (name, first, first_class, second, second_class) in rows {
        let mut chain = ChainError::default();
        chain.record(upstream(first), &first_class);
        chain.record(upstream(second), &second_class);
        assert_eq!(status_of(chain.into_error()), Some(second), "{name}");
    }
}

#[test]
fn a_gate_refusal_never_displaces_a_recorded_error() {
    let mut chain = ChainError::default();
    chain.record(upstream(429), &FailureClass::RateLimited);

    chain.merge_refusal(refusal());

    assert_eq!(status_of(chain.into_error()), Some(429));
}

#[test]
fn a_gate_refusal_is_returned_when_nothing_else_was_recorded() {
    let mut chain = ChainError::default();

    chain.merge_refusal(refusal());

    assert!(matches!(
        chain.into_error(),
        Some(Error::LocallyUnavailable { .. })
    ));
}

#[test]
fn a_pre_dispatch_refusal_ranks_below_a_request_fault() {
    let mut chain = ChainError::default();
    chain.record(upstream(400), &FailureClass::ContextWindow);

    chain.record_local(Error::Validation(
        "cannot translate".into(),
        RefusalReason::ToolPairing,
    ));

    assert_eq!(status_of(chain.into_error()), Some(400));
}

#[test]
fn a_held_error_is_replaced_by_the_re_dispatch_failure() {
    let mut chain = ChainError::default();
    chain.hold_recovered(upstream(400), &FailureClass::BadRequest);

    chain.record(upstream(503), &FailureClass::ServerError);

    assert_eq!(status_of(chain.into_error()), Some(503));
}

#[test]
fn a_held_error_survives_a_gate_refusal() {
    let mut chain = ChainError::default();
    chain.hold_recovered(upstream(401), &FailureClass::Auth);

    chain.merge_refusal(refusal());

    assert_eq!(status_of(chain.into_error()), Some(401));
}

#[test]
fn a_settled_held_error_is_ranked_against_later_targets() {
    let mut chain = ChainError::default();
    chain.record(upstream(400), &FailureClass::ContextWindow);
    chain.hold_recovered(upstream(401), &FailureClass::Auth);
    chain.settle();

    chain.record(upstream(500), &FailureClass::ServerError);

    assert_eq!(status_of(chain.into_error()), Some(400));
}

#[test]
fn returned_after_names_the_error_the_walk_would_return() {
    let mut chain = ChainError::default();
    chain.record(upstream(400), &FailureClass::ContextWindow);

    let earlier = chain.returned_after(&upstream(500), &FailureClass::ServerError);
    let this = chain.returned_after(&upstream(413), &FailureClass::ContextWindow);

    assert_eq!(
        (earlier.class, earlier.status, earlier.is_candidate),
        ("context_window", Some(400), false)
    );
    assert_eq!(
        (this.class, this.status, this.is_candidate),
        ("context_window", Some(413), true)
    );
}
