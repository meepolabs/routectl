//! Canonical `ChatResponse` -> OpenAI Responses non-stream `response`
//! object.
//!
//! This is the EXACT INVERSE of the openai-responses egress response
//! PARSER (`routectl_providers::openai_responses::response::translate`):
//! the egress reads an upstream Responses body into canonical, this
//! renders a canonical `ChatResponse` back into the Responses wire body
//! a Codex / OpenAI-SDK client deserializes.
//!
//! Top-level shape: `{object:"response", id, created_at, model, status,
//! output[], usage}`.
//!
//! `status` + `incomplete_details` invert `map_finish_reason`:
//!
//! ```text
//! stop / tool_calls -> "completed"
//! length            -> "incomplete" + reason "max_output_tokens"
//! pause_turn        -> "incomplete" + reason "pause_turn"
//! refusal           -> "incomplete" + reason "refusal"
//! content_filter    -> "incomplete" + reason "content_filter"
//! error             -> "failed"
//! unknown / None    -> "completed" (a normal finished turn)
//! ```
//!
//! [`reply_ending`] also reads the Claude and Bedrock stop reasons that reach
//! this render as the upstream wrote them.
//!
//! `output[]` items render in arrival order from the first choice's
//! message:
//!
//! ```text
//! reasoning_details    -> `reasoning` item(s) grouped by id
//! assistant text       -> `message` item with `output_text` blocks
//! refusal part         -> `refusal` block on the message item
//! forward-compat Other -> top-level `{type, ...extras}` output item
//! tool_calls           -> one `function_call` item each
//! ```
//!
//! A forward-compat Other is an upstream output item the egress did not
//! model (e.g. `custom_tool_call`), so it goes back to the top level where
//! the upstream had it: a client's message content type set is closed,
//! while its output item set tolerates unknown types. A Claude reply whose web
//! searches or citations were converted is rendered in the order it was
//! written: a message item, the search, a message item.
//!
//! `usage` inverts `translate_usage`:
//!
//! ```text
//! prompt_tokens           -> input_tokens
//! completion_tokens       -> output_tokens
//! total_tokens            -> total_tokens
//! cache_read_input_tokens -> input_tokens_details.cached_tokens
//! reasoning_tokens        -> output_tokens_details.reasoning_tokens
//! ```
//!
//! A response parsed from a Responses upstream also carries the members
//! canonical does not model: top-level members and `message` /
//! `function_call` output item members on the envelope with those of the
//! message items' parts (`annotations` included), and usage members
//! (each details object whole) on the usage. Only this render emits them,
//! after every typed key, and a typed key always wins, even when the render
//! omits its value.
//!
//! Reasoning reconstruction mirrors the egress request-side replay
//! (`messages.rs::lift_reasoning_details`) so a round-trip is stable:
//! details are grouped by `id`; the FIRST Encrypted detail per id is the
//! item-level `encrypted_content` signature, any further Encrypted
//! details become inner `reasoning_encrypted` content blocks.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use routectl_core::wire_check::{EditKind, EditSite, IngressDialect, WirePath};
use routectl_core::{
    ChatResponse, ContentPart, KnownContentPart, Message, MessageContent, ReasoningDetail,
    ReasoningDetailKind, ResponsesItemMembers, ResponsesMessageItem, ResponsesMessagePart, Result,
    nearest_openai_finish_reason, renders_reasoning_format, renders_unknowns, shown_reasoning_text,
};

use routectl_providers::openai_responses::{
    OUTPUT_FUNCTION_CALL_ITEM_KEYS, OUTPUT_MESSAGE_ITEM_KEYS, OUTPUT_REASONING_ITEM_KEYS,
    OUTPUT_TEXT_PART_KEYS,
};

use super::claude_reasoning;
use crate::ingress::{ResponseEdits, join_text_kept_apart};

/// Render a canonical `ChatResponse` into a Responses `response` object.
#[cfg(test)]
pub(super) fn render_responses_response(resp: ChatResponse) -> Result<Value> {
    render_responses_response_declared(resp, &BTreeMap::new(), &mut ResponseEdits::default())
}

/// Render a canonical `ChatResponse` into a Responses `response` object,
/// stamping each returned call with its namespace from `tool_namespaces`
/// and declaring into `edits` every response edit the render makes on
/// purpose.
pub(super) fn render_responses_response_declared(
    mut resp: ChatResponse,
    tool_namespaces: &BTreeMap<String, String>,
    edits: &mut ResponseEdits,
) -> Result<Value> {
    let meta = resp.upstream_meta.as_ref();
    let is_converted = meta.is_some_and(routectl_core::UpstreamMeta::converted_search);
    if !is_converted {
        join_text_kept_apart(&mut resp);
    }
    let message_item_id = resp
        .upstream_meta
        .as_ref()
        .and_then(|meta| meta.responses_message_item_id())
        .map(str::to_string);
    let carries_unknowns = renders_unknowns(IngressDialect::Responses, resp.upstream_meta.as_ref());
    let envelope = resp
        .upstream_meta
        .as_ref()
        .and_then(|meta| meta.openai_responses.as_ref())
        .filter(|_| carries_unknowns);
    let message_items = envelope.map_or(&[][..], |envelope| &envelope.message_items);
    let no_item_members = ResponsesItemMembers::default();
    let item_members = envelope.map_or(&no_item_members, |envelope| &envelope.item_members);
    let mut body = Map::new();
    body.insert("object".into(), Value::String("response".into()));
    body.insert("id".into(), Value::String(resp.id));
    body.insert("created_at".into(), json!(resp.created));
    body.insert("model".into(), Value::String(resp.model));

    let first = resp.choices.first();
    let finish_reason = first.and_then(|c| c.finish_reason.as_deref());

    declare_status_rebuild(finish_reason, edits);
    let ending = reply_ending(finish_reason);
    declare_error_omission(ending.status, edits);
    body.insert("status".into(), Value::String(ending.status.into()));
    if let Some(details) = ending.incomplete_details() {
        body.insert("incomplete_details".into(), details);
    }

    let output = first
        .map(|c| {
            build_output(
                &c.message,
                is_converted,
                message_item_id.as_deref(),
                message_items,
                item_members,
                tool_namespaces,
                edits,
            )
        })
        .unwrap_or_default();
    body.insert("output".into(), Value::Array(output));

    if let Some(u) = resp.usage.as_ref() {
        let carried = if carries_unknowns {
            &u.extras
        } else {
            &Map::new()
        };
        body.insert("usage".into(), render_usage(u, carried));
    }

    if let Some(envelope) = envelope {
        merge_unreserved(&mut body, &envelope.extras, RESERVED_TOP_LEVEL);
    }

    Ok(Value::Object(body))
}

/// Add the upstream response's unmodeled top-level `members` to `body`, a
/// rendered `response` object, after its own members.
pub(super) fn with_response_members(mut body: Value, members: &Map<String, Value>) -> Value {
    if let Some(obj) = body.as_object_mut() {
        merge_unreserved(obj, members, RESERVED_TOP_LEVEL);
    }
    body
}

/// Top-level names this render owns, whether or not it emits them.
const RESERVED_TOP_LEVEL: &[&str] = &[
    "object",
    "id",
    "created_at",
    "model",
    "status",
    "incomplete_details",
    "error",
    "output",
    "usage",
];

/// `usage` names this render owns, whether or not it emits them. The two
/// details objects are merged member by member instead.
const RESERVED_USAGE: &[&str] = &[
    "input_tokens",
    "output_tokens",
    "total_tokens",
    INPUT_TOKENS_DETAILS,
    OUTPUT_TOKENS_DETAILS,
];

/// `message` item names this render owns, whether or not it emits them:
/// the same list the egress leaves out of the item's carried members.
const RESERVED_MESSAGE_ITEM: &[&str] = OUTPUT_MESSAGE_ITEM_KEYS;

/// `output_text` part names this render owns: what [`output_text_block`]
/// writes. Of these the egress carries only non-empty `annotations`, which
/// fill a list the render left empty.
pub(super) const RESERVED_OUTPUT_TEXT_PART: &[&str] = OUTPUT_TEXT_PART_KEYS;

const MESSAGE: &str = "message";
const URL_CITATION: &str = "url_citation";
pub(super) const ANNOTATIONS: &str = "annotations";

/// The `output_text` part type.
const OUTPUT_TEXT: &str = "output_text";

/// `function_call` item names this render owns, whether or not it emits
/// them. The upstream item's `id` and `status` are not among them: the
/// render writes neither, so they come back as carried members.
const RESERVED_FUNCTION_CALL_ITEM: &[&str] = OUTPUT_FUNCTION_CALL_ITEM_KEYS;

/// `reasoning` item names this render owns, whether or not it emits them.
/// The upstream item's `status` is not among them: the render writes none.
const RESERVED_REASONING_ITEM: &[&str] = OUTPUT_REASONING_ITEM_KEYS;

const REASONING_CONTENT: &str = "content";

const INPUT_TOKENS_DETAILS: &str = "input_tokens_details";
const OUTPUT_TOKENS_DETAILS: &str = "output_tokens_details";
const CACHED_TOKENS: &str = "cached_tokens";
const REASONING_TOKENS: &str = "reasoning_tokens";

/// Add each `carried` member to `target` unless `target` already has it or
/// `reserved` names it.
fn merge_unreserved(
    target: &mut Map<String, Value>,
    carried: &Map<String, Value>,
    reserved: &[&str],
) {
    for (key, value) in carried {
        if !reserved.contains(&key.as_str()) {
            target.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

// ---------------------------------------------------------------------------
// status + incomplete_details (inverse of map_finish_reason)
// ---------------------------------------------------------------------------

/// How a reply ended, as a Responses client reads it. Clients read the end
/// of a stream by the event's name, so it always follows the status.
pub(super) struct ReplyEnding {
    pub(super) status: &'static str,
    incomplete_reason: Option<&'static str>,
    /// The event that ends a stream.
    pub(super) event: &'static str,
}

impl ReplyEnding {
    const COMPLETED: Self = Self {
        status: "completed",
        incomplete_reason: None,
        event: "response.completed",
    };
    const FAILED: Self = Self {
        status: FAILED_STATUS,
        incomplete_reason: None,
        event: "response.failed",
    };

    const fn incomplete(reason: &'static str) -> Self {
        Self {
            status: "incomplete",
            incomplete_reason: Some(reason),
            event: "response.incomplete",
        }
    }

    pub(super) fn incomplete_details(&self) -> Option<Value> {
        self.incomplete_reason
            .map(|reason| json!({"reason": reason}))
    }
}

/// The ending a canonical `finish_reason` stands for, for whole replies and
/// streams alike. Inverse of the egress `map_finish_reason`. The Claude and
/// Bedrock parsers pass a stop reason they do not map through as it is, and
/// so does the Responses parser an unknown incomplete reason: one with no
/// near OpenAI reason reads as completed.
pub(super) fn reply_ending(finish_reason: Option<&str>) -> ReplyEnding {
    let Some(reason) = finish_reason else {
        return ReplyEnding::COMPLETED;
    };
    match reason {
        REFUSED => ReplyEnding::incomplete(REFUSED),
        PAUSED => ReplyEnding::incomplete(PAUSED),
        _ => match nearest_openai_finish_reason(reason).unwrap_or(reason) {
            LENGTH => ReplyEnding::incomplete("max_output_tokens"),
            "content_filter" => ReplyEnding::incomplete("content_filter"),
            "error" => ReplyEnding::FAILED,
            _ => ReplyEnding::COMPLETED,
        },
    }
}

/// The canonical finish reasons of a reply the upstream itself completed.
const COMPLETED_FINISH_REASONS: [&str; 2] = ["stop", "tool_calls"];

/// `status` and `incomplete_details` are rebuilt from the canonical finish
/// reason, not carried: a reason the render has no ending for becomes
/// `"completed"`, one it reads as another is written under that name, and an
/// `incomplete_details` the rebuild does not produce (an upstream `null`, or
/// a reason the finish reason could not name) is withheld.
pub(super) fn declare_status_rebuild(finish_reason: Option<&str>, edits: &mut ResponseEdits) {
    let ending = reply_ending(finish_reason);
    let is_completed =
        finish_reason.is_some_and(|reason| COMPLETED_FINISH_REASONS.contains(&reason));
    if ending.status == ReplyEnding::COMPLETED.status && !is_completed {
        edits.declare(
            EditSite::ResponsesStatusRewrite,
            "/status",
            EditKind::Rewrite,
        );
    }
    if ending.incomplete_reason.is_none() {
        edits.declare(
            EditSite::ResponsesStatusRewrite,
            "/incomplete_details",
            EditKind::Remove,
        );
    } else if finish_reason != Some(LENGTH) && finish_reason != ending.incomplete_reason {
        edits.declare(
            EditSite::ResponsesStatusRewrite,
            "/incomplete_details/reason",
            EditKind::Rewrite,
        );
    }
}

/// The render never writes `error` on a complete response: an upstream
/// response that failed reaches no render, since the provider turns it
/// into an error. The `error` member (an upstream's `null`) is declared
/// withheld whenever the status is not `failed`; a canonical response
/// that maps to `failed` gets no `error` and no declaration.
pub(super) fn declare_error_omission(status: &str, edits: &mut ResponseEdits) {
    if status != FAILED_STATUS {
        edits.declare(EditSite::ResponsesStatusRewrite, "/error", EditKind::Remove);
    }
}

const FAILED_STATUS: &str = "failed";

/// The canonical finish reason of a reply cut at a token limit.
const LENGTH: &str = "length";

/// Claude's stop reason for a turn it paused, as the canonical finish reason
/// and as the reason the reply is incomplete.
const PAUSED: &str = "pause_turn";

/// Claude's stop reason for a turn it refused, as the canonical finish reason
/// and as the reason the reply is incomplete. The reason is routectl's own,
/// not one OpenAI defines: Codex sends a turn that ends with `content_filter`
/// again, and a refused one would be refused again.
const REFUSED: &str = "refusal";

// ---------------------------------------------------------------------------
// output[] (inverse of walk_output)
// ---------------------------------------------------------------------------

/// Build the `output[]` array from a canonical assistant `Message`.
/// Order: reasoning items, then a message item (text + refusal blocks),
/// then one top-level item per forward-compat Other part, then one
/// function_call item per tool_call. With `in_order`, for a reply whose
/// searches or citations were converted from another format, a new message
/// item starts after each unmodeled item instead. With `message_items`, those
/// of a Responses upstream, there is one message item for each. Otherwise the
/// one message item carries `message_item_id` when the upstream supplied one.
fn build_output(
    msg: &Message,
    in_order: bool,
    message_item_id: Option<&str>,
    message_items: &[ResponsesMessageItem],
    item_members: &ResponsesItemMembers,
    tool_namespaces: &BTreeMap<String, String>,
    edits: &mut ResponseEdits,
) -> Vec<Value> {
    let mut output: Vec<Value> = Vec::new();

    if !(in_order && holds_thinking(&msg.content)) {
        output.extend(
            build_reasoning_items(&msg.reasoning_details)
                .into_iter()
                .map(|item| with_reasoning_members(item, item_members)),
        );
    }

    if in_order {
        for item in build_items_in_order(msg) {
            if item["type"] == MESSAGE {
                declare_message_item_status(output.len(), edits);
            }
            output.push(item);
        }
    } else {
        let items = split_message_items(msg, message_items, item_members).unwrap_or_else(|| {
            let item = build_message_item(&msg.content, msg.refusal.as_deref(), message_item_id);
            item.map(|item| {
                with_message_members(item, item_members.message_members(None, message_item_id))
            })
            .into_iter()
            .collect()
        });
        for item in items {
            declare_message_item_status(output.len(), edits);
            output.push(item);
        }
    }

    if !in_order {
        output.extend(build_unmodeled_items(&msg.content));
    }
    for item in build_function_call_items(msg) {
        let item = stamp_namespace(item, tool_namespaces);
        let item = with_function_call_members(item, item_members);
        if item.get("namespace").is_some() {
            declare_namespace_stamp(output.len(), edits);
        }
        output.push(item);
    }

    output
}

/// The content of `msg` as the upstream's message `items`, each with its own
/// id, parts and carried members. `None` when there are none, or when they do
/// not account for exactly this content. An item with no part, and an empty
/// part of an answer that is text alone, are left out, as a stream leaves them
/// out: the client sends back what it gets, and Claude refuses empty text.
fn split_message_items(
    msg: &Message,
    items: &[ResponsesMessageItem],
    item_members: &ResponsesItemMembers,
) -> Option<Vec<Value>> {
    if items.is_empty() || msg.refusal.is_some() {
        return None;
    }
    let is_text_alone = matches!(msg.content, MessageContent::Text(_));
    let blocks = build_content_blocks(&msg.content);
    let (texts, refusals): (Vec<_>, Vec<_>) = blocks.into_iter().partition(is_output_text);
    let text: String = texts
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect();
    let mut text = text.as_str();
    let mut refusals = refusals.into_iter();
    let mut split = Vec::with_capacity(items.len());
    for item in items {
        let mut content = Vec::with_capacity(item.parts.len());
        for (index, part) in &item.parts {
            content.push(match part {
                ResponsesMessagePart::Text { len: 0 } if is_text_alone => continue,
                ResponsesMessagePart::Text { len } => {
                    let (own, rest) = text.split_at_checked(*len)?;
                    text = rest;
                    let members = item_members.message_parts.get(&(item.key.clone(), *index));
                    with_part_members(output_text_block(own, Vec::new()), members)
                }
                ResponsesMessagePart::Refusal => refusals.next()?,
                _ => return None,
            });
        }
        if content.is_empty() {
            continue;
        }
        let id = item.id.as_deref();
        split.push(with_message_members(
            message_item(id, "completed", content),
            item_members.message_members(Some(&item.key), id),
        ));
    }
    (text.is_empty() && refusals.next().is_none()).then_some(split)
}

/// `item`, a `message` output item, with the `members` carried for it added
/// after its own.
pub(super) fn with_message_members(item: Value, members: Option<&Map<String, Value>>) -> Value {
    with_members(item, members, RESERVED_MESSAGE_ITEM)
}

/// `part`, an `output_text` part whose text is exactly one upstream part, with
/// the `members` carried for that part added after its own. Carried
/// `annotations` fill only an empty list: converted citations win.
pub(super) fn with_part_members(part: Value, members: Option<&Map<String, Value>>) -> Value {
    let mut part = with_members(part, members, RESERVED_OUTPUT_TEXT_PART);
    let carried = members.and_then(|members| members.get(ANNOTATIONS));
    if let (Some(carried @ Value::Array(_)), Some(own)) = (carried, part.get_mut(ANNOTATIONS))
        && own.as_array().is_some_and(Vec::is_empty)
    {
        own.clone_from(carried);
    }
    part
}

fn is_output_text(part: &Value) -> bool {
    part.get("type").and_then(Value::as_str) == Some(OUTPUT_TEXT)
}

/// `item`, a `function_call` output item, with the members `item_members`
/// carries for its `call_id` added after its own.
pub(super) fn with_function_call_members(
    item: Value,
    item_members: &ResponsesItemMembers,
) -> Value {
    let call_id = item
        .get("call_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let members = item_members.function_call.get(call_id);
    with_members(item, members, RESERVED_FUNCTION_CALL_ITEM)
}

/// `item`, a `reasoning` output item, with the members `item_members`
/// carries for its `id` added after its own. A carried empty `content`
/// array is restored when the item has none of its own: the render builds
/// `content` only from reasoning text, so an item the upstream sent with
/// an empty one would otherwise reach the client without it.
pub(super) fn with_reasoning_members(item: Value, item_members: &ResponsesItemMembers) -> Value {
    let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
    let members = item_members.reasoning.get(id);
    let mut item = with_members(item, members, RESERVED_REASONING_ITEM);
    let empty_content = members
        .and_then(|m| m.get(REASONING_CONTENT))
        .filter(|content| content.as_array().is_some_and(Vec::is_empty));
    if let (Some(content), Some(obj)) = (empty_content, item.as_object_mut()) {
        obj.entry(REASONING_CONTENT)
            .or_insert_with(|| content.clone());
    }
    item
}

fn with_members(mut item: Value, members: Option<&Map<String, Value>>, reserved: &[&str]) -> Value {
    if let (Some(members), Some(obj)) = (members, item.as_object_mut()) {
        merge_unreserved(obj, members, reserved);
    }
    item
}

/// A `message` output item's `status` comes from the render's own item
/// lifecycle, not from the upstream item, which canonical does not carry.
pub(super) fn declare_message_item_status(output_index: usize, edits: &mut ResponseEdits) {
    edits.declare_at(
        EditSite::ResponsesStatusRewrite,
        || {
            WirePath::root()
                .child("output")
                .index(output_index)
                .child("status")
        },
        EditKind::Rewrite,
    );
}

/// Build a single `message` output item from the canonical message
/// content and optional refusal string. Returns None when there is no
/// renderable content (a pure tool-call or pure-reasoning turn emits no
/// message item). Plain text becomes an `output_text` block; a
/// `refusal` Other or the canonical `msg.refusal` string become a
/// `refusal` block; any other Other is left to [`build_unmodeled_items`].
fn build_message_item(
    content: &MessageContent,
    refusal: Option<&str>,
    id: Option<&str>,
) -> Option<Value> {
    let mut blocks = build_content_blocks(content);
    if let Some(r) = refusal {
        blocks.push(json!({"type": "refusal", "refusal": r}));
    }
    if blocks.is_empty() {
        return None;
    }
    Some(message_item(id, "completed", blocks))
}

/// A `message` output item with the given lifecycle `status` and content
/// blocks. `id` is emitted only when the upstream supplied one.
pub(super) fn message_item(id: Option<&str>, status: &str, content: Vec<Value>) -> Value {
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("message".into()));
    if let Some(id) = id {
        obj.insert("id".into(), Value::String(id.to_string()));
    }
    obj.insert("role".into(), Value::String("assistant".into()));
    obj.insert("status".into(), Value::String(status.into()));
    obj.insert("content".into(), Value::Array(content));
    Value::Object(obj)
}

fn build_content_blocks(content: &MessageContent) -> Vec<Value> {
    match content {
        MessageContent::Text(t) => text_blocks(t),
        MessageContent::Null => Vec::new(),
        MessageContent::Parts(parts) => parts.iter().filter_map(content_block_from_part).collect(),
    }
}

fn text_blocks(text: &str) -> Vec<Value> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![output_text_block(text, Vec::new())]
    }
}

/// Translate one canonical `ContentPart` into a Responses message content
/// block. Text -> `output_text`; the `refusal` Other -> `refusal`; any
/// other Other is skipped here (it renders as a top-level item); ToolUse
/// parts are skipped here (they surface as `function_call` output items,
/// matching how the egress parsed function_call into both tool_calls and
/// a ToolUse part -- the renderer uses tool_calls as the source of truth
/// to avoid emitting the call twice).
fn content_block_from_part(part: &ContentPart) -> Option<Value> {
    match part {
        ContentPart::Known(KnownContentPart::Text { text, .. }) => {
            Some(output_text_block(text, Vec::new()))
        }
        ContentPart::Known(_) => None,
        ContentPart::Other {
            type_tag, extras, ..
        } if type_tag == "refusal" => {
            let refusal = extras
                .get("refusal")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(json!({"type": "refusal", "refusal": refusal}))
        }
        ContentPart::Other { .. } => None,
    }
}

/// Every non-`refusal` `ContentPart::Other`, in arrival order, as a
/// top-level output item.
fn build_unmodeled_items(content: &MessageContent) -> Vec<Value> {
    let MessageContent::Parts(parts) = content else {
        return Vec::new();
    };
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Other {
                type_tag, extras, ..
            } if type_tag != "refusal" => Some(other_item(type_tag, extras)),
            _ => None,
        })
        .collect()
}

/// `citation`, whose span counts from the start of its block, for a block that
/// starts `offset` characters into its part. It holds OpenAI's own members and
/// no other: a client sends the entry back.
pub(super) fn citation_at(citation: &Value, offset: usize) -> Value {
    let placed = |key: &str| {
        let within = citation[key].as_u64().unwrap_or_default();
        within.saturating_add(offset as u64)
    };
    json!({"type": URL_CITATION, "url": citation["url"], "title": citation["title"],
           "start_index": placed("start_index"), "end_index": placed("end_index")})
}

/// Whether `content` says where the thinking of its reply stood.
fn holds_thinking(content: &MessageContent) -> bool {
    matches!(content, MessageContent::Parts(parts) if parts.iter().any(is_thinking))
}

const fn is_thinking(part: &ContentPart) -> bool {
    matches!(
        part,
        ContentPart::Known(
            KnownContentPart::Thinking { .. } | KnownContentPart::RedactedThinking { .. }
        )
    )
}

/// The message and unmodeled items of `msg` in arrival order. Text with no
/// item between it is one `output_text` part, as a stream sends it. Each
/// thinking part stands for the next reasoning detail; its item goes where a
/// stream sends it, after the message it interrupts.
fn build_items_in_order(msg: &Message) -> Vec<Value> {
    let MessageContent::Parts(parts) = &msg.content else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut message = MessageInOrder::default();
    let renders_thinking = claude_reasoning::renders(&msg.reasoning_details);
    let mut details = msg.reasoning_details.iter();
    for part in parts {
        match part {
            part if is_thinking(part) => {
                let detail = details.next().filter(|_| renders_thinking);
                let item = detail.and_then(claude_reasoning::item);
                if message.text.is_empty() {
                    items.extend(item);
                } else {
                    message.after.extend(item);
                }
            }
            ContentPart::Known(KnownContentPart::Text {
                text: more,
                citations,
                ..
            }) => {
                let offset = message.chars;
                let cited = citations.as_ref().and_then(Value::as_array);
                let placed = cited
                    .into_iter()
                    .flatten()
                    .map(|citation| citation_at(citation, offset));
                message.annotations.extend(placed);
                message.text.push_str(more);
                message.chars += more.chars().count();
            }
            ContentPart::Other {
                type_tag, extras, ..
            } => {
                std::mem::take(&mut message).close(&mut items);
                items.push(other_item(type_tag, extras));
            }
            ContentPart::Known(_) => {}
        }
    }
    message.close(&mut items);
    items
}

/// The message item [`build_items_in_order`] is writing.
#[derive(Default)]
struct MessageInOrder {
    text: String,
    chars: usize,
    annotations: Vec<Value>,
    /// The reasoning items that arrived inside it.
    after: Vec<Value>,
}

impl MessageInOrder {
    fn close(self, items: &mut Vec<Value>) {
        if !self.text.is_empty() {
            let block = output_text_block(&self.text, self.annotations);
            items.push(message_item(None, "completed", vec![block]));
        }
        items.extend(self.after);
    }
}

/// `output_text` content block. `annotations` is required by the
/// Responses wire shape (`ResponsesOutputContent::OutputText` always
/// deserializes it via `#[serde(default)]`), so an empty array is written too.
pub(super) fn output_text_block(text: &str, annotations: Vec<Value>) -> Value {
    json!({"type": OUTPUT_TEXT, "text": text, "annotations": annotations})
}

/// Re-emit a forward-compat `ContentPart::Other` as a Responses output
/// item, lifting the `type_tag` back onto `type` and spreading the verbatim
/// extras. Inverse of the egress `split_other_value`.
fn other_item(type_tag: &str, extras: &Map<String, Value>) -> Value {
    let mut obj = extras.clone();
    obj.insert("type".into(), Value::String(type_tag.to_string()));
    Value::Object(obj)
}

/// Build one `function_call` output item per OpenAI-shape tool_call. The
/// canonical tool_call shape is `{id, type:"function", function:{name,
/// arguments}}` (arguments is a JSON string); the Responses item is
/// `{type:"function_call", call_id, name, arguments}`. Inverse of the
/// egress, which built tool_calls from FunctionCall items.
fn build_function_call_items(msg: &Message) -> Vec<Value> {
    let Some(tool_calls) = msg.tool_calls.as_ref() else {
        return Vec::new();
    };
    tool_calls.iter().map(function_call_item).collect()
}

/// The upstream function call carries no `namespace`; the render adds the
/// one the client declared the tool in, so the client resolves the call.
pub(super) fn declare_namespace_stamp(output_index: usize, edits: &mut ResponseEdits) {
    edits.declare_at(
        EditSite::ResponsesNamespaceStamp,
        || {
            WirePath::root()
                .child("output")
                .index(output_index)
                .child("namespace")
        },
        EditKind::Add,
    );
}

/// Add `namespace` to a `function_call` item whose name `tool_namespaces`
/// maps; any other item is returned unchanged.
pub(super) fn stamp_namespace(
    mut item: Value,
    tool_namespaces: &BTreeMap<String, String>,
) -> Value {
    let namespace = item
        .get("name")
        .and_then(Value::as_str)
        .and_then(|name| tool_namespaces.get(name))
        .cloned();
    if let (Some(namespace), Some(obj)) = (namespace, item.as_object_mut()) {
        obj.insert("namespace".into(), Value::String(namespace));
    }
    item
}

pub(super) fn function_call_item(tc: &Value) -> Value {
    let call_id = tc.get("id").and_then(Value::as_str).unwrap_or_default();
    let func = tc.get("function");
    let name = func
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let arguments = func
        .and_then(|f| f.get("arguments"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    json!({
        "type": "function_call",
        "call_id": call_id,
        "name": name,
        "arguments": arguments,
    })
}

// ---------------------------------------------------------------------------
// reasoning items (inverse of the egress reasoning walk + lift_reasoning_details)
// ---------------------------------------------------------------------------

/// Bookkeeping for one Responses `reasoning` item under construction,
/// grouped by the canonical detail `id`.
#[derive(Default)]
pub(super) struct ReasoningItemBuilder {
    summary: Vec<Value>,
    content: Vec<Value>,
    encrypted_content: Option<String>,
    /// The part the last summary or text detail went to, so the next
    /// detail of that same part joins it.
    last_part: Option<ReasoningPartKey>,
}

/// The vendor part a summary or text detail belongs to: its kind and its
/// detail index. Details carrying no index never share a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReasoningPartKey {
    Summary(u32),
    Text(u32),
}

impl ReasoningPartKey {
    /// The part `d` belongs to, when it is a summary or text detail with
    /// an index.
    pub(super) fn of(d: &ReasoningDetail) -> Option<Self> {
        match d.kind {
            ReasoningDetailKind::Summary => d.index.map(Self::Summary),
            ReasoningDetailKind::Text => d.index.map(Self::Text),
            _ => None,
        }
    }
}

/// One `reasoning` output item in first-seen order: a group still
/// collecting details under its `id`, or a Claude thinking item already
/// rendered.
enum ReasoningSlot {
    Group(Option<String>),
    Claude(Value),
}

/// Reconstruct `reasoning` output items from canonical `reasoning_details`.
/// Details of a format this render takes (`renders_reasoning_format`) group by
/// `id`, preserving first-seen order; a signed Claude thinking detail renders as an item of its own (see
/// `claude_reasoning`), unless the reply carries redacted thinking. Any
/// other foreign-format detail is skipped: it would not deserialize into
/// the Responses reasoning shape.
///
/// Per-id reconstruction mirrors `messages.rs::lift_reasoning_details`:
///   - Summary  -> `summary[] { type:"summary_text", text }`
///   - Text     -> `content[] { type:"reasoning_text", text }`
///   - Encrypted: the FIRST per id becomes the item-level
///     `encrypted_content` signature; any further Encrypted detail
///     becomes an inner `content[] { type:"reasoning_encrypted",
///     encrypted_content }` block so no signature is lost.
fn build_reasoning_items(details: &[ReasoningDetail]) -> Vec<Value> {
    let claude_renders = claude_reasoning::renders(details);
    let mut order: Vec<ReasoningSlot> = Vec::new();
    let mut groups: std::collections::HashMap<Option<String>, ReasoningItemBuilder> =
        std::collections::HashMap::new();

    for d in details {
        if claude_reasoning::is_claude(d) {
            if let Some(item) = claude_reasoning::item(d).filter(|_| claude_renders) {
                order.push(ReasoningSlot::Claude(item));
            }
            continue;
        }
        if !renders_reasoning_format(IngressDialect::Responses, d.format.as_deref()) {
            continue;
        }
        let key = d.id.clone();
        if !groups.contains_key(&key) {
            order.push(ReasoningSlot::Group(key.clone()));
        }
        let group = groups.entry(key).or_default();
        accumulate_reasoning_detail(group, d);
    }

    order
        .into_iter()
        .map(|slot| match slot {
            ReasoningSlot::Group(key) => {
                let group = groups.remove(&key).expect("recorded in order");
                reasoning_item(key, group)
            }
            ReasoningSlot::Claude(item) => item,
        })
        .collect()
}

/// The text of `d`, of a format this render takes, that the client is shown
/// in a reasoning item. Claude details render through `claude_reasoning`.
pub(super) fn shown_text(d: &ReasoningDetail) -> Option<&str> {
    let client = IngressDialect::Responses;
    shown_reasoning_text(client, &d.kind, d.format.as_deref(), &d.payload, false)
}

pub(super) fn accumulate_reasoning_detail(group: &mut ReasoningItemBuilder, d: &ReasoningDetail) {
    let part = ReasoningPartKey::of(d);
    let joins = part.is_some() && part == group.last_part;
    match d.kind {
        ReasoningDetailKind::Summary => {
            if let Some(text) = shown_text(d) {
                push_part(&mut group.summary, "summary_text", text, joins);
                group.last_part = part;
            }
        }
        ReasoningDetailKind::Text => {
            if let Some(text) = shown_text(d) {
                push_part(&mut group.content, "reasoning_text", text, joins);
                group.last_part = part;
            }
        }
        ReasoningDetailKind::Encrypted => {
            if let Some(sig) = d.payload.get("encrypted_content").and_then(Value::as_str) {
                if group.encrypted_content.is_none() {
                    group.encrypted_content = Some(sig.to_string());
                } else {
                    group
                        .content
                        .push(json!({"type": "reasoning_encrypted", "encrypted_content": sig}));
                    group.last_part = None;
                }
            }
        }
        // This egress's `reasoning` item has no slot for an
        // arbitrary shape -- summary/content/encrypted_content are
        // the complete set -- so an unrecognized kind contributes
        // nothing, the same as every arm above already does when its
        // own expected payload field is absent.
        ReasoningDetailKind::Other(_) => {}
    }
}

/// Append `text` to the last part of `parts` when `joins`, else push a new
/// part of `part_type`.
fn push_part(parts: &mut Vec<Value>, part_type: &str, text: &str, joins: bool) {
    if joins && let Some(Value::String(last)) = parts.last_mut().and_then(|p| p.get_mut("text")) {
        last.push_str(text);
        return;
    }
    parts.push(json!({"type": part_type, "text": text}));
}

/// Assemble a `reasoning` output item from a grouped builder. `id` is
/// emitted only when the canonical detail carried one (the egress's
/// stable upstream `rs_...` id); `encrypted_content` is emitted only when
/// a signature was present, matching the wire shape an SDK expects.
pub(super) fn reasoning_item(id: Option<String>, group: ReasoningItemBuilder) -> Value {
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("reasoning".into()));
    if let Some(id) = id {
        obj.insert("id".into(), Value::String(id));
    }
    obj.insert("summary".into(), Value::Array(group.summary));
    if !group.content.is_empty() {
        obj.insert("content".into(), Value::Array(group.content));
    }
    if let Some(sig) = group.encrypted_content {
        obj.insert("encrypted_content".into(), Value::String(sig));
    }
    Value::Object(obj)
}

// ---------------------------------------------------------------------------
// usage (inverse of translate_usage)
// ---------------------------------------------------------------------------

/// Render canonical `Usage` into the Responses `usage` object. Inverse of
/// the egress `translate_usage`: a details sub-object is emitted only when
/// its typed source field is present or `carried` holds that object, so
/// no empty details object is invented. `carried` holds the upstream usage
/// members to emit beside the typed counts; the caller passes an empty map
/// for a response this render may not carry members for.
pub(super) fn render_usage(u: &routectl_core::Usage, carried: &Map<String, Value>) -> Value {
    let mut obj = Map::new();
    obj.insert("input_tokens".into(), json!(u.prompt_tokens));
    insert_details(
        &mut obj,
        INPUT_TOKENS_DETAILS,
        (CACHED_TOKENS, u.cache_read_input_tokens),
        carried,
    );
    obj.insert("output_tokens".into(), json!(u.completion_tokens));
    insert_details(
        &mut obj,
        OUTPUT_TOKENS_DETAILS,
        (REASONING_TOKENS, u.reasoning_tokens),
        carried,
    );
    obj.insert("total_tokens".into(), json!(u.total_tokens));
    merge_unreserved(&mut obj, carried, RESERVED_USAGE);
    Value::Object(obj)
}

/// Insert the `name` details object: its typed count when present, then
/// the carried object's other members.
fn insert_details(
    usage: &mut Map<String, Value>,
    name: &str,
    (typed_key, typed): (&str, Option<u32>),
    carried: &Map<String, Value>,
) {
    let carried_details = match carried.get(name) {
        Some(Value::Object(members)) => Some(members),
        _ => None,
    };
    if typed.is_none() && carried_details.is_none() {
        return;
    }
    let mut details = Map::new();
    if let Some(count) = typed {
        details.insert(typed_key.into(), json!(count));
    }
    if let Some(members) = carried_details {
        merge_unreserved(&mut details, members, &[typed_key]);
    }
    usage.insert(name.into(), Value::Object(details));
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
