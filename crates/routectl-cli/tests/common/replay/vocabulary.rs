//! The closed protocol vocabulary the bounded divergence reporter may
//! print.
//!
//! Replay diagnostics compare captured bodies, and a captured body is
//! real prompt traffic: identifiers, model and tool names, custom object
//! keys and free-form text. The reporter therefore prints a key NAME only
//! when the key is recognized at its structural position, and a scalar
//! VALUE only when both its position and the value itself are listed
//! here. Everything else is described by shape alone (JSON type, string
//! length, array length, key count).
//!
//! Position is the [`Scope`] the reporter reaches by walking a
//! divergence's structural segments from the body root, never a parse of
//! the flattened path string: an object key spelled `messages[0].role` is
//! one unrecognized key, not three segments. A key the current scope does
//! not list moves the walk into [`Scope::Opaque`], under which nothing is
//! recognized, so a recognized key or value nested inside free-form data
//! (tool input, metadata, a schema, an unknown extension) stays concealed.
//!
//! The entries come from the three ingress dialects (Anthropic Messages,
//! OpenAI Chat Completions, OpenAI Responses) in both request and response
//! shape, which are also the egress wire shapes of the anthropic-api,
//! openai-compat and openai-responses providers. The Gemini and Bedrock
//! egress bodies contribute their top-level key names only. Values are
//! listed only for closed protocol enums (roles, content-part and item
//! types, stop / finish reasons, statuses, effort levels, cache-control
//! settings) and the `stream` flag. Model names, ids, tool names,
//! descriptions, schemas, metadata, numbers and every free-form string
//! are never listed.
//!
//! The same closed-list rule covers the other captured tokens a
//! diagnostic prints: [`closed_label`] for kinds whose lists live with the
//! code that dispatches on them, and [`header_name_label`] for header
//! names.

/// A structural position in a request or response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The body root, request or response, of any covered dialect.
    Body,
    /// A conversation turn: `messages[i]`, a Responses `input[i]` or
    /// `output[i]` item, a Chat Completions choice `message` / `delta`.
    Turn,
    /// A content part: `content[j]`, `system[j]`, a reasoning `summary[j]`.
    Part,
    /// A tool declaration under `tools[i]`.
    Tool,
    /// A Chat Completions `function` object (declaration, call or choice).
    ToolFunction,
    /// A Chat Completions `tool_calls[i]` entry.
    ToolCall,
    /// The object form of `tool_choice`.
    ToolChoice,
    /// A Chat Completions response `choices[i]` entry.
    Choice,
    /// Reasoning controls: `thinking`, `reasoning`, `output_config`.
    Reasoning,
    /// A `cache_control` marker.
    CacheControl,
    /// Token accounting under `usage` and its detail objects.
    Usage,
    /// Free-form or unrecognized data: no key or value is recognized.
    Opaque,
}

/// Which scalar values a recognized key may show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// No value at this key is shown, only its shape.
    Nothing,
    /// Exactly these strings are shown; any other string is concealed.
    Strings(&'static [&'static str]),
    /// A boolean is shown.
    Bool,
}

/// One recognized key at one [`Scope`]: the scope its value opens (an
/// array value keeps that scope for its elements) and which scalar values
/// it may show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyRule {
    pub key: &'static str,
    pub child: Scope,
    pub shown: Shown,
}

const fn opens(key: &'static str, child: Scope) -> KeyRule {
    KeyRule {
        key,
        child,
        shown: Shown::Nothing,
    }
}

const fn named(key: &'static str) -> KeyRule {
    opens(key, Scope::Opaque)
}

const fn closed(key: &'static str, values: &'static [&'static str]) -> KeyRule {
    KeyRule {
        key,
        child: Scope::Opaque,
        shown: Shown::Strings(values),
    }
}

const fn closed_opens(key: &'static str, child: Scope, values: &'static [&'static str]) -> KeyRule {
    KeyRule {
        key,
        child,
        shown: Shown::Strings(values),
    }
}

const fn flag(key: &'static str) -> KeyRule {
    KeyRule {
        key,
        child: Scope::Opaque,
        shown: Shown::Bool,
    }
}

const ROLES: &[&str] = &[
    "system",
    "developer",
    "user",
    "assistant",
    "tool",
    "function",
];
const BODY_TYPES: &[&str] = &["message"];
const BODY_OBJECTS: &[&str] = &["chat.completion", "chat.completion.chunk", "response"];
const STOP_REASONS: &[&str] = &[
    "end_turn",
    "max_tokens",
    "stop_sequence",
    "tool_use",
    "pause_turn",
    "refusal",
    "model_context_window_exceeded",
];
const FINISH_REASONS: &[&str] = &[
    "stop",
    "length",
    "tool_calls",
    "content_filter",
    "function_call",
];
const STATUSES: &[&str] = &[
    "completed",
    "incomplete",
    "in_progress",
    "failed",
    "cancelled",
    "queued",
];
const SERVICE_TIERS: &[&str] = &[
    "auto",
    "default",
    "flex",
    "priority",
    "scale",
    "standard_only",
];
const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const TRUNCATIONS: &[&str] = &["auto", "disabled"];
const TOOL_CHOICES: &[&str] = &["auto", "any", "none", "required", "tool", "function"];
const ITEM_TYPES: &[&str] = &[
    "message",
    "function_call",
    "function_call_output",
    "reasoning",
    "custom_tool_call",
    "custom_tool_call_output",
    "item_reference",
];
const PART_TYPES: &[&str] = &[
    "text",
    "image",
    "document",
    "tool_use",
    "tool_result",
    "thinking",
    "redacted_thinking",
    "server_tool_use",
    "web_search_tool_result",
    "search_result",
    "image_url",
    "input_audio",
    "file",
    "input_text",
    "input_image",
    "input_file",
    "output_text",
    "refusal",
    "summary_text",
    "reasoning_text",
];
const TOOL_TYPES: &[&str] = &["function", "custom"];
const FUNCTION_TYPES: &[&str] = &["function"];
const THINKING_TYPES: &[&str] = &["enabled", "disabled", "adaptive"];
const SUMMARY_MODES: &[&str] = &["auto", "concise", "detailed"];
const CACHE_TYPES: &[&str] = &["ephemeral"];
const CACHE_TTLS: &[&str] = &["5m", "1h"];

/// Top-level keys of the request and response bodies of every covered
/// dialect, plus the Gemini and Bedrock request keys (names only).
const BODY_KEYS: &[KeyRule] = &[
    opens("messages", Scope::Turn),
    opens("input", Scope::Turn),
    opens("output", Scope::Turn),
    opens("system", Scope::Part),
    opens("content", Scope::Part),
    opens("tools", Scope::Tool),
    closed_opens("tool_choice", Scope::ToolChoice, TOOL_CHOICES),
    opens("choices", Scope::Choice),
    opens("thinking", Scope::Reasoning),
    opens("reasoning", Scope::Reasoning),
    opens("output_config", Scope::Reasoning),
    opens("usage", Scope::Usage),
    opens("cache_control", Scope::CacheControl),
    closed("role", ROLES),
    closed("type", BODY_TYPES),
    closed("object", BODY_OBJECTS),
    closed("stop_reason", STOP_REASONS),
    closed("status", STATUSES),
    closed("service_tier", SERVICE_TIERS),
    closed("reasoning_effort", EFFORTS),
    closed("truncation", TRUNCATIONS),
    flag("stream"),
    named("model"),
    named("id"),
    named("max_tokens"),
    named("max_completion_tokens"),
    named("max_output_tokens"),
    named("temperature"),
    named("top_p"),
    named("top_k"),
    named("n"),
    named("seed"),
    named("stop"),
    named("stop_sequences"),
    named("stop_sequence"),
    named("metadata"),
    named("user"),
    named("stream_options"),
    named("response_format"),
    named("text"),
    named("instructions"),
    named("parallel_tool_calls"),
    named("previous_response_id"),
    named("store"),
    named("include"),
    named("created"),
    named("created_at"),
    named("system_fingerprint"),
    named("frequency_penalty"),
    named("presence_penalty"),
    named("logprobs"),
    named("top_logprobs"),
    named("modalities"),
    named("container"),
    named("context_management"),
    named("mcp_servers"),
    named("prompt_cache_key"),
    named("incomplete_details"),
    named("error"),
    named("contents"),
    named("systemInstruction"),
    named("generationConfig"),
    named("safetySettings"),
    named("toolConfig"),
    named("inferenceConfig"),
    named("additionalModelRequestFields"),
];

/// A conversation turn in any dialect, including the Responses item
/// shapes that share `input[]` / `output[]` with messages.
const TURN_KEYS: &[KeyRule] = &[
    closed("role", ROLES),
    closed("type", ITEM_TYPES),
    closed("status", STATUSES),
    opens("content", Scope::Part),
    opens("summary", Scope::Part),
    opens("tool_calls", Scope::ToolCall),
    named("name"),
    named("id"),
    named("tool_call_id"),
    named("call_id"),
    named("arguments"),
    named("output"),
    named("refusal"),
    named("encrypted_content"),
];

/// A content part. A tool_result's nested `content` holds parts again;
/// tool input, sources and citations are free-form.
const PART_KEYS: &[KeyRule] = &[
    closed("type", PART_TYPES),
    opens("content", Scope::Part),
    opens("cache_control", Scope::CacheControl),
    named("text"),
    named("id"),
    named("name"),
    named("input"),
    named("tool_use_id"),
    named("is_error"),
    named("thinking"),
    named("signature"),
    named("data"),
    named("source"),
    named("citations"),
    named("image_url"),
    named("annotations"),
    named("file_id"),
    named("title"),
];

/// A tool declaration: its name, description and schema are client
/// content, so only the declaration kind is shown.
const TOOL_KEYS: &[KeyRule] = &[
    closed("type", TOOL_TYPES),
    opens("function", Scope::ToolFunction),
    opens("cache_control", Scope::CacheControl),
    named("name"),
    named("description"),
    named("input_schema"),
    named("parameters"),
    named("strict"),
];

/// A Chat Completions `function` object; every value is client content.
const TOOL_FUNCTION_KEYS: &[KeyRule] = &[
    named("name"),
    named("description"),
    named("parameters"),
    named("arguments"),
    named("strict"),
];

const TOOL_CALL_KEYS: &[KeyRule] = &[
    closed("type", FUNCTION_TYPES),
    opens("function", Scope::ToolFunction),
    named("id"),
    named("index"),
];

const TOOL_CHOICE_KEYS: &[KeyRule] = &[
    closed("type", TOOL_CHOICES),
    opens("function", Scope::ToolFunction),
    named("name"),
    named("disable_parallel_tool_use"),
];

const CHOICE_KEYS: &[KeyRule] = &[
    closed("finish_reason", FINISH_REASONS),
    opens("message", Scope::Turn),
    opens("delta", Scope::Turn),
    named("index"),
    named("logprobs"),
];

/// `thinking`, `reasoning` and `output_config` share their closed enums.
const REASONING_KEYS: &[KeyRule] = &[
    closed("type", THINKING_TYPES),
    closed("effort", EFFORTS),
    closed("summary", SUMMARY_MODES),
    named("budget_tokens"),
    named("format"),
];

const CACHE_CONTROL_KEYS: &[KeyRule] = &[closed("type", CACHE_TYPES), closed("ttl", CACHE_TTLS)];

/// Token counters are numbers, which are never shown; only the names are.
const USAGE_KEYS: &[KeyRule] = &[
    closed("service_tier", SERVICE_TIERS),
    opens("prompt_tokens_details", Scope::Usage),
    opens("completion_tokens_details", Scope::Usage),
    opens("input_tokens_details", Scope::Usage),
    opens("output_tokens_details", Scope::Usage),
    opens("cache_creation", Scope::Usage),
    named("input_tokens"),
    named("output_tokens"),
    named("cache_creation_input_tokens"),
    named("cache_read_input_tokens"),
    named("prompt_tokens"),
    named("completion_tokens"),
    named("total_tokens"),
    named("cached_tokens"),
    named("reasoning_tokens"),
    named("audio_tokens"),
    named("ephemeral_5m_input_tokens"),
    named("ephemeral_1h_input_tokens"),
    named("server_tool_use"),
];

const fn keys_of(scope: Scope) -> &'static [KeyRule] {
    match scope {
        Scope::Body => BODY_KEYS,
        Scope::Turn => TURN_KEYS,
        Scope::Part => PART_KEYS,
        Scope::Tool => TOOL_KEYS,
        Scope::ToolFunction => TOOL_FUNCTION_KEYS,
        Scope::ToolCall => TOOL_CALL_KEYS,
        Scope::ToolChoice => TOOL_CHOICE_KEYS,
        Scope::Choice => CHOICE_KEYS,
        Scope::Reasoning => REASONING_KEYS,
        Scope::CacheControl => CACHE_CONTROL_KEYS,
        Scope::Usage => USAGE_KEYS,
        Scope::Opaque => &[],
    }
}

/// The rule for an object key at `scope`, by exact match. `None` for a
/// key the scope does not list and for every key under [`Scope::Opaque`].
pub fn key_rule(scope: Scope, key: &str) -> Option<&'static KeyRule> {
    keys_of(scope).iter().find(|rule| rule.key == key)
}

/// The table's own spelling of `value` when `rule` lists it, so a caller
/// prints the vocabulary entry rather than the captured string.
pub fn shown_string(rule: &KeyRule, value: &str) -> Option<&'static str> {
    match rule.shown {
        Shown::Strings(values) => values.iter().copied().find(|v| *v == value),
        Shown::Nothing | Shown::Bool => None,
    }
}

/// Whether a boolean at `rule` is shown.
pub fn shows_bool(rule: &KeyRule) -> bool {
    rule.shown == Shown::Bool
}

/// A captured token outside its closed vocabulary, by length only.
pub fn unrecognized(value: &str) -> String {
    format!("<unrecognized len={}>", value.chars().count())
}

/// `value` in the vocabulary's own spelling when `known` lists it exactly,
/// otherwise [`unrecognized`]. For captured tokens that select code paths
/// (provider and ingress kinds), whose closed tables live with the code
/// that dispatches on them.
pub fn closed_label(value: &str, known: &[&'static str]) -> String {
    known
        .iter()
        .find(|k| **k == value)
        .map_or_else(|| unrecognized(value), |k| (*k).to_string())
}

/// Standard HTTP and provider-protocol header names a header diagnostic
/// may print, lowercase. Any other name prints as [`UNRECOGNIZED_HEADER`].
pub const STANDARD_HEADER_NAMES: &[&str] = &[
    "accept",
    "accept-encoding",
    "anthropic-beta",
    "anthropic-version",
    "authorization",
    "cache-control",
    "connection",
    "content-encoding",
    "content-length",
    "content-type",
    "host",
    "retry-after",
    "transfer-encoding",
    "user-agent",
    "x-api-key",
];

/// Placeholder for a header name outside [`STANDARD_HEADER_NAMES`].
pub const UNRECOGNIZED_HEADER: &str = "<header>";

/// A header name as a diagnostic prints it: the list's spelling when the
/// name matches an entry case-insensitively, otherwise
/// [`UNRECOGNIZED_HEADER`] and the name's length.
pub fn header_name_label(name: &str) -> String {
    STANDARD_HEADER_NAMES
        .iter()
        .find(|known| known.eq_ignore_ascii_case(name))
        .map_or_else(
            || format!("{UNRECOGNIZED_HEADER}(len={})", name.chars().count()),
            |known| (*known).to_string(),
        )
}
