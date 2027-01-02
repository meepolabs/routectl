//! OpenAI Responses API response + streaming wire types.
//!
//! Sibling of `types.rs` (which carries the Serialize-only request
//! shapes). Splitting the deserialize-only types here keeps each file
//! under the 800-line cap and makes ownership obvious:
//! - `types.rs`           -- request body (egress -> upstream)
//! - `response_types.rs`  -- response body + SSE event payloads
//!   (upstream -> ingress)
//!
//! Reference:
//! - `codex-rs/codex-api/src/common.rs` -- ResponsesResponse +
//!   ResponseCompleted shapes.
//! - `codex-rs/codex-api/src/sse/responses.rs:179-192` -- the
//!   `ResponsesStreamEvent` flat-schema shape (codex deserializes
//!   every Responses SSE event into the same struct with all fields
//!   optional and dispatches on `kind`/`type`).
//! - `codex-rs/app-server-protocol/schema/typescript/ResponseItem.ts`
//!   -- per-item-type schemas (reasoning, message, function_call,
//!   function_call_output).
//!
//! All types tolerate missing fields (`#[serde(default)]`) so a
//! minimal upstream reply parses cleanly. Forward compat: every
//! tagged-union (`ResponseOutputItem`, `ResponsesOutputContent`,
//! `ReasoningContent`) has an `Other(Value)` catch-all so a new wire
//! shape doesn't break the decoder.

use serde::Deserialize;
use serde_json::{Map, Value};

use super::ANNOTATIONS;

// ---------------------------------------------------------------------------
// Non-streaming response body (POST /responses with stream:false)
// ---------------------------------------------------------------------------

/// Top-level OpenAI Responses response body. Mirrors the codex
/// `ResponseCompleted` + `ResponsesResponse` shapes (codex splits the
/// "I see a complete response" wire object across two structs; we keep
/// the one-shot path on a single struct to match Anthropic/Bedrock
/// patterns).
#[derive(Debug, Default, Deserialize)]
pub struct ResponsesResponse {
    #[serde(default)]
    pub(crate) id: String,
    /// Echo of `"response"` from upstream. Currently unused but kept on
    /// the wire-shape struct for forward compat.
    #[serde(default, rename = "object")]
    pub(crate) _object: Option<String>,
    #[serde(default)]
    pub(crate) created_at: i64,
    /// `"completed" | "in_progress" | "incomplete" | "failed" |
    /// "cancelled"`. Optional because a minimal reply (or a
    /// generic-error JSON envelope from a misconfigured upstream) may
    /// omit it; the translator falls back to `None`.
    #[serde(default)]
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) error: Option<Value>,
    #[serde(default)]
    pub(crate) incomplete_details: Option<IncompleteDetails>,
    #[serde(default)]
    pub(crate) model: String,
    #[serde(default)]
    pub(crate) output: Vec<ResponseOutputItem>,
    #[serde(default)]
    pub(crate) usage: Option<ResponsesUsage>,
    /// Top-level members this struct does not model, for a Responses
    /// client to receive back.
    #[serde(flatten)]
    pub(crate) extras: Map<String, Value>,
}

/// `incomplete_details: { reason: "..." }`. Reason values seen in the
/// codex test fixtures: `"max_output_tokens"`, `"content_filter"`.
#[derive(Debug, Deserialize)]
pub struct IncompleteDetails {
    #[serde(default)]
    pub(crate) reason: Option<String>,
}

/// One entry in `response.output[]`. Dispatched on `"type"` by a
/// custom Deserialize impl (see below) so the `Other` variant can
/// preserve the full raw JSON for forward-compat egress passthrough.
///
/// - `message`        -- assistant content (text or refusal)
/// - `reasoning`      -- chain-of-thought summary + optional
///   encrypted_content signature
/// - `function_call`  -- tool invocation
/// - `Other(Value)`   -- forward compat (function_call_output on the
///   response side, future custom_tool_call, web_search, mcp_call,
///   etc.). Carries the original JSON value verbatim so the response
///   translator can lift the `type` tag into `ContentPart::Other.type_tag`
///   and the remaining fields into `extras`.
///
/// Several wire-only fields carry a field-level `#[allow(dead_code)]`:
/// the translator does not consume them today, but each one's declared
/// type is an active parse check on a KNOWN item type. Deserialization
/// of `message` / `reasoning` / `function_call` goes through the typed
/// payload structs below, where a type mismatch on any modeled field is
/// an error rather than a fall-through to `Other`. Dropping such a
/// field would silently widen the accepted wire shape (e.g. `"id": 3`
/// would begin to parse), so the fields stay and only the lint is
/// scoped down. `Serialize` is derived nowhere in this file, so no
/// field is retained for re-emission -- retention buys strictness, not
/// round-tripping.
#[derive(Debug)]
pub enum ResponseOutputItem {
    Message {
        /// The upstream message item id, echoed by a Responses ingress.
        id: String,
        /// Type-checks `role` as a string. Read by this module's tests
        /// but not by the translator, so the lib target sees it dead.
        #[allow(dead_code)]
        role: String,
        /// Type-checks `status` as a string-or-null.
        #[allow(dead_code)]
        status: Option<String>,
        content: Vec<ResponsesOutputContent>,
        /// The item's members outside [`OUTPUT_MESSAGE_ITEM_KEYS`].
        members: Map<String, Value>,
    },
    Reasoning {
        id: String,
        summary: Vec<ReasoningSummary>,
        content: Vec<ReasoningContent>,
        /// Replay signature. Present on items the upstream wants the
        /// client to echo back verbatim on the next turn (mirrors
        /// codex `arc_monitor.rs:325-336`).
        encrypted_content: Option<String>,
        /// Type-checks `status` as a string-or-null on a `reasoning`
        /// item.
        #[allow(dead_code)]
        status: Option<String>,
        /// The item's members outside [`OUTPUT_REASONING_ITEM_KEYS`].
        members: Map<String, Value>,
    },
    FunctionCall {
        /// Type-checks `id` as a string on a `function_call` item.
        #[allow(dead_code)]
        id: String,
        call_id: String,
        name: String,
        arguments: String,
        /// Type-checks `status` as a string-or-null on a
        /// `function_call` item.
        #[allow(dead_code)]
        status: Option<String>,
        /// The item's members outside [`OUTPUT_FUNCTION_CALL_ITEM_KEYS`].
        members: Map<String, Value>,
    },
    /// Forward-compat catchall. Preserves the original `{type, ...}`
    /// JSON verbatim so the response translator emits a
    /// `ContentPart::Other { type_tag, extras }` carrying every field.
    Other(Value),
}

impl<'de> Deserialize<'de> for ResponseOutputItem {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // Step 1: deserialize to a generic JSON Value so the "type"
        // discriminant can be inspected without committing to a
        // tagged-enum decode that would either reject unknown types or
        // drop their payload. Mirrors the pattern in
        // `bedrock/converse/response_types.rs::ConverseResponseContentBlock`
        // which uses untagged + Other(Value) for the same reason.
        let value = Value::deserialize(deserializer)?;
        let kind = value
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        match kind.as_str() {
            "message" => {
                // Each known variant has a small typed payload struct
                // immediately below; we serde-translate the captured
                // Value into that struct. A schema mismatch on a known
                // type is still an error (the translator depends on
                // typed fields), but UNKNOWN types fall to Other and
                // preserve their JSON.
                let members = item_members(&value, OUTPUT_MESSAGE_ITEM_KEYS);
                let m: MessageItemPayload =
                    routectl_core::read_reply(&value).map_err(serde::de::Error::custom)?;
                Ok(Self::Message {
                    id: m.id,
                    role: m.role,
                    status: m.status,
                    content: m.content,
                    members,
                })
            }
            "reasoning" => {
                let members = reasoning_item_members(&value);
                let r: ReasoningItemPayload =
                    routectl_core::read_reply(&value).map_err(serde::de::Error::custom)?;
                Ok(Self::Reasoning {
                    id: r.id,
                    summary: r.summary,
                    content: r.content,
                    encrypted_content: r.encrypted_content,
                    status: r.status,
                    members,
                })
            }
            "function_call" => {
                let members = item_members(&value, OUTPUT_FUNCTION_CALL_ITEM_KEYS);
                let f: FunctionCallItemPayload =
                    routectl_core::read_reply(&value).map_err(serde::de::Error::custom)?;
                Ok(Self::FunctionCall {
                    id: f.id,
                    call_id: f.call_id,
                    name: f.name,
                    arguments: f.arguments,
                    status: f.status,
                    members,
                })
            }
            _ => Ok(Self::Other(value)),
        }
    }
}

/// The `message` output item members the Responses render writes itself,
/// whether or not it emits them: its `status` is the render's own item
/// lifecycle. Every other member is carried back to a Responses client.
pub const OUTPUT_MESSAGE_ITEM_KEYS: &[&str] = &["type", "id", "role", "status", "content"];

/// The `output_text` part members the Responses render writes itself.
/// Every other member of the part is carried back to a Responses client, and
/// so are non-empty `annotations`: the render writes an empty list unless it
/// converted citations of its own.
pub const OUTPUT_TEXT_PART_KEYS: &[&str] = &["type", "text", "annotations"];

/// The carried members of each `output_text` part of the `message` item
/// `content`, keyed by the part's position in it.
pub(super) fn output_text_part_members(content: &Value) -> Vec<(u32, Map<String, Value>)> {
    content
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, part)| {
            let members = output_text_members(part);
            let index = u32::try_from(index).ok()?;
            (!members.is_empty()).then_some((index, members))
        })
        .collect()
}

/// The carried members of the content part `part`; none unless it is an
/// `output_text` part.
pub(super) fn output_text_members(part: &Value) -> Map<String, Value> {
    if part.get("type").and_then(Value::as_str) != Some("output_text") {
        return Map::new();
    }
    let mut members = item_members(part, OUTPUT_TEXT_PART_KEYS);
    if let Some(annotations) = part.get(ANNOTATIONS).and_then(Value::as_array) {
        carry_annotations(&mut members, annotations);
    }
    members
}

/// Add a part's `annotations` to its carried `members`, unless it has none.
pub(super) fn carry_annotations(members: &mut Map<String, Value>, annotations: &[Value]) {
    if !annotations.is_empty() {
        members.insert(ANNOTATIONS.to_owned(), Value::Array(annotations.to_vec()));
    }
}

/// The `reasoning` output item members the Responses render writes itself,
/// whether or not it emits them. The item's `status` is not among them, so
/// it is carried.
pub const OUTPUT_REASONING_ITEM_KEYS: &[&str] =
    &["type", "id", "summary", "content", "encrypted_content"];

/// The `function_call` output item members the Responses render writes
/// itself, whether or not it emits them: `namespace` is stamped from the
/// client's own tool declarations. The item's `id` and `status` are not
/// among them, so they are carried.
pub const OUTPUT_FUNCTION_CALL_ITEM_KEYS: &[&str] =
    &["type", "call_id", "name", "arguments", "namespace"];

/// The members of the output item `item` that `owned` does not name, for a
/// Responses client to get back on that item.
pub(super) fn item_members(item: &Value, owned: &[&str]) -> Map<String, Value> {
    item.as_object()
        .map(|members| {
            members
                .iter()
                .filter(|(key, _)| !owned.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The members of the `reasoning` output item `item` that a Responses client
/// gets back on that item: those [`OUTPUT_REASONING_ITEM_KEYS`] does not name, and
/// an empty `content` array. The render rebuilds `content` from the item's
/// reasoning text, so it has no entry to rebuild an empty one from.
pub(super) fn reasoning_item_members(item: &Value) -> Map<String, Value> {
    let mut members = item_members(item, OUTPUT_REASONING_ITEM_KEYS);
    if let Some(content) = item
        .get("content")
        .filter(|c| c.as_array().is_some_and(Vec::is_empty))
    {
        members.insert("content".to_owned(), content.clone());
    }
    members
}

#[derive(Debug, Deserialize)]
struct MessageItemPayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    content: Vec<ResponsesOutputContent>,
}

#[derive(Debug, Deserialize)]
struct ReasoningItemPayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    summary: Vec<ReasoningSummary>,
    #[serde(default)]
    content: Vec<ReasoningContent>,
    #[serde(default)]
    encrypted_content: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FunctionCallItemPayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    call_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: String,
    #[serde(default)]
    status: Option<String>,
}

/// Outer-level `Other` carries no fields because serde's `#[serde(other)]`
/// only matches the tag. For forward-compat extras we use a second
/// untagged-fallback variant via a wrapper enum below.
///
/// Variants of `ResponsesOutputContent` (inside Message.content):
///
///   - `output_text` -- assistant text + optional annotations
///   - `refusal`     -- safety refusal string
///   - `Other(Value)` -- forward compat
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponsesOutputContent {
    OutputText {
        #[serde(default)]
        text: String,
        /// Annotations array (citations etc.), carried with the part's
        /// members.
        #[serde(default)]
        annotations: Vec<Value>,
        /// The part's members beyond [`OUTPUT_TEXT_PART_KEYS`].
        #[serde(flatten)]
        members: Map<String, Value>,
    },
    Refusal {
        #[serde(default)]
        refusal: String,
    },
    /// Catchall via the serde `other` discriminant. Inner payload not
    /// preserved -- callers that need verbatim passthrough should add
    /// the missing variant.
    #[serde(other)]
    Other,
}

/// One summary block on a `Reasoning` output item.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReasoningSummary {
    SummaryText {
        #[serde(default)]
        text: String,
    },
    #[serde(other)]
    Other,
}

/// One content block on a `Reasoning` output item.
///
/// - `reasoning_text`      -- visible chain-of-thought text
/// - `text`                -- alias for `reasoning_text` emitted by
///   some Responses-API model variants (codex
///   `protocol/src/models.rs:1198-1203` documents both tags coexisting
///   on the `ReasoningItemContent` union)
/// - `reasoning_encrypted` -- safety-redacted reasoning
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReasoningContent {
    ReasoningText {
        #[serde(default)]
        text: String,
    },
    /// Plain `"text"` discriminant, identical payload to
    /// `reasoning_text`. Treated as a reasoning-text block by the
    /// translator (mapped to `ReasoningDetailKind::Text`).
    Text {
        #[serde(default)]
        text: String,
    },
    ReasoningEncrypted {
        #[serde(default)]
        encrypted_content: String,
    },
    #[serde(other)]
    Other,
}

/// Token usage shape. Fields all optional via `#[serde(default)]` so a
/// minimal reply (e.g. an error envelope that still happens to include
/// `usage: {}`) doesn't trip serde.
#[derive(Debug, Deserialize)]
pub struct ResponsesUsage {
    #[serde(default)]
    pub(crate) input_tokens: u32,
    /// `{ cached_tokens: N, ... }`. Captured as a free-form Value so
    /// future detail fields ride through without a rebuild.
    #[serde(default)]
    pub(crate) input_tokens_details: Option<Value>,
    #[serde(default)]
    pub(crate) output_tokens: u32,
    /// `{ reasoning_tokens: N, ... }`. Same forward-compat shape as
    /// `input_tokens_details`.
    #[serde(default)]
    pub(crate) output_tokens_details: Option<Value>,
    #[serde(default)]
    pub(crate) total_tokens: u32,
    /// Usage members this struct does not model.
    #[serde(flatten)]
    pub(crate) extras: Map<String, Value>,
}

impl ResponsesUsage {
    /// The usage members a Responses client gets back beside the typed
    /// counts: every unmodeled member, plus each details object whole. A
    /// render owns precedence, so a typed count read out of a details
    /// object still wins over its carried copy.
    pub(crate) fn carried_members(&self) -> Map<String, Value> {
        let mut members = self.extras.clone();
        let details = [
            ("input_tokens_details", &self.input_tokens_details),
            ("output_tokens_details", &self.output_tokens_details),
        ];
        for (key, value) in details {
            if let Some(value) = value {
                members.insert(key.to_string(), value.clone());
            }
        }
        members
    }
}

// ---------------------------------------------------------------------------
// SSE streaming event payloads
// ---------------------------------------------------------------------------

/// Flat-schema SSE event shape mirroring codex's
/// `ResponsesStreamEvent`. Every Responses SSE event is JSON of this
/// form -- the `type` discriminant drives dispatch in `sse.rs`.
///
/// All payload-bearing fields are optional because each event only
/// populates a small subset. We intentionally do NOT model this as a
/// per-type tagged enum: codex itself uses the flat shape, OpenAI adds
/// new event kinds quarterly, and a tagged enum would refuse to parse
/// future kinds (forward-compat regression). The flat shape parses
/// every event the same way; unknown `type` values land in `sse.rs`'s
/// default arm and log at debug.
///
/// The unconsumed fields below keep field-level `#[allow(dead_code)]`
/// rather than being removed: each declared type is an active check
/// that the wire value has the right primitive shape, and this struct
/// deserializes EVERY event on the stream. Removing one would let a
/// wrong-typed value for that key (e.g. `"item_id": 7`) parse where it
/// currently errors. Deserialize-only: what a Responses client gets back
/// is read from `raw`, never re-serialized from these fields.
#[derive(Debug, Default, Deserialize)]
pub struct ResponsesStreamEvent {
    #[serde(rename = "type", default)]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) item: Option<Value>,
    /// Item id correlated with this event (some events carry it
    /// alongside `output_index`). Type-checks the key as a
    /// string-or-null.
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) item_id: Option<String>,
    #[serde(default)]
    pub(crate) output_index: Option<u32>,
    /// content_index on reasoning_text deltas: which reasoning text part
    /// of the item the delta extends.
    #[serde(default)]
    pub(crate) content_index: Option<u32>,
    /// summary_index on reasoning_summary_text deltas: which summary part
    /// of the item the delta extends.
    #[serde(default)]
    pub(crate) summary_index: Option<u32>,
    /// call_id on function_call.* deltas (alternative dispatch key for
    /// future event kinds that don't carry output_index). Type-checks
    /// the key as a string-or-null.
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) call_id: Option<String>,
    #[serde(default)]
    pub(crate) delta: Option<String>,
    /// Final text on `*.done` events. The state machine relies on
    /// accumulated deltas instead, but the field type-checks the key as
    /// a string-or-null.
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) text: Option<String>,
    /// Finalized arguments on function_call_arguments.done. Emitted
    /// by the state machine only when no argument delta preceded it.
    #[serde(default)]
    pub(crate) arguments: Option<String>,
    /// The whole refusal on `refusal.done`. Untyped, so a non-string member
    /// of this name on another event does not fail the stream.
    #[serde(default)]
    pub(crate) refusal: Option<Value>,
    /// The finished part on `content_part.done`. Untyped, like `refusal`.
    #[serde(default)]
    pub(crate) part: Option<Value>,
    #[serde(default)]
    pub(crate) response: Option<Value>,
    /// The event's JSON text as the upstream sent it, kept by
    /// `sse::parse_data_line` so an event of an unmodeled type, or the
    /// unmodeled members of a modeled one, can reach a Responses client.
    /// Parsed only for such a client.
    #[serde(skip)]
    pub(crate) raw: Option<Box<str>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn responses_response_text_only_deserializes() {
        // Arrange
        let raw = json!({
            "id": "resp_01",
            "object": "response",
            "created_at": 1700000000,
            "status": "completed",
            "model": "gpt-5-codex",
            "output": [{
                "type": "message",
                "id": "msg_1",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "hi"}]
            }],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 5,
                "total_tokens": 15
            }
        });

        // Act
        let resp: ResponsesResponse = serde_json::from_value(raw).unwrap();

        // Assert
        assert_eq!(resp.id, "resp_01");
        assert_eq!(resp.status.as_deref(), Some("completed"));
        assert_eq!(resp.output.len(), 1);
        match &resp.output[0] {
            ResponseOutputItem::Message { content, role, .. } => {
                assert_eq!(role, "assistant");
                match &content[0] {
                    ResponsesOutputContent::OutputText { text, .. } => assert_eq!(text, "hi"),
                    other => panic!("expected OutputText, got {other:?}"),
                }
            }
            other => panic!("expected Message, got {other:?}"),
        }
        assert_eq!(resp.usage.unwrap().output_tokens, 5);
    }

    #[test]
    fn responses_response_reasoning_with_encrypted_content_deserializes() {
        // Arrange
        let raw = json!({
            "output": [{
                "type": "reasoning",
                "id": "rs_1",
                "summary": [{"type": "summary_text", "text": "thinking"}],
                "encrypted_content": "ENC123"
            }]
        });

        // Act
        let resp: ResponsesResponse = serde_json::from_value(raw).unwrap();

        // Assert
        match &resp.output[0] {
            ResponseOutputItem::Reasoning {
                summary,
                encrypted_content,
                ..
            } => {
                assert_eq!(summary.len(), 1);
                match &summary[0] {
                    ReasoningSummary::SummaryText { text } => assert_eq!(text, "thinking"),
                    other => panic!("expected SummaryText, got {other:?}"),
                }
                assert_eq!(encrypted_content.as_deref(), Some("ENC123"));
            }
            other => panic!("expected Reasoning, got {other:?}"),
        }
    }

    #[test]
    fn responses_response_function_call_deserializes() {
        // Arrange
        let raw = json!({
            "output": [{
                "type": "function_call",
                "id": "fc_1",
                "call_id": "call_abc",
                "name": "get_weather",
                "arguments": "{\"loc\":\"Tokyo\"}"
            }]
        });

        // Act
        let resp: ResponsesResponse = serde_json::from_value(raw).unwrap();

        // Assert
        match &resp.output[0] {
            ResponseOutputItem::FunctionCall {
                call_id,
                name,
                arguments,
                ..
            } => {
                assert_eq!(call_id, "call_abc");
                assert_eq!(name, "get_weather");
                assert_eq!(arguments, "{\"loc\":\"Tokyo\"}");
            }
            other => panic!("expected FunctionCall, got {other:?}"),
        }
    }

    #[test]
    fn responses_response_unknown_output_type_falls_to_other() {
        // Arrange
        let raw = json!({
            "output": [{"type": "web_search_call", "id": "ws_1"}]
        });

        // Act
        let resp: ResponsesResponse = serde_json::from_value(raw).unwrap();

        // Assert: Other now carries the raw Value so the response
        // translator can lift the type tag and extras.
        match &resp.output[0] {
            ResponseOutputItem::Other(v) => {
                assert_eq!(
                    v.get("type").and_then(|t| t.as_str()),
                    Some("web_search_call")
                );
                assert_eq!(v.get("id").and_then(|t| t.as_str()), Some("ws_1"));
            }
            other => panic!("expected Other, got {other:?}"),
        }
    }

    #[test]
    fn responses_stream_event_flat_schema_deserializes() {
        // Arrange
        let raw = json!({
            "type": "response.output_text.delta",
            "output_index": 0,
            "delta": "hello"
        });

        // Act
        let ev: ResponsesStreamEvent = serde_json::from_value(raw).unwrap();

        // Assert
        assert_eq!(ev.kind, "response.output_text.delta");
        assert_eq!(ev.output_index, Some(0));
        assert_eq!(ev.delta.as_deref(), Some("hello"));
    }

    #[test]
    fn responses_stream_event_minimal_unknown_kind_deserializes() {
        // Forward compat: an unknown event still parses; sse.rs's
        // default arm logs at debug + continues.
        let raw = json!({"type": "response.future_event"});
        let ev: ResponsesStreamEvent = serde_json::from_value(raw).unwrap();
        assert_eq!(ev.kind, "response.future_event");
        assert!(ev.output_index.is_none());
    }
}
