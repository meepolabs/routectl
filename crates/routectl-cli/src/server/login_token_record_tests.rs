//! Every request path that uses a stored login's token carries the request's
//! token record: each provider that can hold a login, each surface, a stream
//! whose dispatch another task takes over, a pool and a chain that comes back
//! to its first login. The store fails a token use without a record, and the
//! upstream rejects the stored token, so each path also shows one renewal and
//! one retry.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_auth::{OAuthStore, SecretRef, SecretStore};
use routectl_core::{AuthRecovery, InMemoryProjectCache, TokenSource};
use routectl_providers::gemini::{GeminiConfig, GeminiProvider};
use routectl_router::{ResolvedModel, Router};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};
use tower::ServiceExt as _;

use super::AppState;
use crate::handlers;

const STORED: &str = "tok-stored";
const RENEWED: &str = "tok-renewed";
const LOGIN: &str = "oauth://test-loopback#a";
const UPSTREAM: &str = "claude-sonnet-4-6";

/// Longer than a stream's response waits for its dispatch before another task
/// takes the dispatch over.
const PAST_THE_GRACE: Duration = Duration::from_secs(10);

/// The upstream's rejection of a token, sent once `hold` is free.
#[derive(Default)]
struct Rejection {
    is_due: Notify,
    hold: Mutex<()>,
}

fn sse(events: &[Value]) -> Response {
    let body: String = events
        .iter()
        .map(|event| {
            event["type"].as_str().map_or_else(
                || format!("data: {event}\n\n"),
                |name| format!("event: {name}\ndata: {event}\n\n"),
            )
        })
        .collect();
    ([("content-type", "text/event-stream")], body).into_response()
}

fn anthropic_reply(is_streamed: bool) -> Response {
    let mut message = json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
        "usage": {"input_tokens": 1, "output_tokens": 1}
    });
    if !is_streamed {
        return axum::Json(message).into_response();
    }
    message["content"] = json!([]);
    message["stop_reason"] = Value::Null;
    sse(&[
        json!({"type": "message_start", "message": message}),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ])
}

fn chat_reply(is_streamed: bool) -> Response {
    let choice = |key: &str| json!({"index": 0, key: {"role": "assistant", "content": "ok"}, "finish_reason": "stop"});
    let reply = |object: &str, choice: Value| {
        json!({"id": "c-1", "object": object, "created": 0, "model": "m", "choices": [choice],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}})
    };
    if is_streamed {
        sse(&[reply("chat.completion.chunk", choice("delta"))])
    } else {
        axum::Json(reply("chat.completion", choice("message"))).into_response()
    }
}

fn responses_reply(is_streamed: bool) -> Response {
    let item = json!({"type": "message", "id": "m-1", "role": "assistant", "status": "completed",
        "content": [{"type": "output_text", "text": "ok", "annotations": []}]});
    let response = json!({"id": "r-1", "object": "response", "status": "completed", "model": "m",
        "output": [item], "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}});
    if is_streamed {
        sse(&[
            json!({"type": "response.output_item.added", "output_index": 0,
                "item": {"type": "message", "id": "m-1", "role": "assistant",
                    "status": "in_progress", "content": []}}),
            json!({"type": "response.content_part.added", "item_id": "m-1", "output_index": 0,
                "content_index": 0, "part": {"type": "output_text", "text": "", "annotations": []}}),
            json!({"type": "response.output_text.delta", "item_id": "m-1", "output_index": 0,
                "content_index": 0, "delta": "ok"}),
            json!({"type": "response.completed", "response": response}),
        ])
    } else {
        axum::Json(response).into_response()
    }
}

fn gemini_reply(is_streamed: bool, is_cloud_code: bool) -> Response {
    let reply = json!({"candidates": [{"content": {"parts": [{"text": "ok"}], "role": "model"},
            "finishReason": "STOP", "index": 0}],
        "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2},
        "modelVersion": "g", "responseId": "g-1"});
    let reply = if is_cloud_code {
        json!({"response": reply})
    } else {
        reply
    };
    if is_streamed {
        sse(&[reply])
    } else {
        axum::Json(reply).into_response()
    }
}

/// Rejects every token but the renewed one, then answers in the dialect of
/// the path.
async fn upstream(State(rejection): State<Arc<Rejection>>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    let path = head.uri.path().to_string();
    let header = |name: &str| {
        let value = head.headers.get(name)?.to_str().ok()?;
        Some(value.trim_start_matches("Bearer ").to_string())
    };
    let token = header("authorization").or_else(|| header("x-goog-api-key"));
    if token.as_deref() != Some(RENEWED) {
        rejection.is_due.notify_one();
        drop(rejection.hold.lock().await);
        let body = json!({"type": "error",
            "error": {"type": "authentication_error", "message": "unauthorized"}});
        return (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
    }
    let body = to_bytes(body, usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let is_streamed = body["stream"] == true || path.contains(":streamGenerateContent");
    match path.as_str() {
        path if path.ends_with("/count_tokens") => {
            axum::Json(json!({"input_tokens": 3})).into_response()
        }
        path if path.ends_with("/messages") => anthropic_reply(is_streamed),
        path if path.ends_with("/chat/completions") => chat_reply(is_streamed),
        path if path.ends_with("/responses") => responses_reply(is_streamed),
        path => gemini_reply(is_streamed, path.contains("v1internal")),
    }
}

/// Reads the login as the factory's own source does, for the one provider
/// whose host the factory pins away from a loopback upstream.
#[derive(Debug)]
struct LoginToken(SecretRef, Arc<StoreHandle>);

struct StoreHandle(Arc<OAuthStore>);

impl std::fmt::Debug for StoreHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoreHandle")
    }
}

#[async_trait::async_trait]
impl TokenSource for LoginToken {
    async fn token(&self) -> routectl_core::Result<String> {
        self.1.0.get(&self.0).await
    }
    async fn on_auth_failure(&self) -> routectl_core::Result<AuthRecovery> {
        self.1.0.on_auth_failure(&self.0).await
    }
    async fn on_credential_rejected(&self) -> routectl_core::Result<AuthRecovery> {
        self.1.0.on_credential_rejected(&self.0).await
    }
}

fn config_text(server: &str) -> String {
    let mut text = format!(
        "version = {}\n[retry]\nmax_attempts = 1\njitter_ms = 0\n",
        routectl_router::CURRENT_CONFIG_VERSION
    );
    let providers = [
        ("anthropic", "anthropic-messages", "bearer", LOGIN),
        (
            "sibling",
            "anthropic-messages",
            "bearer",
            "oauth://test-loopback#b",
        ),
        ("chat", "openai-chat", "bearer", LOGIN),
        ("responses", "openai-responses", "bearer", LOGIN),
        ("gemini", "gemini", "x-goog-api-key", LOGIN),
    ];
    for (name, format, auth, credential) in providers {
        text.push_str(&format!(
            "[providers.{name}]\nformat = \"{format}\"\nbase_url = \"{server}/v1\"\n\
             credential = \"{credential}\"\nauth = \"{auth}\"\n\
             [models.m-{name}]\nprovider = \"{name}\"\nupstream = \"{UPSTREAM}\"\n"
        ));
    }
    text + "[pools.both]\nmembers = [\"anthropic\", \"sibling\"]\n\
            [models.m-pool]\nprovider = \"both\"\nupstream = \"claude-sonnet-4-6\"\n\
            [aliases]\nm-chain = [\"m-anthropic\", \"m-chat\", \"m-anthropic\"]\n"
}

fn write_credentials(path: &Path) {
    let now = routectl_auth::oauth::unix_now();
    let record = json!({
        "access_token": STORED, "refresh_token": "rt-synthetic", "token_type": "Bearer",
        "expires_at_unix": now + 3600, "scopes": [], "obtained_at_unix": now,
        "account": {"email": null, "account_id": "acct-synthetic"}
    });
    let file = json!({"schema_version": 1, "providers": {
        "test-loopback#a": record, "test-loopback#b": record}});
    std::fs::write(path, serde_json::to_vec(&file).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// The ingress handlers over a real router and credentials store.
pub struct Daemon {
    pub app: axum::Router,
    token_endpoint: Arc<ScriptedRefreshFlow>,
    rejection: Arc<Rejection>,
    _dir: tempfile::TempDir,
}

impl Daemon {
    pub async fn start() -> Self {
        let rejection = Arc::new(Rejection::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let answers = axum::Router::new()
            .fallback(upstream)
            .with_state(rejection.clone());
        tokio::spawn(async move { axum::serve(listener, answers).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("credentials.json");
        write_credentials(&creds);
        let token_endpoint = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Mint(
            RENEWED.into(),
        )));
        let store = Arc::new(
            OAuthStore::open_with_scripted_refresh_for_tests(&creds, token_endpoint.clone())
                .await
                .unwrap(),
        );
        let mut config = routectl_router::parse_config(&config_text(&server)).unwrap();
        config.usage.db_path = dir.path().join("usage.db");
        let options = routectl_router::BuildOptions::new()
            .with_cookie_path_for_tests(dir.path().join("cookies.json"))
            .with_persist_cookie_jar(false);
        let built =
            routectl_router::build_resolved_models_reported(&config, store.clone(), options)
                .await
                .unwrap();
        assert!(built.failed.is_empty(), "{:?}", built.failed);
        let mut models = built.models;
        models.insert("m-cloud-code".into(), cloud_code_model(&server, &store));
        let mut router = Router::new(Arc::new(config));
        router.install_resolved_models(models);
        store.require_request_record_for_tests();

        let app = axum::Router::new()
            .route("/v1/messages", post(handlers::messages::messages))
            .route(
                "/v1/messages/count_tokens",
                post(handlers::messages_count_tokens::count_tokens),
            )
            .route(
                "/v1/chat/completions",
                post(handlers::chat_completions::chat_completions),
            )
            .route("/v1/responses", post(handlers::responses::responses))
            .with_state(AppState::for_test(Arc::new(ArcSwap::from_pointee(router))));
        Self {
            app,
            token_endpoint,
            rejection,
            _dir: dir,
        }
    }

    /// The status and body of one request.
    async fn send(&self, path: &str, body: &Value) -> (u16, String) {
        let answer = self.begin(path, body).await;
        (answer.status().as_u16(), text(answer).await)
    }

    /// The response to one request, its body unread.
    async fn begin(&self, path: &str, body: &Value) -> Response {
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    pub fn token_calls(&self) -> u32 {
        self.token_endpoint.post_count()
    }
}

async fn text(answer: Response) -> String {
    let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    String::from_utf8_lossy(&body).into_owned()
}

fn cloud_code_model(server: &str, store: &Arc<OAuthStore>) -> Arc<ResolvedModel> {
    let login = SecretRef::parse(LOGIN).unwrap();
    let token = LoginToken(login.clone(), Arc::new(StoreHandle(store.clone())));
    let project = Arc::new(InMemoryProjectCache::with("p-synthetic"));
    let mut config = GeminiConfig::new_cloud_code("cloud-code", Arc::new(token), project);
    config.base_url = server.to_string();
    let provider = Arc::new(GeminiProvider::new(config));
    let model = ResolvedModel::new("m-cloud-code", "gemini", provider, "g");
    Arc::new(model.with_auth_secret_ref(login))
}

fn messages(model: &str, is_streamed: bool) -> Value {
    json!({"model": model, "max_tokens": 16, "stream": is_streamed,
        "messages": [{"role": "user", "content": "hi"}]})
}

/// `(name, path, body)`.
fn rows() -> Vec<(String, &'static str, Value)> {
    let mut rows = Vec::new();
    for model in [
        "m-anthropic",
        "m-chat",
        "m-responses",
        "m-gemini",
        "m-cloud-code",
        "m-pool",
        "m-chain",
    ] {
        for is_streamed in [false, true] {
            rows.push((
                format!("{model}, streamed {is_streamed}"),
                "/v1/messages",
                messages(model, is_streamed),
            ));
        }
    }
    let mut count = messages("m-anthropic", false);
    count.as_object_mut().unwrap().remove("stream");
    rows.push(("token count".into(), "/v1/messages/count_tokens", count));
    for is_streamed in [false, true] {
        rows.push((
            format!("Chat client, streamed {is_streamed}"),
            "/v1/chat/completions",
            messages("m-anthropic", is_streamed),
        ));
        rows.push((
            format!("Responses client, streamed {is_streamed}"),
            "/v1/responses",
            json!({"model": "m-anthropic", "input": "hi", "stream": is_streamed}),
        ));
    }
    rows
}

#[tokio::test]
async fn every_request_path_carries_its_token_record() {
    for (name, path, body) in rows() {
        // Arrange
        let daemon = Daemon::start().await;

        // Act
        let (status, answer) = daemon.send(path, &body).await;

        // Assert
        assert_eq!((status, daemon.token_calls()), (200, 1), "{name}: {answer}");
        let is_served = answer.contains("ok") || answer.contains("input_tokens");
        assert!(is_served && !answer.contains("error"), "{name}: {answer}");
    }
}

#[tokio::test]
async fn a_dispatch_rejected_after_another_task_took_it_over_renews_its_login_once() {
    // Arrange
    let daemon = Daemon::start().await;
    let hold = daemon.rejection.hold.lock().await;
    let body = messages("m-anthropic", true);

    // Act: with the upstream's connection idle, the paused clock runs straight
    // to the end of the grace.
    let begun = tokio::time::timeout(PAST_THE_GRACE, async {
        tokio::join!(daemon.begin("/v1/messages", &body), async {
            daemon.rejection.is_due.notified().await;
            tokio::time::pause();
        })
    })
    .await;
    let (answer, ()) = begun.expect("no other task took the dispatch over: no response yet");
    tokio::time::resume();
    let calls_at_takeover = daemon.token_calls();
    drop(hold);
    let status = answer.status().as_u16();
    let answer = text(answer).await;

    // Assert
    assert_eq!(calls_at_takeover, 0, "rejected before the takeover");
    assert_eq!(
        (status, daemon.token_calls()),
        (200, 1),
        "the dispatch renews once, with its token record: {answer}"
    );
    assert!(
        answer.contains("ok") && !answer.contains("error"),
        "{answer}"
    );
}
