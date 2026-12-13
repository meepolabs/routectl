//! The Chat render rebuilds `usage.prompt_tokens_details` and
//! `usage.completion_tokens_details` from the canonical counts, on the
//! complete body and the stream's usage chunk alike, merges the members a
//! Chat upstream sent in them, and leaves out an object of only zeros,
//! declaring each change.

use routectl_core::schema::{Usage, UsageDelta};
use routectl_core::wire_check::{EditKind, EditSite, IngressDialect};
use routectl_core::{ChatChunk, ChatResponse, UpstreamMeta};
use serde_json::{Map, Value, json};

use super::openai::OpenAiIngress;
use super::{IngressAdapter, RenderContext, ResponseEdits, StreamRequestContext};

/// The canonical counts and carried members of one usage object.
#[derive(Clone, Default)]
struct Counts {
    reasoning: Option<u32>,
    cache_read: Option<u32>,
    cache_write: Option<u32>,
    carried: Value,
    dialect: Option<IngressDialect>,
}

fn carried_members(counts: &Counts) -> Map<String, Value> {
    match &counts.carried {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    }
}

fn response(counts: &Counts) -> ChatResponse {
    ChatResponse {
        id: "c1".into(),
        model: "m".into(),
        created: 1,
        usage: Some(Usage {
            prompt_tokens: 10,
            completion_tokens: 20,
            total_tokens: 30,
            reasoning_tokens: counts.reasoning,
            cache_read_input_tokens: counts.cache_read,
            cache_creation_input_tokens: counts.cache_write,
            extras: carried_members(counts),
            ..Usage::default()
        }),
        upstream_meta: counts
            .dialect
            .map(|d| UpstreamMeta::default().with_wire_dialect(d)),
        ..ChatResponse::default()
    }
}

fn usage_chunk(counts: &Counts) -> ChatChunk {
    ChatChunk {
        id: "c1".into(),
        model: "m".into(),
        usage: Some(UsageDelta {
            prompt_tokens: Some(10),
            completion_tokens: Some(20),
            total_tokens: Some(30),
            reasoning_tokens: counts.reasoning,
            cache_read_input_tokens: counts.cache_read,
            cache_creation_input_tokens: counts.cache_write,
            extras: carried_members(counts),
            ..UsageDelta::default()
        }),
        upstream_meta: counts
            .dialect
            .map(|d| UpstreamMeta::default().with_wire_dialect(d)),
        ..ChatChunk::default()
    }
}

/// The `usage` a Chat client gets for `counts`, and the edits the render
/// declared, on the complete body or the stream's usage chunk.
fn rendered(counts: &Counts, stream: bool) -> (Value, Vec<(EditSite, String, EditKind)>) {
    let mut edits = ResponseEdits::recording();
    let body: Value = if stream {
        let mut state = OpenAiIngress.new_stream_state(&StreamRequestContext::default());
        let events = OpenAiIngress
            .render_chunk_declared(usage_chunk(counts), state.as_mut(), &mut edits)
            .expect("renders");
        let [event] = events.as_slice() else {
            panic!("one event per chunk, got {}", events.len());
        };
        serde_json::from_str(&event.data).expect("json")
    } else {
        let bytes = OpenAiIngress
            .render_response_declared(response(counts), &RenderContext::default(), &mut edits)
            .expect("renders");
        serde_json::from_slice(&bytes).expect("json")
    };
    let declared = edits
        .as_slice()
        .iter()
        .filter(|e| e.path().starts_with("/usage/"))
        .map(|e| (e.site(), e.path().to_owned(), e.kind()))
        .collect();
    (body["usage"].clone(), declared)
}

const BOTH: [bool; 2] = [false, true];

/// A Chat client served by another dialect gets the reasoning and cache
/// counts in the Chat details objects, next to the canonical names.
#[test]
fn a_chat_client_on_another_dialect_gets_the_nested_reasoning_and_cache_write_counts() {
    // Arrange
    let counts = Counts {
        reasoning: Some(7),
        cache_read: Some(5),
        cache_write: Some(12),
        dialect: Some(IngressDialect::Anthropic),
        ..Counts::default()
    };
    for stream in BOTH {
        // Act
        let (usage, declared) = rendered(&counts, stream);

        // Assert
        assert_eq!(
            usage["prompt_tokens_details"],
            json!({"cached_tokens": 5, "cache_write_tokens": 12}),
            "stream={stream}: {usage}"
        );
        assert_eq!(
            usage["completion_tokens_details"],
            json!({"reasoning_tokens": 7}),
            "stream={stream}: {usage}"
        );
        assert_eq!(usage["reasoning_tokens"], 7, "stream={stream}: {usage}");
        assert_eq!(
            declared,
            [
                (
                    EditSite::CachedTokensAdd,
                    "/usage/prompt_tokens_details".to_owned(),
                    EditKind::Add
                ),
                (
                    EditSite::UsageDetailsRebuild,
                    "/usage/prompt_tokens_details".to_owned(),
                    EditKind::Add
                ),
                (
                    EditSite::UsageDetailsRebuild,
                    "/usage/completion_tokens_details".to_owned(),
                    EditKind::Add
                ),
            ],
            "stream={stream}"
        );
    }
}

/// A details object whose members are all zero is left out and declared
/// removed; one with no canonical count and nothing carried is never
/// written.
#[test]
fn an_all_zero_details_object_is_left_out_and_declared() {
    // (row, counts, removed paths)
    let rows = [
        (
            "both objects all zero",
            Counts {
                reasoning: Some(0),
                cache_read: Some(0),
                carried: json!({"prompt_tokens_details": {"cached_tokens": 0, "audio_tokens": 0},
                                "completion_tokens_details": {"reasoning_tokens": 0}}),
                dialect: Some(IngressDialect::Chat),
                ..Counts::default()
            },
            vec![
                "/usage/prompt_tokens_details",
                "/usage/completion_tokens_details",
            ],
        ),
        (
            "nothing carried, no counts",
            Counts {
                dialect: Some(IngressDialect::Chat),
                ..Counts::default()
            },
            Vec::new(),
        ),
        (
            "zero counts from another dialect",
            Counts {
                reasoning: Some(0),
                cache_read: Some(0),
                cache_write: Some(0),
                dialect: Some(IngressDialect::Anthropic),
                ..Counts::default()
            },
            Vec::new(),
        ),
    ];
    for (row, counts, removed) in rows {
        for stream in BOTH {
            // Act
            let (usage, declared) = rendered(&counts, stream);

            // Assert
            assert!(
                usage.get("prompt_tokens_details").is_none(),
                "{row} stream={stream}: {usage}"
            );
            assert!(
                usage.get("completion_tokens_details").is_none(),
                "{row} stream={stream}: {usage}"
            );
            let want: Vec<(EditSite, String, EditKind)> = removed
                .iter()
                .map(|p| {
                    (
                        EditSite::UsageDetailsRebuild,
                        (*p).to_owned(),
                        EditKind::Remove,
                    )
                })
                .collect();
            assert_eq!(declared, want, "{row} stream={stream}");
        }
    }
}

/// A details object with any nonzero member is kept whole, its zero
/// members included, and declares nothing when the counts agree.
#[test]
fn a_details_object_with_a_nonzero_member_keeps_its_zero_members() {
    // Arrange
    let counts = Counts {
        reasoning: Some(0),
        cache_read: Some(5),
        carried: json!({"prompt_tokens_details": {"cached_tokens": 5, "audio_tokens": 0},
                        "completion_tokens_details": {"reasoning_tokens": 0,
                                                      "accepted_prediction_tokens": 2}}),
        dialect: Some(IngressDialect::Chat),
        ..Counts::default()
    };
    for stream in BOTH {
        // Act
        let (usage, declared) = rendered(&counts, stream);

        // Assert
        assert_eq!(
            usage["prompt_tokens_details"],
            json!({"cached_tokens": 5, "audio_tokens": 0}),
            "stream={stream}"
        );
        assert_eq!(
            usage["completion_tokens_details"],
            json!({"reasoning_tokens": 0, "accepted_prediction_tokens": 2}),
            "stream={stream}"
        );
        assert!(declared.is_empty(), "stream={stream}: {declared:?}");
    }
}

/// A carried leaf named like a canonical count loses to the canonical
/// value, and the rewrite is declared.
#[test]
fn a_canonical_count_wins_over_a_carried_leaf_of_the_same_name() {
    // Arrange
    let counts = Counts {
        cache_read: Some(5),
        carried: json!({"prompt_tokens_details": {"cached_tokens": 999, "audio_tokens": 3}}),
        dialect: Some(IngressDialect::Chat),
        ..Counts::default()
    };
    for stream in BOTH {
        // Act
        let (usage, declared) = rendered(&counts, stream);

        // Assert
        assert_eq!(
            usage["prompt_tokens_details"],
            json!({"cached_tokens": 5, "audio_tokens": 3}),
            "stream={stream}"
        );
        assert_eq!(
            declared,
            [(
                EditSite::CachedTokensAdd,
                "/usage/prompt_tokens_details/cached_tokens".to_owned(),
                EditKind::Rewrite
            )],
            "stream={stream}"
        );
    }
}
