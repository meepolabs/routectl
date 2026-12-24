use serde_json::{Map, Value, json};

use routectl_core::wire_check::{EditKind, EditSite, IngressDialect, WirePath};
use routectl_core::{
    ChatResponse, ContentPart, KnownContentPart, Message, MessageContent, renders_unknowns,
};

use crate::ingress::ResponseEdits;

use super::{cache_fields_into, openai_finish_to_anthropic_stop, refused_stop_reason};

// ---------------------------------------------------------------------------
// Response rendering
// ---------------------------------------------------------------------------

/// Render canonical `ChatResponse` into an Anthropic Messages response
/// body shape. Mirrors what `api.anthropic.com /v1/messages` would
/// emit: `{id, type:"message", role:"assistant", model, content[],
/// stop_reason, stop_sequence, usage}`.
pub(super) fn render_messages_response(resp: ChatResponse, edits: &mut ResponseEdits) -> Value {
    let mut body = Map::new();
    body.insert("id".into(), Value::String(resp.id));
    body.insert("type".into(), Value::String("message".into()));
    body.insert("role".into(), Value::String("assistant".into()));
    body.insert("model".into(), Value::String(resp.model));

    let carries_unknowns = renders_unknowns(IngressDialect::Anthropic, resp.upstream_meta.as_ref());
    let content = resp
        .choices
        .first()
        .map(|c| build_content_array(&c.message, carries_unknowns, edits))
        .unwrap_or_default();
    let has_call = content.iter().any(|block| block["type"] == "tool_use");
    body.insert("content".into(), Value::Array(content));

    // When the upstream surfaced a matched stop sequence, emit the
    // Anthropic-native `stop_reason:"stop_sequence"` + `stop_sequence`
    // pair. Otherwise fall back to the lossy `finish_reason -> stop_reason`
    // mapping (which collapses canonical `"stop"` to `end_turn`). The
    // matched_stop_sequence is populated by Anthropic-shape egresses
    // from the wire `stop_sequence` field, and by the openai-compat
    // egress via a suffix-match / single-stop heuristic. A reply that
    // shows refusal text stops as `refused_stop_reason` says.
    let first_choice = resp.choices.first();
    let (stop_reason, stop_sequence_value) = match first_choice {
        Some(c) if refusal_text(&c.message).is_some() => {
            let stop_reason = refused_stop_reason(c.finish_reason.as_deref(), has_call);
            (Some(stop_reason.to_string()), Value::Null)
        }
        Some(c) if c.matched_stop_sequence.is_some() => (
            Some("stop_sequence".to_string()),
            c.matched_stop_sequence
                .as_deref()
                .map_or(Value::Null, |s| Value::String(s.to_string())),
        ),
        Some(c) => (
            c.finish_reason
                .as_deref()
                .map(|fr| openai_finish_to_anthropic_stop(fr).to_string()),
            Value::Null,
        ),
        None => (None, Value::Null),
    };
    body.insert(
        "stop_reason".into(),
        stop_reason.map_or(Value::Null, Value::String),
    );
    if stop_sequence_value.is_null() {
        edits.declare(
            EditSite::ResponseEnvelopeStamp,
            "/stop_sequence",
            EditKind::Add,
        );
    }
    body.insert("stop_sequence".into(), stop_sequence_value);

    let usage = resp.usage.as_ref().map(|u| {
        // Anthropic's `input_tokens` is the RAW input portion; cache
        // fields are separate. Canonical `prompt_tokens` is the summed
        // total (OpenAI semantics), so subtract cache fields to recover
        // the raw input that the Anthropic spec wants on the wire.
        let raw_input = u
            .prompt_tokens
            .saturating_sub(u.cache_creation_input_tokens.unwrap_or(0))
            .saturating_sub(u.cache_read_input_tokens.unwrap_or(0));
        let mut usage_map = Map::new();
        usage_map.insert("input_tokens".into(), json!(raw_input));
        usage_map.insert("output_tokens".into(), json!(u.completion_tokens));
        cache_fields_into(
            &mut usage_map,
            u.cache_creation_input_tokens,
            u.cache_read_input_tokens,
            u.cache_creation.as_ref(),
        );
        if let Some(server_tool_use) = &u.server_tool_use {
            usage_map.insert("server_tool_use".into(), server_tool_use.clone());
        }
        // Unknown usage members (e.g. `service_tier`) parsed from an
        // Anthropic body. Typed fields above win on key conflict.
        if carries_unknowns {
            for (k, v) in &u.extras {
                usage_map.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        Value::Object(usage_map)
    });
    if let Some(u) = usage {
        body.insert("usage".into(), u);
    }

    // Unknown top-level members (e.g. `context_management`) parsed from an
    // Anthropic body. Typed fields above win on key conflict. The
    // drop-list belongs here -- routectl owns the egress wire policy.
    let top_level_members = if carries_unknowns {
        &resp.extras
    } else {
        &Map::new()
    };
    for (k, v) in top_level_members {
        // Reserved transport-internal carrier name; must never reach a
        // client even if an upstream coincidentally uses the same key.
        if k == "upstream_meta" {
            edits.declare(
                EditSite::AnthropicResponseExtrasStrip,
                "/upstream_meta",
                EditKind::Remove,
            );
            continue;
        }
        body.entry(k.clone()).or_insert_with(|| v.clone());
    }

    Value::Object(body)
}

/// Build the Anthropic `content[]` array from a canonical assistant
/// `Message`. Order: thinking blocks (in detail-index order), then the
/// message content (text, or typed parts in their own order), then a
/// tool_use block for each tool_call the parts do not already hold.
/// Refusal text is a text block of its own right before the first tool_use.
/// Text goes before the calls because the Anthropic-family egresses drop
/// text that follows the last tool_use when the client sends the turn back.
/// `carries_unknowns`, set for a reply parsed from a Messages body, adds each
/// typed part's carried members after its typed members, and leaves out a
/// text block that holds nothing, as the stream render does.
fn build_content_array(
    msg: &Message,
    carries_unknowns: bool,
    edits: &mut ResponseEdits,
) -> Vec<Value> {
    let mut blocks: Vec<Value> = Vec::new();

    // Thinking + redacted_thinking blocks from reasoning_details.
    // We emit for ALL dialect formats (anthropic-claude-v1,
    // deepseek-v1, vllm-reasoning-v1, openai-responses-v1,
    // openrouter, raw-think-tag-v1, ...). Anthropic's wire spec
    // doesn't carry a format tag -- only the canonical kind + payload
    // are needed. For Anthropic-sourced details, the upstream
    // signature passes through. For non-Anthropic, signature is
    // null/empty; cc + Anthropic SDK accept this. The openai-compat
    // egress's wire_lift/thinking extraction picks the blocks back
    // up on multi-turn echo so deepseek-v4-pro and vLLM (which
    // require reasoning_content echo-back) get a clean round-trip.
    let mut details = msg.reasoning_details.clone();
    details.sort_by_key(|d| d.index.unwrap_or(0));
    for d in &details {
        match &d.kind {
            routectl_core::ReasoningDetailKind::Text => {
                let text = d
                    .payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                blocks.push(thinking_block_with_optional_signature(
                    text,
                    d.payload.get("signature"),
                ));
            }
            routectl_core::ReasoningDetailKind::Encrypted => {
                // Foreign-scheme artifacts ride out self-describing so
                // the echo back is replayable; Anthropic-sourced bytes
                // pass through verbatim. See `encrypted_detail_data`.
                let data = super::encrypted_detail_data(d);
                blocks.push(json!({
                    "type": "redacted_thinking",
                    "data": data,
                }));
            }
            // This is the client-facing render path -- same-dialect
            // passthrough when the ingress is Anthropic itself, and a
            // cross-dialect translation otherwise. Either way, forward
            // what can be displayed rather than
            // drop it. OpenAI Responses summaries land here too, so an
            // unrecognized kind gets the identical best-effort fallback
            // -- surface `payload.text` as a thinking block when
            // present, and contribute nothing otherwise.
            routectl_core::ReasoningDetailKind::Summary
            | routectl_core::ReasoningDetailKind::Other(_) => {
                let text = d
                    .payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if !text.is_empty() {
                    blocks.push(thinking_block_with_optional_signature(
                        text,
                        d.payload.get("signature"),
                    ));
                }
            }
        }
    }

    match &msg.content {
        MessageContent::Text(t) if !t.is_empty() => {
            blocks.push(json!({"type": "text", "text": t}));
        }
        MessageContent::Parts(parts) => {
            let first_part = blocks.len();
            for (offset, p) in parts.iter().enumerate() {
                if carries_unknowns && is_empty_plain_text(p) {
                    edits.declare_at(
                        EditSite::EmptyValueOmit,
                        || WirePath::root().child("content").index(first_part + offset),
                        EditKind::Remove,
                    );
                    continue;
                }
                if let Ok(v) = serde_json::to_value(p) {
                    blocks.push(if carries_unknowns {
                        with_carried_members(v, p)
                    } else {
                        v
                    });
                }
            }
        }
        _ => {}
    }

    if let Some(refusal) = refusal_text(msg) {
        let first_call = blocks.iter().position(|block| block["type"] == "tool_use");
        let block = json!({"type": "text", "text": refusal});
        blocks.insert(first_call.unwrap_or(blocks.len()), block);
    }

    // Pre-scan `msg.content` for ToolUse parts and collect their ids.
    // Some egresses populate BOTH the OpenAI-shape `msg.tool_calls`
    // AND the typed `ContentPart::ToolUse` part for the same upstream
    // function_call (openai-responses, anthropic-api response paths).
    // Without dedup, the renderer would emit the same tool_use
    // block twice in the Anthropic `content` array -- once from the
    // tool_calls loop, once from the parts iteration. cc and the
    // Anthropic SDK tolerate the dupes during streaming (where the
    // dedup runs on chunk-state) but they break the non-streaming
    // path with two identical blocks back-to-back. Source of truth on
    // dedup: parts wins -- it carries the Anthropic-native shape and
    // any cache_control on the tool_use block, whereas the
    // tool_calls loop synthesizes a fresh block without those
    // sub-fields. Bug D (cc-via-* 2026-05-18).
    //
    // The scan covers BOTH `ContentPart::Known(KnownContentPart::ToolUse)`
    // (the typed-known shape) AND `ContentPart::Other` whose type_tag
    // is "tool_use" (the forward-compat shape -- happens when a future
    // Anthropic tool_use sub-field shows up that breaks
    // KnownContentPart::ToolUse's serde struct, so the deserializer
    // falls through to Other). Without the Other coverage a future
    // wire change reintroduces the duplicate-tool_use bug on the
    // all-Anthropic path.
    let mut parts_tool_use_ids: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    if let MessageContent::Parts(parts) = &msg.content {
        for p in parts {
            match p {
                ContentPart::Known(routectl_core::KnownContentPart::ToolUse { id, .. }) => {
                    parts_tool_use_ids.insert(id.clone());
                }
                ContentPart::Other {
                    type_tag, extras, ..
                } if type_tag == "tool_use" => {
                    if let Some(id) = extras.get("id").and_then(|v| v.as_str()) {
                        parts_tool_use_ids.insert(id.to_string());
                    }
                }
                _ => {}
            }
        }
    }

    // Tool-use blocks from tool_calls (OpenAI shape). Skip any whose
    // id already appears as a ContentPart::ToolUse in `msg.content`
    // (the parts iteration above emitted those in Anthropic-native
    // shape).
    if let Some(tcs) = msg.tool_calls.as_ref() {
        for tc in tcs {
            let id_value = tc.get("id").cloned().unwrap_or(Value::Null);
            if let Some(id_str) = id_value.as_str()
                && parts_tool_use_ids.contains(id_str)
            {
                continue;
            }
            let func = tc.get("function").and_then(|v| v.as_object());
            let name = func
                .and_then(|f| f.get("name"))
                .cloned()
                .unwrap_or(Value::Null);
            // Anthropic requires tool_use.input to be an object; fall
            // back to {} (never null) for empty or non-JSON arguments.
            let args = func
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_else(|| Value::Object(Default::default()));
            blocks.push(json!({
                "type": "tool_use",
                "id": id_value,
                "name": name,
                "input": args,
            }));
        }
    }

    blocks
}

/// The refusal text `msg` holds; an empty one is not a refusal.
fn refusal_text(msg: &Message) -> Option<&str> {
    msg.refusal.as_deref().filter(|text| !text.is_empty())
}

/// Whether `part` is a text part with no text, citations or members.
fn is_empty_plain_text(part: &ContentPart) -> bool {
    matches!(
        part,
        ContentPart::Known(KnownContentPart::Text { text, citations: None, extras, .. })
            if text.is_empty() && extras.is_empty()
    )
}

/// `block` with each member `part` carries added where `block` has no
/// member of that name. A reserved name never reaches the block, even when
/// its typed value is absent.
fn with_carried_members(mut block: Value, part: &ContentPart) -> Value {
    if let (ContentPart::Known(known), Value::Object(members)) = (part, &mut block) {
        for (key, value) in known.forwardable_extras() {
            members.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    block
}

/// Build an Anthropic `thinking` block, omitting the `signature` key
/// entirely when the source payload has no signature (or it is null).
/// Real Anthropic 400s on `signature: null` mid-conversation when a
/// prior turn was handled by a non-Anthropic upstream (deepseek-pro,
/// vLLM) that emits unsigned reasoning and the next turn lands on
/// claude-sonnet replaying the block. Emitting only the keys the
/// upstream accepts keeps the cross-provider switch path open. A
/// non-null payload signature passes through verbatim so signed
/// Anthropic blocks round-trip unchanged.
fn thinking_block_with_optional_signature(text: &str, signature: Option<&Value>) -> Value {
    let mut obj = Map::with_capacity(3);
    obj.insert("type".into(), Value::String("thinking".into()));
    obj.insert("thinking".into(), Value::String(text.to_string()));
    if let Some(sig) = signature
        && !sig.is_null()
    {
        obj.insert("signature".into(), sig.clone());
    }
    Value::Object(obj)
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
