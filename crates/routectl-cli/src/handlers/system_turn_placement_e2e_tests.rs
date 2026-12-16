//! Where a system or developer turn lands on the upstream wire, through the
//! real `ingress_handle`: the leading run is the system prompt, and a turn
//! sent after the conversation started stays at its position. Upstreams are
//! loopback mocks; no test leaves the host.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, header};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, Router};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

const ALIAS: &str = "placement";
const NICKNAME: &str = "m";
const PROVIDER: &str = "p";
const UPSTREAM: &str = "upstream";
const NOTICE: &str = "<model_switch>now on another model</model_switch>";

#[derive(Clone, Copy, Debug)]
enum Ingress {
    Chat,
    Responses,
}

#[derive(Clone, Copy, Debug)]
enum Egress {
    AnthropicApi,
    OpenAiCompat,
}

impl Egress {
    fn provider(self, base: &str) -> ProviderEntry {
        let key = crate::test_secret::file_ref("k");
        match self {
            Self::AnthropicApi => ProviderEntry::anthropic_api(key).with_base_url(base),
            Self::OpenAiCompat => ProviderEntry::openai_compat(base, key),
        }
    }

    fn reply(self) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(match self {
            Self::AnthropicApi => json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn", "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}}),
            Self::OpenAiCompat => json!({
                "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
                "model": UPSTREAM,
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}}),
        })
    }
}

async fn router(egress: Egress, base: &str) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), egress.provider(base))]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(PROVIDER, UPSTREAM))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    crate::server::build_router_from_config(Arc::new(config), secrets)
        .await
        .expect("build router")
}

/// Send `body` through `ingress` to an `egress` mock and return the body the
/// upstream received.
async fn upstream_body(ingress: Ingress, egress: Egress, body: &Value) -> Value {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(egress.reply())
        .mount(&server)
        .await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(
        router(egress, &server.uri()).await,
    ));
    let state = AppState::for_test(swap);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let bytes = Bytes::from(serde_json::to_vec(body).expect("body serializes"));
    let resp = match ingress {
        Ingress::Chat => ingress_handle(state, headers, None, Ok(bytes), OpenAiIngress).await,
        Ingress::Responses => {
            ingress_handle(state, headers, None, Ok(bytes), ResponsesIngress).await
        }
    };
    let status = resp.status();
    let client = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("client body");
    assert!(
        status.is_success(),
        "{ingress:?} -> {egress:?}: {status} {}",
        String::from_utf8_lossy(&client)
    );
    let received = server.received_requests().await.expect("recording on");
    assert_eq!(received.len(), 1, "{ingress:?} -> {egress:?}");
    serde_json::from_slice(&received[0].body).expect("upstream body is JSON")
}

fn text_item(role: &str, kind: &str, text: &str) -> Value {
    json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
}

/// The input Codex sends on a model switch: no `instructions`, leading
/// developer items, and a later developer notice before the next user turn.
fn model_switch_body() -> Value {
    json!({"model": ALIAS, "max_output_tokens": 64, "input": [
        text_item("developer", "input_text", "permissions"),
        text_item("developer", "input_text", "environment"),
        text_item("user", "input_text", "context"),
        text_item("user", "input_text", "fix the test"),
        {"type": "function_call", "call_id": "c1", "name": "shell", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "c1", "output": "ok"},
        text_item("assistant", "output_text", "done"),
        text_item("developer", "input_text", NOTICE),
        text_item("user", "input_text", "continue"),
    ]})
}

/// `(role, text)` of every wire message whose content carries `needle`,
/// with the message's index.
fn messages_carrying(wire: &Value, needle: &str) -> Vec<(usize, String)> {
    wire["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .enumerate()
        .filter(|(_, m)| m["content"].to_string().contains(needle))
        .map(|(i, m)| (i, m["role"].as_str().unwrap_or_default().to_string()))
        .collect()
}

/// The first content block's text of each wire message, with its role.
fn roles_and_first_texts(wire: &Value) -> Vec<(String, String)> {
    wire["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .map(|m| {
            let first = match &m["content"] {
                Value::String(text) => text.clone(),
                Value::Array(blocks) => blocks
                    .first()
                    .and_then(|b| b["text"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                _ => String::new(),
            };
            (m["role"].as_str().unwrap_or_default().to_string(), first)
        })
        .collect()
}

/// A wire `role: "system"` turn on the Anthropic Messages API must precede
/// an assistant turn or end the array; the notice here is followed by a
/// user turn, so its text opens that user message, unchanged.
#[tokio::test]
async fn a_later_developer_turn_opens_the_next_user_message_on_the_anthropic_api_egress() {
    // Act
    let wire = upstream_body(
        Ingress::Responses,
        Egress::AnthropicApi,
        &model_switch_body(),
    )
    .await;

    // Assert
    assert_eq!(wire["system"], json!("permissions\nenvironment"), "{wire}");
    let roles: Vec<String> = roles_and_first_texts(&wire)
        .into_iter()
        .map(|(role, _)| role)
        .collect();
    assert_eq!(
        roles,
        ["user", "user", "assistant", "user", "assistant", "user"],
        "{wire}"
    );
    assert_eq!(
        wire["messages"][5]["content"],
        json!([{"type": "text", "text": NOTICE}, {"type": "text", "text": "continue"}]),
        "the notice opens the next user message, unchanged: {wire}"
    );
    assert_eq!(
        messages_carrying(&wire, NOTICE),
        [(5, "user".to_string())],
        "{wire}"
    );
}

#[tokio::test]
async fn a_later_developer_turn_rides_in_place_on_the_chat_egress() {
    // Act
    let wire = upstream_body(
        Ingress::Responses,
        Egress::OpenAiCompat,
        &model_switch_body(),
    )
    .await;

    // Assert
    assert_eq!(
        wire["messages"][0],
        json!({"role": "system", "content": "permissions\nenvironment"}),
        "{wire}"
    );
    assert_eq!(
        messages_carrying(&wire, NOTICE),
        [(6, "system".to_string())],
        "{wire}"
    );
    assert_eq!(wire["messages"][7]["role"], "user", "{wire}");
}

/// The Chat ingress keeps a later system turn at its position, and the
/// leading turn is the whole system prompt: the chat egress sends it as a
/// system message in place, and the Anthropic egress opens the next user
/// message with its text.
#[tokio::test]
async fn a_later_chat_system_turn_rides_in_place_on_each_egress() {
    let body = json!({"model": ALIAS, "max_tokens": 64, "messages": [
        {"role": "system", "content": "rules"},
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "hello"},
        {"role": "system", "content": NOTICE},
        {"role": "user", "content": "again"}]});
    let rows = [
        (Egress::AnthropicApi, json!("rules"), (2, "user")),
        (Egress::OpenAiCompat, Value::Null, (3, "system")),
    ];
    for (egress, system, (notice_at, role)) in rows {
        let wire = upstream_body(Ingress::Chat, egress, &body).await;

        assert_eq!(wire["system"], system, "{egress:?}: {wire}");
        assert_eq!(
            messages_carrying(&wire, NOTICE),
            [(notice_at, role.to_string())],
            "{egress:?}: {wire}"
        );
        assert_eq!(
            roles_and_first_texts(&wire)[notice_at].1,
            NOTICE,
            "{egress:?}: {wire}"
        );
    }
}
