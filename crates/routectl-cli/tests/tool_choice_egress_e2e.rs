//! End-to-end coverage of the chained tool_choice path: a FLAT Responses
//! named-forcing tool_choice (`{"type":"function","name":X}`) arrives at
//! the `POST /v1/responses` ingress, is normalized to the canonical
//! nested form, and is then re-mapped by each egress.
//!
//! - Anthropic egress -> `{"type":"tool","name":X}`.
//! - openai-compat egress -> `{"type":"function","function":{"name":X}}`.
//!
//! Also covers a Chat client's freeform tool
//! (`{"type":"custom","custom":{"name":...}}`) sent to a Chat upstream: the
//! declaration, the call the model makes to it, and that call and its result
//! on the next turn.
//!
//! Every test drives the real axum server and a wiremock upstream. The
//! tool_choice tests check the choice on the body the upstream received; the
//! freeform tests check the tools and calls that reached the upstream or the
//! client.

use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, ServerConfig};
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

fn base_server() -> ServerConfig {
    ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        auth: None,
        ..Default::default()
    }
}

/// Flat Responses request body with a named-forcing tool_choice and a
/// matching function tool so the forcing choice has something to force.
fn flat_responses_body(model: &str) -> Value {
    json!({
        "model": model,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "weather?"}]
        }],
        "tools": [{
            "type": "function",
            "name": "get_weather",
            "parameters": {"type": "object", "properties": {}}
        }],
        "tool_choice": {"type": "function", "name": "get_weather"}
    })
}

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
// openai-compat egress: flat Responses tool_choice -> nested function shape
// ---------------------------------------------------------------------------

#[tokio::test]
async fn flat_responses_tool_choice_reaches_openai_compat_egress_as_nested_function() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_response_body()))
        .mount(&upstream)
        .await;

    let mut providers = BTreeMap::new();
    providers.insert(
        "openai-mock".to_string(),
        ProviderEntry::openai_compat(upstream.uri(), common::file_ref("test-key")),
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

    let config = Arc::new(Config {
        server: base_server(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });
    let base = helpers::spawn(config).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&flat_responses_body("mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let received = upstream.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let upstream_body: Value = serde_json::from_slice(&received[0].body).unwrap();

    assert_eq!(
        upstream_body["tool_choice"],
        json!({"type": "function", "function": {"name": "get_weather"}}),
        "openai-compat egress must emit the nested function shape: {upstream_body}"
    );
}

// ---------------------------------------------------------------------------
// Anthropic egress: flat Responses tool_choice -> {type:tool, name}
// ---------------------------------------------------------------------------

#[tokio::test]
async fn flat_responses_tool_choice_reaches_anthropic_egress_as_tool() {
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
    aliases.insert("mock-model".to_string(), AliasValue::Single("haiku".into()));

    let config = Arc::new(Config {
        server: base_server(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });
    let base = helpers::spawn(config).await;

    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(&flat_responses_body("mock-model"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let received = upstream.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let upstream_body: Value = serde_json::from_slice(&received[0].body).unwrap();

    assert_eq!(
        upstream_body["tool_choice"],
        json!({"type": "tool", "name": "get_weather"}),
        "Anthropic egress must emit the tool shape: {upstream_body}"
    );
}

// ---------------------------------------------------------------------------
// openai-compat egress: a Chat client's freeform tool
// ---------------------------------------------------------------------------

async fn spawn_gateway(upstream: &MockServer) -> String {
    let config = Arc::new(Config {
        server: base_server(),
        providers: BTreeMap::from([(
            "chat-mock".to_string(),
            ProviderEntry::openai_compat(upstream.uri(), common::file_ref("test-key")),
        )]),
        models: BTreeMap::from([(
            "mockmodel".to_string(),
            ModelEntry::new("chat-mock", "mock-model"),
        )]),
        aliases: BTreeMap::from([(
            "mock-model".to_string(),
            AliasValue::Single("mockmodel".into()),
        )]),
        retry: RetryPolicy::default(),
        ..Default::default()
    });
    helpers::spawn(config).await
}

fn completion(message: &Value, finish_reason: &str) -> ResponseTemplate {
    let mut body = openai_response_body();
    body["choices"][0]["message"] = message.clone();
    body["choices"][0]["finish_reason"] = json!(finish_reason);
    ResponseTemplate::new(200).set_body_json(body)
}

async fn upstream_replying(reply: ResponseTemplate) -> MockServer {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(reply)
        .mount(&upstream)
        .await;
    upstream
}

async fn post_chat(base: &str, body: &Value) -> (u16, String) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(body)
        .send()
        .await
        .expect("the gateway answers");
    let status = resp.status().as_u16();
    (status, resp.text().await.expect("a readable reply"))
}

async fn only_upstream_body(upstream: &MockServer) -> Value {
    let received = upstream.received_requests().await.expect("recording is on");
    assert_eq!(received.len(), 1, "one upstream request");
    serde_json::from_slice(&received[0].body).expect("a JSON body")
}

fn function_tool(name: &str) -> Value {
    json!({"type": "function", "function": {"name": name, "description": "d",
           "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}})
}

fn grammar_tool() -> Value {
    json!({
        "type": "custom",
        "custom": {
            "name": "run_query",
            "description": "Runs a caf\u{e9} query",
            "format": {
                "type": "grammar",
                "grammar": {"syntax": "lark", "definition": "start: \"select\" NAME"}
            }
        }
    })
}

fn text_tool_with_unknown_members() -> Value {
    json!({
        "type": "custom",
        "x_outer": {"nested": [1, null]},
        "custom": {"name": "write_note", "format": {"type": "text"}, "x_inner": [true]}
    })
}

fn chat_body(tools: &[Value]) -> Value {
    json!({
        "model": "mock-model",
        "messages": [{"role": "user", "content": "go"}],
        "tools": tools
    })
}

fn custom_call() -> Value {
    json!({"id": "call_1", "type": "custom",
           "custom": {"name": "run_query", "input": "select caf\u{e9}"}})
}

#[tokio::test]
async fn freeform_tools_reach_a_chat_upstream_unchanged_and_in_order_beside_other_tools() {
    // Arrange
    let ok = json!({"role": "assistant", "content": "ok"});
    let upstream = upstream_replying(completion(&ok, "stop")).await;
    let base = spawn_gateway(&upstream).await;
    let named_custom = json!({"type": "custom", "name": "named", "description": "d",
                              "input_schema": {"type": "object"}});
    let client = chat_body(&[
        function_tool("first"),
        grammar_tool(),
        named_custom,
        text_tool_with_unknown_members(),
        function_tool("last"),
    ]);

    // Act
    let (status, reply) = post_chat(&base, &client).await;

    // Assert
    assert_eq!(status, 200, "{reply}");
    let sent = only_upstream_body(&upstream).await;
    assert_eq!(
        sent["tools"],
        json!([
            function_tool("first"),
            grammar_tool(),
            {"type": "function", "function": {"name": "named", "description": "d",
                                              "parameters": {"type": "object"}}},
            text_tool_with_unknown_members(),
            function_tool("last"),
        ])
    );
}

#[tokio::test]
async fn a_freeform_call_reaches_the_client_and_its_result_reaches_the_upstream() {
    // Arrange
    let call = json!({"role": "assistant", "content": null, "tool_calls": [custom_call()]});
    let upstream = upstream_replying(completion(&call, "tool_calls")).await;
    let base = spawn_gateway(&upstream).await;
    let result = json!({"role": "tool", "tool_call_id": "call_1", "content": "3 rows"});
    let mut client = chat_body(&[grammar_tool()]);
    client["messages"] = json!([{"role": "user", "content": "go"}, call, result]);

    // Act
    let (status, reply) = post_chat(&base, &client).await;

    // Assert
    assert_eq!(status, 200, "{reply}");
    let reply: Value = serde_json::from_str(&reply).expect("a JSON reply");
    assert_eq!(
        reply["choices"][0]["message"]["tool_calls"],
        json!([custom_call()])
    );
    let sent = only_upstream_body(&upstream).await;
    assert_eq!(sent["messages"][1]["tool_calls"], json!([custom_call()]));
    assert_eq!(sent["messages"][2], result);
}

#[tokio::test]
async fn a_streamed_freeform_call_reaches_the_client() {
    // Arrange
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 0,
               "model": "mock-model",
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let events = [
        chunk(
            json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1",
                   "type": "custom", "custom": {"name": "run_query", "input": ""}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "custom": {"input": "select "}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "custom": {"input": "name"}}]}),
            Value::Null,
        ),
        chunk(json!({}), json!("tool_calls")),
    ];
    let sse: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .chain(["data: [DONE]\n\n".to_string()])
        .collect();
    let upstream =
        upstream_replying(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")).await;
    let base = spawn_gateway(&upstream).await;
    let mut client = chat_body(&[grammar_tool()]);
    client["stream"] = json!(true);

    // Act
    let (status, reply) = post_chat(&base, &client).await;

    // Assert
    assert_eq!(status, 200, "{reply}");
    let calls: Vec<Value> = reply
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter_map(|event| event.pointer("/choices/0/delta/tool_calls/0").cloned())
        .collect();
    assert_eq!(calls[0]["id"], "call_1", "{reply}");
    assert_eq!(calls[0]["type"], "custom", "{reply}");
    assert_eq!(calls[0]["custom"]["name"], "run_query", "{reply}");
    let input: String = calls
        .iter()
        .filter_map(|call| call["custom"]["input"].as_str())
        .collect();
    assert_eq!(input, "select name", "{reply}");
}
