//! The openai-compat egress sends `x-opencode-session` to opencode.ai on
//! every chat request: the hashed conversation key, else the router's carried
//! fallback id, else a fresh id. An operator `header_extras` value for the
//! same header wins, and a host without a row gets no header.
//!
//! It also adds the hashed key as body `prompt_cache_key` for api.openai.com
//! chat and body `session_id` for openrouter.ai, only when the request has
//! a key. Those cases go through the real send: the provider keeps its exact
//! `https` base URL and reaches a mock through a TLS front, and the body
//! asserted is the one the mock received.

use std::collections::BTreeMap;

use reqwest::header::HeaderMap;
use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
use routectl_core::{ChatRequest, Message, MessageContent, Provider, Role};
use routectl_testkit::tls_front::TlsFront;
use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

const OPENAI_HOST: &str = "api.openai.com";
const OPENROUTER_HOST: &str = "openrouter.ai";
const OPENCODE_HOST: &str = "opencode.ai";
const DEEPSEEK_HOST: &str = "api.deepseek.com";
const PROMPT_CACHE_KEY: &str = "prompt_cache_key";
const SESSION_ID: &str = "session_id";
// printf '%s' opencode-conv-9e02 | sha256sum
const OTHER_SESSION_SHA256: &str =
    "e9c1f272bfddc65a327c45b1b1157cc488444b66e3e79d5f5d6b1e11a38bf057";

type Edit = (EditSite, String, EditKind);

#[derive(Clone, Copy, Debug)]
enum Call {
    Complete,
    Stream,
}

/// A body row: the host it is keyed on, its base-URL path and its field.
#[derive(Clone, Copy)]
struct BodyRow {
    name: &'static str,
    host: &'static str,
    base_path: &'static str,
    field: &'static str,
}

const OPENAI_CHAT: BodyRow = BodyRow {
    name: "api.openai.com chat",
    host: OPENAI_HOST,
    base_path: "/v1",
    field: PROMPT_CACHE_KEY,
};

const OPENROUTER: BodyRow = BodyRow {
    name: "openrouter.ai",
    host: OPENROUTER_HOST,
    base_path: "/api/v1",
    field: SESSION_ID,
};

/// What one send put on the wire: the body the upstream received, the
/// request headers it received, and the edits declared to the tap.
struct Sent {
    body: Value,
    headers: wiremock::http::HeaderMap,
    edits: Vec<Edit>,
}

impl Sent {
    fn field(&self, name: &str) -> Option<&str> {
        self.body.get(name).and_then(Value::as_str)
    }

    fn cache_placements(&self) -> Vec<&Edit> {
        self.edits
            .iter()
            .filter(|(site, _, _)| *site == EditSite::CachePlacement)
            .collect()
    }
}

fn config_for(host: &str, base_path: &str) -> OpenAiCompatConfig {
    OpenAiCompatConfig::new(
        "compat-conversation",
        format!("https://{host}{base_path}"),
        "test-key",
    )
}

fn chat_request(session: Option<&str>, fallback: Option<&str>) -> ChatRequest {
    let mut req = request(session, fallback);
    req.messages = vec![Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text("hi".into()),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }]
    .into();
    req
}

fn ok_completion() -> Value {
    json!({
        "id": "c1", "model": "m", "created": 1,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
    })
}

const SSE_BODY: &str = concat!(
    "data: {\"id\":\"c1\",\"model\":\"m\",\"created\":1,\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

/// Send `req` through a provider built from `cfg` (its base URL names
/// `host` over `https`), reaching a mock through a TLS front for `host`.
async fn send(host: &str, cfg: OpenAiCompatConfig, req: ChatRequest, call: Call) -> Sent {
    let server = MockServer::start().await;
    let template = match call {
        Call::Complete => ResponseTemplate::new(200).set_body_json(ok_completion()),
        Call::Stream => ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(SSE_BODY),
    };
    Mock::given(method("POST"))
        .and(path_regex("/chat/completions$"))
        .respond_with(template)
        .mount(&server)
        .await;
    let front = TlsFront::start(host, *server.address()).await;
    let mut provider = OpenAiCompatProvider::new(cfg);
    provider.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve(host, front.addr)
        .add_root_certificate(reqwest::Certificate::from_pem(&front.ca_pem).expect("front root"))
        .build()
        .expect("test client");
    let mut req = req;
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());

    match call {
        Call::Complete => {
            provider.complete(req).await.expect("complete");
        }
        Call::Stream => {
            let _stream = provider.stream(req).await.expect("stream open");
        }
    }

    let received = server.received_requests().await.expect("recording on");
    let last = received.last().expect("one request reached the upstream");
    let edits = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .map(|e| (e.site(), e.path().to_string(), e.kind()))
        .collect();
    Sent {
        body: serde_json::from_slice(&last.body).expect("json body"),
        headers: last.headers.clone(),
        edits,
    }
}

async fn send_row(row: BodyRow, req: ChatRequest, call: Call) -> Sent {
    send(row.host, config_for(row.host, row.base_path), req, call).await
}

fn assert_declares_one_add(sent: &Sent, field: &str, context: &str) {
    let pointer = format!("/{field}");
    assert_eq!(
        sent.cache_placements(),
        vec![&(EditSite::CachePlacement, pointer, EditKind::Add)],
        "{context}: edits {:?}",
        sent.edits
    );
}

fn assert_declares_nothing(sent: &Sent, context: &str) {
    assert!(
        sent.cache_placements().is_empty(),
        "{context}: edits {:?}",
        sent.edits
    );
}

/// Present, the same within one conversation, distinct for another, equal
/// to the pinned digest, and declared once to the tap.
async fn assert_body_row_sends_hashed_key(row: BodyRow) {
    let first = send_row(row, chat_request(Some(SESSION), None), Call::Complete).await;
    let second = send_row(row, chat_request(Some(SESSION), None), Call::Complete).await;
    let other = send_row(row, chat_request(Some(OTHER_SESSION), None), Call::Complete).await;

    assert_eq!(
        first.field(row.field),
        Some(SESSION_SHA256),
        "{}: {}",
        row.name,
        first.body
    );
    assert_eq!(
        first.field(row.field),
        second.field(row.field),
        "{}",
        row.name
    );
    assert_eq!(
        other.field(row.field),
        Some(OTHER_SESSION_SHA256),
        "{}",
        row.name
    );
    assert_ne!(
        other.field(row.field),
        first.field(row.field),
        "{}",
        row.name
    );
    assert_declares_one_add(&first, row.field, row.name);
}

#[tokio::test]
async fn openai_api_chat_row_sends_hashed_prompt_cache_key() {
    assert_body_row_sends_hashed_key(OPENAI_CHAT).await;
}

#[tokio::test]
async fn openrouter_row_sends_hashed_session_id() {
    assert_body_row_sends_hashed_key(OPENROUTER).await;
}

#[tokio::test]
async fn body_row_is_applied_on_the_stream_path() {
    for row in [OPENAI_CHAT, OPENROUTER] {
        let sent = send_row(row, chat_request(Some(SESSION), None), Call::Stream).await;

        assert_eq!(
            sent.body.get("stream"),
            Some(&Value::Bool(true)),
            "{}",
            row.name
        );
        assert_eq!(
            sent.field(row.field),
            Some(SESSION_SHA256),
            "{}: {}",
            row.name,
            sent.body
        );
        assert_declares_one_add(&sent, row.field, row.name);
    }
}

#[tokio::test]
async fn client_prompt_cache_key_wins_on_openai_api_chat() {
    let mut req = chat_request(Some(SESSION), None);
    req.provider_extras = Some(json!({ PROMPT_CACHE_KEY: "client-cache-key" }));

    let sent = send_row(OPENAI_CHAT, req, Call::Complete).await;

    assert_eq!(
        sent.field(PROMPT_CACHE_KEY),
        Some("client-cache-key"),
        "{}",
        sent.body
    );
    assert_declares_nothing(&sent, "client value");
}

#[tokio::test]
async fn operator_payload_extras_session_id_wins_on_openrouter() {
    let cfg = OpenAiCompatConfig {
        payload_extras: Some(json!({ SESSION_ID: "operator-session" })),
        ..config_for(OPENROUTER_HOST, OPENROUTER.base_path)
    };

    let sent = send(
        OPENROUTER_HOST,
        cfg,
        chat_request(Some(SESSION), None),
        Call::Complete,
    )
    .await;

    assert_eq!(
        sent.field(SESSION_ID),
        Some("operator-session"),
        "{}",
        sent.body
    );
    assert_declares_nothing(&sent, "operator value");
}

#[tokio::test]
async fn client_prompt_cache_key_suppresses_openrouter_session_id() {
    let mut req = chat_request(Some(SESSION), None);
    req.provider_extras = Some(json!({ PROMPT_CACHE_KEY: "client-cache-key" }));

    let sent = send_row(OPENROUTER, req, Call::Complete).await;

    assert_eq!(
        sent.field(PROMPT_CACHE_KEY),
        Some("client-cache-key"),
        "{}",
        sent.body
    );
    assert!(sent.body.get(SESSION_ID).is_none(), "{}", sent.body);
    assert_declares_nothing(&sent, "client prompt_cache_key");
}

#[tokio::test]
async fn operator_header_extras_x_session_id_suppresses_openrouter_session_id() {
    let operator_value = "operator-session-header";
    let config_extras = |name: &str| OpenAiCompatConfig {
        header_extras: vec![(name.to_string(), operator_value.to_string())],
        ..config_for(OPENROUTER_HOST, OPENROUTER.base_path)
    };
    let routed = |name: &str| {
        let mut req = chat_request(Some(SESSION), None);
        req.routectl_internal.header_extras = Some(BTreeMap::from([(
            name.to_string(),
            operator_value.to_string(),
        )]));
        req
    };
    let cases = [
        (
            "provider config header_extras",
            config_extras("x-session-id"),
            chat_request(Some(SESSION), None),
        ),
        (
            "provider config header_extras, mixed case",
            config_extras("X-Session-Id"),
            chat_request(Some(SESSION), None),
        ),
        (
            "router-composed header_extras",
            config_for(OPENROUTER_HOST, OPENROUTER.base_path),
            routed("x-session-id"),
        ),
        (
            "router-composed header_extras, upper case",
            config_for(OPENROUTER_HOST, OPENROUTER.base_path),
            routed("X-SESSION-ID"),
        ),
    ];

    for (name, cfg, req) in cases {
        let sent = send(OPENROUTER_HOST, cfg, req, Call::Complete).await;

        assert!(sent.body.get(SESSION_ID).is_none(), "{name}: {}", sent.body);
        assert_eq!(
            sent.headers
                .get("x-session-id")
                .map(|v| v.to_str().expect("ascii")),
            Some(operator_value),
            "{name}"
        );
        assert_declares_nothing(&sent, name);
    }
}

#[tokio::test]
async fn optional_body_rows_send_nothing_without_a_key() {
    for row in [OPENAI_CHAT, OPENROUTER] {
        let sent = send_row(
            row,
            chat_request(None, Some(CARRIED_FALLBACK)),
            Call::Complete,
        )
        .await;

        assert!(
            sent.body.get(PROMPT_CACHE_KEY).is_none(),
            "{}: {}",
            row.name,
            sent.body
        );
        assert!(
            sent.body.get(SESSION_ID).is_none(),
            "{}: {}",
            row.name,
            sent.body
        );
        assert_declares_nothing(&sent, row.name);
    }
}

#[tokio::test]
async fn no_row_host_body_gets_no_conversation_field() {
    let row_host = send_row(
        OPENAI_CHAT,
        chat_request(Some(SESSION), None),
        Call::Complete,
    )
    .await;
    let no_row = send(
        DEEPSEEK_HOST,
        config_for(DEEPSEEK_HOST, "/v1"),
        chat_request(Some(SESSION), Some(CARRIED_FALLBACK)),
        Call::Complete,
    )
    .await;

    assert_eq!(row_host.field(PROMPT_CACHE_KEY), Some(SESSION_SHA256));
    assert!(
        no_row.body.get(PROMPT_CACHE_KEY).is_none(),
        "{}",
        no_row.body
    );
    assert!(no_row.body.get(SESSION_ID).is_none(), "{}", no_row.body);
    assert_declares_nothing(&no_row, "no row");
}

#[tokio::test]
async fn opencode_header_row_adds_no_body_field() {
    let sent = send(
        OPENCODE_HOST,
        config_for(OPENCODE_HOST, "/zen/go/v1"),
        chat_request(Some(SESSION), None),
        Call::Complete,
    )
    .await;

    assert_eq!(
        sent.headers.get(HEADER).map(|v| v.to_str().expect("ascii")),
        Some(SESSION_SHA256)
    );
    assert!(sent.body.get(PROMPT_CACHE_KEY).is_none(), "{}", sent.body);
    assert!(sent.body.get(SESSION_ID).is_none(), "{}", sent.body);
    assert!(sent.body.get(HEADER).is_none(), "{}", sent.body);
    assert_declares_nothing(&sent, "header row");
}

#[tokio::test]
async fn opencode_header_on_the_wire_follows_the_effective_header_extras() {
    let operator_value = "operator-pinned-session";
    let config_with_header = || OpenAiCompatConfig {
        header_extras: vec![(HEADER.to_string(), operator_value.to_string())],
        ..config_for(OPENCODE_HOST, "/zen/go/v1")
    };
    let routed = |extras: BTreeMap<String, String>| {
        let mut req = chat_request(Some(SESSION), None);
        req.routectl_internal.header_extras = Some(extras);
        req
    };
    let cases = [
        (
            "provider config header_extras, no router",
            config_with_header(),
            chat_request(Some(SESSION), None),
            operator_value,
        ),
        (
            "router-composed header_extras",
            config_for(OPENCODE_HOST, "/zen/go/v1"),
            routed(BTreeMap::from([(
                HEADER.to_string(),
                operator_value.to_string(),
            )])),
            operator_value,
        ),
        (
            "empty router-composed map replaces the config value",
            config_with_header(),
            routed(BTreeMap::new()),
            SESSION_SHA256,
        ),
        (
            "no header_extras anywhere",
            config_for(OPENCODE_HOST, "/zen/go/v1"),
            chat_request(Some(SESSION), None),
            SESSION_SHA256,
        ),
    ];

    for (name, cfg, req, want) in cases {
        for call in [Call::Complete, Call::Stream] {
            let sent = send(OPENCODE_HOST, cfg.clone(), req.clone(), call).await;

            let got: Vec<&str> = sent
                .headers
                .get_all(HEADER)
                .iter()
                .map(|v| v.to_str().expect("ascii"))
                .collect();
            assert_eq!(got, vec![want], "{name}, {call:?}");
        }
    }
}
