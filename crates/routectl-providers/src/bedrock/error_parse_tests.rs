//! The Bedrock error reader parses the upstream body once, within the core
//! parse cap, and the error carries the parse of the text it carries.
//!
//! The parse counter is thread-local, so each count is taken around the
//! synchronous half of the reader, with no subscriber on the thread: the
//! DEBUG body line formats its own redacted copy only when DEBUG is enabled.

use super::*;
use routectl_core::MAX_ERROR_BODY_BYTES;
use routectl_core::test_utils::capped_parse_count;

const ARN_SENTINEL: &str = "arn:aws:iam::999988887777:role/SentinelRole";

fn parses_during<T>(run: impl FnOnce() -> T) -> (T, usize) {
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        let before = capped_parse_count();
        let out = run();
        (out, capped_parse_count() - before)
    })
}

/// Everything the lane's error path does after the body bytes are read,
/// from the text on.
fn read(status: u16, text: String) -> Error {
    let read =
        UpstreamErrorRead::from_parts(status, &reqwest::header::HeaderMap::new(), text, false);
    map_bedrock_upstream_error("bedrock-invoke", "prov", read)
}

fn validation_envelope(padding: usize) -> String {
    serde_json::json!({
        "__type": "com.amazon.coral.validate#ValidationException",
        "message": format!("extraneous key [bogus_field] is not permitted{}", " ".repeat(padding)),
    })
    .to_string()
}

#[test]
fn in_cap_validation_envelope_is_parsed_once_and_carried() {
    let body = validation_envelope(0);

    let (err, parses) = parses_during(|| read(400, body.clone()));

    assert_eq!(parses, 1);
    let carried = err
        .parsed_body()
        .expect("in-cap envelope carries its parse");
    assert_eq!(
        carried.value().get("message").and_then(Value::as_str),
        Some("extraneous key [bogus_field] is not permitted")
    );
    let Error::Upstream {
        body: carried_text,
        upstream_type,
        ..
    } = &err
    else {
        panic!("expected Error::Upstream, got {err:?}");
    };
    assert_eq!(carried_text, &body);
    assert_eq!(upstream_type.as_deref(), Some("ValidationException"));
}

#[test]
fn over_cap_validation_envelope_is_never_parsed() {
    let body = validation_envelope(MAX_ERROR_BODY_BYTES);
    assert!(body.len() > MAX_ERROR_BODY_BYTES);

    let (err, parses) = parses_during(|| read(400, body));

    assert_eq!(parses, 0);
    assert!(err.parsed_body().is_none());
    let Error::Upstream {
        body: carried_text,
        upstream_type,
        ..
    } = &err
    else {
        panic!("expected Error::Upstream, got {err:?}");
    };
    assert_eq!(upstream_type, &None);
    assert!(
        !carried_text.contains("bogus_field"),
        "an over-cap body must not be carried raw: {} bytes",
        carried_text.len()
    );
}

#[test]
fn access_denied_403_carries_its_envelope_not_the_raw_principal_body() {
    let raw = serde_json::json!({
        "__type": "com.amazonaws.bedrock#AccessDeniedException",
        "message": format!(
            "User: {ARN_SENTINEL} is not authorized to perform: bedrock:InvokeModel on resource: {ARN_SENTINEL}"
        ),
    })
    .to_string();
    assert!(
        UpstreamBody::new(raw.clone())
            .parsed()
            .is_some_and(|p| p.value().to_string().contains(ARN_SENTINEL)),
        "the raw body's parse must hold the sentinel for this check to bite"
    );

    let (err, parses) = parses_during(|| read(403, raw));

    assert_eq!(parses, 1);
    let Error::Upstream {
        body: carried_text,
        upstream_type,
        ..
    } = &err
    else {
        panic!("expected Error::Upstream, got {err:?}");
    };
    assert_eq!(
        carried_text,
        r#"{"error":{"message":"bedrock access denied (AccessDeniedException): missing IAM action bedrock:InvokeModel"}}"#
    );
    assert_eq!(upstream_type.as_deref(), Some("AccessDeniedException"));
    let carried_parse = err.parsed_body().map(|p| p.value().to_string());
    assert!(
        !carried_parse
            .as_deref()
            .is_some_and(|v| v.contains(ARN_SENTINEL)),
        "the carried parse leaked the principal ARN: {carried_parse:?}"
    );
}

const CLEAN: &str = "SENTINEL-CLEAN-TEXT";
const MARKER: &str = "... [truncated]";

/// `(shape, text before the credential, credential, bytes of it a cut at
/// the cap would keep)`, each credential assembled at runtime and long
/// enough for its scrub rule.
fn straddling_credentials() -> [(&'static str, &'static str, String, usize); 5] {
    let bearer_digit = ["a1b2c3", "d4e5f6g7", "h8i9j0"].concat();
    [
        (
            "vendor access key",
            "key ",
            format!("{}{}", ["AK", "IA"].concat(), "Q7".repeat(10)),
            8,
        ),
        ("bearer token, digit", "Bearer ", bearer_digit.clone(), 8),
        ("bearer token, digit, 4 kept", "Bearer ", bearer_digit, 4),
        (
            "bearer token, no digit, 17 kept",
            "Bearer ",
            ["abcdefghijklm", "nopqrstuvwxyz", "ABCDEFGHIJ"].concat(),
            17,
        ),
        (
            "session token",
            "x-amz-security-token=",
            format!("{}{}", "FQoG", "ZXIvYXdz".repeat(4)),
            8,
        ),
    ]
}

/// A carryable 400 envelope whose message runs `{CLEAN}`, padding, then
/// `{before}{credential}`, with 200 empty `*_token` keys the credential-key
/// redaction grows, padded so a cut at the byte cap less the marker falls
/// `kept` bytes into the credential of the redacted text.
fn envelope_with_credential_across_the_cap(before: &str, credential: &str, kept: usize) -> String {
    let envelope = |pad: usize| {
        let mut map = serde_json::Map::new();
        map.insert("__type".into(), "ValidationException".into());
        for i in 0..200 {
            map.insert(format!("k{i:03}_token"), "".into());
        }
        let message = format!("{CLEAN} {} {before}{credential} tail", "x".repeat(pad));
        map.insert("message".into(), message.into());
        Value::Object(map)
    };
    let redacted = routectl_core::redact_prompts_in(&envelope(0)).to_string();
    let at = redacted
        .find(credential)
        .expect("credential in the redacted envelope");
    let pad = MAX_ERROR_BODY_BYTES - MARKER.len() - kept - at;
    envelope(pad).to_string()
}

#[test]
fn request_fault_envelope_across_the_byte_cap_carries_no_part_of_a_credential() {
    for (shape, before, credential, kept) in straddling_credentials() {
        let raw = envelope_with_credential_across_the_cap(before, &credential, kept);
        assert!(
            raw.len() < MAX_ERROR_BODY_BYTES,
            "{shape}: raw body is parsed"
        );

        let err = read(400, raw.clone());

        let Error::Upstream { body: carried, .. } = &err else {
            panic!("{shape}: expected Error::Upstream, got {err:?}");
        };
        let planted = &credential[..kept];
        let client = err.parsed_body().map(|p| p.value().to_string());
        for (surface, text) in [
            ("carried", carried.clone()),
            ("Display", err.to_string()),
            ("Debug", format!("{err:?}")),
            ("client parse", client.unwrap_or_default()),
        ] {
            assert!(!text.contains(planted), "{shape}: {surface} kept {planted}");
        }
        assert!(
            carried.len() <= MAX_ERROR_BODY_BYTES,
            "{shape}: byte ceiling"
        );
        let head = carried.strip_suffix(MARKER).expect("marked cut");
        let upstream = UpstreamBody::new(raw.as_str());
        let redacted = crate::aws_error::redacted_body_text(&upstream);
        assert_eq!(
            redacted.as_bytes().get(head.len()),
            Some(&b' '),
            "{shape}: the cut lands before the space that ends every span"
        );
        let display = err.to_string();
        assert_eq!(display.matches(MARKER).count(), 1, "{shape}: one marker");
        assert!(display.contains(CLEAN), "{shape}: clean text lost");
    }
}
