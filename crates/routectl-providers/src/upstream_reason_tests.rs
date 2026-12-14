//! The closed credential-reason table, driven through the shared read: every
//! recorded capture row recognizes its reason, and nothing short of that
//! exact evidence does.

use super::{CarriedBody, CredentialLane, UpstreamErrorRead};
use reqwest::header::HeaderMap;
use routectl_core::UpstreamReason::{self, CredentialExpired, CredentialInvalid};
use serde_json::Value;

pub const NATIVE_CAPTURE: &str =
    include_str!("../tests/fixtures/bedrock_native_credential_capture.json");
pub const MANTLE_CAPTURE: &str =
    include_str!("../tests/fixtures/bedrock_mantle_credential_capture.json");
pub const NATIVE_SIGV4_DOCUMENTED: &str =
    include_str!("../tests/fixtures/bedrock_native_sigv4_documented.json");
pub const IAM_DENY_403: &str =
    include_str!("../tests/fixtures/bedrock/error_403_access_denied.json");
pub const OAUTH_CAPTURE: &str = include_str!("../tests/fixtures/oauth_credential_capture.json");

/// One recorded response from a capture fixture.
pub struct Captured {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: String,
}

impl Captured {
    /// The read as an AWS-backed (Bedrock or Mantle) seat sees it.
    pub fn read(&self) -> UpstreamErrorRead {
        self.read_on_seat(true)
    }

    /// The read as a seat that is (`true`) or is not AWS-backed sees it.
    pub fn read_on_seat(&self, aws_backed: bool) -> UpstreamErrorRead {
        UpstreamErrorRead::from_parts(self.status, &self.headers, self.body.clone(), false)
            .aws_backed(aws_backed)
    }

    /// The read as a seat that is not AWS-backed sees it on `lane`.
    pub fn read_on_lane(&self, lane: Option<CredentialLane>) -> UpstreamErrorRead {
        self.read_on_seat(false).credential_lane(lane)
    }
}

fn responses(fixture: &str) -> serde_json::Map<String, Value> {
    let doc: Value = serde_json::from_str(fixture).expect("capture fixture is JSON");
    doc["responses"]
        .as_object()
        .expect("capture fixture has a responses object")
        .clone()
}

/// The response recorded under `key`, with its `x-amzn-errortype` header.
pub fn captured(fixture: &str, key: &str) -> Captured {
    let row = responses(fixture)
        .remove(key)
        .unwrap_or_else(|| panic!("no capture row {key}"));
    let mut headers = HeaderMap::new();
    if let Some(value) = row["x-amzn-errortype"].as_str() {
        headers.insert("x-amzn-errortype", value.parse().expect("header value"));
    }
    Captured {
        status: u16::try_from(row["status"].as_u64().expect("status")).expect("u16 status"),
        headers,
        body: row["body"].as_str().expect("body").to_string(),
    }
}

pub fn headers_with_type(value: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-amzn-errortype", value.parse().expect("header value"));
    headers
}

fn reason_of(read: UpstreamErrorRead) -> Option<UpstreamReason> {
    read.into_error("p", CarriedBody::Original, None)
        .upstream_reason()
}

/// Every capture row and the reason it is evidence of.
pub const CAPTURE_ROWS: [(&str, &str, UpstreamReason); 12] = [
    (NATIVE_CAPTURE, "expired-invoke", CredentialExpired),
    (NATIVE_CAPTURE, "expired-converse", CredentialExpired),
    (NATIVE_CAPTURE, "invalid-invoke", CredentialInvalid),
    (NATIVE_CAPTURE, "invalid-converse", CredentialInvalid),
    (MANTLE_CAPTURE, "mantle-chat-expired", CredentialExpired),
    (
        MANTLE_CAPTURE,
        "mantle-responses-expired",
        CredentialExpired,
    ),
    (
        MANTLE_CAPTURE,
        "mantle-anthropic-expired",
        CredentialExpired,
    ),
    (
        MANTLE_CAPTURE,
        "mantle-chat-expired-security-token",
        CredentialExpired,
    ),
    (
        MANTLE_CAPTURE,
        "mantle-responses-expired-security-token",
        CredentialExpired,
    ),
    (
        MANTLE_CAPTURE,
        "mantle-anthropic-expired-security-token",
        CredentialExpired,
    ),
    (MANTLE_CAPTURE, "mantle-chat-invalid", CredentialInvalid),
    (
        MANTLE_CAPTURE,
        "mantle-anthropic-invalid",
        CredentialInvalid,
    ),
];

#[test]
fn every_capture_row_recognizes_its_reason() {
    for (fixture, key, want) in CAPTURE_ROWS {
        let got = reason_of(captured(fixture, key).read());

        assert_eq!(got, Some(want), "{key}");
    }
}

#[test]
fn the_row_table_covers_every_recorded_response() {
    let mut recorded: Vec<String> = [NATIVE_CAPTURE, MANTLE_CAPTURE]
        .into_iter()
        .flat_map(|fixture| responses(fixture).into_iter().map(|(key, _)| key))
        .collect();
    let mut rows: Vec<String> = CAPTURE_ROWS
        .iter()
        .map(|(_, key, _)| (*key).to_string())
        .collect();
    recorded.sort();
    rows.sort();

    assert_eq!(rows, recorded);
}

#[test]
fn a_capture_body_truncated_at_the_cap_is_not_evidence() {
    let row = captured(NATIVE_CAPTURE, "expired-invoke");

    let got = reason_of(
        UpstreamErrorRead::from_parts(row.status, &row.headers, row.body, true).aws_backed(true),
    );

    assert_eq!(got, None);
}

#[test]
fn evidence_short_of_a_recorded_row_yields_no_reason() {
    let deny = "AccessDeniedException:urn:example:ignored-suffix";
    let none = HeaderMap::new();
    let cases: [(&str, u16, HeaderMap, &str); 20] = [
        ("status 401 alone", 401, none.clone(), ""),
        ("status 403 alone", 403, none.clone(), ""),
        (
            "bare AccessDeniedException, IAM deny body",
            403,
            headers_with_type(deny),
            IAM_DENY_403,
        ),
        (
            "bare AccessDeniedException, no message",
            403,
            headers_with_type(deny),
            "{}",
        ),
        (
            "expired message without the AccessDeniedException type",
            403,
            none.clone(),
            r#"{"Message":"Bearer Token has expired"}"#,
        ),
        (
            "expired message under another AWS type",
            403,
            headers_with_type("ValidationException"),
            r#"{"Message":"Bearer Token has expired"}"#,
        ),
        (
            "native expired message on a 401",
            401,
            headers_with_type(deny),
            r#"{"Message":"Bearer Token has expired"}"#,
        ),
        (
            "native message with trailing text",
            403,
            headers_with_type(deny),
            r#"{"Message":"Bearer Token has expired."}"#,
        ),
        (
            "permission_error carrying a recorded message",
            403,
            none.clone(),
            r#"{"type":"error","error":{"type":"permission_error","message":"Invalid bearer token"}}"#,
        ),
        (
            "anthropic type with an openai code (conflicting vocabularies)",
            401,
            none.clone(),
            r#"{"error":{"type":"authentication_error","code":"invalid_api_key","message":"Invalid bearer token"}}"#,
        ),
        (
            "openai code with a foreign type (conflicting vocabularies)",
            401,
            none.clone(),
            r#"{"error":{"type":"authentication_error_x","code":"invalid_api_key","message":"Invalid bearer token"}}"#,
        ),
        (
            "openai type without the invalid_api_key code",
            401,
            none.clone(),
            r#"{"error":{"type":"permission_denied_error","message":"Invalid bearer token"}}"#,
        ),
        (
            "recorded mantle message on a 403",
            403,
            none.clone(),
            r#"{"error":{"type":"authentication_error","message":"Invalid bearer token"}}"#,
        ),
        (
            "the invalid security token message (also an opt-in-region answer)",
            401,
            none.clone(),
            r#"{"error":{"code":"invalid_api_key","message":"The security token included in the request is invalid"}}"#,
        ),
        (
            "a reason token inside an unrecognized mantle body",
            401,
            none.clone(),
            r#"{"error":{"code":"invalid_api_key","message":"credential-expired"}}"#,
        ),
        (
            "a reason token inside an unrecognized native body",
            403,
            headers_with_type(deny),
            r#"{"Message":"credential-invalid"}"#,
        ),
        (
            "signature prefix in another case",
            401,
            none.clone(),
            r#"{"error":{"type":"authentication_error","message":"signature expired: 20261016T163056Z"}}"#,
        ),
        (
            "signature prefix not at the start",
            401,
            none.clone(),
            r#"{"error":{"type":"authentication_error","message":"x Signature expired: 20261016T163056Z"}}"#,
        ),
        (
            "signature phrase without the prefix delimiter",
            401,
            none.clone(),
            r#"{"error":{"type":"authentication_error","message":"Signature expired"}}"#,
        ),
        (
            "native message under both message keys, disagreeing",
            403,
            headers_with_type(deny),
            r#"{"Message":"Bearer Token has expired","message":"Authentication failed: Please make sure your API Key is valid."}"#,
        ),
    ];
    for (name, status, headers, body) in cases {
        let got = reason_of(
            UpstreamErrorRead::from_parts(status, &headers, body, false).aws_backed(true),
        );

        assert_eq!(got, None, "{name}");
    }
}

#[test]
fn every_table_row_cites_a_capture_that_recognizes_its_reason() {
    for row in &super::REASON_TABLE {
        let (file, key) = row.evidence;
        let fixture = match file {
            "bedrock_native_credential_capture.json" => NATIVE_CAPTURE,
            "bedrock_mantle_credential_capture.json" => MANTLE_CAPTURE,
            "bedrock_native_sigv4_documented.json" => NATIVE_SIGV4_DOCUMENTED,
            "oauth_credential_capture.json" => OAUTH_CAPTURE,
            other => panic!("row cites an uncommitted fixture {other}"),
        };
        let response = captured(fixture, key);

        let got = reason_of(match row.vocabulary.lane() {
            None => response.read(),
            lane => response.read_on_lane(lane),
        });

        assert_eq!(got, Some(row.reason), "{file}#{key}");
    }
}

/// Every OAuth capture row, the lane it was recorded on, and the reason it
/// is evidence of.
const OAUTH_ROWS: [(&str, CredentialLane, UpstreamReason); 2] = [
    (
        "anthropic-oauth-invalid",
        CredentialLane::AnthropicOAuth,
        CredentialInvalid,
    ),
    (
        "codex-oauth-invalid-issuer",
        CredentialLane::ChatgptOAuth,
        CredentialInvalid,
    ),
];

#[test]
fn every_oauth_capture_row_recognizes_its_reason_on_its_lane() {
    for (key, lane, want) in OAUTH_ROWS {
        let got = reason_of(captured(OAUTH_CAPTURE, key).read_on_lane(Some(lane)));

        assert_eq!(got, Some(want), "{key}");
    }
}

#[test]
fn the_oauth_rows_cover_every_recorded_oauth_response() {
    let mut recorded: Vec<String> = responses(OAUTH_CAPTURE)
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let mut rows: Vec<String> = OAUTH_ROWS
        .iter()
        .map(|(key, ..)| (*key).to_string())
        .collect();
    recorded.sort();
    rows.sort();

    assert_eq!(rows, recorded);
}

/// The rejection corpus files the OAuth capture copies, by response key.
const OAUTH_CORPUS: [(&str, &str); 2] = [
    (
        "anthropic-oauth-invalid",
        include_str!(
            "../../routectl-router/tests/fixtures/rejections/anthropic-api/oauth-token-invalid-anthropic.json"
        ),
    ),
    (
        "codex-oauth-invalid-issuer",
        include_str!(
            "../../routectl-router/tests/fixtures/rejections/openai-responses/oauth-token-invalid-issuer-codex.json"
        ),
    ),
];

#[test]
fn each_oauth_capture_row_is_its_corpus_fixture_verbatim() {
    for (key, corpus) in OAUTH_CORPUS {
        let corpus: Value = serde_json::from_str(corpus).expect("corpus fixture is JSON");

        let row = captured(OAUTH_CAPTURE, key);

        assert_eq!(
            Some(u64::from(row.status)),
            corpus["status"].as_u64(),
            "{key}"
        );
        assert_eq!(Some(row.body.as_str()), corpus["body"].as_str(), "{key}");
        assert!(row.headers.is_empty(), "{key}: no header was recorded");
    }
}

#[test]
fn the_codex_envelope_lifts_its_type_and_code_beside_the_top_level_status() {
    let row = captured(OAUTH_CAPTURE, "codex-oauth-invalid-issuer");
    let body: Value = serde_json::from_str(&row.body).expect("body is JSON");
    assert_eq!(
        body["status"], 401,
        "the capture carries the sibling status"
    );

    let tokens = row
        .read_on_lane(Some(CredentialLane::ChatgptOAuth))
        .tokens();

    assert_eq!(
        tokens,
        (
            Some("invalid_request_error".to_string()),
            Some("invalid_issuer".to_string())
        )
    );
}

#[test]
fn an_oauth_capture_off_its_own_lane_yields_no_reason() {
    for (key, lane, _) in OAUTH_ROWS {
        let other = match lane {
            CredentialLane::AnthropicOAuth => CredentialLane::ChatgptOAuth,
            CredentialLane::ChatgptOAuth => CredentialLane::AnthropicOAuth,
        };
        let row = captured(OAUTH_CAPTURE, key);
        let seats = [
            ("no lane", row.read_on_lane(None)),
            ("the other lane", row.read_on_lane(Some(other))),
            ("an AWS-backed seat", row.read()),
            (
                "an AWS-backed seat naming the lane",
                row.read().credential_lane(Some(lane)),
            ),
        ];

        for (seat, read) in seats {
            assert_eq!(reason_of(read), None, "{key} on {seat}");
        }
    }
}

#[test]
fn a_mantle_capture_on_an_oauth_lane_yields_no_reason() {
    let lanes = [CredentialLane::AnthropicOAuth, CredentialLane::ChatgptOAuth];
    for (fixture, key, _) in CAPTURE_ROWS {
        for lane in lanes {
            let got = reason_of(captured(fixture, key).read_on_lane(Some(lane)));

            assert_eq!(got, None, "{key} on {lane:?}");
        }
    }
}

#[test]
fn a_401_short_of_an_oauth_row_yields_no_reason() {
    use CredentialLane::{AnthropicOAuth, ChatgptOAuth};
    let anthropic = |message: &str| {
        format!(
            r#"{{"error":{{"message":"{message}","type":"authentication_error"}},"type":"error"}}"#
        )
    };
    let codex = |code: &str, kind: &str, message: &str| {
        format!(
            r#"{{"error":{{"code":"{code}","message":"{message}","param":null,"type":"{kind}"}},"status":401}}"#
        )
    };
    const INVALID_OAUTH: &str = "OAuth access token is invalid.";
    const WRONG_ISSUER: &str = "Your authentication token is not from a valid issuer.";
    let cases: [(&str, CredentialLane, u16, String); 11] = [
        (
            "anthropic: the non-OAuth junk answer",
            AnthropicOAuth,
            401,
            anthropic("invalid x-api-key"),
        ),
        (
            "anthropic: the message without its period",
            AnthropicOAuth,
            401,
            anthropic("OAuth access token is invalid"),
        ),
        (
            "anthropic: the mantle invalid message",
            AnthropicOAuth,
            401,
            anthropic("Invalid bearer token"),
        ),
        (
            "anthropic: the message on a 403",
            AnthropicOAuth,
            403,
            anthropic(INVALID_OAUTH),
        ),
        (
            "anthropic: the message under permission_error",
            AnthropicOAuth,
            401,
            anthropic(INVALID_OAUTH).replace("authentication_error", "permission_error"),
        ),
        (
            "anthropic: the message with a code",
            AnthropicOAuth,
            401,
            format!(
                r#"{{"error":{{"code":"x","message":"{INVALID_OAUTH}","type":"authentication_error"}},"type":"error"}}"#
            ),
        ),
        (
            "codex: the non-JWT junk answer",
            ChatgptOAuth,
            401,
            codex(
                "api_key_not_supported",
                "invalid_request_error",
                WRONG_ISSUER,
            ),
        ),
        (
            "codex: the issuer code with another message",
            ChatgptOAuth,
            401,
            codex("invalid_issuer", "invalid_request_error", "Unauthorized"),
        ),
        (
            "codex: the issuer code under another type",
            ChatgptOAuth,
            401,
            codex("invalid_issuer", "authentication_error", WRONG_ISSUER),
        ),
        (
            "codex: the issuer answer on a 403",
            ChatgptOAuth,
            403,
            codex("invalid_issuer", "invalid_request_error", WRONG_ISSUER),
        ),
        (
            "codex: the issuer message with no code",
            ChatgptOAuth,
            401,
            format!(r#"{{"error":{{"message":"{WRONG_ISSUER}","type":"invalid_request_error"}}}}"#),
        ),
    ];
    for (name, lane, status, body) in cases {
        let read = UpstreamErrorRead::from_parts(status, &HeaderMap::new(), body, false)
            .credential_lane(Some(lane));

        assert_eq!(reason_of(read), None, "{name}");
    }
}

#[test]
fn an_oauth_capture_truncated_at_the_cap_is_not_evidence() {
    for (key, lane, _) in OAUTH_ROWS {
        let row = captured(OAUTH_CAPTURE, key);

        let got = reason_of(
            UpstreamErrorRead::from_parts(row.status, &row.headers, row.body, true)
                .credential_lane(Some(lane)),
        );

        assert_eq!(got, None, "{key}");
    }
}

/// Every documented SigV4 row: the key, where it carries the AWS type
/// (`true` for the `x-amzn-errortype` header, `false` for the body
/// `__type`), and the reason it is evidence of.
const DOCUMENTED_SIGV4_ROWS: [(&str, bool, UpstreamReason); 2] = [
    ("expired-token-header-type", true, CredentialExpired),
    ("expired-token-body-type", false, CredentialExpired),
];

#[test]
fn an_expired_token_typed_in_the_header_or_the_body_is_credential_expired() {
    for (key, typed_by_header, want) in DOCUMENTED_SIGV4_ROWS {
        let row = captured(NATIVE_SIGV4_DOCUMENTED, key);
        assert_eq!(
            row.headers.contains_key("x-amzn-errortype"),
            typed_by_header,
            "{key}: the type comes from one source only"
        );
        assert_eq!(row.body.contains("__type"), !typed_by_header, "{key}");

        let got = reason_of(row.read());

        assert_eq!(got, Some(want), "{key}");
    }
}

#[test]
fn the_documented_rows_cover_every_documented_response() {
    let mut documented: Vec<String> = responses(NATIVE_SIGV4_DOCUMENTED)
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let mut rows: Vec<String> = DOCUMENTED_SIGV4_ROWS
        .iter()
        .map(|(key, ..)| (*key).to_string())
        .collect();
    documented.sort();
    rows.sort();

    assert_eq!(rows, documented);
}

#[test]
fn an_expired_token_short_of_the_documented_row_yields_no_reason() {
    const EXPIRED: &str = "ExpiredTokenException:urn:example:ignored-suffix";
    const EXPIRED_MESSAGE: &str =
        r#"{"message":"The security token included in the request has expired"}"#;
    let mut conflicting = headers_with_type(EXPIRED);
    conflicting.append(
        "x-amzn-errortype",
        "AccessDeniedException:urn:example:ignored-suffix"
            .parse()
            .expect("header value"),
    );
    let mut repeated = headers_with_type(EXPIRED);
    repeated.append("x-amzn-errortype", EXPIRED.parse().expect("header value"));
    let none = HeaderMap::new();
    let cases: [(&str, u16, HeaderMap, &str); 10] = [
        (
            "UnrecognizedClientException with the invalid token message (also an opt-in-region answer)",
            403,
            headers_with_type("UnrecognizedClientException:urn:example:ignored-suffix"),
            r#"{"message":"The security token included in the request is invalid"}"#,
        ),
        (
            "UnrecognizedClientException typed in the body",
            403,
            none.clone(),
            r#"{"__type":"com.example.synthetic#UnrecognizedClientException","message":"The security token included in the request is invalid"}"#,
        ),
        (
            "ExpiredTokenException on a 400",
            400,
            headers_with_type(EXPIRED),
            EXPIRED_MESSAGE,
        ),
        (
            "ExpiredTokenException on a 401",
            401,
            headers_with_type(EXPIRED),
            EXPIRED_MESSAGE,
        ),
        (
            "ExpiredTokenException with a code",
            403,
            headers_with_type(EXPIRED),
            r#"{"code":"ExpiredToken","message":"The security token included in the request has expired"}"#,
        ),
        (
            "conflicting duplicate type header",
            403,
            conflicting,
            EXPIRED_MESSAGE,
        ),
        (
            "repeated identical type header",
            403,
            repeated,
            EXPIRED_MESSAGE,
        ),
        (
            "the expired message with no type",
            403,
            none.clone(),
            EXPIRED_MESSAGE,
        ),
        (
            "ExpiredTokenException in a nested error envelope",
            403,
            headers_with_type(EXPIRED),
            r#"{"error":{"message":"The security token included in the request has expired"}}"#,
        ),
        (
            "ExpiredTokenException as a nested error type",
            403,
            none,
            r#"{"error":{"type":"ExpiredTokenException","message":"The security token included in the request has expired"}}"#,
        ),
    ];
    for (name, status, headers, body) in cases {
        let got = reason_of(
            UpstreamErrorRead::from_parts(status, &headers, body, false).aws_backed(true),
        );

        assert_eq!(got, None, "{name}");
    }
}

#[test]
fn a_documented_expired_token_on_a_seat_that_is_not_aws_backed_yields_no_reason() {
    for (key, ..) in DOCUMENTED_SIGV4_ROWS {
        let got = reason_of(captured(NATIVE_SIGV4_DOCUMENTED, key).read_on_seat(false));

        assert_eq!(got, None, "{key}");
    }
}

#[test]
fn a_documented_expired_token_truncated_at_the_cap_is_not_evidence() {
    for (key, ..) in DOCUMENTED_SIGV4_ROWS {
        let row = captured(NATIVE_SIGV4_DOCUMENTED, key);

        let got = reason_of(
            UpstreamErrorRead::from_parts(row.status, &row.headers, row.body, true)
                .aws_backed(true),
        );

        assert_eq!(got, None, "{key}");
    }
}

/// A 403 row for the carried-body check: the `x-amzn-errortype` header
/// value, the body, and the message of the envelope it must be carried in,
/// or `None` when it is not AWS-shaped and keeps the plain-text carry.
pub type Carry403Row = (
    &'static str,
    Option<&'static str>,
    &'static str,
    Option<&'static str>,
);

/// The plain-text carry a non-AWS 403 keeps: no parse, so the ingress shows
/// the bare status.
pub const PLAIN_403_TEXT: &str = "bedrock access denied";

pub const CARRY_403_ROWS: [Carry403Row; 5] = [
    (
        "html proxy page, no header",
        None,
        "<html>Forbidden</html>",
        None,
    ),
    (
        "json proxy body, no type or action",
        None,
        r#"{"message":"Forbidden"}"#,
        None,
    ),
    ("empty body, no header", None, "", None),
    (
        "type from the header",
        Some("AccessDeniedException:urn:example:ignored-suffix"),
        "<html>Forbidden</html>",
        Some("bedrock access denied (AccessDeniedException)"),
    ),
    (
        "IAM action, no type",
        None,
        r#"{"message":"User: arn:aws:iam::123456789012:role/App is not authorized to perform: bedrock:InvokeModel on resource: x"}"#,
        Some("bedrock access denied: missing IAM action bedrock:InvokeModel"),
    ),
];

/// The read for a [`CARRY_403_ROWS`] row.
pub fn carry_403_read(header: Option<&str>, body: &str) -> UpstreamErrorRead {
    let headers = header.map_or_else(HeaderMap::new, headers_with_type);
    UpstreamErrorRead::from_parts(403, &headers, body, false)
}

/// Assert `err` carries what `row` expects: the built envelope for an
/// AWS-shaped 403, else the plain text with no parse.
pub fn assert_403_carry(lane: &str, row: &Carry403Row, err: &routectl_core::Error) {
    let (name, _, _, want) = row;
    let routectl_core::Error::Upstream { body, .. } = err else {
        panic!("{lane} {name}: expected Error::Upstream, got {err:?}");
    };
    match want {
        Some(message) => {
            let carried = err
                .parsed_body()
                .and_then(routectl_core::ParsedErrorBody::error_message);
            assert_eq!(carried, Some(*message), "{lane} {name}");
        }
        None => {
            assert!(
                err.parsed_body().is_none(),
                "{lane} {name}: plain carry has no parse"
            );
            assert_eq!(body, PLAIN_403_TEXT, "{lane} {name}");
        }
    }
}

/// A 403 whose message names a principal: the body, and the scrubbed
/// message its envelope must carry.
pub type Principal403Row = (&'static str, &'static str, &'static str);

pub const PRINCIPAL_403_ROWS: [Principal403Row; 5] = [
    (
        "nested envelope without a type naming the principal",
        r#"{"error":{"message":"User: arn:aws:iam::123456789012:user/alice is not authorized to perform: bedrock:InvokeModel on resource: arn:aws:bedrock:us-east-1:123456789012:foundation-model/x"}}"#,
        "bedrock access denied: missing IAM action bedrock:InvokeModel",
    ),
    (
        "first-party envelope naming an assumed role",
        r#"{"error":{"type":"permission_denied_error","message":"User: arn:aws:sts::123456789012:assumed-role/R/s is not authorized to perform: bedrock-mantle:CreateInference on resource: x"}}"#,
        "bedrock access denied (permission_denied_error): missing IAM action bedrock-mantle:CreateInference",
    ),
    (
        "first-party envelope naming only an account id",
        r#"{"type":"error","error":{"type":"permission_error","message":"account 123456789012 is not enabled"}}"#,
        "bedrock access denied (permission_error)",
    ),
    (
        "markers spelled with JSON escapes",
        r#"{"error":{"type":"permission_denied_error","message":"\u0055ser: \u0061rn:aws:iam::12345\u0036789012:user/alice is not authorized"}}"#,
        "bedrock access denied (permission_denied_error)",
    ),
    (
        "principal named by the Principal field with an ARN",
        r#"{"error":{"type":"permission_denied_error","message":"Principal: arn:aws-us-gov:iam::123456789012:role/R is not authorized"}}"#,
        "bedrock access denied (permission_denied_error)",
    ),
];

/// A first-party 403 naming no principal: carried as read, message intact.
pub const FIRST_PARTY_403: &str = r#"{"type":"error","error":{"type":"permission_error","message":"you do not have permission"}}"#;

pub fn has_account_id_run(text: &str) -> bool {
    text.as_bytes()
        .windows(12)
        .any(|w| w.iter().all(u8::is_ascii_digit))
}

/// Assert no surface of `text` names a principal.
pub fn assert_no_principal(surface: &str, text: &str) {
    assert!(!text.contains("arn:"), "{surface} leaked an ARN: {text}");
    assert!(
        !text.contains("Principal:"),
        "{surface} leaked the principal: {text}"
    );
    assert!(
        !has_account_id_run(text),
        "{surface} leaked an account id: {text}"
    );
    assert!(
        !text.contains("User:"),
        "{surface} leaked the principal: {text}"
    );
}

/// Assert a principal-bearing 403 was carried as the scrubbed envelope and
/// that neither the carried body nor any captured log field names the
/// principal.
pub fn assert_principal_scrubbed(
    lane: &str,
    row: &Principal403Row,
    err: &routectl_core::Error,
    events: &[routectl_testkit::CapturedEvent],
) {
    let (name, _, want) = row;
    let routectl_core::Error::Upstream { body, .. } = err else {
        panic!("{lane} {name}: expected Error::Upstream, got {err:?}");
    };
    let carried = err
        .parsed_body()
        .and_then(routectl_core::ParsedErrorBody::error_message);
    assert_eq!(carried, Some(*want), "{lane} {name}");
    assert_no_principal(&format!("{lane} {name} carried body"), body);
    let logged: Vec<&str> = events
        .iter()
        .flat_map(|e| e.fields.iter().map(|(_, v)| v.as_str()))
        .collect();
    assert!(
        events.iter().any(|e| e.level == tracing::Level::WARN),
        "{lane} {name}: the failure WARN fired"
    );
    for value in logged {
        assert_no_principal(&format!("{lane} {name} log field"), value);
    }
}

#[test]
fn an_aws_403_envelope_never_carries_the_lane_message() {
    let row = &PRINCIPAL_403_ROWS[0];
    let read = UpstreamErrorRead::from_parts(403, &HeaderMap::new(), row.1, false);
    let lane_message = read.text().to_string();

    let carried = read.aws_carried(lane_message);

    let CarriedBody::Built(body) = carried else {
        panic!("an AWS-shaped 403 is carried as the built envelope");
    };
    let message = body
        .parsed()
        .and_then(routectl_core::ParsedErrorBody::error_message);
    assert_eq!(message, Some(row.2));
    assert_no_principal("carried envelope", body.text());
}

#[test]
fn a_capture_row_on_a_seat_that_is_not_aws_backed_yields_no_reason() {
    for (fixture, key, _) in CAPTURE_ROWS {
        let got = reason_of(captured(fixture, key).read_on_seat(false));

        assert_eq!(got, None, "{key}");
    }
}

#[test]
fn an_unbounded_nested_code_on_a_403_never_reaches_the_error() {
    let body = r#"{"error":{"type":"permission_denied_error","code":"arn:aws:iam::123456789012:user/alice","message":"denied"}}"#;
    for aws_backed in [false, true] {
        let read = UpstreamErrorRead::from_parts(403, &HeaderMap::new(), body, false)
            .aws_backed(aws_backed);

        let err = read.into_error("p", CarriedBody::Original, None);

        let routectl_core::Error::Upstream {
            upstream_type,
            upstream_code,
            ..
        } = &err
        else {
            panic!("expected Error::Upstream");
        };
        assert_eq!(upstream_code.as_deref(), None, "aws_backed={aws_backed}");
        assert_eq!(
            upstream_type.as_deref(),
            Some("permission_denied_error"),
            "aws_backed={aws_backed}: a bounded type survives"
        );
    }
}

#[test]
fn a_first_party_403_keeps_its_nested_tokens() {
    let read = UpstreamErrorRead::from_parts(403, &HeaderMap::new(), FIRST_PARTY_403, false);

    let (upstream_type, _) = read.tokens();

    assert_eq!(upstream_type.as_deref(), Some("permission_error"));
}

#[test]
fn a_principal_in_any_string_leaf_needs_the_scrub_on_a_non_aws_seat() {
    let cases = [
        (
            "string-valued error",
            r#"{"error":"User: arn:aws:iam::123456789012:user/alice"}"#,
            true,
        ),
        (
            "ARN in error.param",
            r#"{"error":{"type":"permission_denied_error","message":"denied","param":"arn:aws:iam::123456789012:user/alice"}}"#,
            true,
        ),
        (
            "Principal ARN in a sibling of error",
            r#"{"error":{"type":"permission_error","message":"denied"},"detail":{"why":"Principal: arn:aws:iam::123456789012:role/R"}}"#,
            true,
        ),
        (
            "escaped ARN inside an array leaf",
            r#"{"error":{"type":"permission_error","message":"denied","hints":["\u0061rn:aws:iam::123456789012:role/R"]}}"#,
            true,
        ),
        (
            "assumed-role path after an arn",
            r#"{"error":{"type":"permission_error","message":"arn:aws:sts::123456789012:assumed-role/R/s"}}"#,
            true,
        ),
        (
            "account id after the word account",
            r#"{"error":{"type":"permission_error","message":"account 123456789012 is not enabled"}}"#,
            true,
        ),
        (
            "first-party 403 naming no principal",
            FIRST_PARTY_403,
            false,
        ),
    ];
    for (name, body, want) in cases {
        let read = UpstreamErrorRead::from_parts(403, &HeaderMap::new(), body, false);

        assert_eq!(read.needs_access_denied_scrub(), want, "{name}");
    }
}

/// 403 bodies on a non-AWS seat that name no AWS principal, though they hold
/// loose markers: each is carried as read, its message intact.
pub const LOOSE_MARKER_403_ROWS: [(&str, &str); 6] = [
    (
        "arn:aws inside a longer word",
        r#"{"error":{"type":"permission_error","message":"the setting yarn:aws:plugin is not allowed"}}"#,
    ),
    (
        "moderation 403 echoing the flagged input",
        r#"{"error":{"code":403,"message":"Your input was flagged","metadata":{"reasons":["harassment"],"flagged_input":"User: call me at 447700900123 ...","provider_name":"x","model_slug":"y"}}}"#,
    ),
    (
        "anthropic 403 with a request id sibling",
        r#"{"type":"error","error":{"type":"permission_error","message":"Your API key does not have permission to use the specified resource."},"request_id":"req_011CQ123456789012345678"}"#,
    ),
    (
        "a word ending in arn:",
        r#"{"error":{"type":"permission_error","message":"learn: this key cannot call the model; warn: retry later"}}"#,
    ),
    (
        "a millisecond timestamp",
        r#"{"error":{"type":"permission_error","message":"denied at 1760671234567"}}"#,
    ),
    (
        "an arn of another scheme",
        r#"{"error":{"type":"permission_error","message":"urn:uuid:x or arn:partner:thing is not allowed"}}"#,
    ),
];

#[test]
fn a_403_with_only_loose_markers_on_a_non_aws_seat_needs_no_scrub() {
    for (name, body) in LOOSE_MARKER_403_ROWS {
        let read = UpstreamErrorRead::from_parts(403, &HeaderMap::new(), body, false);

        assert!(!read.needs_access_denied_scrub(), "{name}");
    }
}

fn string_leaves<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|v| string_leaves(v, out)),
        Value::Object(map) => map.values().for_each(|v| string_leaves(v, out)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

#[test]
fn the_envelope_scrub_leaves_every_loose_marker_string_unchanged() {
    let planted = "User: arn:aws:iam::123456789012:user/alice";
    assert!(
        matches!(
            routectl_core::scrub_upstream_text(planted),
            std::borrow::Cow::Owned(_)
        ),
        "the scrub rewrites a principal-bearing string"
    );
    for (name, body) in LOOSE_MARKER_403_ROWS {
        let parsed: Value = serde_json::from_str(body).expect("row parses");
        let mut leaves = Vec::new();
        string_leaves(&parsed, &mut leaves);
        assert!(leaves.len() > 1, "{name}: the row holds string leaves");

        for leaf in leaves {
            let scrubbed = routectl_core::scrub_upstream_text(leaf);

            assert!(
                matches!(scrubbed, std::borrow::Cow::Borrowed(_)),
                "{name}: {leaf:?} became {scrubbed:?}"
            );
        }
    }
}

/// A first-party 403 whose `error.message` names a principal inside a JSON
/// string, and the scrubbed message its envelope must carry.
pub const PRINCIPAL_IN_JSON_STRING_403_ROWS: [Principal403Row; 3] = [
    (
        "plain ARN in error.message",
        r#"{"type":"error","error":{"type":"permission_error","message":"denied for arn:aws:iam::123456789012:role/App"}}"#,
        "bedrock access denied (permission_error)",
    ),
    (
        "percent-encoded ARN in error.message",
        r#"{"type":"error","error":{"type":"permission_error","message":"denied for arn%3Aaws%3Aiam%3A%3A123456789012%3Arole%2FApp"}}"#,
        "bedrock access denied (permission_error)",
    ),
    (
        "accountId key in error.message",
        r#"{"type":"error","error":{"type":"permission_error","message":"denied: accountId=123456789012"}}"#,
        "bedrock access denied (permission_error)",
    ),
];

/// Assert a [`PRINCIPAL_IN_JSON_STRING_403_ROWS`] row was carried as the
/// scrubbed envelope, with no ARN head or account id left in the body.
pub fn assert_json_string_principal_scrubbed(
    lane: &str,
    row: &Principal403Row,
    err: &routectl_core::Error,
) {
    let (name, _, want) = row;
    let routectl_core::Error::Upstream { body, .. } = err else {
        panic!("{lane} {name}: expected Error::Upstream, got {err:?}");
    };
    let carried = err
        .parsed_body()
        .and_then(routectl_core::ParsedErrorBody::error_message);
    assert_eq!(carried, Some(*want), "{lane} {name}");
    let lower = body.to_ascii_lowercase();
    assert!(
        !lower.contains("arn:") && !lower.contains("arn%3a"),
        "{lane} {name} leaked an ARN: {body}"
    );
    assert!(
        !has_account_id_run(body),
        "{lane} {name} leaked an account id: {body}"
    );
}
