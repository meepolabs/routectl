//! Refused Chat streams written as raw SSE, through the real openai-compat
//! egress, the router's pre-content buffer and its coalescing of empty
//! reasoning deltas, the evidence fold and the natural-end settle.
//!
//! Each refused sequence has a clean twin that differs only by the refusal
//! member, and the two must agree on every dispatch outcome (served target,
//! fallbacks, breaker, upstream calls, error items, client chunks) except
//! the refusal text the client gets and the capability evidence: the refused
//! one verifies nothing.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::stream::StreamExt;
use routectl_core::capability::{PROMPT_CACHING, Verdict};
use routectl_core::{ChatRequest, Error, Provider, RequestProvenance};
use routectl_providers::openai_compat::{
    OpenAiCompatConfig, OpenAiCompatProvider, ReasoningDialect,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::config::{AliasValue, Config, ProviderEntry};
use crate::resolved::ResolvedModel;
use crate::router::{EvidencePolicy, Router, RouterOptions};

const REFUSAL: &str = "I can't help with that.";
const FALLBACK_TEXT: &str = "fallback answer";

// --- wire -------------------------------------------------------------------

fn frame(index: u64, delta: &Value, finish: &Value) -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion.chunk", "model": "gpt-4o",
        "created": 1_700_000_000_i64,
        "choices": [{"index": index, "delta": delta, "finish_reason": finish}]
    })
}

fn usage_frame() -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion.chunk", "model": "gpt-4o",
        "created": 1_700_000_000_i64, "choices": [],
        "usage": {"prompt_tokens": 40, "completion_tokens": 5, "total_tokens": 45,
                  "prompt_tokens_details": {"cached_tokens": 32}}
    })
}

/// `frames` as an SSE body ending in `[DONE]`.
fn wire(frames: &[Value]) -> String {
    let mut body: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    body
}

/// `empties` empty reasoning deltas, the one at `refused_at` (when set)
/// also carrying a refusal; then text, a stop, and a usage tail with a
/// prompt-cache read.
fn empty_reasoning_run(empties: usize, refused_at: Option<usize>) -> Vec<Value> {
    let mut frames: Vec<Value> = (0..empties)
        .map(|i| {
            let mut delta = json!({"reasoning_content": ""});
            if refused_at == Some(i) {
                delta["refusal"] = json!(REFUSAL);
            }
            frame(0, &delta, &Value::Null)
        })
        .collect();
    frames.push(frame(0, &json!({"content": "Here is"}), &Value::Null));
    frames.push(frame(0, &json!({}), &json!("stop")));
    frames.push(usage_frame());
    frames
}

/// A text reply on choice `index` for `dialect`; a refused one carries the
/// refusal on its content frame, so the two twins have the same frames.
fn text_reply(index: u64, dialect: ReasoningDialect, refused: bool) -> Vec<Value> {
    let text = if dialect == ReasoningDialect::RawThinkTag {
        "<think>weighing it</think>Here is"
    } else {
        "Here is"
    };
    let mut content = json!({"content": text});
    if refused {
        content["refusal"] = json!(REFUSAL);
    }
    vec![
        frame(index, &json!({"role": "assistant"}), &Value::Null),
        frame(index, &content, &Value::Null),
        frame(index, &json!({}), &json!("stop")),
        usage_frame(),
    ]
}

async fn serve(body: String) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

// --- router -----------------------------------------------------------------

struct Rig {
    router: Router,
    primary: MockServer,
    _fallback: MockServer,
}

async fn rig(frames: &[Value], dialect: ReasoningDialect) -> Rig {
    let primary = serve(wire(frames)).await;
    let fallback = serve(wire(&[
        frame(
            0,
            &json!({"role": "assistant", "content": FALLBACK_TEXT}),
            &Value::Null,
        ),
        frame(0, &json!({}), &json!("stop")),
    ]))
    .await;
    let mut cfg = OpenAiCompatConfig::new("p1", primary.uri(), "k");
    cfg.reasoning_dialect = dialect;
    let provider: Arc<dyn Provider> = Arc::new(OpenAiCompatProvider::new(cfg));
    let fallback_provider: Arc<dyn Provider> = Arc::new(OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("p2", fallback.uri(), "k"),
    ));
    let mut config = Config::default();
    config.retry.max_attempts = 3;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    config.providers.insert(
        "p1".into(),
        ProviderEntry::openai_compat(primary.uri(), "env://TEST_KEY"),
    );
    config.providers.insert(
        "p2".into(),
        ProviderEntry::openai_compat(fallback.uri(), "env://TEST_KEY"),
    );
    config.aliases.insert(
        "alias".into(),
        AliasValue::Chain(vec!["m1".into(), "m2".into()]),
    );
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
    }
}

fn request() -> ChatRequest {
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": "alias", "max_tokens": 16, "stream": true,
        "messages": [{"role": "user", "content": "q"}]
    }))
    .expect("request json");
    req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
    req
}

/// Every dispatch outcome a refusal must not move, and the evidence.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    served: Option<String>,
    fallbacks: u32,
    m1_failures: u32,
    primary_calls: usize,
    errors: usize,
    delivered: Vec<String>,
    /// The refusal text among the delivered chunks, which leaves it out.
    refusals: Vec<String>,
    natural_end: bool,
    verified: Vec<(String, String)>,
}

async fn stream(frames: &[Value], dialect: ReasoningDialect) -> Outcome {
    let rig = rig(frames, dialect).await;
    let dispatched = rig
        .router
        .stream_with_options(request(), RouterOptions::default())
        .await;
    let mut body = dispatched.result.expect("the stream dispatch succeeds");
    let mut delivered = Vec::new();
    let mut refusals = Vec::new();
    let mut errors = 0;
    while let Some(item) = body.next().await {
        match item {
            Ok(mut chunk) => {
                let deltas = chunk.choices.iter_mut().map(|choice| &mut choice.delta);
                refusals.extend(deltas.filter_map(|delta| delta.refusal.take()));
                delivered.push(without_minted_ids(
                    serde_json::to_value(&chunk).expect("serializes"),
                ));
            }
            Err(_) => errors += 1,
        }
    }
    let meta = dispatched.meta;
    let natural_end = meta.stream_evidence.as_ref().is_some_and(|evidence| {
        evidence.settle(
            &rig.router,
            EvidencePolicy {
                admit_suspect: false,
            },
            &mut Vec::new(),
        );
        evidence.ended_naturally()
    });
    let verified = rig
        .router
        .learned_capabilities
        .snapshot()
        .into_iter()
        .filter(|e| e.verdict == Verdict::VerifiedWorking)
        .map(|e| (e.state_key, e.feature_key))
        .collect();
    let m1_failures = rig.router.state["m1"]
        .lock()
        .consecutive_failures_for_tests();
    let primary_calls = rig.primary.received_requests().await.map_or(0, |r| r.len());
    Outcome {
        served: meta.served_model,
        fallbacks: meta.fallback_count,
        m1_failures,
        primary_calls,
        errors,
        delivered,
        refusals,
        natural_end,
        verified,
    }
}

/// `chunk` serialized with each reasoning detail's `id` blanked: the
/// raw-think-tag parser mints a fresh one per stream, so two runs of the
/// same reply differ there and nowhere else.
fn without_minted_ids(mut chunk: Value) -> String {
    for choice in chunk["choices"].as_array_mut().into_iter().flatten() {
        let details = choice["delta"]["reasoning_details"].as_array_mut();
        for detail in details.into_iter().flatten() {
            if detail.get("id").is_some() {
                detail["id"] = json!("minted");
            }
        }
    }
    chunk.to_string()
}

fn cache_verified() -> Vec<(String, String)> {
    vec![("p1#upstream".to_string(), PROMPT_CACHING.to_string())]
}

/// Assert the refused twin and its clean twin agree on every dispatch
/// outcome, only the refused one delivers refusal text, and the clean twin
/// verifies; return what the refused twin verified, which the caller checks
/// is nothing.
fn compare_twins(name: &str, refused: Outcome, clean: Outcome) -> Option<String> {
    assert_eq!(
        clean.verified,
        cache_verified(),
        "{name}: clean twin verifies"
    );
    assert!(clean.natural_end, "{name}: clean twin ends naturally");
    assert_eq!(refused.refusals, [REFUSAL], "{name}: refusal text, once");
    assert!(clean.refusals.is_empty(), "{name}: clean twin refuses");
    let leaked = (!refused.verified.is_empty())
        .then(|| format!("{name}: refused twin verified {:?}", refused.verified));
    let without_evidence = |o: Outcome| Outcome {
        refusals: Vec::new(),
        verified: Vec::new(),
        ..o
    };
    assert_eq!(
        without_evidence(refused),
        without_evidence(clean),
        "{name}: dispatch outcome"
    );
    leaked
}

// --- a refusal among empty reasoning deltas -----------------------------------

/// A refusal riding an empty reasoning delta commits the stream there: the
/// empty deltas before it collapse into one, its own chunk and everything
/// after it is delivered, and the reply verifies nothing. The same run
/// without a refusal collapses whole and verifies.
#[tokio::test]
async fn a_refusal_on_an_empty_reasoning_delta_commits_and_gates() {
    // (name, empty reasoning deltas, which one carries the refusal)
    let rows = [
        ("opener then refusal", 2, 1),
        ("past the content-free budget", 12, 9),
        ("past the carriage budget", 70, 66),
        ("on the first delta", 70, 0),
    ];
    let after_the_run = 3;
    for (name, empties, refused_at) in rows {
        // Act
        let run = empty_reasoning_run(empties, Some(refused_at));
        let refused = stream(&run, ReasoningDialect::OpenAi).await;
        let run = empty_reasoning_run(empties, None);
        let clean = stream(&run, ReasoningDialect::OpenAi).await;

        // Assert
        for twin in [&refused, &clean] {
            assert_eq!(twin.served.as_deref(), Some("m1"), "{name}");
            assert_eq!((twin.fallbacks, twin.m1_failures), (0, 0), "{name}");
            assert_eq!((twin.primary_calls, twin.errors), (1, 0), "{name}");
            assert!(twin.natural_end, "{name}: natural end");
        }
        assert_eq!(refused.refusals, [REFUSAL], "{name}: refusal text, once");
        let from_the_refusal_on = empties - refused_at + after_the_run;
        assert_eq!(
            refused.delivered.len(),
            refused_at.min(1) + from_the_refusal_on,
            "{name}: delivered chunks"
        );
        assert_eq!(clean.delivered.len(), 1 + after_the_run, "{name}: clean");
        assert!(
            refused.verified.is_empty(),
            "{name}: {:?}",
            refused.verified
        );
        assert_eq!(clean.verified, cache_verified(), "{name}: clean verifies");
    }
}

// --- choice index and dialect ---------------------------------------------------

/// A refused reply on a nonzero choice index, through the default parser and
/// the raw-think-tag accumulator, gates; its clean twin verifies.
#[tokio::test]
async fn a_refused_reply_on_a_nonzero_choice_gates_on_every_parser_path() {
    for (name, dialect) in [
        ("default dialect", ReasoningDialect::OpenAi),
        ("raw think tag", ReasoningDialect::RawThinkTag),
    ] {
        // Act
        let refused = stream(&text_reply(3, dialect, true), dialect).await;
        let clean = stream(&text_reply(3, dialect, false), dialect).await;

        // Assert
        assert_eq!(compare_twins(name, refused, clean), None);
    }
}

// --- pre-content error detail ----------------------------------------------------

/// Pins current behavior (characterization): the opening shape a stream
/// with no content reports when it fails before first content. A `refusal`
/// member that holds no text does not change these labels.
#[tokio::test]
async fn a_stream_with_no_content_reports_its_opening_shape_unchanged() {
    let empty_refusal = vec![
        frame(0, &json!({"role": "assistant"}), &Value::Null),
        frame(0, &json!({"refusal": ""}), &Value::Null),
        frame(0, &json!({}), &json!("stop")),
        usage_frame(),
    ];
    let role_and_finish = vec![
        frame(0, &json!({"role": "assistant"}), &Value::Null),
        frame(0, &json!({}), &json!("stop")),
        usage_frame(),
    ];
    let empty_refusal_on_empty_reasoning = vec![
        frame(0, &json!({"reasoning_content": ""}), &Value::Null),
        frame(
            0,
            &json!({"reasoning_content": "", "refusal": ""}),
            &Value::Null,
        ),
        frame(0, &json!({}), &json!("stop")),
        usage_frame(),
    ];
    let rows = [
        (
            "empty refusal alone",
            empty_refusal,
            "role, other, finish, usage",
        ),
        ("role and finish", role_and_finish, "role, finish, usage"),
        (
            "empty refusal on an empty reasoning delta",
            empty_refusal_on_empty_reasoning,
            "empty_reasoning, finish, usage",
        ),
    ];
    for (name, frames, summary) in rows {
        // Arrange
        let rig = rig(&frames, ReasoningDialect::OpenAi).await;
        let opts = RouterOptions {
            disable_fallbacks: true,
            ..RouterOptions::default()
        };

        // Act
        let dispatched = rig.router.stream_with_options(request(), opts).await;

        // Assert
        let Err(Error::Streaming(message)) = dispatched.result else {
            panic!("{name}: a pre-content stream error");
        };
        assert!(
            message.ends_with(&format!("(buffered: {summary})")),
            "{name}: {message}"
        );
    }
}

// --- pre-content classification of a carrier -----------------------------------

/// The pre-content labels and predicates read a carrier with no refusal
/// mark exactly as it is, an empty one included, and read a marked carrier
/// as the same carrier unmarked: absent when the mark was all it held.
#[test]
fn the_pre_content_classifiers_ignore_only_the_refusal_mark() {
    use routectl_core::{ChatChunk, ChunkChoice, ChunkDelta, OpaqueSseEvent, UpstreamMeta};

    use crate::router::precontent::{is_carriage_only, is_empty_reasoning_only, precontent_kind};

    let empty_reasoning = |meta: Option<UpstreamMeta>| ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                reasoning: Some(String::new()),
                ..ChunkDelta::default()
            },
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        upstream_meta: meta,
        ..ChatChunk::default()
    };
    let bare = |meta: Option<UpstreamMeta>| ChatChunk {
        upstream_meta: meta,
        ..ChatChunk::default()
    };
    let carriage = |meta: Option<UpstreamMeta>| ChatChunk {
        opaque_events: vec![OpaqueSseEvent::KnownEventExtras {
            event_type: "response.output_text.delta".into(),
            upstream_index: Some(0),
            members: serde_json::Map::new(),
        }],
        upstream_meta: meta,
        ..ChatChunk::default()
    };
    let fingerprint = || UpstreamMeta::from_system_fingerprint("fp_1".into());
    // (name, chunk, label, empty reasoning only, carriage only)
    let rows = [
        (
            "unmarked empty carrier, bare",
            bare(Some(UpstreamMeta::default())),
            "upstream_meta",
            false,
            false,
        ),
        (
            "unmarked empty carrier, empty reasoning",
            empty_reasoning(Some(UpstreamMeta::default())),
            "empty_reasoning",
            false,
            false,
        ),
        (
            "unmarked empty carrier, carriage",
            carriage(Some(UpstreamMeta::default())),
            "carriage",
            false,
            true,
        ),
        (
            "no carrier, bare",
            bare(None),
            "empty_choices",
            false,
            false,
        ),
        (
            "no carrier, empty reasoning",
            empty_reasoning(None),
            "empty_reasoning",
            true,
            false,
        ),
        (
            "mark only, bare",
            bare(Some(UpstreamMeta::refusal())),
            "empty_choices",
            false,
            false,
        ),
        (
            "mark only, empty reasoning",
            empty_reasoning(Some(UpstreamMeta::refusal())),
            "empty_reasoning",
            true,
            false,
        ),
        (
            "mark only, carriage",
            carriage(Some(UpstreamMeta::refusal())),
            "carriage",
            false,
            true,
        ),
        (
            "fingerprint, bare",
            bare(Some(fingerprint())),
            "upstream_meta",
            false,
            false,
        ),
        (
            "marked fingerprint, bare",
            bare(Some(fingerprint().merge(UpstreamMeta::refusal()))),
            "upstream_meta",
            false,
            false,
        ),
        (
            "marked fingerprint, empty reasoning",
            empty_reasoning(Some(fingerprint().merge(UpstreamMeta::refusal()))),
            "empty_reasoning",
            false,
            false,
        ),
    ];
    for (name, chunk, label, reasoning_only, carriage_only) in rows {
        // Act + Assert
        assert_eq!(precontent_kind(&chunk), label, "{name}: label");
        assert_eq!(
            is_empty_reasoning_only(&chunk),
            reasoning_only,
            "{name}: empty reasoning only"
        );
        assert_eq!(
            is_carriage_only(&chunk),
            carriage_only,
            "{name}: carriage only"
        );
    }
}

/// A chunk holding refusal text is neither an empty reasoning delta nor
/// carriage, so the buffer can never collapse or budget it as one; the same
/// chunk without the text is.
#[test]
fn a_chunk_holding_refusal_text_matches_no_buffer_predicate() {
    use routectl_core::{ChatChunk, ChunkChoice, ChunkDelta, OpaqueSseEvent};

    use crate::router::precontent::{is_carriage_only, is_empty_reasoning_only};

    let chunk = |reasoning: Option<&str>, refusal: Option<&str>| ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                reasoning: reasoning.map(str::to_owned),
                refusal: refusal.map(str::to_owned),
                ..ChunkDelta::default()
            },
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        ..ChatChunk::default()
    };
    let carriage = |refusal: Option<&str>| ChatChunk {
        opaque_events: vec![OpaqueSseEvent::KnownEventExtras {
            event_type: "response.refusal.delta".into(),
            upstream_index: Some(0),
            members: serde_json::Map::new(),
        }],
        ..chunk(None, refusal)
    };

    assert!(is_empty_reasoning_only(&chunk(Some(""), None)));
    assert!(!is_empty_reasoning_only(&chunk(Some(""), Some(REFUSAL))));
    assert!(is_carriage_only(&carriage(None)));
    assert!(!is_carriage_only(&carriage(Some(REFUSAL))));
}
