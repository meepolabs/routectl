//! Shared parse step for OpenAI-shape `Message.tool_calls` entries.
//!
//! The OpenAI Chat Completions ingress populates the canonical
//! `Message.tool_calls` field on an assistant turn rather than emitting
//! `KnownContentPart::ToolUse` content parts. Three egresses must re-emit
//! those calls so the following `tool_result` turn is not orphaned
//! upstream. The egresses emit different native shapes (Anthropic
//! `ContentBlock::ToolUse`, Bedrock Converse `toolUse`, Responses
//! `function_call`), so a single shared emit function returning one type
//! is impossible -- but the PARSE is identical across all of them and
//! lives here.
//!
//! OpenAI shape: `{id, type: "function", function: {name, arguments}}`
//! where `arguments` is a JSON-ENCODED STRING. This helper extracts the
//! id / name and parses `arguments` into a `serde_json::Value` for the
//! callers that need an object (Anthropic input, Converse input). The
//! Responses wire carries the same string form, so its egress takes the
//! string as sent instead.
//!
//! A freeform call (`{id, type: "custom", custom: {name, input}}`) has no
//! form in any of those shapes, so every egress but openai-compat refuses
//! the request that holds one through [`refuse_past_freeform_calls`].

use routectl_core::{Error, Message, RefusalReason, Result};
use serde_json::Value;
#[cfg(feature = "bedrock")]
use serde_json::json;

#[cfg(feature = "bedrock")]
use routectl_core::sanitize_for_log;

/// Refuse a request whose history holds a freeform tool call, for an egress
/// whose wire cannot carry its name and input. The detail reaches the client,
/// so it names the shape only.
pub fn refuse_past_freeform_calls(provider: &str, messages: &[Message]) -> Result<()> {
    let holds_one = messages
        .iter()
        .filter_map(|msg| msg.tool_calls.as_deref())
        .flatten()
        .any(is_freeform_call);
    if !holds_one {
        return Ok(());
    }
    Err(Error::LocalRefusal {
        provider: provider.to_string(),
        detail: "a past freeform tool call cannot be sent in this provider's format".to_string(),
        reason: RefusalReason::Unrepresentable,
    })
}

/// Whether `call` is a freeform call: typed `custom` or holding a `custom`
/// body, with no named function to send instead. One typed `custom` that
/// holds a body is freeform whatever stands beside it.
fn is_freeform_call(call: &Value) -> bool {
    let typed_custom = call.get("type").and_then(Value::as_str) == Some("custom");
    let has_body = call.get("custom").is_some_and(|body| !body.is_null());
    let names_a_function = call
        .pointer("/function/name")
        .and_then(Value::as_str)
        .is_some_and(|name| !name.is_empty());
    (typed_custom && has_body) || ((typed_custom || has_body) && !names_a_function)
}

/// One OpenAI-shape `tool_calls` entry, normalized for re-emission.
///
/// `arguments` is always a parsed JSON value (an object on the happy
/// path). When the source `arguments` string is not valid JSON it is
/// wrapped under `{"_arguments": "<raw>"}` so the upstream returns a
/// useful error instead of routectl silently shipping a malformed body --
/// mirrors the Anthropic-API egress fallback.
#[cfg(feature = "bedrock")]
pub struct NormalizedToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: Value,
}

/// Parse a slice of OpenAI-shape `tool_calls` entries into
/// `NormalizedToolCall`s. `index` is used only to synthesize a
/// deterministic, non-empty id when an entry omits one: both the Bedrock
/// Converse `toolUseId` and the Responses `call_id` must be non-empty or
/// the upstream rejects the body, so an empty id is replaced with
/// `call_<index>`. `provider` tags the WARN emitted when an entry's
/// `arguments` string is not valid JSON.
#[cfg(feature = "bedrock")]
pub fn normalize_tool_calls(provider: &str, tool_calls: &[Value]) -> Vec<NormalizedToolCall> {
    tool_calls
        .iter()
        .enumerate()
        .map(|(index, call)| normalize_one(provider, index, call))
        .collect()
}

/// One OpenAI-shape `tool_calls` entry for an egress whose wire carries
/// `arguments` as a string, as the Responses `function_call` item does.
#[cfg(feature = "openai-responses")]
pub struct StringArgumentsToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

/// The `normalize_tool_calls` ids and names, with each `arguments` kept
/// in string form: a non-empty string byte for byte, an object serialized
/// compactly, and an empty string or any other value as `{}`.
#[cfg(feature = "openai-responses")]
pub fn string_arguments_tool_calls(tool_calls: &[Value]) -> Vec<StringArgumentsToolCall> {
    tool_calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let (id, name) = id_and_name(index, call);
            let arguments = match call.get("function").and_then(|f| f.get("arguments")) {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                Some(v @ Value::Object(_)) => v.to_string(),
                _ => "{}".to_string(),
            };
            StringArgumentsToolCall {
                id,
                name,
                arguments,
            }
        })
        .collect()
}

#[cfg(feature = "bedrock")]
fn normalize_one(provider: &str, index: usize, call: &Value) -> NormalizedToolCall {
    let (id, name) = id_and_name(index, call);
    let function = call.get("function");
    // Branch on the wire shape of `function.arguments`. The OpenAI spec
    // calls for a JSON-encoded string, but some upstreams (and some
    // egresses on the multi-turn echo path) ship an already-parsed object.
    // The previous `.as_str()` chain dropped the object case to `"{}"`
    // and lost the args, breaking the tool loop. Both object-consuming
    // egresses (Anthropic, Bedrock Converse) want the Value object
    // directly.
    let args_ref = function.and_then(|f| f.get("arguments"));
    let arguments = match args_ref {
        Some(Value::String(s)) => parse_arguments_string(provider, &id, s),
        Some(v @ Value::Object(_)) => v.clone(),
        _ => json!({}),
    };
    NormalizedToolCall {
        id,
        name,
        arguments,
    }
}

#[cfg(any(feature = "bedrock", feature = "openai-responses"))]
fn id_and_name(index: usize, call: &Value) -> (String, String) {
    let raw_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
    // Empty-id fallback first (deterministic `call_<index>`, itself
    // charset-valid), then sanitize to Anthropic's `^[a-zA-Z0-9_-]+$`
    // so the emitted toolUseId / call_id matches the tool_result that
    // correlates to it. Sanitization is deterministic, so a sanitized
    // id and its result land on the same value.
    let id = if raw_id.is_empty() {
        format!("call_{index}")
    } else {
        crate::tool_id::sanitize_tool_id(raw_id).into_owned()
    };
    let function = call.get("function");
    let name = function
        .and_then(|f| f.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    (id, name)
}

/// Parse the OpenAI-spec stringified `arguments` payload. On parse
/// failure, wrap the raw text under `{"_arguments": "<raw>"}` and emit a
/// WARN so the upstream returns a useful error instead of routectl
/// silently shipping a malformed body. An empty string collapses to an
/// empty object.
#[cfg(feature = "bedrock")]
fn parse_arguments_string(provider: &str, id: &str, raw: &str) -> Value {
    if raw.is_empty() {
        return json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|e| {
        tracing::warn!(
            provider = provider,
            tool_id = %sanitize_for_log(id),
            error = %e,
            "tool_call.arguments not valid JSON; wrapping under _arguments for upstream",
        );
        json!({ "_arguments": raw })
    })
}

#[cfg(all(test, feature = "bedrock"))]
mod tests {
    use super::*;
    use serde_json::json;

    /// A standard OpenAI-shape entry yields the id, name, and a parsed
    /// arguments object.
    #[test]
    fn parses_id_name_and_object_arguments() {
        // Arrange
        let calls = vec![json!({
            "id": "call_1",
            "type": "function",
            "function": {"name": "get_weather", "arguments": "{\"city\":\"SF\"}"},
        })];

        // Act
        let out = normalize_tool_calls("test", &calls);

        // Assert
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "call_1");
        assert_eq!(out[0].name, "get_weather");
        assert_eq!(out[0].arguments, json!({"city": "SF"}));
    }

    /// A missing id is synthesized to a non-empty `call_<index>` value so
    /// the downstream toolUseId / call_id is never empty.
    #[test]
    fn missing_id_is_synthesized_non_empty() {
        // Arrange
        let calls = vec![
            json!({"function": {"name": "a", "arguments": "{}"}}),
            json!({"id": "", "function": {"name": "b", "arguments": "{}"}}),
        ];

        // Act
        let out = normalize_tool_calls("test", &calls);

        // Assert
        assert_eq!(out[0].id, "call_0");
        assert_eq!(out[1].id, "call_1");
        assert!(out.iter().all(|c| !c.id.is_empty()));
    }

    /// Non-JSON arguments fall back to a `{"_arguments": "<raw>"}` wrap
    /// rather than producing a malformed body.
    #[test]
    fn non_json_arguments_wrap_under_underscore_arguments() {
        // Arrange
        let calls = vec![json!({
            "id": "call_x",
            "function": {"name": "f", "arguments": "not json"},
        })];

        // Act
        let out = normalize_tool_calls("test", &calls);

        // Assert
        assert_eq!(out[0].arguments, json!({"_arguments": "not json"}));
    }

    /// Empty arguments string collapses to an empty object.
    #[test]
    fn empty_arguments_string_yields_empty_object() {
        // Arrange
        let calls = vec![json!({
            "id": "call_e",
            "function": {"name": "f", "arguments": ""},
        })];

        // Act
        let out = normalize_tool_calls("test", &calls);

        // Assert
        assert_eq!(out[0].arguments, json!({}));
    }

    /// An already-parsed object `arguments` value must pass through
    /// unchanged. The previous `.as_str()` chain dropped this case to
    /// `{}` and lost the args, breaking the tool loop for any upstream
    /// that ships objects instead of the spec string.
    #[test]
    fn object_arguments_pass_through_unchanged() {
        // Arrange
        let calls = vec![json!({
            "id": "call_obj",
            "function": {"name": "get_weather", "arguments": {"city": "SF"}},
        })];

        // Act
        let out = normalize_tool_calls("test", &calls);

        // Assert
        assert_eq!(out[0].arguments, json!({"city": "SF"}));
    }

    /// Missing `arguments` (neither string nor object) defaults to an
    /// empty object so downstream emit sites don't have to special-case
    /// a missing key.
    #[test]
    fn missing_arguments_yields_empty_object() {
        // Arrange
        let calls = vec![json!({
            "id": "call_m",
            "function": {"name": "f"},
        })];

        // Act
        let out = normalize_tool_calls("test", &calls);

        // Assert
        assert_eq!(out[0].arguments, json!({}));
    }
}

#[cfg(test)]
mod freeform_tests {
    use super::*;
    use serde_json::json;

    fn history_with(call: &Value) -> Vec<Message> {
        serde_json::from_value(json!([
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_0", "type": "function",
                 "function": {"name": "f", "arguments": "{}"}},
                call
            ]}
        ]))
        .expect("a canonical history")
    }

    #[test]
    fn only_a_freeform_call_is_refused() {
        let function = json!({"name": "f", "arguments": "{}"});
        let custom = json!({"name": "secret_name", "input": "secret_input"});
        let rows = [
            (
                "freeform",
                json!({"type": "custom", "custom": custom}),
                true,
            ),
            ("no type", json!({"custom": custom}), true),
            (
                "null function",
                json!({"custom": custom, "function": null}),
                true,
            ),
            (
                "no name",
                json!({"type": "custom", "custom": {"input": "x"}}),
                true,
            ),
            (
                "not an object",
                json!({"type": "custom", "custom": "x"}),
                true,
            ),
            (
                "typed custom beside a function",
                json!({"type": "custom", "custom": custom, "function": function}),
                true,
            ),
            (
                "typed function beside a custom",
                json!({"type": "function", "custom": custom, "function": function}),
                false,
            ),
            (
                "function",
                json!({"type": "function", "function": function}),
                false,
            ),
            ("untyped function", json!({"function": function}), false),
            (
                "null custom",
                json!({"type": "custom", "custom": null}),
                true,
            ),
            ("no body", json!({"type": "custom"}), true),
            (
                "function that is not an object",
                json!({"type": "custom", "function": "f"}),
                true,
            ),
            (
                "function without a name",
                json!({"type": "custom", "function": {"arguments": "{}"}}),
                true,
            ),
            (
                "typed custom with only a function",
                json!({"type": "custom", "function": function}),
                false,
            ),
            (
                "body beside an empty function",
                json!({"type": "function", "custom": custom, "function": {}}),
                true,
            ),
            (
                "body beside an empty function name",
                json!({"custom": custom, "function": {"name": ""}}),
                true,
            ),
            (
                "body beside a function name that is not a string",
                json!({"custom": custom, "function": {"name": 7}}),
                true,
            ),
            (
                "function without a name and nothing custom",
                json!({"type": "function", "function": {}}),
                false,
            ),
            (
                "typed function, no body",
                json!({"type": "function"}),
                false,
            ),
            ("no type and no body", json!({}), false),
            ("not a call", json!("x"), false),
        ];
        for (row, call, refused) in rows {
            let outcome = refuse_past_freeform_calls("p", &history_with(&call));

            assert_eq!(outcome.is_err(), refused, "{row}");
            if let Err(err) = outcome {
                assert_eq!(err.refusal_reason(), Some(RefusalReason::Unrepresentable));
                assert!(
                    !format!("{err} {err:?}").contains("secret"),
                    "{row}: {err:?}"
                );
            }
        }
    }
}
