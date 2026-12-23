//! The `store` and `include` members every openai-responses upstream
//! receives, end to end: a real daemon, real HTTP into each ingress, the real
//! router overlay merge, and the serialized body a loopback upstream recorded.
//!
//! In-crate because the router-injection seam is `cfg(test)` only; the
//! ChatGPT-OAuth and Bedrock Mantle carriers need it to aim a real provider at
//! the mock origin.

use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_providers::bedrock::auth::ResolvedCreds;
use routectl_providers::mantle::MantleAuth;
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use routectl_router::{
    AliasValue, Auth, Config, Format, ModelEntry, ProviderEntry, ResolvedModel, RetryPolicy, Router,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::wire_loss_daemon_tests::{Daemon, responses_stream};

const REGION: &str = "us-east-1";
const ENCRYPTED: &str = "reasoning.encrypted_content";
const ROUTES: [&str; 3] = ["/v1/chat/completions", "/v1/messages", "/v1/responses"];

/// The extras each layer sets for one row, and the `include` the upstream
/// must receive. Each layer that sets anything also names itself in
/// `service_tier`, so the recorded body shows which layer won the merge.
struct Case {
    name: &'static str,
    client: Option<Value>,
    provider: Option<Value>,
    model: Option<Value>,
    include: Option<Value>,
}

impl Case {
    fn winning_layer(&self) -> Option<&'static str> {
        let layers = [
            ("model", &self.model),
            ("provider", &self.provider),
            ("client", &self.client),
        ];
        layers
            .into_iter()
            .find_map(|(layer, extras)| extras.as_ref().map(|_| layer))
    }
}

fn tagged(layer: &str, extras: &Value) -> Value {
    let mut extras = extras.clone();
    extras["service_tier"] = json!(layer);
    extras
}

fn cases() -> Vec<Case> {
    let store = |value: bool| Some(json!({ "store": value }));
    let row = |name, client, provider, model| Case {
        name,
        client,
        provider,
        model,
        include: Some(json!([ENCRYPTED])),
    };
    vec![
        row("absent", None, None, None),
        row("client-true", store(true), None, None),
        row("client-false", store(false), None, None),
        row("provider-true", None, store(true), None),
        row("provider-false", None, store(false), None),
        row("model-true", None, None, store(true)),
        row("model-false", None, None, store(false)),
        row("provider-true-model-false", None, store(true), store(false)),
        row("provider-false-model-true", None, store(false), store(true)),
        Case {
            include: Some(json!(["message.output_text.logprobs"])),
            ..row(
                "explicit-include",
                None,
                None,
                Some(json!({"store": true, "include": ["message.output_text.logprobs"]})),
            )
        },
        Case {
            include: Some(json!(["message.output_text.logprobs"])),
            ..row(
                "client-explicit-include",
                Some(json!({"store": true, "include": ["message.output_text.logprobs"]})),
                None,
                None,
            )
        },
        // An empty array is honored by leaving the member off the wire.
        Case {
            include: None,
            ..row(
                "empty-include",
                None,
                None,
                Some(json!({"store": true, "include": []})),
            )
        },
    ]
}

/// The rows `auth_kind` can run. Config load refuses a provider-level `store`
/// on the AWS cloud, so no Mantle request carries one.
fn cases_for(auth_kind: AuthKind) -> Vec<Case> {
    cases()
        .into_iter()
        .filter(|case| auth_kind != AuthKind::BedrockMantle || case.provider.is_none())
        .collect()
}

fn test_key() -> String {
    ["responses", "store", "test", "key"].join("-")
}

fn provider(
    auth_kind: AuthKind,
    origin: &str,
    cookies: &std::path::Path,
) -> OpenAiResponsesProvider {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses:p", test_key());
    cfg.base_url = origin.to_owned();
    cfg.auth_kind = auth_kind;
    cfg.persist_cookie_jar = false;
    match auth_kind {
        AuthKind::ApiKey => {}
        AuthKind::ChatgptOauth => cfg.account_id = Some("acct".into()),
        AuthKind::BedrockMantle => {
            cfg.mantle = Some(MantleAuth {
                region: REGION.into(),
                creds: ResolvedCreds::Bearer { key: test_key() },
            });
        }
    }
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, cookies.join("chatgpt.json"))
}

fn entry(auth_kind: AuthKind, origin: &str) -> ProviderEntry {
    let key = crate::test_secret::file_ref(&test_key());
    if auth_kind == AuthKind::BedrockMantle {
        ProviderEntry::cloud_aws(Format::OpenaiResponses, REGION, key, Auth::Bearer)
    } else {
        ProviderEntry::openai_responses(key).with_openai_responses_base_url(origin)
    }
}

/// A daemon with one provider, model and alias per case, all named after it.
async fn spawn(auth_kind: AuthKind, origin: &str, cookies: &std::path::Path) -> Daemon {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let mut config = Config {
        retry,
        ..Default::default()
    };
    let mut resolved = BTreeMap::new();
    for case in cases_for(auth_kind) {
        let name = case.name.to_string();
        let mut entry = entry(auth_kind, origin);
        if let Some(extras) = &case.provider {
            entry = entry.with_payload_extras(tagged("provider", extras));
        }
        let mut model = ModelEntry::new(case.name, case.name);
        let mut target = ResolvedModel::new(
            case.name,
            case.name,
            Arc::new(provider(auth_kind, origin, cookies)),
            case.name,
        );
        if let Some(extras) = &case.model {
            let extras = tagged("model", extras);
            model = model.with_payload_extras(extras.clone());
            target = target.with_payload_extras(extras);
        }
        config.providers.insert(name.clone(), entry);
        config.models.insert(name.clone(), model);
        config
            .aliases
            .insert(format!("alias-{name}"), AliasValue::Single(name.clone()));
        resolved.insert(name, Arc::new(target));
    }
    let mut router = Router::new(Arc::new(config.clone()));
    router.install_resolved_models(resolved);
    Daemon::spawn(config, router).await
}

fn request_body(route: &str, case: &Case, stream: bool) -> Value {
    let mut body = json!({"model": format!("alias-{}", case.name), "stream": stream});
    if route == "/v1/responses" {
        body["input"] = json!([{"type": "message", "role": "user",
                                "content": [{"type": "input_text", "text": "hi"}]}]);
    } else {
        body["max_tokens"] = json!(16);
        body["messages"] = json!([{"role": "user", "content": "hi"}]);
    }
    if let Some(extras) = &case.client {
        let extras = tagged("client", extras);
        let extras = extras.as_object().expect("an object").clone();
        body.as_object_mut().expect("an object").extend(extras);
    }
    body
}

/// Send every row through every ingress, complete and streamed, and assert on
/// the one body the upstream received for each.
async fn every_upstream_body_sends_store_false(auth_kind: AuthKind) {
    // Arrange
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(responses_stream()),
        )
        .mount(&upstream)
        .await;
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let daemon = spawn(auth_kind, &upstream.uri(), cookies.path()).await;
    let client = reqwest::Client::new();
    let mut wrong = Vec::new();
    let mut sent = 0;

    for case in cases_for(auth_kind) {
        for route in ROUTES {
            for stream in [false, true] {
                // Act
                let resp = client
                    .post(format!("{}{route}", daemon.base_url))
                    .header("anthropic-version", "2023-06-01")
                    .json(&request_body(route, &case, stream))
                    .send()
                    .await
                    .expect("the daemon answers");
                let status = resp.status();
                let answer = resp.text().await.expect("the answer ends");
                assert!(status.is_success(), "{} {route}: {answer}", case.name);

                // Assert
                let received = upstream.received_requests().await.expect("recording");
                sent += 1;
                assert_eq!(received.len(), sent, "one upstream call per request");
                let body: Value =
                    serde_json::from_slice(&received[sent - 1].body).expect("upstream body json");
                let observed = json!({
                    "model": body["model"],
                    "service_tier": body["service_tier"],
                    "store": body.get("store"),
                    "include": body.get("include"),
                });
                let expected = json!({
                    "model": case.name,
                    "service_tier": case.winning_layer(),
                    "store": false,
                    "include": case.include,
                });
                if observed != expected {
                    wrong.push(format!("{route} stream={stream}: {observed} != {expected}"));
                }
            }
        }
    }
    daemon.shutdown().await;
    assert!(
        wrong.is_empty(),
        "{auth_kind:?}: {} of {sent} bodies differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[tokio::test]
async fn an_api_key_upstream_receives_store_false_from_every_ingress_and_layer() {
    every_upstream_body_sends_store_false(AuthKind::ApiKey).await;
}

#[tokio::test]
async fn a_chatgpt_login_upstream_receives_store_false_from_every_ingress_and_layer() {
    every_upstream_body_sends_store_false(AuthKind::ChatgptOauth).await;
}

#[tokio::test]
async fn a_bedrock_mantle_upstream_receives_store_false_from_every_ingress_and_layer() {
    every_upstream_body_sends_store_false(AuthKind::BedrockMantle).await;
}
