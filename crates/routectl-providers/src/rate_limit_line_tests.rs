//! Which level each lane's own line for a 429 has, over HTTP on every lane
//! and call: DEBUG when the request says its caller logs the 429, WARN
//! otherwise, with the same message and fields. A 503 is a WARN either way.

use std::sync::Arc;

use routectl_core::{
    ChatRequest, CloudProjectCache, Error, InMemoryProjectCache, Provider, StaticToken,
};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};
use tracing::Level;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use crate::bedrock::auth::resolve;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider};
use crate::gemini::{GeminiConfig, GeminiProvider};
use crate::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use crate::openai_responses::{AuthKind, OpenAiResponsesConfig};

const ID: &str = "lane";

#[derive(Clone, Copy, Debug)]
pub enum Lane {
    OpenAiCompat,
    OpenAiResponses,
    Anthropic,
    GeminiKey,
    GeminiCloudCode,
    BedrockInvoke,
    BedrockConverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Complete,
    Stream,
    Count,
}

const MESSAGES: &[Call] = &[Call::Complete, Call::Stream];
const ALL: &[Call] = &[Call::Complete, Call::Stream, Call::Count];

/// Each lane, the calls it dials the upstream for, its message for a 429 and
/// for a 503.
const LANES: [(Lane, &[Call], &str, &str); 7] = [
    (Lane::OpenAiCompat, MESSAGES, SHARED, SHARED),
    (Lane::OpenAiResponses, MESSAGES, SHARED, SHARED),
    (Lane::Anthropic, ALL, SHARED, SHARED),
    (Lane::GeminiKey, MESSAGES, SHARED, SHARED),
    (Lane::GeminiCloudCode, MESSAGES, SHARED, SHARED),
    (Lane::BedrockInvoke, ALL, BEDROCK, BEDROCK_5XX),
    (Lane::BedrockConverse, ALL, BEDROCK, BEDROCK_5XX),
];
const SHARED: &str = "upstream error";
const BEDROCK: &str = "bedrock upstream error";
const BEDROCK_5XX: &str = "bedrock upstream 5xx";

pub async fn provider(lane: Lane, base: String) -> Box<dyn Provider> {
    match lane {
        Lane::OpenAiCompat => Box::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new(
            ID, base, "k",
        ))),
        Lane::OpenAiResponses => {
            let mut cfg = OpenAiResponsesConfig::new(ID, "k");
            cfg.auth_kind = AuthKind::ApiKey;
            cfg.base_url = base;
            Box::new(provider_with_scratch_jar(cfg))
        }
        Lane::Anthropic => {
            let mut cfg = AnthropicApiConfig::new(ID, "k");
            cfg.base_url = base;
            Box::new(AnthropicApiProvider::new(cfg))
        }
        Lane::GeminiKey => {
            let mut cfg = GeminiConfig::new(ID, "k");
            cfg.base_url = base;
            Box::new(GeminiProvider::new(cfg))
        }
        Lane::GeminiCloudCode => {
            let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::with("proj"));
            let mut cfg = GeminiConfig::new_cloud_code(ID, Arc::new(StaticToken::new("t")), cache);
            cfg.base_url = base;
            Box::new(GeminiProvider::new(cfg))
        }
        Lane::BedrockInvoke => bedrock(BedrockApiShape::Invoke, &base).await,
        Lane::BedrockConverse => bedrock(BedrockApiShape::Converse, &base).await,
    }
}

async fn bedrock(api_shape: BedrockApiShape, base: &str) -> Box<dyn Provider> {
    let creds = BedrockCreds::BearerKey { key: "k".into() };
    let resolved = resolve(&creds, "us-east-1").await.expect("resolve");
    let cfg = BedrockConfig {
        id: ID.into(),
        region: "us-east-1".into(),
        model_id: "us.anthropic.claude-opus-5-5".into(),
        api_shape,
        creds,
        user_agent: None,
        header_extras: Vec::new(),
    };
    Box::new(
        BedrockProvider::new(cfg, resolved)
            .expect("canonical region")
            .with_runtime_origin_for_tests(base),
    )
}

/// The lane's own lines for an upstream answering `template`, the `message`
/// ones only, and the status of the error the call returned.
async fn lines(
    lane: Lane,
    call: Call,
    template: ResponseTemplate,
    caller_logs: bool,
    message: &str,
) -> (Option<u16>, Vec<CapturedEvent>) {
    tokio::task::yield_now().await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(&server)
        .await;
    let provider = provider(lane, server.uri()).await;
    let mut req = ChatRequest {
        model: "m".into(),
        messages: vec![routectl_core::test_utils::user_msg("hi")].into(),
        max_tokens: Some(16),
        ..Default::default()
    };
    req.routectl_internal.caller_logs_rate_limit = caller_logs;

    let (err, events) = with_capture(async {
        match call {
            Call::Complete => provider.complete(req).await.err(),
            Call::Stream => provider.stream(req).await.err(),
            Call::Count => provider.count_tokens(req).await.err(),
        }
    })
    .await;

    let status = match err {
        Some(Error::Upstream { status, .. }) => Some(status),
        _ => None,
    };
    let own = events.into_iter().filter(|e| e.message == message);
    (status, own.collect())
}

fn body(status: u16) -> Value {
    json!({"error": {"type": "t", "code": status, "message": "synthetic reason"}})
}

fn failing(status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(body(status))
}

#[tokio::test]
async fn a_429_is_a_warn_unless_the_caller_logs_it_on_every_lane_and_call() {
    for (lane, calls, message, message_5xx) in LANES {
        for &call in calls {
            let name = format!("{lane:?} {call:?}");

            let (status, alone) = lines(lane, call, failing(429), false, message).await;
            let (_, reported) = lines(lane, call, failing(429), true, message).await;
            let (_, other) = lines(lane, call, failing(503), true, message_5xx).await;

            assert_eq!(status, Some(429), "{name}");
            assert_eq!(alone.len(), 1, "{name}");
            assert_eq!(alone[0].level, Level::WARN, "{name}");
            assert_eq!(reported.len(), 1, "{name}");
            assert_eq!(reported[0].level, Level::DEBUG, "{name}");
            assert_eq!(reported[0].fields, alone[0].fields, "{name}");
            assert_eq!(alone[0].field("status"), Some("429"), "{name}");
            assert_eq!(other.len(), 1, "{name}: a 503");
            assert_eq!(other[0].level, Level::WARN, "{name}: a 503");
        }
    }
}

/// An error envelope inside a 200 body takes its status from `error.code`.
#[tokio::test]
async fn an_inline_429_in_a_2xx_body_follows_the_same_rule() {
    for (caller_logs, level) in [(false, Level::WARN), (true, Level::DEBUG)] {
        let inline = ResponseTemplate::new(200).set_body_json(body(429));

        let (status, own) = lines(
            Lane::OpenAiCompat,
            Call::Complete,
            inline,
            caller_logs,
            SHARED,
        )
        .await;

        assert_eq!(status, Some(429));
        assert_eq!(own.len(), 1, "caller_logs={caller_logs}");
        assert_eq!(own[0].level, level, "caller_logs={caller_logs}");
    }
}
