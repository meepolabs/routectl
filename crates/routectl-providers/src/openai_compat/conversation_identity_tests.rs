//! The openai-compat egress sends `x-opencode-session` to opencode.ai on
//! every request: the hashed conversation key, else the router's carried
//! fallback id, else a fresh id. An operator `header_extras` value for the
//! same header wins, and a host without a row gets no header.

use std::collections::BTreeMap;

use reqwest::header::HeaderMap;
use routectl_core::ChatRequest;

use super::{OpenAiCompatConfig, OpenAiCompatProvider};

const HEADER: &str = "x-opencode-session";
const OPENCODE_GO: &str = "https://opencode.ai/zen/go/v1";
const SESSION: &str = "opencode-conv-4c1d";
// printf '%s' opencode-conv-4c1d | sha256sum
const SESSION_SHA256: &str = "73662590cb8e0301ab080ac60a9d2602a528cfb4a70285b1b61999475fb91d2a";
const OTHER_SESSION: &str = "opencode-conv-9e02";
const CARRIED_FALLBACK: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn provider(base_url: &str) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        "compat-conversation",
        base_url,
        "test-key",
    ))
}

fn request(session: Option<&str>, fallback: Option<&str>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "glm-5".into(),
        ..Default::default()
    };
    req.routectl_internal.inbound_session_key = session.map(str::to_string);
    req.routectl_internal.conversation_fallback_id = fallback.map(str::to_string);
    req
}

fn headers(provider: &OpenAiCompatProvider, req: &ChatRequest) -> HeaderMap {
    provider
        .build_headers(req, Some("test-key"))
        .expect("build headers")
}

fn session_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(HEADER)
        .map(|v| v.to_str().expect("ascii header").to_string())
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn opencode_header_is_the_session_key_hash() {
    let provider = provider(OPENCODE_GO);

    let first = session_header(&headers(&provider, &request(Some(SESSION), None)));
    let second = session_header(&headers(&provider, &request(Some(SESSION), None)));
    let other = session_header(&headers(&provider, &request(Some(OTHER_SESSION), None)));

    assert_eq!(first.as_deref(), Some(SESSION_SHA256));
    assert_eq!(first, second);
    let other = other.expect("another conversation keyed");
    assert_ne!(Some(other), first);
}

#[test]
fn opencode_header_prefers_the_key_hash_over_a_carried_fallback() {
    let provider = provider(OPENCODE_GO);

    let sent = session_header(&headers(
        &provider,
        &request(Some(SESSION), Some(CARRIED_FALLBACK)),
    ));

    assert_eq!(sent.as_deref(), Some(SESSION_SHA256));
}

#[test]
fn operator_header_extras_wins_over_opencode_session() {
    let operator_value = "operator-pinned-session";
    let cases: [(&str, OpenAiCompatProvider, ChatRequest); 2] = [
        (
            "provider config header_extras",
            OpenAiCompatProvider::new(OpenAiCompatConfig {
                header_extras: vec![(HEADER.to_string(), operator_value.to_string())],
                ..OpenAiCompatConfig::new("compat-conversation", OPENCODE_GO, "test-key")
            }),
            request(Some(SESSION), None),
        ),
        ("router-composed header_extras", provider(OPENCODE_GO), {
            let mut req = request(Some(SESSION), None);
            req.routectl_internal.header_extras = Some(BTreeMap::from([(
                HEADER.to_string(),
                operator_value.to_string(),
            )]));
            req
        }),
    ];

    for (name, provider, req) in cases {
        let built = headers(&provider, &req);

        assert_eq!(
            session_header(&built).as_deref(),
            Some(operator_value),
            "{name}"
        );
        assert_eq!(built.get_all(HEADER).iter().count(), 1, "{name}");
    }
}

#[test]
fn opencode_header_without_a_key_uses_the_carried_fallback() {
    let provider = provider(OPENCODE_GO);

    let sent = session_header(&headers(&provider, &request(None, Some(CARRIED_FALLBACK))));

    assert_eq!(sent.as_deref(), Some(CARRIED_FALLBACK));
}

#[test]
fn opencode_header_without_any_id_mints_64_hex() {
    let provider = provider(OPENCODE_GO);

    let first = session_header(&headers(&provider, &request(None, None))).expect("minted");
    let second = session_header(&headers(&provider, &request(None, None))).expect("minted");

    assert!(is_lower_hex_64(&first), "{first}");
    assert!(is_lower_hex_64(&second), "{second}");
    assert_ne!(first, second);
}

#[test]
fn no_row_host_gets_no_opencode_header() {
    let row_host = provider(OPENCODE_GO);
    let no_row_hosts = [
        ("deepseek", "https://api.deepseek.com/v1"),
        ("opencode subdomain", "https://api.opencode.ai/zen/go/v1"),
        ("opencode over http", "http://opencode.ai/zen/go/v1"),
    ];
    let req = request(Some(SESSION), Some(CARRIED_FALLBACK));

    assert_eq!(
        session_header(&headers(&row_host, &req)).as_deref(),
        Some(SESSION_SHA256)
    );
    for (name, base_url) in no_row_hosts {
        let built = headers(&provider(base_url), &req);

        assert!(built.get(HEADER).is_none(), "{name}: {built:?}");
    }
}

#[test]
fn raw_session_key_absent_from_headers_and_events() {
    let raw_key = "raw-client-session-header-5a7b";
    let provider = OpenAiCompatProvider::new(OpenAiCompatConfig {
        // A malformed operator header makes build_headers emit a WARN,
        // proving the capture records what this call logs.
        header_extras: vec![("x-bad-extra".into(), "line\nbreak".into())],
        ..OpenAiCompatConfig::new("compat-conversation", OPENCODE_GO, "test-key")
    });
    let req = request(Some(raw_key), None);
    let mut built = None;

    let events = routectl_testkit::capture_events(|| {
        built = Some(headers(&provider, &req));
    });

    let built = built.expect("headers built");
    assert!(
        events
            .iter()
            .any(|e| e.field("header") == Some("x-bad-extra")),
        "capture recorded no event from build_headers: {events:?}"
    );
    assert!(session_header(&built).is_some_and(|v| is_lower_hex_64(&v)));
    for (name, value) in &built {
        let value = String::from_utf8_lossy(value.as_bytes());
        assert!(
            !value.contains(raw_key),
            "header {name} carries the raw key"
        );
    }
    for event in &events {
        assert!(!event.message.contains(raw_key), "event: {event:?}");
        assert!(
            event.fields.iter().all(|(_, v)| !v.contains(raw_key)),
            "event: {event:?}"
        );
    }
}
