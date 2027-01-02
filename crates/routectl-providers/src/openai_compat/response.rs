//! Per-dialect response normalization.
//!
//! Converts a raw upstream JSON body into a routectl `ChatResponse`.
//! Each dialect has a single responsibility:
//!   - OpenRouter/Passthrough: direct deserialization; `reasoning_content`
//!     is read as `reasoning`.
//!   - OpenAi/DeepSeek/Vllm: lift `message.reasoning_content` ->
//!     `reasoning_details[type=reasoning.text, format=<dialect-tag>]`.
//!   - RawThinkTag: regex-strip `<think>...</think>` blocks from content,
//!     push them as `reasoning_details`.

use serde_json::{Map, Value};

use routectl_core::wire_check::IngressDialect;
use routectl_core::{
    ChatResponse, Error, Message, MessageContent, OpenAiChatEnvelope, RequestProvenance, Result,
    UpstreamMeta, Usage,
};

use super::dialect::ReasoningDialect;

/// OpenAI-compat envelope fields that must NOT round-trip through the
/// canonical extras catchall to a non-OpenAI ingress. The forward-compat
/// catchall on `ChatResponse.extras` is designed for Anthropic-spec
/// additions (e.g. `context_management`); when the upstream is openai-
/// compat, the catchall would otherwise carry the OpenAI envelope's
/// `object`/`system_fingerprint` and the DeepSeek vendor `cost` field
/// through to an Anthropic egress unchanged. Strip them at the
/// normalize seam so canonical stays provider-agnostic.
///
/// Conservatively excluded from the strip list:
///   - `role`: not actually leaked here. The Anthropic ingress's
///     render emits `"role":"assistant"` from a hardcoded insert, not
///     via `extras`.
///   - `service_tier`: Anthropic-spec response field; must round-trip.
///
/// `pub` so cross-crate integration tests can pin against the same
/// allow-list rather than mirroring it as a literal -- a mirror that
/// silently goes stale the next time a key is added here.
pub const OPENAI_COMPAT_ENVELOPE_KEYS: &[&str] = &["object", "system_fingerprint", "cost"];

/// OpenAI/DeepSeek usage detail members. Canonical models some of their
/// counts in typed fields (`reasoning_tokens`, `cache_read_input_tokens`,
/// `cache_creation_input_tokens`), lifted from them; the members themselves
/// stay on `Usage.extras` as the upstream sent them, stamped as Chat, so
/// a Chat client gets them back and a render of any other dialect, which
/// reads only the typed counts, never emits them.
///
/// `pub` for the same cross-crate-test reason as
/// `OPENAI_COMPAT_ENVELOPE_KEYS`.
pub const OPENAI_COMPAT_USAGE_SUBKEYS: &[&str] = &[
    "prompt_cache_hit_tokens",
    "prompt_cache_miss_tokens",
    "prompt_tokens_details",
    "completion_tokens_details",
];

/// Parse an openai-compat wire response into a canonical [`ChatResponse`],
/// applying dialect-specific reasoning lifting and usage normalization.
pub fn normalize(id: &str, raw: Value, dialect: ReasoningDialect) -> Result<ChatResponse> {
    normalize_for_client(id, raw, dialect, RequestProvenance::Library)
}

/// [`normalize`] for a reply to `client`, whose format decides what a lift
/// shows.
pub(super) fn normalize_for_client(
    id: &str,
    raw: Value,
    dialect: ReasoningDialect,
    client: RequestProvenance,
) -> Result<ChatResponse> {
    let mut preprocessed = coalesce_reasoning_content_in_response(raw);
    let message_members = split_choice_message_extras(&mut preprocessed);
    let choice_members =
        super::sse::choice_members(preprocessed.get("choices"), &COMPLETE_CHOICE_KEYS);
    let mut resp: ChatResponse = routectl_core::read_reply(&preprocessed)
        .map_err(|defect| Error::normalize_response(id, defect))?;
    attach_choice_message_extras(&mut resp, message_members);
    stamp_chat_dialect(&mut resp);
    carry_choice_members(&mut resp, choice_members);

    for choice in &mut resp.choices {
        dialect
            .as_dyn()
            .apply_response(id, &mut choice.message, client)?;
    }

    let lifted_usage_subkeys = if let Some(usage) = resp.usage.as_mut() {
        usage.derive_total_if_absent();
        lift_usage_extras(usage)
    } else {
        Vec::new()
    };
    carry_system_fingerprint(&mut resp);
    let dropped_envelope_keys = strip_envelope_extras(&mut resp.extras);

    // Surface a single DEBUG line per normalize call when at least one
    // key was actually dropped or lifted, so an operator auditing
    // foreign-shape sanitization can grep the openai-compat target
    // instead of inferring success from the absence of fields. No-op
    // calls (clean Anthropic-spec responses) stay silent.
    if !dropped_envelope_keys.is_empty() || !lifted_usage_subkeys.is_empty() {
        tracing::debug!(
            target: "routectl::openai_compat",
            id,
            dropped_envelope_keys = ?dropped_envelope_keys,
            lifted_usage_subkeys = ?lifted_usage_subkeys,
            "openai-compat normalize: stripped envelope keys, lifted usage counts"
        );
    }

    Ok(resp)
}

/// Lift OpenAI / DeepSeek usage sub-bag values that canonical models
/// in typed fields, leaving the sub-bags on `Usage.extras`. Idempotent:
/// callers can run it more than once on the same `Usage` without losing
/// data.
///
/// Lifts (when the canonical field is still `None`):
///   - `completion_tokens_details.reasoning_tokens` -> `reasoning_tokens`.
///   - `prompt_cache_hit_tokens` (DeepSeek) OR
///     `prompt_tokens_details.cached_tokens` (OpenAI) ->
///     `cache_read_input_tokens`.
///   - `prompt_tokens_details.cache_write_tokens` ->
///     `cache_creation_input_tokens`, as a total with no lifetime split.
///     DeepSeek's `prompt_cache_miss_tokens` counts uncached input, not
///     writes, and is never read here.
///
/// DeepSeek precedence: when both `prompt_cache_hit_tokens` and
/// `prompt_tokens_details.cached_tokens` are present (rare),
/// DeepSeek's wins because it is the dialect for the host most likely
/// to ship both. Either way the cumulative semantics align with
/// Anthropic's `cache_read_input_tokens`.
///
/// Returns the list of `OPENAI_COMPAT_USAGE_SUBKEYS` present on this
/// call. The caller (`normalize`) uses the list for an audit DEBUG line;
/// an empty Vec means no-op.
pub(crate) fn lift_usage_extras(usage: &mut Usage) -> Vec<&'static str> {
    if usage.reasoning_tokens.is_none() {
        usage.reasoning_tokens = usage
            .extras
            .get("completion_tokens_details")
            .and_then(|v| v.get("reasoning_tokens"))
            .and_then(serde_json::Value::as_u64)
            .map(|n| n as u32);
    }
    if usage.cache_read_input_tokens.is_none() {
        usage.cache_read_input_tokens = usage
            .extras
            .get("prompt_cache_hit_tokens")
            .and_then(serde_json::Value::as_u64)
            .or_else(|| {
                usage
                    .extras
                    .get("prompt_tokens_details")
                    .and_then(|v| v.get("cached_tokens"))
                    .and_then(serde_json::Value::as_u64)
            })
            .map(|n| n as u32);
    }
    if usage.cache_creation_input_tokens.is_none() {
        usage.cache_creation_input_tokens = usage
            .extras
            .get("prompt_tokens_details")
            .and_then(|v| v.get("cache_write_tokens"))
            .and_then(serde_json::Value::as_u64)
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    }
    OPENAI_COMPAT_USAGE_SUBKEYS
        .iter()
        .copied()
        .filter(|k| usage.extras.contains_key(*k))
        .collect()
}

/// Split the members a canonical message does not model out of each
/// choice's `message`, one map per choice in choice order. Runs after the
/// `reasoning_content` fold, so the folded spelling is a modeled member.
fn split_choice_message_extras(raw: &mut Value) -> Vec<Map<String, Value>> {
    let Some(choices) = raw.get_mut("choices").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    choices
        .iter_mut()
        .map(|choice| match choice.get_mut("message") {
            Some(message) => routectl_core::split_message_extras(std::slice::from_mut(message))
                .pop()
                .unwrap_or_default(),
            None => Map::new(),
        })
        .collect()
}

/// Store each split map on the message of the choice it came from.
fn attach_choice_message_extras(resp: &mut ChatResponse, members: Vec<Map<String, Value>>) {
    for (choice, extras) in resp.choices.iter_mut().zip(members) {
        choice.message.extras = extras;
    }
}

/// Choice members the canonical `Choice` serializes and the Chat render
/// writes on a complete choice.
pub const COMPLETE_CHOICE_KEYS: [&str; 5] = [
    "index",
    "message",
    "finish_reason",
    "matched_stop_sequence",
    "logprobs",
];

/// Put each choice's members canonical does not model on the response's
/// Chat envelope, keyed by choice index, for the Chat render alone.
fn carry_choice_members(
    resp: &mut ChatResponse,
    members: std::collections::BTreeMap<u32, Map<String, Value>>,
) {
    if members.is_empty() {
        return;
    }
    let mut envelope = OpenAiChatEnvelope::default();
    envelope.choice_members = members;
    let mut carrier = UpstreamMeta::default();
    carrier.openai_chat = Some(envelope);
    resp.upstream_meta = Some(match resp.upstream_meta.take() {
        Some(meta) => meta.merge(carrier),
        None => carrier,
    });
}

/// Record that this response was parsed from a Chat Completions body, so
/// only a render of that dialect emits its carried members.
fn stamp_chat_dialect(resp: &mut ChatResponse) {
    let stamp = UpstreamMeta::default().with_wire_dialect(IngressDialect::Chat);
    resp.upstream_meta = Some(match resp.upstream_meta.take() {
        Some(meta) => meta.merge(stamp),
        None => stamp,
    });
}

/// Lift a non-empty upstream `system_fingerprint` out of `extras` onto the
/// transport-internal meta, where an OpenAI-shape ingress reads it, before
/// the envelope strip removes the key from canonical.
fn carry_system_fingerprint(resp: &mut ChatResponse) {
    let Some(fp) = resp
        .extras
        .get("system_fingerprint")
        .and_then(Value::as_str)
        .filter(|fp| !fp.is_empty())
    else {
        return;
    };
    let carrier = UpstreamMeta::from_system_fingerprint(fp.to_string());
    resp.upstream_meta = Some(match resp.upstream_meta.take() {
        Some(meta) => meta.merge(carrier),
        None => carrier,
    });
}

/// Strip OpenAI-compat envelope keys from `ChatResponse.extras`.
/// Anthropic-spec / Anthropic-beta fields (`service_tier`,
/// `context_management`, `container`, ...) and any unknown forward-
/// compat keys stay intact. Returns the list of keys actually
/// removed so `normalize` can audit-log the strip.
fn strip_envelope_extras(extras: &mut serde_json::Map<String, Value>) -> Vec<&'static str> {
    let mut dropped: Vec<&'static str> = Vec::new();
    for k in OPENAI_COMPAT_ENVELOPE_KEYS {
        if extras.remove(*k).is_some() {
            dropped.push(*k);
        }
    }
    dropped
}

/// OpenAI-compat upstreams (DeepSeek, vLLM, OpenRouter, NIM, llama.cpp,
/// ...) don't expose the matched stop sequence on the response wire --
/// the spec carries only `finish_reason`, and most hosts strip the
/// matched sequence from the response content. The Anthropic ingress
/// needs `Choice.matched_stop_sequence` populated to render
/// `stop_reason:"stop_sequence"` instead of the lossy `end_turn`,
/// which breaks claude-code structured-output flows whose
/// `is_error: true` envelope is keyed on the wire `stop_reason`.
///
/// Heuristic: when the request shipped at least one stop_sequence AND
/// a Choice finished with `finish_reason == "stop"` AND the egress
/// hasn't already lifted a native value, look for a suffix match
/// against the response content. If exactly one stop_sequence was
/// configured and no suffix match is found (typical: the host
/// stripped the matched marker from the content), fall back to that
/// sole sequence -- this is the common structured-output pattern
/// (single fence, finish_reason "stop") and the alternative is a
/// hard `end_turn` mis-render. Multiple ambiguous stops without a
/// suffix hit stay `None` so we don't over-claim.
/// Public for integration-test access; not a stability surface --
/// `#[doc(hidden)]` keeps it out of the rendered docs.
#[doc(hidden)]
pub fn apply_stop_sequence_heuristic(
    chat_resp: &mut ChatResponse,
    request_stop: Option<&[String]>,
) {
    let stops = match request_stop {
        Some(s) if !s.is_empty() => s,
        _ => return,
    };
    for choice in &mut chat_resp.choices {
        if choice.matched_stop_sequence.is_some() {
            continue;
        }
        if choice.finish_reason.as_deref() != Some("stop") {
            continue;
        }
        let text = message_text_for_match(&choice.message);
        choice.matched_stop_sequence = detect_matched_stop_sequence(text.as_deref(), stops);
    }
}

/// Pick a single suffix-matching stop sequence from `stops` if the
/// content trails one (host left it in the body). Otherwise, when
/// exactly one stop_sequence was configured AND the response actually
/// carried content, fall back to that sequence as the best-guess for
/// the structured-output single-fence flow. Returns `None` for
/// multiple ambiguous stops without a suffix hit, or when there is
/// no content to evidence either way.
///
/// Public for integration-test access; not a stability surface --
/// `#[doc(hidden)]` keeps it out of the rendered docs.
#[doc(hidden)]
pub fn detect_matched_stop_sequence(text: Option<&str>, stops: &[String]) -> Option<String> {
    // Bail when there is no content to evidence the heuristic. Common
    // cases: tool-only responses (defense in depth -- `finish_reason`
    // on tool turns is "tool_calls", not "stop", and the caller
    // already gates on "stop", but be explicit), reasoning-only
    // responses, and `MessageContent::Null` from non-Anthropic hosts.
    // Without this gate the single-stop fallback below would over-claim
    // on responses that never actually emitted a stop_sequence.
    let t = text?;
    let trimmed = t.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    // Try the longest sequences first so an inner "</answer>" wins over a
    // shorter "<" when both are configured. Stable on equal length.
    let mut ordered: Vec<&String> = stops.iter().filter(|s| !s.is_empty()).collect();
    ordered.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in &ordered {
        // ASCII-safe on UTF-8 because `str::ends_with(&str)` aligns
        // on char boundaries. Note we trim trailing whitespace from
        // content but NOT from `stops` -- mirror trimming the stop
        // would silently rewrite an operator's explicit choice and is
        // not worth the bytes saved.
        if trimmed.ends_with(s.as_str()) {
            return Some((**s).clone());
        }
    }
    // Single-stop fallback: structured-output flows configure one fence
    // and rely on stop_reason discrimination. Without this fallback the
    // common case stays broken because most hosts strip the matched
    // marker from the content. Only safe when content was present
    // (the `trimmed.is_empty()` guard above handles tool-only / null /
    // whitespace-only responses).
    //
    // Residual risk: a non-structured-output flow that configures a
    // single stop_sequence and naturally ends mid-thought without
    // emitting the sequence gets `stop_sequence` instead of
    // `end_turn`. Operators tracking this can disable the fallback by
    // adopting an Anthropic-upstream provider, which surfaces the
    // matched sequence natively.
    if ordered.len() == 1 {
        return Some(ordered[0].clone());
    }
    None
}

fn message_text_for_match(msg: &Message) -> Option<String> {
    match &msg.content {
        MessageContent::Text(t) => Some(t.clone()),
        MessageContent::Parts(parts) => {
            let mut buf = String::new();
            for p in parts {
                if let routectl_core::ContentPart::Known(routectl_core::KnownContentPart::Text {
                    text,
                    ..
                }) = p
                {
                    buf.push_str(text);
                }
            }
            if buf.is_empty() { None } else { Some(buf) }
        }
        MessageContent::Null => None,
    }
}

/// Coalesce `message.reasoning_content` -> `message.reasoning` across all
/// choices, so downstream serde deserialization sees a single canonical key.
///
/// Some providers emit BOTH (NIM's llama-3.3 returns both fields, often
/// null) which causes serde to refuse the alias mapping with "duplicate
/// field `reasoning`". By rewriting the JSON to a single field name
/// before deserializing, we avoid the collision and pick the non-null
/// value when only one is set.
pub(crate) fn coalesce_reasoning_content_in_response(mut raw: Value) -> Value {
    if let Some(choices) = raw.get_mut("choices").and_then(|v| v.as_array_mut()) {
        for choice in choices.iter_mut() {
            if let Some(msg) = choice.get_mut("message").and_then(|v| v.as_object_mut()) {
                merge_reasoning_keys(msg);
            }
        }
    }
    raw
}

/// Declare, on a tap that checks the response, the response edits
/// normalizing `raw` makes: a `reasoning_content` renamed to `reasoning`,
/// or dropped as null; for a dialect that lifts reasoning, the
/// `reasoning_details` it adds from non-empty text under either key; and
/// `cache_read_input_tokens` / `cache_creation_input_tokens` lifted from
/// the usage sub-bags. `raw` is a complete body or one stream chunk, whose
/// choices carry `delta` in place of `message`. A lifting dialect keeps
/// `reasoning` on a stream only, so a complete body loses any `reasoning`
/// its upstream sent, empty or null included; on another dialect a complete
/// body loses only a null one with nothing to fill it.
pub(crate) fn declare_response_lifts(
    tap: Option<&routectl_core::wire_check::WireTap>,
    raw: &Value,
    dialect: ReasoningDialect,
    streamed: bool,
) {
    use routectl_core::wire_check::{EditKind, EditSite};

    if !tap.is_some_and(routectl_core::wire_check::WireTap::checks_response) {
        return;
    }
    declare_reasoning_lifts(tap, raw, dialect, streamed);
    let usage = raw.get("usage");
    let lifts_reasoning = usage
        .and_then(|u| u.get("reasoning_tokens"))
        .is_none_or(Value::is_null)
        && usage.is_some_and(|u| {
            u.pointer("/completion_tokens_details/reasoning_tokens")
                .is_some_and(Value::is_u64)
        });
    if lifts_reasoning {
        crate::wire_declare::declare_response(
            tap,
            EditSite::UsageCountLift,
            "/usage/reasoning_tokens",
            EditKind::Add,
        );
    }
    let lifts_cache_read = usage
        .and_then(|u| u.get("cache_read_input_tokens"))
        .is_none_or(Value::is_null)
        && usage.is_some_and(|u| {
            u.get("prompt_cache_hit_tokens").is_some_and(Value::is_u64)
                || u.pointer("/prompt_tokens_details/cached_tokens")
                    .is_some_and(Value::is_u64)
        });
    if lifts_cache_read {
        crate::wire_declare::declare_response(
            tap,
            EditSite::CachedTokensAdd,
            "/usage/cache_read_input_tokens",
            EditKind::Add,
        );
    }
    let lifts_cache_write = usage
        .and_then(|u| u.get("cache_creation_input_tokens"))
        .is_none_or(Value::is_null)
        && usage.is_some_and(|u| {
            u.pointer("/prompt_tokens_details/cache_write_tokens")
                .is_some_and(Value::is_u64)
        });
    if lifts_cache_write {
        crate::wire_declare::declare_response(
            tap,
            EditSite::CachedTokensAdd,
            "/usage/cache_creation_input_tokens",
            EditKind::Add,
        );
    }
}

/// Declare the reasoning edits normalizing `raw` makes; see
/// [`declare_response_lifts`]. A stream's assembler never holds a null
/// member, so only a complete body declares the null keys the coalesce
/// drops. The default dialect declares nothing: it lifts only for a client
/// of another format, whose reply is never compared with the host's.
fn declare_reasoning_lifts(
    tap: Option<&routectl_core::wire_check::WireTap>,
    raw: &Value,
    dialect: ReasoningDialect,
    streamed: bool,
) {
    use routectl_core::wire_check::{EditKind, EditSite};

    if dialect == ReasoningDialect::OpenAi {
        return;
    }
    let carrier = if streamed { "delta" } else { "message" };
    let carriers: Vec<&Value> = raw
        .get("choices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|choice| choice.get(carrier))
        .collect();
    let any = |test: fn(&Value) -> bool| carriers.iter().any(|msg| test(msg));
    let complete = !streamed;
    let lifts = dialect.lifts_reasoning_content();
    let renames = any(renames_reasoning_content);
    let drops_reasoning_content =
        !any(discards_reasoning_content) && (renames || (complete && any(has_reasoning_content)));
    let site = EditSite::ReasoningContentLift;
    let declare = |path, kind| crate::wire_declare::declare_response(tap, site, path, kind);
    if drops_reasoning_content {
        declare("/choices/*/message/reasoning_content", EditKind::Remove);
    }
    if lifts
        && carriers
            .iter()
            .any(|msg| merged_reasoning_text(msg).is_some())
    {
        declare("/choices/*/message/reasoning_details", EditKind::Add);
    }
    if renames && (streamed || !lifts) {
        declare("/choices/*/message/reasoning", EditKind::Add);
    }
    let removes_reasoning = if lifts {
        any(|msg| msg.get("reasoning").is_some())
    } else {
        any(|msg| null_reasoning(msg) && msg.get("reasoning_content").is_none_or(Value::is_null))
    };
    if complete && removes_reasoning {
        declare("/choices/*/message/reasoning", EditKind::Remove);
    }
    let fills_null_reasoning = any(|msg| null_reasoning(msg) && renames_reasoning_content(msg));
    if complete && !lifts && fills_null_reasoning {
        declare("/choices/*/message/reasoning", EditKind::Rewrite);
    }
}

/// True when `reasoning` is present and null.
fn null_reasoning(msg: &Value) -> bool {
    msg.get("reasoning").is_some_and(Value::is_null)
}

fn has_reasoning_content(msg: &Value) -> bool {
    msg.get("reasoning_content").is_some()
}

/// True when [`merge_reasoning_keys`] moves `reasoning_content` onto an
/// absent or null `reasoning`.
fn renames_reasoning_content(msg: &Value) -> bool {
    msg.get("reasoning_content").is_some_and(|v| !v.is_null())
        && msg.get("reasoning").is_none_or(Value::is_null)
}

/// True when [`merge_reasoning_keys`] drops a `reasoning_content` value
/// that holds something because a non-null `reasoning` sits beside it:
/// any non-null value but `""`, whatever its type. That is a loss no edit
/// explains, so no choice's `reasoning_content` is declared removed.
fn discards_reasoning_content(msg: &Value) -> bool {
    msg.get("reasoning_content")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
        && msg.get("reasoning").is_some_and(|v| !v.is_null())
}

/// The reasoning text [`merge_reasoning_keys`] leaves under `reasoning`
/// for one message or delta, when it is a non-empty string: the lifting
/// dialects move exactly that text into `reasoning_details`.
fn merged_reasoning_text(msg: &Value) -> Option<&str> {
    let reasoning = msg.get("reasoning").filter(|v| !v.is_null());
    reasoning
        .or_else(|| msg.get("reasoning_content"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// Merge `reasoning_content` into `reasoning`, preferring whichever is a
/// non-null string. Always strips `reasoning_content` after.
pub(crate) fn merge_reasoning_keys(obj: &mut serde_json::Map<String, Value>) {
    let rc = obj.remove("reasoning_content");
    let r_is_null = obj.get("reasoning").is_none_or(serde_json::Value::is_null);
    if r_is_null {
        // Either no `reasoning` key, or it's null. Promote rc if non-null.
        match rc {
            Some(v) if !v.is_null() => {
                obj.insert("reasoning".into(), v);
            }
            _ => {
                obj.remove("reasoning");
            }
        }
    }
}

#[cfg(test)]
#[path = "response_lift_declare_tests.rs"]
mod lift_declare_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::{MessageContent, ReasoningDetailKind};
    use serde_json::json;

    fn fake_response(content: &str) -> Value {
        json!({
            "id": "chatcmpl-test",
            "model": "test-model",
            "created": 1_700_000_000_i64,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": content
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 20,
                "total_tokens": 30
            }
        })
    }

    fn fake_response_with_reasoning(content: &str, reasoning: &str) -> Value {
        json!({
            "id": "chatcmpl-test",
            "model": "test-model",
            "created": 1_700_000_000_i64,
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": content,
                    "reasoning": reasoning
                },
                "finish_reason": "stop"
            }]
        })
    }

    #[test]
    fn openai_passthrough() {
        let raw = fake_response("hello");
        let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
        assert_eq!(resp.choices[0].message.reasoning_details.len(), 0);
        match &resp.choices[0].message.content {
            MessageContent::Text(t) => assert_eq!(t, "hello"),
            _ => panic!("expected text"),
        }
    }

    #[test]
    fn deepseek_lifts_reasoning_content() {
        let raw = fake_response_with_reasoning("The answer is 42", "Let me think step by step");
        let resp = normalize("test", raw, ReasoningDialect::DeepSeek).unwrap();
        let details = &resp.choices[0].message.reasoning_details;
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].format.as_deref(), Some("deepseek-v1"));
        assert!(matches!(details[0].kind, ReasoningDetailKind::Text));
        assert_eq!(details[0].payload["text"], "Let me think step by step");
    }

    #[test]
    fn vllm_lifts_reasoning_content() {
        let raw = fake_response_with_reasoning("result", "vllm reasoning trace");
        let resp = normalize("test", raw, ReasoningDialect::Vllm).unwrap();
        let details = &resp.choices[0].message.reasoning_details;
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].format.as_deref(), Some("vllm-reasoning-v1"));
        assert!(matches!(details[0].kind, ReasoningDetailKind::Text));
    }

    #[test]
    fn raw_think_tag_strips_and_lifts() {
        let raw = fake_response("<think>inner thought</think>The answer is 42");
        let resp = normalize("test", raw, ReasoningDialect::RawThinkTag).unwrap();
        let details = &resp.choices[0].message.reasoning_details;
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].format.as_deref(), Some("raw-think-tag-v1"));
        assert_eq!(details[0].payload["text"], "inner thought");
        match &resp.choices[0].message.content {
            MessageContent::Text(t) => assert_eq!(t, "The answer is 42"),
            _ => panic!("expected text"),
        }
    }

    #[test]
    fn raw_think_tag_multiline() {
        let raw = fake_response("<think>\nline1\nline2\n</think>After thought");
        let resp = normalize("test", raw, ReasoningDialect::RawThinkTag).unwrap();
        let details = &resp.choices[0].message.reasoning_details;
        assert_eq!(details[0].payload["text"], "\nline1\nline2\n");
        match &resp.choices[0].message.content {
            MessageContent::Text(t) => assert_eq!(t.trim(), "After thought"),
            _ => panic!("expected text"),
        }
    }

    #[test]
    fn passthrough_no_mutation() {
        let raw = fake_response("keep me");
        let resp = normalize("test", raw, ReasoningDialect::Passthrough).unwrap();
        assert_eq!(resp.choices[0].message.reasoning_details.len(), 0);
    }

    #[test]
    fn openrouter_no_mutation() {
        let raw = fake_response("openrouter content");
        let resp = normalize("test", raw, ReasoningDialect::OpenRouter).unwrap();
        assert_eq!(resp.choices[0].message.reasoning_details.len(), 0);
    }

    /// The forward-compat catchall on `ChatResponse.extras` exists for
    /// Anthropic-spec additions; openai-compat envelope fields
    /// (`object`, `system_fingerprint`, `cost`) must NOT round-trip
    /// through it to a non-OpenAI egress. Pin the strip.
    #[test]
    fn envelope_keys_stripped_from_extras() {
        let raw = json!({
            "id": "chatcmpl-test",
            "model": "test-model",
            "object": "chat.completion",
            "system_fingerprint": "fp_test_v1",
            "cost": "0",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }]
        });
        let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
        assert!(
            !resp.extras.contains_key("object"),
            "object must be stripped, got extras={:?}",
            resp.extras
        );
        assert!(!resp.extras.contains_key("system_fingerprint"));
        assert!(!resp.extras.contains_key("cost"));
    }

    /// The stripped upstream `system_fingerprint` rides the transport-internal
    /// meta so an OpenAI-shape ingress can echo it; an absent, null or empty
    /// value leaves the meta empty.
    #[test]
    fn system_fingerprint_moves_onto_upstream_meta() {
        let rows: [(&str, Value, Option<&str>); 4] = [
            ("string", json!("fp_x"), Some("fp_x")),
            ("null", Value::Null, None),
            ("empty", json!(""), None),
            ("non-string", json!(7), None),
        ];
        for (name, fp, expected) in rows {
            let mut raw = fake_response("hi");
            raw["system_fingerprint"] = fp;

            let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();

            assert_eq!(
                resp.upstream_meta
                    .as_ref()
                    .and_then(UpstreamMeta::system_fingerprint),
                expected,
                "{name}"
            );
            assert!(!resp.extras.contains_key("system_fingerprint"), "{name}");
        }
    }

    /// `service_tier` is an Anthropic-spec response field shipped on
    /// every recent Anthropic response; the openai-compat normalize
    /// path must not strip it (the strip list is openai-compat-only).
    #[test]
    fn service_tier_preserved_through_normalize() {
        let raw = json!({
            "id": "test",
            "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "service_tier": "standard"
        });
        let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
        assert_eq!(resp.extras.get("service_tier"), Some(&json!("standard")));
    }

    /// `completion_tokens_details.reasoning_tokens` lifts into
    /// canonical `Usage.reasoning_tokens` and the sub-bag stays as sent.
    #[test]
    fn usage_lifts_reasoning_tokens_from_completion_details() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30,
                "completion_tokens_details": {"reasoning_tokens": 7}
            }
        });
        let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
        let usage = resp.usage.expect("usage present");
        assert_eq!(usage.reasoning_tokens, Some(7));
        assert_eq!(
            usage.extras.get("completion_tokens_details"),
            Some(&json!({"reasoning_tokens": 7}))
        );
    }

    /// DeepSeek's `prompt_cache_hit_tokens` lifts into canonical
    /// `Usage.cache_read_input_tokens`. Both it and the vendor sibling
    /// `prompt_cache_miss_tokens`, which has no canonical slot, stay as
    /// sent.
    #[test]
    fn usage_lifts_cache_read_from_deepseek_prompt_cache_hit() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                "prompt_cache_hit_tokens": 80,
                "prompt_cache_miss_tokens": 20
            }
        });
        let resp = normalize("test", raw, ReasoningDialect::DeepSeek).unwrap();
        let usage = resp.usage.expect("usage present");
        assert_eq!(usage.cache_read_input_tokens, Some(80));
        assert_eq!(
            usage.extras.get("prompt_cache_hit_tokens"),
            Some(&json!(80))
        );
        assert_eq!(
            usage.extras.get("prompt_cache_miss_tokens"),
            Some(&json!(20))
        );
    }

    /// OpenAI's `prompt_tokens_details.cached_tokens` lifts into
    /// canonical `Usage.cache_read_input_tokens` when the DeepSeek
    /// `prompt_cache_hit_tokens` sibling is absent.
    #[test]
    fn usage_lifts_cache_read_from_openai_prompt_tokens_details() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                "prompt_tokens_details": {"cached_tokens": 64}
            }
        });
        let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
        let usage = resp.usage.expect("usage present");
        assert_eq!(usage.cache_read_input_tokens, Some(64));
        assert_eq!(
            usage.extras.get("prompt_tokens_details"),
            Some(&json!({"cached_tokens": 64}))
        );
    }

    /// When both DeepSeek-style and OpenAI-style cache-hit fields are
    /// present, DeepSeek wins. Documents the precedence so a future
    /// reader sees the intent.
    #[test]
    fn usage_deepseek_cache_hit_wins_over_openai_cached() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
                "prompt_cache_hit_tokens": 80,
                "prompt_tokens_details": {"cached_tokens": 64}
            }
        });
        let resp = normalize("test", raw, ReasoningDialect::DeepSeek).unwrap();
        assert_eq!(resp.usage.unwrap().cache_read_input_tokens, Some(80));
    }

    /// Idempotency: when canonical `reasoning_tokens` is already set
    /// (e.g. the upstream put it at the top of `usage` directly), the
    /// sub-bag lift does NOT overwrite it. Pins the `or_insert`-style
    /// semantics intended by the helper.
    #[test]
    fn usage_lift_does_not_clobber_already_set_canonical_field() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30,
                "reasoning_tokens": 11,
                "completion_tokens_details": {"reasoning_tokens": 99}
            }
        });
        let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
        assert_eq!(resp.usage.unwrap().reasoning_tokens, Some(11));
    }

    /// An openai-compat upstream (vLLM / NIM / DashScope / a proxy) that
    /// ships a `usage` object WITHOUT `total_tokens` used to hard-error
    /// the entire `ChatResponse` deserialization; now it normalizes and
    /// the absent aggregate is reconstructed from the components, so the
    /// usage object downstream accounting consumes carries a coherent
    /// total instead of a split-brain zero.
    #[test]
    fn partial_usage_missing_total_normalizes_and_derives() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 12, "completion_tokens": 8
            }
        });
        let resp = normalize("test", raw, ReasoningDialect::OpenAi)
            .expect("partial usage (no total_tokens) must not hard-error normalize");
        let usage = resp.usage.expect("usage present");
        assert_eq!(usage.prompt_tokens, 12);
        assert_eq!(usage.completion_tokens, 8);
        assert_eq!(
            usage.total_tokens, 20,
            "absent total must be reconstructed from the components"
        );
    }

    /// The derivation emits a greppable DEBUG line so an operator can
    /// audit where an aggregate was reconstructed.
    #[test]
    fn partial_usage_derivation_emits_debug_log() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 12, "completion_tokens": 8 }
        });
        let events = routectl_testkit::capture_events(|| {
            let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
            assert_eq!(resp.usage.unwrap().total_tokens, 20);
        });
        let event = events
            .iter()
            .find(|e| e.target == "routectl::usage")
            .unwrap_or_else(|| panic!("no usage-derivation event captured: {events:#?}"));
        assert_eq!(event.level, tracing::Level::DEBUG);
        assert_eq!(event.field("total_tokens"), Some("20"));
    }

    /// A genuinely empty usage object (all components zero) is never
    /// inflated: the aggregate stays 0 and no derivation event fires.
    #[test]
    fn all_zero_usage_stays_zero_and_is_silent() {
        let raw = json!({
            "id": "test", "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 0, "completion_tokens": 0 }
        });
        let events = routectl_testkit::capture_events(|| {
            let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
            assert_eq!(resp.usage.unwrap().total_tokens, 0);
        });
        assert!(
            !events.iter().any(|e| e.target == "routectl::usage"),
            "all-zero usage must not emit a derivation event: {events:#?}"
        );
    }

    /// Audit trail for foreign-shape sanitization: when the helpers
    /// actually drop or lift a key, they return the affected names.
    /// `normalize` then DEBUG-logs the lists so an operator triaging a
    /// vendor upstream can grep `routectl::openai_compat` instead of
    /// inferring success from the absence of fields. The logging
    /// itself runs on a tracing subscriber and isn't asserted here;
    /// pinning the helper return values gives the same coverage at
    /// zero subscriber cost.
    #[test]
    fn strip_helpers_return_actually_removed_keys() {
        // Arrange
        let mut extras = serde_json::Map::new();
        extras.insert("object".into(), json!("chat.completion"));
        extras.insert("system_fingerprint".into(), json!("fp"));
        extras.insert("service_tier".into(), json!("standard"));
        let mut usage = Usage {
            prompt_tokens: 100,
            completion_tokens: 20,
            total_tokens: 120,
            extras: {
                let mut m = serde_json::Map::new();
                m.insert("prompt_cache_hit_tokens".into(), json!(80));
                m.insert("prompt_tokens_details".into(), json!({"cached_tokens": 64}));
                m
            },
            ..Default::default()
        };

        // Act
        let dropped = strip_envelope_extras(&mut extras);
        let lifted = lift_usage_extras(&mut usage);

        // Assert: only keys actually present are reported.
        assert!(dropped.contains(&"object"), "got {dropped:?}");
        assert!(dropped.contains(&"system_fingerprint"), "got {dropped:?}");
        assert!(
            !dropped.contains(&"cost"),
            "cost was not in extras; must not be reported as dropped, got {dropped:?}"
        );
        assert!(
            lifted.contains(&"prompt_cache_hit_tokens"),
            "got {lifted:?}"
        );
        assert!(lifted.contains(&"prompt_tokens_details"), "got {lifted:?}");
        // Anthropic-spec field stays.
        assert!(extras.contains_key("service_tier"));
    }

    /// Counterpart: clean-upstream calls return empty Vecs so
    /// `normalize` can no-op-skip the audit DEBUG line.
    #[test]
    fn strip_helpers_return_empty_when_nothing_to_strip() {
        // Arrange: no envelope keys, no usage sub-bags.
        let mut extras = serde_json::Map::new();
        extras.insert("service_tier".into(), json!("priority"));
        let mut usage = Usage {
            prompt_tokens: 5,
            completion_tokens: 10,
            total_tokens: 15,
            ..Default::default()
        };

        // Act
        let dropped = strip_envelope_extras(&mut extras);
        let lifted = lift_usage_extras(&mut usage);

        // Assert
        assert!(
            dropped.is_empty(),
            "no envelope keys present; got {dropped:?}"
        );
        assert!(
            lifted.is_empty(),
            "no usage sub-bags present; got {lifted:?}"
        );
    }

    /// A safety refusal (`message.refusal` with `content: null`) and a
    /// per-choice `logprobs` object must survive the openai-compat
    /// normalize so the client still sees both. Before the canonical
    /// gained these slots, serde dropped them silently.
    #[test]
    fn refusal_and_logprobs_survive_normalize() {
        let raw = json!({
            "id": "chatcmpl-test",
            "model": "test-model",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "refusal": "I can't help with that."
                },
                "finish_reason": "stop",
                "logprobs": {"content": [{"token": "x", "logprob": -0.2}]}
            }]
        });
        let resp = normalize("test", raw, ReasoningDialect::OpenAi).unwrap();
        assert_eq!(
            resp.choices[0].message.refusal.as_deref(),
            Some("I can't help with that.")
        );
        let lp = resp.choices[0].logprobs.as_ref().expect("logprobs present");
        assert_eq!(lp["content"][0]["token"], "x");
    }

    /// Each choice message's unmodeled members land on its carrier, a typed
    /// part's on the part's carrier, and the response is stamped Chat. The
    /// `reasoning_content` spelling is folded first, so it is never carried.
    #[test]
    fn normalize_carries_message_and_part_members_and_stamps_chat() {
        let raw = json!({
            "id": "c", "model": "m",
            "choices": [
                {"index": 0, "finish_reason": "stop",
                 "message": {"role": "assistant", "reasoning_content": "r",
                             "annotations": [{"type": "url_citation"}],
                             "note": "caf\u{e9}",
                             "content": [{"type": "text", "text": "hi", "part_note": 1}]}},
                {"index": 1, "finish_reason": "stop",
                 "message": {"role": "assistant", "content": "plain"}}
            ]
        });

        let resp = normalize("test", raw, ReasoningDialect::DeepSeek).unwrap();

        let first = &resp.choices[0].message;
        let carried: Vec<&str> = first.extras.keys().map(String::as_str).collect();
        assert_eq!(carried, ["annotations", "note"]);
        assert_eq!(first.extras["note"], json!("caf\u{e9}"));
        match &first.content {
            MessageContent::Parts(parts) => match &parts[0] {
                routectl_core::ContentPart::Known(routectl_core::KnownContentPart::Text {
                    extras,
                    ..
                }) => assert_eq!(extras.get("part_note"), Some(&json!(1))),
                other => panic!("expected a text part, got {other:?}"),
            },
            other => panic!("expected parts, got {other:?}"),
        }
        assert_eq!(first.reasoning_details.len(), 1);
        assert!(resp.choices[1].message.extras.is_empty());
        assert_eq!(
            resp.upstream_meta.and_then(|m| m.wire_dialect),
            Some(IngressDialect::Chat)
        );
    }

    /// The Chat stamp sits beside the carried `system_fingerprint` rather
    /// than replacing it.
    #[test]
    fn the_chat_stamp_keeps_the_system_fingerprint() {
        let mut raw = fake_response("hi");
        raw["system_fingerprint"] = json!("fp_x");

        let meta = normalize("test", raw, ReasoningDialect::OpenAi)
            .unwrap()
            .upstream_meta
            .expect("meta");

        assert_eq!(meta.wire_dialect, Some(IngressDialect::Chat));
        assert_eq!(meta.system_fingerprint(), Some("fp_x"));
    }
}
