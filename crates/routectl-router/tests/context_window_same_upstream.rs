//! A context-window refusal a Responses upstream sends as an in-stream
//! `response.failed` event ends the walk for every chain entry on the same
//! upstream model id: the real Responses provider turns the event into the
//! 400 the router scopes to that id, so another account on the same model
//! is never dialed, and an entry on another upstream id still serves. When
//! every entry fails, the context-window refusal is the error returned.

#![cfg(feature = "openai-responses")]

use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_core::{ChatRequest, Message, MessageContent, Role};
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use routectl_router::{
    AliasValue, Config, Dispatched, ProviderEntry, ResolvedModel, RetryPolicy, Router,
    RouterOptions,
};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

const SOL: &str = "openai.gpt-5.6-sol";
const OTHER: &str = "openai.gpt-5.6-mini";

/// The message Bedrock Mantle sent in a `response.failed` event for an
/// oversized request, verbatim; the event carried no `code`.
const MANTLE_CONTEXT_WINDOW: &str =
    "Your input exceeds the context window of this model. Please adjust your input and try again.";

fn sse(kind: &str, response: &serde_json::Value) -> String {
    format!("data: {}\n\n", json!({"type": kind, "response": response}))
}

fn failed_sse() -> String {
    sse(
        "response.failed",
        &json!({"id": "resp_f", "object": "response", "status": "failed", "model": SOL,
                "error": {"message": MANTLE_CONTEXT_WINDOW}, "output": []}),
    )
}

fn completed_sse() -> String {
    sse(
        "response.completed",
        &json!({"id": "resp_ok", "object": "response", "status": "completed", "model": OTHER,
                "output": [{"type": "message", "id": "msg_1", "role": "assistant",
                            "content": [{"type": "output_text", "text": "pong"}]}],
                "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}),
    )
}

/// The cross-account reasoning rejection a Mantle account answered with,
/// verbatim.
const CROSS_ACCOUNT_REJECTION: &str = r#"{"error":{"code":"validation_error","message":"encrypted reasoning was created for a different account or provider","param":null,"type":"invalid_request_error"}}"#;

async fn rejecting(status: u16, body: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(status)
                .insert_header("content-type", "application/json")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

async fn upstream(body: String) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

async fn calls(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("captured requests")
        .len()
}

fn provider(id: &str, server: &MockServer) -> Arc<OpenAiResponsesProvider> {
    let mut cfg = OpenAiResponsesConfig::new(id, "test-key");
    cfg.auth_kind = AuthKind::ApiKey;
    cfg.base_url = server.uri();
    Arc::new(OpenAiResponsesProvider::new(cfg))
}

/// One chain entry: nickname, provider name, its upstream, the upstream id.
type Entry<'a> = (&'a str, &'a str, &'a MockServer, &'a str);

fn router(entries: &[Entry<'_>]) -> Router {
    let mut config = Config::default();
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for (nickname, provider_name, server, upstream_id) in entries {
        config.providers.insert(
            (*provider_name).into(),
            ProviderEntry::openai_responses(common::file_ref("k")),
        );
        models.insert(
            (*nickname).into(),
            Arc::new(ResolvedModel::new(
                *nickname,
                *provider_name,
                provider(provider_name, server),
                *upstream_id,
            )),
        );
    }
    config.aliases.insert(
        "chain".into(),
        AliasValue::Chain(entries.iter().map(|e| e.0.to_string()).collect()),
    );
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 3;
    retry.initial_backoff_ms = 1;
    retry.backoff_multiplier = 1.0;
    config.retry = retry;
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "chain".into(),
        max_tokens: Some(64),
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
    }
}

/// Chain: sol on account A (refuses in-stream for the context window), sol
/// on account B (would serve), sol again under a third nickname on account
/// A, then another model on account B. Two upstream calls: the refusal,
/// not retried, and the other model, which serves.
#[tokio::test]
#[serial_test::serial]
async fn an_in_stream_context_window_failure_skips_every_entry_on_the_same_upstream() {
    let jar_dir = tempfile::tempdir().expect("temp dir");
    let _jar = routectl_testkit::ScopedEnv::set(
        "ROUTECTL_COOKIE_FILE",
        jar_dir.path().join("cookies.json"),
    );
    let refusing = upstream(failed_sse()).await;
    let same_model_b = upstream(completed_sse()).await;
    let same_model_a_again = upstream(completed_sse()).await;
    let other_model = upstream(completed_sse()).await;
    let router = router(&[
        ("sol-account-a", "account-a", &refusing, SOL),
        ("sol-account-b", "account-b", &same_model_b, SOL),
        ("sol-account-a-2", "account-a-2", &same_model_a_again, SOL),
        ("mini-account-b", "account-b-mini", &other_model, OTHER),
    ]);

    let Dispatched { meta, result } = router
        .complete_with_options(request(), RouterOptions::new())
        .await;

    result.expect("the entry on another upstream id serves");
    assert_eq!(meta.served_provider.as_deref(), Some("account-b-mini"));
    assert_eq!(calls(&refusing).await, 1, "the refusal is not retried");
    assert_eq!(
        calls(&same_model_b).await,
        0,
        "same upstream, another account"
    );
    assert_eq!(
        calls(&same_model_a_again).await,
        0,
        "same upstream, another nickname"
    );
    assert_eq!(calls(&other_model).await, 1);
    assert_eq!(meta.attempt_count, 2, "two upstream dispatches in all");
}

/// Chain: sol on account A refuses in-stream for the context window, then
/// another upstream id on account B answers the cross-account 400. The
/// request returns the context-window refusal, as the 400 the client sees.
///
/// Mutation check: return the last recorded error -> red (the client gets
/// the cross-account rejection).
#[tokio::test]
#[serial_test::serial]
async fn an_exhausted_chain_returns_the_in_stream_context_window_failure() {
    let jar_dir = tempfile::tempdir().expect("temp dir");
    let _jar = routectl_testkit::ScopedEnv::set(
        "ROUTECTL_COOKIE_FILE",
        jar_dir.path().join("cookies.json"),
    );
    let refusing = upstream(failed_sse()).await;
    let cross_account = rejecting(400, CROSS_ACCOUNT_REJECTION).await;
    let router = router(&[
        ("sol-account-a", "account-a", &refusing, SOL),
        ("mini-account-b", "account-b", &cross_account, OTHER),
    ]);

    let Dispatched { result, .. } = router
        .complete_with_options(request(), RouterOptions::new())
        .await;

    assert_eq!(calls(&cross_account).await, 1, "the fallback was dialed");
    match result.expect_err("every entry fails") {
        routectl_core::Error::Upstream {
            status,
            body,
            upstream_code,
            ..
        } => {
            assert_eq!(status, 400);
            assert_eq!(upstream_code.as_deref(), Some("context_length_exceeded"));
            assert!(body.contains(MANTLE_CONTEXT_WINDOW), "{body}");
        }
        other => panic!("expected an upstream error, got {other:?}"),
    }
}
