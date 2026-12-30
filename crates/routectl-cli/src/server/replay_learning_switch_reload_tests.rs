//! The `[capability] enabled` switch over reasoning replay, flipped on a
//! running daemon through the production config reload while a learned replay
//! negative stays resident and acting. Not a restart: the registry the reload
//! carries across is the one under test, and nothing is rebuilt from the
//! ledger after the first warm.
//!
//! The router is built by the production builder, the egress is a real
//! openai-responses provider against a loopback origin that records every
//! body it receives, and the ledger is a real writer over a scratch file read
//! back only after a clean drain. Every request streams.

use std::sync::Arc;

use arc_swap::ArcSwap;
use futures::StreamExt;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::{
    ChatRequest, Message, MessageContent, OPENAI_RESPONSES_V1, ReasoningDetail,
    ReasoningDetailKind, Role,
};
use routectl_router::{CURRENT_CONFIG_VERSION, LearnedRegistryEntry, Router, RouterOptions};
use routectl_testkit::ScopedEnv;
use routectl_usage::test_support::start_writer;
use routectl_usage::{BatchCommit, CHANNEL_CAPACITY, CapabilityEvent, UsageHandle};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::build_router_from_config;
use super::capability_rebuild::warm_capability_registry_from_ledger;
use super::ledger_reader::epoch_ms_now;
use super::reload::handle_config_reload;
use super::test_support::{drain_usage_writer_strict, never_shutdown};

const KEY_ENV: &str = "ROUTECTL_REPLAY_SWITCH_RELOAD_KEY";
const MODEL: &str = "m";
const LANE: &str = "pr#upstream";
const KIND: &str = "openai-responses";
/// An artifact under the unestablished tag: nonportable onto the api-key
/// (codex) lane, so the router decides its carry, and carried by the egress
/// itself, so the wire shows the router's decision.
const REPLAY_KEY: &str = "reasoning_replay:gray";
const ARTIFACT_BLOB: &str = "rsn_switch-reload-artifact-0001";

/// One Responses SSE frame per JSON value, each named by its `type`.
fn sse(frames: &[Value]) -> String {
    frames
        .iter()
        .map(|data| {
            format!(
                "event: {}\ndata: {data}\n\n",
                data["type"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// A completed Responses stream carrying one visible text item.
fn responses_answer() -> ResponseTemplate {
    let message = json!({"type": "message", "id": "msg_1", "role": "assistant",
                         "status": "completed",
                         "content": [{"type": "output_text", "text": "ok", "annotations": []}]});
    let done = json!({
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": "completed", "model": "upstream", "output": [message],
        "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
    });
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let body = sse(&[
        json!({"type": "response.created", "response": created}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"type": "message", "id": "msg_1", "role": "assistant",
                        "status": "in_progress", "content": []}}),
        json!({"type": "response.content_part.added", "output_index": 0, "content_index": 0,
               "part": {"type": "output_text", "text": "", "annotations": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
               "delta": "ok"}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": message}),
        json!({"type": "response.completed", "response": done}),
    ]);
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

fn config_text(enabled: bool, origin: &str, db_path: &std::path::Path) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
         [usage]\ndb_path = \"{}\"\n\n\
         [capability]\nenabled = {enabled}\n\n\
         [providers.pr]\nformat = \"openai-responses\"\nbase_url = \"{origin}/v1\"\n\
         credential = \"env://{KEY_ENV}\"\nauth = \"bearer\"\n\n\
         [models.{MODEL}]\nprovider = \"pr\"\nupstream = \"upstream\"\n",
        db_path.display()
    )
}

fn req_carrying_artifact() -> ChatRequest {
    let user = Message {
        role: Role::User,
        content: MessageContent::Text("question".into()),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    };
    let assistant = Message {
        role: Role::Assistant,
        content: MessageContent::Text("prior answer".into()),
        reasoning_details: vec![ReasoningDetail {
            kind: ReasoningDetailKind::Encrypted,
            id: Some("rs_1".into()),
            format: Some(OPENAI_RESPONSES_V1.to_string()),
            index: None,
            payload: json!({"encrypted_content": ARTIFACT_BLOB}),
        }],
        ..user.clone()
    };
    let follow_up = Message {
        content: MessageContent::Text("follow-up".into()),
        ..user.clone()
    };
    ChatRequest {
        model: MODEL.into(),
        messages: vec![user, assistant, follow_up].into(),
        stream: Some(true),
        ..Default::default()
    }
}

/// Stream one request through the published router to its end.
async fn stream_one(swap: &ArcSwap<Router>) {
    let dispatched = swap
        .load_full()
        .stream_with_options(req_carrying_artifact(), RouterOptions::default())
        .await;
    let body = dispatched.result.expect("the stream opened");
    let chunks = body.collect::<Vec<_>>().await;
    assert!(chunks.iter().all(Result::is_ok), "the stream served");
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(dispatched.meta.cleared_capabilities.is_empty());
}

/// Whether each body the origin received carried the artifact, in order.
async fn wire_carried(origin: &MockServer) -> Vec<bool> {
    origin
        .received_requests()
        .await
        .expect("recording is on")
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).contains(ARTIFACT_BLOB))
        .collect()
}

fn replay_entry(swap: &ArcSwap<Router>) -> LearnedRegistryEntry {
    let mut entries: Vec<LearnedRegistryEntry> = swap
        .load()
        .learned_capability_snapshot()
        .into_iter()
        .filter(|entry| entry.feature_key == REPLAY_KEY)
        .collect();
    assert_eq!(entries.len(), 1, "one resident replay entry");
    entries.remove(0)
}

fn commit_off_runtime(usage: &UsageHandle, events: Vec<CapabilityEvent>) -> BatchCommit {
    std::thread::scope(|scope| {
        scope
            .spawn(|| usage.commit_capability_events_blocking(events, 1))
            .join()
            .expect("commit thread")
    })
}

fn warm_off_runtime(db_path: &std::path::Path, router: &Router, usage: &UsageHandle) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                warm_capability_registry_from_ledger(db_path, router, usage);
            })
            .join()
            .expect("warm thread");
    });
}

/// Every capability row as (id, ts, lane, capability, verdict), in order.
fn ledger_rows(path: &std::path::Path) -> Vec<(i64, i64, String, String, String)> {
    let conn = rusqlite::Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare(
            "SELECT id, ts, COALESCE(lane_key, ''), COALESCE(capability, ''), \
             COALESCE(verdict, '') FROM capability_events ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .expect("query")
    .collect::<Result<Vec<_>, _>>()
    .expect("rows")
}

#[tokio::test]
#[serial_test::serial]
async fn a_live_reload_turning_learning_off_and_on_suspends_and_restores_a_resident_replay_negative()
 {
    // Mutation check: drop the switch guard in `plan_replay_carry` -> red on
    // step 2 only (the resident negative strips the carry while learning is
    // off); steps 1 and 3 show the same wire either way.

    // Arrange: a daemon with learning on, warmed from a real ledger holding one
    // recent replay negative for the lane, so it is resident and acting.
    let dir = tempfile::tempdir().expect("scratch dir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    let origin = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(responses_answer())
        .mount(&origin)
        .await;
    let db_path = dir.path().join("usage.db");
    let cfg_path = dir.path().join("config.toml");
    let write_config = |enabled| {
        std::fs::write(&cfg_path, config_text(enabled, &origin.uri(), &db_path)).expect("write")
    };
    write_config(true);
    let config = Arc::new(
        routectl_router::parse_config(&config_text(true, &origin.uri(), &db_path))
            .expect("fixture parses"),
    );
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let router = build_router_from_config(config.clone(), secrets.clone())
        .await
        .expect("initial router build");
    let catalog = i64::from(router.catalog_version());
    let now = epoch_ms_now();
    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let seeded = commit_off_runtime(
        &usage,
        vec![
            CapabilityEvent::tombstone(now - 10_000, catalog, 0),
            CapabilityEvent {
                ts: now - 5_000,
                lane_key: LANE.to_string(),
                capability: REPLAY_KEY.to_string(),
                verdict: "broken".to_string(),
                phase: "f1".to_string(),
                source: "live".to_string(),
                tier: "self-identifying".to_string(),
                evidence_class: None,
                upstream_token: None,
                catalog_version: catalog,
                overlay_revision: 0,
                provider_kind: Some(KIND.to_string()),
                vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
            },
        ],
    );
    assert_eq!(seeded, BatchCommit::Committed { rows: 2 }, "seeded");
    let seeded_rows = ledger_rows(&db_path);
    warm_off_runtime(&db_path, &router, &usage);
    let swap = Arc::new(ArcSwap::from_pointee(router));
    let resident = replay_entry(&swap);
    let acting = |entry: &LearnedRegistryEntry| entry.expires_at > std::time::Instant::now();
    assert!(acting(&resident), "premise: the negative acts");
    let reload = |current: Arc<routectl_router::Config>| {
        let (cfg_path, secrets, swap, usage) = (&cfg_path, secrets.clone(), &swap, &usage);
        async move {
            Box::pin(handle_config_reload(
                Some(cfg_path),
                &current,
                secrets,
                swap,
                usage,
                &mut never_shutdown(),
            ))
            .await
            .expect("the reload applies")
            .expect("a successful reload returns its config")
        }
    };

    // Act: step 1, learning on.
    stream_one(&swap).await;
    let entry_step_1 = replay_entry(&swap);
    // Step 2: learning off, published through the production reload.
    let before_off = swap.load_full();
    write_config(false);
    let config_off = reload(config.clone()).await;
    assert!(!Arc::ptr_eq(&before_off, &swap.load_full()), "a new router");
    assert!(!config_off.capability.enabled, "premise: learning is off");
    stream_one(&swap).await;
    let entry_step_2 = replay_entry(&swap);
    // Step 3: learning back on through the same path.
    write_config(true);
    let config_on = reload(config_off).await;
    assert!(config_on.capability.enabled, "premise: learning is on");
    stream_one(&swap).await;
    let entry_step_3 = replay_entry(&swap);
    drop(swap);
    drop(usage);
    drain_usage_writer_strict(writer).await;

    // Assert: what reached the wire per step, all three shown together. Only
    // the learning-off step carried the artifact as the client sent it.
    assert_eq!(
        wire_carried(&origin).await,
        vec![false, true, false],
        "per step: stripped before send, carried as sent, stripped again",
    );
    // The same resident negative, still acting, through every step.
    for (step, entry) in [(1, &entry_step_1), (2, &entry_step_2), (3, &entry_step_3)] {
        assert_eq!(
            entry, &resident,
            "step {step}: the resident entry is unchanged"
        );
        assert!(acting(entry), "step {step}: still acting");
    }
    // Nothing was written: not by the requests, not by the reloads.
    assert_eq!(
        ledger_rows(&db_path),
        seeded_rows,
        "no row added or changed"
    );
}
