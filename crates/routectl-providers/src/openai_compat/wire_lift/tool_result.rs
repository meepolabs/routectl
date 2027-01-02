//! Lift Anthropic-shape `tool_result` content blocks on user
//! messages into OpenAI-shape `role:"tool"` messages.
//!
//! Anthropic shape:
//!
//!   { "role": "user", "content": [
//!       {"type":"tool_result", "tool_use_id":"toolu_X",
//!        "content":"42"}
//!   ]}
//!
//! OpenAI shape -- a separate message with `role:"tool"`:
//!
//!   { "role": "tool", "tool_call_id":"toolu_X", "content":"42" }
//!
//! Mixed content (text + tool_result blocks in one user message)
//! splits into multiple wire messages preserving order:
//!
//!   `user[ text + tool_result + text + tool_result ]`
//!     -> `user[text], tool[tr1], user[text], tool[tr2]`
//!
//! `tool_result.content` may be a string OR an array of blocks
//! (Anthropic supports `[{type:"text", text}]` and image blocks
//! inside results). Strings flow through as strings; arrays
//! carry through with inner image blocks already lifted by the
//! preceding `content` lift -- but that lift only walks
//! `messages[].content[]`, not nested-inside-tool_result. So we
//! lift inner image shapes here too.
//!
//! OpenAI tool messages admit text only, so lifted images leave the
//! tool message. Every tool message of one contiguous run of results
//! is emitted first, then ONE user message carrying the run's images
//! in source order, ahead of any user parts that follow the run:
//!
//!   `user[ tr1(text1, img1) + tr2(img2) + text ]`
//!     -> `tool[text1], tool[""], user[img1, img2, text]`
//!
//! A user message between two results would end the tool-result
//! segment and orphan the second result, hence one message per run.
//!
//! A request written for another wire gets the content lift's treatment of
//! foreign blocks inside its results too: a `tool_reference` becomes a text
//! block naming the tool, and a block whose tag no canonical content part
//! has is dropped. A request written for this wire forwards both.
//!
//! Inline media bytes never stay on a tool message: any kept element other
//! than a text block that still holds them (a `file` block, an untagged
//! block, a bare data URI string) is replaced by a text block holding the
//! shared media placeholder, and the request counts one drop.

use serde_json::{Map, Value};

use routectl_core::wire_check::{EditKind, EditSite, WireTap};
use routectl_core::{ChatRequest, Result, sanitize_for_log};

use super::content::{UnmodeledBlocks, is_unmodeled_tag, tool_reference_as_text};
use super::drop_unrepresentable;
use crate::tool_result_blocks::FAILED_RESULT_MARK;

/// Where a block nested in an Anthropic `tool_result` sits in the client
/// body.
const NESTED_BLOCK_PATH: &str = "/messages/*/content/*/content/*";

/// Per-request record of which inner-block drop classes fired, so the
/// process-wide counters bump once per REQUEST rather than once per
/// dropped block: a turn whose tool results carry three unrepresentable
/// documents is one drop event an operator acts on, not three.
#[derive(Default)]
struct ToolResultDropTally {
    document: bool,
    image_source: bool,
    unmodeled_block: bool,
    tool_reference_text: bool,
    media: bool,
}

impl ToolResultDropTally {
    /// Bump the `(openai-compat, class)` counters for whatever fired.
    /// Called exactly once per request from `lift`, which `lift_all` runs
    /// exactly once.
    fn flush(&self, tap: Option<&WireTap>) {
        if self.document {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "tool_result_document_unrepresentable",
            );
        }
        if self.image_source {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "tool_result_image_source_unrepresentable",
            );
        }
        if self.unmodeled_block {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "tool_result_unknown_block_unrepresentable",
            );
        }
        if self.media {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "tool_result_media_unrepresentable",
            );
        }
        let Some(tap) = tap else {
            return;
        };
        if self.unmodeled_block {
            crate::wire_declare::declare(
                tap,
                EditSite::DialectFieldStrip,
                NESTED_BLOCK_PATH,
                EditKind::Remove,
            );
        }
        if self.tool_reference_text || self.media {
            crate::wire_declare::declare(
                tap,
                EditSite::DialectFieldStrip,
                NESTED_BLOCK_PATH,
                EditKind::Rewrite,
            );
        }
    }
}

/// What lifting one request's tool results needs besides the messages.
struct LiftContext<'a> {
    id: &'a str,
    unmodeled: UnmodeledBlocks,
}

/// Split every user message carrying tool results into `role:"tool"`
/// messages, then bump the per-request drop counters once for whatever
/// classes fired.
pub fn lift(id: &str, obj: &mut Map<String, Value>, req: &ChatRequest) -> Result<()> {
    let lift = LiftContext {
        id,
        unmodeled: UnmodeledBlocks::for_request(req),
    };
    let mut tally = ToolResultDropTally::default();
    rewrite_messages(&lift, obj, &mut tally);
    tally.flush(crate::wire_declare::tap(req));
    Ok(())
}

fn rewrite_messages(
    lift: &LiftContext<'_>,
    obj: &mut Map<String, Value>,
    tally: &mut ToolResultDropTally,
) {
    let messages = match obj.remove("messages") {
        Some(Value::Array(arr)) => arr,
        // TRANSLATION-DROP: structural -- a non-array messages value is put back
        // verbatim; this lift only reshapes an array of messages.
        Some(other) => {
            obj.insert("messages".into(), other);
            return;
        }
        // TRANSLATION-DROP: structural -- no messages key means nothing to reshape.
        None => return,
    };

    let mut rewritten: Vec<Value> = Vec::with_capacity(messages.len());
    let mut hoisted_images: Vec<Value> = Vec::new();
    let mut messages = messages.into_iter().peekable();
    while let Some(msg) = messages.next() {
        let run_continues = messages.peek().is_some_and(opens_with_tool_result);
        let mut ctx = RewriteCtx {
            lift,
            run_continues,
            hoisted_images: &mut hoisted_images,
            tally,
        };
        rewrite_message(msg, &mut ctx, &mut rewritten);
    }
    debug_assert!(hoisted_images.is_empty());
    obj.insert("messages".into(), Value::Array(rewritten));
}

/// Per-message state for `rewrite_message`. `hoisted_images` outlives one
/// message: a run of results split across consecutive user messages is still
/// one run, so its images wait until `run_continues` is false.
struct RewriteCtx<'a> {
    lift: &'a LiftContext<'a>,
    run_continues: bool,
    hoisted_images: &'a mut Vec<Value>,
    tally: &'a mut ToolResultDropTally,
}

fn opens_with_tool_result(msg: &Value) -> bool {
    let Some(obj) = msg.as_object() else {
        return false;
    };
    obj.get("role").and_then(|r| r.as_str()) == Some("user")
        && obj
            .get("content")
            .and_then(|c| c.as_array())
            .and_then(|parts| parts.first())
            .is_some_and(part_is_tool_result)
}

fn rewrite_message(msg: Value, ctx: &mut RewriteCtx<'_>, out: &mut Vec<Value>) {
    let role_is_user = msg
        .as_object()
        .and_then(|o| o.get("role"))
        .and_then(|r| r.as_str())
        == Some("user");
    if !role_is_user {
        out.push(msg);
        return;
    }
    // Only act when content is an array carrying at least one tool_result.
    // Check on a BORROW first so messages with no tool_result pay no clone.
    let has_tool_result = msg
        .as_object()
        .and_then(|o| o.get("content"))
        .and_then(|c| c.as_array())
        .is_some_and(|parts| parts.iter().any(part_is_tool_result));
    if !has_tool_result {
        out.push(msg);
        return;
    }
    // A tool_result is present: take ownership of the parts now.
    // TRANSLATION-DROP: structural -- the else arm cannot be reached (the borrow
    // check above already matched an array); the message rides on untouched.
    let parts = if let Some(Value::Array(parts)) = msg.as_object().and_then(|o| o.get("content")) {
        parts.clone()
    } else {
        out.push(msg);
        return;
    };

    // Split the user message into a sequence of (user-text-chunk, tool-msg)
    // entries preserving original order. Images hoisted out of a run of
    // results open the user chunk that follows that run.
    let mut pending_user_chunk: Vec<Value> = Vec::new();
    for part in parts {
        if part_is_tool_result(&part) {
            flush_user_chunk(&msg, &mut pending_user_chunk, out);
            if let Some(lifted) = build_tool_message(ctx.lift, &part, ctx.tally) {
                out.push(lifted.message);
                ctx.hoisted_images.extend(lifted.images);
            }
        } else {
            pending_user_chunk.append(ctx.hoisted_images);
            pending_user_chunk.push(part);
        }
    }
    if !ctx.run_continues {
        pending_user_chunk.append(ctx.hoisted_images);
    }
    flush_user_chunk(&msg, &mut pending_user_chunk, out);
}

/// The keys a split user chunk copies from the user message it came from.
const USER_CHUNK_TEMPLATE_KEYS: &[&str] = &["role", "name"];

fn flush_user_chunk(template: &Value, pending: &mut Vec<Value>, out: &mut Vec<Value>) {
    if pending.is_empty() {
        return;
    }
    let chunk = std::mem::take(pending);
    // Collapse a single text block into a string for OpenAI ergonomics.
    let content = if chunk.len() == 1 && is_text_block(&chunk[0]) {
        Value::String(chunk[0]["text"].as_str().unwrap_or("").to_string())
    } else {
        Value::Array(chunk)
    };
    let mut new_msg = Map::new();
    if let Some(orig) = template.as_object() {
        for k in USER_CHUNK_TEMPLATE_KEYS {
            // TRANSLATION-DROP: structural -- a split chunk is a plain user
            // message: it keeps the template's `role` and optional `name`, and
            // its content is the freshly-built chunk below; keys that belong to
            // the original whole message (its content, tool or assistant fields)
            // are not repeated on each chunk.
            if let Some(v) = orig.get(*k) {
                new_msg.insert((*k).to_string(), v.clone());
            }
        }
    }
    new_msg.insert("content".into(), content);
    out.push(Value::Object(new_msg));
}

fn part_is_tool_result(part: &Value) -> bool {
    part.as_object()
        .and_then(|o| o.get("type"))
        .and_then(|t| t.as_str())
        == Some("tool_result")
}

fn is_text_block(part: &Value) -> bool {
    part.as_object()
        .and_then(|o| o.get("type"))
        .and_then(|t| t.as_str())
        == Some("text")
}

/// One translated tool result: its `role:"tool"` message, plus the lifted
/// `image_url` blocks that must ride in the user message after the run.
struct LiftedToolResult {
    message: Value,
    images: Vec<Value>,
}

fn build_tool_message(
    lift: &LiftContext<'_>,
    part: &Value,
    tally: &mut ToolResultDropTally,
) -> Option<LiftedToolResult> {
    // TRANSLATION-DROP: structural -- `part_is_tool_result` already proved this is
    // an object, so this arm is unreachable defensive coding, not a drop.
    let obj = part.as_object()?;
    // The id rides verbatim, absent or not a string included: nothing on
    // this egress pairs a tool message with its call, so only the upstream
    // can object to it.
    let tool_use_id = obj.get("tool_use_id").cloned();
    let is_error = obj
        .get("is_error")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let content = obj
        .get("content")
        .cloned()
        .unwrap_or(Value::String(String::new()));
    let (content, images) = translate_tool_result_content(lift, content, tally);
    let content = if is_error {
        mark_error_content(content)
    } else {
        content
    };
    let mut tool_msg = Map::new();
    tool_msg.insert("role".into(), Value::String("tool".into()));
    if let Some(tool_use_id) = tool_use_id {
        tool_msg.insert("tool_call_id".into(), tool_use_id);
    }
    tool_msg.insert("content".into(), content);
    Some(LiftedToolResult {
        message: Value::Object(tool_msg),
        images,
    })
}

/// Prefix a tool_result payload with an `Error:` marker so the upstream
/// model sees the failure signal that Anthropic carries via the
/// `is_error` flag (OpenAI tool messages have no such field).
/// - String content -> `format!("Error: {s}")`.
/// - Array content -> prepend a leading `{"type":"text","text":"Error: "}`
///   block so the marker survives multimodal payloads.
/// - Any other shape -> wrapped as a leading error text block + the value.
fn mark_error_content(content: Value) -> Value {
    // At the only call site, `translate_tool_result_content` has already
    // stringified scalar / object content, so in practice only the String
    // and Array arms are reachable here; the `other` arm is defensive.
    match content {
        Value::String(s) => Value::String(format!("{FAILED_RESULT_MARK}{s}")),
        Value::Array(mut arr) => {
            arr.insert(
                0,
                serde_json::json!({"type": "text", "text": FAILED_RESULT_MARK}),
            );
            Value::Array(arr)
        }
        other => Value::Array(vec![
            serde_json::json!({"type": "text", "text": FAILED_RESULT_MARK}),
            other,
        ]),
    }
}

/// Translate a tool_result content payload for OpenAI, returning the
/// tool message content and the lifted images hoisted out of it:
/// - String -> string
/// - Array -> each block lifted first: Anthropic image shapes become
///   image_url (mirrors the `content` lift, which doesn't recurse into
///   tool_result) and every image_url block is hoisted out; unrepresentable
///   blocks (document, unknown image source) are dropped with a warn via
///   `drop_unrepresentable`. For a request written for another wire, a
///   tool_reference becomes text and an unmodeled block is dropped the same
///   way. A kept block still holding inline media becomes the media
///   placeholder text. The blocks
///   kept on the tool message then decide its content, whether or not an
///   image was hoisted:
///   - none kept -> `""`
///   - all text -> one string, text fields joined with "\n\n". Strict
///     backends (DeepSeek, older vLLM) 400 on an array here and accept
///     only a string.
///   - any other block kept -> the array of kept blocks
/// - Object holding inline media -> as a one-block array
/// - Other object / scalar -> stringified JSON
///
/// SEED-VERDICT: acceptance-seed -- every backend accepts the joined string, so
/// no rejection could retire the join, and it rewrites tool history:
/// prefix-changing, retirable only by a canary showing the unjoined array
/// accepted, and no canary samples this site yet.
fn translate_tool_result_content(
    lift: &LiftContext<'_>,
    content: Value,
    tally: &mut ToolResultDropTally,
) -> (Value, Vec<Value>) {
    match content {
        Value::String(_) => (content, Vec::new()),
        Value::Array(arr) => {
            let mut kept: Vec<Value> = Vec::with_capacity(arr.len());
            let mut images: Vec<Value> = Vec::new();
            for block in arr {
                let Some(out) = lift_inner_block(lift, block, tally) else {
                    continue;
                };
                let out = omit_inline_media(lift.id, out, tally);
                // TRANSLATION-DROP: structural -- a lifted image is relocated, not
                // lost: OpenAI tool messages admit only text, so it rides in the user
                // message emitted right after the run of tool messages.
                if is_image_url_block(&out) {
                    images.push(out);
                } else {
                    kept.push(out);
                }
            }
            if !kept.iter().all(is_text_block) {
                return (Value::Array(kept), images);
            }
            (join_text_blocks(&kept), images)
        }
        // A lone block holding inline media takes the array path, so an
        // image is lifted and hoisted rather than stringified.
        other if crate::tool_result_blocks::carries_inline_media(&other) => {
            translate_tool_result_content(lift, Value::Array(vec![other]), tally)
        }
        // Object or scalar: encode as string for OpenAI's wire (which
        // expects string content on tool messages outside of multimodal).
        other => (Value::String(other.to_string()), Vec::new()),
    }
}

/// `block`, or the media placeholder text block when `block` holds inline
/// media bytes outside a media slot. OpenAI tool message content is text, so
/// bytes left in a kept block would reach the model as text, costing their
/// full length in tokens and carrying no image.
// TRANSLATION-DROP: lane=openai-compat class=tool_result_media_unrepresentable test=inline_media_in_a_kept_tool_result_element_becomes_the_placeholder
fn omit_inline_media(id: &str, block: Value, tally: &mut ToolResultDropTally) -> Value {
    if !holds_unsent_media(&block) {
        return block;
    }
    tally.media = true;
    let tag = block.get("type").and_then(Value::as_str).unwrap_or("");
    drop_unrepresentable(
        id,
        "tool_result block",
        &format!(
            "inline media in a `{}` block (tool messages carry text only)",
            sanitize_for_log(tag)
        ),
    );
    media_placeholder_block()
}

/// Whether `block` holds inline media bytes anywhere but an `image_url`
/// block's url or a text block's own `text`, which is what the tool wrote.
pub(super) fn holds_unsent_media(block: &Value) -> bool {
    if is_image_url_block(block) {
        return false;
    }
    match block.as_object() {
        Some(obj) if is_text_block(block) => obj
            .iter()
            .filter(|(key, _)| key.as_str() != "text")
            .any(|(_, v)| crate::tool_result_blocks::carries_inline_media(v)),
        _ => crate::tool_result_blocks::carries_inline_media(block),
    }
}

/// The text block left where a tool-result element's media was dropped.
pub(super) fn media_placeholder_block() -> Value {
    serde_json::json!({
        "type": "text",
        "text": crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER,
    })
}

/// Join the `text` fields of text blocks with "\n\n" into one string.
fn join_text_blocks(blocks: &[Value]) -> Value {
    let texts = blocks.iter().map(|b| b["text"].as_str().unwrap_or(""));
    let sep = "\n\n";
    let cap =
        texts.clone().map(str::len).sum::<usize>() + sep.len() * blocks.len().saturating_sub(1);
    let mut joined = String::with_capacity(cap);
    for (i, text) in texts.enumerate() {
        if i > 0 {
            joined.push_str(sep);
        }
        joined.push_str(text);
    }
    Value::String(joined)
}

fn is_image_url_block(part: &Value) -> bool {
    part.as_object()
        .and_then(|o| o.get("type"))
        .and_then(|t| t.as_str())
        == Some("image_url")
}

/// Lift one inner tool_result content block to OpenAI wire shape.
/// Returns `None` when an unrepresentable block is dropped. Recognized
/// base64 / url image blocks lift to `image_url`; a block with a tag no
/// canonical part has follows `lift.unmodeled`; all other recognized blocks
/// pass through with Anthropic-only `cache_control` stripped. The caller
/// then replaces any surviving block that holds inline media.
fn lift_inner_block(
    lift: &LiftContext<'_>,
    block: Value,
    tally: &mut ToolResultDropTally,
) -> Option<Value> {
    let id = lift.id;
    // TRANSLATION-DROP: structural -- a non-object or untagged inner block rides
    // through verbatim to the caller's inline-media check; nothing is lost here.
    let Some(obj) = block.as_object() else {
        return Some(block);
    };
    let Some(t) = obj.get("type").and_then(|v| v.as_str()) else {
        return Some(block);
    };
    // Cross-dialect translation lane: an Anthropic-shape `document` block
    // nested inside a tool result. Drop rather than forward -- OpenAI tool
    // message content admits only text and `image_url` elements, with no
    // document member at any nesting depth, so there is no wire slot to
    // translate onto. Baked seed verdict: it stands until this lane's own
    // wire evidence contradicts it, and it is not eligible for deletion
    // until then.
    // TRANSLATION-DROP: lane=openai-compat class=tool_result_document_unrepresentable test=inner_document_block_drops_and_warns
    if t == "document" {
        tally.document = true;
        drop_unrepresentable(
            id,
            "tool_result block",
            "document content block (no OpenAI equivalent)",
        );
        return None;
    }
    if is_unmodeled_tag(t) && matches!(lift.unmodeled, UnmodeledBlocks::Drop) {
        if let Some(translated) = tool_reference_as_text(&block) {
            tally.tool_reference_text = true;
            return Some(translated);
        }
        // Tool messages admit text only, and a strict host rejects the whole
        // request over a block written for another wire; the rest of the
        // result still ships.
        // TRANSLATION-DROP: lane=openai-compat class=tool_result_unknown_block_unrepresentable test=nested_tool_references_become_text_and_unmodeled_blocks_follow_the_request_wire
        tally.unmodeled_block = true;
        drop_unrepresentable(
            id,
            "tool_result block",
            &format!(
                "unmodeled `{}` content block (no OpenAI equivalent)",
                sanitize_for_log(t)
            ),
        );
        return None;
    }
    // TRANSLATION-DROP: structural -- a non-image recognized block, or an
    // unmodeled one a request written for this wire sent, rides through with
    // only the Anthropic-only cache_control marker stripped, which the
    // top-level content lift's own strip site owns; the caller's inline-media
    // check still applies to it.
    if t != "image" {
        return Some(strip_cache_control(block));
    }
    // TRANSLATION-DROP: structural -- an image block with no `source` object at
    // all is not an image this egress can be said to have translated; it rides
    // through for the upstream to reject, matching pre-existing behavior.
    let Some(source) = obj.get("source").and_then(|v| v.as_object()) else {
        return Some(strip_cache_control(block));
    };
    let url = match source.get("type").and_then(|v| v.as_str()) {
        Some("base64") => {
            let media_type = source
                .get("media_type")
                .and_then(|v| v.as_str())
                .unwrap_or("application/octet-stream");
            let data = source.get("data").and_then(|v| v.as_str()).unwrap_or("");
            format!("data:{media_type};base64,{data}")
        }
        Some("url") => {
            // Cross-dialect translation lane: a nested image block whose
            // `source` claims the url form but carries no `url`. Drop rather
            // than forward -- `image_url.url` is the only carrier and it is
            // mandatory, so there is nothing to put in it. Same seed status
            // as the unsupported-source arm below.
            // TRANSLATION-DROP: lane=openai-compat class=tool_result_image_source_unrepresentable test=inner_image_url_missing_url_drops_and_warns
            if let Some(u) = source.get("url").and_then(|v| v.as_str()) {
                u.to_string()
            } else {
                tally.image_source = true;
                drop_unrepresentable(
                    id,
                    "tool_result block",
                    "image block with url source missing `url`",
                );
                return None;
            }
        }
        // Cross-dialect translation lane: a nested image block whose `source`
        // is neither the base64 nor the url form. Drop rather than forward --
        // OpenAI's nested image carrier is `image_url.url` and an
        // unrecognized source yields no URL to build, so forwarding the raw
        // Anthropic block would 400 the whole request over one element.
        // Baked seed verdict: it stands until this lane's own wire evidence
        // contradicts it, and it is not eligible for deletion until then.
        // TRANSLATION-DROP: lane=openai-compat class=tool_result_image_source_unrepresentable test=inner_image_unknown_source_drops_and_warns
        _ => {
            tally.image_source = true;
            drop_unrepresentable(
                id,
                "tool_result block",
                "image block with unsupported source shape (expected base64 or url)",
            );
            return None;
        }
    };
    Some(serde_json::json!({
        "type": "image_url",
        "image_url": {"url": url}
    }))
}

/// Strip the Anthropic-only `cache_control` field from a content block,
/// mirroring the top-level strip in `content.rs`. Non-object blocks pass
/// through unchanged.
fn strip_cache_control(mut block: Value) -> Value {
    if let Some(obj) = block.as_object_mut() {
        obj.remove("cache_control");
    }
    block
}

#[cfg(test)]
#[path = "tool_result_tests.rs"]
mod tests;
