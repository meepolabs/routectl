//! OpenAI Responses API wire types.
//!
//! Serialize-only structs for the request body sent to either:
//!
//!   - `https://chatgpt.com/backend-api/codex/responses`
//!     (ChatGPT subscription, `AuthKind::ChatgptOauth`)
//!   - `https://api.openai.com/v1/responses`
//!     (standard API key, `AuthKind::ApiKey`)
//!
//! Response-side types live in `response_types.rs`; this file
//! covers only the egress request shape; the response side completes the
//! translation pipeline.
//!
//! The wire contract is the JSON these structs serialize for those two
//! endpoints; the request and input-item tests in this module's siblings
//! (`request_tests.rs`, `request_content_tests.rs`) pin the emitted shapes.

use serde::Serialize;
use serde_json::{Map, Value};

// ---------------------------------------------------------------------------
// Top-level request body
// ---------------------------------------------------------------------------

/// Top-level OpenAI Responses request body.
///
/// Field order matches codex's `ResponsesApiRequest` for byte-stable
/// diffs when wiring up the live smoke test. Optionals skip when None
/// so the emitted JSON omits absent fields rather than rendering null.
#[derive(Debug, Serialize)]
pub struct ResponsesRequest {
    pub(crate) model: String,

    // Always serialized, even when empty. The chatgpt-oauth backend returns
    // {"detail":"Instructions are required"} (400) when the field is absent
    // entirely; an empty string "" is accepted and treated as "no system
    // prompt" by the server.
    pub(crate) instructions: String,

    pub(crate) input: Vec<ResponseInput>,

    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<ResponsesTool>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_choice: Option<Value>,

    /// A boolean, unless the operator's `payload_extras` hold another value.
    pub(crate) parallel_tool_calls: Value,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning: Option<ResponsesReasoning>,

    /// Whether the server should persist the response. Always `false`, on
    /// every auth surface.
    pub(crate) store: bool,

    pub(crate) stream: bool,

    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) include: Vec<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) service_tier: Option<String>,

    /// The client's or operator's key when either set one, else the hex
    /// SHA-256 of the inbound session key (see `extras.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prompt_cache_key: Option<String>,

    /// Taken from `provider_extras`, only for a request the Responses
    /// ingress produced and only as the auth surface admits it: verbatim, or
    /// on Bedrock Mantle rebuilt from a captured literal; the gate lives in
    /// `extras.rs`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prompt_cache_options: Option<Value>,

    /// Admitted under the same gate as `prompt_cache_options`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prompt_cache_retention: Option<Value>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<TextControls>,

    /// Operator-supplied cost-attribution / request-tagging metadata.
    /// Forwarded verbatim from `provider_extras["client_metadata"]`, except
    /// on Bedrock Mantle, which gets only the operator's own value.
    /// Accepts any JSON shape so the egress does not force a
    /// string-string constraint that upstream may not require.
    ///
    /// On the `ChatgptOauth` lane the resolved installation id is also
    /// stamped in here under `x-codex-installation-id` (codex carries it
    /// in the body on the streaming call, not as a header); the resolved
    /// id wins over any request-carried value for that key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) client_metadata: Option<serde_json::Value>,

    /// Caller-supplied output ceiling, forwarded from canonical
    /// `max_tokens`. Never synthesized: `None` stays absent on the wire so
    /// the upstream applies its own default (the Anthropic-shape
    /// `routectl_internal.max_output_tokens` baseline does not apply here).
    /// Excluded on the `ChatgptOauth` (codex) lane: codex's request contract
    /// has no such field and the chatgpt.com backend rejects the drift; the
    /// gate lives in `request.rs::translate`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_output_tokens: Option<u32>,

    /// Top-level members forwarded as the request carried them, on the
    /// surfaces that take members outside the allowlist; the gate lives in
    /// `extras.rs`. Never holds a name a field above serializes.
    #[serde(flatten)]
    pub(crate) carried: Map<String, Value>,
}

/// Every top-level member name [`ResponsesRequest`] serializes from a typed
/// field. A carried top-level member never takes one of these names.
pub const RESPONSES_REQUEST_MEMBERS: &[&str] = &[
    "model",
    "instructions",
    "input",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "reasoning",
    "store",
    "stream",
    "include",
    "service_tier",
    "prompt_cache_key",
    "prompt_cache_options",
    "prompt_cache_retention",
    "text",
    "client_metadata",
    "max_output_tokens",
];

// ---------------------------------------------------------------------------
// Input items
// ---------------------------------------------------------------------------

/// One entry in the `input` array. Either a modeled [`ResponseInputItem`]
/// (built from the canonical `messages[]`) or a `Passthrough` raw value:
/// a Responses item kind this hub does not model, captured verbatim by
/// the Responses ingress and replayed here unchanged so a codex
/// multi-turn conversation round-trips its native item kinds. Untagged so
/// a modeled item serializes exactly as its own tagged shape (byte-stable
/// with existing snapshots) and a passthrough serializes as its raw JSON.
/// Mirrors the `ResponsesTool::Other` forward-compat catchall.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ResponseInput {
    /// A modeled input item translated from the canonical request.
    Item(ResponseInputItem),
    /// An unmodeled Responses `input[]` item, forwarded verbatim.
    Passthrough(Value),
}

/// One entry in the `input` array. Tagged-union shape: every variant
/// emits a top-level `type` discriminant. Maps to the codex
/// `ResponseItem` typescript union.
///
/// Reasoning replay: a `Reasoning` item either carries a non-empty
/// `encrypted_content` (and may name its upstream id), or carries only a
/// summary with neither an id nor a signature on the wire. An item naming
/// an id it cannot replay is rejected upstream as "item not found".
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseInputItem {
    Message {
        role: String,
        content: Vec<ResponsesContentItem>,
        /// Members the client sent on the item that this hub does not
        /// model; see [`CarriedMembers`].
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    Reasoning {
        /// Upstream-stable item id (e.g. "rs_1"). Skipped when None so
        /// fresh client-side Thinking blocks (no upstream provenance)
        /// don't ship a synthetic id. When the canonical envelope
        /// preserves the upstream id via `reasoning_details[].id`, the
        /// replay path forwards it verbatim so server-side dedup works.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        summary: Vec<ReasoningSummaryItem>,
        /// Optional inner content array (reasoning_text /
        /// reasoning_encrypted entries). Skipped when empty so the
        /// fresh-Thinking-block path produces minimal JSON.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        content: Vec<ReasoningContentItem>,
        /// Echo-back signature for multi-turn reasoning replay. Empty
        /// means "no signature" and is omitted from the wire: a
        /// summary-only item is accepted without the key, and an empty
        /// string carries nothing the key's absence does not.
        #[serde(skip_serializing_if = "String::is_empty")]
        encrypted_content: String,
        /// Members the client sent on the item that this hub does not
        /// model; see [`CarriedMembers`].
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
        /// The namespace the client declared the called tool in. Absent
        /// for a flat tool: the upstream resolves a call with no namespace
        /// against the default one.
        #[serde(skip_serializing_if = "Option::is_none")]
        namespace: Option<String>,
        /// Members the client sent on the item that this hub does not
        /// model; see [`CarriedMembers`].
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    FunctionCallOutput {
        call_id: String,
        output: FunctionCallOutputBody,
        /// Members the client sent on the item that this hub does not
        /// model; see [`CarriedMembers`].
        #[serde(flatten)]
        carried: CarriedMembers,
    },
}

/// Members of a client item or content block that this hub does not model,
/// emitted beside the typed members of the wire node built from it. Built
/// only through [`CarriedMembers::new`], which leaves out every name the
/// wire node itself writes, present or not, so a carried member never
/// replaces or recreates a typed one.
#[derive(Debug, Default, Serialize)]
#[serde(transparent)]
pub struct CarriedMembers(Map<String, Value>);

impl CarriedMembers {
    /// The members of `carried` whose names are not in `wire_keys`.
    pub fn new<'a>(
        carried: impl Iterator<Item = (&'a String, &'a Value)>,
        wire_keys: &[&str],
    ) -> Self {
        Self(
            carried
                .filter(|(key, _)| !wire_keys.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        )
    }

    /// The names of the carried members.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }
}

/// Member names a `message` input item writes.
pub const MESSAGE_ITEM_KEYS: &[&str] = &["type", "role", "content"];
/// Member names a `reasoning` input item writes.
pub const REASONING_ITEM_KEYS: &[&str] = &["type", "id", "summary", "content", "encrypted_content"];
/// Member names a `function_call` input item writes.
pub const FUNCTION_CALL_ITEM_KEYS: &[&str] = &["type", "call_id", "name", "arguments", "namespace"];
/// Member names a `function_call_output` input item writes.
pub const FUNCTION_CALL_OUTPUT_ITEM_KEYS: &[&str] = &["type", "call_id", "output"];
/// Member names an `input_text` block writes.
pub const INPUT_TEXT_KEYS: &[&str] = &["type", "text", "prompt_cache_breakpoint"];
/// Member names an `output_text` block writes.
pub const OUTPUT_TEXT_KEYS: &[&str] = &["type", "text"];
/// Member names an `input_text` item of a tool output writes.
pub const TOOL_OUTPUT_TEXT_KEYS: &[&str] = &["type", "text"];
/// Member names an `input_image` block that names its image by url writes.
pub const INPUT_IMAGE_KEYS: &[&str] = &["type", "image_url", "detail"];
/// Member names an `input_image` block that names its image by file id writes.
pub const INPUT_IMAGE_FILE_KEYS: &[&str] = &["type", "file_id", "detail"];
/// Member names a function tool declaration writes: exactly the members
/// the Responses ingress reads into a canonical function tool.
pub const FUNCTION_TOOL_KEYS: &[&str] = &routectl_core::tool_def::RESPONSES_FUNCTION_MEMBERS;

/// How an `input_image` names its image, as the one member it writes.
#[derive(Debug, Serialize)]
pub enum ImageRef {
    #[serde(rename = "image_url")]
    Url(String),
    #[serde(rename = "file_id")]
    FileId(String),
}

impl ImageRef {
    /// Member names the `input_image` holding this reference writes.
    pub const fn block_keys(&self) -> &'static [&'static str] {
        match self {
            Self::Url(_) => INPUT_IMAGE_KEYS,
            Self::FileId(_) => INPUT_IMAGE_FILE_KEYS,
        }
    }
}

/// The `output` field of a `function_call_output` item. When all tool
/// result parts are plain text the body collapses to a flat string
/// (codex parity). When any part is non-text (e.g. an image returned by
/// a visual tool, or a file) the body becomes an array of typed content
/// items.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum FunctionCallOutputBody {
    /// All parts were plain text; concatenated with newlines (most
    /// common case; avoids wrapping overhead for simple tool results).
    Text(String),
    /// At least one part is non-text; every representable part is a
    /// typed item so the server can handle the mixed payload.
    Items(Vec<FunctionCallOutputContentItem>),
}

/// One item inside a `FunctionCallOutputBody::Items` array. Kept separate
/// from [`ResponsesContentItem`]: the two positions admit different item
/// kinds, and one enum would make every producer track which is legal where.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)] // wire shape: every tool-output item type is an `input_*`
pub enum FunctionCallOutputContentItem {
    InputText {
        text: String,
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    InputImage {
        #[serde(flatten)]
        image: ImageRef,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// File returned by a tool. Same carrier fields as the user-turn
    /// [`ResponsesContentItem::InputFile`]; absent fields are omitted.
    InputFile {
        #[serde(skip_serializing_if = "Option::is_none")]
        file_data: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
    },
}

/// One block inside `Message.content`. Discriminated by `type`:
/// `input_text` for user / system content, `output_text` for assistant
/// content, `input_image` for user image parts (base64 data URL or
/// external URL in the `image_url` field, or an uploaded file's id in the
/// `file_id` field, each forwarded verbatim).
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponsesContentItem {
    InputText {
        text: String,
        /// The client's per-block cache breakpoint, put back by the
        /// breakpoint placement; absent on every other block.
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt_cache_breakpoint: Option<Value>,
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    OutputText {
        text: String,
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    /// Image block on a user message. `image` writes `image_url`, either a
    /// `data:<media_type>;base64,<data>` URI (for base64 sources) or an
    /// https URL (for url sources), or `file_id`. `detail` is forwarded
    /// verbatim when present; "auto" is the Responses API default and is
    /// omitted rather than serialized to keep the wire shape minimal.
    InputImage {
        #[serde(flatten)]
        image: ImageRef,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    /// File block on a user message. Carries inline base64 (`file_data`
    /// as a `data:<mime>;base64,<...>` URI), a reference to a
    /// previously-uploaded file (`file_id`), or a fetchable `file_url`,
    /// plus an optional `filename`. All payload fields are optional except
    /// the `type` tag; absent fields are omitted so the wire shape stays
    /// minimal.
    InputFile {
        #[serde(skip_serializing_if = "Option::is_none")]
        file_data: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
    },
    /// A content block this hub does not model, forwarded as the client
    /// sent it: the object carries its own `type`. Only a request that
    /// arrived in the Responses dialect, bound for a lane other than
    /// Bedrock Mantle, produces one.
    #[serde(untagged)]
    Verbatim(Map<String, Value>),
}

/// One summary block on a `Reasoning` input item. Mirrors the codex
/// reasoning replay shape: an array of `{type: "summary_text", text}`
/// entries. Empty `text` is permitted for replay purposes.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReasoningSummaryItem {
    SummaryText { text: String },
}

/// One content block on a `Reasoning` input item (the inner `content`
/// array, sibling to `summary`). Codex's `ReasoningItemContent` carries
/// both `reasoning_text` and the plain `text` alias; the egress emits
/// `reasoning_text` for byte-stable replay since that's the spelling
/// codex itself sends and a few model variants strict-match on it.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReasoningContentItem {
    ReasoningText { text: String },
    ReasoningEncrypted { encrypted_content: String },
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// One entry inside `tools`. `Function` carries the canonical custom
/// tool shape; `Other` is the forward-compat catchall for
/// `ToolDef::Other` values that the egress passes through verbatim
/// (Anthropic builtins / future shapes).
///
/// Wire shape: the chatgpt-oauth backend rejects the chat-completions
/// nested shape `{type,function:{name,...}}` with:
///   `"Missing required parameter: 'tools[0].name'"`
/// and requires the flat Responses shape:
///   {type:"function", name:"X", description:"...", parameters:{}}
/// Smoke-confirmed 2026-05-12.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ResponsesTool {
    /// Flat Responses-shape function tool. All fields are top-level
    /// (no nested `function` object). The chat-completions nested shape
    /// (`{type,function:{name,...}}`) 400s on the codex backend.
    Function {
        #[serde(rename = "type")]
        kind: ResponsesFunctionTag,
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        parameters: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        strict: Option<bool>,
        /// Members the client declared on the tool that this hub does not
        /// model; see [`CarriedMembers`].
        #[serde(flatten)]
        carried: CarriedMembers,
    },
    Other(Value),
}

/// The single accepted discriminant on `ResponsesTool::Function`. Kept
/// as a one-variant enum (rather than a hardcoded string) so a future
/// rename surfaces as a compile error.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponsesFunctionTag {
    Function,
}

// ---------------------------------------------------------------------------
// Reasoning + text controls
// ---------------------------------------------------------------------------

/// Reasoning controls on the Responses API. `effort` is the canonical
/// knob; `summary` defaults to `"auto"` (so the server emits summary
/// deltas) unless the caller supplied one. `extra` carries the remaining
/// Responses-dialect sub-keys (`context`, `mode`, any future field) that
/// the Responses ingress stashed in `provider_extras["reasoning"]`; they
/// have no canonical `ReasoningConfig` home and are flattened back onto
/// the wire object here. Empty when the caller supplied none.
#[derive(Debug, Serialize)]
pub struct ResponsesReasoning {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) summary: Option<String>,
    #[serde(flatten)]
    pub(crate) extra: Map<String, Value>,
}

/// Free-form passthrough for the `text` field on the Responses API.
/// codex models this as `TextControls { verbosity, format }` but the
/// canonical hub stores it as a raw `Value` inside `provider_extras`,
/// so we expose the same shape and forward operator-supplied content
/// verbatim.
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct TextControls {
    pub(crate) inner: Value,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn message_input_item_emits_type_message() {
        // Arrange
        let item = ResponseInputItem::Message {
            role: "user".to_string(),
            content: vec![ResponsesContentItem::InputText {
                text: "hi".to_string(),
                prompt_cache_breakpoint: None,
                carried: CarriedMembers::default(),
            }],
            carried: CarriedMembers::default(),
        };

        // Act
        let v = serde_json::to_value(&item).unwrap();

        // Assert
        assert_eq!(
            v,
            json!({
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "hi"}]
            })
        );
    }

    #[test]
    fn reasoning_input_item_emits_summary_and_encrypted_content() {
        // Arrange
        let item = ResponseInputItem::Reasoning {
            id: None,
            summary: vec![ReasoningSummaryItem::SummaryText {
                text: "step one".to_string(),
            }],
            content: Vec::new(),
            encrypted_content: "sig-abc".to_string(),
            carried: CarriedMembers::default(),
        };

        // Act
        let v = serde_json::to_value(&item).unwrap();

        // Assert: id + content omitted because skip_serializing_if.
        assert_eq!(
            v,
            json!({
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "step one"}],
                "encrypted_content": "sig-abc"
            })
        );
    }

    #[test]
    fn reasoning_input_item_with_id_and_content_serializes_full_shape() {
        // Arrange
        let item = ResponseInputItem::Reasoning {
            id: Some("rs_1".to_string()),
            summary: vec![ReasoningSummaryItem::SummaryText {
                text: "consider".to_string(),
            }],
            content: vec![ReasoningContentItem::ReasoningText {
                text: "detail".to_string(),
            }],
            encrypted_content: "SIG".to_string(),
            carried: CarriedMembers::default(),
        };

        // Act
        let v = serde_json::to_value(&item).unwrap();

        // Assert
        assert_eq!(
            v,
            json!({
                "type": "reasoning",
                "id": "rs_1",
                "summary": [{"type": "summary_text", "text": "consider"}],
                "content": [{"type": "reasoning_text", "text": "detail"}],
                "encrypted_content": "SIG"
            })
        );
    }

    #[test]
    fn function_call_input_item_emits_call_id_and_arguments() {
        // Arrange
        let item = ResponseInputItem::FunctionCall {
            call_id: "call_1".into(),
            name: "calc".into(),
            arguments: "{\"a\":1}".into(),
            namespace: None,
            carried: CarriedMembers::default(),
        };

        // Act
        let v = serde_json::to_value(&item).unwrap();

        // Assert
        assert_eq!(
            v,
            json!({
                "type": "function_call",
                "call_id": "call_1",
                "name": "calc",
                "arguments": "{\"a\":1}"
            })
        );
    }

    #[test]
    fn function_call_output_item_text_body_emits_flat_string() {
        // Arrange
        let item = ResponseInputItem::FunctionCallOutput {
            call_id: "call_1".into(),
            output: FunctionCallOutputBody::Text("42".into()),
            carried: CarriedMembers::default(),
        };

        // Act
        let v = serde_json::to_value(&item).unwrap();

        // Assert: output is a plain string when all parts are text.
        assert_eq!(
            v,
            json!({
                "type": "function_call_output",
                "call_id": "call_1",
                "output": "42"
            })
        );
    }

    #[test]
    fn function_call_output_item_items_body_emits_array() {
        // Arrange
        let item = ResponseInputItem::FunctionCallOutput {
            call_id: "call_2".into(),
            output: FunctionCallOutputBody::Items(vec![
                FunctionCallOutputContentItem::InputText {
                    text: "caption".into(),
                    carried: CarriedMembers::default(),
                },
                FunctionCallOutputContentItem::InputImage {
                    image: ImageRef::Url("data:image/png;base64,AAAA".into()),
                    detail: None,
                },
            ]),
            carried: CarriedMembers::default(),
        };

        // Act
        let v = serde_json::to_value(&item).unwrap();

        // Assert: output is an array of typed items.
        assert_eq!(
            v,
            json!({
                "type": "function_call_output",
                "call_id": "call_2",
                "output": [
                    {"type": "input_text", "text": "caption"},
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
                ]
            })
        );
    }

    #[test]
    fn responses_tool_function_serializes_flat_shape() {
        // Arrange -- flat Responses shape (NOT the nested chat-completions shape).
        // The chatgpt-oauth backend 400s with "Missing required parameter:
        // 'tools[0].name'" on the nested {"type":"function","function":{...}}
        // shape; the flat shape is accepted (smoke 2026-05-12).
        let tool = ResponsesTool::Function {
            kind: ResponsesFunctionTag::Function,
            name: "calc".into(),
            description: Some("do math".into()),
            parameters: json!({"type": "object"}),
            strict: Some(true),
            carried: CarriedMembers::default(),
        };

        // Act
        let v = serde_json::to_value(&tool).unwrap();

        // Assert: flat shape -- name/description/parameters/strict are
        // top-level fields, NOT nested under a "function" key.
        assert_eq!(
            v,
            json!({
                "type": "function",
                "name": "calc",
                "description": "do math",
                "parameters": {"type": "object"},
                "strict": true
            })
        );
    }

    #[test]
    fn reasoning_controls_skip_none_fields() {
        // Arrange
        let r = ResponsesReasoning {
            effort: Some("high".into()),
            summary: None,
            extra: Map::new(),
        };

        // Act
        let v = serde_json::to_value(&r).unwrap();

        // Assert
        assert_eq!(v, json!({"effort": "high"}));
    }

    #[test]
    fn reasoning_controls_flatten_context_and_mode() {
        // Arrange -- context/mode carried through provider_extras land as
        // siblings of effort/summary on the wire.
        let mut extra = Map::new();
        extra.insert("context".into(), json!("all_turns"));
        extra.insert("mode".into(), json!("pro"));
        let r = ResponsesReasoning {
            effort: Some("high".into()),
            summary: Some("concise".into()),
            extra,
        };

        // Act
        let v = serde_json::to_value(&r).unwrap();

        // Assert
        assert_eq!(
            v,
            json!({
                "effort": "high",
                "summary": "concise",
                "context": "all_turns",
                "mode": "pro"
            })
        );
    }

    /// The reserved top-level list names exactly the members a fully
    /// populated request serializes, so a field added later is reserved too.
    #[test]
    fn reserved_request_members_match_every_serialized_field() {
        // Arrange
        let request = ResponsesRequest {
            model: "m".into(),
            instructions: String::new(),
            input: Vec::new(),
            tools: vec![ResponsesTool::Other(json!({}))],
            tool_choice: Some(json!("auto")),
            parallel_tool_calls: Value::Bool(true),
            reasoning: Some(ResponsesReasoning {
                effort: None,
                summary: None,
                extra: Map::new(),
            }),
            store: false,
            stream: false,
            include: vec!["x".into()],
            service_tier: Some("flex".into()),
            prompt_cache_key: Some("k".into()),
            prompt_cache_options: Some(json!({})),
            prompt_cache_retention: Some(json!("24h")),
            text: Some(TextControls { inner: json!({}) }),
            client_metadata: Some(json!({})),
            max_output_tokens: Some(1),
            carried: Map::new(),
        };

        // Act
        let v = serde_json::to_value(&request).unwrap();

        // Assert
        let mut serialized: Vec<&str> = v
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        let mut reserved = RESPONSES_REQUEST_MEMBERS.to_vec();
        serialized.sort_unstable();
        reserved.sort_unstable();
        assert_eq!(serialized, reserved);
    }

    /// Each wire node's reserved list names exactly the members it writes.
    #[test]
    fn reserved_node_members_match_what_each_node_writes() {
        let rows: [(&str, Value, &[&str]); 10] = [
            (
                "function tool",
                serde_json::to_value(ResponsesTool::Function {
                    kind: ResponsesFunctionTag::Function,
                    name: "f".into(),
                    description: Some("d".into()),
                    parameters: json!({}),
                    strict: Some(true),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                FUNCTION_TOOL_KEYS,
            ),
            (
                "reasoning",
                serde_json::to_value(ResponseInputItem::Reasoning {
                    id: Some("rs".into()),
                    summary: Vec::new(),
                    content: vec![ReasoningContentItem::ReasoningText {
                        text: String::new(),
                    }],
                    encrypted_content: "s".into(),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                REASONING_ITEM_KEYS,
            ),
            (
                "function_call",
                serde_json::to_value(ResponseInputItem::FunctionCall {
                    call_id: "c".into(),
                    name: "f".into(),
                    arguments: String::new(),
                    namespace: Some("ns".into()),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                FUNCTION_CALL_ITEM_KEYS,
            ),
            (
                "message",
                serde_json::to_value(ResponseInputItem::Message {
                    role: "user".into(),
                    content: Vec::new(),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                MESSAGE_ITEM_KEYS,
            ),
            (
                "function_call_output",
                serde_json::to_value(ResponseInputItem::FunctionCallOutput {
                    call_id: "c".into(),
                    output: FunctionCallOutputBody::Text(String::new()),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                FUNCTION_CALL_OUTPUT_ITEM_KEYS,
            ),
            (
                "input_text",
                serde_json::to_value(ResponsesContentItem::InputText {
                    text: String::new(),
                    prompt_cache_breakpoint: Some(json!({})),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                INPUT_TEXT_KEYS,
            ),
            (
                "output_text",
                serde_json::to_value(ResponsesContentItem::OutputText {
                    text: String::new(),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                OUTPUT_TEXT_KEYS,
            ),
            (
                "tool output input_text",
                serde_json::to_value(FunctionCallOutputContentItem::InputText {
                    text: String::new(),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                TOOL_OUTPUT_TEXT_KEYS,
            ),
            (
                "input_image",
                serde_json::to_value(ResponsesContentItem::InputImage {
                    image: ImageRef::Url(String::new()),
                    detail: Some("low".into()),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                INPUT_IMAGE_KEYS,
            ),
            (
                "input_image by file id",
                serde_json::to_value(ResponsesContentItem::InputImage {
                    image: ImageRef::FileId(String::new()),
                    detail: Some("low".into()),
                    carried: CarriedMembers::default(),
                })
                .unwrap(),
                INPUT_IMAGE_FILE_KEYS,
            ),
        ];
        for (row, value, reserved) in rows {
            let mut written: Vec<&str> = value
                .as_object()
                .expect("object")
                .keys()
                .map(String::as_str)
                .collect();
            let mut reserved = reserved.to_vec();
            written.sort_unstable();
            reserved.sort_unstable();
            assert_eq!(written, reserved, "{row}");
        }
    }

    #[test]
    fn text_controls_passthrough_inner_value() {
        // Arrange
        let tc = TextControls {
            inner: json!({"verbosity": "high"}),
        };

        // Act
        let v = serde_json::to_value(&tc).unwrap();

        // Assert
        assert_eq!(v, json!({"verbosity": "high"}));
    }
}
