//! Refusal parity through a real streaming dispatch: the real openai-compat
//! and openai-responses egresses read synthetic SSE from a loopback mock,
//! then the router's first-content gate, its fallback walk and breaker, the
//! evidence carrier and its natural-end settle into the learned registry.
//! Each reply is also dispatched complete, as its twin.
//!
//! Every reply ends with a clean stop and a prompt-cache read, the evidence a
//! refused turn must never turn into a verified capability. The chain is
//! `alias -> [m1, m2]`: `m1` serves the reply under test, `m2` is a clean
//! openai-compat fallback whose reply verifies nothing, so every registry
//! entry and every breaker debit is attributable to `m1`.
//!
//! Lanes: Chat ingress over openai-compat (fidelity), Responses ingress over
//! openai-responses (fidelity), and Chat and Messages ingress over
//! openai-responses (translation). The refusal text rides to the client on
//! each.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::stream::StreamExt;
use routectl_core::capability::{PROMPT_CACHING, Verdict};
use routectl_core::failure_class::{FailureClass, classify};
use routectl_core::{ChatChunk, ChatRequest, Error, Provider, RequestProvenance};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_providers::openai_responses::{AuthKind, OpenAiResponsesConfig};
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::refusal_tests::{
    CLEAN, REASONING_THEN_REFUSAL, REFUSAL_ONLY, ROLE_AND_FINISH, Reply, TEXT_THEN_REFUSAL,
    compat_complete, compat_frame, compat_head, compat_stream,
};
use crate::config::{AliasValue, Config, ProviderEntry};
use crate::cookie_jar_test_support::ScratchJar;
use crate::resolved::ResolvedModel;
use crate::router::{DispatchMeta, EvidencePolicy, Router, RouterOptions};

const ALIAS: &str = "alias";
const FALLBACK_TEXT: &str = "fallback answer";
const REFUSAL_TEXT: &str = "I can't help with that.";

const VERIFIED_ONLY: EvidencePolicy = EvidencePolicy {
    admit_suspect: false,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    ChatOverCompat,
    ResponsesOverResponses,
    ChatOverResponses,
    MessagesOverResponses,
}

impl Lane {
    const fn provenance(self) -> RequestProvenance {
        match self {
            Self::ChatOverCompat | Self::ChatOverResponses => RequestProvenance::OpenaiIngress,
            Self::ResponsesOverResponses => RequestProvenance::ResponsesIngress,
            Self::MessagesOverResponses => RequestProvenance::AnthropicIngress,
        }
    }

    const fn is_responses(self) -> bool {
        !matches!(self, Self::ChatOverCompat)
    }
}

/// What the upstream does after the reply's head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tail {
    /// A clean stop with a prompt-cache read, then the stream's end.
    Stop,
    /// An in-band upstream failure instead of the stop.
    Error,
}

// --- upstream wire ----------------------------------------------------------

fn sse(frames: &[Value]) -> String {
    frames.iter().fold(String::new(), |mut wire, frame| {
        if let Some(kind) = frame.get("type").and_then(Value::as_str) {
            wire.push_str(&format!("event: {kind}\n"));
        }
        wire.push_str(&format!("data: {frame}\n\n"));
        wire
    })
}

fn compat_wire(reply: Reply, tail: Tail) -> String {
    let lines = match tail {
        Tail::Stop => compat_stream(reply),
        Tail::Error => {
            let mut frames = compat_head(reply);
            frames.push(
                json!({"error": {"message": "overloaded", "type": "server_error",
                                         "code": "server_error"}}),
            );
            frames.iter().map(Value::to_string).collect()
        }
    };
    lines.iter().fold(String::new(), |mut wire, line| {
        wire.push_str(&format!("data: {line}\n\n"));
        wire
    })
}

/// The Responses output items of `reply`, as the terminal body lists them.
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
    if let Some(refusal) = reply.refusal {
        content.push(json!({"type": "refusal", "refusal": refusal}));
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
    json!({
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": status, "model": "upstream",
        "output": if status == "in_progress" { json!([]) } else { json!(responses_output(reply)) },
        "usage": {"input_tokens": 40, "output_tokens": 5, "total_tokens": 45,
                  "input_tokens_details": {"cached_tokens": 32}}
    })
}

/// The events of `reply` as a Responses stream, in the order the upstream
/// emits them, ending in `response.completed` or, for an error tail,
/// `response.failed`.
fn responses_wire(reply: Reply, tail: Tail) -> String {
    responses_wire_with(reply, tail, RefusalCarriage::EventsAndBody)
}

/// Where a Responses upstream puts a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefusalCarriage {
    /// `response.refusal.*` events, and a part of the message item and of
    /// the terminal body.
    EventsAndBody,
    /// Only the part of the message item and of the terminal body.
    BodyOnly,
    /// Only the `response.refusal.*` events.
    EventsOnly,
}

/// [`responses_wire`], with the refusal carried as `carriage` says.
fn responses_wire_with(reply: Reply, tail: Tail, carriage: RefusalCarriage) -> String {
    let refusal_events = carriage != RefusalCarriage::BodyOnly;
    let body_reply = if carriage == RefusalCarriage::EventsOnly {
        Reply {
            refusal: None,
            ..reply
        }
    } else {
        reply
    };
    let mut events = vec![json!({"type": "response.created",
                                 "response": responses_body(reply, "in_progress")})];
    let mut idx = 0;
    if let Some(reasoning) = reply.reasoning {
        events.extend([
            json!({"type": "response.output_item.added", "output_index": idx,
                   "item": {"type": "reasoning", "id": "rs_1", "summary": []}}),
            json!({"type": "response.reasoning_summary_text.delta", "output_index": idx,
                   "item_id": "rs_1", "summary_index": 0, "delta": reasoning}),
            json!({"type": "response.output_item.done", "output_index": idx,
                   "item": responses_output(body_reply)[0]}),
        ]);
        idx += 1;
    }
    if reply.text.is_some() || reply.refusal.is_some() {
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
        if let Some(refusal) = reply.refusal.filter(|_| refusal_events) {
            let part = usize::from(reply.text.is_some());
            events.extend([
                json!({"type": "response.content_part.added", "output_index": idx,
                       "item_id": "msg_1", "content_index": part,
                       "part": {"type": "refusal", "refusal": ""}}),
                json!({"type": "response.refusal.delta", "output_index": idx,
                       "item_id": "msg_1", "content_index": part, "delta": refusal}),
                json!({"type": "response.refusal.done", "output_index": idx,
                       "item_id": "msg_1", "content_index": part, "refusal": refusal}),
            ]);
        }
        if tail == Tail::Stop {
            let message = responses_output(body_reply).last().cloned().unwrap_or_else(
                || json!({"type": "message", "id": "msg_1", "role": "assistant", "content": []}),
            );
            events.push(
                json!({"type": "response.output_item.done", "output_index": idx,
                               "item": message}),
            );
        }
    }
    events.push(match tail {
        Tail::Stop => json!({"type": "response.completed",
                             "response": responses_body(body_reply, "completed")}),
        Tail::Error => json!({"type": "response.failed", "response": {
            "id": "resp_1", "status": "failed", "model": "upstream", "output": [],
            "error": {"code": "server_error", "message": "overloaded"}}}),
    });
    sse(&events)
}

fn event_stream(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

/// A Responses mock whose stream carries the refusal only as `carriage`
/// says.
async fn carried_upstream(reply: Reply, carriage: RefusalCarriage) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(event_stream(responses_wire_with(
            reply,
            Tail::Stop,
            carriage,
        )))
        .mount(&server)
        .await;
    server
}

/// A mock serving `reply` on `lane`'s egress path: streamed to a streaming
/// request, and complete (openai-compat) or streamed (openai-responses,
/// whose egress reads every answer as a stream) otherwise.
async fn upstream(lane: Lane, reply: Reply, tail: Tail) -> MockServer {
    let server = MockServer::start().await;
    if lane.is_responses() {
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(event_stream(responses_wire(reply, tail)))
            .mount(&server)
            .await;
        return server;
    }
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(event_stream(compat_wire(reply, tail)))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(compat_complete(reply)))
        .with_priority(2)
        .mount(&server)
        .await;
    server
}

/// The clean fallback: text and a stop, no usage, so it verifies nothing.
async fn fallback_upstream() -> MockServer {
    let frames = [
        compat_frame(
            &json!({"role": "assistant", "content": FALLBACK_TEXT}),
            &Value::Null,
        ),
        compat_frame(&json!({}), &json!("stop")),
    ];
    let mut wire: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
    wire.push_str("data: [DONE]\n\n");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(event_stream(wire))
        .mount(&server)
        .await;
    server
}

// --- the router -------------------------------------------------------------

struct Rig {
    router: Router,
    primary: MockServer,
    _fallback: MockServer,
    _jar: ScratchJar,
}

async fn rig(lane: Lane, reply: Reply, tail: Tail) -> Rig {
    rig_over(lane, upstream(lane, reply, tail).await).await
}

async fn rig_over(lane: Lane, primary: MockServer) -> Rig {
    let fallback = fallback_upstream().await;
    let jar = ScratchJar::new();
    let (entry, provider): (ProviderEntry, Arc<dyn Provider>) = if lane.is_responses() {
        let mut cfg = OpenAiResponsesConfig::new("p1", "k");
        cfg.auth_kind = AuthKind::ApiKey;
        cfg.base_url = primary.uri();
        (
            ProviderEntry::openai_responses("env://TEST_KEY").with_base_url(primary.uri()),
            Arc::new(jar.provider(cfg)),
        )
    } else {
        (
            ProviderEntry::openai_compat(primary.uri(), "env://TEST_KEY"),
            Arc::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new(
                "p1",
                primary.uri(),
                "k",
            ))),
        )
    };
    let mut config = Config::default();
    config.retry.max_attempts = 3;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    config.providers.insert("p1".into(), entry);
    config.providers.insert(
        "p2".into(),
        ProviderEntry::openai_compat(fallback.uri(), "env://TEST_KEY"),
    );
    config.aliases.insert(
        ALIAS.into(),
        AliasValue::Chain(vec!["m1".into(), "m2".into()]),
    );
    let fallback_provider: Arc<dyn Provider> = Arc::new(OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("p2", fallback.uri(), "k"),
    ));
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([
        (
            "m1".to_string(),
            Arc::new(ResolvedModel::new("m1", "p1", provider, "upstream")),
        ),
        (
            "m2".to_string(),
            Arc::new(ResolvedModel::new(
                "m2",
                "p2",
                fallback_provider,
                "upstream",
            )),
        ),
    ]));
    Rig {
        router,
        primary,
        _fallback: fallback,
        _jar: jar,
    }
}

fn request(lane: Lane, stream: bool) -> ChatRequest {
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": ALIAS, "max_tokens": 16,
        "messages": [{"role": "user", "content": "q"}]
    }))
    .expect("request json");
    req.stream = stream.then_some(true);
    req.routectl_internal.provenance = lane.provenance();
    req
}

impl Rig {
    fn failures(&self, nickname: &str) -> u32 {
        self.router.state[nickname]
            .lock()
            .consecutive_failures_for_tests()
    }

    fn verified_entries(&self) -> Vec<(String, String)> {
        self.router
            .learned_capabilities
            .snapshot()
            .into_iter()
            .filter(|e| e.verdict == Verdict::VerifiedWorking)
            .map(|e| (e.state_key, e.feature_key))
            .collect()
    }

    async fn primary_calls(&self) -> usize {
        self.primary
            .received_requests()
            .await
            .map_or(0, |r| r.len())
    }
}

/// How the consumer leaves the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Consume {
    ToEnd,
    DropAfterFirst,
}

/// What a streamed dispatch did, as the client and the router saw it.
#[derive(Debug)]
struct Streamed {
    meta: DispatchMeta,
    /// Every Ok chunk the consumer read, serialized as the canonical chunk.
    delivered: Vec<String>,
    /// How many items the consumer read that were errors.
    errors: usize,
    /// Whether the settle read a folded response.
    read: bool,
}

async fn stream(rig: &Rig, lane: Lane, consume: Consume) -> Streamed {
    let dispatched = rig
        .router
        .stream_with_options(request(lane, true), RouterOptions::default())
        .await;
    let mut body = dispatched.result.expect("the stream dispatch succeeds");
    let mut delivered = Vec::new();
    let mut errors = 0;
    while let Some(item) = body.next().await {
        match item {
            Ok(chunk) => delivered.push(serialized(&chunk)),
            Err(_) => errors += 1,
        }
        if consume == Consume::DropAfterFirst {
            break;
        }
    }
    drop(body);
    let meta = dispatched.meta;
    let read = meta
        .stream_evidence
        .as_ref()
        .is_some_and(|evidence| evidence.settle(&rig.router, VERIFIED_ONLY, &mut Vec::new()));
    Streamed {
        meta,
        delivered,
        errors,
        read,
    }
}

fn serialized(chunk: &ChatChunk) -> String {
    let mut text = serde_json::to_string(chunk).expect("chunk serializes");
    for event in &chunk.opaque_events {
        text.push_str(&format!("{event:?}"));
    }
    text
}

fn lane_key() -> (String, String) {
    ("p1#upstream".to_string(), PROMPT_CACHING.to_string())
}

// --- the stream matrix -------------------------------------------------------

/// One reply on one lane and what its stream does today.
struct Row {
    name: &'static str,
    lane: Lane,
    reply: Reply,
    /// Which chain entry served the client.
    served: &'static str,
    /// Debits on `m1`'s breaker after the walk.
    m1_failures: u32,
    /// Whether the client received the refusal text in any form.
    refusal_delivered: bool,
    /// Verified registry entries the natural-end settle leaves.
    verified: usize,
}

const fn row(name: &'static str, lane: Lane, reply: Reply) -> Row {
    Row {
        name,
        lane,
        reply,
        served: "m1",
        m1_failures: 0,
        refusal_delivered: false,
        verified: 0,
    }
}

/// The replies that commit on `m1`: the clean control, which verifies, and
/// every refused reply that carries content, which must not.
fn committing_rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for lane in [
        Lane::ChatOverCompat,
        Lane::ResponsesOverResponses,
        Lane::ChatOverResponses,
    ] {
        rows.push(Row {
            verified: 1,
            ..row("clean (positive control)", lane, CLEAN)
        });
        rows.push(Row {
            refusal_delivered: true,
            ..row("text then refusal", lane, TEXT_THEN_REFUSAL)
        });
        rows.push(Row {
            refusal_delivered: true,
            ..row("reasoning then refusal", lane, REASONING_THEN_REFUSAL)
        });
        rows.push(Row {
            refusal_delivered: true,
            ..row("refusal alone", lane, REFUSAL_ONLY)
        });
    }
    rows
}

/// Whether the target behavior holds for `row`: a refused turn verifies
/// nothing, and a clean one verifies its cache read.
#[tokio::test]
async fn a_committed_refused_stream_never_verifies_and_its_clean_twin_does() {
    let mut failures = Vec::new();
    for row in committing_rows() {
        // Arrange
        let rig = rig(row.lane, row.reply, Tail::Stop).await;

        // Act
        let out = stream(&rig, row.lane, Consume::ToEnd).await;

        // Assert: the client-visible walk, which the evidence must not move.
        let name = format!("{:?} / {}", row.lane, row.name);
        assert_eq!(out.meta.served_model.as_deref(), Some(row.served), "{name}");
        assert_eq!(out.meta.fallback_count, 0, "{name}: fallbacks");
        assert_eq!(out.errors, 0, "{name}: no error item");
        assert_eq!(rig.failures("m1"), row.m1_failures, "{name}: m1 breaker");
        assert_eq!(rig.primary_calls().await, 1, "{name}: one upstream call");
        let delivered = out.delivered.join("\n");
        assert_eq!(
            delivered.contains(REFUSAL_TEXT),
            row.refusal_delivered,
            "{name}: refusal text delivered: {delivered}"
        );
        assert!(out.read, "{name}: the natural-end settle read the fold");
        // The evidence outcome, collected so every row reports.
        let verified = rig.verified_entries();
        let want: Vec<_> = (0..row.verified).map(|_| lane_key()).collect();
        if verified != want {
            failures.push(format!("{name}: verified {verified:?}, want {want:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Pins current behavior (characterization), not the intended product
/// behavior. The replies with no content a lane's client can see: today each closes
/// before first content, so the walk debits `m1` and falls over to `m2`,
/// whose clean reply is all the client receives. Nothing settles for `m1`.
#[tokio::test]
async fn a_stream_with_no_content_falls_over_before_first_content() {
    let rows = [
        row("role and finish", Lane::ChatOverCompat, ROLE_AND_FINISH),
        row(
            "role and finish",
            Lane::ResponsesOverResponses,
            ROLE_AND_FINISH,
        ),
        row("role and finish", Lane::ChatOverResponses, ROLE_AND_FINISH),
    ];
    for row in rows {
        // Arrange
        let rig = rig(row.lane, row.reply, Tail::Stop).await;

        // Act
        let out = stream(&rig, row.lane, Consume::ToEnd).await;

        // Assert
        let name = format!("{:?} / {}", row.lane, row.name);
        assert_eq!(out.meta.served_model.as_deref(), Some("m2"), "{name}");
        assert_eq!(out.meta.fallback_count, 1, "{name}: fallbacks");
        assert_eq!(rig.failures("m1"), 1, "{name}: m1 breaker debited once");
        assert_eq!(rig.failures("m2"), 0, "{name}: m2 breaker");
        assert_eq!(rig.primary_calls().await, 1, "{name}: no same-target retry");
        let delivered = out.delivered.join("\n");
        assert!(delivered.contains(FALLBACK_TEXT), "{name}: {delivered}");
        assert!(!delivered.contains(REFUSAL_TEXT), "{name}: {delivered}");
        assert_eq!(out.errors, 0, "{name}");
        assert!(rig.verified_entries().is_empty(), "{name}: registry");
    }
}

/// Pins current behavior (characterization). With no fallback, the same closes surface as a stream error before first
/// content, classified as a network error.
#[tokio::test]
async fn a_stream_with_no_content_fails_as_a_network_class_stream_error() {
    for (lane, reply) in [
        (Lane::ChatOverCompat, ROLE_AND_FINISH),
        (Lane::ResponsesOverResponses, ROLE_AND_FINISH),
    ] {
        // Arrange
        let rig = rig(lane, reply, Tail::Stop).await;
        let opts = RouterOptions {
            disable_fallbacks: true,
            ..RouterOptions::default()
        };

        // Act
        let dispatched = rig
            .router
            .stream_with_options(request(lane, true), opts)
            .await;

        // Assert
        let name = format!("{lane:?} / {reply:?}");
        let Err(err) = dispatched.result else {
            panic!("{name}: the dispatch fails");
        };
        assert!(
            matches!(&err, Error::Streaming(msg) if msg.contains("closed before any content")),
            "{name}: {err:?}"
        );
        let kind = if lane.is_responses() {
            "openai-responses"
        } else {
            "openai-compat"
        };
        assert_eq!(
            classify(&err, Some(kind)).class,
            FailureClass::NetworkError,
            "{name}"
        );
        assert!(
            dispatched.meta.stream_evidence.is_none(),
            "{name}: no carrier"
        );
        assert_eq!(rig.failures("m1"), 1, "{name}: m1 breaker");
    }
}

/// Pins current behavior (characterization). A stream that commits and then does not reach its natural end settles
/// nothing, refused or clean: a consumer that drops it after first content,
/// and an upstream failure after content. Neither falls over.
#[tokio::test]
async fn a_committed_stream_that_does_not_end_naturally_settles_nothing() {
    // (lane, reply, tail, consumer, m1 breaker debits)
    let rows = [
        (
            Lane::ChatOverCompat,
            CLEAN,
            Tail::Stop,
            Consume::DropAfterFirst,
            0,
        ),
        (
            Lane::ChatOverCompat,
            TEXT_THEN_REFUSAL,
            Tail::Stop,
            Consume::DropAfterFirst,
            0,
        ),
        (
            Lane::ResponsesOverResponses,
            TEXT_THEN_REFUSAL,
            Tail::Stop,
            Consume::DropAfterFirst,
            0,
        ),
        (Lane::ChatOverCompat, CLEAN, Tail::Error, Consume::ToEnd, 1),
        (
            Lane::ChatOverCompat,
            TEXT_THEN_REFUSAL,
            Tail::Error,
            Consume::ToEnd,
            1,
        ),
        (
            Lane::ResponsesOverResponses,
            TEXT_THEN_REFUSAL,
            Tail::Error,
            Consume::ToEnd,
            1,
        ),
        (
            Lane::ChatOverResponses,
            TEXT_THEN_REFUSAL,
            Tail::Error,
            Consume::ToEnd,
            1,
        ),
    ];
    for (lane, reply, tail, consume, debits) in rows {
        // Arrange
        let rig = rig(lane, reply, tail).await;

        // Act
        let out = stream(&rig, lane, consume).await;

        // Assert
        let name = format!("{lane:?} / {reply:?} / {tail:?} / {consume:?}");
        let evidence = out
            .meta
            .stream_evidence
            .as_ref()
            .expect("a committed carrier");
        assert!(!evidence.ended_naturally(), "{name}: natural end");
        assert!(!out.read, "{name}: nothing read");
        assert_eq!(out.meta.served_model.as_deref(), Some("m1"), "{name}");
        assert_eq!(
            out.meta.fallback_count, 0,
            "{name}: no fallback after commit"
        );
        assert_eq!(
            out.errors,
            usize::from(tail == Tail::Error),
            "{name}: error items"
        );
        assert_eq!(rig.failures("m1"), debits, "{name}: m1 breaker");
        assert!(rig.verified_entries().is_empty(), "{name}: registry");
    }
}

// --- the complete twins -------------------------------------------------------

/// The same replies dispatched complete, read with suspects admitted as the
/// complete path reads them: a refusal is gated on every lane, and the
/// clean reply and the reply with no content verify their cache read.
#[tokio::test]
async fn the_complete_twin_of_each_reply_is_gated_only_when_refused() {
    let mut failures = Vec::new();
    for lane in [
        Lane::ChatOverCompat,
        Lane::ResponsesOverResponses,
        Lane::ChatOverResponses,
    ] {
        for (name, reply, verified) in [
            ("clean", CLEAN, 1),
            ("text then refusal", TEXT_THEN_REFUSAL, 0),
            ("reasoning then refusal", REASONING_THEN_REFUSAL, 0),
            ("refusal alone", REFUSAL_ONLY, 0),
            ("role and finish", ROLE_AND_FINISH, 1),
        ] {
            // Arrange
            let rig = rig(lane, reply, Tail::Stop).await;

            // Act
            let dispatched = rig
                .router
                .complete_with_options(request(lane, false), RouterOptions::default())
                .await;

            // Assert
            let name = format!("{lane:?} / {name}");
            assert!(
                dispatched.result.is_ok(),
                "{name}: {:?}",
                dispatched.result.err()
            );
            assert_eq!(
                dispatched.meta.served_model.as_deref(),
                Some("m1"),
                "{name}"
            );
            let got = rig.verified_entries();
            let want: Vec<_> = (0..verified).map(|_| lane_key()).collect();
            if got != want {
                failures.push(format!("{name}: verified {got:?}, want {want:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A refusal the Responses upstream sends only one way, as a part of the
/// message item and the terminal body with no refusal event, or as refusal
/// events with no part, gates on both Responses lanes: each carriage alone
/// is enough. The client receives the text either way, so a refusal with no
/// other content commits its target.
#[tokio::test]
async fn a_refusal_carried_one_way_only_never_verifies() {
    let mut failures = Vec::new();
    for lane in [Lane::ResponsesOverResponses, Lane::ChatOverResponses] {
        for (name, reply, carriage) in [
            (
                "text then refusal",
                TEXT_THEN_REFUSAL,
                RefusalCarriage::BodyOnly,
            ),
            (
                "reasoning then refusal",
                REASONING_THEN_REFUSAL,
                RefusalCarriage::BodyOnly,
            ),
            (
                "text then refusal",
                TEXT_THEN_REFUSAL,
                RefusalCarriage::EventsOnly,
            ),
            ("refusal alone", REFUSAL_ONLY, RefusalCarriage::BodyOnly),
            ("refusal alone", REFUSAL_ONLY, RefusalCarriage::EventsOnly),
        ] {
            // Arrange
            let rig = rig_over(lane, carried_upstream(reply, carriage).await).await;

            // Act
            let out = stream(&rig, lane, Consume::ToEnd).await;

            // Assert
            let name = format!("{lane:?} / {carriage:?} / {name}");
            assert_eq!(out.meta.served_model.as_deref(), Some("m1"), "{name}");
            assert_eq!(out.meta.fallback_count, 0, "{name}: fallbacks");
            assert_eq!(out.errors, 0, "{name}: no error item");
            assert_eq!(rig.failures("m1"), 0, "{name}: m1 breaker");
            assert_eq!(rig.primary_calls().await, 1, "{name}: one upstream call");
            let delivered = out.delivered.join("\n").contains(REFUSAL_TEXT);
            assert!(delivered, "{name}: refusal text delivered");
            assert!(out.read, "{name}: the natural-end settle read the fold");
            let verified = rig.verified_entries();
            if !verified.is_empty() {
                failures.push(format!("{name}: verified {verified:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A refusal part in a Responses reply gates it for every client, whole and
/// streamed, also when its text is empty and the client is shown nothing of
/// it. The same reply without the part verifies.
#[tokio::test]
async fn a_refusal_part_gates_a_responses_reply_even_when_empty() {
    let mut failures = Vec::new();
    for lane in [
        Lane::ChatOverResponses,
        Lane::MessagesOverResponses,
        Lane::ResponsesOverResponses,
    ] {
        for (part, refusal, verified) in [
            ("no refusal part (control)", None, 1),
            ("an empty refusal part", Some(""), 0),
            ("a refusal part", Some(REFUSAL_TEXT), 0),
        ] {
            for streamed in [false, true] {
                // Arrange
                let reply = Reply { refusal, ..CLEAN };
                let upstream = carried_upstream(reply, RefusalCarriage::BodyOnly).await;
                let rig = rig_over(lane, upstream).await;

                // Act
                let served = if streamed {
                    stream(&rig, lane, Consume::ToEnd).await.meta.served_model
                } else {
                    let dispatched = rig
                        .router
                        .complete_with_options(request(lane, false), RouterOptions::default())
                        .await;
                    dispatched.result.expect("the reply is served");
                    dispatched.meta.served_model
                };

                // Assert
                let name = format!("{lane:?} / {part} / streamed {streamed}");
                assert_eq!(served.as_deref(), Some("m1"), "{name}");
                let got = rig.verified_entries();
                let want: Vec<_> = (0..verified).map(|_| lane_key()).collect();
                if got != want {
                    failures.push(format!("{name}: verified {got:?}, want {want:?}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
