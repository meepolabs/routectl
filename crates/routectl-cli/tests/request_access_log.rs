//! Access-line level of the per-request span, driven through the
//! production sink: no close line unless some target may log at DEBUG, then
//! one per request (DEBUG for the read-only polling paths, INFO for inference
//! paths). The spans keep their level, so events inside a request keep their
//! span fields, and every rejection WARN carries its `request_id` exactly
//! once, whether or not the request span is enabled.
//!
//! Its own integration binary so the request-span callsites are first
//! registered under the subscribers these cases install.

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, Response, header};
use axum::routing::{get, post};
use routectl_cli::log_sink::{self, Clock};
use routectl_cli::server::auth::{TokenSet, auth_layer};
use routectl_cli::server::request_id;
use routectl_cli::server::status_gate::{
    HostAllowlist, STATUS_MAX_INFLIGHT, apply_overload_layers, host_guard,
};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry};
use serde_json::json;
use tokio::sync::Semaphore;
use tower::ServiceExt;
use tracing_subscriber::EnvFilter;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("buffer lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buffer {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().expect("buffer lock").clone()).expect("sink wrote UTF-8")
    }
}

fn app() -> Router {
    Router::new()
        .route("/status", get(|| async { "ok" }))
        .route("/v1/messages", post(|| async { "ok" }))
        .layer(axum::middleware::from_fn(request_id::middleware))
}

/// A polling and an inference route behind the listener auth layer, under the
/// request-id middleware as production stacks them (request id outermost).
fn authed_app() -> Router {
    Router::new()
        .route("/status", get(|| async { "ok" }))
        .route("/v1/messages", post(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(TokenSet::new(vec!["listener-token".to_owned()])),
            auth_layer,
        ))
        .layer(axum::middleware::from_fn(request_id::middleware))
}

/// `/status` behind the production host guard, under the request-id
/// middleware as production stacks them.
fn host_guarded_status_app() -> Router {
    let bound: SocketAddr = "127.0.0.1:8787".parse().expect("socket addr");
    Router::new()
        .route("/status", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(
            HostAllowlist::new(bound),
            host_guard,
        ))
        .layer(axum::middleware::from_fn(request_id::middleware))
}

fn production_subscriber(
    directive: &str,
    buffer: &Buffer,
) -> Box<dyn tracing::Subscriber + Send + Sync> {
    let sink = buffer.clone();
    log_sink::subscriber(
        EnvFilter::new(directive),
        move || sink.clone(),
        false,
        Clock::Off,
    )
}

/// Send one request through the request-id middleware under the
/// production subscriber at `directive` and return what the sink wrote.
fn access_log(directive: &str, method: &str, path: &str) -> String {
    let buffer = Buffer::default();
    let subscriber = production_subscriber(directive, &buffer);
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .expect("request");
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let response = runtime
            .block_on(app().oneshot(request))
            .expect("infallible router");
        assert!(
            response.status().is_success(),
            "status {}",
            response.status()
        );
    });
    buffer.text()
}

fn span_close_lines<'a>(out: &'a str, path: &str) -> Vec<&'a str> {
    let field = format!("path={path} ");
    out.lines()
        .filter(|line| line.contains("request{") && line.contains(&field) && line.contains("close"))
        .collect()
}

#[test]
fn no_access_line_is_written_when_no_target_logs_at_debug() {
    for directive in [log_sink::DEFAULT_DIRECTIVE, "info", "warn", "error"] {
        for (method, path) in [("POST", "/v1/messages"), ("GET", "/status")] {
            // Arrange / Act
            let out = access_log(directive, method, path);

            // Assert
            assert_eq!(out, "", "{directive}: {method} {path}");
        }
    }
}

/// The span keeps its level, so the line's own level still tells an inference
/// request from a poll.
#[test]
fn one_access_line_per_request_is_written_under_a_debug_directive() {
    let documented_recipe = format!(
        "{},routectl_cli::server::request_id=debug",
        log_sink::DEFAULT_DIRECTIVE
    );
    for directive in ["debug", "trace", documented_recipe.as_str()] {
        for (method, path, level) in [
            ("POST", "/v1/messages", " INFO "),
            ("GET", "/status", "DEBUG "),
        ] {
            // Arrange / Act
            let out = access_log(directive, method, path);

            // Assert
            let lines = span_close_lines(&out, path);
            assert_eq!(lines.len(), 1, "{directive}: {out:?}");
            assert!(lines[0].starts_with(level), "{directive}: {lines:?}");
        }
    }
}

/// The recipe names one target, yet close lines are one switch for the whole
/// sink: any debug directive brings them back for every enabled span.
#[test]
fn a_debug_directive_for_another_target_restores_the_inference_access_line() {
    // Arrange / Act
    let out = access_log("info,routectl_router=debug", "POST", "/v1/messages");

    // Assert
    assert_eq!(span_close_lines(&out, "/v1/messages").len(), 1, "{out:?}");
}

const UPSTREAM_MODEL: &str = "claude-sonnet-4-5";
const OVERAGE_WARN: &str = "anthropic subscription billing flipped to overage";
const OVERAGE_INFO: &str = "anthropic subscription billing recovered from overage";

/// Answer the next request with a quota header naming `claim`. Going into and
/// out of the overage claim is what makes the provider log a WARN, then an
/// INFO, from inside its own span.
async fn mount_claim(upstream: &MockServer, claim: &str) {
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("anthropic-ratelimit-unified-representative-claim", claim)
                .set_body_json(json!({
                    "id": "msg_01",
                    "type": "message",
                    "role": "assistant",
                    "model": UPSTREAM_MODEL,
                    "content": [{"type": "text", "text": "ok"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 5, "output_tokens": 3}
                })),
        )
        .up_to_n_times(1)
        .mount(upstream)
        .await;
}

fn config_for(upstream: &MockServer) -> Arc<Config> {
    let provider =
        ProviderEntry::anthropic_api(common::file_ref("k")).with_base_url(upstream.uri());
    let model = ModelEntry::new("p", UPSTREAM_MODEL);
    common::isolate_usage_db(Arc::new(Config {
        providers: BTreeMap::from([("p".to_owned(), provider)]),
        models: BTreeMap::from([("m".to_owned(), model)]),
        aliases: BTreeMap::from([("sonnet".to_owned(), AliasValue::Single("m".into()))]),
        ..Default::default()
    }))
}

/// Serve two inference requests, `flip-warn` then `flip-info`, from a real
/// server under the production subscriber at `directive`; return its log.
fn served_log(directive: &str) -> String {
    let buffer = Buffer::default();
    let subscriber = production_subscriber(directive, &buffer);
    // A second live dispatch keeps callsite registration off the
    // single-dispatch shortcut, which can cache a sibling thread's "never".
    let _keepalive = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::subscriber::with_default(subscriber, || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(async {
                let upstream = MockServer::start().await;
                mount_claim(&upstream, "overage").await;
                mount_claim(&upstream, "five_hour").await;
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind");
                let base = format!("http://{}", listener.local_addr().expect("local addr"));
                let config = config_for(&upstream);
                tokio::spawn(async move {
                    routectl_cli::server::serve_on_listener(config, listener, None)
                        .await
                        .expect("server failed");
                });
                common::readiness::await_health(&base).await;
                for request_id in ["flip-warn", "flip-info"] {
                    let response = reqwest::Client::new()
                        .post(format!("{base}/v1/messages"))
                        .header("x-request-id", request_id)
                        .json(&json!({
                            "model": "sonnet",
                            "max_tokens": 16,
                            "messages": [{"role": "user", "content": "hi"}]
                        }))
                        .send()
                        .await
                        .expect("request sent");
                    assert_eq!(response.status(), 200);
                    let _ = response.bytes().await.expect("body");
                }
            });
    });
    buffer.text()
}

/// Everything before the target on the one line containing `message`.
fn spans_before_target<'a>(out: &'a str, message: &str) -> Option<&'a str> {
    let mut lines = out.lines().filter(|line| line.contains(message));
    let line = lines.next()?;
    assert!(lines.next().is_none(), "more than one {message:?}:\n{out}");
    Some(
        line.split_once("routectl_providers::anthropic_api")
            .unwrap_or_else(|| panic!("no provider target: {line:?}"))
            .0,
    )
}

#[test]
fn events_inside_a_request_keep_every_span_field_at_the_default_directive() {
    // Arrange / Act
    let out = served_log(log_sink::DEFAULT_DIRECTIVE);

    // Assert
    let spans = |request_id: &str| {
        format!(
            "request{{method=POST path=/v1/messages request_id={request_id}}}:\
             messages{{ingress=\"anthropic\"}}:complete_with_options{{alias=sonnet}}:\
             complete{{provider=anthropic-api:p model={UPSTREAM_MODEL}}}: "
        )
    };
    assert_eq!(
        spans_before_target(&out, OVERAGE_WARN),
        Some(format!(" WARN {}", spans("flip-warn")).as_str()),
        "{out}"
    );
    assert_eq!(
        spans_before_target(&out, OVERAGE_INFO),
        Some(format!(" INFO {}", spans("flip-info")).as_str()),
        "{out}"
    );
    assert_eq!(out.matches("request finished ").count(), 2, "{out}");
    assert!(!out.lines().any(|l| l.ends_with(": close")), "{out}");
}

/// Every request span is INFO, so a filter without INFO turns the spans off
/// and a WARN carries none of their fields.
#[test]
fn a_warn_inside_a_request_carries_no_span_fields_at_the_warn_directive() {
    // Arrange / Act
    let out = served_log("warn");

    // Assert
    assert_eq!(
        spans_before_target(&out, OVERAGE_WARN),
        Some(" WARN "),
        "{out}"
    );
    assert_eq!(spans_before_target(&out, OVERAGE_INFO), None, "{out}");
}

/// Drive one request through `app` on a current-thread runtime under the
/// production subscriber at INFO; return the response and the sink text.
fn drive_at_info(app: Router, request: Request<Body>) -> (Response<Body>, String) {
    let buffer = Buffer::default();
    let subscriber = production_subscriber("info", &buffer);
    let response = tracing::subscriber::with_default(subscriber, || {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(app.oneshot(request))
            .expect("infallible router")
    });
    (response, buffer.text())
}

fn echoed_request_id(response: &Response<Body>) -> String {
    response
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .expect("x-request-id echoed")
        .to_owned()
}

/// The single WARN line containing `message`, asserting it names `echoed`
/// as its `request_id` exactly once.
fn assert_one_warn_with_request_id_once(out: &str, message: &str, echoed: &str) {
    let warns: Vec<&str> = out
        .lines()
        .filter(|line| line.contains(" WARN ") && line.contains(message))
        .collect();
    assert_eq!(warns.len(), 1, "{out:?}");
    assert!(
        warns[0].contains(&format!("request_id={echoed}")),
        "{warns:?}"
    );
    assert_eq!(warns[0].matches("request_id=").count(), 1, "{warns:?}");
}

/// A rejected poll's span is DEBUG and so off at INFO; a rejected inference
/// request's span is INFO and already prints the id. Either way the WARN
/// names it exactly once.
#[test]
fn listener_auth_rejection_names_the_request_id_once_at_info() {
    for (method, path) in [("GET", "/status"), ("POST", "/v1/messages")] {
        // Arrange
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .expect("request");

        // Act
        let (response, out) = drive_at_info(authed_app(), request);

        // Assert
        assert_eq!(response.status(), 401, "{path}");
        let echoed = echoed_request_id(&response);
        assert_one_warn_with_request_id_once(&out, "listener auth rejected", &echoed);
    }
}

/// The host-guard refusal is sampled; this binary drives no other refusal, so
/// this one is the process's first and is always logged.
#[test]
fn host_guard_rejection_names_the_request_id_once_at_info() {
    // Arrange
    let request = Request::builder()
        .method("GET")
        .uri("/status")
        .header(header::HOST, "rebind.example:8787")
        .body(Body::empty())
        .expect("request");

    // Act
    let (response, out) = drive_at_info(host_guarded_status_app(), request);

    // Assert
    assert_eq!(response.status(), 403);
    let echoed = echoed_request_id(&response);
    assert_one_warn_with_request_id_once(&out, "disallowed authority claim", &echoed);
}

#[derive(Clone)]
struct Hold {
    arrived: Arc<AtomicUsize>,
    release: Arc<Semaphore>,
}

async fn hold(State(hold): State<Hold>) -> &'static str {
    hold.arrived.fetch_add(1, Ordering::SeqCst);
    let _permit = hold.release.acquire().await.expect("release semaphore");
    "ok"
}

/// The overload shed is sampled; this binary drives no other shed, so this
/// one is the process's first and is always logged. Parked handlers hold
/// every permit on the single runtime thread, so the extra request finds none.
#[test]
fn overload_shed_names_the_request_id_once_at_info() {
    // Arrange
    let held = Hold {
        arrived: Arc::new(AtomicUsize::new(0)),
        release: Arc::new(Semaphore::new(0)),
    };
    let app = apply_overload_layers(
        Router::new()
            .route("/status", get(hold))
            .with_state(held.clone()),
    )
    .layer(axum::middleware::from_fn(request_id::middleware));
    let poll = || {
        Request::builder()
            .method("GET")
            .uri("/status")
            .body(Body::empty())
            .expect("request")
    };
    let buffer = Buffer::default();
    let subscriber = production_subscriber("info", &buffer);

    // Act
    let response = tracing::subscriber::with_default(subscriber, || {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(async {
                let parked: Vec<_> = (0..STATUS_MAX_INFLIGHT)
                    .map(|_| tokio::spawn(app.clone().oneshot(poll())))
                    .collect();
                while held.arrived.load(Ordering::SeqCst) < STATUS_MAX_INFLIGHT {
                    tokio::task::yield_now().await;
                }
                let shed = app
                    .clone()
                    .oneshot(poll())
                    .await
                    .expect("infallible router");
                held.release.add_permits(STATUS_MAX_INFLIGHT);
                for handle in parked {
                    let served = handle.await.expect("join").expect("infallible router");
                    assert_eq!(served.status(), 200);
                }
                shed
            })
    });

    // Assert
    assert_eq!(response.status(), 503);
    let echoed = echoed_request_id(&response);
    assert_one_warn_with_request_id_once(&buffer.text(), "shed a request", &echoed);
}
