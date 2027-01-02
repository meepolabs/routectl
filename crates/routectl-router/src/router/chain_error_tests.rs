use std::path::Path;

use routectl_core::failure_class::FailureClass;
use routectl_core::{EligibilityReason, Error, RefusalReason};

use super::{ChainError, Verdict, rank_failure};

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
        stored_login: false,
    }
}

#[test]
fn rank_table_tiers_every_class() {
    let rows = [
        (FailureClass::ContextWindow, 4),
        (FailureClass::BadRequest, 3),
        (FailureClass::ContentPolicy, 3),
        (
            FailureClass::FeatureUnsupported {
                capability: "reasoning_replay".into(),
            },
            2,
        ),
        (FailureClass::Auth, 2),
        (FailureClass::RateLimited, 2),
        (FailureClass::Overloaded, 2),
        (FailureClass::ServerError, 2),
        (FailureClass::NetworkError, 2),
        (FailureClass::Timeout, 2),
        (FailureClass::RefusedReply, 2),
        (FailureClass::Unknown, 2),
    ];
    for (class, tier) in rows {
        assert_eq!(rank_failure(&class), tier, "{class:?}");
    }
}

/// The variants a `pub enum FailureClass` declaration in `source` names, in
/// order. Reads only the enum's own body, at its own brace depth, so a
/// struct variant's fields and the doc comments are not taken for variants.
fn declared_variants(source: &str) -> Vec<String> {
    let (_, after) = source
        .split_once("pub enum FailureClass {")
        .expect("the source declares FailureClass");
    let mut variants = Vec::new();
    let mut depth = 1usize;
    for line in after.lines() {
        let line = line.trim();
        if line.starts_with("//") || line.starts_with("#[") {
            continue;
        }
        if depth == 1 {
            let name: String = line
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                variants.push(name);
            }
        }
        for c in line.chars() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if depth == 0 {
            return variants;
        }
    }
    panic!("the FailureClass declaration never closes");
}

/// The body of `fn rank_failure` in `source`, through the first line that
/// closes it at column zero.
fn rank_failure_body(source: &str) -> &str {
    let (_, after) = source
        .split_once("const fn rank_failure(")
        .expect("the source defines rank_failure");
    let end = after
        .find("\n}\n")
        .expect("rank_failure closes at column zero");
    &after[..end]
}

/// Each declared variant that `rank_body` never names in a match arm.
fn unranked(variants: &[String], rank_body: &str) -> Vec<String> {
    variants
        .iter()
        .filter(|variant| {
            let arm = format!("FailureClass::{variant}");
            !rank_body.match_indices(&arm).any(|(at, _)| {
                !rank_body[at + arm.len()..]
                    .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
        })
        .cloned()
        .collect()
}

fn read_source(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The catch-all in `rank_failure` must stay (core's enum is non-exhaustive),
/// so the compiler cannot flag a class core adds later. This census reads
/// core's declaration and fails until every declared class is tiered by name.
#[test]
fn rank_failure_names_every_declared_failure_class() {
    let variants = declared_variants(&read_source("../routectl-core/src/failure_class.rs"));
    let ranking = read_source("src/router/chain_error.rs");

    assert!(
        variants.iter().any(|v| v == "ContextWindow")
            && variants.iter().any(|v| v == "FeatureUnsupported"),
        "the parse reaches unit and struct variants: {variants:?}"
    );
    assert_eq!(
        unranked(&variants, rank_failure_body(&ranking)),
        Vec::<String>::new()
    );
}

/// Control for the census: a declared class no arm names is reported, a
/// struct variant's field is not taken for a class, and a name that only
/// prefixes a ranked one does not count as ranked.
#[test]
fn the_census_reports_a_declared_class_no_arm_names() {
    let declaration = "pub enum FailureClass {\n    /// Doc.\n    Auth,\n    Feature {\n        Field: String,\n    },\n    Rate,\n}\n";
    let ranking = "pub(super) const fn rank_failure(c: &C) -> u8 {\n    match c {\n        FailureClass::Auth | FailureClass::Feature { .. } | FailureClass::RateLimited => 1,\n        _ => 1,\n    }\n}\nfn after() { FailureClass::Rate; }\n";

    let variants = declared_variants(declaration);

    assert_eq!(variants, ["Auth", "Feature", "Rate"]);
    assert_eq!(unranked(&variants, rank_failure_body(ranking)), ["Rate"]);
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

/// A provider's refusal to build the request for its target, raised before
/// any network IO; it classifies as a bad request.
/// The upstream refused the model for the account that asked.
const ACCOUNT_REFUSAL: Verdict<'static> = Verdict {
    class: &FailureClass::BadRequest,
    account_refused_model: true,
};

/// A refusal held across a same-target re-dispatch keeps its rank, and the
/// prediction the exhausted-chain WARN prints agrees with what is returned.
#[test]
fn a_held_account_refusal_ranks_below_a_dialed_error_and_above_a_local_refusal() {
    for (earlier, expected) in [(None, 400), (Some(503), 503)] {
        // Arrange
        let mut chain = ChainError::default();
        if let Some(status) = earlier {
            chain.record(upstream(status), &FailureClass::ServerError);
        }
        chain.hold_recovered(upstream(400), ACCOUNT_REFUSAL);

        // Act
        let predicted = chain.record_local(Error::Validation(
            "cannot translate".into(),
            RefusalReason::ToolPairing,
        ));

        // Assert
        assert_eq!(predicted.status, Some(expected), "{earlier:?}");
        assert!(!predicted.is_candidate, "{earlier:?}");
        assert_eq!(status_of(chain.into_error()), Some(expected), "{earlier:?}");
    }
}

fn provider_refusal(provider: &str) -> Error {
    Error::normalize_request(
        provider,
        "unrepresentable part",
        RefusalReason::Unrepresentable,
    )
}

fn cloak_refusal(provider: &str) -> Error {
    Error::LocalRefusal {
        provider: provider.into(),
        detail: "system prompt cannot be relocated".into(),
        reason: RefusalReason::CloakRelocation,
    }
}

/// Which recorded error an exhausted walk returned: an upstream status, or
/// the provider that refused before dialing.
fn identity(err: &Error) -> String {
    match err {
        Error::Upstream { status, .. } => format!("upstream {status}"),
        Error::NormalizeRequest(provider, ..) | Error::LocalRefusal { provider, .. } => {
            format!("refusal {provider}")
        }
        other => panic!("unexpected returned error {other:?}"),
    }
}

/// One recorded failure: an upstream answer with its class, or a refusal
/// classified the way the walk classifies it.
enum Step {
    Dialed(u16, FailureClass),
    Refused(fn(&str) -> Error, &'static str),
}

impl Step {
    fn error(&self) -> (Error, FailureClass) {
        match self {
            Self::Dialed(status, class) => (upstream(*status), class.clone()),
            Self::Refused(make, provider) => {
                let err = make(provider);
                let class = routectl_core::failure_class::classify(&err, None).class;
                (err, class)
            }
        }
    }
}

/// Mutation check: rank a refusal with the failures of a dialed target -> red
/// ("dialed 503 then refusal").
#[test]
fn a_pre_dial_refusal_ranks_below_every_dialed_error_and_the_prediction_agrees() {
    let rows: [(&str, Vec<Step>, &str); 7] = [
        (
            "dialed 400 then refusal",
            vec![
                Step::Dialed(400, FailureClass::BadRequest),
                Step::Refused(provider_refusal, "b"),
            ],
            "upstream 400",
        ),
        (
            "dialed 400 then cloak refusal",
            vec![
                Step::Dialed(400, FailureClass::BadRequest),
                Step::Refused(cloak_refusal, "b"),
            ],
            "upstream 400",
        ),
        (
            "refusal then dialed 503",
            vec![
                Step::Refused(provider_refusal, "a"),
                Step::Dialed(503, FailureClass::ServerError),
            ],
            "upstream 503",
        ),
        (
            "dialed 503 then refusal",
            vec![
                Step::Dialed(503, FailureClass::ServerError),
                Step::Refused(provider_refusal, "b"),
            ],
            "upstream 503",
        ),
        (
            "refusal then refusal",
            vec![
                Step::Refused(provider_refusal, "a"),
                Step::Refused(cloak_refusal, "b"),
            ],
            "refusal b",
        ),
        (
            "content policy then refusal then outage",
            vec![
                Step::Dialed(451, FailureClass::ContentPolicy),
                Step::Refused(provider_refusal, "b"),
                Step::Dialed(500, FailureClass::ServerError),
            ],
            "upstream 451",
        ),
        (
            "context window then cloak refusal",
            vec![
                Step::Dialed(413, FailureClass::ContextWindow),
                Step::Refused(cloak_refusal, "b"),
            ],
            "upstream 413",
        ),
    ];
    let mut mismatches = Vec::new();
    for (name, steps, expected) in rows {
        let mut chain = ChainError::default();
        let mut predicted = None;
        for step in &steps {
            let (err, class) = step.error();
            let returned = chain.returned_after(&err, &class);
            predicted = Some((returned.is_candidate, returned.status, identity(&err)));
            chain.record(err, &class);
        }

        let returned = chain.into_error().expect("the walk recorded an error");

        let returned = identity(&returned);
        if returned != expected {
            mismatches.push(format!("{name}: returned {returned}"));
        }
        let (is_candidate, status, last) = predicted.expect("at least one step");
        if (is_candidate, status) != (last == returned, upstream_status(&returned)) {
            mismatches.push(format!(
                "{name}: predicted candidate={is_candidate} status={status:?}"
            ));
        }
    }
    assert_eq!(mismatches, Vec::<String>::new());
}

/// The upstream status an [`identity`] names, if it names one.
fn upstream_status(identity: &str) -> Option<u16> {
    identity
        .strip_prefix("upstream ")
        .map(|status| status.parse().expect("a status"))
}

#[test]
fn a_gate_refusal_never_displaces_a_pre_dial_refusal() {
    let mut chain = ChainError::default();
    let err = provider_refusal("a");
    let class = routectl_core::failure_class::classify(&err, None).class;
    chain.record(err, &class);

    chain.merge_refusal(refusal());

    assert_eq!(
        identity(&chain.into_error().expect("recorded")),
        "refusal a"
    );
}

#[test]
fn a_held_error_outlives_a_pre_dial_refusal_on_the_re_dispatch_and_ranks_with_earlier_ones() {
    let rows = [
        ("nothing earlier", None, 401),
        (
            "an earlier outage",
            Some((503, FailureClass::ServerError)),
            401,
        ),
        (
            "an earlier context window",
            Some((413, FailureClass::ContextWindow)),
            413,
        ),
    ];
    for (name, earlier, expected) in rows {
        let mut chain = ChainError::default();
        if let Some((status, class)) = earlier {
            chain.record(upstream(status), &class);
        }
        chain.hold_recovered(upstream(401), &FailureClass::Auth);
        let err = provider_refusal("a");
        let class = routectl_core::failure_class::classify(&err, None).class;

        let predicted = chain.returned_after(&err, &class);
        chain.record(err, &class);

        assert_eq!(
            (predicted.status, predicted.is_candidate),
            (Some(expected), false),
            "{name}"
        );
        assert_eq!(status_of(chain.into_error()), Some(expected), "{name}");
    }
}

/// Mutation check: rank a refusal by its class again -> red (the later
/// refusal ties the settled 400 and wins).
#[test]
fn a_settled_held_request_fault_outranks_a_later_pre_dial_refusal() {
    let mut chain = ChainError::default();
    chain.hold_recovered(upstream(400), &FailureClass::BadRequest);
    chain.merge_refusal(refusal());
    chain.settle();
    let err = provider_refusal("b");
    let class = routectl_core::failure_class::classify(&err, None).class;

    chain.record(err, &class);

    assert_eq!(
        identity(&chain.into_error().expect("recorded")),
        "upstream 400"
    );
}
