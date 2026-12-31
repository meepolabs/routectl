//! Forward-compat catchalls for the three strict-tagged Anthropic SSE
//! enums.
//!
//! Extracted from `types.rs` so the parent stays under the project's
//! 800-LOC ceiling. Each public enum gains an `Other(Value)` arm:
//! unknown wire variants land there verbatim instead of failing serde
//! and propagating as `Error::Streaming` (which silently drops the
//! rest of the stream). The downstream consumer (the SSE state
//! machine in `sse.rs`) extracts the `type` tag from the held Value
//! via `v.get("type").and_then(Value::as_str)` for logging /
//! `OpenBlockKind::Unknown` / opaque-events forwarding.
//!
//! Production triggers that motivated this:
//! - `server_tool_use` / `web_search_tool_result` block-start types
//!   (web search beta, ships in
//!   `content_block_start.content_block`).
//! - `citations_delta` event type (emitted inside
//!   `web_search_tool_result` blocks).
//! - Any future top-level event Anthropic adds without a wire-shape
//!   migration.
//!
//! Pattern: the public enum is `#[derive(Debug)]` plus a custom
//! `Deserialize` impl that dispatches on the `type` tag and reads each
//! known type through its own payload struct; unknown tags fall to
//! `Other(Value)`. A tagged serde enum would lose which member of a
//! known type did not read, and its `#[serde(other)]` catchall the
//! `type` tag and the rest of the payload, which the SSE state machine
//! needs.
//!
//! A known type that does not read lands in `Malformed`, never in an
//! error: an error would end the stream.

use routectl_core::ReplyDefect;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::types::{SseDeltaUsage, SseMessage, SseMessageDelta};

// ---------------------------------------------------------------------------
// SseEvent -- top-level event envelope
// ---------------------------------------------------------------------------

/// Top-level SSE event envelope. `Other(Value)` is the forward-compat
/// catchall: a `type` tag not in the known set deserializes here with
/// the full event Value preserved (including the `type` field) so the
/// SSE state machine can log it and decide what to do.
#[derive(Debug)]
pub enum SseEvent {
    MessageStart {
        message: SseMessage,
    },
    ContentBlockStart {
        index: u32,
        content_block: SseContentBlockStart,
    },
    ContentBlockDelta {
        index: u32,
        delta: SseDelta,
    },
    ContentBlockStop {
        index: u32,
    },
    MessageDelta {
        delta: SseMessageDelta,
        usage: Option<SseDeltaUsage>,
        /// Every member of the event beside `type`, `delta` and `usage`.
        extras: Map<String, Value>,
    },
    MessageStop,
    Ping,
    Error {
        error: Value,
    },
    /// Forward-compat. Unknown top-level event types land here
    /// verbatim. Read `value.get("type")` for the wire tag.
    Other(Value),
    /// An event of a known type that does not read as that type.
    Malformed {
        raw: Value,
        defect: ReplyDefect,
    },
}

impl SseEvent {
    /// The wire type of this event and what is wrong with it, when it, its
    /// content block or its delta is of a known type and does not read.
    pub(super) fn defect(&self) -> Option<(&str, &ReplyDefect)> {
        match self {
            Self::Malformed { raw, defect } => Some((wire_type(raw)?, defect)),
            Self::ContentBlockStart {
                content_block: SseContentBlockStart::Malformed { defect, .. },
                ..
            } => Some(("content_block_start", defect)),
            Self::ContentBlockDelta {
                delta: SseDelta::Malformed { defect, .. },
                ..
            } => Some(("content_block_delta", defect)),
            _ => None,
        }
    }
}

fn wire_type(raw: &Value) -> Option<&str> {
    raw.get("type").and_then(Value::as_str)
}

/// Read `raw`, a `part` of the stream whose type is known, as that type.
fn read_known<T: DeserializeOwned>(part: &'static str, raw: &Value) -> Result<T, ReplyDefect> {
    T::deserialize(raw).map_err(|e| {
        let defect = ReplyDefect::in_value::<T>(raw);
        tracing::debug!(
            wire_type = wire_type(raw),
            error = %routectl_core::failed_read_for_log(&e, || defect.clone()),
            "anthropic SSE {part}: known tag failed typed deserialize; preserving raw Value",
        );
        defect
    })
}

#[derive(Deserialize)]
struct MessageStartPayload {
    message: SseMessage,
}

#[derive(Deserialize)]
struct ContentBlockStartPayload {
    index: u32,
    content_block: SseContentBlockStart,
}

#[derive(Deserialize)]
struct ContentBlockDeltaPayload {
    index: u32,
    delta: SseDelta,
}

#[derive(Deserialize)]
struct ContentBlockStopPayload {
    index: u32,
}

#[derive(Deserialize)]
struct MessageDeltaPayload {
    delta: SseMessageDelta,
    usage: Option<SseDeltaUsage>,
}

#[derive(Deserialize)]
struct ErrorPayload {
    error: Value,
}

impl<'de> Deserialize<'de> for SseEvent {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        const EVENT: &str = "event";
        let raw = Value::deserialize(de)?;
        let known = match wire_type(&raw) {
            Some("message_start") => read_known(EVENT, &raw)
                .map(|MessageStartPayload { message }| Self::MessageStart { message }),
            Some("content_block_start") => {
                read_known(EVENT, &raw).map(|p: ContentBlockStartPayload| Self::ContentBlockStart {
                    index: p.index,
                    content_block: p.content_block,
                })
            }
            Some("content_block_delta") => {
                read_known(EVENT, &raw).map(|p: ContentBlockDeltaPayload| Self::ContentBlockDelta {
                    index: p.index,
                    delta: p.delta,
                })
            }
            Some("content_block_stop") => read_known(EVENT, &raw)
                .map(|ContentBlockStopPayload { index }| Self::ContentBlockStop { index }),
            Some("message_delta") => {
                read_known(EVENT, &raw).map(|p: MessageDeltaPayload| Self::MessageDelta {
                    delta: p.delta,
                    usage: p.usage,
                    extras: unmodeled(&raw, MESSAGE_DELTA_EVENT_KEYS),
                })
            }
            Some("message_stop") => Ok(Self::MessageStop),
            Some("ping") => Ok(Self::Ping),
            Some("error") => {
                read_known(EVENT, &raw).map(|ErrorPayload { error }| Self::Error { error })
            }
            _ => return Ok(Self::Other(raw)),
        };
        Ok(known.unwrap_or_else(|defect| Self::Malformed { raw, defect }))
    }
}

// ---------------------------------------------------------------------------
// SseContentBlockStart -- block-open shapes
// ---------------------------------------------------------------------------

/// `content_block_start.content_block` payload. `Other(Value)` is the
/// forward-compat catchall: production triggers are `server_tool_use`
/// and `web_search_tool_result`. The held Value preserves the
/// `type` tag so the state machine can map it to
/// `OpenBlockKind::Unknown` and propagate as opaque-events.
#[derive(Debug)]
pub enum SseContentBlockStart {
    Text {
        /// Text the block opens with; empty when it all arrives in deltas.
        text: String,
        /// The block's members beyond its `type` and typed fields.
        extras: Map<String, Value>,
    },
    Thinking {
        // Same reason as `Text::text`: matched via `..` because the
        // streaming text arrives via `thinking_delta` events, not the
        // block-start payload.
        #[allow(dead_code)]
        thinking: String,
        /// The block's members beyond its `type` and typed fields.
        extras: Map<String, Value>,
    },
    ToolUse {
        id: String,
        name: String,
        /// Input the block opens with, null when absent. An upstream that
        /// streams the input sends `{}` here.
        input: Value,
        /// The block's members beyond its `type` and typed fields.
        extras: Map<String, Value>,
    },
    /// Encrypted thinking block (server emits the data verbatim; no
    /// per-token deltas follow). Required so a streamed response
    /// containing `redacted_thinking` deserializes cleanly instead of
    /// erroring on an unknown variant -- which silently dropped the
    /// rest of the stream in v0.4.0 pre-fix.
    RedactedThinking {
        data: String,
        /// The block's members beyond its `type` and typed fields.
        extras: Map<String, Value>,
    },
    /// Forward-compat. Unknown `content_block.type` tags land here
    /// verbatim (full block Value, including `type`).
    Other(Value),
    /// A block of a known type that does not read as that type; `defect`
    /// is placed from the event.
    Malformed { raw: Value, defect: ReplyDefect },
}

#[derive(Deserialize)]
struct TextStartPayload {
    text: String,
}

#[derive(Deserialize)]
struct ThinkingStartPayload {
    thinking: String,
}

#[derive(Deserialize)]
struct ToolUseStartPayload {
    id: String,
    name: String,
    #[serde(default)]
    input: Value,
}

#[derive(Deserialize)]
struct RedactedThinkingStartPayload {
    data: String,
}

impl<'de> Deserialize<'de> for SseContentBlockStart {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        const CONTENT_BLOCK: &str = "content_block";
        let raw = Value::deserialize(de)?;
        let known = match wire_type(&raw) {
            Some("text") => read_known(CONTENT_BLOCK, &raw).map(|p: TextStartPayload| Self::Text {
                text: p.text,
                extras: unmodeled(&raw, TEXT_START_KEYS),
            }),
            Some("thinking") => {
                read_known(CONTENT_BLOCK, &raw).map(|p: ThinkingStartPayload| Self::Thinking {
                    thinking: p.thinking,
                    extras: unmodeled(&raw, THINKING_START_KEYS),
                })
            }
            Some("tool_use") => {
                read_known(CONTENT_BLOCK, &raw).map(|p: ToolUseStartPayload| Self::ToolUse {
                    id: p.id,
                    name: p.name,
                    input: p.input,
                    extras: unmodeled(&raw, TOOL_USE_START_KEYS),
                })
            }
            Some("redacted_thinking") => {
                read_known(CONTENT_BLOCK, &raw).map(|p: RedactedThinkingStartPayload| {
                    Self::RedactedThinking {
                        data: p.data,
                        extras: unmodeled(&raw, REDACTED_THINKING_START_KEYS),
                    }
                })
            }
            _ => return Ok(Self::Other(raw)),
        };
        Ok(known.unwrap_or_else(|defect| Self::Malformed {
            raw,
            defect: defect.within(CONTENT_BLOCK),
        }))
    }
}

/// The members of a `message_delta` event the parser models.
const MESSAGE_DELTA_EVENT_KEYS: &[&str] = &["type", "delta", "usage"];

/// The members of a `text` block start the Anthropic stream render writes
/// itself.
const TEXT_START_KEYS: &[&str] = &["type", "text"];
/// The members of a `thinking` block start the render writes itself; the
/// signature arrives as its own delta.
const THINKING_START_KEYS: &[&str] = &["type", "thinking", "signature"];
/// The members of a `tool_use` block start the render writes itself; it
/// sends the input as an `input_json_delta`.
const TOOL_USE_START_KEYS: &[&str] = &["type", "id", "name", "input"];
/// The members of a `redacted_thinking` block start the render writes
/// itself.
const REDACTED_THINKING_START_KEYS: &[&str] = &["type", "data"];

/// The members of `block` other than `typed`.
fn unmodeled(block: &Value, typed: &[&str]) -> Map<String, Value> {
    block.as_object().map_or_else(Map::new, |members| {
        members
            .iter()
            .filter(|(key, _)| !typed.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    })
}

// ---------------------------------------------------------------------------
// SseDelta -- delta shapes
// ---------------------------------------------------------------------------

/// The members of a `thinking_delta` the Anthropic stream render writes
/// itself.
pub(super) const THINKING_DELTA_KEYS: &[&str] = &["type", "thinking"];

/// `content_block_delta.delta` payload. `Other(Value)` is the
/// forward-compat catchall: production trigger is `citations_delta`
/// emitted inside `web_search_tool_result` blocks.
#[derive(Debug)]
#[allow(clippy::enum_variant_names)] // wire shape: Anthropic prefixes every delta with `*Delta`
pub enum SseDelta {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        thinking: String,
        /// The delta's members beyond `type` and `thinking`.
        members: Map<String, Value>,
    },
    SignatureDelta {
        signature: String,
    },
    InputJsonDelta {
        partial_json: String,
    },
    /// Forward-compat. Unknown `delta.type` tags land here verbatim
    /// (full delta Value, including `type`).
    Other(Value),
    /// A delta of a known type that does not read as that type; `defect`
    /// is placed from the event.
    Malformed {
        raw: Value,
        defect: ReplyDefect,
    },
}

#[derive(Deserialize)]
struct TextDeltaPayload {
    text: String,
}

#[derive(Deserialize)]
struct SignatureDeltaPayload {
    signature: String,
}

#[derive(Deserialize)]
struct InputJsonDeltaPayload {
    partial_json: String,
}

/// The typed shape of a `thinking_delta`, its other members beside.
#[derive(Deserialize)]
struct ThinkingDeltaPayload {
    thinking: String,
    #[serde(flatten)]
    members: Map<String, Value>,
}

impl<'de> Deserialize<'de> for SseDelta {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        const DELTA: &str = "delta";
        let raw = Value::deserialize(de)?;
        let known = match wire_type(&raw) {
            Some("text_delta") => {
                read_known(DELTA, &raw).map(|TextDeltaPayload { text }| Self::TextDelta { text })
            }
            Some("thinking_delta") => read_known(DELTA, &raw).map(|p: ThinkingDeltaPayload| {
                let mut members = p.members;
                members.retain(|key, _| !THINKING_DELTA_KEYS.contains(&key.as_str()));
                Self::ThinkingDelta {
                    thinking: p.thinking,
                    members,
                }
            }),
            Some("signature_delta") => {
                read_known(DELTA, &raw).map(|p: SignatureDeltaPayload| Self::SignatureDelta {
                    signature: p.signature,
                })
            }
            Some("input_json_delta") => {
                read_known(DELTA, &raw).map(|p: InputJsonDeltaPayload| Self::InputJsonDelta {
                    partial_json: p.partial_json,
                })
            }
            _ => return Ok(Self::Other(raw)),
        };
        Ok(known.unwrap_or_else(|defect| Self::Malformed {
            raw,
            defect: defect.within(DELTA),
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // -----------------------------------------------------------------
    // SseEvent::Other
    // -----------------------------------------------------------------

    /// Unknown top-level event tag deserializes into `Other(Value)`
    /// without a serde error. Pin the type_tag and a payload field
    /// are both reachable via the held Value so the state machine
    /// can log the wire shape.
    #[test]
    fn sse_event_other_captures_unknown_top_level_event() {
        // Arrange
        let raw = json!({"type": "new_top_level_event", "data": 42});

        // Act
        let parsed: SseEvent = serde_json::from_value(raw.clone()).expect("must not error");

        // Assert
        match parsed {
            SseEvent::Other(v) => {
                assert_eq!(
                    v.get("type").and_then(Value::as_str),
                    Some("new_top_level_event")
                );
                assert_eq!(v.get("data").and_then(Value::as_i64), Some(42));
                assert_eq!(v, raw, "Other must hold the full wire Value");
            }
            other => panic!("expected SseEvent::Other, got: {other:?}"),
        }
    }

    /// Known top-level event types (here: `ping`) keep deserializing
    /// to their typed variant; the catchall must NOT swallow them.
    #[test]
    fn sse_event_known_ping_still_deserializes_to_typed_variant() {
        // Arrange
        let raw = json!({"type": "ping"});

        // Act
        let parsed: SseEvent = serde_json::from_value(raw).unwrap();

        // Assert
        assert!(matches!(parsed, SseEvent::Ping));
    }

    /// `error` event keeps surfacing as `SseEvent::Error` so the SSE
    /// wrapper can map it to `Error::Streaming`. This pins the
    /// in-stream error contract that
    /// `in_stream_error_event_surfaces_as_streaming_error` (in
    /// sse.rs) relies on.
    #[test]
    fn sse_event_error_variant_not_swallowed_by_other() {
        // Arrange
        let raw = json!({
            "type": "error",
            "error": {"type": "overloaded_error", "message": "slow down"},
        });

        // Act
        let parsed: SseEvent = serde_json::from_value(raw).unwrap();

        // Assert
        match parsed {
            SseEvent::Error { error } => {
                assert_eq!(
                    error.get("type").and_then(Value::as_str),
                    Some("overloaded_error"),
                );
            }
            other => panic!("expected SseEvent::Error, got: {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // SseContentBlockStart::Other
    // -----------------------------------------------------------------

    /// Production failure trigger #1: `server_tool_use` (web search
    /// beta). The exact wire shape lands in
    /// `content_block_start.content_block`. Pin that the type_tag is
    /// preserved AND the `input` payload survives verbatim so the
    /// state machine can forward it via opaque-events.
    #[test]
    fn sse_content_block_start_other_captures_server_tool_use_verbatim() {
        // Arrange -- exact wire shape from the web-search beta.
        let raw = json!({
            "type": "server_tool_use",
            "id": "srv_01",
            "name": "web_search",
            "input": {"query": "test"},
        });

        // Act
        let parsed: SseContentBlockStart =
            serde_json::from_value(raw.clone()).expect("must not error");

        // Assert
        match parsed {
            SseContentBlockStart::Other(v) => {
                assert_eq!(
                    v.get("type").and_then(Value::as_str),
                    Some("server_tool_use"),
                    "type_tag must survive in the held Value",
                );
                assert_eq!(v.get("id").and_then(Value::as_str), Some("srv_01"));
                assert_eq!(v.get("name").and_then(Value::as_str), Some("web_search"));
                assert_eq!(
                    v.get("input")
                        .and_then(|i| i.get("query"))
                        .and_then(Value::as_str),
                    Some("test"),
                    "input payload must survive verbatim",
                );
                assert_eq!(v, raw, "Other must hold the entire wire Value");
            }
            other => panic!("expected SseContentBlockStart::Other, got: {other:?}"),
        }
    }

    /// Production failure trigger #2: `web_search_tool_result`. Pin
    /// the `tool_use_id` and (empty) `content` array survive.
    #[test]
    fn sse_content_block_start_other_captures_web_search_tool_result() {
        // Arrange
        let raw = json!({
            "type": "web_search_tool_result",
            "tool_use_id": "srv_01",
            "content": [],
        });

        // Act
        let parsed: SseContentBlockStart =
            serde_json::from_value(raw.clone()).expect("must not error");

        // Assert
        match parsed {
            SseContentBlockStart::Other(v) => {
                assert_eq!(
                    v.get("type").and_then(Value::as_str),
                    Some("web_search_tool_result"),
                );
                assert_eq!(v.get("tool_use_id").and_then(Value::as_str), Some("srv_01"),);
                assert!(
                    v.get("content").is_some_and(Value::is_array),
                    "content array must survive",
                );
                assert_eq!(v, raw);
            }
            other => panic!("expected SseContentBlockStart::Other, got: {other:?}"),
        }
    }

    /// Known content-block types (here: `redacted_thinking`) keep
    /// deserializing to their typed variant.
    #[test]
    fn sse_content_block_start_known_redacted_thinking_still_typed() {
        // Arrange
        let raw = json!({"type": "redacted_thinking", "data": "ENCRYPTED"});

        // Act
        let parsed: SseContentBlockStart = serde_json::from_value(raw).unwrap();

        // Assert
        match parsed {
            SseContentBlockStart::RedactedThinking { data, extras } => {
                assert_eq!(data, "ENCRYPTED");
                assert!(extras.is_empty(), "typed members are not extras");
            }
            other => panic!("expected RedactedThinking, got: {other:?}"),
        }
    }

    // -----------------------------------------------------------------
    // SseDelta::Other
    // -----------------------------------------------------------------

    /// Production failure trigger: `citations_delta` (emitted inside
    /// `web_search_tool_result` blocks). Pin the type_tag survives
    /// and the nested `citation` payload is reachable via Value::get.
    #[test]
    fn sse_delta_other_captures_citations_delta_verbatim() {
        // Arrange -- shape Anthropic emits per the web-search beta.
        let raw = json!({
            "type": "citations_delta",
            "citation": {
                "type": "web_search_result_location",
                "cited_text": "...",
                "url": "...",
            },
        });

        // Act
        let parsed: SseDelta = serde_json::from_value(raw.clone()).expect("must not error");

        // Assert
        match parsed {
            SseDelta::Other(v) => {
                assert_eq!(
                    v.get("type").and_then(Value::as_str),
                    Some("citations_delta"),
                );
                let citation = v.get("citation").expect("citation field preserved");
                assert_eq!(
                    citation.get("type").and_then(Value::as_str),
                    Some("web_search_result_location"),
                );
                assert_eq!(citation.get("url").and_then(Value::as_str), Some("..."),);
                assert_eq!(v, raw);
            }
            other => panic!("expected SseDelta::Other, got: {other:?}"),
        }
    }

    /// Known delta types (here: `text_delta`) keep deserializing to
    /// their typed variant.
    #[test]
    fn sse_delta_known_text_delta_still_typed() {
        // Arrange
        let raw = json!({"type": "text_delta", "text": "hello"});

        // Act
        let parsed: SseDelta = serde_json::from_value(raw).unwrap();

        // Assert
        match parsed {
            SseDelta::TextDelta { text } => assert_eq!(text, "hello"),
            other => panic!("expected TextDelta, got: {other:?}"),
        }
    }

    /// A known event, block or delta that does not read keeps its raw value
    /// and says which member is at fault, placed from the event.
    #[test]
    fn a_known_type_that_does_not_read_is_malformed_and_never_an_error() {
        let start = |block: Value| json!({"type": "content_block_start", "index": 0, "content_block": block});
        let delta =
            |delta: Value| json!({"type": "content_block_delta", "index": 0, "delta": delta});
        let rows = [
            (json!({"type": "message_start"}), "message: missing"),
            (
                json!({"type": "message_start", "message": {
                    "id": "m", "model": "m", "x": "zq",
                    "usage": {"input_tokens": "zq", "output_tokens": 1}}}),
                "message.usage.input_tokens: expected u32, found string",
            ),
            (
                json!({"type": "content_block_start", "index": -1, "content_block": {"type": "new"}}),
                "index: expected u32, found negative integer out of range",
            ),
            (
                json!({"type": "content_block_delta", "index": "zq",
                       "delta": {"type": "text_delta", "text": "zq"}}),
                "index: expected u32, found string",
            ),
            (json!({"type": "content_block_stop"}), "index: missing"),
            (
                json!({"type": "message_delta", "delta": {"stop_reason": ["zq"]}}),
                "delta.stop_reason: expected string, found array",
            ),
            (json!({"type": "error"}), "error: missing"),
            (
                start(json!({"type": "text", "text": null})),
                "content_block.text: expected string, found null",
            ),
            (
                start(json!({"type": "thinking"})),
                "content_block.thinking: missing",
            ),
            (
                start(json!({"type": "tool_use", "id": 42, "name": "zq"})),
                "content_block.id: expected string, found integer",
            ),
            (
                start(json!({"type": "redacted_thinking", "data": true})),
                "content_block.data: expected string, found boolean",
            ),
            (delta(json!({"type": "text_delta"})), "delta.text: missing"),
            (
                delta(json!({"type": "thinking_delta", "thinking": {"zq": 1}, "zq": 1})),
                "delta.thinking: expected string, found object",
            ),
            (
                delta(json!({"type": "signature_delta", "signature": 1.5})),
                "delta.signature: expected string, found decimal",
            ),
            (
                delta(json!({"type": "input_json_delta", "partial_json": {}})),
                "delta.partial_json: expected string, found object",
            ),
        ];
        for (wire, reason) in rows {
            let parsed: SseEvent = serde_json::from_value(wire.clone()).expect("not an error");

            let (event_type, defect) = parsed.defect().expect("a defect");
            assert_eq!(defect.to_string(), reason, "{wire}");
            assert_eq!(event_type, wire["type"], "{wire}");
            let (raw, sent) = match &parsed {
                SseEvent::Malformed { raw, .. } => (raw, &wire),
                SseEvent::ContentBlockStart {
                    content_block: SseContentBlockStart::Malformed { raw, .. },
                    ..
                } => (raw, &wire["content_block"]),
                SseEvent::ContentBlockDelta {
                    delta: SseDelta::Malformed { raw, .. },
                    ..
                } => (raw, &wire["delta"]),
                other => panic!("not malformed: {other:?}"),
            };
            assert_eq!(raw, sent, "the raw value is kept whole");
        }
    }

    /// The soft-fall DEBUG renders serde's error through the upstream scrub:
    /// a wrong-typed field quotes its string value in the error text.
    #[test]
    fn known_tag_deserialize_failure_logs_the_serde_error_scrubbed() {
        let key = "sk-ant-api03-PlantedWrongTypedIndex0123456789";
        let raw = json!({
            "type": "content_block_stop",
            "index": format!("upstream-sentinel-kept {key}"),
        });

        let events = routectl_testkit::capture_events(|| {
            let parsed: SseEvent = serde_json::from_value(raw.clone()).expect("must not error");
            assert!(matches!(parsed, SseEvent::Malformed { .. }), "{parsed:?}");
        });

        let line = events
            .iter()
            .find(|e| e.message.contains("known tag failed typed deserialize"))
            .unwrap_or_else(|| panic!("soft-fall DEBUG must fire: {events:?}"));
        let error = line.field("error").expect("error field");
        assert!(error.contains("upstream-sentinel-kept"), "{error}");
        assert!(error.contains("[redacted]"), "{error}");
        assert!(!error.contains("sk-ant-api03-"), "{error}");
    }
}
