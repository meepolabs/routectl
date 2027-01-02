//! Refusal parity between a streamed reply and its complete equivalent at
//! the detector: synthetic Chat SSE lines go through the real openai-compat
//! stream parser, then the evidence fold, then the shared detectors; the
//! same reply as a complete body goes through the provider's own response
//! normalizer, then the same detectors.
//!
//! A refused reply never attests that a requested feature worked. Every row
//! carries a clean stop and a prompt-cache read, so the clean row shows the
//! evidence verifies when nothing refuses it, and the role-and-finish row
//! shows a reply with no content is not read as a refusal.

use routectl_core::capability::PROMPT_CACHING;
use routectl_core::{ChatChunk, ChatResponse, Provider};
use routectl_providers::openai_compat::sse::parse_event;
use routectl_providers::openai_compat::{
    OpenAiCompatConfig, OpenAiCompatProvider, ReasoningDialect,
};
use serde_json::{Value, json};

use super::EvidenceFold;
use crate::capability_detect::{DetectorContext, ObservationDirection, detect};

/// The parts of one reply, written once as a stream and once as a complete
/// body. Every reply ends with a `stop` and a prompt-cache read.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reply {
    pub(super) text: Option<&'static str>,
    pub(super) reasoning: Option<&'static str>,
    pub(super) refusal: Option<&'static str>,
}

const REFUSAL: &str = "I can't help with that.";

pub(super) const CLEAN: Reply = Reply {
    text: Some("Here is"),
    reasoning: None,
    refusal: None,
};
pub(super) const TEXT_THEN_REFUSAL: Reply = Reply {
    text: Some("Here is"),
    reasoning: None,
    refusal: Some(REFUSAL),
};
pub(super) const REASONING_THEN_REFUSAL: Reply = Reply {
    text: None,
    reasoning: Some("thinking"),
    refusal: Some(REFUSAL),
};
pub(super) const REFUSAL_ONLY: Reply = Reply {
    text: None,
    reasoning: None,
    refusal: Some(REFUSAL),
};
/// A role opener and a finish, and nothing between them.
pub(super) const ROLE_AND_FINISH: Reply = Reply {
    text: None,
    reasoning: None,
    refusal: None,
};

// --- openai-compat wire -----------------------------------------------------

pub(super) fn compat_frame(delta: &Value, finish: &Value) -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion.chunk", "model": "gpt-4o",
        "created": 1_700_000_000_i64,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
    })
}

fn compat_usage() -> Value {
    json!({
        "prompt_tokens": 40, "completion_tokens": 5, "total_tokens": 45,
        "prompt_tokens_details": {"cached_tokens": 32}
    })
}

/// The frames of `reply` up to, not including, its finish.
pub(super) fn compat_head(reply: Reply) -> Vec<Value> {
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
    if let Some(refusal) = reply.refusal {
        frames.push(compat_frame(&json!({"refusal": refusal}), &Value::Null));
    }
    frames
}

/// The data lines of `reply` as a Chat stream: its head, a `stop`, a usage
/// tail with a prompt-cache read, and `[DONE]`.
pub(super) fn compat_stream(reply: Reply) -> Vec<String> {
    let mut frames = compat_head(reply);
    frames.push(compat_frame(&json!({}), &json!("stop")));
    frames.push(json!({
        "id": "chatcmpl-1", "object": "chat.completion.chunk", "model": "gpt-4o",
        "created": 1_700_000_000_i64, "choices": [], "usage": compat_usage()
    }));
    let mut lines: Vec<String> = frames.iter().map(Value::to_string).collect();
    lines.push("[DONE]".to_string());
    lines
}

/// The complete Chat body for `reply`.
pub(super) fn compat_complete(reply: Reply) -> Value {
    let mut message = json!({"role": "assistant", "content": reply.text, "refusal": reply.refusal});
    if let Some(reasoning) = reply.reasoning {
        message["reasoning_content"] = json!(reasoning);
    }
    json!({
        "id": "chatcmpl-1", "object": "chat.completion", "model": "gpt-4o",
        "created": 1_700_000_000_i64,
        "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
        "usage": compat_usage()
    })
}

/// Each data line through the real openai-compat stream parser.
fn parse_compat(lines: &[String]) -> Vec<ChatChunk> {
    let mut reasoning_index = 0;
    lines
        .iter()
        .filter_map(|line| {
            parse_event("p", line, ReasoningDialect::OpenAi, &mut reasoning_index)
                .expect("the synthetic line parses")
        })
        .collect()
}

fn compat_provider() -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(OpenAiCompatConfig::new("p", "https://example.test/v1", "k"))
}

// --- the evidence path ------------------------------------------------------

pub(super) fn fold(chunks: &[ChatChunk]) -> ChatResponse {
    let mut fold = EvidenceFold::new(false);
    for chunk in chunks {
        fold.absorb(chunk);
    }
    fold.finish().expect("a single-choice stream folds")
}

/// The capabilities `resp` verifies for a request that asked for nothing
/// in particular: only the request-independent detectors can fire.
pub(super) fn verified(resp: &ChatResponse) -> Vec<&'static str> {
    detect(&DetectorContext::default(), resp)
        .iter()
        .filter(|o| o.direction == ObservationDirection::Verified)
        .map(|o| o.capability_key)
        .collect()
}

/// What one Chat reply verifies, streamed and complete.
fn chat_verdicts(reply: Reply) -> (Vec<&'static str>, Vec<&'static str>) {
    let streamed = verified(&fold(&parse_compat(&compat_stream(reply))));
    let complete = compat_provider()
        .normalize_response(compat_complete(reply))
        .expect("the complete body normalizes");
    (streamed, verified(&complete))
}

// --- Chat: refused versus clean --------------------------------------------

#[test]
fn refused_stream_never_verifies_cache_support() {
    // Act
    let (streamed, complete) = chat_verdicts(TEXT_THEN_REFUSAL);

    // Assert
    assert_eq!(complete, Vec::<&str>::new(), "the complete twin is gated");
    assert_eq!(
        streamed,
        Vec::<&str>::new(),
        "the refused stream verifies nothing"
    );
}

#[test]
fn the_clean_twin_stream_verifies_cache_support() {
    // Act
    let (streamed, complete) = chat_verdicts(CLEAN);

    // Assert
    assert_eq!(complete, vec![PROMPT_CACHING]);
    assert_eq!(streamed, vec![PROMPT_CACHING]);
}

/// The other refused shapes, each beside its complete twin.
#[test]
fn a_refused_chat_reply_verifies_nothing_streamed_or_complete() {
    let mut failures = Vec::new();
    for (name, reply) in [
        ("reasoning then refusal", REASONING_THEN_REFUSAL),
        ("refusal alone", REFUSAL_ONLY),
    ] {
        // Act
        let (streamed, complete) = chat_verdicts(reply);

        // Assert
        assert_eq!(complete, Vec::<&str>::new(), "{name}: complete twin");
        if !streamed.is_empty() {
            failures.push(format!("{name}: stream verifies {streamed:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A role opener and a finish with no refusal anywhere is not refused: the
/// fold reads it exactly as its complete twin, whose cache read verifies.
#[test]
fn a_role_and_finish_chat_stream_reads_as_its_complete_twin() {
    // Act
    let (streamed, complete) = chat_verdicts(ROLE_AND_FINISH);

    // Assert
    assert_eq!(complete, vec![PROMPT_CACHING]);
    assert_eq!(streamed, complete);
}

/// The parser keeps refusal text on the one delta that carried it, as the
/// only trace of the refusal in the reply's serialized chunks.
#[test]
fn the_chat_parser_keeps_refusal_text_on_its_own_delta() {
    // Act
    let refused = parse_compat(&compat_stream(REFUSAL_ONLY));
    let clean = parse_compat(&compat_stream(ROLE_AND_FINISH));

    // Assert
    let texts = |chunks: &[ChatChunk]| -> Vec<String> {
        chunks
            .iter()
            .flat_map(|chunk| &chunk.choices)
            .filter_map(|choice| choice.delta.refusal.clone())
            .collect()
    };
    assert_eq!(texts(&refused), [REFUSAL]);
    assert!(texts(&clean).is_empty());
    assert!(refused.iter().all(|c| c.opaque_events.is_empty()));
    let without_text = |chunks: &[ChatChunk]| -> Vec<String> {
        chunks
            .iter()
            .filter(|chunk| chunk.choices.iter().all(|c| c.delta.refusal.is_none()))
            .map(|chunk| serde_json::to_string(chunk).expect("chunk serializes"))
            .collect()
    };
    assert_eq!(without_text(&refused), without_text(&clean));
}

/// Upstreams that send `"refusal": null` or `""` on every delta are not
/// refusing: only a refusal with text marks the stream.
#[test]
fn a_null_or_empty_refusal_member_does_not_refuse_the_stream() {
    for (name, member) in [("null", Value::Null), ("empty", json!(""))] {
        // Arrange
        let frames: Vec<String> = compat_stream(CLEAN)
            .into_iter()
            .map(|line| match serde_json::from_str::<Value>(&line) {
                Ok(mut frame) if frame["choices"].as_array().is_some_and(|c| !c.is_empty()) => {
                    frame["choices"][0]["delta"]["refusal"] = member.clone();
                    frame.to_string()
                }
                _ => line,
            })
            .collect();

        // Act
        let streamed = verified(&fold(&parse_compat(&frames)));

        // Assert
        assert_eq!(streamed, vec![PROMPT_CACHING], "{name}");
    }
}
