//! The model-restriction reader over raw bodies: odd rows never fail the
//! read, and each age prints in one unit.

use serde_json::json;

use super::*;

fn read(body: &Value) -> DaemonModelAccess {
    parse(
        "http://127.0.0.1:1/status/health",
        body.to_string().as_bytes(),
    )
    .expect("a list")
}

#[test]
fn a_row_with_missing_odd_or_hostile_fields_still_renders() {
    for (name, row, expected) in [
        (
            "missing",
            json!({"capability_key": "model_access"}),
            "  unknown: unknown, learned at an unknown time, expires at an unknown time",
        ),
        (
            "other types",
            json!({"capability_key": "model_access", "state_key": 4, "action": [],
                "age_ms": "x", "expires_at_ms": null}),
            "  unknown: unknown, learned at an unknown time, expires at an unknown time",
        ),
        (
            "controls in a name",
            json!({"capability_key": "model_access", "state_key": "a\u{1b}[2J\n#m",
                "action": "route_away", "age_ms": -5, "expires_at_ms": 0}),
            "  a?[2J?#m: route_away, learned under 1 min ago, expires 1970-01-01T00:00:00Z",
        ),
    ] {
        let served = read(&json!({"schema_version": 9, "data": {"learned_negatives": [row]}}));
        assert_eq!(render(&served), ["[Model access]", expected], "{name}");
    }
}

#[test]
fn an_age_prints_in_its_largest_whole_unit() {
    for (age_ms, expected) in [
        (59_999, "under 1 min ago"),
        (60_000, "1 min ago"),
        (3_599_999, "59 min ago"),
        (3_600_000, "1 h ago"),
        (86_399_999, "23 h ago"),
        (86_400_000, "1 d ago"),
    ] {
        assert_eq!(age_text(age_ms), expected, "{age_ms}");
    }
}

#[test]
fn a_body_that_is_no_health_answer_is_refused() {
    for (name, body) in [
        ("not json", "<html>".to_string()),
        ("no version", json!({"data": {}}).to_string()),
        ("no data", json!({"schema_version": 9}).to_string()),
        (
            "shed",
            json!({"schema_version": 9, "unavailable": "busy"}).to_string(),
        ),
    ] {
        let failure = parse("address", body.as_bytes()).expect_err(name);
        assert_eq!(failure.reason, Reason::Unrecognized, "{name}");
    }
}
