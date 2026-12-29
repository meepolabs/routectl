//! The order of the content blocks a Messages client gets, and what the next
//! upstream receives when the client sends that reply back as history.
//! Every request runs through the real `ingress_handle`. Upstreams are
//! loopback mocks; no test leaves the host.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::http::HeaderMap;
use routectl_core::{InMemoryProjectCache, Provider, StaticToken};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_providers::bedrock::auth::ResolvedCreds;
use routectl_providers::gemini::{GeminiConfig, GeminiProvider};
use routectl_providers::mantle::MantleAuth;
use routectl_providers::openai_compat::{
    HistoryReasoning, OpenAiCompatConfig, OpenAiCompatProvider, ReasoningDialect,
};
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use routectl_router::{AliasValue, Config, ResolvedModel, Router};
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
use crate::ingress::IngressAdapter;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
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
        Self::keeping(replies, None).await
    }

    /// As [`Self::with`], every model with `policy` as its `history_reasoning`.
    pub(super) async fn keeping(
        replies: impl IntoIterator<Item = (&'static str, ResponseTemplate)>,
        policy: Option<routectl_router::HistoryReasoning>,
    ) -> Self {
        let mut config = Config::default();
        config.retry.max_attempts = 1;
        Self::configured(replies, policy, config).await
    }

    /// The targets of `replies` as one fallback chain under the alias
    /// `alias`, with the default retries and no wait between them.
    pub(super) async fn chained<const N: usize>(
        alias: &str,
        replies: [(&'static str, ResponseTemplate); N],
    ) -> Self {
        let chain = replies.iter().map(|(target, _)| (*target).to_string());
        let mut config = Config::default();
        config
            .aliases
            .insert(alias.into(), AliasValue::Chain(chain.collect()));
        config.retry.initial_backoff_ms = 0;
        config.retry.jitter_ms = 0;
        Self::configured(replies, None, config).await
    }

    async fn configured(
        replies: impl IntoIterator<Item = (&'static str, ResponseTemplate)>,
        policy: Option<routectl_router::HistoryReasoning>,
        config: Config,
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
            let mut model = ResolvedModel::new(target, target, provider, upstream);
            model.history_reasoning = policy;
            models.insert(target.to_string(), Arc::new(model));
            upstreams.insert(target, server);
        }
        let mut router = Router::new(Arc::new(config));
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
        self.exchange(target, &body, AnthropicIngress).await
    }

    /// The bytes a Chat client gets for `messages`, whole or streamed.
    pub(super) async fn chat_client_bytes(
        &self,
        target: &str,
        messages: &Value,
        streamed: bool,
    ) -> Vec<u8> {
        let body = json!({"model": target, "max_tokens": 64, "messages": messages,
            "stream": streamed,
            "tools": [{"type": "function", "function": {
                "name": "look", "parameters": {"type": "object"}}}]});
        self.exchange(target, &body, OpenAiIngress).await
    }

    /// The bytes a Responses client gets for `input`, whole or streamed.
    pub(super) async fn responses_client_bytes(
        &self,
        target: &str,
        input: &Value,
        streamed: bool,
    ) -> Vec<u8> {
        let body = json!({"model": target, "input": input, "stream": streamed,
            "tools": [{"type": "function", "name": "look", "parameters": {"type": "object"}}]});
        self.exchange(target, &body, ResponsesIngress).await
    }

    /// The bytes `client` gets for `body` sent to `target`.
    pub(super) async fn exchange<A: IngressAdapter + 'static>(
        &self,
        target: &str,
        body: &Value,
        client: A,
    ) -> Vec<u8> {
        let (status, client) = self.answer(body, client).await;
        assert!(
            (200..300).contains(&status),
            "{target}: {status} {}",
            String::from_utf8_lossy(&client)
        );
        client
    }

    /// The status and bytes `client` gets for `body`, an error included.
    pub(super) async fn answer<A: IngressAdapter + 'static>(
        &self,
        body: &Value,
        client: A,
    ) -> (u16, Vec<u8>) {
        self.answer_to(json_headers(), body, client).await
    }

    /// As [`Self::answer`], for a request with `headers`.
    pub(super) async fn answer_to<A: IngressAdapter + 'static>(
        &self,
        headers: HeaderMap,
        body: &Value,
        client: A,
    ) -> (u16, Vec<u8>) {
        let resp = ingress_handle(
            Arc::clone(&self.state),
            headers,
            None,
            Ok(Bytes::from(body.to_string())),
            client,
        )
        .await;
        let status = resp.status().as_u16();
        let client = to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("client body");
        (status, client.to_vec())
    }

    /// How many requests `target`'s upstream received.
    pub(super) async fn calls(&self, target: &str) -> usize {
        self.upstreams[target]
            .received_requests()
            .await
            .expect("recording on")
            .len()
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
/// target whose name starts with `refusing-` is another of the same kind, and
/// one that ends with `-mantle` is that kind on Bedrock Mantle.
async fn provider(target: &str, origin: &str) -> (Arc<dyn Provider>, &'static str) {
    let kind = target.trim_start_matches("refusing-");
    let mantle = kind.ends_with("-mantle").then(|| MantleAuth {
        region: "us-east-1".into(),
        creds: ResolvedCreds::Bearer {
            key: "synthetic".into(),
        },
    });
    match kind.trim_end_matches("-mantle") {
        "chat" => {
            let mut cfg = OpenAiCompatConfig::new(target, origin, "synthetic");
            cfg.mantle = mantle;
            (Arc::new(OpenAiCompatProvider::new(cfg)), UPSTREAM)
        }
        "chat-keeping-reasoning" => {
            let mut cfg = OpenAiCompatConfig::new(target, origin, "synthetic");
            cfg.reasoning_dialect = ReasoningDialect::DeepSeek;
            cfg.history_reasoning = HistoryReasoning::Preserve;
            (Arc::new(OpenAiCompatProvider::new(cfg)), UPSTREAM)
        }
        "responses" => {
            let mut cfg = OpenAiResponsesConfig::new(target, "synthetic");
            cfg.auth_kind = if mantle.is_some() {
                AuthKind::BedrockMantle
            } else {
                AuthKind::ApiKey
            };
            cfg.mantle = mantle;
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
            cfg.mantle = mantle;
            (Arc::new(AnthropicApiProvider::new(cfg)), UPSTREAM)
        }
        "anthropic-login" => {
            let token = Arc::new(StaticToken::new("synthetic"));
            let mut cfg = AnthropicApiConfig::new_with_auth(target, token);
            cfg.base_url = origin.to_string();
            cfg.auth_kind = routectl_providers::anthropic_api::AuthKind::OauthBearer;
            cfg.client_identity = true;
            (Arc::new(AnthropicApiProvider::new(cfg)), UPSTREAM)
        }
        "invoke" => (
            bedrock(BedrockShape::Invoke, origin).await,
            BEDROCK_MODEL_ID,
        ),
        "converse" => (
            bedrock(BedrockShape::Converse, origin).await,
            BEDROCK_MODEL_ID,
        ),
        "gemini" => {
            let mut cfg = GeminiConfig::new(target, "synthetic");
            cfg.base_url = origin.to_string();
            (Arc::new(GeminiProvider::new(cfg)), GEMINI_MODEL_ID)
        }
        "cloud-code" => {
            let mut cfg = GeminiConfig::new_cloud_code(
                target,
                Arc::new(StaticToken::new("synthetic")),
                Arc::new(InMemoryProjectCache::new()),
            );
            cfg.base_url = origin.to_string();
            cfg.cloud_project_id = Some("synthetic-project".into());
            (Arc::new(GeminiProvider::new(cfg)), GEMINI_MODEL_ID)
        }
        other => panic!("no such target: {other}"),
    }
}

const GEMINI_MODEL_ID: &str = "gemini-2.5-pro";

async fn bedrock(shape: BedrockShape, origin: &str) -> Arc<dyn Provider> {
    Arc::new(bedrock_provider(shape, BEDROCK_MODEL_ID, origin).await)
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
