//! Repeated unread cache writes through the real request handler: one warning
//! at the threshold, counted across a config reload that lands between two
//! requests, with every ledger row as it would be without it. Counted by
//! request, whichever of routectl's two markers was sent.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, header};
use routectl_auth::{MemoryStore, SecretStore};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
};
use routectl_router::{CURRENT_CONFIG_VERSION, ResolvedModel, Router, parse_config};
use routectl_testkit::{CapturedEvent, ScopedEnv, with_capture};
use serde_json::json;
use tracing::Level;
use wiremock::matchers::{body_partial_json, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::AppState;
use super::reload::handle_config_reload;
use super::request_id::RequestId;
use super::serve::build_usage_writer;
use super::test_support::{drain_usage_writer_strict, isolate_usage_db, never_shutdown};
use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::anthropic::AnthropicIngress;

/// Far longer than a row takes to land, so only a lost one reaches it.
const ROW_DEADLINE: Duration = Duration::from_secs(30);
const WRITTEN: u64 = 2_281;
const PROMPT: &str = "synthetic-prompt-text";
const REPLY: &str = "synthetic-reply-text";

fn usage() -> serde_json::Value {
    json!({"input_tokens": 3, "output_tokens": 5,
           "cache_creation_input_tokens": WRITTEN, "cache_read_input_tokens": 0})
}

fn complete_reply() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "up",
        "content": [{"type": "text", "text": REPLY}],
        "stop_reason": "end_turn", "stop_sequence": null, "usage": usage()}))
}

fn streamed_reply() -> ResponseTemplate {
    let events = [
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "up", "content": [],
            "stop_reason": null, "stop_sequence": null, "usage": usage()}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": REPLY}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null},
               "usage": {"output_tokens": 5}}),
        json!({"type": "message_stop"}),
    ];
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

async fn upstream() -> MockServer {
    let server = MockServer::start().await;
    for (stream, reply) in [(true, streamed_reply()), (false, complete_reply())] {
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"stream": stream})))
            .respond_with(reply)
            .mount(&server)
            .await;
    }
    // A complete request may leave `stream` out.
    Mock::given(method("POST"))
        .respond_with(complete_reply())
        .with_priority(u8::MAX)
        .mount(&server)
        .await;
    server
}

/// One request through the handler, its body read to the end; the
/// `cache_auto_outcome` lines it logged.
async fn turn(state: &Arc<AppState>, id: usize, stream: bool) -> Vec<CapturedEvent> {
    let body = json!({"model": "m", "max_tokens": 16, "stream": stream,
        "system": [{"type": "text", "text": PROMPT}],
        "messages": [{"role": "user", "content": PROMPT}]});
    let ((), events) = with_capture(async {
        let response = Box::pin(ingress_handle(
            Arc::clone(state),
            HeaderMap::from_iter([(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )]),
            Some(RequestId(format!("r{id}"))),
            Ok(Bytes::from(body.to_string())),
            AnthropicIngress,
        ))
        .await;
        assert!(response.status().is_success(), "{}", response.status());
        to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the client body");
        // The row and its lines follow the body on the request's own task.
        tokio::time::timeout(ROW_DEADLINE, async {
            while state.usage.counters().persisted() < id as u64 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("request {id}: no usage row within {ROW_DEADLINE:?}"));
    })
    .await;
    events
        .into_iter()
        .filter(|e| e.message == "cache_auto_outcome")
        .collect()
}

fn field_names(event: &CapturedEvent) -> Vec<&str> {
    event.fields.iter().map(|(name, _)| name.as_str()).collect()
}

#[tokio::test]
#[serial_test::serial]
async fn the_twentieth_unread_write_warns_once_across_a_config_reload() {
    // Arrange
    let server = upstream().await;
    let dir = tempfile::tempdir().expect("config dir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [providers.p]\nformat = \"anthropic-messages\"\nbase_url = \"{}\"\n\
         credential = \"{}\"\nauth = \"x-api-key\"\n\
         cache_capability = {{ supports_top_level_cache_control = true, \
         cache_hit_observable = true }}\n\n\
         [models.m]\nprovider = \"p\"\nupstream = \"up\"\n",
        server.uri(),
        crate::test_secret::file_ref("k"),
    );
    let path = dir.path().join("config.toml");
    std::fs::write(&path, &text).expect("write config");
    let mut config = parse_config(&text).expect("config parses");
    let _usage_dir = isolate_usage_db(&mut config);
    let db_path = config.usage.db_path.clone();
    let config = Arc::new(config);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let (handle, writer) = build_usage_writer(&config);
    let router = super::build_router_from_config(Arc::clone(&config), Arc::clone(&secrets))
        .await
        .expect("router builds");
    let state = AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle);

    // Act: ten complete requests, a reload, then eleven streamed ones.
    let mut lines = Vec::new();
    for id in 1..=10 {
        lines.push(turn(&state, id, false).await);
    }
    let before = state.router.load_full();
    handle_config_reload(
        Some(&path),
        &config,
        secrets,
        &state.router,
        &state.usage,
        &mut never_shutdown(),
    )
    .await
    .expect("the reload applies");
    assert!(
        !Arc::ptr_eq(&before, &state.router.load_full()),
        "premise: the reload published a new router"
    );
    for id in 11..=21 {
        lines.push(turn(&state, id, true).await);
    }

    // Assert: each request logs its own write at DEBUG, the 20th also warns.
    for (at, events) in lines.iter().enumerate() {
        let levels: Vec<Level> = events.iter().map(|e| e.level).collect();
        let want: &[Level] = if at == 19 {
            &[Level::DEBUG, Level::WARN]
        } else {
            &[Level::DEBUG]
        };
        assert_eq!(levels, want, "request {}", at + 1);
        assert_eq!(
            field_names(&events[0]),
            [
                "provider",
                "model",
                "strategy",
                "cache_creation",
                "cache_read"
            ],
        );
        assert_eq!(events[0].field("cache_read"), Some("0"));
        let text = format!("{events:?}");
        assert!(!text.contains(PROMPT) && !text.contains(REPLY), "{text}");
    }
    let warning = &lines[19][1];
    assert_eq!(
        field_names(warning),
        [
            "provider",
            "model",
            "strategy",
            "unread_writes",
            "unread_tokens",
            "span_secs"
        ],
    );
    let tokens = (20 * WRITTEN).to_string();
    for (field, want) in [
        ("provider", "p"),
        ("model", "up"),
        ("strategy", "auto_emitted"),
        ("unread_writes", "20"),
        ("unread_tokens", tokens.as_str()),
    ] {
        assert_eq!(warning.field(field), Some(want), "{field}");
    }
    assert_eq!(warning.target, "routectl_cli::handlers::usage_capture");

    // Assert: the ledger holds what each request reported, warned or not.
    drop(state);
    drain_usage_writer_strict(writer).await;
    let db = routectl_usage::open_readonly(&db_path).expect("open the ledger");
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT outcome, provider, upstream, input_tokens, output_tokens, \
                    cache_read, cache_write_tokens FROM requests",
        )
        .expect("prepare");
    let rows: Vec<(String, String, String, i64, i64, i64, i64)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    let written = i64::try_from(WRITTEN).unwrap();
    let want = ("ok".into(), "p".into(), "up".into(), 3, 5, 0, written);
    assert_eq!(rows, vec![want; 21]);
}

/// A router whose one provider is the first-party API as configured, with only
/// the address it dials replaced by `upstream`: what decides the front marker
/// is the configured host.
fn first_party_router(upstream: &MockServer, has_terminal_marker: bool) -> Router {
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [providers.p]\nformat = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"{}\"\nauth = \"x-api-key\"\n\
         cache_capability = {{ supports_top_level_cache_control = {has_terminal_marker}, \
         cache_hit_observable = true }}\n\n\
         [models.m]\nprovider = \"p\"\nupstream = \"up\"\n",
        crate::test_secret::file_ref("k"),
    );
    let config = parse_config(&text).expect("config parses");
    let addr = *upstream.address();
    let provider = AnthropicApiProvider::new(AnthropicApiConfig {
        id: "p".into(),
        auth: Arc::new(routectl_core::StaticToken::new("k")),
        base_url: format!("http://api.anthropic.com:{}", addr.port()),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: None,
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity: false,
        mantle: None,
    })
    .with_host_resolved_to_for_tests(addr);
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        "m".to_string(),
        Arc::new(ResolvedModel::new("m", "p", Arc::new(provider), "up")),
    )]));
    router
}

#[tokio::test]
#[serial_test::serial]
async fn unread_writes_of_the_front_marker_warn_with_and_without_the_terminal_one() {
    for has_terminal_marker in [false, true] {
        // Arrange
        let server = upstream().await;
        let mut config = routectl_router::Config::default();
        let _usage_dir = isolate_usage_db(&mut config);
        let (handle, writer) = build_usage_writer(&Arc::new(config));
        let router = first_party_router(&server, has_terminal_marker);
        let state = AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle);

        // Act
        let mut lines = Vec::new();
        for id in 1..=21 {
            lines.push(turn(&state, id, false).await);
        }

        // Assert: which markers were sent.
        for request in server.received_requests().await.expect("recording is on") {
            let body: serde_json::Value = serde_json::from_slice(&request.body).expect("JSON");
            let front = body["system"][0]["cache_control"].is_object();
            let terminal = body["cache_control"].is_object();
            assert_eq!((front, terminal), (true, has_terminal_marker), "{body}");
        }
        // Assert: each request is one write, whichever markers it carried.
        for (at, events) in lines.iter().enumerate() {
            let levels: Vec<Level> = events.iter().map(|e| e.level).collect();
            let want: &[Level] = if at == 19 {
                &[Level::DEBUG, Level::WARN]
            } else {
                &[Level::DEBUG]
            };
            assert_eq!(
                levels,
                want,
                "terminal={has_terminal_marker}, request {}",
                at + 1
            );
            assert_eq!(events[0].field("strategy"), Some("auto_emitted"));
        }
        let tokens = (20 * WRITTEN).to_string();
        let warning = &lines[19][1];
        assert_eq!(warning.field("strategy"), Some("auto_emitted"));
        assert_eq!(warning.field("unread_writes"), Some("20"));
        assert_eq!(warning.field("unread_tokens"), Some(tokens.as_str()));
        drop(state);
        drain_usage_writer_strict(writer).await;
    }
}

/// Whether each request `server` received held a terminal marker.
async fn terminal_markers(server: &MockServer) -> Vec<bool> {
    let requests = server.received_requests().await.expect("recording is on");
    requests
        .iter()
        .map(|request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).expect("JSON");
            body["cache_control"].is_object()
        })
        .collect()
}

/// The first target takes no marker and the second does, so an outcome read
/// from the first one's preparation would log nothing.
#[tokio::test]
#[serial_test::serial]
async fn unread_writes_are_counted_for_the_target_that_served_after_a_fallback() {
    for stream in [false, true] {
        // Arrange
        let fails = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&fails)
            .await;
        let serves = upstream().await;
        let dir = tempfile::tempdir().expect("config dir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let provider = |name: &str, server: &MockServer, has_marker: bool| {
            format!(
                "[providers.{name}]\nformat = \"anthropic-messages\"\nbase_url = \"{}\"\n\
                 credential = \"{}\"\nauth = \"x-api-key\"\ncircuit_failures = 0\n\
                 cache_capability = {{ supports_top_level_cache_control = {has_marker}, \
                 cache_hit_observable = true }}\n\n\
                 [models.{name}-model]\nprovider = \"{name}\"\nupstream = \"{name}-up\"\n\n",
                server.uri(),
                crate::test_secret::file_ref("k"),
            )
        };
        let text = format!(
            "version = {CURRENT_CONFIG_VERSION}\n\n{}{}\
             [aliases]\nm = [\"first-model\", \"second-model\"]\n\n\
             [retry]\nmax_attempts = 1\n",
            provider("first", &fails, false),
            provider("second", &serves, true),
        );
        let mut config = parse_config(&text).expect("config parses");
        let _usage_dir = isolate_usage_db(&mut config);
        let config = Arc::new(config);
        let (handle, writer) = build_usage_writer(&config);
        let router = super::build_router_from_config(config, Arc::new(MemoryStore::new()))
            .await
            .expect("router builds");
        let state = AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), handle);

        // Act
        let mut lines = Vec::new();
        for id in 1..=20 {
            lines.push(turn(&state, id, stream).await);
        }

        // Assert: each request was prepared for and sent to both targets.
        assert_eq!(terminal_markers(&fails).await, [false; 20]);
        assert_eq!(terminal_markers(&serves).await, [true; 20]);
        // Assert: one outcome a request, and one count, for the second target.
        for (at, events) in lines.iter().enumerate() {
            let levels: Vec<Level> = events.iter().map(|e| e.level).collect();
            let want: &[Level] = if at == 19 {
                &[Level::DEBUG, Level::WARN]
            } else {
                &[Level::DEBUG]
            };
            assert_eq!(levels, want, "stream={stream}, request {}", at + 1);
            for event in events {
                assert_eq!(event.field("provider"), Some("second"));
                assert_eq!(event.field("model"), Some("second-up"));
            }
        }
        assert_eq!(lines[19][1].field("unread_writes"), Some("20"));
        drop(state);
        drain_usage_writer_strict(writer).await;
    }
}
