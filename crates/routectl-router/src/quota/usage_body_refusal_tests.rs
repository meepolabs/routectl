//! Tests for which `seven_day_<x>` members the Anthropic reducer reads as a
//! window, and for the member path a refusal names.
//!
//! The non-window members below are HYPOTHESES, not a capture: their shapes
//! come from third-party reports of the usage endpoint (a `seven_day_breakdown`
//! object holding `rows`, and similar), and nobody here has seen the live body.

use super::*;

use std::time::Instant;

/// 2026-11-17T12:00:00Z.
const OBSERVED_EPOCH_SECS: u64 = 1_794_916_800;

fn observed() -> ObservationStamp {
    ObservationStamp::from_parts(
        SystemTime::UNIX_EPOCH + Duration::from_secs(OBSERVED_EPOCH_SECS),
        Instant::now(),
    )
}

/// An Anthropic body with running 5-hour, weekly and Opus-weekly windows,
/// plus one extra `seven_day_<x>` member `extra` (a `"name": value` pair).
fn anthropic_with(extra: &str) -> String {
    format!(
        r#"{{
  "five_hour": {{"utilization": 42, "resets_at": "2026-11-17T14:00:00Z"}},
  "seven_day": {{"utilization": 17, "resets_at": "2026-11-20T12:00:00Z"}},
  "seven_day_opus": {{"utilization": 5, "resets_at": "2026-11-20T12:00:00Z"}},
  {extra}
}}"#
    )
}

fn window_keys(observation: &AccountObservation) -> Vec<(u64, Option<&str>)> {
    match observation.report() {
        ObservationReport::Complete(set) => set
            .as_slice()
            .iter()
            .map(|w| (w.key().length_secs(), w.key().scope().map(Scope::as_str)))
            .collect(),
        other => panic!("expected a complete report, got {other:?}"),
    }
}

#[test]
fn a_scoped_weekly_object_with_neither_window_member_is_skipped() {
    let rows = [
        (
            "hypothesis: breakdown object holding rows",
            r#""seven_day_breakdown": {"rows": [{"model": "opus", "percent": 40}]}"#,
        ),
        ("empty object", r#""seven_day_breakdown": {}"#),
        (
            "non-canonical suffix on a non-window object",
            r#""seven_day_Breakdown-v2": {"rows": []}"#,
        ),
        (
            "empty suffix on a non-window object",
            r#""seven_day_": {"total_cost": 12.5}"#,
        ),
    ];
    for (name, extra) in rows {
        let body = anthropic_with(extra);

        let observation = reduce_anthropic_body(body.as_bytes(), observed()).map_err(|e| (name, e));

        let observation = observation.expect("a body whose only extra member is not a window");
        assert_eq!(
            window_keys(&observation),
            vec![
                (FIVE_HOURS_SECS, None),
                (SEVEN_DAYS_SECS, None),
                (SEVEN_DAYS_SECS, Some("opus")),
            ],
            "row: {name}"
        );
    }
}

#[test]
fn a_scoped_weekly_object_with_one_window_member_is_a_window_and_stays_strict() {
    let rows = [
        (
            "only utilization",
            r#""seven_day_sonnet": {"utilization": 5}"#,
            BodyError::MissingMember,
        ),
        (
            "only resets_at",
            r#""seven_day_sonnet": {"resets_at": "2026-11-20T12:00:00Z"}"#,
            BodyError::MissingMember,
        ),
        (
            "only utilization under a non-canonical suffix",
            r#""seven_day_Sonnet": {"utilization": 5}"#,
            BodyError::NonCanonicalScope,
        ),
    ];
    for (name, extra, expected) in rows {
        let body = anthropic_with(extra);

        let outcome = reduce_anthropic_body(body.as_bytes(), observed()).map(|_| ());

        assert_eq!(outcome, Err(expected), "row: {name}");
    }
}

#[test]
fn a_required_window_that_is_a_non_window_object_still_refuses_the_body() {
    let rows = [
        (
            "empty weekly object",
            r#"{"five_hour": null, "seven_day": {}}"#,
        ),
        (
            "weekly object holding rows",
            r#"{"five_hour": null, "seven_day": {"rows": []}}"#,
        ),
        (
            "five-hour object holding rows",
            r#"{"five_hour": {"rows": []}, "seven_day": null}"#,
        ),
    ];
    for (name, body) in rows {
        let outcome = reduce_anthropic_body(body.as_bytes(), observed()).map(|_| ());

        assert_eq!(outcome, Err(BodyError::MissingMember), "row: {name}");
    }
}

#[test]
fn a_scoped_weekly_member_that_is_not_an_object_or_null_refuses_the_body() {
    let rows = [
        (
            "array",
            r#""seven_day_breakdown": [{"model": "opus", "percent": 40}]"#,
        ),
        ("empty array", r#""seven_day_breakdown": []"#),
        ("number", r#""seven_day_breakdown": 40"#),
        ("string", r#""seven_day_breakdown": "40%""#),
        ("boolean", r#""seven_day_breakdown": true"#),
    ];
    for (name, extra) in rows {
        let body = anthropic_with(extra);

        let outcome = reduce_anthropic_body(body.as_bytes(), observed()).map(|_| ());

        assert_eq!(outcome, Err(BodyError::WrongType), "row: {name}");
    }
}
