//! The codex client identity reaches the wire exactly when the config's
//! `client_identity` says so, whatever the auth kind; the wire dialect
//! still follows the auth kind.

use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use std::sync::Arc;

use futures::StreamExt as _;
use routectl_core::identity::codex::{
    CODEX_ORIGINATOR, codex_user_agent, is_codex_cli_user_agent, resolved_identity,
};
use routectl_core::{ChatRequest, Message, MessageContent, Provider, Role, StaticToken};
use routectl_testkit::jwt::openai_access_token;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider};

const SESSION_ID: &str = "session-wire-1";
const INSTALLATION_ID: &str = "0f5c9e4a-2b1d-4c3e-8f7a-1d2e3f4a5b6c";

/// Every header the codex client identity adds, generated or compiled.
const IDENTITY_HEADERS: [&str; 8] = [
    "originator",
    "x-openai-internal-codex-residency",
    "version",
    "session-id",
    "x-codex-installation-id",
    "thread-id",
    "x-client-request-id",
    "x-codex-window-id",
];

fn completed_sse() -> String {
    let completed = json!({
        "id": "resp_identity",
        "object": "response",
        "status": "completed",
        "model": "gpt-5",
        "output": [{
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "pong"}]
        }],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    format!("data: {{\"type\":\"response.completed\",\"response\":{completed}}}\n\n")
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "gpt-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("ping".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

/// An access token naming a region.
fn token_naming_a_region() -> String {
    openai_access_token(&json!({"chatgpt_data_residency": "eu"}))
}

/// A config carrying a session id, an installation id and a token that names
/// a region, so an absent header on the wire is the gate's doing, never a
/// missing value.
fn config(base_url: &str, auth_kind: AuthKind, client_identity: bool) -> OpenAiResponsesConfig {
    let mut cfg = OpenAiResponsesConfig::new_with_auth(
        "openai-responses:identity",
        Arc::new(StaticToken::new(token_naming_a_region())),
    );
    cfg.base_url = base_url.to_string();
    cfg.auth_kind = auth_kind;
    cfg.account_id = (auth_kind == AuthKind::ChatgptOauth).then(|| "acct-uuid".to_string());
    cfg.session_id = Some(SESSION_ID.into());
    cfg.installation_id = Some(INSTALLATION_ID.into());
    cfg.client_identity = client_identity;
    cfg
}

/// What the upstream received for one completion.
struct Captured {
    headers: wiremock::http::HeaderMap,
    body: Value,
}

impl Captured {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }
}

async fn send(provider: &OpenAiResponsesProvider, server: &MockServer) -> Captured {
    send_request(provider, server, request()).await
}

async fn send_request(
    provider: &OpenAiResponsesProvider,
    server: &MockServer,
    req: ChatRequest,
) -> Captured {
    provider
        .complete(req)
        .await
        .expect("complete against the mock upstream");
    let received = server.received_requests().await.expect("captured requests");
    let last = received.last().expect("one upstream request");
    Captured {
        headers: last.headers.clone(),
        body: serde_json::from_slice(&last.body).expect("json body"),
    }
}

async fn upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(completed_sse()),
        )
        .mount(&server)
        .await;
    server
}

fn installation_in_body(body: &Value) -> Option<&Value> {
    body.get("client_metadata")
        .and_then(|m| m.get("x-codex-installation-id"))
}

fn assert_no_identity(case: &str, wire: &Captured) {
    for name in IDENTITY_HEADERS {
        assert_eq!(wire.header(name), None, "{case}: {name} must not be sent");
    }
    assert!(
        installation_in_body(&wire.body).is_none(),
        "{case}: no installation id in client_metadata: {}",
        wire.body
    );
    let ua = wire.header("user-agent").unwrap_or_default();
    assert!(
        !is_codex_cli_user_agent(&ua),
        "{case}: no codex User-Agent: {ua:?}"
    );
}

#[tokio::test]
async fn client_identity_sends_the_codex_identity_on_the_wire() {
    let server = upstream().await;
    let provider = provider_with_scratch_jar(config(&server.uri(), AuthKind::ChatgptOauth, true));

    let first = send(&provider, &server).await;
    let second = send(&provider, &server).await;

    assert_eq!(
        first.header("user-agent").as_deref(),
        Some(codex_user_agent())
    );
    assert_eq!(
        first.header("originator").as_deref(),
        Some(CODEX_ORIGINATOR)
    );
    assert_eq!(
        first.header("x-openai-internal-codex-residency").as_deref(),
        Some("eu")
    );
    assert_eq!(
        first.header("version").as_deref(),
        Some(resolved_identity().version())
    );
    assert_eq!(first.header("session-id").as_deref(), Some(SESSION_ID));
    assert_eq!(
        first.header("x-codex-installation-id").as_deref(),
        Some(INSTALLATION_ID)
    );
    assert_eq!(
        installation_in_body(&first.body),
        Some(&Value::String(INSTALLATION_ID.into()))
    );
    let thread = first.header("thread-id").expect("thread-id sent");
    assert_eq!(first.header("x-client-request-id"), Some(thread.clone()));
    assert_ne!(
        second.header("thread-id"),
        Some(thread),
        "thread-id rotates"
    );
    let window = first.header("x-codex-window-id").expect("window id sent");
    assert_eq!(second.header("x-codex-window-id"), Some(window));
}

#[tokio::test]
async fn first_party_lanes_without_client_identity_send_none_of_it() {
    for (case, auth_kind) in [
        ("responses api-key", AuthKind::ApiKey),
        ("chatgpt dialect with an env bearer", AuthKind::ChatgptOauth),
    ] {
        let server = upstream().await;
        let provider = provider_with_scratch_jar(config(&server.uri(), auth_kind, false));

        let wire = send(&provider, &server).await;

        assert_no_identity(case, &wire);
        assert_eq!(
            wire.header("authorization").as_deref(),
            Some(format!("Bearer {}", token_naming_a_region()).as_str()),
            "{case}: the credential is still sent"
        );
    }
}

/// The region header of one whole and one streamed request on `cfg`.
async fn sent_regions(cfg: impl Fn(&str) -> OpenAiResponsesConfig) -> [Option<String>; 2] {
    let server = upstream().await;
    let provider = provider_with_scratch_jar(cfg(&server.uri()));
    provider.complete(request()).await.expect("complete");
    let mut chunks = provider.stream(request()).await.expect("stream");
    while let Some(chunk) = chunks.next().await {
        chunk.expect("chunk");
    }
    let received = server.received_requests().await.expect("captured requests");
    let [whole, streamed] = received.as_slice() else {
        panic!("expected two requests, saw {}", received.len());
    };
    [whole, streamed].map(|sent| {
        let values = sent.headers.get_all("x-openai-internal-codex-residency");
        let values: Vec<_> = values.iter().collect();
        assert!(values.len() <= 1, "the region is sent once");
        values
            .first()
            .map(|v| v.to_str().expect("ASCII").to_string())
    })
}

#[tokio::test]
async fn a_request_names_the_region_of_its_login_or_none() {
    let rows = [
        (
            "data region",
            openai_access_token(&json!({"chatgpt_data_residency": "eu"})),
            Some("eu"),
        ),
        (
            "compute region",
            openai_access_token(&json!({"chatgpt_compute_residency": "jp"})),
            Some("jp"),
        ),
        (
            "both",
            openai_access_token(
                &json!({"chatgpt_data_residency": "eu", "chatgpt_compute_residency": "jp"}),
            ),
            Some("eu"),
        ),
        ("no region", openai_access_token(&json!({})), None),
        ("no JWT", "opaque-token".to_string(), None),
    ];
    for (case, token, region) in rows {
        let sent = sent_regions(|base| {
            let mut cfg = config(base, AuthKind::ChatgptOauth, true);
            cfg.auth = Arc::new(StaticToken::new(token.clone()));
            cfg
        })
        .await;

        let region = region.map(str::to_string);
        assert_eq!(sent, [region.clone(), region], "{case}");
    }
}

/// The malformed `x-control` header is the control: its log line shows that
/// one about the region would have been captured.
#[test]
fn a_region_that_is_no_header_value_is_left_out_without_a_log_line() {
    let token = openai_access_token(&json!({"chatgpt_data_residency": "mark\ner"}));
    let mut cfg = config("https://chatgpt.test", AuthKind::ChatgptOauth, true);
    cfg.header_extras = vec![("x-control".into(), "bad\nvalue".into())];
    let provider = provider_with_scratch_jar(cfg);
    let credential = routectl_core::Credential {
        token,
        identity: None,
    };
    let mut sent = None;

    let events = routectl_testkit::capture_events(|| {
        let rb = provider.client.post("https://chatgpt.test");
        sent = provider.build_headers(rb, &request(), &credential).ok();
    });

    let sent = sent.expect("headers build").build().expect("request");
    assert!(
        sent.headers()
            .get("x-openai-internal-codex-residency")
            .is_none()
    );
    let logged: Vec<_> = events
        .iter()
        .flat_map(|e| &e.fields)
        .filter(|(name, _)| name == "header")
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(logged, ["x-control"]);
    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn an_operators_region_replaces_the_logins() {
    let sent = sent_regions(|base| {
        let mut cfg = config(base, AuthKind::ChatgptOauth, true);
        cfg.header_extras = vec![(
            "x-openai-internal-codex-residency".into(),
            "operator".into(),
        )];
        cfg
    })
    .await;

    assert_eq!(sent, [Some("operator".into()), Some("operator".into())]);
}

/// The dialect follows the auth kind, not the identity: the chatgpt
/// dialect withholds `max_output_tokens` with or without the identity,
/// and the api-key dialect sends it.
#[tokio::test]
async fn the_wire_dialect_follows_the_auth_kind_not_the_identity() {
    for (case, auth_kind, client_identity, sends_ceiling) in [
        ("chatgpt with identity", AuthKind::ChatgptOauth, true, false),
        (
            "chatgpt without identity",
            AuthKind::ChatgptOauth,
            false,
            false,
        ),
        ("api-key", AuthKind::ApiKey, false, true),
    ] {
        let server = upstream().await;
        let provider = provider_with_scratch_jar(config(&server.uri(), auth_kind, client_identity));

        let wire = send(&provider, &server).await;

        assert_eq!(
            wire.body.get("max_output_tokens").is_some(),
            sends_ceiling,
            "{case}: {}",
            wire.body
        );
    }
}

/// A Mantle provider never presents the codex identity, even when a caller
/// sets the flag: the AWS-signed lane is not the codex client.
#[cfg(feature = "bedrock")]
#[tokio::test]
async fn the_mantle_lane_sends_no_codex_identity_even_when_asked() {
    use crate::bedrock::BedrockCreds;
    use crate::bedrock::auth::resolve;
    use crate::mantle::MantleAuth;

    for client_identity in [false, true] {
        let server = upstream().await;
        let creds = BedrockCreds::BearerKey {
            key: "mantle-wire-bearer".into(),
        };
        let mut cfg = config(&server.uri(), AuthKind::ChatgptOauth, client_identity);
        cfg.account_id = None;
        cfg.mantle = Some(MantleAuth {
            region: "us-west-2".into(),
            creds: resolve(&creds, "us-west-2").await.expect("bearer resolves"),
        });
        let provider = OpenAiResponsesProvider::new(cfg);

        let wire = send(&provider, &server).await;

        assert_no_identity(&format!("mantle client_identity={client_identity}"), &wire);
    }
}

#[cfg(feature = "bedrock")]
async fn mantle_provider(server: &MockServer) -> OpenAiResponsesProvider {
    use crate::bedrock::BedrockCreds;
    use crate::bedrock::auth::resolve;
    use crate::mantle::MantleAuth;

    let creds = BedrockCreds::BearerKey {
        key: "mantle-wire-bearer".into(),
    };
    let mut cfg = config(&server.uri(), AuthKind::ChatgptOauth, false);
    cfg.account_id = None;
    cfg.mantle = Some(MantleAuth {
        region: "us-west-2".into(),
        creds: resolve(&creds, "us-west-2").await.expect("bearer resolves"),
    });
    OpenAiResponsesProvider::new(cfg)
}

/// A request carrying a client's `client_metadata` (codex's installation id
/// and a client key), under a wire tap.
fn request_with_client_metadata() -> (ChatRequest, routectl_core::wire_check::WireTap) {
    let tap = routectl_core::wire_check::WireTap::default();
    let mut req = request();
    req.provider_extras = Some(json!({"client_metadata": {
        "x-codex-installation-id": "client-iid-planted",
        "team": "a",
    }}));
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

fn declared_fingerprint_strips(
    tap: &routectl_core::wire_check::WireTap,
) -> Vec<(String, routectl_core::wire_check::EditKind)> {
    use routectl_core::wire_check::{EditSite, Leg};
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| e.site() == EditSite::ClientFingerprintStrip)
        .map(|e| (e.path().to_string(), e.kind()))
        .collect()
}

/// The body a Mantle upstream receives for a request carrying a client's
/// `client_metadata` is byte-for-byte the body of the same request without
/// it, and the withhold is declared on the tap.
#[cfg(feature = "bedrock")]
#[tokio::test]
async fn the_mantle_upstream_never_receives_a_clients_client_metadata() {
    use routectl_core::wire_check::EditKind;
    // Arrange
    let server = upstream().await;
    let provider = mantle_provider(&server).await;
    let (req, tap) = request_with_client_metadata();

    // Act
    let bare = send(&provider, &server).await;
    let wire = send_request(&provider, &server, req).await;

    // Assert
    assert_eq!(wire.body, bare.body, "shipped body: {}", wire.body);
    assert_eq!(
        declared_fingerprint_strips(&tap),
        vec![("/client_metadata".to_string(), EditKind::Remove)]
    );
}

/// Positive control on the ChatGPT codex backend: the same request's
/// `client_metadata` reaches the wire as the client sent it, and nothing
/// is declared withheld.
#[tokio::test]
async fn the_codex_upstream_receives_the_clients_client_metadata() {
    // Arrange
    let server = upstream().await;
    let provider = provider_with_scratch_jar(config(&server.uri(), AuthKind::ChatgptOauth, false));
    let (req, tap) = request_with_client_metadata();

    // Act
    let bare = send(&provider, &server).await;
    let wire = send_request(&provider, &server, req).await;

    // Assert
    let mut want = bare.body;
    want["client_metadata"] = json!({
        "x-codex-installation-id": "client-iid-planted",
        "team": "a",
    });
    assert_eq!(wire.body, want);
    assert!(declared_fingerprint_strips(&tap).is_empty());
}
