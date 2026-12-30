//! The bytes each send site deposits on the attempt's wire tap are exactly
//! the bytes the upstream received, on the complete, stream and
//! count_tokens paths, including the billing checksum re-signed after
//! serialization where the path signs.

use std::sync::{Arc, Mutex, PoisonError};

use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
use routectl_core::{
    ChatRequest, Message, MessageContent, Provider, Role, SystemBlock, SystemContent,
};
use wiremock::matchers::{method, path as wm_path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;

const PROVIDER_ID: &str = "deposit-test";

/// A billing marker whose checksum the re-signer rewrites. Every billing
/// carrier inside `system` or `messages` is stripped before serialization,
/// so the fixture carries it in a tool description, which serializes after
/// `system` where the re-signer looks.
const BILLING: &str = "x-anthropic-billing-header: cc_version=1; cch=abcde;";

const COMPLETE_BODY: &str = r#"{"id":"msg_d","type":"message","role":"assistant","model":"claude-x","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}"#;

const STREAM_BODY: &str = concat!(
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_d\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-x\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

const COUNT_BODY: &str = r#"{"input_tokens":3}"#;

#[derive(Clone, Copy)]
enum Reply {
    Complete,
    Stream,
    Count,
}

struct Capture {
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    reply: Reply,
}

impl Respond for Capture {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.body.clone());
        match self.reply {
            Reply::Stream => ResponseTemplate::new(200)
                .set_body_string(STREAM_BODY)
                .append_header("content-type", "text/event-stream"),
            Reply::Complete => {
                ResponseTemplate::new(200).set_body_raw(COMPLETE_BODY, "application/json")
            }
            Reply::Count => ResponseTemplate::new(200).set_body_raw(COUNT_BODY, "application/json"),
        }
    }
}

async fn upstream(stream: bool) -> (MockServer, Arc<Mutex<Vec<Vec<u8>>>>) {
    let reply = if stream {
        Reply::Stream
    } else {
        Reply::Complete
    };
    mock_at("/v1/messages", reply).await
}

async fn count_upstream() -> (MockServer, Arc<Mutex<Vec<Vec<u8>>>>) {
    mock_at("/v1/messages/count_tokens", Reply::Count).await
}

async fn mock_at(route: &str, reply: Reply) -> (MockServer, Arc<Mutex<Vec<Vec<u8>>>>) {
    let server = MockServer::start().await;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(wm_path(route))
        .respond_with(Capture {
            bodies: Arc::clone(&bodies),
            reply,
        })
        .mount(&server)
        .await;
    (server, bodies)
}

/// The cloak lane: an OAuth seat on the exact Anthropic host, resolved to
/// the mock, so the cloak and the checksum re-sign both run.
pub(super) fn cloak_lane_provider(server: &MockServer) -> AnthropicApiProvider {
    bearer_on_anthropic_host(server, true)
}

/// An OAuth bearer on the exact Anthropic host, resolved to the mock, with
/// the identity verdict `client_identity`.
pub(super) fn bearer_on_anthropic_host(
    server: &MockServer,
    client_identity: bool,
) -> AnthropicApiProvider {
    let addr = *server.address();
    let mut provider = AnthropicApiProvider::new(AnthropicApiConfig {
        id: PROVIDER_ID.into(),
        auth: Arc::new(routectl_core::StaticToken::new("oat-token")),
        base_url: format!("http://api.anthropic.com:{}", addr.port()),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AuthKind::OauthBearer,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: Some("session-stable".into()),
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity,
        #[cfg(feature = "bedrock")]
        mantle: None,
    });
    provider.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve("api.anthropic.com", addr)
        .build()
        .expect("loopback client");
    provider
}

fn text(role: Role, body: &str) -> Message {
    Message {
        refusal: None,
        role,
        content: MessageContent::Text(body.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// A genuine Claude Code request whose transmitted bytes hold a checksum to
/// re-sign.
fn billing_request(stream: bool) -> (ChatRequest, WireTap) {
    let tap = WireTap::default();
    let mut req = ChatRequest {
        model: "claude-x".into(),
        system: Some(SystemContent::Blocks(vec![SystemBlock {
            kind: "text".into(),
            text: "rules".into(),
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        }])),
        messages: vec![text(Role::User, "hi")].into(),
        tools: Some(vec![routectl_core::ToolDef::Custom(
            routectl_core::CustomTool {
                name: "mcp__lookup".into(),
                description: Some(BILLING.into()),
                input_schema: serde_json::json!({"type": "object"}),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            },
        )]),
        max_tokens: Some(64),
        stream: stream.then_some(true),
        ..Default::default()
    };
    req.routectl_internal.claude_code_headers =
        vec![("x-claude-code-session-id".into(), "s".into())];
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

fn received(bodies: &Arc<Mutex<Vec<Vec<u8>>>>) -> Vec<u8> {
    let bodies = bodies.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(bodies.len(), 1, "exactly one upstream call");
    bodies.first().cloned().unwrap_or_default()
}

fn assert_deposit_is_the_wire(tap: &WireTap, wire: &[u8]) {
    let contents = tap.take_request();
    let deposited = contents
        .request()
        .expect("the send site deposited the body");
    assert_eq!(
        deposited.as_ref(),
        wire,
        "deposit differs from the transmitted body"
    );
}

fn assert_checksum_resigned(wire: &[u8]) {
    let text = String::from_utf8_lossy(wire);
    assert!(
        text.contains("cch="),
        "fixture must carry a checksum: {text}"
    );
    assert!(
        !text.contains("cch=abcde"),
        "the transmitted checksum must be the re-signed one: {text}"
    );
}

#[tokio::test]
async fn complete_deposits_the_resigned_bytes_the_upstream_received() {
    let (server, bodies) = upstream(false).await;
    let provider = cloak_lane_provider(&server);
    let (req, tap) = billing_request(false);

    provider.complete(req).await.expect("completes");

    let wire = received(&bodies);
    assert_deposit_is_the_wire(&tap, &wire);
    assert_checksum_resigned(&wire);
}

#[tokio::test]
async fn stream_deposits_the_resigned_bytes_the_upstream_received() {
    let (server, bodies) = upstream(true).await;
    let provider = cloak_lane_provider(&server);
    let (req, tap) = billing_request(true);

    let mut stream = provider.stream(req).await.expect("stream opens");
    while futures::StreamExt::next(&mut stream).await.is_some() {}

    let wire = received(&bodies);
    assert_deposit_is_the_wire(&tap, &wire);
    assert_checksum_resigned(&wire);
}

/// The checksum is re-signed on complete and stream exactly when the
/// provider presents the Claude Code identity. The rows without it are an
/// OAuth bearer on the Anthropic host, so an auth-kind-and-host gate at
/// either dispatch site would re-sign them.
#[tokio::test]
async fn the_checksum_is_resigned_only_with_client_identity() {
    for stream in [false, true] {
        for client_identity in [true, false] {
            let (server, bodies) = upstream(stream).await;
            let provider = bearer_on_anthropic_host(&server, client_identity);
            let (req, _tap) = billing_request(stream);

            if stream {
                let mut chunks = provider.stream(req).await.expect("stream opens");
                while futures::StreamExt::next(&mut chunks).await.is_some() {}
            } else {
                provider.complete(req).await.expect("completes");
            }

            let wire = received(&bodies);
            let text = String::from_utf8_lossy(&wire);
            assert!(text.contains("cch="), "fixture carries a checksum: {text}");
            assert_eq!(
                !text.contains("cch=abcde"),
                client_identity,
                "stream={stream} client_identity={client_identity}: {text}"
            );
        }
    }
}

/// The gate's forwarded term on its own: the provider clears the identity
/// on a forwarded-bearer config, so no wire row can reach it.
#[test]
fn the_resign_gate_is_off_on_the_forwarded_leg() {
    let mut cfg = AnthropicApiConfig::new(PROVIDER_ID, "k");
    cfg.client_identity = true;
    let provider = AnthropicApiProvider::new(cfg);

    assert!(provider.resigns_cch(false), "own leg with the identity");
    assert!(!provider.resigns_cch(true), "forwarded leg");
}

#[tokio::test]
async fn an_untapped_request_sends_the_same_bytes() {
    let (server, bodies) = upstream(false).await;
    let provider = cloak_lane_provider(&server);
    let (tapped, _tap) = billing_request(false);
    let mut untapped = tapped.clone();
    untapped.routectl_internal.wire_tap = None;

    provider.complete(tapped).await.expect("completes");
    provider.complete(untapped).await.expect("completes");

    let bodies = bodies.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies.first(), bodies.get(1));
}

/// count_tokens is unsigned, so the marker reaches the wire as the client
/// sent it: the deposit must still be the transmitted bytes.
#[tokio::test]
async fn count_tokens_deposits_the_bytes_the_upstream_received() {
    let (server, bodies) = count_upstream().await;
    let provider = cloak_lane_provider(&server);
    let (req, tap) = billing_request(false);

    provider.count_tokens(req).await.expect("counts");

    let wire = received(&bodies);
    assert_deposit_is_the_wire(&tap, &wire);
    assert!(
        String::from_utf8_lossy(&wire).contains("cch=abcde"),
        "the count body must carry the unsigned marker"
    );
}

#[tokio::test]
async fn an_untapped_count_sends_the_same_bytes() {
    let (server, bodies) = count_upstream().await;
    let provider = cloak_lane_provider(&server);
    let (tapped, _tap) = billing_request(false);
    let mut untapped = tapped.clone();
    untapped.routectl_internal.wire_tap = None;

    provider.count_tokens(tapped).await.expect("counts");
    provider.count_tokens(untapped).await.expect("counts");

    let bodies = bodies.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies.first(), bodies.get(1));
}

/// The mantle lane signs the built request; a bearer key keeps the signer
/// off the AWS credential chain. The mock answers only a signed request.
#[cfg(feature = "bedrock")]
async fn mantle_provider(server: &MockServer) -> AnthropicApiProvider {
    let creds = crate::bedrock::auth::resolve(
        &crate::bedrock::BedrockCreds::BearerKey {
            key: "mantle-key".into(),
        },
        "us-west-2",
    )
    .await
    .expect("bearer creds resolve");
    let mut cfg = AnthropicApiConfig::new(PROVIDER_ID, "");
    cfg.base_url = server.uri();
    cfg.mantle = Some(MantleAuth {
        region: "us-west-2".into(),
        creds,
    });
    let mut provider = AnthropicApiProvider::new(cfg);
    provider.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("loopback client");
    provider
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn a_signed_mantle_count_deposits_the_bytes_the_upstream_received() {
    let server = MockServer::start().await;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(wm_path("/v1/messages/count_tokens"))
        .and(wiremock::matchers::header(
            "authorization",
            "Bearer mantle-key",
        ))
        .respond_with(Capture {
            bodies: Arc::clone(&bodies),
            reply: Reply::Count,
        })
        .mount(&server)
        .await;
    let provider = mantle_provider(&server).await;
    let (req, tap) = billing_request(false);

    provider.count_tokens(req).await.expect("counts");

    assert_deposit_is_the_wire(&tap, &received(&bodies));
}

fn site_edits(tap: &WireTap, site: EditSite) -> Vec<(EditKind, String)> {
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == site)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

/// Drive one call through the cloak lane; `stream` picks the path.
async fn send(req: ChatRequest, stream: bool) {
    let (server, _bodies) = upstream(stream).await;
    let provider = cloak_lane_provider(&server);
    if stream {
        let mut chunks = provider.stream(req).await.expect("stream opens");
        while futures::StreamExt::next(&mut chunks).await.is_some() {}
    } else {
        provider.complete(req).await.expect("completes");
    }
}

fn plain_request(stream: Option<bool>) -> (ChatRequest, WireTap) {
    let (mut req, tap) = billing_request(false);
    req.tools = None;
    req.stream = stream;
    (req, tap)
}

struct DispatchRow {
    name: &'static str,
    site: EditSite,
    stream: bool,
    firing: fn(&mut ChatRequest),
    idle: fn(&mut ChatRequest),
    expected: &'static [(EditKind, &'static str)],
}

/// Each dispatch-site strip, on each path: the edit is declared when it
/// fires and absent when it does not.
#[tokio::test]
async fn each_dispatch_site_declares_its_edit_only_when_it_fires() {
    let rows = [
        DispatchRow {
            name: "complete strips the client stream flag",
            site: EditSite::StreamStrip,
            stream: false,
            firing: |req| req.stream = Some(false),
            idle: |req| req.stream = None,
            expected: &[(EditKind::Remove, "/stream")],
        },
        DispatchRow {
            name: "stream adds the stream flag the client did not send",
            site: EditSite::StreamFlagForce,
            stream: true,
            firing: |req| req.stream = None,
            idle: |req| req.stream = Some(true),
            expected: &[(EditKind::Add, "/stream")],
        },
        DispatchRow {
            name: "complete strips a body anthropic_beta",
            site: EditSite::AnthropicBetaStrip,
            stream: false,
            firing: |req| req.anthropic_beta = vec!["some-beta-2099-01-01".into()],
            idle: |_| {},
            expected: &[(EditKind::Remove, "/anthropic_beta")],
        },
        DispatchRow {
            name: "stream strips a body anthropic_beta",
            site: EditSite::AnthropicBetaStrip,
            stream: true,
            firing: |req| req.anthropic_beta = vec!["some-beta-2099-01-01".into()],
            idle: |_| {},
            expected: &[(EditKind::Remove, "/anthropic_beta")],
        },
        DispatchRow {
            name: "the seat's sampling strip removes temperature",
            site: EditSite::ClaudeSamplingNormalize,
            stream: false,
            firing: |req| req.temperature = Some(0.5),
            idle: |_| {},
            expected: &[(EditKind::Remove, "/temperature")],
        },
    ];
    for row in rows {
        let (mut fired_req, fired_tap) = plain_request(None);
        (row.firing)(&mut fired_req);
        let (mut idle_req, idle_tap) = plain_request(None);
        (row.idle)(&mut idle_req);

        send(fired_req, row.stream).await;
        send(idle_req, row.stream).await;

        let want: Vec<(EditKind, String)> = row
            .expected
            .iter()
            .map(|(kind, path)| (*kind, (*path).to_string()))
            .collect();
        assert_eq!(
            site_edits(&fired_tap, row.site),
            want,
            "{}: firing",
            row.name
        );
        assert!(
            site_edits(&idle_tap, row.site).is_empty(),
            "{}: idle",
            row.name
        );
    }
}

#[tokio::test]
async fn the_stream_sampling_strip_is_declared() {
    let (mut req, tap) = plain_request(None);
    req.top_p = Some(0.5);

    send(req, true).await;

    assert_eq!(
        site_edits(&tap, EditSite::ClaudeSamplingNormalize),
        [(EditKind::Remove, "/top_p".to_string())]
    );
}

/// What the upstream answered, as the tap holds it after one call through a
/// tap of `kind`: the complete body or the assembled stream.
#[derive(Debug, PartialEq, Eq)]
enum ResponseSeen {
    Body(Vec<u8>),
    Stream(routectl_core::wire_check::Assembled),
    Nothing,
}

async fn response_seen(tap: WireTap, stream: bool) -> ResponseSeen {
    let (mut req, _) = billing_request(stream);
    req.routectl_internal.wire_tap = Some(tap.clone());
    send(req, stream).await;
    if let Some(body) = tap.take_response().response() {
        return ResponseSeen::Body(body.to_vec());
    }
    tap.finish_response_stream(routectl_core::wire_check::StreamExit::Ended)
        .map_or(ResponseSeen::Nothing, ResponseSeen::Stream)
}

#[tokio::test]
async fn a_response_checking_tap_holds_what_the_upstream_answered() {
    let checking =
        || WireTap::checking_response(routectl_core::wire_check::IngressDialect::Anthropic);

    let complete = response_seen(checking(), false).await;
    let streamed = response_seen(checking(), true).await;

    assert_eq!(
        complete,
        ResponseSeen::Body(COMPLETE_BODY.as_bytes().to_vec())
    );
    let ResponseSeen::Stream(routectl_core::wire_check::Assembled::Complete(document)) = streamed
    else {
        panic!("expected an assembled stream, got {streamed:?}");
    };
    assert_eq!(document["id"], "msg_d");
    assert_eq!(document["stop_reason"], "end_turn");
}

#[tokio::test]
async fn a_tap_not_checking_the_response_holds_no_response() {
    let rows = [
        ("unadmitted complete", WireTap::default(), false),
        ("unadmitted stream", WireTap::default(), true),
        ("request-only complete", WireTap::admitted(), false),
        ("request-only stream", WireTap::admitted(), true),
    ];

    for (name, tap, stream) in rows {
        assert_eq!(
            response_seen(tap, stream).await,
            ResponseSeen::Nothing,
            "{name}"
        );
    }
}

const TOOL_COMPLETE_BODY: &str = r#"{"id":"msg_t","type":"message","role":"assistant","model":"claude-x","content":[{"type":"text","text":"ok"},{"type":"tool_use","id":"toolu_1","name":"mcp__lookup","input":{}}],"stop_reason":"tool_use","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}"#;

const TOOL_STREAM_BODY: &str = concat!(
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-x\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"mcp__lookup\",\"input\":{}}}\n\n",
    "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

/// An upstream on the cloak lane that answers with a `tool_use` block named
/// `mcp__lookup`, as the vendor names the tool the cloak sent it.
async fn tool_answer_upstream(stream: bool) -> MockServer {
    let server = MockServer::start().await;
    let template = if stream {
        ResponseTemplate::new(200)
            .set_body_string(TOOL_STREAM_BODY)
            .append_header("content-type", "text/event-stream")
    } else {
        ResponseTemplate::new(200).set_body_raw(TOOL_COMPLETE_BODY, "application/json")
    };
    Mock::given(method("POST"))
        .and(wm_path("/v1/messages"))
        .respond_with(template)
        .mount(&server)
        .await;
    server
}

/// A request declaring one tool named `tool_name`, on a tap that checks
/// the response.
fn tool_request(tool_name: &str, stream: bool) -> (ChatRequest, WireTap) {
    let (mut req, _) = billing_request(stream);
    if let Some(routectl_core::ToolDef::Custom(tool)) =
        req.tools.as_mut().and_then(|tools| tools.first_mut())
    {
        tool.name = tool_name.into();
    }
    let tap = WireTap::checking_response(routectl_core::wire_check::IngressDialect::Anthropic);
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

/// What one cloak-lane call left on the response side of its tap: the
/// upstream document and the response edits declared.
async fn tool_answer(
    tool_name: &str,
    stream: bool,
) -> (
    serde_json::Value,
    Vec<routectl_core::wire_check::DeclaredEdit>,
    Option<String>,
) {
    let server = tool_answer_upstream(stream).await;
    let provider = cloak_lane_provider(&server);
    let (req, tap) = tool_request(tool_name, stream);
    let client_name = if stream {
        let mut chunks = provider.stream(req).await.expect("stream opens");
        let mut name = None;
        while let Some(chunk) = futures::StreamExt::next(&mut chunks).await {
            let chunk = chunk.expect("chunk");
            let streamed = chunk
                .choices
                .first()
                .and_then(|c| c.delta.tool_calls.as_ref())
                .and_then(|calls| calls.first())
                .and_then(|call| call.pointer("/function/name"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            name = name.or(streamed);
        }
        name
    } else {
        let resp = provider.complete(req).await.expect("completes");
        resp.choices
            .first()
            .and_then(|c| c.message.tool_calls.as_ref())
            .and_then(|calls| calls.first())
            .and_then(|call| call.pointer("/function/name"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let assembled = tap.finish_response_stream(routectl_core::wire_check::StreamExit::Ended);
    let contents = tap.take_response();
    let document = match assembled {
        Some(routectl_core::wire_check::Assembled::Complete(document)) => document,
        Some(other) => panic!("stream did not assemble: {other:?}"),
        None => serde_json::from_slice(contents.response().expect("complete body deposited"))
            .expect("complete body is JSON"),
    };
    (
        document,
        contents.edits(Leg::Response).to_vec(),
        client_name,
    )
}

fn restore_edits(edits: &[routectl_core::wire_check::DeclaredEdit]) -> Vec<(EditKind, String)> {
    edits
        .iter()
        .filter(|edit| edit.site() == EditSite::Cloak)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

/// The cloak restores the client's tool name on the reply, on each path,
/// and declares that rewrite only when a name was restored: a client that
/// already used the `mcp__` name gets it unchanged and no declaration.
#[tokio::test]
async fn the_reply_tool_name_restore_is_declared_only_when_a_name_is_restored() {
    let rows = [
        ("restored", "lookup", "lookup", true),
        (
            "client already used the upstream name",
            "mcp__lookup",
            "mcp__lookup",
            false,
        ),
    ];
    for (name, client_tool, want_name, declared) in rows {
        for stream in [false, true] {
            let (_, edits, client_name) = tool_answer(client_tool, stream).await;

            assert_eq!(
                client_name.as_deref(),
                Some(want_name),
                "{name} stream={stream}"
            );
            let want: Vec<(EditKind, String)> = if declared {
                vec![(EditKind::Rewrite, "/content/*/name".to_string())]
            } else {
                Vec::new()
            };
            assert_eq!(restore_edits(&edits), want, "{name} stream={stream}");
        }
    }
}

/// The client document a cloak-lane Anthropic client gets for the tool
/// answer: the upstream's, with the tool name it declared.
fn client_document(upstream: &serde_json::Value) -> serde_json::Value {
    let mut client = upstream.clone();
    if let Some(name) = client.pointer_mut("/content/1/name") {
        *name = serde_json::Value::String("lookup".into());
    }
    client
}

/// The wire check finds nothing undeclared in the restored name on either
/// path, and without the declaration reports exactly that change; a second
/// change beside it is still reported.
#[tokio::test]
async fn the_wire_check_explains_the_restored_tool_name_and_only_it() {
    use routectl_core::wire_check::{LaneClass, PathClass, diff};

    for stream in [false, true] {
        let (upstream, edits, _) = tool_answer("lookup", stream).await;
        let client = client_document(&upstream);
        let mut client_with_other_change = client.clone();
        client_with_other_change["stop_reason"] = serde_json::json!("end_turn");
        let findings = |output: &serde_json::Value, edits: &[_]| -> Vec<(String, PathClass)> {
            diff(&upstream, output, LaneClass::Fidelity, edits)
                .findings
                .into_iter()
                .map(|f| (f.path.as_str().to_string(), f.class))
                .collect()
        };

        let declared = findings(&client, &edits);
        let undeclared = findings(&client, &[]);
        let control = findings(&client_with_other_change, &edits);

        assert_eq!(declared, [], "stream={stream}");
        assert_eq!(
            undeclared,
            [("/content/1/name".to_string(), PathClass::Changed)],
            "stream={stream}"
        );
        assert_eq!(
            control,
            [("/stop_reason".to_string(), PathClass::Changed)],
            "stream={stream}"
        );
    }
}

const SWITCH_NOTICE: &str = "<model_switch>now on another model</model_switch>";

/// The messages a non-CC client on the cloak lane sends: the leading run,
/// a first exchange, then `later` (when given) before the next user turn.
fn non_cc_session(
    provenance: routectl_core::RequestProvenance,
    later: Option<&str>,
) -> ChatRequest {
    let mut messages = vec![
        text(Role::System, "you are a coding agent"),
        text(Role::User, "list the files"),
        text(Role::Assistant, "done"),
    ];
    if let Some(notice) = later {
        messages.push(text(Role::System, notice));
    }
    messages.push(text(Role::User, "now summarize"));
    let mut req = ChatRequest {
        model: "claude-x".into(),
        system: Some(SystemContent::Text("client rules".into())),
        messages: messages.into(),
        max_tokens: Some(64),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

/// The body the upstream received for `req` on the non-CC cloak lane.
async fn cloaked_wire(req: ChatRequest) -> serde_json::Value {
    let (server, bodies) = upstream(false).await;
    let provider = cloak_lane_provider(&server);
    provider.complete(req).await.expect("completes");
    serde_json::from_slice(&received(&bodies)).expect("the wire body parses")
}

fn reminder_block(inner: &str) -> serde_json::Value {
    serde_json::json!({"type": "text", "text": format!(
        "{}\n{inner}\n{}",
        super::cloak::SYSTEM_REMINDER_OPEN,
        super::cloak::SYSTEM_REMINDER_CLOSE,
    )})
}

/// Through the provider's assembly and the cloak, a later system turn lands
/// in the user message beside it, with no system turn left in `messages[]`,
/// and the first user message carries only the system prompt. A Responses
/// client's model switch is carried there as text by the assembly, before
/// the cloak runs; an Anthropic client's turn rides the assembly as sent and
/// the cloak moves it there as a reminder.
#[tokio::test]
async fn a_later_system_turn_lands_beside_its_user_message_through_the_cloak() {
    use routectl_core::RequestProvenance;
    use serde_json::json;

    let rows = [
        (
            "Responses model switch",
            RequestProvenance::ResponsesIngress,
            json!({"type": "text", "text": SWITCH_NOTICE}),
        ),
        (
            "Anthropic client",
            RequestProvenance::AnthropicIngress,
            reminder_block(SWITCH_NOTICE),
        ),
    ];
    for (name, provenance, landed) in rows {
        let wire = cloaked_wire(non_cc_session(provenance, Some(SWITCH_NOTICE))).await;

        assert_eq!(
            wire["messages"],
            json!([
                {"role": "user", "content": [
                    reminder_block("client rules\n\nyou are a coding agent"),
                    {"type": "text", "text": "list the files"},
                ]},
                {"role": "assistant", "content": "done"},
                {"role": "user", "content": [
                    landed,
                    {"type": "text", "text": "now summarize"},
                ]},
            ]),
            "{name}"
        );
    }
}

/// The identity-only `system` and the first user message, the cached prefix
/// on this lane, are the same bytes whether the later turn is absent, added
/// or changed.
#[tokio::test]
async fn a_later_system_turn_leaves_the_cloaked_prefix_byte_identical() {
    use routectl_core::RequestProvenance;

    for provenance in [
        RequestProvenance::ResponsesIngress,
        RequestProvenance::AnthropicIngress,
    ] {
        let mut prefixes = Vec::new();
        for later in [None, Some(SWITCH_NOTICE), Some("another notice")] {
            let wire = cloaked_wire(non_cc_session(provenance, later)).await;
            prefixes.push(
                serde_json::to_string(&serde_json::json!([wire["system"], wire["messages"][0]]))
                    .expect("serializes"),
            );
        }
        assert!(
            prefixes[0].contains("you are a coding agent"),
            "{provenance:?}: the leading run rides the opening reminder: {}",
            prefixes[0]
        );
        assert_eq!(prefixes[1], prefixes[0], "{provenance:?}: added");
        assert_eq!(prefixes[2], prefixes[0], "{provenance:?}: changed");
    }
}

/// On the non-CC cloak lane the cloak removes every `role: "system"` message
/// after the assembly, so a leading developer item kept beside the canonical
/// system (its `id` kept it out of the system prompt) is left in place for
/// the cloak to fold: its text joins the opening reminder after the
/// canonical system, as for a leading turn the ingress hoisted.
#[tokio::test]
async fn a_kept_leading_turn_on_the_cloak_lane_folds_into_the_opening_reminder() {
    use routectl_core::RequestProvenance;
    use serde_json::json;

    let mut req = non_cc_session(RequestProvenance::ResponsesIngress, None);
    let mut messages = req.messages.to_vec();
    messages[0].extras.insert("id".into(), json!("m0"));
    req.messages = messages.into();

    let wire = cloaked_wire(req).await;

    assert_eq!(
        wire["messages"],
        json!([
            {"role": "user", "content": [
                reminder_block("client rules\n\nyou are a coding agent"),
                {"type": "text", "text": "list the files"},
            ]},
            {"role": "assistant", "content": "done"},
            {"role": "user", "content": "now summarize"},
        ]),
        "{wire}"
    );
    assert!(!wire.to_string().contains("\"m0\""), "{wire}");
}

/// A library caller's later turn whose member keeps it out of the user
/// message beside it, so off the cloak lane the walk would lift its text into
/// `system`; on the cloak lane it is released in place for the cloak to move.
fn library_session_unplaceable(later: Option<&str>) -> ChatRequest {
    let mut req = non_cc_session(routectl_core::RequestProvenance::Library, None);
    if let Some(notice) = later {
        let mut extras = serde_json::Map::new();
        extras.insert("id".into(), serde_json::json!("m3"));
        let turn = Message {
            extras,
            ..text(Role::System, notice)
        };
        let mut messages = req.messages.to_vec();
        messages.insert(3, turn);
        req.messages = messages.into();
    }
    req
}

/// A later turn the walk would otherwise lift, released in place for the
/// cloak, lands beside its user message through the cloak, declared there,
/// and the opening reminder holds only the system prompt.
#[tokio::test]
async fn an_unplaceable_later_system_turn_lands_beside_its_user_message_through_the_cloak() {
    use serde_json::json;

    let tap = WireTap::default();
    let mut req = library_session_unplaceable(Some(SWITCH_NOTICE));
    req.routectl_internal.wire_tap = Some(tap.clone());

    let wire = cloaked_wire(req).await;

    assert_eq!(
        wire["messages"],
        json!([
            {"role": "user", "content": [
                reminder_block("client rules\n\nyou are a coding agent"),
                {"type": "text", "text": "list the files"},
            ]},
            {"role": "assistant", "content": "done"},
            {"role": "user", "content": [
                reminder_block(SWITCH_NOTICE),
                {"type": "text", "text": "now summarize"},
            ]},
        ]),
    );
    assert!(!wire.to_string().contains("\"m3\""), "{wire}");
    let cloak_edits = site_edits(&tap, EditSite::Cloak);
    for declared in [
        (EditKind::Remove, "/messages/3".to_string()),
        (EditKind::Rewrite, "/messages/4/content".to_string()),
    ] {
        assert!(
            cloak_edits.contains(&declared),
            "{declared:?} is declared: {cloak_edits:?}"
        );
    }
}

/// The identity-only `system` and the first user message are the same bytes
/// whether a later turn the walk would otherwise lift is absent, added or
/// changed.
#[tokio::test]
async fn an_unplaceable_later_system_turn_leaves_the_cloaked_prefix_byte_identical() {
    let mut prefixes = Vec::new();
    for later in [None, Some(SWITCH_NOTICE), Some("another notice")] {
        let wire = cloaked_wire(library_session_unplaceable(later)).await;
        prefixes.push(
            serde_json::to_string(&serde_json::json!([wire["system"], wire["messages"][0]]))
                .expect("serializes"),
        );
    }

    assert!(
        prefixes[0].contains("you are a coding agent"),
        "the leading run rides the opening reminder: {}",
        prefixes[0]
    );
    assert_eq!(prefixes[1], prefixes[0], "added");
    assert_eq!(prefixes[2], prefixes[0], "changed");
}

/// A send path that cloaks the body it assembled.
#[derive(Clone, Copy, Debug)]
pub(super) enum SendPath {
    Complete,
    Stream,
    CountTokens,
}

/// The body the upstream received for `req` on the non-CC cloak lane, sent
/// through `path`.
async fn cloaked_wire_on(req: ChatRequest, path: SendPath) -> serde_json::Value {
    let sent = sent_bytes_on(cloak_lane_provider, req, path).await;
    serde_json::from_slice(&sent).expect("the wire body parses")
}

/// The bytes the upstream received for `req`, sent through `path` by the
/// provider `provider_for` builds on the mock.
pub(super) async fn sent_bytes_on(
    provider_for: impl FnOnce(&MockServer) -> AnthropicApiProvider,
    req: ChatRequest,
    path: SendPath,
) -> Vec<u8> {
    let (server, bodies) = match path {
        SendPath::Complete => upstream(false).await,
        SendPath::Stream => upstream(true).await,
        SendPath::CountTokens => count_upstream().await,
    };
    let provider = provider_for(&server);
    match path {
        SendPath::Complete => {
            provider.complete(req).await.expect("completes");
        }
        SendPath::Stream => {
            let mut chunks = provider.stream(req).await.expect("stream opens");
            while futures::StreamExt::next(&mut chunks).await.is_some() {}
        }
        SendPath::CountTokens => {
            provider.count_tokens(req).await.expect("counts");
        }
    }
    received(&bodies)
}

/// The cloak's concrete edits on `messages[]`, in path order.
fn cloak_message_edits(tap: &WireTap) -> Vec<(String, EditKind)> {
    let mut edits: Vec<(String, EditKind)> = site_edits(tap, EditSite::Cloak)
        .into_iter()
        .filter(|(_, path)| path.starts_with("/messages/") && !path.contains('*'))
        .map(|(kind, path)| (path, kind))
        .collect();
    edits.sort_by(|a, b| a.0.cmp(&b.0));
    edits
}

/// A case name, its provenance, the client's messages, the index of a turn
/// given an `id` member, and the cloak's expected `messages[]` edits.
type ClientIndexRow = (
    &'static str,
    routectl_core::RequestProvenance,
    serde_json::Value,
    Option<usize>,
    Vec<(&'static str, EditKind)>,
);

/// When earlier messages change count on the way to the wire (two tool
/// results folding into one user message), the cloak still declares the
/// system turns it removes and the user message a later turn lands in at
/// the client's index, not the assembled body's. The library row's member
/// keeps its later turn out of the assembly's carry, so the cloak moves it.
/// Every send path that cloaks declares the same edits.
#[tokio::test]
async fn the_cloak_declares_its_moves_at_the_client_message_index() {
    use routectl_core::RequestProvenance;
    use serde_json::json;

    let rows: [ClientIndexRow; 3] = [
        (
            "Chat tool run folded",
            RequestProvenance::Library,
            json!([
                {"role": "system", "content": "you are a coding agent"},
                {"role": "user", "content": "list the files"},
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "ls", "arguments": "{}"}},
                    {"id": "c2", "type": "function", "function": {"name": "pwd", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "a.rs"},
                {"role": "tool", "tool_call_id": "c2", "content": "/src"},
                {"role": "assistant", "content": "done"},
                {"role": "system", "content": SWITCH_NOTICE},
                {"role": "user", "content": "now summarize"},
            ]),
            Some(6),
            vec![
                ("/messages/0", EditKind::Remove),
                ("/messages/1/content", EditKind::Rewrite),
                ("/messages/6", EditKind::Remove),
                ("/messages/7/content", EditKind::Rewrite),
            ],
        ),
        (
            "Anthropic tool results in one message",
            RequestProvenance::AnthropicIngress,
            json!([
                {"role": "user", "content": "list the files"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "t1", "name": "ls", "input": {}},
                    {"type": "tool_use", "id": "t2", "name": "pwd", "input": {}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "a.rs"},
                    {"type": "tool_result", "tool_use_id": "t2", "content": "/src"},
                ]},
                {"role": "assistant", "content": "done"},
                {"role": "system", "content": SWITCH_NOTICE},
                {"role": "user", "content": "now summarize"},
            ]),
            None,
            vec![
                ("/messages/0/content", EditKind::Rewrite),
                ("/messages/4", EditKind::Remove),
                ("/messages/5/content", EditKind::Rewrite),
            ],
        ),
        (
            "Anthropic unsigned thinking turn dropped",
            RequestProvenance::AnthropicIngress,
            json!([
                {"role": "user", "content": "list the files"},
                {"role": "assistant", "content": [{"type": "thinking", "thinking": "hmm"}]},
                {"role": "user", "content": "go on"},
                {"role": "assistant", "content": "done"},
                {"role": "system", "content": SWITCH_NOTICE},
                {"role": "user", "content": "now summarize"},
            ]),
            None,
            vec![
                ("/messages/0/content", EditKind::Rewrite),
                ("/messages/4", EditKind::Remove),
                ("/messages/5/content", EditKind::Rewrite),
            ],
        ),
    ];
    let cases = rows.into_iter().flat_map(|row| {
        [SendPath::Complete, SendPath::Stream, SendPath::CountTokens]
            .map(|path| (row.clone(), path))
    });
    for ((name, provenance, messages, member, expected), path) in cases {
        let tap = WireTap::default();
        let mut req: ChatRequest = serde_json::from_value(json!({
            "model": "claude-x",
            "max_tokens": 64,
            "system": "client rules",
            "messages": messages,
        }))
        .expect("fixture is a canonical request");
        if let Some(index) = member {
            let mut messages = req.messages.to_vec();
            messages[index].extras.insert("id".into(), json!("m6"));
            req.messages = messages.into();
        }
        req.routectl_internal.provenance = provenance;
        req.routectl_internal.wire_tap = Some(tap.clone());

        let wire = cloaked_wire_on(req, path).await;

        assert!(
            !wire["messages"].to_string().contains("\"role\":\"system\""),
            "{name} {path:?}: {wire}"
        );
        let expected: Vec<(String, EditKind)> = expected
            .into_iter()
            .map(|(path, kind)| (path.to_string(), kind))
            .collect();
        assert_eq!(
            cloak_message_edits(&tap),
            expected,
            "{name} {path:?}: {wire}"
        );
    }
}
