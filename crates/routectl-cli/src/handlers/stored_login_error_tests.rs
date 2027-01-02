//! A client error caused by a stored login ends with the words that send its
//! reader to `routectl doctor`, on every dialect, whole and streamed. The same
//! failure of any other credential does not, and nothing else about the two
//! differs: status, type, code, class, walk, breaker and logs are equal.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::{Bytes, to_bytes};
use axum::extract::State;
use futures::stream::BoxStream;
use routectl_core::failure_class::classify;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, EligibilityReason, Error, Provider, Result, TokenCount,
    UpstreamReason,
};
use routectl_router::{AliasValue, Config, ProviderEntry, ResolvedModel, Router, RouterOptions};

use super::*;
use crate::ingress::StreamErrorClass;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;

const DETAIL: &str = "no credentials for `p-internal#work`";

fn dialects() -> [(&'static str, &'static dyn IngressAdapter); 3] {
    [
        ("chat", &OpenAiIngress),
        ("messages and token counts", &AnthropicIngress),
        ("responses", &ResponsesIngress),
    ]
}

/// What a client reads of `err` as a whole reply: status and error object.
async fn whole(adapter: &dyn IngressAdapter, err: Error) -> (u16, Value) {
    let resp = map_error(adapter.error_envelope_shape(), err);
    let status = resp.status().as_u16();
    let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    (status, body["error"].clone())
}

/// The error object of the event that ends a stream failing with `err`.
fn streamed(adapter: &dyn IngressAdapter, err: &Error) -> Value {
    let mut state = adapter.new_stream_state(&StreamRequestContext::default());
    let message = sanitize_stream_error_for_client(err);
    let class = StreamErrorClass::from_error(err);
    adapter
        .render_error_eos(state.as_mut(), &message, &class)
        .iter()
        .filter_map(|ev| serde_json::from_str::<Value>(&ev.data).ok())
        .map(|payload| payload.get("response").cloned().unwrap_or(payload))
        .find_map(|payload| payload.get("error").filter(|e| e.is_object()).cloned())
        .expect("a terminal error event")
}

fn refused(reason: EligibilityReason, wait: Option<u64>, stored_login: bool) -> Error {
    Error::LocallyUnavailable {
        reason,
        retry_after: wait.map(Duration::from_secs),
        stored_login,
    }
}

fn upstream_401() -> Error {
    Error::upstream("p-internal", 401, r#"{"error":{"message":"bad token"}}"#)
        .with_upstream_reason(Some(UpstreamReason::CredentialInvalid))
}

#[tokio::test]
async fn only_an_error_caused_by_a_stored_login_ends_with_the_doctor_words() {
    use EligibilityReason::{AccountParked, BreakerOpen, CredentialUnusable};
    type Row = (&'static str, fn() -> Error, &'static str, &'static str);
    let rows: [Row; 10] = [
        (
            "login missing, unreadable or not renewed",
            || Error::StoredLogin(DETAIL.into()),
            "auth error: server-side credential resolution failed; run `routectl doctor` to see why",
            "upstream stream error; run `routectl doctor` to see why",
        ),
        (
            "login refused by its provider",
            || Error::Credential {
                detail: DETAIL.into(),
                reason: UpstreamReason::CredentialInvalid,
                parked_until_ms: None,
            },
            "auth error: server-side credential resolution failed (reason: credential-invalid); run `routectl doctor` to see why",
            "auth error: server-side credential resolution failed (reason: credential-invalid); run `routectl doctor` to see why",
        ),
        (
            "login unusable",
            || refused(CredentialUnusable, None, true),
            "no eligible target for this request (reason: credential_unusable); run `routectl doctor` to see why",
            "no eligible target for this request (reason: credential_unusable); run `routectl doctor` to see why",
        ),
        (
            "login parked",
            || refused(AccountParked, Some(30), true),
            "no eligible target for this request (reason: account_parked); retry after 30s; run `routectl doctor` to see why",
            "no eligible target for this request (reason: account_parked); retry after 30s; run `routectl doctor` to see why",
        ),
        (
            "another credential missing",
            || Error::Auth(DETAIL.into()),
            "auth error: server-side credential resolution failed",
            "upstream stream error",
        ),
        (
            "key unusable",
            || refused(CredentialUnusable, None, false),
            "no eligible target for this request (reason: credential_unusable)",
            "no eligible target for this request (reason: credential_unusable)",
        ),
        (
            "key parked",
            || refused(AccountParked, Some(30), false),
            "no eligible target for this request (reason: account_parked); retry after 30s",
            "no eligible target for this request (reason: account_parked); retry after 30s",
        ),
        (
            "breaker open",
            || refused(BreakerOpen, Some(30), false),
            "no eligible target for this request (reason: breaker_open); retry after 30s",
            "no eligible target for this request (reason: breaker_open); retry after 30s",
        ),
        (
            "the provider's own 401",
            upstream_401,
            "upstream error (HTTP 401): bad token (reason: credential-invalid)",
            "upstream stream error (HTTP 401): bad token (reason: credential-invalid)",
        ),
        (
            "configuration",
            || Error::Config(DETAIL.into()),
            "internal configuration error",
            "upstream stream error",
        ),
    ];
    for (name, err, expected_whole, expected_streamed) in rows {
        for (dialect, adapter) in dialects() {
            let (_, error) = whole(adapter, err()).await;
            assert_eq!(error["message"], expected_whole, "{name}, {dialect}, whole");

            let error = streamed(adapter, &err());
            assert_eq!(
                error["message"], expected_streamed,
                "{name}, {dialect}, streamed"
            );
        }
    }
}

/// Answers every call with the error it was built for.
struct Failing {
    error: fn() -> Error,
    calls: AtomicUsize,
}

impl Failing {
    fn new(error: fn() -> Error) -> Arc<Self> {
        Arc::new(Self {
            error,
            calls: AtomicUsize::new(0),
        })
    }

    fn fail(&self) -> Error {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.error)()
    }
}

#[async_trait]
impl Provider for Failing {
    fn id(&self) -> &'static str {
        "failing"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(Value::Null)
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(self.fail())
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(self.fail())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(self.fail())
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        Err(self.fail())
    }
}

/// `rendered` with the one difference the two variants may show, the variant's
/// name in a `Debug` rendering, removed.
fn without_variant_name(rendered: &str) -> String {
    rendered.replace("StoredLogin(", "Auth(")
}

/// Everything a walk over two targets, answering `first` and `second`, shows:
/// the error returned, the calls each took, the attempts counted, the state
/// of each breaker, and every log line.
async fn walked(surface: &str, first: fn() -> Error, second: fn() -> Error) -> Vec<String> {
    let mut config = Config::default();
    config.retry.max_attempts = 3;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    let providers = [Failing::new(first), Failing::new(second)];
    let mut models = BTreeMap::new();
    for (name, provider) in ["one", "two"].into_iter().zip(&providers) {
        let mut entry = ProviderEntry::anthropic_api("literal:k");
        entry.runtime.circuit_failures = Some(1);
        config.providers.insert(name.into(), entry);
        let provider = Arc::clone(provider) as Arc<dyn Provider>;
        models.insert(
            name.to_string(),
            Arc::new(ResolvedModel::new(name, name, provider, "up")),
        );
    }
    config.aliases.insert(
        "a".into(),
        AliasValue::Chain(vec!["one".into(), "two".into()]),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    let request = ChatRequest {
        model: "a".into(),
        ..Default::default()
    };

    let (ended, events) = routectl_testkit::with_capture(Box::pin(async {
        let opts = RouterOptions::new();
        match surface {
            "complete" => {
                let out = router.complete_with_options(request, opts).await;
                (out.result.err(), out.meta.attempt_count)
            }
            "stream" => {
                let out = router.stream_with_options(request, opts).await;
                (out.result.err(), out.meta.attempt_count)
            }
            _ => {
                let out = router.count_tokens_with_meta(request).await;
                (out.result.err(), out.meta.attempt_count)
            }
        }
    }))
    .await;

    let mut seen = vec![format!("{ended:?}")];
    seen.extend(
        providers
            .iter()
            .map(|p| format!("calls {}", p.calls.load(Ordering::SeqCst))),
    );
    seen.extend(
        router
            .status_targets(Instant::now())
            .iter()
            .map(|t| format!("{} {:?}", t.state_key, t.gate.circuit)),
    );
    seen.extend(
        events
            .iter()
            .map(|e| format!("{} {} {:?}", e.level, e.message, e.field("error"))),
    );
    seen.iter().map(|s| without_variant_name(s)).collect()
}

#[tokio::test]
async fn a_stored_login_failure_differs_from_any_other_auth_failure_only_in_the_client_text_and_on_token_counts()
 {
    let auth = || Error::Auth(DETAIL.into());
    let login = || Error::StoredLogin(DETAIL.into());
    let outage = || Error::upstream("p", 500, "down");
    let bad_request = || Error::upstream("p", 400, "odd");

    let readers = |err: &Error| {
        let class = StreamErrorClass::from_error(err);
        [
            ("display", err.to_string()),
            ("debug", without_variant_name(&format!("{err:?}"))),
            ("failure class", format!("{:?}", classify(err, None))),
            (
                "usage class",
                crate::handlers::usage_capture::error_class_of(err).to_string(),
            ),
            (
                "status and type",
                format!("{:?}", error_status_and_type(err)),
            ),
            (
                "stream type and code",
                format!(
                    "{} {} {}",
                    class.anthropic_type, class.openai_type, class.openai_code
                ),
            ),
            ("upstream reason", format!("{:?}", err.upstream_reason())),
            ("refusal reason", format!("{:?}", err.refusal_reason())),
        ]
    };
    assert_eq!(readers(&login()), readers(&auth()));

    for (dialect, adapter) in dialects() {
        let without_message = |(status, mut error): (u16, Value)| {
            error["message"].take();
            (status, error)
        };
        assert_eq!(
            without_message(whole(adapter, login()).await),
            without_message(whole(adapter, auth()).await),
            "{dialect}"
        );
    }
    let logged = |err: fn() -> Error| {
        routectl_testkit::capture_events(|| {
            let _resp = map_error(ErrorEnvelopeShape::OpenAi, err());
        })
        .into_iter()
        .map(|e| (e.level, e.message, e.fields))
        .collect::<Vec<_>>()
    };
    assert_eq!(logged(login), logged(auth));

    const MESSAGES: &[&str] = &["complete", "stream"];
    const EVERY: &[&str] = &["complete", "stream", "count"];
    type Walk = (
        &'static str,
        [fn() -> Error; 2],
        [fn() -> Error; 2],
        &'static [&'static str],
    );
    let walks: [Walk; 4] = [
        ("then an outage", [login, outage], [auth, outage], MESSAGES),
        ("after an outage", [outage, login], [outage, auth], EVERY),
        (
            "after a bad request",
            [bad_request, login],
            [bad_request, auth],
            EVERY,
        ),
        ("twice", [login, login], [auth, auth], MESSAGES),
    ];
    for (name, login_walk, auth_walk, surfaces) in walks {
        for surface in surfaces.iter().copied() {
            assert_eq!(
                walked(surface, login_walk[0], login_walk[1]).await,
                walked(surface, auth_walk[0], auth_walk[1]).await,
                "{name}, {surface}"
            );
        }
    }

    // A token count goes on past a stored login and ends at any other
    // credential failure.
    for (first, calls) in [
        (login as fn() -> Error, ["calls 1", "calls 1"]),
        (auth, ["calls 1", "calls 0"]),
    ] {
        assert_eq!(walked("count", first, outage).await[1..3], calls);
    }
}

const LABEL: &str = "label-synthetic-7f3a";
const PROVIDER_TEXT: &str = "provider-said-synthetic-9c1e";

fn labeled(variant: fn(String) -> Error) -> Error {
    variant(format!(
        "oauth refresh failed for `p#{LABEL}`: {PROVIDER_TEXT}"
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailsAt {
    /// Before the response head is sent.
    Once,
    /// After the response head, before any content.
    BeforeContent,
    AfterContent,
}

/// Fails with [`labeled`] of `variant` at `at`.
struct LabeledFailure {
    variant: fn(String) -> Error,
    at: FailsAt,
}

impl LabeledFailure {
    async fn fail(&self) -> Error {
        if self.at == FailsAt::BeforeContent {
            tokio::time::sleep(STREAM_EARLY_FLUSH_GRACE * 2).await;
        }
        labeled(self.variant)
    }
}

#[async_trait]
impl Provider for LabeledFailure {
    fn id(&self) -> &'static str {
        "labeled"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(Value::Null)
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(labeled(self.variant))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(self.fail().await)
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        use futures::StreamExt as _;
        if self.at != FailsAt::AfterContent {
            return Err(self.fail().await);
        }
        let content = ChatChunk {
            choices: vec![routectl_core::ChunkChoice {
                index: 0,
                delta: routectl_core::ChunkDelta {
                    content: Some("first content".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            ..Default::default()
        };
        Ok(futures::stream::iter([Ok(content), Err(labeled(self.variant))]).boxed())
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        Err(self.fail().await)
    }
}

/// Alias `a` on one target that answers with `failure`.
fn failing_state(failure: LabeledFailure) -> Arc<AppState> {
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config
        .providers
        .insert("p".into(), ProviderEntry::anthropic_api("literal:k"));
    config
        .aliases
        .insert("a".into(), AliasValue::Single("m".into()));
    let model = ResolvedModel::new("m", "p", Arc::new(failure) as Arc<dyn Provider>, "up");
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([("m".to_string(), Arc::new(model))]));
    AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)))
}

/// The real handler of each dialect, and of token counts, over `state`.
fn handlers(state: Arc<AppState>) -> axum::Router {
    axum::Router::new()
        .route(
            "/count",
            axum::routing::post(crate::handlers::messages_count_tokens::count_tokens),
        )
        .route(
            "/chat",
            axum::routing::post(|State(s): State<Arc<AppState>>, h: HeaderMap, b: Bytes| {
                ingress_handle(s, h, None, Ok(b), OpenAiIngress)
            }),
        )
        .route(
            "/messages",
            axum::routing::post(|State(s): State<Arc<AppState>>, h: HeaderMap, b: Bytes| {
                ingress_handle(s, h, None, Ok(b), AnthropicIngress)
            }),
        )
        .route(
            "/responses",
            axum::routing::post(|State(s): State<Arc<AppState>>, h: HeaderMap, b: Bytes| {
                ingress_handle(s, h, None, Ok(b), ResponsesIngress)
            }),
        )
        .with_state(state)
}

fn request_to(route: &str, stream: bool) -> axum::http::Request<axum::body::Body> {
    let body = if route == "/responses" {
        json!({"model": "a", "input": "hi", "stream": stream})
    } else {
        json!({"model": "a", "max_tokens": 16, "stream": stream,
               "messages": [{"role": "user", "content": "hi"}]})
    };
    axum::http::Request::post(route)
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap()
}

/// One request through the real handler of `route`: the whole answer (status,
/// headers and body as sent) and the log of the request.
async fn answered(route: &str, stream: bool, failure: LabeledFailure) -> (String, String) {
    let app = handlers(failing_state(failure));
    let request = request_to(route, stream);

    let (answer, events) = routectl_testkit::with_capture(Box::pin(async move {
        let resp = tower::ServiceExt::oneshot(app, request).await.unwrap();
        let head = format!("{} {:?}", resp.status().as_u16(), resp.headers());
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        format!("{head}\n{}", String::from_utf8(bytes.to_vec()).unwrap())
    }))
    .await;
    (answer, format!("{events:?}"))
}

/// The label is in the log of every failure but one after the first content,
/// whose log line holds the client's message and never the error.
#[tokio::test(start_paused = true)]
async fn the_whole_answer_holds_nothing_of_the_login_that_the_log_names() {
    use FailsAt::{AfterContent, BeforeContent, Once};
    const HINT: &str = "run `routectl doctor` to see why";
    let mut rows = vec![("/count", false, Once)];
    for route in ["/chat", "/messages", "/responses"] {
        rows.extend([
            (route, false, Once),
            (route, true, Once),
            (route, true, BeforeContent),
            (route, true, AfterContent),
        ]);
    }
    for (route, stream, at) in rows {
        for (variant, has_hint) in [
            (Error::StoredLogin as fn(String) -> Error, true),
            (Error::Auth, false),
        ] {
            let row = format!("{route} stream={stream} {at:?} login={has_hint}");

            let (answer, log) = answered(route, stream, LabeledFailure { variant, at }).await;

            assert_eq!(answer.contains(HINT), has_hint, "{row}: {answer}");
            let is_committed = answer.starts_with("200 ");
            assert_eq!(is_committed, at != Once, "{row}: {answer}");
            assert_eq!(
                answer.contains("first content"),
                at == AfterContent,
                "{row}: {answer}"
            );
            for secret in [LABEL, PROVIDER_TEXT] {
                assert!(!answer.contains(secret), "{row}: {answer}");
                assert_eq!(log.contains(secret), at != AfterContent, "{row}: {log}");
            }
        }
    }
}
