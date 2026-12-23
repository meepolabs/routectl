//! A flat `{"code":..,"message":..,"type":..}` rejection hands its message to
//! the client renderer alone: the carried body, its parse and the classifier
//! tokens read as they do for any other body with no `error` object.

use super::map_openai_compat_upstream_error;
use crate::upstream_error::UpstreamErrorRead;
use reqwest::header::HeaderMap;
use routectl_core::{Error, MAX_ERROR_BODY_BYTES, MAX_LOG_BODY_EXCERPT};

const FLAT: &str = r#"{"code":400,"message":"duplicate field","type":"Bad Request"}"#;

fn map(status: u16, body: &str, hit_cap: bool, aws_backed: bool) -> Error {
    map_openai_compat_upstream_error(
        "p",
        UpstreamErrorRead::from_parts(status, &HeaderMap::new(), body, hit_cap)
            .aws_backed(aws_backed),
    )
}

fn flat(message: &str) -> String {
    serde_json::json!({"code": 400, "message": message, "type": "Bad Request"}).to_string()
}

#[test]
fn a_flat_rejection_yields_its_message_as_the_client_detail() {
    let past_excerpt = "m".repeat(2 * MAX_LOG_BODY_EXCERPT);
    let at_cap = "m".repeat(MAX_ERROR_BODY_BYTES - flat("").len());
    let cases = [
        ("as recorded", 400, FLAT.to_string(), "duplicate field"),
        (
            "members reordered with whitespace",
            422,
            "{ \"type\": \"t\",\n \"message\": \"m\", \"code\": 422 }".to_string(),
            "m",
        ),
        ("past the excerpt", 400, flat(&past_excerpt), &past_excerpt),
        ("exactly at the parse cap", 400, flat(&at_cap), &at_cap),
    ];
    for (name, status, body, want) in cases {
        let err = map(status, &body, false, false);

        assert_eq!(err.client_detail(), Some(want), "{name}");
    }
}

#[test]
fn any_other_body_yields_no_client_detail() {
    let over_cap = flat(&"m".repeat(MAX_ERROR_BODY_BYTES));
    let bom = format!("\u{feff}{FLAT}");
    let cases = [
        ("no code", r#"{"message":"m","type":"t"}"#),
        ("no message", r#"{"code":400,"type":"t"}"#),
        ("no type", r#"{"code":400,"message":"m"}"#),
        ("string code", r#"{"code":"400","message":"m","type":"t"}"#),
        ("float code", r#"{"code":400.0,"message":"m","type":"t"}"#),
        ("other status", r#"{"code":422,"message":"m","type":"t"}"#),
        (
            "status wrapped past u16",
            r#"{"code":65936,"message":"m","type":"t"}"#,
        ),
        ("null message", r#"{"code":400,"message":null,"type":"t"}"#),
        (
            "object message",
            r#"{"code":400,"message":{"a":"m"},"type":"t"}"#,
        ),
        ("array type", r#"{"code":400,"message":"m","type":["t"]}"#),
        ("null type", r#"{"code":400,"message":"m","type":null}"#),
        ("empty message", r#"{"code":400,"message":"","type":"t"}"#),
        (
            "blank message",
            r#"{"code":400,"message":" \n","type":"t"}"#,
        ),
        (
            "extra scalar",
            r#"{"code":400,"message":"m","type":"t","id":"x"}"#,
        ),
        (
            "extra object",
            r#"{"code":400,"message":"m","type":"t","d":{}}"#,
        ),
        (
            "null error",
            r#"{"code":400,"message":"m","type":"t","error":null}"#,
        ),
        (
            "string error",
            r#"{"code":400,"message":"m","type":"t","error":"e"}"#,
        ),
        (
            "nested error",
            r#"{"code":400,"message":"m","type":"t","error":{"message":"n"}}"#,
        ),
        (
            "AWS type",
            r#"{"__type":"ValidationException","message":"m"}"#,
        ),
        (
            "AWS string code",
            r#"{"code":"ValidationException","message":"m"}"#,
        ),
        (
            "repeated code",
            r#"{"code":422,"code":400,"message":"m","type":"t"}"#,
        ),
        (
            "repeated message",
            r#"{"code":400,"message":{"a":1},"message":"m","type":"t"}"#,
        ),
        (
            "repeated type",
            r#"{"code":400,"message":"m","type":[],"type":"t"}"#,
        ),
        ("array", r#"[400,"m","t"]"#),
        ("not JSON", "400 Bad Request"),
        ("unterminated", r#"{"code":400,"message":"m","type":"t""#),
        ("leading BOM", &bom),
        ("over the parse cap", &over_cap),
    ];
    for (name, body) in cases {
        let err = map(400, body, false, false);

        assert_eq!(err.client_detail(), None, "{name}");
    }
}

#[test]
fn a_flat_body_with_its_own_handling_yields_no_client_detail() {
    let denied = r#"{"code":403,"message":"m","type":"Forbidden"}"#;
    let cases = [
        ("403", 403, denied, false, false),
        ("AWS-backed seat", 400, FLAT, false, true),
        ("cut at the response cap", 400, FLAT, true, false),
    ];
    for (name, status, body, hit_cap, aws_backed) in cases {
        let err = map(status, body, hit_cap, aws_backed);

        assert_eq!(err.client_detail(), None, "{name}");
    }
}

#[test]
fn a_flat_rejection_still_reads_as_a_body_with_no_error_object() {
    let err = map(400, FLAT, false, false);

    let parsed = err
        .parsed_body()
        .expect("short flat body carries its parse");
    assert!(!parsed.is_error_envelope());
    assert_eq!(parsed.error_message(), None);
    let Error::Upstream {
        body,
        upstream_type,
        upstream_code,
        ..
    } = &err
    else {
        panic!("expected Error::Upstream, got {err:?}");
    };
    assert_eq!(body, FLAT);
    assert_eq!((upstream_type, upstream_code), (&None, &None));
}

#[test]
fn a_credential_in_the_client_detail_reaches_no_log_event_or_rendering() {
    let secret = ["Ab3dE6gH9jK2", "mN5pQ8sT1vW4yZ7"].concat();
    let key = ["sk", "proj", &secret].join("-");
    for padding in [0, 2 * MAX_LOG_BODY_EXCERPT] {
        let body = flat(&format!("refused {key} {}", "x".repeat(padding)));
        let mut built = None;

        let events =
            routectl_testkit::capture_events(|| built = Some(map(400, &body, false, false)));

        let err = built.expect("error built");
        assert!(err.client_detail().is_some_and(|d| d.contains(&secret)));
        assert!(!format!("{err:?} {err}").contains(&secret), "{padding}");
        let logged: Vec<&String> = events
            .iter()
            .flat_map(|e| e.fields.iter().map(|(_, value)| value))
            .collect();
        assert!(logged.iter().any(|v| v.contains("refused")), "{padding}");
        assert!(logged.iter().all(|v| !v.contains(&secret)), "{padding}");
    }
}
