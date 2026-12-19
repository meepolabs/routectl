//! A refused streamed reply through the whole daemon path, persisted and
//! restarted: the real Chat and Responses ingresses, a router built from
//! config whose openai-compat and openai-responses egresses read synthetic
//! SSE from a loopback mock, the render task's natural-end settle after
//! end-of-stream, a real usage writer on a scratch ledger shut down cleanly,
//! the rows read back from that ledger, and a fresh router warmed from it.
//!
//! Every reply ends with a clean stop and a prompt-cache read. A refused
//! turn must leave no verified row and nothing resident after the restart;
//! its clean twin, on the same lane, must leave both.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, header};
use routectl_core::capability::{PROMPT_CACHING, Verdict};
use routectl_router::{Config, ModelEntry, ProviderEntry, Router};
use routectl_usage::{CHANNEL_CAPACITY, CapabilityEvent, UsageHandle, UsageWriter, open};
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::test_support::drain_usage_writer_strict;

const PROVIDER: &str = "p";
const NICKNAME: &str = "m";
const LANE_KEY: &str = "p#upstream";
const REFUSAL: &str = "I can't help with that.";
/// The client session every turn names, so the K and calibration samples
/// that a turn records under its session are taken.
const SESSION: &str = "refusal-parity-session";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    ChatOverCompat,
    ResponsesOverResponses,
    ChatOverResponses,
}

impl Lane {
    const ALL: [Self; 3] = [
        Self::ChatOverCompat,
        Self::ResponsesOverResponses,
        Self::ChatOverResponses,
    ];

    const fn egress_is_responses(self) -> bool {
        !matches!(self, Self::ChatOverCompat)
    }

    const fn ingress_is_responses(self) -> bool {
        matches!(self, Self::ResponsesOverResponses)
    }
}

#[derive(Clone, Copy, Debug)]
struct Reply {
    text: Option<&'static str>,
    reasoning: Option<&'static str>,
    refusal: bool,
    /// Whether a Responses upstream sends the refusal as
    /// `response.refusal.*` events, or only as a part of the message item
    /// and the terminal body.
    refusal_events: bool,
}

const CLEAN: Reply = Reply {
    text: Some("Here is"),
    reasoning: None,
    refusal: false,
    refusal_events: true,
};
const TEXT_THEN_REFUSAL: Reply = Reply {
    text: Some("Here is"),
    reasoning: None,
    refusal: true,
    refusal_events: true,
};
const REASONING_THEN_REFUSAL: Reply = Reply {
    text: None,
    reasoning: Some("thinking"),
    refusal: true,
    refusal_events: true,
};
const REFUSAL_ONLY: Reply = Reply {
    text: None,
    reasoning: None,
    refusal: true,
    refusal_events: true,
};

/// `reply` with its refusal only in the message item and terminal body.
const fn body_only(reply: Reply) -> Reply {
    Reply {
        refusal_events: false,
        ..reply
    }
}

// --- upstream wire ----------------------------------------------------------

fn data_lines(frames: &[Value]) -> String {
    frames.iter().fold(String::new(), |mut wire, frame| {
        if let Some(kind) = frame.get("type").and_then(Value::as_str) {
            wire.push_str(&format!("event: {kind}\n"));
        }
        wire.push_str(&format!("data: {frame}\n\n"));
        wire
    })
}

fn compat_frame(delta: &Value, finish: &Value) -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion.chunk", "model": "upstream",
        "created": 1_700_000_000_i64,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
    })
}

fn compat_wire(reply: Reply) -> String {
    let mut frames = vec![compat_frame(&json!({"role": "assistant"}), &Value::Null)];
    if let Some(reasoning) = reply.reasoning {
        frames.push(compat_frame(
            &json!({"reasoning_content": reasoning}),
            &Value::Null,
        ));
    }
    if let Some(text) = reply.text {
        frames.push(compat_frame(&json!({"content": text}), &Value::Null));
    }
    if reply.refusal {
        frames.push(compat_frame(&json!({"refusal": REFUSAL}), &Value::Null));
    }
    frames.push(compat_frame(&json!({}), &json!("stop")));
    frames.push(json!({
        "id": "chatcmpl-1", "object": "chat.completion.chunk", "model": "upstream",
        "created": 1_700_000_000_i64, "choices": [],
        "usage": {"prompt_tokens": 40, "completion_tokens": 5, "total_tokens": 45,
                  "prompt_tokens_details": {"cached_tokens": 32}}
    }));
    let mut wire = data_lines(&frames);
    wire.push_str("data: [DONE]\n\n");
    wire
}

fn responses_output(reply: Reply) -> Vec<Value> {
    let mut output = Vec::new();
    if let Some(reasoning) = reply.reasoning {
        output.push(json!({"type": "reasoning", "id": "rs_1",
                           "summary": [{"type": "summary_text", "text": reasoning}]}));
    }
    let mut content = Vec::new();
    if let Some(text) = reply.text {
        content.push(json!({"type": "output_text", "text": text, "annotations": []}));
    }
    if reply.refusal {
        content.push(json!({"type": "refusal", "refusal": REFUSAL}));
    }
    if !content.is_empty() {
        output.push(
            json!({"type": "message", "id": "msg_1", "role": "assistant",
                           "status": "completed", "content": content}),
        );
    }
    output
}

fn responses_body(reply: Reply, status: &str) -> Value {
    let output = if status == "in_progress" {
        Vec::new()
    } else {
        responses_output(reply)
    };
    json!({
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": status, "model": "upstream", "output": output,
        "usage": {"input_tokens": 40, "output_tokens": 5, "total_tokens": 45,
                  "input_tokens_details": {"cached_tokens": 32}}
    })
}

fn responses_wire(reply: Reply) -> String {
    let mut events = vec![json!({"type": "response.created",
                                 "response": responses_body(reply, "in_progress")})];
    let output = responses_output(reply);
    let mut idx = 0;
    if let Some(reasoning) = reply.reasoning {
        events.extend([
            json!({"type": "response.output_item.added", "output_index": idx,
                   "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
            json!({"type": "response.reasoning_summary_text.delta", "output_index": idx,
                   "item_id": "rs_1", "summary_index": 0, "delta": reasoning}),
            json!({"type": "response.output_item.done", "output_index": idx,
                   "item": output[0]}),
        ]);
        idx += 1;
    }
    if reply.text.is_some() || reply.refusal {
        events.push(
            json!({"type": "response.output_item.added", "output_index": idx,
                           "item": {"type": "message", "id": "msg_1", "role": "assistant",
                                    "status": "in_progress", "content": []}}),
        );
        if let Some(text) = reply.text {
            events.push(
                json!({"type": "response.output_text.delta", "output_index": idx,
                               "item_id": "msg_1", "content_index": 0, "delta": text}),
            );
        }
        if reply.refusal && reply.refusal_events {
            let part = usize::from(reply.text.is_some());
            events.extend([
                json!({"type": "response.content_part.added", "output_index": idx,
                       "item_id": "msg_1", "content_index": part,
                       "part": {"type": "refusal", "refusal": ""}}),
                json!({"type": "response.refusal.delta", "output_index": idx,
                       "item_id": "msg_1", "content_index": part, "delta": REFUSAL}),
                json!({"type": "response.refusal.done", "output_index": idx,
                       "item_id": "msg_1", "content_index": part, "refusal": REFUSAL}),
            ]);
        }
        events.push(
            json!({"type": "response.output_item.done", "output_index": idx,
                           "item": output.last().cloned().expect("message item")}),
        );
    }
    events.push(json!({"type": "response.completed",
                       "response": responses_body(reply, "completed")}));
    data_lines(&events)
}

async fn upstream(lane: Lane, reply: Reply) -> MockServer {
    let (route, wire) = if lane.egress_is_responses() {
        ("/responses", responses_wire(reply))
    } else {
        ("/chat/completions", compat_wire(reply))
    };
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(wire),
        )
        .mount(&server)
        .await;
    server
}

// --- the daemon -------------------------------------------------------------

fn config(lane: Lane, base: &str) -> Config {
    let entry = if lane.egress_is_responses() {
        ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
            .with_openai_responses_auth_kind(routectl_providers::openai_responses::AuthKind::ApiKey)
            .with_openai_responses_base_url(base)
    } else {
        ProviderEntry::openai_compat(base, crate::test_secret::file_ref("k"))
    };
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config.providers.insert(PROVIDER.into(), entry);
    config
        .models
        .insert(NICKNAME.into(), ModelEntry::new(PROVIDER, "upstream"));
    config
}

async fn build_router(config: Config, cookies: &Path) -> Router {
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        secrets,
        cookies.join("chatgpt.json"),
        false,
    )
    .await
    .expect("build router")
}

fn request_body(lane: Lane) -> Bytes {
    let body = if lane.ingress_is_responses() {
        json!({"model": NICKNAME, "stream": true, "input": "q"})
    } else {
        json!({
            "model": NICKNAME, "stream": true, "max_tokens": 16,
            "messages": [{"role": "user", "content": "q"}]
        })
    };
    Bytes::from(serde_json::to_vec(&body).expect("request body"))
}

fn headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert("x-session-id", HeaderValue::from_static(SESSION));
    headers
}

/// Wait until the writer has settled every capability event it accepted.
async fn wait_drained(handle: &UsageHandle) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let counters = handle.counters();
        let settled =
            counters.capability_events_persisted() + counters.capability_events_superseded();
        if settled >= counters.capability_events_enqueued() {
            return;
        }
        assert!(Instant::now() < deadline, "capability events never drained");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// `(lane_key, capability, verdict)` of every non-tombstone ledger row.
fn ledger_rows(ledger: &Path) -> Vec<(String, String, String)> {
    let db = open(ledger).expect("open ledger");
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT lane_key, capability, verdict FROM capability_events \
             WHERE verdict != 'tombstone' ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows")
}

/// `(lane_key, capability, verdict)` of every entry resident in `router`.
fn resident(router: &Router) -> Vec<(String, String, Verdict)> {
    router
        .learned_capability_snapshot()
        .into_iter()
        .map(|e| (e.state_key, e.feature_key, e.verdict))
        .collect()
}

/// The request row columns a refusal must not move: everything the turn
/// accounted except its identity and timing.
const ACCOUNTED_COLUMNS: &str = "ingress_dialect, requested_model, model, upstream, provider, \
     provider_kind, session_id, stream, outcome, http_status, error_class, finish_reason, \
     attempt_count, fallback_count, input_tokens, output_tokens, reasoning_tokens, cache_read, \
     cache_write_5m, cache_write_1h, server_tool_use, calib_estimated_tokens, calib_prompt_tokens";

/// The accounted columns of every request row, as text, in row order.
fn request_rows(ledger: &Path) -> Vec<Vec<Option<String>>> {
    let db = open(ledger).expect("open ledger");
    let columns = ACCOUNTED_COLUMNS.split(',').count();
    let mut stmt = db
        .conn()
        .prepare(&format!(
            "SELECT {ACCOUNTED_COLUMNS}, extra FROM requests ORDER BY rowid"
        ))
        .expect("prepare");
    stmt.query_map([], |row| {
        (0..=columns)
            .map(|i| {
                row.get::<_, Option<rusqlite::types::Value>>(i)
                    .map(|v| v.map(|v| format!("{v:?}")))
            })
            .collect()
    })
    .expect("query")
    .collect::<Result<Vec<_>, _>>()
    .expect("rows")
}

/// The K samples the turn recorded, as `(session, kind, model, reuse)`;
/// timestamps differ between runs and are left out.
fn k_samples(router: &Router) -> Vec<(String, String, String, Vec<bool>)> {
    let mut samples: Vec<_> = router
        .k_session_store
        .export_entries()
        .into_iter()
        .map(|(key, window)| {
            (
                key.session_key,
                key.provider_kind,
                key.model,
                window.iter().map(|s| s.observed_reuse).collect(),
            )
        })
        .collect();
    samples.sort();
    samples
}

/// What one streamed turn left behind.
struct Turn {
    client_body: String,
    live: Vec<(String, String, Verdict)>,
    persisted: Vec<(String, String, String)>,
    restarted: Vec<(String, String, Verdict)>,
    /// The accounted columns of the persisted request row.
    request: Vec<Vec<Option<String>>>,
    k_samples: Vec<(String, String, String, Vec<bool>)>,
    calibration_lanes: Vec<(String, String)>,
}

/// One streamed turn through the daemon, the writer shut down, the ledger
/// read back, and a fresh router warmed from it.
async fn turn(lane: Lane, reply: Reply) -> Turn {
    let tmp = TempDir::new().expect("tempdir");
    let upstream = upstream(lane, reply).await;
    let live = build_router(config(lane, &upstream.uri()), tmp.path()).await;
    let ledger = tmp.path().join("usage.db");
    let (handle, writer) = UsageWriter::start(ledger.clone(), CHANNEL_CAPACITY, 0);
    let ts = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis(),
    )
    .expect("ms fits");
    handle.try_send_capability_event_in_generation(
        CapabilityEvent::tombstone(
            ts,
            i64::from(live.catalog_version()),
            i64::try_from(live.overlay_revision()).expect("overlay fits"),
        ),
        1,
    );
    let swap = Arc::new(ArcSwap::from_pointee(live));
    let state = AppState::for_test_with_usage(Arc::clone(&swap), handle.clone());

    let resp = if lane.ingress_is_responses() {
        ingress_handle(
            state,
            headers(),
            None,
            Ok(request_body(lane)),
            ResponsesIngress,
        )
        .await
    } else {
        ingress_handle(
            state,
            headers(),
            None,
            Ok(request_body(lane)),
            OpenAiIngress,
        )
        .await
    };
    assert!(resp.status().is_success(), "{lane:?}: {}", resp.status());
    let client_body = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("client body");
    let client_body = String::from_utf8_lossy(&client_body).into_owned();
    wait_drained(&handle).await;
    let published = swap.load_full();
    let live = resident(&published);
    let k_samples = k_samples(&published);
    let mut calibration_lanes = published.calibration_lanes();
    calibration_lanes.sort();
    drop(published);
    drop(handle);
    drop(swap);
    drain_usage_writer_strict(writer).await;
    let persisted = ledger_rows(&ledger);
    let request = request_rows(&ledger);

    let restarted = build_router(config(lane, &upstream.uri()), tmp.path()).await;
    let (scratch, scratch_writer) =
        UsageWriter::start(tmp.path().join("scratch.db"), CHANNEL_CAPACITY, 0);
    std::thread::scope(|scope| {
        scope
            .spawn(|| warm_capability_registry_from_ledger(&ledger, &restarted, &scratch))
            .join()
            .expect("warm thread");
    });
    drop(scratch);
    drain_usage_writer_strict(scratch_writer).await;
    Turn {
        client_body,
        live,
        persisted,
        restarted: resident(&restarted),
        request,
        k_samples,
        calibration_lanes,
    }
}

fn verified_cache_cell() -> (String, String, Verdict) {
    (
        LANE_KEY.to_string(),
        PROMPT_CACHING.to_string(),
        Verdict::VerifiedWorking,
    )
}

fn verified_cache_row() -> (String, String, String) {
    (
        LANE_KEY.to_string(),
        PROMPT_CACHING.to_string(),
        Verdict::VerifiedWorking.as_str().to_string(),
    )
}

/// The clean twin on each lane: one verified row persisted, resident live
/// and after the restart. The control that the refused rows' zero below is
/// the refusal, not a harness that never persists.
#[tokio::test]
async fn a_clean_stream_persists_a_verified_cache_row_that_survives_restart() {
    for lane in Lane::ALL {
        // Act
        let out = Box::pin(turn(lane, CLEAN)).await;

        // Assert
        assert!(out.client_body.contains("Here is"), "{lane:?}: client text");
        assert_eq!(out.live, vec![verified_cache_cell()], "{lane:?}: live");
        assert_eq!(
            out.persisted,
            vec![verified_cache_row()],
            "{lane:?}: ledger"
        );
        assert_eq!(
            out.restarted,
            vec![verified_cache_cell()],
            "{lane:?}: restart"
        );
    }
}

/// A refused turn that reaches its natural end persists nothing and
/// nothing comes back after a restart. Beside it, the client output each
/// row delivers today is pinned as a characterization of current behavior,
/// not the intended product behavior: a Chat client receives no trace of
/// the refusal, and a Responses client receives the refusal events only
/// when the message item already carried text.
#[tokio::test]
async fn refused_stream_never_persists_a_verified_row_across_restart() {
    // (lane, name, reply, whether the client receives the refusal text)
    let rows = [
        (
            Lane::ChatOverCompat,
            "text then refusal",
            TEXT_THEN_REFUSAL,
            false,
        ),
        (
            Lane::ChatOverCompat,
            "reasoning then refusal",
            REASONING_THEN_REFUSAL,
            false,
        ),
        (
            Lane::ResponsesOverResponses,
            "text then refusal",
            TEXT_THEN_REFUSAL,
            true,
        ),
        (
            Lane::ResponsesOverResponses,
            "reasoning then refusal",
            REASONING_THEN_REFUSAL,
            false,
        ),
        (
            Lane::ResponsesOverResponses,
            "refusal alone",
            REFUSAL_ONLY,
            false,
        ),
        (
            Lane::ChatOverResponses,
            "text then refusal",
            TEXT_THEN_REFUSAL,
            false,
        ),
        (
            Lane::ChatOverResponses,
            "reasoning then refusal",
            REASONING_THEN_REFUSAL,
            false,
        ),
        (
            Lane::ResponsesOverResponses,
            "text then refusal, body only",
            body_only(TEXT_THEN_REFUSAL),
            false,
        ),
        (
            Lane::ResponsesOverResponses,
            "reasoning then refusal, body only",
            body_only(REASONING_THEN_REFUSAL),
            false,
        ),
        (
            Lane::ChatOverResponses,
            "text then refusal, body only",
            body_only(TEXT_THEN_REFUSAL),
            false,
        ),
        (
            Lane::ChatOverResponses,
            "reasoning then refusal, body only",
            body_only(REASONING_THEN_REFUSAL),
            false,
        ),
    ];
    let mut client = Vec::new();
    let mut failures = Vec::new();
    for (lane, name, reply, delivered) in rows {
        // Act
        let out = Box::pin(turn(lane, reply)).await;

        // Assert: client output as delivered today.
        let name = format!("{lane:?} / {name}");
        let seen = out.client_body.contains(REFUSAL);
        if seen != delivered {
            client.push(format!(
                "{name}: refusal delivered {seen}, pinned {delivered}"
            ));
        }
        // The evidence at each level, collected so every row reports.
        if !out.live.is_empty() {
            failures.push(format!("{name}: live registry {:?}", out.live));
        }
        if !out.persisted.is_empty() {
            failures.push(format!("{name}: ledger rows {:?}", out.persisted));
        }
        if !out.restarted.is_empty() {
            failures.push(format!("{name}: after restart {:?}", out.restarted));
        }
    }
    assert!(
        client.is_empty(),
        "client output moved:\n{}",
        client.join("\n")
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Only capability evidence tells a refused turn from its clean twin: the
/// accounted request row (tokens, cache, outcome, calibration pair), the K
/// samples and the calibration lanes the two record are the same, while
/// the clean twin's verified cache row is the one thing the refused turn
/// does not leave.
#[tokio::test]
async fn a_refused_turn_differs_from_its_clean_twin_only_in_capability_evidence() {
    let twins = [
        (Lane::ChatOverCompat, TEXT_THEN_REFUSAL),
        (Lane::ResponsesOverResponses, TEXT_THEN_REFUSAL),
        (Lane::ChatOverResponses, TEXT_THEN_REFUSAL),
        (Lane::ResponsesOverResponses, body_only(TEXT_THEN_REFUSAL)),
    ];
    for (lane, refused_reply) in twins {
        // Act
        let refused = Box::pin(turn(lane, refused_reply)).await;
        let clean = Box::pin(turn(lane, CLEAN)).await;

        // Assert
        let name = format!("{lane:?} / {refused_reply:?}");
        assert_eq!(refused.request.len(), 1, "{name}: one request row");
        assert_eq!(refused.request, clean.request, "{name}: request row");
        assert!(
            !clean.k_samples.is_empty(),
            "{name}: premise: the session records a K sample"
        );
        assert_eq!(refused.k_samples, clean.k_samples, "{name}: K samples");
        assert!(
            !clean.calibration_lanes.is_empty(),
            "{name}: premise: the turn records a calibration sample; request row {:?}",
            clean.request
        );
        assert_eq!(
            refused.calibration_lanes, clean.calibration_lanes,
            "{name}: calibration lanes"
        );
        assert_eq!(clean.persisted, vec![verified_cache_row()], "{name}");
        assert_eq!(refused.persisted, Vec::new(), "{name}");
    }
}
