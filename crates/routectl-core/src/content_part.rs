//! Typed content blocks for `MessageContent::Parts`.
//!
//! The hub stores message content blocks in a typed form so the Anthropic
//! ingress and Anthropic / Bedrock-Invoke egresses can preserve every
//! Anthropic-specific field (cache_control, signature, document source,
//! tool blocks) without losing information. Unknown block types fall to
//! `ContentPart::Other`, which carries the original `type` discriminant
//! and arbitrary fields verbatim. Forward-compatibility is not aspirational:
//! a new Anthropic block type ships through routectl with zero code edits
//! on the all-Anthropic path.
//!
//! Layout:
//! - `Known(KnownContentPart)` -- typed Anthropic and OpenAI block shapes.
//! - `Other { type, cache_control, extras }` -- catchall with named
//!   `cache_control` so cache breakpoints inside future block types still
//!   show up to the validator.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::cache_control::CacheControl;

/// One block inside a message's `content: [...]` array. See module docs.
///
/// Deserialized in one pass (see `content_part_de`): a block whose `type`
/// names a known shape and whose typed members are well-formed becomes
/// `Known`, with every other member in that variant's `extras`; any other
/// object with a string `type` becomes `Other`.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum ContentPart {
    /// A block type the hub introspects; see [`KnownContentPart`].
    Known(KnownContentPart),
    /// Forward-compat catchall. Captures the original `type` discriminant,
    /// any `cache_control` marker, and all other fields verbatim. The
    /// Anthropic egress re-emits this verbatim; the Bedrock Converse
    /// egress re-wraps it as the AWS single-key union (`{type: {extras}}`)
    /// and passes it through, so an unmodeled block preserved on a prior
    /// response turn replays losslessly. The openai-compat and Responses
    /// egresses forward it only when the request was written in their own
    /// dialect (openai-compat also for a library caller), and otherwise
    /// drop and count it; the Gemini egress always drops and counts it.
    ///
    /// `extras` contract: when the Other originated from a Converse
    /// response deserialization, `extras` is the inner fields of the
    /// single-key union object. For Others created by other ingress
    /// dialects the structure is dialect-dependent (typically the block's
    /// flattened top-level fields minus `type`); the Converse egress
    /// re-wrap is a best-effort union whose correctness for
    /// non-Converse-provenance blocks is not guaranteed.
    Other {
        /// Original wire `type` discriminant.
        #[serde(rename = "type")]
        type_tag: String,
        /// Cache breakpoint marker, surfaced so future block types still
        /// reach the validator.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// All remaining fields, preserved verbatim.
        #[serde(flatten)]
        extras: Map<String, Value>,
    },
}

/// Typed content blocks the hub knows how to introspect. The Anthropic
/// names (`text`, `image`, `document`, `tool_use`, `tool_result`,
/// `thinking`, `redacted_thinking`) are the canonical wire form. The
/// OpenAI-specific `image_url` block is also a known shape because
/// existing OpenAI clients rely on it.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KnownContentPart {
    /// Plain text block. The most common content shape; carried by
    /// every wire dialect routectl translates.
    Text {
        /// The text payload.
        text: String,
        /// Optional citation metadata carried alongside the text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        citations: Option<Value>,
        /// Optional cache breakpoint marker on this block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// Anthropic-shape image block. `source` is `{type: "base64",
    /// media_type, data}` or `{type: "url", url}` depending on Anthropic
    /// API version.
    Image {
        /// Image payload (`base64` or `url` source object).
        source: Value,
        /// Optional cache breakpoint marker on this block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// OpenAI-shape image block (`{type: "image_url", image_url: {url,
    /// detail}}`). Kept distinct from `Image` so each ingress emits its
    /// native shape and round-tripping is byte-stable. An image named by an
    /// uploaded file's id holds `file_id` in place of `url`; read it through
    /// [`image_file_id`].
    ImageUrl {
        /// Nested `image_url` object, preserved verbatim.
        image_url: Value,
        /// Optional cache breakpoint marker on this block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// OpenAI-shape file block (`{type: "file", file: {filename,
    /// file_data}}` for a base64 upload, or `{type: "file", file:
    /// {file_id}}` for a previously-uploaded reference). Kept distinct
    /// from `Document` so the OpenAI-compat egress round-trips it
    /// byte-stable in its native shape; the Anthropic / Bedrock egresses
    /// translate the base64 `file_data` form into an Anthropic document
    /// block. `file` carries the raw nested object verbatim, mirroring
    /// how `ImageUrl` carries `image_url`.
    File {
        /// Nested `file` object, preserved verbatim.
        file: Value,
        /// Optional cache breakpoint marker on this block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// Anthropic-shape document block. `source` is the document payload
    /// (base64 / url / text); `title` and `citations` carry retrieval
    /// metadata for the model. OpenAI-shape inputs do not have an
    /// equivalent and lift `title` / `citations` only on Anthropic
    /// egresses.
    Document {
        /// Document payload (`base64` / `url` / `text` source object).
        source: Value,
        /// Optional document title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// Optional citation metadata.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        citations: Option<Value>,
        /// Optional cache breakpoint marker on this block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// Tool-call request block emitted by an assistant turn. `id`
    /// matches the corresponding `ToolResult.tool_use_id` on the
    /// follow-up user turn. `input` is the JSON-encoded args object the
    /// model decided to pass to the tool.
    ToolUse {
        /// Correlation id echoed by the matching tool result.
        id: String,
        /// Tool name the model chose to call.
        name: String,
        /// JSON-encoded arguments the model passed to the tool.
        input: Value,
        /// Optional cache breakpoint marker on this block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// Tool-call response block emitted by a user turn carrying the
    /// tool's output back to the model. `tool_use_id` matches the
    /// corresponding `ToolUse.id` from the prior assistant turn.
    /// `is_error` flags structured tool errors so the model can
    /// disambiguate from successful results.
    ToolResult {
        /// Correlation id matching the originating `ToolUse.id`.
        tool_use_id: String,
        /// Tool output returned to the model.
        content: Value,
        /// Whether the tool returned a structured error.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
        /// Optional cache breakpoint marker on this block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// Extended thinking block. `signature` is mandatory for multi-turn
    /// tool-use continuity on Anthropic and is preserved verbatim.
    Thinking {
        /// The model's reasoning text.
        thinking: String,
        /// Opaque signature required for multi-turn tool-use continuity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
    /// Redacted-by-Anthropic thinking block. The `data` field is an
    /// opaque encrypted payload AWS / Anthropic substituted for content
    /// their safety system flagged. Preserve verbatim on round-trip;
    /// never log the contents.
    RedactedThinking {
        /// Opaque encrypted payload; preserve verbatim, never log.
        data: String,
        /// Unmodeled wire members of this block, filled by the `ContentPart`
        /// deserializer for a same-dialect egress to re-emit. Never written
        /// by canonical serialization.
        #[serde(skip)]
        extras: Map<String, Value>,
    },
}

/// The file id an `image_url` object names its image by: a string `file_id`
/// with no string `url`. An object holding both is an image by url.
pub fn image_file_id(image_url: &Value) -> Option<&str> {
    if image_url.get("url").is_some_and(Value::is_string) {
        return None;
    }
    image_url.get("file_id").and_then(Value::as_str)
}

/// Whether `tag` is the wire `type` of a [`KnownContentPart`] shape. A
/// block with any other tag deserializes as [`ContentPart::Other`]; a block
/// with a known tag can still land there when its typed members are
/// malformed.
pub fn is_known_part_tag(tag: &str) -> bool {
    crate::content_part_de::SHAPES
        .iter()
        .any(|(known, _)| *known == tag)
}

impl ContentPart {
    /// `cache_control` if the block carries one. Used by the validator and
    /// by egresses that need to count breakpoints.
    pub const fn cache_control(&self) -> Option<&CacheControl> {
        match self {
            Self::Known(k) => k.cache_control(),
            Self::Other { cache_control, .. } => cache_control.as_ref(),
        }
    }

    /// Wire-shape `type` discriminant (e.g. `"text"`, `"image"`,
    /// `"server_tool_use"` for an Other variant).
    pub fn type_tag(&self) -> &str {
        match self {
            Self::Known(k) => k.type_tag(),
            Self::Other { type_tag, .. } => type_tag,
        }
    }
}

impl KnownContentPart {
    /// `cache_control` if the block carries one; `None` for `Thinking`
    /// and `RedactedThinking`, which cannot bear a marker.
    pub const fn cache_control(&self) -> Option<&CacheControl> {
        match self {
            Self::Text { cache_control, .. }
            | Self::Image { cache_control, .. }
            | Self::ImageUrl { cache_control, .. }
            | Self::File { cache_control, .. }
            | Self::Document { cache_control, .. }
            | Self::ToolUse { cache_control, .. }
            | Self::ToolResult { cache_control, .. } => cache_control.as_ref(),
            Self::Thinking { .. } | Self::RedactedThinking { .. } => None,
        }
    }

    /// Wire-shape `type` discriminant for this block.
    pub const fn type_tag(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::Image { .. } => "image",
            Self::ImageUrl { .. } => "image_url",
            Self::File { .. } => "file",
            Self::Document { .. } => "document",
            Self::ToolUse { .. } => "tool_use",
            Self::ToolResult { .. } => "tool_result",
            Self::Thinking { .. } => "thinking",
            Self::RedactedThinking { .. } => "redacted_thinking",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_block_round_trips_with_cache_control() {
        let v = json!({
            "type": "text",
            "text": "hello",
            "cache_control": {"type": "ephemeral", "ttl": "5m"}
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(
            &part,
            ContentPart::Known(KnownContentPart::Text { text, .. }) if text == "hello"
        ));
        assert_eq!(part.cache_control().unwrap().effective_ttl(), "5m");
        let back = serde_json::to_value(&part).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn anthropic_image_block_round_trips() {
        let v = json!({
            "type": "image",
            "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"},
            "cache_control": {"type": "ephemeral"}
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(
            &part,
            ContentPart::Known(KnownContentPart::Image { .. })
        ));
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn openai_image_url_block_round_trips() {
        let v = json!({
            "type": "image_url",
            "image_url": {"url": "https://example.com/x.png"}
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(
            &part,
            ContentPart::Known(KnownContentPart::ImageUrl { .. })
        ));
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn openai_file_block_deserializes_to_known_file() {
        let v = json!({
            "type": "file",
            "file": {
                "filename": "draft.pdf",
                "file_data": "data:application/pdf;base64,JVBERi0xLjQ="
            }
        });
        let part: ContentPart = serde_json::from_value(v).unwrap();
        match &part {
            ContentPart::Known(KnownContentPart::File { file, .. }) => {
                assert_eq!(file["filename"], "draft.pdf");
                assert_eq!(
                    file["file_data"],
                    "data:application/pdf;base64,JVBERi0xLjQ="
                );
            }
            other => panic!("expected File, got {other:?}"),
        }
    }

    #[test]
    fn openai_file_block_round_trips_byte_stable() {
        let v = json!({
            "type": "file",
            "file": {
                "filename": "draft.pdf",
                "file_data": "data:application/pdf;base64,JVBERi0xLjQ="
            }
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn an_image_is_named_by_file_id_only_without_a_string_url() {
        let rows = [
            ("id alone", json!({"file_id": "f"}), Some("f")),
            (
                "id beside detail",
                json!({"file_id": "f", "detail": "low"}),
                Some("f"),
            ),
            (
                "id beside a null url",
                json!({"file_id": "f", "url": null}),
                Some("f"),
            ),
            (
                "id beside a url",
                json!({"file_id": "f", "url": "https://e/a.png"}),
                None,
            ),
            (
                "id beside an empty url",
                json!({"file_id": "f", "url": ""}),
                None,
            ),
            ("url alone", json!({"url": "https://e/a.png"}), None),
            ("non-string id", json!({"file_id": 7}), None),
            ("not an object", json!("https://e/a.png"), None),
        ];
        for (row, image_url, expected) in rows {
            assert_eq!(image_file_id(&image_url), expected, "{row}");
        }
    }

    #[test]
    fn openai_file_id_only_block_round_trips() {
        let v = json!({
            "type": "file",
            "file": {"file_id": "file-abc"}
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(
            &part,
            ContentPart::Known(KnownContentPart::File { .. })
        ));
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn file_block_type_tag_is_file() {
        let part = ContentPart::Known(KnownContentPart::File {
            file: json!({"file_id": "file-abc"}),
            cache_control: None,
            extras: Map::new(),
        });
        assert_eq!(part.type_tag(), "file");
    }

    #[test]
    fn file_block_honors_cache_control() {
        let v = json!({
            "type": "file",
            "file": {"file_id": "file-abc"},
            "cache_control": {"type": "ephemeral", "ttl": "1h"}
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(part.cache_control().unwrap().effective_ttl(), "1h");
        // cache_control rides at the block level, not inside `file`, so
        // the round-trip is byte-stable.
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn thinking_block_preserves_signature() {
        let v = json!({
            "type": "thinking",
            "thinking": "step by step",
            "signature": "sha256:abc"
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        match &part {
            ContentPart::Known(KnownContentPart::Thinking {
                thinking,
                signature,
                extras: _,
            }) => {
                assert_eq!(thinking, "step by step");
                assert_eq!(signature.as_deref(), Some("sha256:abc"));
            }
            _ => panic!("expected Thinking, got {part:?}"),
        }
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn tool_use_block_preserves_input() {
        let v = json!({
            "type": "tool_use",
            "id": "toolu_01",
            "name": "calculator",
            "input": {"a": 1, "b": 2}
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        assert!(matches!(
            &part,
            ContentPart::Known(KnownContentPart::ToolUse { .. })
        ));
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn unknown_block_type_falls_to_other() {
        let v = json!({
            "type": "server_tool_use",
            "id": "srvtu_01",
            "name": "web_search",
            "input": {"query": "rust"},
            "cache_control": {"type": "ephemeral", "ttl": "1h"}
        });
        let part: ContentPart = serde_json::from_value(v.clone()).unwrap();
        match &part {
            ContentPart::Other {
                type_tag,
                cache_control,
                extras,
            } => {
                assert_eq!(type_tag, "server_tool_use");
                assert_eq!(cache_control.as_ref().unwrap().effective_ttl(), "1h");
                assert_eq!(extras["id"], "srvtu_01");
                assert_eq!(extras["name"], "web_search");
            }
            other => panic!("expected Other, got {other:?}"),
        }
        // Round-trip preserves the original JSON.
        assert_eq!(serde_json::to_value(&part).unwrap(), v);
    }

    #[test]
    fn is_known_part_tag_accepts_exactly_the_typed_shapes() {
        let rows = [
            ("text", true),
            ("image", true),
            ("image_url", true),
            ("file", true),
            ("document", true),
            ("tool_use", true),
            ("tool_result", true),
            ("thinking", true),
            ("redacted_thinking", true),
            ("tool_addition", false),
            ("input_audio", false),
            ("Text", false),
            ("", false),
        ];
        for (tag, expected) in rows {
            assert_eq!(is_known_part_tag(tag), expected, "tag {tag:?}");
        }
    }

    #[test]
    fn cache_control_is_accessible_through_either_variant() {
        let known = ContentPart::Known(KnownContentPart::Text {
            text: "hi".into(),
            citations: None,
            cache_control: Some(CacheControl::ephemeral_5m()),
            extras: Map::new(),
        });
        assert!(known.cache_control().is_some());
        let other = ContentPart::Other {
            type_tag: "future_block".into(),
            cache_control: Some(CacheControl::ephemeral_1h()),
            extras: Map::new(),
        };
        assert_eq!(other.cache_control().unwrap().effective_ttl(), "1h");
    }
}
