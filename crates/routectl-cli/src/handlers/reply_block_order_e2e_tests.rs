//! The order of the content blocks a Messages client gets, and what the next
//! upstream receives when the client sends that reply back as history.
//! Every request runs through the real `ingress_handle`. Upstreams are
//! loopback mocks; no test leaves the host.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use routectl_core::Provider;
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use routectl_router::{Config, ResolvedModel, RetryPolicy, Router};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ingress_handle::ingress_handle;
use super::reply_content_e2e_tests::{
    PARIS, TEXT, THOUGHT, chat_chunk, chat_whole, messages_body, messages_reply, received, request,
    text_block, tool_use_blocks,
};
use super::zero_detection_tests::{
    BEDROCK_MODEL_ID, BedrockShape, Ingress, UPSTREAM, anthropic_complete, anthropic_provider,
    bedrock_case, bedrock_provider, case, chat_provider, converse_complete, deepseek_model,
    json_headers, sse, sse_response,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::server::AppState;

fn paris_call() -> Value {
    json!({"id": "call_a", "type": "function",
           "function": {"name": "weather", "arguments": PARIS}})
}

/// A Chat reply of reasoning, text and one call.
fn reasoned_chat_reply(streamed: bool) -> ResponseTemplate {
    if !streamed {
        return chat_whole(
            json!({"role": "assistant", "reasoning_content": THOUGHT, "content": TEXT,
                   "tool_calls": [paris_call()]}),
            "tool_calls",
        );
    }
    let mut call = paris_call();
    call["index"] = json!(0);
    let frames = [
        chat_chunk(
            json!({"role": "assistant", "reasoning_content": THOUGHT}),
            None,
        ),
        chat_chunk(json!({"content": TEXT}), None),
        chat_chunk(json!({"tool_calls": [call]}), None),
        chat_chunk(json!({}), Some("tool_calls")),
    ];
    sse_response(sse(&frames, true))
}

/// A Chat upstream's reply opens with the thinking, then the text, then the
/// call, whether the client streams or not.
#[tokio::test]
async fn whole_and_streamed_replies_put_thinking_then_text_then_the_call() {
    let [paris, _] = tool_use_blocks();
    let expected = [
        json!({"type": "thinking", "thinking": THOUGHT}),
        text_block(),
        paris,
    ];
    for streamed in [false, true] {
        // Arrange
        let mut probe = case(
            "chat reply with reasoning",
            Ingress::Anthropic,
            request(Ingress::Anthropic, streamed),
            reasoned_chat_reply(streamed),
            chat_provider,
        );
        probe.model = deepseek_model;

        // Act
        let body = received(&probe).await;

        // Assert
        assert_eq!(
            messages_reply(&body, streamed).0,
            expected,
            "streamed={streamed}"
        );
    }
}

/// A whole reply from an upstream that speaks the Messages dialect keeps the
/// block order it was sent in, also when text sits between two calls.
#[tokio::test]
async fn a_whole_messages_upstream_reply_keeps_its_own_block_order() {
    let [paris, oslo] = tool_use_blocks();
    let blocks = [paris, text_block(), oslo];
    let upstream = || {
        ResponseTemplate::new(200).set_body_json(messages_body(&blocks, ("tool_use", Value::Null)))
    };
    let body = || request(Ingress::Anthropic, false);
    let rows = [
        case(
            "anthropic-api",
            Ingress::Anthropic,
            body(),
            upstream(),
            anthropic_provider,
        ),
        bedrock_case("invoke", BedrockShape::Invoke, body(), upstream()),
    ];
    for (lane, probe) in ["anthropic-api", "invoke"].into_iter().zip(&rows) {
        // Act
        let reply = received(probe).await;

        // Assert
        assert_eq!(messages_reply(&reply, false).0, blocks, "{lane}");
    }
}

// ---------------------------------------------------------------------------
// A reply sent back as history
// ---------------------------------------------------------------------------

/// One running gateway state with a target per upstream dialect, each on a
/// mock of its own.
pub(super) struct Session {
    state: Arc<AppState>,
    upstreams: BTreeMap<&'static str, MockServer>,
}

impl Session {
    pub(super) async fn start() -> Self {
        Self::with([
            (
                "chat",
                chat_whole(
                    json!({"role": "assistant", "content": TEXT, "tool_calls": [paris_call()]}),
                    "tool_calls",
                ),
            ),
            ("anthropic-api", anthropic_complete()),
            ("invoke", anthropic_complete()),
            ("converse", converse_complete()),
        ])
        .await
    }

    /// A gateway with one target per `(target, reply)`.
    pub(super) async fn with(
        replies: impl IntoIterator<Item = (&'static str, ResponseTemplate)>,
    ) -> Self {
        let mut upstreams = BTreeMap::new();
        let mut models = BTreeMap::new();
        for (target, reply) in replies {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(reply)
                .mount(&server)
                .await;
            let (provider, upstream) = provider(target, &server.uri()).await;
            let model = ResolvedModel::new(target, target, provider, upstream);
            models.insert(target.to_string(), Arc::new(model));
            upstreams.insert(target, server);
        }
        let mut retry = RetryPolicy::default();
        retry.max_attempts = 1;
        let mut router = Router::new(Arc::new(Config {
            retry,
            ..Default::default()
        }));
        router.install_resolved_models(models);
        let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
        Self {
            state: AppState::for_test(swap),
            upstreams,
        }
    }

    /// What a Messages client gets for `messages` sent to `target`.
    pub(super) async fn reply(&self, target: &str, messages: Value) -> Value {
        let client = self.client_bytes(target, messages, false).await;
        serde_json::from_slice(&client).expect("message")
    }

    /// The bytes of the reply to `messages`, whole or streamed.
    pub(super) async fn client_bytes(
        &self,
        target: &str,
        messages: Value,
        streamed: bool,
    ) -> Vec<u8> {
        let body = json!({"model": target, "max_tokens": 64, "messages": messages,
            "stream": streamed,
            "tools": [{"name": "weather", "input_schema": {"type": "object"}}]});
        let resp = ingress_handle(
            Arc::clone(&self.state),
            json_headers(),
            None,
            Ok(Bytes::from(body.to_string())),
            AnthropicIngress,
        )
        .await;
        let status = resp.status();
        let client = to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("client body");
        assert!(
            status.is_success(),
            "{target}: {status} {}",
            String::from_utf8_lossy(&client)
        );
        client.to_vec()
    }

    /// The one body `target`'s upstream received.
    pub(super) async fn upstream_body(&self, target: &str) -> Value {
        let received = self.upstreams[target]
            .received_requests()
            .await
            .expect("recording on");
        assert_eq!(received.len(), 1, "{target}");
        serde_json::from_slice(&received[0].body).expect("upstream body is JSON")
    }
}

/// `target`'s real provider aimed at `origin`, and its upstream model id. A
/// target whose name starts with `refusing-` is another of the same kind.
async fn provider(target: &str, origin: &str) -> (Arc<dyn Provider>, &'static str) {
    let bedrock = |shape| bedrock_provider(shape, BEDROCK_MODEL_ID, origin);
    match target.trim_start_matches("refusing-") {
        "chat" => {
            let cfg = OpenAiCompatConfig::new(target, origin, "synthetic");
            (Arc::new(OpenAiCompatProvider::new(cfg)), UPSTREAM)
        }
        "responses" => {
            let mut cfg = OpenAiResponsesConfig::new(target, "synthetic");
            cfg.auth_kind = AuthKind::ApiKey;
            cfg.base_url = origin.to_string();
            cfg.persist_cookie_jar = false;
            let scratch = tempfile::tempdir().expect("cookie scratch");
            let jar = scratch.path().join("cookies.json");
            let provider = OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, jar);
            (Arc::new(provider), UPSTREAM)
        }
        "anthropic-api" => {
            let mut cfg = AnthropicApiConfig::new(target, "synthetic");
            cfg.base_url = origin.to_string();
            (Arc::new(AnthropicApiProvider::new(cfg)), UPSTREAM)
        }
        "invoke" => (
            Arc::new(bedrock(BedrockShape::Invoke).await),
            BEDROCK_MODEL_ID,
        ),
        "converse" => (
            Arc::new(bedrock(BedrockShape::Converse).await),
            BEDROCK_MODEL_ID,
        ),
        other => panic!("no such target: {other}"),
    }
}

/// A client that sends a whole Chat-provider reply back unchanged, with the
/// call's result, keeps the assistant's text and call in the history each
/// Anthropic-family upstream receives.
#[tokio::test]
async fn an_echoed_chat_reply_keeps_its_text_and_call_on_every_anthropic_upstream() {
    // Arrange
    let session = Session::start().await;
    let ask = json!({"role": "user", "content": "hi"});
    let first = session.reply("chat", json!([ask])).await;
    let history = json!([
        ask,
        {"role": "assistant", "content": first["content"]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "call_a", "content": "19 C"}]},
    ]);
    let [paris, _] = tool_use_blocks();
    let messages_turn = json!([text_block(), paris]);
    let converse_turn = json!([
        {"text": TEXT},
        {"toolUse": {"toolUseId": "call_a", "name": "weather", "input": {"city": "Paris"}}},
    ]);

    // Act
    let mut echoed = Vec::new();
    for target in ["anthropic-api", "invoke", "converse"] {
        session.reply(target, history.clone()).await;
        let wire = session.upstream_body(target).await;
        echoed.push((target, wire["messages"][1].clone()));
    }

    // Assert
    let assistant = |content: &Value| json!({"role": "assistant", "content": content});
    assert_eq!(
        echoed,
        [
            ("anthropic-api", assistant(&messages_turn)),
            ("invoke", assistant(&messages_turn)),
            ("converse", assistant(&converse_turn)),
        ]
    );
}
