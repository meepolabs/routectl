//! Integration tests for the routectl axum server.
//!
//! Each test spins up a wiremock mock upstream and a routectl server bound to
//! 127.0.0.1:0 (OS-assigned port). Tests use `reqwest` to exercise the routes.

use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_router::{
    AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, ServerAuth, ServerConfig,
};
use routectl_testkit::ScopedEnv;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

mod helpers {
    use std::sync::Arc;

    use routectl_router::Config;
    use tokio::net::TcpListener;

    /// Bind to 127.0.0.1:0, spawn the server in a background tokio task,
    /// return the bound base URL (e.g. "http://127.0.0.1:54321") once
    /// `/health` responds.
    ///
    /// The config's usage DB is redirected to a unique per-process path
    /// (via `common::isolate_usage_db`) before serving so the now-live
    /// usage writer never touches the real `~/.config/routectl/usage.db`
    /// (the `UsageConfig` default). See `common::isolate_usage_db` for why
    /// that path is persistent / leaked rather than guarded.
    ///
    /// Readiness comes from `common::readiness::await_health` -- a
    /// successful `/health` response, never a fixed sleep.
    pub async fn spawn_test_server(config: Arc<Config>) -> String {
        let config = crate::common::isolate_usage_db(config);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        tokio::spawn(async move {
            routectl_cli::server::serve_on_listener(config, listener, None)
                .await
                .expect("server failed");
        });

        crate::common::readiness::await_health(&base_url).await;
        base_url
    }
}

// ---------------------------------------------------------------------------
// Config builder helpers
// ---------------------------------------------------------------------------

fn openai_compat_config(upstream_base: &str, provider_name: &str, alias: &str) -> Arc<Config> {
    let mut providers = BTreeMap::new();
    providers.insert(
        provider_name.to_string(),
        ProviderEntry::openai_compat(upstream_base, common::file_ref("test-key")),
    );

    let mut models = BTreeMap::new();
    models.insert(
        "gpt-4o".to_string(),
        ModelEntry::new(provider_name, "gpt-4o"),
    );

    let mut aliases = BTreeMap::new();
    aliases.insert(alias.to_string(), AliasValue::Single("gpt-4o".to_string()));

    Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    })
}

fn two_provider_config(first_base: &str, second_base: &str) -> Arc<Config> {
    let mut providers = BTreeMap::new();
    providers.insert(
        "first".to_string(),
        ProviderEntry::openai_compat(first_base, common::file_ref("test-key")),
    );
    providers.insert(
        "second".to_string(),
        ProviderEntry::openai_compat(second_base, common::file_ref("test-key")),
    );

    let mut models = BTreeMap::new();
    models.insert("first-gpt".to_string(), ModelEntry::new("first", "gpt-4o"));
    models.insert(
        "second-gpt".to_string(),
        ModelEntry::new("second", "gpt-4o"),
    );

    let mut aliases = BTreeMap::new();
    aliases.insert(
        "multi".to_string(),
        AliasValue::Chain(vec!["first-gpt".into(), "second-gpt".into()]),
    );

    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;

    Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry,
        models,
        ..Default::default()
    })
}

fn chat_response_body(model: &str, content: &str) -> Value {
    json!({
        "id": "chatcmpl-test-001",
        "object": "chat.completion",
        "model": model,
        "created": 1700000000_i64,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_tokens": 15
        }
    })
}

// ---------------------------------------------------------------------------
// GET /health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_returns_ok() {
    let config = openai_compat_config("http://127.0.0.1:1", "unused", "fast");
    let base = helpers::spawn_test_server(config).await;

    let resp = reqwest::get(format!("{base}/health")).await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");
    assert!(body["version"].is_string());
}

// ---------------------------------------------------------------------------
// GET /v1/models
// ---------------------------------------------------------------------------

/// An upstream id with a well-known published context window, which
/// `/v1/models` must never report: the window comes from config only.
const KNOWN_UPSTREAM: &str = "claude-sonnet-4-6";

/// The `[models.X] context_window` the windowed fixtures configure.
const CONFIGURED_WINDOW: u32 = 150_000;

/// An environment variable no test process sets, used to make a provider's
/// credential resolution fail so its models never reach the resolved table.
const UNSET_SECRET_VAR: &str = "ROUTECTL_TEST_DELIBERATELY_UNSET_SECRET";

#[tokio::test]
async fn models_lists_configured_aliases() {
    let config = openai_compat_config("http://127.0.0.1:1", "provider1", "my-alias");
    let base = helpers::spawn_test_server(config).await;

    let resp = reqwest::get(format!("{base}/v1/models")).await.unwrap();
    assert_eq!(resp.status(), 200);

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["object"], "list");

    let ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();

    assert!(ids.contains(&"my-alias"), "expected my-alias in {ids:?}");
}

#[tokio::test]
async fn models_includes_alias_keys_and_nicknames() {
    // /v1/models is the discovery endpoint; without listing the
    // identifiers routing actually accepts, operators get
    // misleading "model unavailable" answers. Pin that the endpoint
    // advertises every routable name in v0.6.0: alias keys (incl.
    // wire-string -> nickname mappings) AND the bare nicknames from
    // [models].
    let mut providers = BTreeMap::new();
    providers.insert(
        "p".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:1", common::file_ref("k")),
    );
    let mut models = BTreeMap::new();
    models.insert("fast-model".into(), ModelEntry::new("p", "gpt-4o"));
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".into(), AliasValue::Single("fast-model".into()));
    aliases.insert(
        "openai-renamed-id".into(),
        AliasValue::Single("fast-model".into()),
    );
    aliases.insert(
        "claude-some-release".into(),
        AliasValue::Single("fast-model".into()),
    );
    aliases.insert(
        "default-catch-all".into(),
        AliasValue::Single("fast-model".into()),
    );

    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });
    let base = helpers::spawn_test_server(config).await;
    let body: Value = reqwest::get(format!("{base}/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"fast"), "alias key missing: {ids:?}");
    assert!(
        ids.contains(&"openai-renamed-id"),
        "wire-string alias missing: {ids:?}"
    );
    assert!(
        ids.contains(&"claude-some-release"),
        "wire-string alias missing: {ids:?}"
    );
    assert!(
        ids.contains(&"default-catch-all"),
        "alias key missing: {ids:?}"
    );
    assert!(
        ids.contains(&"fast-model"),
        "model nickname missing: {ids:?}"
    );
}

/// Every `[models]` nickname is listed, whether or not an alias names it,
/// beside every routable alias key; the list holds nothing else.
#[tokio::test]
async fn models_lists_every_configured_nickname() {
    // Arrange
    let mut providers = BTreeMap::new();
    providers.insert(
        "p".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:1", common::file_ref("k")),
    );
    let mut models = BTreeMap::new();
    for (nickname, upstream) in [
        ("aliased", "gpt-4o"),
        ("staged", "gpt-4o-mini"),
        ("spare", "o3"),
    ] {
        models.insert(nickname.to_string(), ModelEntry::new("p", upstream));
    }
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".into(), AliasValue::Single("aliased".into()));
    aliases.insert("default".into(), AliasValue::Single("aliased".into()));
    let config = Arc::new(Config {
        providers,
        aliases,
        models,
        ..Default::default()
    });
    let base = helpers::spawn_test_server(config).await;

    // Act
    let body: Value = reqwest::get(format!("{base}/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Assert
    let mut ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data must be an array")
        .iter()
        .map(|e| e["id"].as_str().expect("id is a string"))
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["aliased", "fast", "spare", "staged"], "{body}");
}

/// The `context_length` of the `/v1/models` entry whose `id` is `id`.
/// `None` means the entry OMITS the key -- the contract's
/// window-is-unknown signal. The entry itself must exist; a missing one is
/// a broken fixture, not an outcome under test.
fn context_length_of(body: &Value, id: &str) -> Option<u32> {
    let entry = body["data"]
        .as_array()
        .expect("data must be an array")
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("the configured id `{id}` must be listed: {body}"));
    entry.get("context_length").map(|v| {
        u32::try_from(v.as_u64().expect("context_length must be a number"))
            .expect("context_length must fit u32")
    })
}

/// `context_length` is the resolved target's configured `context_window`,
/// and the key is OMITTED (never null, never 0) when the model configures
/// none, even on an upstream the baked catalog has a window for.
///
/// Both halves live in one test on purpose: the configured model is the
/// positive control for the omission assertion -- without it, a handler that
/// dropped the field entirely would satisfy the omission half vacuously.
///
/// Typed field assertions rather than a body snapshot: `created` is a
/// wall-clock stamp, so a snapshot of this payload could never be stable.
///
/// Runs on the real serve path with `XDG_CONFIG_HOME` pinned at an empty
/// tree, so no operator file is read. `serial_test::serial` is
/// non-negotiable: the pin mutates a process-global env var.
#[tokio::test]
#[serial_test::serial]
async fn models_reports_the_configured_context_window_and_omits_an_unset_one() {
    let xdg = tempfile::tempdir().unwrap();
    let _guard = ScopedEnv::set("XDG_CONFIG_HOME", xdg.path());

    let mut providers = BTreeMap::new();
    providers.insert(
        "anthropic".to_string(),
        ProviderEntry::anthropic_api(common::file_ref("test-key")),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "known-window".to_string(),
        ModelEntry::new("anthropic", KNOWN_UPSTREAM).with_context_window(CONFIGURED_WINDOW),
    );
    models.insert(
        "unknown-window".to_string(),
        ModelEntry::new("anthropic", KNOWN_UPSTREAM),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert(
        "known-alias".to_string(),
        AliasValue::Single("known-window".to_string()),
    );

    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });
    let base = helpers::spawn_test_server(config).await;
    let body: Value = reqwest::get(format!("{base}/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(
        context_length_of(&body, "known-window"),
        Some(CONFIGURED_WINDOW),
        "a configured window must surface as context_length: {body}"
    );
    // An alias resolves to its target's window through the same read.
    assert_eq!(
        context_length_of(&body, "known-alias"),
        Some(CONFIGURED_WINDOW),
        "an alias must report its resolved target's window: {body}"
    );
    assert_eq!(
        context_length_of(&body, "unknown-window"),
        None,
        "an unset window must OMIT the key -- never null, never 0: {body}"
    );
}

/// A model whose provider failed to build stays LISTED (discovery is
/// config-shaped: the operator wrote the entry and wants to see it) but
/// carries NO `context_length` (enrichment is servability-shaped: routectl
/// has no dispatch target to report a window off).
///
/// The healthy sibling with the same configured window is the positive
/// control: the omission on the unservable entry is caused by the failed
/// build and not by a missing window.
///
/// The unservable model is deliberately NOT referenced by any alias --
/// `build_router_from_config` refuses to start when a failed
/// model is reachable through `[aliases]`, so an aliased fixture could not
/// reach a serving `/v1/models` at all.
///
/// `serial_test::serial` + the `XDG_CONFIG_HOME` pin for the same reason as
/// the sibling window test: both mutate process-global env.
#[tokio::test]
#[serial_test::serial]
async fn models_lists_an_unservable_entry_without_a_context_length() {
    let xdg = tempfile::tempdir().unwrap();
    let _guard = ScopedEnv::set("XDG_CONFIG_HOME", xdg.path());

    let mut providers = BTreeMap::new();
    providers.insert(
        "healthy".to_string(),
        ProviderEntry::anthropic_api(common::file_ref("test-key")),
    );
    // Names a variable no test process sets, so credential resolution fails
    // and the provider never builds -- the cheapest reproduction of an
    // operator whose credential is absent in this environment.
    providers.insert(
        "unresolvable".to_string(),
        ProviderEntry::anthropic_api(format!("env://{UNSET_SECRET_VAR}")),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "servable".to_string(),
        ModelEntry::new("healthy", KNOWN_UPSTREAM).with_context_window(CONFIGURED_WINDOW),
    );
    models.insert(
        "unservable".to_string(),
        ModelEntry::new("unresolvable", KNOWN_UPSTREAM).with_context_window(CONFIGURED_WINDOW),
    );

    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });
    let base = helpers::spawn_test_server(config).await;
    let body: Value = reqwest::get(format!("{base}/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(
        context_length_of(&body, "servable"),
        Some(CONFIGURED_WINDOW),
        "positive control: the healthy sibling on this upstream must report the window: {body}"
    );
    // `context_length_of` panics when the id is absent, so this assertion
    // covers BOTH halves of the contract: still listed, no enrichment.
    assert_eq!(
        context_length_of(&body, "unservable"),
        None,
        "an entry whose provider failed to build must be listed with NO context_length: {body}"
    );
}

// ---------------------------------------------------------------------------
// POST /v1/chat/completions -- non-streaming
// ---------------------------------------------------------------------------

#[tokio::test]
async fn chat_completions_non_streaming_returns_response() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(chat_response_body("gpt-4o", "Hello from mock")),
        )
        .mount(&upstream)
        .await;

    let config = openai_compat_config(&upstream.uri(), "mock-provider", "fast");
    let base = helpers::spawn_test_server(config).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "Hello from mock");
}

// ---------------------------------------------------------------------------
// POST /v1/chat/completions -- streaming
// ---------------------------------------------------------------------------

#[tokio::test]
async fn chat_completions_streaming_returns_sse_events() {
    let sse_body = concat!(
        "data: {\"id\":\"s1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"s1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" there\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&upstream)
        .await;

    let config = openai_compat_config(&upstream.uri(), "mock-provider", "fast");
    let base = helpers::spawn_test_server(config).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);

    let text = resp.text().await.unwrap();
    // Must contain at least one data: line with JSON and a final [DONE].
    assert!(text.contains("data: "), "no SSE data lines in:\n{text}");
    assert!(
        text.contains("data: [DONE]"),
        "no [DONE] terminator in:\n{text}"
    );
}

// ---------------------------------------------------------------------------
// Bind safety: non-loopback without --unsafe-public must error (no bind)
// ---------------------------------------------------------------------------

#[test]
fn bind_safety_rejects_non_loopback_without_flag() {
    use routectl_cli::server::check_bind_safety;

    let result = check_bind_safety("0.0.0.0", false);
    assert!(
        result.is_err(),
        "expected error for 0.0.0.0 without unsafe_public"
    );

    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("non-loopback") || msg.contains("refusing"),
        "unexpected error message: {msg}"
    );
}

#[test]
fn bind_safety_accepts_loopback_without_flag() {
    use routectl_cli::server::check_bind_safety;

    assert!(check_bind_safety("127.0.0.1", false).is_ok());
    assert!(check_bind_safety("localhost", false).is_ok());
    assert!(check_bind_safety("::1", false).is_ok());
}

#[test]
fn bind_safety_allows_non_loopback_with_unsafe_public() {
    use routectl_cli::server::check_bind_safety;

    // Should not return error (may log a warning).
    assert!(check_bind_safety("0.0.0.0", true).is_ok());
}

// ---------------------------------------------------------------------------
// Fallback test: first provider 503 -> second provider 200
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fallback_to_second_provider_on_503() {
    let failing = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(503).set_body_string("service unavailable"))
        .mount(&failing)
        .await;

    let working = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(chat_response_body("gpt-4o", "fallback answer")),
        )
        .mount(&working)
        .await;

    let config = two_provider_config(&failing.uri(), &working.uri());
    let base = helpers::spawn_test_server(config).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "multi",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "fallback answer");
    assert!(
        body.get("routectl_provider").is_none(),
        "the served provider never reaches the client body: {body}"
    );
}

/// With no `[server]` key set, `x-routectl-disable-fallbacks: 1` pins the
/// request to the first chain entry: its 503 reaches the client and the
/// second provider is never called. The same request without the header
/// falls back (positive control that the chain would otherwise walk on).
#[tokio::test]
async fn disable_fallbacks_header_pins_the_request_with_no_config_key() {
    let failing = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(503).set_body_string("service unavailable"))
        .mount(&failing)
        .await;
    let working = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(chat_response_body("gpt-4o", "fallback answer")),
        )
        .mount(&working)
        .await;
    let config = two_provider_config(&failing.uri(), &working.uri());
    let base = helpers::spawn_test_server(config).await;
    let client = reqwest::Client::new();
    let send = |pinned: bool| {
        let mut req = client
            .post(format!("{base}/v1/chat/completions"))
            .json(&json!({
                "model": "multi",
                "messages": [{"role": "user", "content": "hi"}]
            }));
        if pinned {
            req = req.header("x-routectl-disable-fallbacks", "1");
        }
        req.send()
    };

    let pinned = send(true).await.unwrap();
    let pinned_status = pinned.status();
    let working_calls_after_pinned = working.received_requests().await.unwrap().len();
    let unpinned = send(false).await.unwrap();

    assert_ne!(pinned_status, 200, "the pinned request must not fall back");
    assert_eq!(
        working_calls_after_pinned, 0,
        "the second provider was called"
    );
    assert_eq!(
        unpinned.status(),
        200,
        "control: without the header it falls back"
    );
    assert_eq!(working.received_requests().await.unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// Error envelope: unknown alias -> 404
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unknown_alias_returns_404_error_envelope() {
    let config = openai_compat_config("http://127.0.0.1:1", "p", "fast");
    let base = helpers::spawn_test_server(config).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "does-not-exist",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 404);
    let body: Value = resp.json().await.unwrap();
    assert!(body["error"]["message"].is_string());
    assert_eq!(body["error"]["type"], "unknown_alias");
}

// ---------------------------------------------------------------------------
// Error envelope: malformed JSON body -> 400
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// `default` alias key: end-to-end ingress -> router -> provider
//
// The router unit tests in crates/routectl-router/tests/router.rs cover
// `Router::complete` directly. This test pins the WHOLE pipe: a real HTTP
// request hits the openai ingress, the router doesn't recognize the model,
// the configured `aliases.default` resolves to a known nickname, and the
// upstream actually receives the call. A future ingress refactor that
// consumes `req.model` before reaching the router would silently break
// the catch-all without this test catching it.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn chat_completions_unknown_model_routes_to_default_alias() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(chat_response_body("gpt-4o", "Hello from default")),
        )
        .mount(&upstream)
        .await;

    let mut providers = BTreeMap::new();
    providers.insert(
        "mock-provider".to_string(),
        ProviderEntry::openai_compat(upstream.uri(), common::file_ref("test-key")),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "fast-model".to_string(),
        ModelEntry::new("mock-provider", "gpt-4o"),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".to_string(), AliasValue::Single("fast-model".into()));
    aliases.insert(
        "default".to_string(),
        AliasValue::Single("fast-model".into()),
    );
    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });

    let base = helpers::spawn_test_server(config).await;

    // Wire `model` here is NOT in [aliases] and NOT a direct nickname.
    // It should land on the `default` alias and reach the mock upstream.
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "claude-some-future-release-2099",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "Hello from default"
    );
    assert!(
        body.get("routectl_provider").is_none(),
        "the served provider never reaches the client body: {body}"
    );
}

#[tokio::test]
async fn chat_completions_unknown_model_without_default_returns_error() {
    // No `default` alias configured. The router must still error
    // cleanly with UnknownAlias (not crash, not silently route
    // somewhere unexpected).
    let config = openai_compat_config("http://127.0.0.1:1", "mock-provider", "fast");
    let base = helpers::spawn_test_server(config).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "totally-unknown-model",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();

    // UnknownAlias maps to 404 in handlers/ingress_handle.rs. Pin the
    // exact code so a future change that makes this 503 (network) or
    // 500 (internal error) trips this test instead of silently passing.
    assert_eq!(
        resp.status(),
        404,
        "unknown model with no default alias must produce 404 (UnknownAlias)"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "unknown_alias");
}

#[tokio::test]
#[serial_test::serial]
async fn activated_inventory_never_synthesizes_routes() {
    // A fully-activated OAuth inventory (a seeded, unexpired anthropic
    // credential) must not leak into routing: with an EMPTY config (no
    // providers / models / aliases), /v1/models stays empty and a direct
    // dispatch still 404s UnknownAlias. Activation state lives on AppState
    // as a sibling of the router swap -- physically outside the Router the
    // dispatch path reads -- so it is unreachable from routing by
    // construction. This pins that guarantee end-to-end over the HTTP
    // surface.
    let xdg = tempfile::tempdir().unwrap();
    let _guard = ScopedEnv::set("XDG_CONFIG_HOME", xdg.path());

    // Seed <xdg>/routectl/credentials.json with a Present anthropic token so
    // the startup activation compute marks anthropic Activated.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let creds = json!({
        "schema_version": 1,
        "providers": {
            "anthropic": {
                "access_token": "activated-inventory-token",
                "refresh_token": "activated-inventory-refresh",
                "token_type": "Bearer",
                "expires_at_unix": now + 3600,
                "scopes": ["user:inference"],
                "obtained_at_unix": now
            }
        }
    });
    let creds_path = xdg.path().join("routectl").join("credentials.json");
    std::fs::create_dir_all(creds_path.parent().unwrap()).unwrap();
    std::fs::write(&creds_path, serde_json::to_vec_pretty(&creds).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    // Empty config: no providers, models, or aliases at all.
    let base = helpers::spawn_test_server(Arc::new(Config::default())).await;

    let client = reqwest::Client::new();

    // /v1/models lists ZERO entries -- activation synthesized no models.
    let models: Value = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        models["data"].as_array().map(Vec::len),
        Some(0),
        "activated inventory must not add any /v1/models entries: {models}"
    );

    // A direct dispatch still 404s UnknownAlias -- no ResolvedModel was
    // synthesized from the activated provider.
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        404,
        "an activated but unconfigured provider must not become routable"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "unknown_alias");
}

#[tokio::test]
async fn server_fails_startup_when_referenced_provider_cannot_build() {
    // A provider whose creds can't resolve is fine if no model
    // references it (the operator may have an unused-but-declared
    // provider in the TOML for environment variation). But once a
    // model entry points at it AND an alias chain references that
    // model, the misconfiguration must surface at startup -- not as
    // an `UnknownAlias` at first request time, hours after the
    // operator thought everything was healthy.
    use tokio::net::TcpListener;
    let mut providers = BTreeMap::new();
    providers.insert(
        "broken".into(),
        ProviderEntry::openai_compat(
            "http://127.0.0.1:1",
            "env://ROUTECTL_TEST_THIS_VAR_IS_NEVER_SET_F3",
        ),
    );
    let mut models = BTreeMap::new();
    models.insert("broken-gpt".into(), ModelEntry::new("broken", "gpt-4o"));
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".into(), AliasValue::Single("broken-gpt".into()));
    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let result = routectl_cli::server::serve_on_listener(config, listener, None).await;
    match result {
        Err(routectl_core::Error::Config(msg)) => {
            assert!(
                msg.contains("broken"),
                "error must name the failed provider; got: {msg}"
            );
            assert!(
                msg.contains("alias `fast`"),
                "error must name the affected alias; got: {msg}"
            );
        }
        Ok(()) => panic!("server must error when an alias references an unbuildable provider"),
        Err(other) => panic!("expected Error::Config, got: {other:?}"),
    }
}

/// The startup refusal for a routed provider whose `env://` reference does
/// not resolve, as `serve` reports it.
async fn startup_refusal_for_env_ref(var: &str) -> String {
    use tokio::net::TcpListener;
    let mut providers = BTreeMap::new();
    providers.insert(
        "envref".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:1", format!("env://{var}")),
    );
    let mut models = BTreeMap::new();
    models.insert("m".into(), ModelEntry::new("envref", "gpt-4o"));
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".into(), AliasValue::Single("m".into()));
    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    match routectl_cli::server::serve_on_listener(config, listener, None).await {
        Err(e) => e.to_string(),
        Ok(()) => panic!("serve must refuse a routed provider it cannot build"),
    }
}

const NOT_A_NAME: &str = "a value that is not an environment variable name";

#[tokio::test]
async fn serve_startup_refusal_never_prints_an_env_value_that_is_not_a_name() {
    let planted = format!("fake-not-a-name-{}", "SENTINEL0000");

    let msg = startup_refusal_for_env_ref(&planted).await;

    assert!(!msg.contains(&planted), "{msg}");
    assert!(msg.contains(NOT_A_NAME), "{msg}");
}

#[tokio::test]
async fn serve_startup_refusal_names_a_conforming_env_variable() {
    for name in [
        "ROUTECTL_TEST_CONFORMING_NAME_SERVE",
        "routectl_test_lowercase_name_serve",
    ] {
        let msg = startup_refusal_for_env_ref(name).await;

        assert!(msg.contains(name) && msg.contains("not set"), "{msg}");
        assert!(!msg.contains(NOT_A_NAME), "{msg}");
    }
}

#[tokio::test]
async fn server_starts_when_unbuildable_provider_is_unreferenced() {
    // Counterpart: an unused-but-declared provider whose creds
    // can't resolve must NOT block startup. This is the intended
    // partial-config workflow (multiple providers in TOML, only
    // some active in the current env).
    let mut providers = BTreeMap::new();
    providers.insert(
        "broken".into(),
        ProviderEntry::openai_compat(
            "http://127.0.0.1:1",
            "env://ROUTECTL_TEST_THIS_VAR_IS_NEVER_SET_F3",
        ),
    );
    providers.insert(
        "working".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:2", common::file_ref("test")),
    );
    let mut models = BTreeMap::new();
    // Only define a model on `working`; `broken` is unused.
    models.insert("working-gpt".into(), ModelEntry::new("working", "gpt-4o"));
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".into(), AliasValue::Single("working-gpt".into()));
    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });

    // Route through spawn_test_server so the (booted) usage writer is
    // isolated to a tempdir DB, not the real on-disk path.
    let base = helpers::spawn_test_server(config).await;

    // /health returns 200 -> server actually started despite the
    // unreferenced broken provider.
    let resp = reqwest::get(format!("{base}/health")).await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn server_starts_when_a_model_naming_an_unknown_provider_is_unreferenced() {
    // A model whose provider is in neither [providers] nor [pools] is
    // dropped as a failed entry at build time; with no alias or route
    // naming it, startup proceeds on the remaining models.
    let mut providers = BTreeMap::new();
    providers.insert(
        "working".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:2", common::file_ref("test")),
    );
    let mut models = BTreeMap::new();
    models.insert("working-gpt".into(), ModelEntry::new("working", "gpt-4o"));
    models.insert("orphan".into(), ModelEntry::new("ghost-provider", "gpt-4o"));
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".into(), AliasValue::Single("working-gpt".into()));
    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });

    let base = helpers::spawn_test_server(config).await;

    let resp = reqwest::get(format!("{base}/health")).await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn malformed_json_returns_400() {
    let config = openai_compat_config("http://127.0.0.1:1", "p", "fast");
    let base = helpers::spawn_test_server(config).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body("{not-valid-json}")
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "bad_request");
}

/// Pin the serde_json default 128-deep recursion limit at the ingress
/// boundary. A maliciously deep JSON body must produce a 400, NOT
/// stack-overflow the tokio worker. Regression guard for the
/// security-review observation that axum::Json -> serde_json::from_slice
/// has no explicit depth cap on routectl's side; if a future change
/// switches to a custom `Deserializer` config, this test fires.
#[tokio::test]
async fn deeply_nested_json_returns_400_not_panic() {
    let config = openai_compat_config("http://127.0.0.1:1", "p", "fast");
    let base = helpers::spawn_test_server(config).await;

    // 1000 nested arrays, well past serde_json's 128-deep default.
    let depth = 1000;
    let mut body = String::with_capacity(depth * 2 + 4);
    for _ in 0..depth {
        body.push('[');
    }
    body.push('1');
    for _ in 0..depth {
        body.push(']');
    }

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .expect("request did not panic the worker -- depth limit honored");

    // serde_json's recursion limit returns a parse error; axum wraps
    // that as 400.
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "bad_request");
}

// ---------------------------------------------------------------------------
// x-routectl-alias header overrides wire model on /v1/chat/completions
// ---------------------------------------------------------------------------

#[tokio::test]
async fn x_routectl_alias_header_overrides_model_on_chat_completions() {
    // Mirror of `x_routectl_alias_header_overrides_aliases_map` from the
    // Anthropic-ingress tests. Two model entries on the same wiremock,
    // distinguished by upstream wire-model id. The wire-string alias maps
    // `claude-opus-4-7-20251022` -> `opus-oc` (which resolves to
    // `gpt-4o-NEVER-CALLED`). The `x-routectl-alias: heavy` header MUST
    // take precedence and route to `haiku-oc` -> `gpt-4o-haiku`.
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(chat_response_body("gpt-4o-haiku", "alias answer")),
        )
        .mount(&upstream)
        .await;

    let mut providers = BTreeMap::new();
    providers.insert(
        "mock-oc".to_string(),
        ProviderEntry::openai_compat(upstream.uri(), common::file_ref("test-key")),
    );

    let mut models = BTreeMap::new();
    models.insert(
        "haiku-oc".to_string(),
        ModelEntry::new("mock-oc", "gpt-4o-haiku"),
    );
    models.insert(
        "opus-oc".to_string(),
        ModelEntry::new("mock-oc", "gpt-4o-NEVER-CALLED"),
    );

    let mut aliases = BTreeMap::new();
    // Wire-string alias: body `model` value points here and would route
    // to `gpt-4o-NEVER-CALLED` without the header override.
    aliases.insert(
        "claude-opus-4-7-20251022".to_string(),
        AliasValue::Single("opus-oc".into()),
    );
    // Named alias: the `x-routectl-alias` header points here and must win.
    aliases.insert("heavy".to_string(), AliasValue::Single("haiku-oc".into()));

    let config = Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });

    let base = helpers::spawn_test_server(config).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .header("x-routectl-alias", "heavy")
        .json(&json!({
            "model": "claude-opus-4-7-20251022",
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);

    let received = upstream.received_requests().await.expect("requests");
    let body: Value =
        serde_json::from_slice(&received[0].body).expect("upstream body parses as JSON");
    assert_eq!(
        body["model"].as_str(),
        Some("gpt-4o-haiku"),
        "header alias `heavy` -> `haiku-oc` should set upstream model to gpt-4o-haiku; \
         got {:?}",
        body["model"],
    );
}

// ---------------------------------------------------------------------------
// MITM anti-drift guard: `proxy::split::ANTHROPIC_INFERENCE_PATHS` is the
// single source of truth for which routes the MITM front-proxy classifies
// as Anthropic-dialect inference traffic. These two tests pin (a) every
// path in the const is actually served by `build_axum_router` (no 404s),
// and (b) the const equals its exact expected literal set -- so a change to
// either side is a deliberate, reviewed edit rather than silent drift.
// ---------------------------------------------------------------------------

#[test]
fn anthropic_inference_paths_matches_expected_literal_set() {
    let expected: &[&str] = &["/v1/messages", "/v1/messages/count_tokens", "/v1/models"];
    assert_eq!(
        routectl_cli::proxy::split::anthropic_inference_paths(),
        expected,
        "ANTHROPIC_INFERENCE_PATHS changed -- this must be a deliberate, reviewed edit \
         (the MITM split classifier depends on this exact set)"
    );
}

#[tokio::test]
async fn anthropic_inference_paths_are_all_served_by_build_axum_router() {
    let config = openai_compat_config("http://127.0.0.1:1", "provider1", "any-alias");
    let base = helpers::spawn_test_server(config).await;
    let client = reqwest::Client::new();

    for inference_path in routectl_cli::proxy::split::anthropic_inference_paths() {
        let url = format!("{base}{inference_path}");
        let resp = if *inference_path == "/v1/models" {
            client.get(&url).send().await.unwrap()
        } else {
            client
                .post(&url)
                .header("content-type", "application/json")
                .body("{}")
                .send()
                .await
                .unwrap()
        };
        assert_ne!(
            resp.status(),
            404,
            "path {inference_path} must be served by build_axum_router -- a 404 here means \
             ANTHROPIC_INFERENCE_PATHS has drifted from the routes routectl actually serves"
        );
    }
}

// ---------------------------------------------------------------------------
// Status subtree wiring: auth-exemption + host-allowlist scoping.
// ---------------------------------------------------------------------------

/// A config whose ingress `/v1/*` surface requires a listener token, so the
/// auth-exemption of `/status*` is observable against a live auth wall.
fn config_with_listener_auth(token: &str) -> Arc<Config> {
    let mut providers = BTreeMap::new();
    providers.insert(
        "p".to_string(),
        ProviderEntry::openai_compat("http://127.0.0.1:1", common::file_ref("test-key")),
    );
    let mut models = BTreeMap::new();
    models.insert("m".to_string(), ModelEntry::new("p", "gpt-4o"));
    let mut aliases = BTreeMap::new();
    aliases.insert("a".to_string(), AliasValue::Single("m".to_string()));

    Arc::new(Config {
        server: ServerConfig {
            auth: Some(ServerAuth {
                tokens: vec![common::file_ref(token)],
            }),
            ..ServerConfig::default()
        },
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    })
}

const STATUS_PATHS: &[&str] = &[
    "/status",
    "/status/usage",
    "/status/health",
    "/status/config",
    "/status/doctor",
    "/status/accounts",
    "/status/attention",
    "/status/models",
    "/status/problems",
];

#[tokio::test]
async fn status_subtree_requires_auth_when_tokens_configured() {
    let base = helpers::spawn_test_server(config_with_listener_auth("secret-token")).await;
    let client = reqwest::Client::new();

    // Every /status path is gated behind the SAME token layer as /v1 once
    // listener auth is configured: rejected without a token, served with one
    // (via either accepted header form).
    for path in STATUS_PATHS {
        let resp = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(
            resp.status(),
            401,
            "{path} must require a token when listener auth is configured"
        );

        let resp = client
            .get(format!("{base}{path}"))
            .header("x-api-key", "secret-token")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "{path} must be reachable with a valid x-api-key token"
        );

        let resp = client
            .get(format!("{base}{path}"))
            .header("Authorization", "Bearer secret-token")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "{path} must be reachable with a valid Bearer token"
        );
    }

    // The dashboard shell at `GET /` shares the status surface's auth gate:
    // rejected token-less, served with a valid token.
    let resp = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(
        resp.status(),
        401,
        "GET / (dashboard shell) must require a token when auth is configured"
    );
    let resp = client
        .get(format!("{base}/"))
        .header("x-api-key", "secret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "GET / must be reachable with a valid x-api-key token"
    );
    let resp = client
        .get(format!("{base}/"))
        .header("Authorization", "Bearer secret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "GET / must be reachable with a valid Bearer token"
    );

    // `/health` stays public even with listener auth configured: liveness
    // probes must not need a token.
    let resp = client.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(
        resp.status(),
        200,
        "/health must stay public when listener auth is configured"
    );

    // A /v1 route still rejects an unauthenticated request and serves an
    // authenticated one.
    let resp = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "/v1/* must still require a token when auth is configured"
    );
    let resp = client
        .get(format!("{base}/v1/models"))
        .header("x-api-key", "secret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "/v1/* must be reachable with a valid token"
    );
}

#[tokio::test]
async fn status_subtree_is_open_on_token_less_loopback() {
    // Token-less loopback dev path: no auth is mounted, so /status and the
    // dashboard shell stay reachable with no token.
    let base = helpers::spawn_test_server(openai_compat_config(
        "http://127.0.0.1:1",
        "provider1",
        "my-alias",
    ))
    .await;
    let client = reqwest::Client::new();

    for path in STATUS_PATHS {
        let resp = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(
            resp.status(),
            200,
            "{path} must be reachable token-less on a loopback bind with no tokens"
        );
    }

    let resp = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(
        resp.status(),
        200,
        "GET / must be reachable token-less on a loopback bind with no tokens"
    );
}

#[tokio::test]
async fn serve_refuses_non_loopback_bind_without_tokens() {
    // Pins the startup invariant that `status_requires_auth`'s non-loopback
    // clause relies on: a public bind with no tokens is refused outright.
    let config = common::isolate_usage_db(openai_compat_config(
        "http://127.0.0.1:1",
        "provider1",
        "my-alias",
    ));
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let result = routectl_cli::server::serve_on_listener(config, listener, None).await;
    assert!(
        result.is_err(),
        "serve must refuse a non-loopback bind when no tokens are configured"
    );
}

#[tokio::test]
#[serial_test::serial(status_host_403)]
async fn host_allowlist_rejects_a_foreign_host_on_status_and_on_tokenless_v1() {
    let base = helpers::spawn_test_server(openai_compat_config(
        "http://127.0.0.1:1",
        "provider1",
        "my-alias",
    ))
    .await;
    let client = reqwest::Client::new();

    // A disallowed Host to a status path is rejected with the status body.
    let resp = client
        .get(format!("{base}/status/health"))
        .header(reqwest::header::HOST, "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        403,
        "a disallowed Host to /status must be rejected"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "forbidden_host");

    // The SAME disallowed Host to a /v1 route is rejected too when no
    // listener token is configured, with the API format envelope instead.
    let resp = client
        .get(format!("{base}/v1/models"))
        .header(reqwest::header::HOST, "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        403,
        "a disallowed Host to a token-less /v1 route must be rejected"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "permission_error");

    // The default (loopback) Host is allowed on both surfaces.
    let resp = client
        .get(format!("{base}/status/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "loopback Host must be allowed on /status"
    );
    let resp = client
        .get(format!("{base}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "loopback Host must be allowed on /v1");

    // The dashboard shell at `GET /` inherits the SAME host allowlist as the
    // JSON: an off-allowlist Host is turned away at page load, and the
    // default loopback Host serves the shell.
    let resp = client
        .get(format!("{base}/"))
        .header(reqwest::header::HOST, "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        403,
        "a disallowed Host to GET / must be rejected"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["code"], "forbidden_host");

    let resp = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(resp.status(), 200, "loopback Host must be allowed on GET /");
}

// ---------------------------------------------------------------------------
// Ingress host check with no listener token. Driven over raw sockets so the
// request reaches hyper exactly as written: an absolute-form target and a
// repeated Host header are shapes reqwest cannot send.
// ---------------------------------------------------------------------------

mod ingress_host {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use routectl_router::{
        AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, ServerAuth, ServerConfig,
    };
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wiremock::matchers::{any, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::{common, helpers};

    const OPENAI_ALIAS: &str = "oa";
    const ANTHROPIC_ALIAS: &str = "an";
    const TOKEN: &str = "listener-token";

    /// Which API format envelope a route answers errors in.
    #[derive(Clone, Copy, Debug)]
    enum Format {
        OpenAi,
        Anthropic,
    }

    /// One `/v1` route, with a request body that reaches the upstream when
    /// served. `spends` is false only for the model list, which answers from
    /// the config.
    struct Route {
        method: &'static str,
        path: &'static str,
        body: Option<Value>,
        format: Format,
        spends: bool,
    }

    fn routes() -> Vec<Route> {
        let user = json!([{"role": "user", "content": "hi"}]);
        vec![
            Route {
                method: "GET",
                path: "/v1/models",
                body: None,
                format: Format::OpenAi,
                spends: false,
            },
            Route {
                method: "POST",
                path: "/v1/chat/completions",
                body: Some(json!({"model": OPENAI_ALIAS, "messages": user})),
                format: Format::OpenAi,
                spends: true,
            },
            Route {
                method: "POST",
                path: "/v1/messages",
                body: Some(json!({"model": ANTHROPIC_ALIAS, "max_tokens": 16, "messages": user})),
                format: Format::Anthropic,
                spends: true,
            },
            Route {
                method: "POST",
                path: "/v1/messages/count_tokens",
                body: Some(json!({"model": ANTHROPIC_ALIAS, "messages": user})),
                format: Format::Anthropic,
                spends: true,
            },
            Route {
                method: "POST",
                path: "/v1/responses",
                body: Some(json!({
                    "model": OPENAI_ALIAS,
                    "input": [{
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]
                    }]
                })),
                format: Format::OpenAi,
                spends: true,
            },
        ]
    }

    /// One openai-compat and one anthropic-api entry, both on `upstream`.
    fn config(upstream: &str, auth: Option<ServerAuth>) -> Arc<Config> {
        let mut providers = BTreeMap::new();
        providers.insert(
            "oa-p".to_string(),
            ProviderEntry::openai_compat(upstream, common::file_ref("test-key")),
        );
        providers.insert(
            "an-p".to_string(),
            ProviderEntry::anthropic_api(common::file_ref("test-key")).with_base_url(upstream),
        );
        let mut models = BTreeMap::new();
        models.insert("oa-m".to_string(), ModelEntry::new("oa-p", "gpt-4o"));
        models.insert(
            "an-m".to_string(),
            ModelEntry::new("an-p", "claude-haiku-4-5"),
        );
        let mut aliases = BTreeMap::new();
        aliases.insert(
            OPENAI_ALIAS.to_string(),
            AliasValue::Single("oa-m".to_string()),
        );
        aliases.insert(
            ANTHROPIC_ALIAS.to_string(),
            AliasValue::Single("an-m".to_string()),
        );
        Arc::new(Config {
            server: ServerConfig {
                auth,
                ..ServerConfig::default()
            },
            providers,
            aliases,
            retry: RetryPolicy::default(),
            models,
            ..Default::default()
        })
    }

    fn token_auth() -> Option<ServerAuth> {
        Some(ServerAuth {
            tokens: vec![common::file_ref(TOKEN)],
        })
    }

    /// An upstream that must never be called: `verify` fails on any hit.
    async fn untouchable_upstream() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        server
    }

    /// An upstream answering every spending route with a success.
    async fn answering_upstream() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages/count_tokens"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"input_tokens": 3})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "model": "claude-haiku-4-5",
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn",
                "stop_sequence": null,
                "usage": {"input_tokens": 5, "output_tokens": 1}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "chatcmpl-1",
                "object": "chat.completion",
                "created": 0,
                "model": "gpt-4o",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}
            })))
            .mount(&server)
            .await;
        server
    }

    async fn upstream_hits(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("request recording on")
            .len()
    }

    /// Status and body of a response read to EOF.
    struct RawResponse {
        status: u16,
        body: String,
    }

    impl RawResponse {
        fn json(&self) -> Value {
            serde_json::from_str(&self.body)
                .unwrap_or_else(|e| panic!("body is not JSON ({e}): {}", self.body))
        }
    }

    /// Send `route` to the server at `base` with `target` as the request
    /// target and one `Host` line per entry of `hosts`, written byte for byte.
    async fn send_raw(
        base: &str,
        route: &Route,
        target: &str,
        hosts: &[&str],
        extra: &[(&str, &str)],
    ) -> RawResponse {
        let addr = base.strip_prefix("http://").expect("http base url");
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect to routectl");
        let body = route
            .body
            .as_ref()
            .map(|b| serde_json::to_vec(b).unwrap())
            .unwrap_or_default();
        let mut head = format!("{} {target} HTTP/1.1\r\n", route.method);
        for host in hosts {
            head.push_str(&format!("Host: {host}\r\n"));
        }
        for (name, value) in extra {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if route.body.is_some() {
            head.push_str("Content-Type: application/json\r\n");
        }
        head.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ));
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").expect("response head");
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("no status line: {head}"));
        RawResponse {
            status,
            body: body.to_string(),
        }
    }

    /// The bound `127.0.0.1:<port>` of the server at `base`.
    fn bound(base: &str) -> &str {
        base.strip_prefix("http://").expect("http base url")
    }

    /// A 403 from the ingress host guard: the route's API format envelope,
    /// type `permission_error`, a message naming the fix, and no trace of
    /// the host the request claimed.
    fn assert_ingress_refusal(response: &RawResponse, route: &Route, case: &str) {
        assert_eq!(
            response.status, 403,
            "{case}: {} must be refused, got {}: {}",
            route.path, response.status, response.body
        );
        let body = response.json();
        match route.format {
            Format::OpenAi => assert!(
                body.get("type").is_none(),
                "{case}: {} answers the OpenAI envelope: {body}",
                route.path
            ),
            Format::Anthropic => assert_eq!(
                body["type"], "error",
                "{case}: {} answers the Anthropic envelope: {body}",
                route.path
            ),
        }
        assert_eq!(
            body["error"]["type"], "permission_error",
            "{case}: {}: {body}",
            route.path
        );
        let message = body["error"]["message"].as_str().expect("message string");
        assert!(
            message.contains("listener token") && message.contains("127.0.0.1"),
            "{case}: the message names the fix: {message}"
        );
        assert!(
            !response.body.contains("evil"),
            "{case}: the refusal echoed the claimed host: {}",
            response.body
        );
    }

    #[tokio::test]
    #[serial_test::serial(status_host_403)]
    async fn tokenless_v1_refuses_a_foreign_host_header_before_any_upstream_call() {
        // Arrange
        let upstream = untouchable_upstream().await;
        let base = helpers::spawn_test_server(config(&upstream.uri(), None)).await;

        for route in routes() {
            // Act
            let response = send_raw(&base, &route, route.path, &["evil.example:8787"], &[]).await;

            // Assert
            assert_ingress_refusal(&response, &route, "foreign Host");
        }
        upstream.verify().await;
    }

    #[tokio::test]
    #[serial_test::serial(status_host_403)]
    async fn tokenless_v1_refuses_a_foreign_absolute_form_target() {
        // Arrange
        let upstream = untouchable_upstream().await;
        let base = helpers::spawn_test_server(config(&upstream.uri(), None)).await;

        for route in routes() {
            // Act: the Host line is the bound address; only the target is foreign.
            let target = format!("http://evil.example{}", route.path);
            let response = send_raw(&base, &route, &target, &[bound(&base)], &[]).await;

            // Assert
            assert_ingress_refusal(&response, &route, "absolute-form target");
        }
        upstream.verify().await;
    }

    #[tokio::test]
    #[serial_test::serial(status_host_403)]
    async fn tokenless_v1_refuses_a_foreign_host_beside_a_loopback_host() {
        // Arrange
        let upstream = untouchable_upstream().await;
        let base = helpers::spawn_test_server(config(&upstream.uri(), None)).await;

        for route in routes() {
            for hosts in [
                [bound(&base), "evil.example"],
                ["evil.example", bound(&base)],
            ] {
                // Act
                let response = send_raw(&base, &route, route.path, &hosts, &[]).await;

                // Assert
                assert_ingress_refusal(&response, &route, &format!("two Hosts {hosts:?}"));
            }
        }
        upstream.verify().await;
    }

    #[tokio::test]
    async fn tokenless_v1_serves_loopback_names_on_any_port() {
        // Arrange
        let upstream = answering_upstream().await;
        let base = helpers::spawn_test_server(config(&upstream.uri(), None)).await;

        for host in ["127.0.0.1:9999", "localhost:1", "[::1]:2"] {
            for route in routes() {
                let before = upstream_hits(&upstream).await;

                // Act
                let response = send_raw(&base, &route, route.path, &[host], &[]).await;

                // Assert: served, and a spending route reached the upstream.
                assert_eq!(
                    response.status, 200,
                    "Host {host}: {} must be served: {}",
                    route.path, response.body
                );
                let expected = before + usize::from(route.spends);
                assert_eq!(
                    upstream_hits(&upstream).await,
                    expected,
                    "Host {host}: {} upstream calls",
                    route.path
                );
            }
        }
    }

    #[tokio::test]
    async fn with_a_listener_token_the_token_decides_not_the_host() {
        // Arrange
        let upstream = answering_upstream().await;
        let base = helpers::spawn_test_server(config(&upstream.uri(), token_auth())).await;
        let bearer = format!("Bearer {TOKEN}");

        for route in routes() {
            let before = upstream_hits(&upstream).await;

            // Act: a foreign Host with the token, then without it.
            let with_token = send_raw(
                &base,
                &route,
                route.path,
                &["evil.example:8787"],
                &[("Authorization", &bearer)],
            )
            .await;
            let without_token =
                send_raw(&base, &route, route.path, &["evil.example:8787"], &[]).await;

            // Assert
            assert_eq!(
                with_token.status, 200,
                "{} with a valid token must be served whatever the Host: {}",
                route.path, with_token.body
            );
            assert_eq!(
                without_token.status, 401,
                "{} without a token is refused by the token check: {}",
                route.path, without_token.body
            );
            assert_eq!(
                upstream_hits(&upstream).await,
                before + usize::from(route.spends),
                "{}: only the request with the token reaches the upstream",
                route.path
            );
        }
    }
}
