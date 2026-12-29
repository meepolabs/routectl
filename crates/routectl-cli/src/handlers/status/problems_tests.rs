//! The panel's wire shape, the order of its rows and its share of the load
//! limit. What gets into the list is covered through the running daemon.

use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use routectl_core::wire_check::{IngressDialect, outline};
use routectl_usage::Harness;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::*;
use crate::handlers::status::builder_probe::{BUILDER_PROBE, BuilderProbe};
use crate::handlers::status::{DaemonMeta, status_router};
use crate::server::AppState;
use crate::server::problems::{Ended, Found, HarnessVersion, NoOutline, ProblemKind, Sighting};
use crate::server::status_gate::{STATUS_MAX_INFLIGHT, apply_overload_layers};

fn sighting(secs: u64, kind: ProblemKind) -> Sighting {
    Sighting {
        ended: Ended {
            at: Instant::now() + Duration::from_secs(secs),
            epoch_ms: i64::try_from(secs).expect("small"),
        },
        client_format: IngressDialect::Chat,
        streamed: false,
        found: vec![Found {
            kind,
            provider_format: Some("openai-compat"),
            count: 1,
            paths: Vec::new(),
        }],
        model: ModelNote::Listed("claude-fable-5"),
        harness: Harness::ClaudeCode,
        version: HarnessVersion::parse("2.1.341"),
        outline: Err(NoOutline::TooLarge),
    }
}

fn app(store: Arc<ProblemStore>) -> axum::Router {
    let router = routectl_router::Router::new(Arc::default());
    let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));
    let mut status = StatusState::from_app(&state, None, DaemonMeta::for_test());
    status.problems = ProblemsView::new(store);
    apply_overload_layers(status_router().with_state(Arc::new(status)))
}

fn request() -> Request<Body> {
    let request = Request::builder().uri("/status/problems");
    request.body(Body::empty()).expect("a request")
}

async fn panel(store: Arc<ProblemStore>) -> Value {
    let answer = app(store).oneshot(request()).await.expect("an answer");
    assert_eq!(answer.status(), StatusCode::OK);
    let body = to_bytes(answer.into_body(), usize::MAX)
        .await
        .expect("a body");
    serde_json::from_slice(&body).expect("JSON")
}

#[tokio::test]
async fn an_empty_list_names_the_daemon_and_holds_no_rows() {
    let store = Arc::<ProblemStore>::default();
    let started_ms = store.snapshot().started_ms;

    let panel = panel(store).await;

    assert!(started_ms > 0);
    assert_eq!(panel["schema_version"], SCHEMA_VERSION);
    assert_eq!(panel["unavailable"], Value::Null);
    assert_eq!(
        panel["data"],
        json!({"version": env!("CARGO_PKG_VERSION"), "os": std::env::consts::OS,
               "arch": std::env::consts::ARCH, "started_ms": started_ms, "problems": [],
               "known_limits": [], "kinds_dropped": 0, "outline_failures": 0})
    );
}

#[tokio::test]
async fn rows_are_split_by_group_newest_first_with_every_field() {
    let store = Arc::<ProblemStore>::default();
    let made = outline(b"{}", IngressDialect::Chat).expect("an outline");
    let text = made.as_str().to_owned();
    let limit = |class| ProblemKind::KnownLimit {
        lane: "openai-compat",
        class,
    };
    store.note_ended(sighting(30, ProblemKind::InternalError));
    store.note_ended(sighting(20, limit("a")));
    store.note_ended(sighting(40, limit("b")));
    store.note_ended(Sighting {
        model: ModelNote::FellBack,
        outline: Ok(Arc::new(made)),
        ..sighting(50, ProblemKind::ReplyUnreadable)
    });

    let panel = panel(store).await;

    let ids = |group: &str| -> Vec<Value> {
        let rows = panel["data"][group].as_array().expect("rows");
        rows.iter().map(|row| row["id"].clone()).collect()
    };
    assert_eq!(
        ids("problems"),
        [
            "reply_unreadable:openai-compat:chat:whole",
            "internal_error:openai-compat:chat:whole"
        ]
    );
    assert_eq!(
        ids("known_limits"),
        [
            "openai-compat/b:openai-compat:chat:whole",
            "openai-compat/a:openai-compat:chat:whole"
        ]
    );
    assert_eq!(
        panel["data"]["problems"],
        json!([
            {"id": "reply_unreadable:openai-compat:chat:whole", "kind": "reply_unreadable",
             "provider_format": "openai-compat", "client_format": "chat", "streamed": false,
             "count": 1, "first_seen_ms": 50, "last_seen_ms": 50, "model": null,
             "fell_back": true, "harness": "claude_code", "harness_version": "2.1.341",
             "paths": [], "outline": {"text": text, "seen_ms": 50}, "no_outline": null},
            {"id": "internal_error:openai-compat:chat:whole", "kind": "internal_error",
             "provider_format": "openai-compat", "client_format": "chat", "streamed": false,
             "count": 1, "first_seen_ms": 30, "last_seen_ms": 30, "model": "claude-fable-5",
             "fell_back": false, "harness": "claude_code", "harness_version": "2.1.341",
             "paths": [], "outline": null, "no_outline": "body_too_large"}
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_past_the_load_limit_are_turned_away() {
    let app = app(Arc::default());
    let probe = BuilderProbe::new();
    let send = || {
        let (app, probe) = (app.clone(), Arc::clone(&probe));
        tokio::spawn(BUILDER_PROBE.scope(probe, async move { app.oneshot(request()).await }))
    };
    let held: Vec<_> = (0..STATUS_MAX_INFLIGHT).map(|_| send()).collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    while probe.started() < STATUS_MAX_INFLIGHT && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let past = app
        .clone()
        .oneshot(request())
        .await
        .expect("an answer")
        .status();

    // Released before any assertion: a parked builder outlives a panic.
    probe.release();
    let mut statuses = Vec::new();
    for request in held {
        statuses.push(request.await.expect("joined").expect("an answer").status());
    }
    assert_eq!(past, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(statuses, [StatusCode::OK; STATUS_MAX_INFLIGHT]);
}
