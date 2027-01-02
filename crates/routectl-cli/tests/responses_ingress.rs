//! Integration tests for the OpenAI Responses ingress
//! (`POST /v1/responses`). End-to-end through the axum server + a
//! wiremock upstream that pretends to be an openai-compat host.
//!
//! What's covered:
//!   - Happy path: a minimal Responses body translates to the
//!     openai-compat upstream and the client gets a Responses-shaped
//!     completion (`object:"response"`, `status:"completed"`,
//!     `output[0].type:"message"`).
//!   - Statefulness contract: `previous_response_id` -> 400 with the
//!     OpenAI error envelope; `store:true` without a prior id is
//!     accepted (persistence ignored, see the ingress WARN).
//!   - Listener auth: `[server.auth].tokens` enforced on `x-api-key`.

use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_router::{
    AliasValue, Config, ModelEntry, OverrideEntry, ProviderEntry, RetryPolicy, ServerAuth,
    ServerConfig,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

mod helpers {
    use std::sync::Arc;

    use routectl_router::Config;
    use tokio::net::TcpListener;

    pub async fn spawn(config: Arc<Config>) -> String {
        let config = crate::common::isolate_usage_db(config);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        tokio::spawn(async move {
            routectl_cli::server::serve_on_listener(config, listener, None)
                .await
                .expect("server failed");
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        base_url
    }
}

/// Canonical openai-compat chat completion the wiremock upstream
/// returns. The Responses ingress renders this back into the
/// Responses wire shape on the way out to the client.
fn openai_response_body() -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "created": 0,
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "ok"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}
    })
}

/// Point the `mock-model` target at the wiremock upstream as an
/// openai-compat provider. The egress shape is irrelevant to the
/// Responses ingress under test (the ingress only produces canonical);
/// openai-compat is the simplest egress that accepts the request shape.
/// Optional listener auth via `[server.auth].tokens`.
fn responses_proxy_config(upstream_base: &str, auth_tokens: Option<Vec<String>>) -> Arc<Config> {
    let mut providers = BTreeMap::new();
    providers.insert(
        "openai-mock".to_string(),
        ProviderEntry::openai_compat(upstream_base.to_string(), common::file_ref("test-key")),
    );

    let mut models = BTreeMap::new();
    models.insert(
        "mockmodel".to_string(),
        ModelEntry::new("openai-mock", "mock-model"),
    );

    let mut aliases = BTreeMap::new();
    aliases.insert(
        "mock-model".to_string(),
        AliasValue::Single("mockmodel".into()),
    );

    let server = ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        auth: auth_tokens.map(|tokens| ServerAuth { tokens }),
        ..Default::default()
    };

    Arc::new(Config {
        server,
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    })
}

async fn mount_upstream(upstream: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_response_body()))
        .mount(upstream)
        .await;
}

// ---------------------------------------------------------------------------
// Happy path: Responses body -> upstream -> Responses-shaped completion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn responses_post_translates_to_upstream_and_returns_completion() {
    let upstream = MockServer::start().await;
    mount_upstream(&upstream).await;

    let config = responses_proxy_config(&upstream.uri(), None);
    let base = helpers::spawn(config).await;

    let body = json!({
        "model": "mock-model",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "hello"}]
        }]
    });

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let client_body: Value = resp.json().await.unwrap();
    assert_eq!(
        client_body["object"], "response",
        "expected a Responses-shaped envelope: {client_body}"
    );
    assert_eq!(
        client_body["status"], "completed",
        "expected status=completed: {client_body}"
    );
    assert_eq!(
        client_body["output"][0]["type"], "message",
        "expected output[0].type=message: {client_body}"
    );
}

// ---------------------------------------------------------------------------
// Statefulness contract
// ---------------------------------------------------------------------------

#[tokio::test]
async fn previous_response_id_rejected_with_400() {
    // No upstream needed: the request 400s at the ingress before any
    // dispatch. Point at a dead address to prove no egress fires.
    let config = responses_proxy_config("http://127.0.0.1:1", None);
    let base = helpers::spawn(config).await;

    let body = json!({
        "model": "mock-model",
        "previous_response_id": "resp_abc",
        "input": []
    });

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    let envelope: Value = resp.json().await.unwrap();
    // OpenAI-shape envelope (set on the ResponsesIngress adapter): a flat
    // `{"error":{...}}`. A parse-time `Error::Validation` surfaces with
    // routectl's internal `validation_error` tag on the OpenAI envelope
    // (the OpenAI envelope passes the routectl tag through verbatim;
    // only the Anthropic envelope remaps it to `invalid_request_error`).
    assert!(
        envelope.get("error").is_some(),
        "expected an OpenAI error envelope: {envelope}"
    );
    assert!(
        envelope.get("type").is_none(),
        "OpenAI envelope is flat (no outer `type`): {envelope}"
    );
    assert_eq!(envelope["error"]["type"], "validation_error");
}

#[tokio::test]
async fn store_true_without_prev_id_is_accepted() {
    let upstream = MockServer::start().await;
    mount_upstream(&upstream).await;

    let config = responses_proxy_config(&upstream.uri(), None);
    let base = helpers::spawn(config).await;

    let body = json!({
        "model": "mock-model",
        "store": true,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "hi"}]
        }]
    });

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&body)
        .send()
        .await
        .unwrap();
    // store-only (no previous_response_id) -> accepted; persistence is
    // ignored with a WARN, the turn is self-contained so the answer is
    // correct.
    assert_eq!(resp.status(), 200);
}

// ---------------------------------------------------------------------------
// Listener auth
// ---------------------------------------------------------------------------

#[tokio::test]
async fn auth_accepts_x_api_key() {
    let upstream = MockServer::start().await;
    mount_upstream(&upstream).await;

    let config = responses_proxy_config(&upstream.uri(), Some(vec![common::file_ref("sk-test")]));
    let base = helpers::spawn(config).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .header("x-api-key", "sk-test")
        .json(&json!({
            "model": "mock-model",
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "hi"}]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn auth_rejects_bogus_token() {
    let config = responses_proxy_config(
        "http://127.0.0.1:1",
        Some(vec![common::file_ref("sk-test")]),
    );
    let base = helpers::spawn(config).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .header("x-api-key", "wrong")
        .json(&json!({
            "model": "mock-model",
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "hi"}]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

// ---------------------------------------------------------------------------
// additional_tools: inline tool declarations reach routing and egress
// ---------------------------------------------------------------------------

/// Chain `[no-search, fallback]`, each on its own upstream. `no-search`
/// declares `computer_use` and `web_search` unsupported, so the capability
/// pre-filter skips it for any request whose canonical tools carry a
/// computer tool. Neither target is sent a hosted web search tool, so that
/// one alone skips nothing.
fn capability_chain_config(no_search_base: &str, fallback_base: &str) -> Arc<Config> {
    let mut providers = BTreeMap::new();
    providers.insert(
        "no-search".to_string(),
        ProviderEntry::openai_compat(no_search_base.to_string(), common::file_ref("test-key")),
    );
    providers.insert(
        "fallback".to_string(),
        ProviderEntry::openai_compat(fallback_base.to_string(), common::file_ref("test-key")),
    );

    let mut models = BTreeMap::new();
    models.insert(
        "no-search-model".to_string(),
        ModelEntry::new("no-search", "mock-model"),
    );
    models.insert(
        "fallback-model".to_string(),
        ModelEntry::new("fallback", "mock-model"),
    );

    let mut aliases = BTreeMap::new();
    aliases.insert(
        "tool-chain".to_string(),
        AliasValue::Chain(vec!["no-search-model".into(), "fallback-model".into()]),
    );

    let mut config = Config {
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            ..Default::default()
        },
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    };
    config.capability.overrides.insert(
        "no-search:no-search-model".to_string(),
        OverrideEntry {
            unsupported: vec!["computer_use".to_string(), "web_search".to_string()],
            ..OverrideEntry::default()
        },
    );
    Arc::new(config)
}

async fn post_responses(base: &str, input: Value) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&json!({"model": "tool-chain", "input": input}))
        .send()
        .await
        .unwrap()
}

fn user_input_item() -> Value {
    json!({
        "type": "message",
        "role": "user",
        "content": [{"type": "input_text", "text": "look it up"}]
    })
}

/// An inline item mixing a valid function with hosted, MCP, namespace,
/// unknown, and malformed declarations; the namespace holds a function
/// beside a hosted and an MCP member. Each opaque entry carries a marker
/// that must never reach a non-Responses wire body; the namespaced function
/// reaches it under its bare name.
fn mixed_inline_item() -> Value {
    json!({
        "type": "additional_tools",
        "role": "developer",
        "tools": [
            {
                "type": "function",
                "name": "shell",
                "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}}
            },
            {"type": "web_search", "search_context_size": "marker_hosted_size"},
            {"type": "computer", "display": "marker_computer"},
            {
                "type": "mcp",
                "server_label": "marker_mcp_label",
                "server_url": "https://marker-mcp.example.invalid/sse",
                "headers": {"Authorization": "Bearer marker-mcp-credential"}
            },
            {
                "type": "namespace",
                "name": "marker_namespace",
                "tools": [
                    {"type": "function", "name": "ns_member_fn", "parameters": {"type": "object"}},
                    {
                        "type": "mcp",
                        "server_label": "marker_nested_label",
                        "headers": {"Authorization": "Bearer marker-nested-credential"}
                    },
                    {"type": "web_search", "search_context_size": "marker_nested_hosted"}
                ]
            },
            {"type": "marker_future_kind", "token": "marker-unknown-secret"},
            {"type": "function", "name": "marker_bad_description", "description": 42}
        ]
    })
}

const OPAQUE_MARKERS: &[&str] = &[
    "web_search",
    "marker_hosted_size",
    "marker_computer",
    "marker_mcp_label",
    "marker-mcp.example.invalid",
    "marker-mcp-credential",
    "marker_namespace",
    "marker_nested_label",
    "marker-nested-credential",
    "marker_nested_hosted",
    "namespace",
    "marker_future_kind",
    "marker-unknown-secret",
    "marker_bad_description",
];

fn assert_no_opaque_markers(upstream_body: &Value) {
    let rendered = upstream_body.to_string();
    for marker in OPAQUE_MARKERS {
        assert!(!rendered.contains(marker), "{marker} leaked: {rendered}");
    }
}

#[tokio::test]
async fn inline_functions_reach_an_openai_compat_egress_without_opaque_declarations() {
    // Arrange: no top-level `tools`; the declarations ride an
    // `additional_tools` input item, as responses-lite clients send them.
    let no_search = MockServer::start().await;
    let fallback = MockServer::start().await;
    mount_upstream(&no_search).await;
    mount_upstream(&fallback).await;
    let base = helpers::spawn(capability_chain_config(&no_search.uri(), &fallback.uri())).await;

    // Act
    let resp = post_responses(&base, json!([mixed_inline_item(), user_input_item()])).await;

    // Assert
    assert_eq!(resp.status(), 200);
    assert!(
        fallback
            .received_requests()
            .await
            .expect("requests")
            .is_empty(),
        "an inline hosted tool is not canonical, so it must not steer routing"
    );
    let received = no_search.received_requests().await.expect("requests");
    assert_eq!(received.len(), 1);
    let upstream_body: Value = serde_json::from_slice(&received[0].body).unwrap();
    let tools = upstream_body["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 2, "{upstream_body}");
    assert_eq!(tools[0]["function"]["name"], "shell", "{upstream_body}");
    assert_eq!(
        tools[1]["function"]["name"], "ns_member_fn",
        "{upstream_body}"
    );
    assert_eq!(
        tools[0]["function"]["parameters"]["properties"]["cmd"]["type"], "string",
        "{upstream_body}"
    );
    assert_no_opaque_markers(&upstream_body);
}

#[tokio::test]
async fn inline_functions_reach_an_anthropic_egress_without_opaque_declarations() {
    // Arrange
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(anthropic_response_body()))
        .mount(&upstream)
        .await;
    let mut providers = BTreeMap::new();
    providers.insert(
        "anthropic-mock".to_string(),
        ProviderEntry::anthropic_api(common::file_ref("test-key")).with_base_url(upstream.uri()),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "haiku".to_string(),
        ModelEntry::new("anthropic-mock", "claude-haiku-4-5"),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert("tool-chain".to_string(), AliasValue::Single("haiku".into()));
    let base = helpers::spawn(single_alias_config(providers, models, aliases)).await;

    // Act
    let resp = post_responses(&base, json!([mixed_inline_item(), user_input_item()])).await;

    // Assert
    assert_eq!(resp.status(), 200);
    let received = upstream.received_requests().await.expect("requests");
    assert_eq!(received.len(), 1);
    let upstream_body: Value = serde_json::from_slice(&received[0].body).unwrap();
    let tools = upstream_body["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 2, "{upstream_body}");
    assert_eq!(tools[0]["name"], "shell", "{upstream_body}");
    assert_eq!(tools[1]["name"], "ns_member_fn", "{upstream_body}");
    assert_eq!(
        tools[0]["input_schema"]["properties"]["cmd"]["type"], "string",
        "{upstream_body}"
    );
    assert_no_opaque_markers(&upstream_body);
}

#[tokio::test]
async fn a_top_level_hosted_tool_still_participates_in_capability_routing() {
    // Arrange: positive control for the routing assertions -- the explicit
    // top-level `tools` path keeps carrying hosted tools canonically.
    let no_search = MockServer::start().await;
    let fallback = MockServer::start().await;
    mount_upstream(&no_search).await;
    mount_upstream(&fallback).await;
    let base = helpers::spawn(capability_chain_config(&no_search.uri(), &fallback.uri())).await;
    let body = json!({
        "model": "tool-chain",
        "tools": [{"type": "computer"}],
        "input": [user_input_item()]
    });

    // Act
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&body)
        .send()
        .await
        .unwrap();

    // Assert
    assert_eq!(resp.status(), 200);
    assert!(
        no_search
            .received_requests()
            .await
            .expect("requests")
            .is_empty(),
        "the target declared unable to take the computer tool must be skipped"
    );
    assert_eq!(
        fallback.received_requests().await.expect("requests").len(),
        1
    );
}

#[tokio::test]
async fn request_without_inline_tools_routes_to_the_first_chain_target() {
    // Arrange: positive control for the routing assertion above -- with no
    // tool declarations the first target is eligible and serves the turn.
    let no_search = MockServer::start().await;
    let fallback = MockServer::start().await;
    mount_upstream(&no_search).await;
    mount_upstream(&fallback).await;
    let base = helpers::spawn(capability_chain_config(&no_search.uri(), &fallback.uri())).await;

    // Act
    let resp = post_responses(&base, json!([user_input_item()])).await;

    // Assert
    assert_eq!(resp.status(), 200);
    assert_eq!(
        no_search.received_requests().await.expect("requests").len(),
        1
    );
    assert!(
        fallback
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
}

#[tokio::test]
async fn a_later_inline_function_definition_is_the_one_routed_and_serialized_cross_dialect() {
    // Arrange: the top-level `shell` and a later inline `shell` disagree on
    // schema, description, and strictness; the inline item also carries a
    // namespace container, whose function member reaches the cross-dialect
    // egress under its bare name, and a hosted tool, which does not.
    let no_search = MockServer::start().await;
    let fallback = MockServer::start().await;
    mount_upstream(&no_search).await;
    mount_upstream(&fallback).await;
    let base = helpers::spawn(capability_chain_config(&no_search.uri(), &fallback.uri())).await;
    let body = json!({
        "model": "tool-chain",
        "tools": [{
            "type": "function",
            "name": "shell",
            "description": "stale top-level",
            "parameters": {"type": "object", "properties": {"stale": {"type": "string"}}},
            "strict": false
        }],
        "input": [
            {
                "type": "additional_tools",
                "role": "developer",
                "tools": [
                    {
                        "type": "function",
                        "name": "shell",
                        "description": "authoritative inline",
                        "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}},
                        "strict": true
                    },
                    {"type": "namespace", "name": "ns_tell", "tools": [{"type": "function", "name": "nested_tell"}]},
                    {"type": "web_search"},
                    {"type": "computer"}
                ]
            },
            user_input_item()
        ]
    });

    // Act
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&body)
        .send()
        .await
        .unwrap();

    // Assert
    assert_eq!(resp.status(), 200);
    let received = no_search.received_requests().await.expect("requests");
    assert_eq!(received.len(), 1);
    let upstream_body: Value = serde_json::from_slice(&received[0].body).unwrap();
    let functions: Vec<&Value> = upstream_body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .collect();
    assert_eq!(
        functions.len(),
        2,
        "one shell declaration and the member: {upstream_body}"
    );
    assert_eq!(
        functions[1]["function"]["name"], "nested_tell",
        "{upstream_body}"
    );
    assert_eq!(
        functions[0]["function"],
        json!({
            "name": "shell",
            "description": "authoritative inline",
            "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}},
            "strict": true
        }),
        "{upstream_body}"
    );
    let rendered = upstream_body.to_string();
    assert!(!rendered.contains("stale"), "{rendered}");
    assert!(!rendered.contains("ns_tell"), "{rendered}");
    assert!(!rendered.contains("namespace"), "{rendered}");
    assert!(!rendered.contains("web_search"), "{rendered}");
}

#[test]
fn same_dialect_replay_carries_the_mixed_inline_item_verbatim_and_no_duplicate_top_level_tool() {
    common::in_child(
        module_path!(),
        "same_dialect_replay_carries_the_mixed_inline_item_verbatim_and_no_duplicate_top_level_tool",
        async {
            // Arrange: same fixture shape as the cross-dialect test, routed to a
            // Responses upstream.
            let (upstream, base) = spawn_responses_upstream().await;
            let declaring_item = mixed_inline_item();
            let body = json!({
                "model": "tool-chain",
                "tools": [
                    {"type": "function", "name": "shell", "description": "stale top-level", "strict": false},
                    {"type": "function", "name": "top_only"}
                ],
                "input": [declaring_item.clone(), user_input_item()]
            });

            // Act
            let upstream_body = post_to_responses_upstream(&upstream, &base, &body).await;

            // Assert
            assert_eq!(
                serde_json::to_vec(&upstream_body["input"][0]).unwrap(),
                serde_json::to_vec(&declaring_item).unwrap(),
                "the declaring item replays byte-for-byte: {upstream_body}"
            );
            let replayed = upstream_body["input"][0].to_string();
            for marker in OPAQUE_MARKERS {
                assert!(replayed.contains(marker), "{marker} missing: {replayed}");
            }
            let top_level: Vec<&str> = upstream_body["tools"]
                .as_array()
                .expect("tools array")
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert_eq!(top_level, vec!["top_only"], "{upstream_body}");
            assert!(
                !upstream_body.to_string().contains("stale"),
                "{upstream_body}"
            );
        },
    );
}

#[test]
fn a_malformed_inline_function_does_not_hide_a_valid_same_name_top_level_tool() {
    common::in_child(
        module_path!(),
        "a_malformed_inline_function_does_not_hide_a_valid_same_name_top_level_tool",
        async {
            // Arrange: the inline `shell` carries a non-string description, so it is
            // not a function declaration routectl can normalize; the top-level
            // `shell` is the only valid definition of that name.
            let (upstream, base) = spawn_responses_upstream().await;
            let declaring_item = json!({
                "type": "additional_tools",
                "role": "developer",
                "tools": [{"type": "function", "name": "shell", "description": 42}]
            });
            let body = json!({
                "model": "tool-chain",
                "tools": [{"type": "function", "name": "shell", "description": "valid top-level"}],
                "input": [declaring_item.clone(), user_input_item()]
            });

            // Act
            let upstream_body = post_to_responses_upstream(&upstream, &base, &body).await;

            // Assert
            assert_eq!(
                serde_json::to_vec(&upstream_body["input"][0]).unwrap(),
                serde_json::to_vec(&declaring_item).unwrap(),
                "the inline item replays byte-for-byte: {upstream_body}"
            );
            let top_level = upstream_body["tools"].as_array().expect("tools array");
            assert_eq!(top_level.len(), 1, "{upstream_body}");
            assert_eq!(top_level[0]["type"], "function", "{upstream_body}");
            assert_eq!(top_level[0]["name"], "shell", "{upstream_body}");
            assert_eq!(
                top_level[0]["description"], "valid top-level",
                "{upstream_body}"
            );
        },
    );
}

/// A Responses upstream answering every POST with one completed event,
/// behind a routectl whose `tool-chain` alias targets it alone.
async fn spawn_responses_upstream() -> (MockServer, String) {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(responses_completed_sse()),
        )
        .mount(&upstream)
        .await;
    let mut providers = BTreeMap::new();
    providers.insert(
        "responses-mock".to_string(),
        ProviderEntry::openai_responses(common::file_ref("test-key"))
            .with_openai_responses_base_url(upstream.uri())
            .with_openai_responses_auth_kind(
                routectl_providers::openai_responses::AuthKind::ApiKey,
            ),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "responses-model".to_string(),
        ModelEntry::new("responses-mock", "mock-model"),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert(
        "tool-chain".to_string(),
        AliasValue::Single("responses-model".into()),
    );
    let base = helpers::spawn(single_alias_config(providers, models, aliases)).await;
    (upstream, base)
}

/// POST `body` to routectl's Responses ingress, require a 200, and return
/// the single request body the upstream received.
async fn post_to_responses_upstream(upstream: &MockServer, base: &str, body: &Value) -> Value {
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(body)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let reply = resp.text().await.unwrap();
    assert_eq!(status, 200, "{reply}");
    let received = upstream.received_requests().await.expect("requests");
    assert_eq!(received.len(), 1);
    serde_json::from_slice(&received[0].body).unwrap()
}

/// A Responses SSE reply of one message and the terminal event; the egress
/// drains `complete` as a stream.
fn responses_completed_sse() -> String {
    let completed = json!({
        "id": "resp_01",
        "object": "response",
        "status": "completed",
        "model": "mock-model",
        "output": [{
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "ok"}]
        }],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    let added = json!({"type": "response.output_item.added", "output_index": 0,
                       "item": {"type": "message", "id": "msg_1", "role": "assistant",
                                "status": "in_progress", "content": []}});
    let delta = json!({"type": "response.output_text.delta", "item_id": "msg_1",
                       "output_index": 0, "content_index": 0, "delta": "ok"});
    format!(
        "data: {added}\n\ndata: {delta}\n\n\
         data: {{\"type\":\"response.completed\",\"response\":{completed}}}\n\n"
    )
}

fn single_alias_config(
    providers: BTreeMap<String, ProviderEntry>,
    models: BTreeMap<String, ModelEntry>,
    aliases: BTreeMap<String, AliasValue>,
) -> Arc<Config> {
    Arc::new(Config {
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            ..Default::default()
        },
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    })
}

fn anthropic_response_body() -> Value {
    json!({
        "id": "msg_01",
        "type": "message",
        "role": "assistant",
        "model": "claude-haiku-4-5",
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 5, "output_tokens": 1}
    })
}

// ---------------------------------------------------------------------------
// Namespace containers: flattened for other dialects, sent back as written to
// a Responses upstream
// ---------------------------------------------------------------------------

fn ns_function(name: &str) -> Value {
    json!({
        "type": "function",
        "name": name,
        "description": format!("{name} description"),
        "parameters": {"type": "object", "properties": {"arg": {"type": "string"}}},
        "strict": false
    })
}

/// Two containers shaped like the ones a Codex client sends: one holding a
/// freeform grammar tool beside functions, one holding functions.
fn codex_shaped_containers() -> [Value; 2] {
    [
        json!({
            "type": "namespace",
            "name": "ns_alpha",
            "description": "alpha tools",
            "tools": [
                {"type": "custom", "name": "exec", "description": "run", "format": {"type": "grammar", "syntax": "lark", "definition": "start: /.+/"}},
                ns_function("alpha_wait")
            ]
        }),
        json!({
            "type": "namespace",
            "name": "ns_beta",
            "description": "beta tools",
            "tools": [ns_function("beta_read"), ns_function("beta_list")]
        }),
    ]
}

/// Codex's request shape: no top-level `tools`, every declaration inside one
/// `additional_tools` item.
fn codex_shaped_body() -> Value {
    json!({
        "model": "tool-chain",
        "input": [
            {"type": "additional_tools", "role": "developer", "tools": codex_shaped_containers()},
            user_input_item()
        ]
    })
}

/// The `[flat, namespace, flat]` top-level shape.
fn top_level_namespace_body() -> Value {
    let [alpha, _] = codex_shaped_containers();
    json!({
        "model": "tool-chain",
        "tools": [ns_function("flat_one"), alpha, ns_function("flat_two")],
        "input": [user_input_item()]
    })
}

#[tokio::test]
async fn namespaced_functions_reach_an_anthropic_upstream_under_their_bare_names() {
    // Arrange
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(anthropic_response_body()))
        .mount(&upstream)
        .await;
    let mut providers = BTreeMap::new();
    providers.insert(
        "anthropic-mock".to_string(),
        ProviderEntry::anthropic_api(common::file_ref("test-key")).with_base_url(upstream.uri()),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "haiku".to_string(),
        ModelEntry::new("anthropic-mock", "claude-haiku-4-5"),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert("tool-chain".to_string(), AliasValue::Single("haiku".into()));
    let base = helpers::spawn(single_alias_config(providers, models, aliases)).await;

    // Act
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&codex_shaped_body())
        .send()
        .await
        .unwrap();

    // Assert
    assert_eq!(resp.status(), 200);
    let received = upstream.received_requests().await.expect("requests");
    assert_eq!(received.len(), 1);
    let upstream_body: Value = serde_json::from_slice(&received[0].body).unwrap();
    let names: Vec<&str> = upstream_body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        names,
        ["alpha_wait", "beta_read", "beta_list"],
        "{upstream_body}"
    );
    let rendered = upstream_body.to_string();
    assert!(!rendered.contains("exec"), "the freeform tool: {rendered}");
    assert!(!rendered.contains(r#""namespace""#), "{rendered}");
    assert!(!rendered.contains("ns_alpha"), "{rendered}");
    assert!(!rendered.contains("ns_beta"), "{rendered}");
}

#[tokio::test]
async fn a_gemini_upstream_gets_no_declaration_named_after_a_container() {
    // Arrange
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/models/gemini-2.5-pro:generateContent"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{
                "content": {"parts": [{"text": "ok"}], "role": "model"},
                "finishReason": "STOP",
                "index": 0
            }],
            "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 1, "totalTokenCount": 6},
            "modelVersion": "gemini-2.5-pro",
            "responseId": "resp-gemini"
        })))
        .mount(&upstream)
        .await;
    let toml_src = format!(
        r#"
[providers.gemini-mock]
format = "gemini"
base_url = "{base}"
credential = "{key}"
auth = "x-goog-api-key"

[models.target]
provider = "gemini-mock"
upstream = "gemini-2.5-pro"

[aliases]
tool-chain = "target"
"#,
        key = common::file_ref("test-key"),
        base = upstream.uri()
    );
    let mut cfg: Config = toml::from_str(&toml_src).expect("gemini test config parses");
    cfg.server = ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        ..Default::default()
    };
    let base = helpers::spawn(Arc::new(cfg)).await;

    // Act
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&codex_shaped_body())
        .send()
        .await
        .unwrap();

    // Assert
    assert_eq!(resp.status(), 200);
    let received = upstream.received_requests().await.expect("requests");
    assert_eq!(received.len(), 1);
    let upstream_body: Value = serde_json::from_slice(&received[0].body).unwrap();
    let declared: Vec<&str> = upstream_body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .flat_map(|t| t["functionDeclarations"].as_array().into_iter().flatten())
        .filter_map(|d| d["name"].as_str())
        .collect();
    assert!(declared.contains(&"beta_read"), "{upstream_body}");
    assert!(declared.contains(&"alpha_wait"), "{upstream_body}");
    for container in ["ns_alpha", "ns_beta"] {
        assert!(!declared.contains(&container), "{upstream_body}");
    }
    assert!(
        !upstream_body.to_string().contains(r#""namespace""#),
        "{upstream_body}"
    );
}

#[test]
fn same_dialect_replays_inline_namespaces_verbatim_and_declares_nothing_twice() {
    common::in_child(
        module_path!(),
        "same_dialect_replays_inline_namespaces_verbatim_and_declares_nothing_twice",
        async {
            // Arrange
            let (upstream, base) = spawn_responses_upstream().await;
            let body = codex_shaped_body();

            // Act
            let upstream_body = post_to_responses_upstream(&upstream, &base, &body).await;

            // Assert
            assert_eq!(
                serde_json::to_vec(&upstream_body["input"][0]).unwrap(),
                serde_json::to_vec(&body["input"][0]).unwrap(),
                "the declaring item replays byte-for-byte: {upstream_body}"
            );
            assert!(
                upstream_body.get("tools").is_none(),
                "no member is declared top-level: {upstream_body}"
            );
        },
    );
}

#[test]
fn same_dialect_sends_top_level_namespaces_back_in_their_original_order() {
    common::in_child(
        module_path!(),
        "same_dialect_sends_top_level_namespaces_back_in_their_original_order",
        async {
            // Arrange
            let (upstream, base) = spawn_responses_upstream().await;
            let body = top_level_namespace_body();

            // Act
            let upstream_body = post_to_responses_upstream(&upstream, &base, &body).await;

            // Assert
            assert_eq!(
                serde_json::to_vec(&upstream_body["tools"]).unwrap(),
                serde_json::to_vec(&body["tools"]).unwrap(),
                "{upstream_body}"
            );
        },
    );
}

/// Choices only the Responses format has, each beside the tool it selects.
fn own_format_choices() -> Vec<(Value, Value)> {
    let mcp = json!({"type": "mcp", "server_label": "docs",
                     "server_url": "https://mcp.example.com"});
    let search = json!({"type": "web_search"});
    let list = json!({"type": "allowed_tools", "mode": "required", "tools": [
        {"type": "function", "name": "look"},
        {"type": "mcp", "server_label": "docs", "name": "find"},
        {"type": "web_search"}
    ]});
    vec![
        (
            mcp.clone(),
            json!({"type": "mcp", "server_label": "docs", "name": "find"}),
        ),
        (mcp, json!({"type": "mcp", "server_label": "docs"})),
        (search.clone(), search.clone()),
        (search, list),
        (
            json!({"type": "future_tool"}),
            json!({"type": "future_tool"}),
        ),
    ]
}

fn body_choosing(tool: &Value, choice: &Value) -> Value {
    json!({
        "model": "tool-chain",
        "input": [user_input_item()],
        "store": false,
        "tools": [ns_function("look"), tool],
        "tool_choice": choice
    })
}

#[tokio::test]
async fn a_choice_only_the_responses_format_has_reaches_a_responses_upstream_as_written() {
    for (tool, choice) in own_format_choices() {
        for stream in [false, true] {
            // Arrange
            let (upstream, base) = spawn_responses_upstream().await;
            let mut body = body_choosing(&tool, &choice);
            body["stream"] = json!(stream);

            // Act
            let sent = post_to_responses_upstream(&upstream, &base, &body).await;

            // Assert
            assert_eq!(sent["tool_choice"], choice, "stream={stream}");
            assert_eq!(sent["tools"], body["tools"], "stream={stream}: {choice}");
        }
    }
}

// ---------------------------------------------------------------------------
// The Responses hosted web search tool on an Anthropic-format upstream
// ---------------------------------------------------------------------------

/// The 400 the Anthropic Messages API returns for the undated Responses
/// hosted web search type.
fn anthropic_web_search_tag_rejection() -> Value {
    json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "message": "tools.3: Input tag 'web_search' found using 'type' does not match any of \
                        the expected tags: 'bash_20250124', 'custom', 'text_editor_20250124', \
                        'web_search_20250305'"
        }
    })
}

/// A Responses request shaped like Codex's: function tools, the hosted web
/// search tool last, `tool_choice: "auto"`, `parallel_tool_calls`, and
/// `reasoning`.
fn codex_shaped_web_search_body() -> Value {
    json!({
        "model": "tool-chain",
        "instructions": "you are a coding agent",
        "input": [user_input_item()],
        "tools": [
            ns_function("shell"),
            ns_function("apply_patch"),
            ns_function("view_image"),
            {"type": "web_search", "external_web_access": true}
        ],
        "tool_choice": "auto",
        "parallel_tool_calls": false,
        "reasoning": {"effort": "medium", "summary": "auto"},
        "store": false,
        "stream": false
    })
}

#[tokio::test]
async fn a_codex_turn_with_hosted_web_search_completes_on_an_anthropic_upstream() {
    // Arrange -- the upstream refuses any request still carrying the
    // undated type, as the real one does.
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(wiremock::matchers::body_string_contains(
            r#""type":"web_search""#,
        ))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(anthropic_web_search_tag_rejection()),
        )
        .with_priority(1)
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(anthropic_response_body()))
        .with_priority(2)
        .mount(&upstream)
        .await;
    let mut providers = BTreeMap::new();
    providers.insert(
        "anthropic-mock".to_string(),
        ProviderEntry::anthropic_api(common::file_ref("test-key")).with_base_url(upstream.uri()),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "haiku".to_string(),
        ModelEntry::new("anthropic-mock", "claude-haiku-4-5"),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert("tool-chain".to_string(), AliasValue::Single("haiku".into()));
    let base = helpers::spawn(single_alias_config(providers, models, aliases)).await;
    let client = reqwest::Client::new();

    // Act -- two turns: a refusal learned from the first would turn the
    // second away before dispatch.
    let mut statuses = Vec::new();
    for _ in 0..2 {
        let resp = client
            .post(format!("{base}/v1/responses"))
            .json(&codex_shaped_web_search_body())
            .send()
            .await
            .unwrap();
        statuses.push(resp.status().as_u16());
    }

    // Assert
    assert_eq!(statuses, [200, 200]);
    let received = upstream.received_requests().await.expect("requests");
    assert_eq!(received.len(), 2);
    for request in &received {
        let upstream_body: Value = serde_json::from_slice(&request.body).unwrap();
        let names: Vec<&str> = upstream_body["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            ["shell", "apply_patch", "view_image", "web_search"],
            "{upstream_body}"
        );
        assert_eq!(
            upstream_body["tools"][3]["type"], "web_search_20250305",
            "{upstream_body}"
        );
        assert_eq!(
            upstream_body["tool_choice"]["type"], "auto",
            "{upstream_body}"
        );
    }
}

/// The Responses ingress declares how the Responses egress rebuilds each
/// client `input[]` item, so a Fidelity wire diff of the client body
/// against the body sent, with the ingress and tap edits merged as the
/// router merges them, is clean on the item shapes Responses clients send.
mod item_normalization {
    use axum::http::HeaderMap;
    use routectl_cli::ingress::IngressAdapter;
    use routectl_cli::ingress::openai_responses::ResponsesIngress;
    use routectl_core::Provider;
    use routectl_core::wire_check::{LaneClass, Leg, WireTap, diff};
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };
    use serde_json::{Value, json};

    const LANES: [AuthKind; 2] = [AuthKind::ApiKey, AuthKind::BedrockMantle];

    fn provider(auth_kind: AuthKind, cookie_jar: &std::path::Path) -> OpenAiResponsesProvider {
        let mut cfg = OpenAiResponsesConfig::new("openai-responses:test", "test-key");
        cfg.base_url = "https://example.invalid/v1".into();
        cfg.auth_kind = auth_kind;
        cfg.persist_cookie_jar = false;
        OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, cookie_jar.to_path_buf())
    }

    /// Every undeclared finding of `client` through the ingress and the
    /// `auth_kind` egress, with `tamper` applied to the body sent.
    fn findings(
        client: &Value,
        auth_kind: AuthKind,
        tamper: impl FnOnce(&mut Value),
    ) -> Vec<String> {
        let bytes = serde_json::to_vec(client).expect("client body serializes");
        let mut req = ResponsesIngress
            .parse_request(&HeaderMap::new(), &bytes)
            .expect("responses ingress parse");
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());
        let scratch = tempfile::tempdir().expect("cookie scratch");
        let mut sent = provider(auth_kind, &scratch.path().join("chatgpt.json"))
            .normalize_request(&req)
            .expect("responses egress normalize");
        // The body is built non-streaming; the send then sets `stream` to
        // the mode it runs in, the client's here.
        if let Some(stream) = client.get("stream") {
            sent["stream"] = stream.clone();
        }
        tamper(&mut sent);
        let contents = tap.take_request();
        let edits: Vec<_> = req
            .routectl_internal
            .declared_edits
            .iter()
            .chain(contents.edits(Leg::Request))
            .cloned()
            .collect();
        diff(client, &sent, LaneClass::Fidelity, &edits)
            .findings
            .iter()
            .map(|f| format!("{} {}", f.class.label(), f.path.as_str()))
            .collect()
    }

    fn function_call(id: &str) -> Value {
        json!({"type": "function_call", "call_id": id, "name": "lookup",
               "arguments": "{\"q\":\"x\"}"})
    }

    fn function_call_output(id: &str) -> Value {
        json!({"type": "function_call_output", "call_id": id, "output": "found it"})
    }

    /// pi: implicit `{role, content}` items, a leading system turn with
    /// string content, a user turn with an array, and an assistant turn
    /// whose reasoning replay carries an empty content array.
    fn pi_body() -> Value {
        json!({"model": "m", "stream": true, "store": false, "input": [
            {"role": "system", "content": "be brief"},
            {"role": "user", "content": [{"type": "input_text", "text": "look it up"}]},
            {"type": "reasoning", "id": "rs_1", "summary": [], "content": [],
             "encrypted_content": "sig-1"},
            function_call("call_1"),
            function_call_output("call_1"),
            {"role": "user", "content": [{"type": "input_text", "text": "thanks"}]}
        ]})
    }

    /// Hermes: explicit message items whose user content is a string,
    /// reasoning items with no content member.
    fn hermes_body() -> Value {
        json!({"model": "m", "stream": true, "store": false, "input": [
            {"type": "message", "role": "user", "content": "look it up"},
            {"type": "reasoning", "summary": [], "encrypted_content": "sig-1"},
            function_call("call_1"),
            function_call_output("call_1"),
            {"type": "message", "role": "user", "content": "thanks"}
        ]})
    }

    /// Codex: explicit message items with array content and an `id` on
    /// each, two developer turns, and a reasoning item whose content is
    /// null.
    fn codex_body() -> Value {
        let text = |kind: &str, text: &str| json!([{"type": kind, "text": text}]);
        json!({"model": "m", "stream": true, "store": false, "input": [
            {"type": "message", "id": "m0", "role": "developer",
             "content": text("input_text", "sandbox notes")},
            {"type": "message", "id": "m1", "role": "developer",
             "content": [{"type": "input_text", "text": "a"}, {"type": "input_text", "text": "b"}]},
            {"type": "message", "id": "m2", "role": "user",
             "content": text("input_text", "look it up")},
            {"type": "reasoning", "id": "rs_1", "summary": [], "content": null,
             "encrypted_content": "sig-1"},
            {"type": "message", "id": "m3", "role": "assistant", "phase": "commentary",
             "status": "completed",
             "content": [{"type": "output_text", "text": "calling", "annotations": []}]},
            function_call("call_1"),
            function_call_output("call_1")
        ]})
    }

    #[test]
    fn client_item_shapes_leave_no_undeclared_difference_on_either_lane() {
        let rows = [
            ("pi", pi_body()),
            ("hermes", hermes_body()),
            ("codex", codex_body()),
        ];
        let mut undeclared = Vec::new();
        for (client, body) in rows {
            for lane in LANES {
                // Act
                let found = findings(&body, lane, |_| {});

                if !found.is_empty() {
                    undeclared.push(format!("{client} on {lane:?}: {found:?}"));
                }
            }
        }

        // Assert
        assert!(undeclared.is_empty(), "undeclared: {undeclared:#?}");
    }

    /// `body` with every `function_call` item's `arguments` set to `arguments`.
    fn with_call_arguments(mut body: Value, arguments: &str) -> Value {
        for item in body["input"].as_array_mut().expect("input array") {
            if item["type"] == "function_call" {
                item["arguments"] = json!(arguments);
            }
        }
        body
    }

    fn argument_findings(found: Vec<String>) -> Vec<String> {
        found
            .into_iter()
            .filter(|f| f.contains("/arguments"))
            .collect()
    }

    const ALL_LANES: [AuthKind; 3] = [
        AuthKind::ApiKey,
        AuthKind::BedrockMantle,
        AuthKind::ChatgptOauth,
    ];

    #[test]
    fn call_arguments_as_sent_leave_no_difference_on_any_lane() {
        let arguments = [
            ("spaced", "{ \"q\" : \"x\",\n  \"n\": 1.50 }"),
            ("invalid", "{\"q\": \"x\""),
        ];
        let mut undeclared = Vec::new();
        for (client, body) in [("pi", pi_body()), ("codex", codex_body())] {
            for (shape, args) in arguments {
                for lane in ALL_LANES {
                    // Arrange
                    let body = with_call_arguments(body.clone(), args);

                    // Act
                    let found = argument_findings(findings(&body, lane, |_| {}));

                    if !found.is_empty() {
                        undeclared.push(format!("{client} {shape} on {lane:?}: {found:?}"));
                    }
                }
            }
        }

        // Assert
        assert!(undeclared.is_empty(), "undeclared: {undeclared:#?}");
    }

    #[test]
    fn a_rewritten_call_argument_is_reported() {
        for lane in ALL_LANES {
            // Arrange: positive control for the row above.
            let client = with_call_arguments(pi_body(), "{ \"q\" : \"x\" }");

            // Act
            let found = argument_findings(findings(&client, lane, |sent| {
                for item in sent["input"].as_array_mut().expect("input array") {
                    if item["type"] == "function_call" {
                        item["arguments"] = json!("{\"q\":\"x\"}");
                    }
                }
            }));

            // Assert
            assert_eq!(found, ["changed /input/3/arguments"], "{lane:?}");
        }
    }

    #[test]
    fn an_empty_client_include_leaves_no_difference_and_a_non_string_one_is_reported() {
        let rows: [(&str, Value, &[&str]); 2] = [
            ("empty", json!([]), &[]),
            ("non-string entry", json!([7]), &["missing /include"]),
        ];
        for (name, include, want) in rows {
            for lane in LANES {
                // Arrange
                let mut client = pi_body();
                client["include"] = include.clone();

                // Act
                let found: Vec<String> = findings(&client, lane, |_| {})
                    .into_iter()
                    .filter(|f| f.contains("/include"))
                    .collect();

                // Assert
                assert_eq!(found, want, "{name} on {lane:?}");
            }
        }
    }

    #[test]
    fn a_choice_only_the_responses_format_has_leaves_no_undeclared_difference() {
        for (tool, choice) in super::own_format_choices() {
            // Mantle is not sent a list.
            let is_list = choice["type"] == "allowed_tools";
            for lane in LANES {
                if is_list && lane == AuthKind::BedrockMantle {
                    continue;
                }
                // Arrange
                let mut client = super::body_choosing(&tool, &choice);
                client["stream"] = json!(false);

                // Act
                let found = findings(&client, lane, |_| {});
                let tampered = findings(&client, lane, |sent| {
                    sent["tool_choice"] = json!("auto");
                });

                // Assert
                assert_eq!(found, Vec::<String>::new(), "{choice} on {lane:?}");
                assert!(
                    lane == AuthKind::BedrockMantle || !tampered.is_empty(),
                    "{choice} on {lane:?}: a changed choice is reported"
                );
            }
        }
    }

    /// Functions a client declares only inside an `additional_tools` item
    /// go to Mantle as a `tools` array the client never sent.
    #[test]
    fn mantle_tools_a_client_declared_only_inline_report_an_undeclared_entry_alone() {
        // Arrange
        let client = json!({"model": "m", "stream": false, "store": false, "input": [
            {"type": "additional_tools", "role": "developer",
             "tools": [super::ns_function("alpha_wait"), super::ns_function("beta_read")]},
            super::user_input_item()
        ]});
        let tool_findings = |tamper: fn(&mut Value)| -> Vec<String> {
            findings(&client, AuthKind::BedrockMantle, tamper)
                .into_iter()
                .filter(|f| f.contains(" /tools"))
                .collect()
        };

        // Act
        let as_sent = tool_findings(|sent| {
            assert_eq!(sent["tools"].as_array().map(Vec::len), Some(2), "{sent}");
        });
        let with_one_more = tool_findings(|sent| {
            let tools = sent["tools"].as_array_mut().expect("tools array");
            tools.push(super::ns_function("undeclared"));
        });

        // Assert
        assert_eq!(as_sent, Vec::<String>::new());
        assert_eq!(with_one_more, ["added /tools/2"]);
    }

    #[test]
    fn a_text_change_inside_array_content_is_reported() {
        for lane in LANES {
            // Arrange
            let client = pi_body();

            // Act: positive control for the rows above.
            let found = findings(&client, lane, |sent| {
                sent["input"][0]["content"][0]["text"] = json!("look it up again");
            });

            // Assert
            assert_eq!(found, ["changed /input/1/content/0/text"], "{lane:?}");
        }
    }

    #[test]
    fn a_message_item_with_empty_content_is_still_reported_missing() {
        let rows = [
            ("empty array", json!([])),
            ("null", Value::Null),
            ("empty string", json!("")),
        ];
        for (name, content) in rows {
            for lane in LANES {
                // Arrange: the egress drops the whole item, which stays a
                // finding; nothing is declared under it.
                let user = |text: &str| {
                    json!({"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": text}]})
                };
                let client = json!({"model": "m", "stream": false, "store": false, "input": [
                    user("hi"),
                    {"type": "message", "role": "assistant", "content": content},
                    user("again")
                ]});

                // Act
                let found = findings(&client, lane, |_| {});

                // Assert
                assert_eq!(found, ["missing /input/1"], "{name} on {lane:?}");
            }
        }
    }
}
