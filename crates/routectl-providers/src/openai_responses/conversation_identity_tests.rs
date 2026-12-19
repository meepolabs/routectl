//! The Responses egress sends the hashed conversation key as
//! `prompt_cache_key` only to a provider whose exact host and egress kind
//! have a conversation-identity row, resolved when the provider is built.
//!
//! The wire cases go through the real `complete` and `stream` sends: the
//! provider keeps its exact `https` base URL and reaches a mock through a
//! TLS front, and the body asserted is the one the mock received.

use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
use routectl_core::{ChatRequest, Message, MessageContent, Provider, Role};
use routectl_testkit::tls_front::TlsFront;
use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider};

const SESSION: &str = "codex-session-7f3e";
// printf '%s' codex-session-7f3e | sha256sum
const SESSION_SHA256: &str = "ad367646d8e3c2f215ee1396873c3992be45b0a036aa495163318406205e90a2";
const OTHER_SESSION: &str = "codex-session-0b91";

type Edit = (EditSite, String, EditKind);

fn provider(base_url: &str, auth_kind: AuthKind) -> OpenAiResponsesProvider {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses:identity", "test-key");
    cfg.base_url = base_url.to_string();
    cfg.auth_kind = auth_kind;
    if auth_kind == AuthKind::ChatgptOauth {
        cfg.account_id = Some("acct".into());
    }
    provider_with_scratch_jar(cfg)
}

fn request(session: Option<&str>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "gpt-5".into(),
        messages: vec![Message {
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
        .into(),
        ..Default::default()
    };
    req.routectl_internal.inbound_session_key = session.map(str::to_string);
    req
}

/// The body the provider would send, and the edits it declared to the tap.
fn normalized(provider: &OpenAiResponsesProvider, session: Option<&str>) -> (Value, Vec<Edit>) {
    let mut req = request(session);
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let body = provider.normalize_request(&req).expect("normalize");
    let edits = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .map(|e| (e.site(), e.path().to_string(), e.kind()))
        .collect();
    (body, edits)
}

fn cache_key(body: &Value) -> Option<&str> {
    body.get("prompt_cache_key").and_then(Value::as_str)
}

fn declares_cache_key(edits: &[Edit]) -> bool {
    edits.iter().any(|(site, path, kind)| {
        *site == EditSite::CachePlacement && path == "/prompt_cache_key" && *kind == EditKind::Add
    })
}

/// Present, stable within one conversation, distinct across two, equal to
/// the pinned digest, and declared to the tap.
fn assert_row_sends_hashed_key(provider: &OpenAiResponsesProvider) {
    let (first, edits) = normalized(provider, Some(SESSION));
    let (second, _) = normalized(provider, Some(SESSION));
    let (other, _) = normalized(provider, Some(OTHER_SESSION));

    assert_eq!(cache_key(&first), Some(SESSION_SHA256), "body: {first}");
    assert_eq!(cache_key(&first), cache_key(&second));
    let other_key = cache_key(&other).expect("another conversation keyed");
    assert_ne!(Some(other_key), cache_key(&first));
    assert!(declares_cache_key(&edits), "edits: {edits:?}");
}

#[test]
fn codex_row_sends_hashed_prompt_cache_key() {
    let provider = provider(
        "https://chatgpt.com/backend-api/codex",
        AuthKind::ChatgptOauth,
    );

    assert_row_sends_hashed_key(&provider);
}

#[test]
fn openai_api_responses_row_sends_hashed_prompt_cache_key() {
    let provider = provider("https://api.openai.com/v1", AuthKind::ApiKey);

    assert_row_sends_hashed_key(&provider);
}

#[test]
fn api_key_responses_without_a_row_sends_no_prompt_cache_key() {
    let row_host = provider("https://api.openai.com/v1", AuthKind::ApiKey);
    let no_row_host = provider("https://api.x.ai/v1", AuthKind::ApiKey);

    let (with_row, with_row_edits) = normalized(&row_host, Some(SESSION));
    let (without_row, without_row_edits) = normalized(&no_row_host, Some(SESSION));

    assert_eq!(cache_key(&with_row), Some(SESSION_SHA256));
    assert!(declares_cache_key(&with_row_edits));
    assert!(
        without_row.get("prompt_cache_key").is_none(),
        "body: {without_row}"
    );
    assert!(
        !without_row_edits
            .iter()
            .any(|(site, _, _)| *site == EditSite::CachePlacement),
        "edits: {without_row_edits:?}"
    );
}

#[derive(Clone, Copy, Debug)]
enum Call {
    Complete,
    Stream,
}

/// A Responses upstream: its host, base-URL path and auth kind.
#[derive(Clone, Copy)]
struct Upstream {
    name: &'static str,
    host: &'static str,
    base_path: &'static str,
    auth_kind: AuthKind,
}

const CODEX: Upstream = Upstream {
    name: "chatgpt.com codex",
    host: "chatgpt.com",
    base_path: "/backend-api/codex",
    auth_kind: AuthKind::ChatgptOauth,
};

const OPENAI_API: Upstream = Upstream {
    name: "api.openai.com responses",
    host: "api.openai.com",
    base_path: "/v1",
    auth_kind: AuthKind::ApiKey,
};

const XAI_NO_ROW: Upstream = Upstream {
    name: "api.x.ai responses",
    host: "api.x.ai",
    base_path: "/v1",
    auth_kind: AuthKind::ApiKey,
};

fn completed_sse() -> String {
    let response = json!({
        "id": "resp_1", "object": "response", "status": "completed", "model": "gpt-5",
        "output": [{"type": "message", "id": "m1", "role": "assistant",
                    "content": [{"type": "output_text", "text": "ok"}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    format!(
        "data: {}\n\n",
        json!({"type": "response.completed", "response": response})
    )
}

/// Send one keyed request to `upstream` through `call` and return the body
/// the mock received.
async fn send(upstream: Upstream, call: Call) -> Value {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path_regex("/responses$"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(completed_sse()),
        )
        .mount(&server)
        .await;
    let front = TlsFront::start(upstream.host, *server.address()).await;
    let base_url = format!("https://{}{}", upstream.host, upstream.base_path);
    let mut provider = provider(&base_url, upstream.auth_kind);
    provider.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .resolve(upstream.host, front.addr)
        .add_root_certificate(reqwest::Certificate::from_pem(&front.ca_pem).expect("front root"))
        .build()
        .expect("test client");
    let req = request(Some(SESSION));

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
    serde_json::from_slice(&last.body).expect("json body")
}

#[tokio::test]
async fn row_hosts_receive_the_hashed_prompt_cache_key_on_both_sends() {
    for upstream in [CODEX, OPENAI_API] {
        for call in [Call::Complete, Call::Stream] {
            let body = send(upstream, call).await;

            assert_eq!(
                cache_key(&body),
                Some(SESSION_SHA256),
                "{}, {call:?}: {body}",
                upstream.name
            );
        }
    }
}

#[tokio::test]
async fn no_row_host_receives_no_prompt_cache_key_on_either_send() {
    for call in [Call::Complete, Call::Stream] {
        let row_host = send(OPENAI_API, call).await;
        let no_row = send(XAI_NO_ROW, call).await;

        assert_eq!(cache_key(&row_host), Some(SESSION_SHA256), "{call:?}");
        assert!(
            no_row.get("prompt_cache_key").is_none(),
            "{call:?}: {no_row}"
        );
    }
}
