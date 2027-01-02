//! Which error an exhausted fallback walk returns: the most informative one
//! by failure class, the later one on a tie. Every target sits on its own
//! origin, and unless a test says otherwise on its own upstream id, so no
//! failure's exclusion hides a later target.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::stream::BoxStream;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result};
use routectl_testkit::with_capture;
use serde_json::{Value, json};

use super::super::{Router, RouterOptions};
use crate::config::{AliasValue, Config, ProviderEntry};
use crate::resolved::ResolvedModel;

const ALIAS: &str = "chain";

/// A 400 the openai-compat classifier lifts to an exceeded context window.
fn context_window() -> Error {
    openai_error(
        400,
        "invalid_request_error",
        Some("context_length_exceeded"),
        "too long",
    )
}

/// A 400 no classifier lifts: a plain bad request.
fn bad_request() -> Error {
    openai_error(400, "invalid_request_error", None, "malformed request")
}

fn server(status: u16) -> Error {
    openai_error(status, "server_error", None, "upstream unavailable")
}

fn openai_error(status: u16, kind: &str, code: Option<&str>, message: &str) -> Error {
    let body = json!({"error": {"type": kind, "code": code, "message": message}});
    Error::upstream_full(
        "scripted",
        status,
        body.to_string(),
        None,
        Some(kind.into()),
        code.map(Into::into),
    )
}

/// Two targets' answers, in chain order.
type Answers = [fn() -> Error; 2];

/// A target that answers every call with the same error.
struct Failing {
    answer: fn() -> Error,
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for Failing {
    fn id(&self) -> &'static str {
        "scripted"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("scripted", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err((self.answer)())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err((self.answer)())
    }
}

/// One openai-compat target per answer, each on its own origin and upstream
/// id, with no same-target retry.
fn chain(answers: &[fn() -> Error]) -> (Router, Vec<Arc<Failing>>) {
    chain_sending(answers, None)
}

/// As [`chain`], every target sending `upstream` when it is given.
fn chain_sending(answers: &[fn() -> Error], upstream: Option<&str>) -> (Router, Vec<Arc<Failing>>) {
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    let mut targets = Vec::new();
    for (idx, answer) in answers.iter().enumerate() {
        let name = format!("t{idx}");
        let entry: ProviderEntry = toml::from_str(&format!(
            "format = \"openai-chat\"\nbase_url = \"https://origin-{idx}.example.test/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n"
        ))
        .expect("valid provider entry");
        config.providers.insert(name.clone(), entry);
        let target = Arc::new(Failing {
            answer: *answer,
            calls: AtomicUsize::new(0),
        });
        models.insert(
            name.clone(),
            Arc::new(ResolvedModel::new(
                &name,
                &name,
                Arc::clone(&target) as Arc<dyn Provider>,
                upstream.map_or_else(|| format!("upstream-{idx}"), str::to_owned),
            )),
        );
        targets.push(target);
    }
    config.aliases.insert(
        ALIAS.into(),
        AliasValue::Chain((0..answers.len()).map(|idx| format!("t{idx}")).collect()),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    (router, targets)
}

fn request() -> ChatRequest {
    ChatRequest {
        model: ALIAS.into(),
        messages: vec![].into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

async fn exhausted(answers: &[fn() -> Error]) -> Error {
    let (router, targets) = chain(answers);
    let dispatched = router
        .complete_with_options(request(), RouterOptions::new())
        .await;
    for (idx, target) in targets.iter().enumerate() {
        assert_eq!(
            target.calls.load(Ordering::SeqCst),
            1,
            "target {idx} dialed once"
        );
    }
    dispatched.result.expect_err("every target fails")
}

fn status_and_body(err: &Error) -> (u16, &str) {
    match err {
        Error::Upstream { status, body, .. } => (*status, body.as_str()),
        other => panic!("expected an upstream error, got {other:?}"),
    }
}

/// Mutation check: return the last recorded error instead of the ranked one
/// -> red (the client gets the second target's bad request).
#[tokio::test]
async fn a_context_window_error_outranks_a_later_bad_request() {
    let err = exhausted(&[context_window, bad_request]).await;

    let (status, body) = status_and_body(&err);
    assert_eq!(status, 400);
    let Error::Upstream { body: expected, .. } = context_window() else {
        unreachable!("the fixture is an upstream error")
    };
    assert_eq!(body, expected, "the context-window body reaches the client");
}

#[tokio::test]
async fn a_bad_request_outranks_a_later_outage() {
    let err = exhausted(&[bad_request, || server(503)]).await;

    let (status, body) = status_and_body(&err);
    assert_eq!(status, 400);
    assert!(body.contains("malformed request"), "{body}");
}

/// Mutation check: keep the earlier error on an equal tier -> red (each row
/// returns its first status).
#[tokio::test]
async fn failures_of_one_tier_return_the_last_error() {
    let network = || Error::upstream("scripted", 0, "connection reset");
    let rows: [(&str, Answers, u16); 4] = [
        ("503 then 502", [|| server(503), || server(502)], 502),
        ("502 then 503", [|| server(502), || server(503)], 503),
        (
            "server error then network error",
            [|| server(500), network],
            0,
        ),
        (
            "network error then server error",
            [network, || server(500)],
            500,
        ),
    ];
    for (name, answers, expected) in rows {
        let err = exhausted(&answers).await;
        assert_eq!(status_and_body(&err).0, expected, "{name}");
    }
}

/// The exhausted-chain WARN names the error the request returns, which here
/// is the first target's, not the last target's that it reports in `error`.
#[tokio::test]
async fn the_exhausted_chain_warn_names_the_returned_error() {
    let (router, _targets) = chain(&[context_window, || server(503)]);

    let (_dispatched, events) = with_capture(Box::pin(
        router.complete_with_options(request(), RouterOptions::new()),
    ))
    .await;

    let event = events
        .iter()
        .find(|e| e.message.starts_with("chain exhausted"))
        .expect("the exhausted-chain WARN");
    assert_eq!(event.field("returned_class"), Some("context_window"));
    assert_eq!(event.field("returned_status"), Some("Some(400)"));
    assert_eq!(event.field("returned_from"), Some("earlier_attempt"));
}

/// A context-window failure excludes every later entry sending the same
/// upstream id, so the walk ends on the first target: the WARN for it is the
/// exhausted-chain line naming the returned error, never "fallback to next".
///
/// Mutation check: decide the WARN on whether the chain has a later index
/// -> red (the first target logs "fallback to next").
#[tokio::test]
async fn a_same_upstream_exclusion_of_every_later_entry_logs_the_exhausted_chain_warn() {
    let (router, targets) = chain_sending(
        &[
            context_window,
            context_window,
            context_window,
            context_window,
        ],
        Some("shared-upstream"),
    );

    let (dispatched, events) = with_capture(Box::pin(
        router.complete_with_options(request(), RouterOptions::new()),
    ))
    .await;

    let calls: Vec<usize> = targets
        .iter()
        .map(|target| target.calls.load(Ordering::SeqCst))
        .collect();
    assert_eq!(calls, [1, 0, 0, 0], "only the first entry is dialed");
    assert_eq!(
        status_and_body(&dispatched.result.expect_err("no entry serves")).0,
        400
    );
    let fallback = events
        .iter()
        .filter(|e| e.message == "fallback to next")
        .count();
    assert_eq!(fallback, 0, "no fallback WARN when nothing is left to dial");
    let exhausted: Vec<_> = events
        .iter()
        .filter(|e| e.message.starts_with("chain exhausted"))
        .collect();
    assert_eq!(exhausted.len(), 1, "one exhausted-chain WARN");
    let event = exhausted[0];
    assert_eq!(event.field("provider"), Some("t0"));
    assert_eq!(event.field("returned_class"), Some("context_window"));
    assert_eq!(event.field("returned_status"), Some("Some(400)"));
    assert_eq!(event.field("returned_from"), Some("this_attempt"));
}

/// Walks over the real egresses: an anthropic-api target dialing a mock
/// origin that answers with an error status or too late, and an openai-responses target
/// whose request translation refuses a user `image_url` that is not an
/// object, before it dials its own mock origin. Every target has its own
/// origin, so no exclusion hides a later one.
#[cfg(feature = "openai-responses")]
mod pre_dial_refusal {
    use std::collections::BTreeMap;
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use routectl_core::{ChatRequest, Error, Provider};
    use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
    use routectl_providers::openai_responses::{AuthKind, OpenAiResponsesConfig};
    use routectl_testkit::{CapturedEvent, with_capture};
    use serde_json::json;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::super::{Router, RouterOptions};
    use crate::config::{AliasValue, Config, ProviderEntry, ProviderRuntimePolicy};
    use crate::cookie_jar_test_support::ScratchJar;
    use crate::resolved::ResolvedModel;

    const ALIAS: &str = "walk";
    const TIMEOUT_MS: u64 = 300;
    /// Long past [`TIMEOUT_MS`].
    const LATE: Duration = Duration::from_mins(1);
    const CREDENTIAL: &str = "test-key";
    const CLIENT_TEXT: &str = "describe";

    /// What one chain entry does with the request.
    #[derive(Clone, Copy)]
    enum Leg {
        /// Dials its origin, which answers with this status.
        Dialed(u16),
        /// Dials its origin, which answers after the attempt's deadline.
        TimesOut,
        /// Refuses the request before dialing its origin.
        Refuses,
    }

    struct Walk {
        router: Router,
        origins: Vec<MockServer>,
        _jar: ScratchJar,
    }

    async fn origin_answering(status: u16, delay: Duration) -> MockServer {
        let kind = if status == 400 {
            "invalid_request_error"
        } else {
            "api_error"
        };
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_delay(delay)
                    .set_body_json(json!({
                        "type": "error",
                        "error": {"type": kind, "message": format!("synthetic upstream {status}")}
                    })),
            )
            .mount(&server)
            .await;
        server
    }

    fn provider_for(
        leg: Leg,
        name: &str,
        base_url: &str,
        jar: &ScratchJar,
    ) -> (ProviderEntry, Arc<dyn Provider>) {
        match leg {
            Leg::Dialed(_) | Leg::TimesOut => {
                let deadline_ms = matches!(leg, Leg::TimesOut).then_some(TIMEOUT_MS);
                let runtime = ProviderRuntimePolicy {
                    request_timeout_ms: deadline_ms,
                    stream_first_byte_timeout_ms: deadline_ms,
                    ..Default::default()
                };
                let mut cfg = AnthropicApiConfig::new(name, CREDENTIAL);
                cfg.base_url = base_url.to_string();
                (
                    ProviderEntry::anthropic_api("env://TEST_KEY")
                        .with_base_url(base_url)
                        .with_runtime(runtime),
                    Arc::new(AnthropicApiProvider::new(cfg)),
                )
            }
            Leg::Refuses => {
                let base_url = format!("{base_url}/v1");
                let mut cfg = OpenAiResponsesConfig::new(name, CREDENTIAL);
                cfg.auth_kind = AuthKind::ApiKey;
                cfg.base_url.clone_from(&base_url);
                (
                    ProviderEntry::openai_responses("env://TEST_KEY").with_base_url(base_url),
                    Arc::new(jar.provider(cfg)),
                )
            }
        }
    }

    async fn walk(legs: &[Leg]) -> Walk {
        let mut config = Config::default();
        config.retry.max_attempts = 1;
        config.retry.initial_backoff_ms = 0;
        config.retry.jitter_ms = 0;
        let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
        let mut origins = Vec::new();
        let jar = ScratchJar::new();
        for (idx, leg) in legs.iter().enumerate() {
            let origin = match leg {
                Leg::Dialed(status) => origin_answering(*status, Duration::ZERO).await,
                Leg::TimesOut => origin_answering(200, LATE).await,
                Leg::Refuses => origin_answering(200, Duration::ZERO).await,
            };
            let name = format!("t{idx}");
            let (entry, provider) = provider_for(*leg, &name, &origin.uri(), &jar);
            config.providers.insert(name.clone(), entry);
            models.insert(
                name.clone(),
                Arc::new(ResolvedModel::new(
                    &name,
                    &name,
                    provider,
                    format!("upstream-{idx}"),
                )),
            );
            origins.push(origin);
        }
        config.aliases.insert(
            ALIAS.into(),
            AliasValue::Chain((0..legs.len()).map(|idx| format!("t{idx}")).collect()),
        );
        let mut router = Router::new(Arc::new(config));
        router.install_resolved_models(models);
        Walk {
            router,
            origins,
            _jar: jar,
        }
    }

    /// A user turn the anthropic-api egress forwards and the
    /// openai-responses egress cannot represent.
    fn request() -> ChatRequest {
        serde_json::from_value(json!({
            "model": ALIAS,
            "max_tokens": 64,
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": CLIENT_TEXT},
                {"type": "image_url", "image_url": "not-an-object"}
            ]}]
        }))
        .expect("request json")
    }

    async fn requests_received(walk: &Walk) -> Vec<usize> {
        let mut received = Vec::new();
        for origin in &walk.origins {
            received.push(origin.received_requests().await.map_or(0, |r| r.len()));
        }
        received
    }

    /// The answer to `request`, a walk over `legs`. Where a leg waits for its
    /// deadline, tokio's clock stands still until that leg's origin has the
    /// request, so a slow machine does not use the deadline up on the way.
    async fn outwait<T>(request: impl Future<Output = T>, walk: &Walk, legs: &[Leg]) -> T {
        let Some(waits_at) = legs.iter().position(|leg| matches!(leg, Leg::TimesOut)) else {
            return request.await;
        };
        tokio::time::pause();
        let held = hold_clock();
        let deadline = async {
            let end = Instant::now() + LATE;
            while requests_received(walk).await[waits_at] == 0 {
                assert!(Instant::now() < end, "the request never got to its target");
                pause().await;
            }
            // Tokio's timers fire on whole milliseconds, rounded up.
            tokio::time::advance(Duration::from_millis(TIMEOUT_MS + 1)).await;
        };
        let (answer, ()) = tokio::join!(request, deadline);
        tokio::time::resume();
        drop(held);
        answer
    }

    /// Keep tokio's paused clock where it is until the sender is dropped or
    /// [`LATE`] has passed. Tokio takes a runtime that only waits for a socket
    /// as idle and would move the clock to the next timer; it never does while
    /// a blocking task runs.
    fn hold_clock() -> mpsc::Sender<()> {
        let (hold, released) = mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || released.recv_timeout(LATE));
        hold
    }

    /// A moment of real time, also while tokio's clock is paused.
    async fn pause() {
        let moment = || std::thread::sleep(Duration::from_millis(2));
        tokio::task::spawn_blocking(moment).await.unwrap();
    }

    /// The returned error: the upstream status of a dialed target, or the
    /// provider id of the one that refused.
    fn identity(err: &Error) -> String {
        match err {
            Error::Upstream { status, .. } => format!("upstream {status}"),
            Error::NormalizeRequest(provider, ..) => format!("refusal {provider}"),
            other => panic!("unexpected returned error {other:?}"),
        }
    }

    /// The exhausted-chain WARN's `(returned_class, returned_status,
    /// returned_from)`, which the walk-on prediction fills.
    fn predicted(events: &[CapturedEvent]) -> (String, String, String) {
        let exhausted: Vec<_> = events
            .iter()
            .filter(|e| e.message.starts_with("chain exhausted"))
            .collect();
        assert_eq!(exhausted.len(), 1, "one exhausted-chain WARN");
        let field = |name: &str| {
            exhausted[0]
                .field(name)
                .unwrap_or_else(|| panic!("the WARN carries {name}"))
                .to_string()
        };
        (
            field("returned_class"),
            field("returned_status"),
            field("returned_from"),
        )
    }

    fn status_field(err: &Error) -> String {
        match err {
            Error::Upstream { status, .. } => format!("Some({status})"),
            _ => "None".into(),
        }
    }

    struct Row {
        name: String,
        legs: [Leg; 2],
        returned: String,
        /// The returned error's class label.
        class: &'static str,
        /// Whether the returned error is the last target's.
        from: &'static str,
        received: [usize; 2],
    }

    /// `(name, target, returned error, its class, the requests its origin
    /// receives)`: a 401 is redialed once after its credential refresh.
    const DIALED: [(&str, Leg, &str, &str, usize); 5] = [
        ("400", Leg::Dialed(400), "upstream 400", "bad_request", 1),
        ("401", Leg::Dialed(401), "upstream 401", "auth", 2),
        ("429", Leg::Dialed(429), "upstream 429", "rate_limited", 1),
        ("503", Leg::Dialed(503), "upstream 503", "server_error", 1),
        ("timeout", Leg::TimesOut, "upstream 0", "timeout", 1),
    ];

    /// Each dialed failure before and after a refusal, and refusals alone.
    fn rows() -> Vec<Row> {
        let mut rows = vec![Row {
            name: "refusal then refusal".into(),
            legs: [Leg::Refuses, Leg::Refuses],
            returned: "refusal t1".into(),
            class: "bad_request",
            from: "this_attempt",
            received: [0, 0],
        }];
        for (name, leg, returned, class, received) in DIALED {
            rows.push(Row {
                name: format!("dialed {name} then refusal"),
                legs: [leg, Leg::Refuses],
                returned: returned.into(),
                class,
                from: "earlier_attempt",
                received: [received, 0],
            });
            rows.push(Row {
                name: format!("refusal then dialed {name}"),
                legs: [Leg::Refuses, leg],
                returned: returned.into(),
                class,
                from: "this_attempt",
                received: [0, received],
            });
        }
        rows
    }

    /// Each way the walk for `row` differs from it: the returned error, the
    /// requests each origin received, the exhausted-chain WARN's prediction of
    /// the returned class, status and attempt, the refusal it names, and any
    /// request content or credential in a WARN.
    async fn check(row: &Row, err: &Error, walk: &Walk, events: &[CapturedEvent]) -> Vec<String> {
        let mut mismatches = Vec::new();
        let returned = identity(err);
        if returned != row.returned {
            mismatches.push(format!("{}: returned {returned}", row.name));
        }
        let received = requests_received(walk).await;
        if received != row.received {
            mismatches.push(format!("{}: origins received {received:?}", row.name));
        }
        let expected = (
            row.class.to_string(),
            status_field(err),
            row.from.to_string(),
        );
        let predicted = predicted(events);
        if predicted != expected {
            mismatches.push(format!("{}: WARN predicted {predicted:?}", row.name));
        }
        let warns = || events.iter().filter(|e| e.level == tracing::Level::WARN);
        let named = warns()
            .find(|e| e.message.starts_with("chain exhausted"))
            .and_then(|e| e.field("refusal"));
        if named != Some("unrepresentable") {
            mismatches.push(format!("{}: WARN names refusal {named:?}", row.name));
        }
        let private = |value: &str| value.contains(CLIENT_TEXT) || value.contains(CREDENTIAL);
        if warns().any(|e| e.fields.iter().any(|(_, value)| private(value))) {
            mismatches.push(format!("{}: WARN carries private text", row.name));
        }
        mismatches
    }

    /// Mutation check: rank a refusal with the failures of a dialed target
    /// -> red on every "then refusal" row but the 400's.
    #[tokio::test]
    async fn a_completion_walk_never_returns_a_pre_dial_refusal_over_a_dialed_error() {
        let mut mismatches = Vec::new();
        for row in rows() {
            let walk = walk(&row.legs).await;

            let sent = Box::pin(
                walk.router
                    .complete_with_options(request(), RouterOptions::new()),
            );
            let (dispatched, events) = with_capture(outwait(sent, &walk, &row.legs)).await;

            let err = dispatched.result.expect_err("no target serves");
            mismatches.extend(check(&row, &err, &walk, &events).await);
        }
        assert_eq!(mismatches, Vec::<String>::new());
    }

    /// The stream surface before its first byte ranks the same way.
    #[tokio::test]
    async fn a_stream_walk_before_first_byte_never_returns_a_pre_dial_refusal_over_a_dialed_error()
    {
        let mut mismatches = Vec::new();
        for row in rows() {
            let walk = walk(&row.legs).await;
            let mut req = request();
            req.stream = Some(true);

            let sent = Box::pin(walk.router.stream_with_options(req, RouterOptions::new()));
            let (dispatched, events) = with_capture(outwait(sent, &walk, &row.legs)).await;

            let Err(err) = dispatched.result else {
                panic!("{}: no target serves", row.name)
            };
            mismatches.extend(check(&row, &err, &walk, &events).await);
        }
        assert_eq!(mismatches, Vec::<String>::new());
    }
}
