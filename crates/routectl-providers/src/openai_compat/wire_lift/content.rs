//! Lift Anthropic-shape content blocks inside `obj["messages"][].content`
//! to the OpenAI-compat wire shape.
//!
//! Walks the wire-form messages array (the body produced after
//! `serde_json::to_value(req)` then `dialect.apply_request`) and
//! rewrites:
//!
//!   {"type":"image", "source":{"type":"base64", "media_type", "data"}}
//!     -> {"type":"image_url", "image_url":{"url":`"data:<media_type>;base64,<data>"`}}
//!
//!   {"type":"image", "source":{"type":"url", "url":"..."}}
//!     -> {"type":"image_url", "image_url":{"url":"..."}}
//!
//!   {"type":"document", ...}
//!     -> warn + drop (no OpenAI chat-completions equivalent)
//!
//!   {"type":"tool_reference", "tool_name":"..."}
//!     -> {"type":"text", "text":"Tool reference: <tool_name>"} when the
//!        request came from another wire, declared once per request; a
//!        tool_reference whose `tool_name` is not a non-blank string takes
//!        the arm below.
//!
//!   {"type":"tool_addition", ...}   (any tag no canonical content part has)
//!     -> forwarded unchanged when the request was written for this wire
//!        (a Chat Completions client or a library caller); otherwise
//!        warn + drop, counted once per request.
//!
//! A message's own text part, in a request from another wire, loses its
//! `citations`, which has no Chat slot; counted and logged once per request.
//! Text inside a tool result is not covered.
//!
//! On a `role: "tool"` turn, a kept block holding inline media outside a
//! media slot (a `file` block's `file_data`, an untagged block) is replaced
//! by a text block holding the shared media placeholder and counted, since
//! the tool message carries text: the bytes never ride as text.
//!
//! A `role: "system"` turn whose every block this lift dropped (an
//! unmodeled block, a document, an image with an unsupported source) is
//! removed rather than shipped as `content: []`, whatever the request's
//! provenance, and the removal is declared. A turn whose parts array was
//! already empty is left alone. An assistant turn from another wire that lost
//! every block gets null content, and goes too when nothing else in it is
//! left to read ([`remove_emptied_turns`]). Logs and declarations name a
//! message by its index in the egress wire array this lift receives, before
//! any removal. That index can differ from the client's own index for the
//! same message when an ingress lifted system turns out of the body.
//!
//! Every other block (text, tool_use, tool_result, image_url, thinking,
//! redacted_thinking, and a known tag whose members failed to decode)
//! passes through unchanged. tool_use and tool_result are fixed up by the
//! dedicated lifts that run AFTER content (see wire_lift/mod.rs).
//!
//! When `content` is a string (legacy shape), no-op.

use serde_json::{Map, Value};
use tracing::debug;

use routectl_core::content_part::is_known_part_tag;
use routectl_core::wire_check::{EditKind, EditSite, WireTap};
use routectl_core::{ChatRequest, Result, sanitize_for_log};

use super::drop_unrepresentable;

/// Per-request record of which content-block drop classes fired, so the
/// process-wide counters are bumped once per REQUEST rather than once
/// per dropped block: a turn carrying three unrepresentable documents is
/// one drop event an operator should see, not three.
#[derive(Default)]
struct ContentDropTally {
    document: bool,
    image_source: bool,
    unmodeled_block: bool,
    tool_reference_text: bool,
    tool_media: bool,
    citations: bool,
}

impl ContentDropTally {
    /// Bump the `(openai-compat, class)` counters for whatever fired.
    /// Called exactly once per request from `lift`, which `lift_all`
    /// itself runs exactly once.
    fn flush(&self, id: &str, tap: Option<&WireTap>) {
        // TRANSLATION-DROP: lane=openai-compat class=citation_unrepresentable test=citations_on_history_text_go_out_on_their_own_wire_and_drop_counted_elsewhere
        if self.citations {
            debug!(
                provider = id,
                "openai-compat egress: dropping the citations of text parts; this format has none",
            );
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "citation_unrepresentable",
            );
        }
        if self.document {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "document_block_unrepresentable",
            );
        }
        if self.image_source {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "image_source_unrepresentable",
            );
        }
        if self.unmodeled_block {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "unknown_content_block_unrepresentable",
            );
            if let Some(tap) = tap {
                crate::wire_declare::declare(
                    tap,
                    EditSite::DialectFieldStrip,
                    "/messages/*/content/*",
                    EditKind::Remove,
                );
            }
        }
        if self.tool_media {
            crate::translation_drop_metrics::record_translation_drop(
                super::super::LANE,
                "tool_result_media_unrepresentable",
            );
        }
        if (self.tool_reference_text || self.tool_media)
            && let Some(tap) = tap
        {
            crate::wire_declare::declare(
                tap,
                EditSite::DialectFieldStrip,
                "/messages/*/content/*",
                EditKind::Rewrite,
            );
        }
    }
}

/// What this egress does with a content block whose tag no canonical part
/// has. Decided by `forwards_unknowns`, the same rule that gates carried
/// members on this lane: a library caller keeps forwarding here, while the
/// Responses egress drops a library caller's unmodeled parts.
#[derive(Clone, Copy)]
pub(super) enum UnmodeledBlocks {
    Forward,
    Drop,
}

impl UnmodeledBlocks {
    pub(super) fn for_request(req: &ChatRequest) -> Self {
        if super::super::carriers::emits_carriers(req) {
            Self::Forward
        } else {
            Self::Drop
        }
    }
}

/// What one pass over the messages needs besides the message itself.
struct LiftContext<'a> {
    id: &'a str,
    unmodeled: UnmodeledBlocks,
    tap: Option<&'a WireTap>,
}

/// Rewrite every message's content blocks, then bump the per-request drop
/// counters once for whatever classes fired.
pub fn lift(id: &str, obj: &mut Map<String, Value>, req: &ChatRequest) -> Result<()> {
    let ctx = LiftContext {
        id,
        unmodeled: UnmodeledBlocks::for_request(req),
        tap: crate::wire_declare::tap(req),
    };
    let mut tally = ContentDropTally::default();
    rewrite_messages(&ctx, obj, &mut tally);
    tally.flush(id, ctx.tap);
    Ok(())
}

fn rewrite_messages(
    ctx: &LiftContext<'_>,
    obj: &mut Map<String, Value>,
    tally: &mut ContentDropTally,
) {
    let Some(messages) = obj.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return;
    };
    let mut msg_idx = 0;
    messages.retain_mut(|msg| {
        let keep = rewrite_message(ctx, msg_idx, msg, tally);
        msg_idx += 1;
        keep
    });
}

/// Rewrite one message's content blocks in place. Returns whether the
/// message stays in the body.
fn rewrite_message(
    ctx: &LiftContext<'_>,
    msg_idx: usize,
    msg: &mut Value,
    tally: &mut ContentDropTally,
) -> bool {
    // TRANSLATION-DROP: structural -- a non-object messages entry has no
    // content array to walk; the entry itself rides on untouched.
    let Some(msg_obj) = msg.as_object_mut() else {
        return true;
    };
    let role = msg_obj.get("role").and_then(Value::as_str);
    let is_system_turn = role == Some("system");
    let is_tool_turn = role == Some("tool");
    let is_foreign_assistant_turn =
        role == Some("assistant") && matches!(ctx.unmodeled, UnmodeledBlocks::Drop);
    // TRANSLATION-DROP: structural -- a message with no content key has no
    // blocks to rewrite; the message rides on untouched.
    let Some(content_val) = msg_obj.get_mut("content") else {
        return true;
    };
    // String / null / non-array content -- nothing to do.
    // TRANSLATION-DROP: structural -- legacy string / null content carries no
    // blocks to rewrite and is emitted verbatim.
    let Some(parts) = content_val.as_array_mut() else {
        return true;
    };
    let had_parts = !parts.is_empty();
    rewrite_parts(ctx, msg_idx, parts, tally);
    if is_tool_turn {
        omit_tool_turn_media(ctx.id, msg_idx, parts, tally);
    }
    // TRANSLATION-DROP: structural -- a system turn whose every block was
    // dropped above is removed rather than shipped as `content: []`; the
    // loss is the blocks, already counted at their arm.
    if is_system_turn && had_parts && parts.is_empty() {
        if let Some(tap) = ctx.tap {
            crate::wire_declare::declare(
                tap,
                EditSite::DialectFieldStrip,
                format!("/messages/{msg_idx}"),
                EditKind::Remove,
            );
        }
        return false;
    }
    // What a call-only turn has for content. Whether the turn goes out at all
    // is settled by `remove_emptied_turns`, once its reasoning is.
    if is_foreign_assistant_turn && had_parts && parts.is_empty() {
        *content_val = Value::Null;
        return true;
    }
    // Strip Anthropic-only per-block `cache_control` from every
    // surviving part. The block-level warn path in
    // `request::check_dropped_anthropic_fields` was informational
    // only; the strip itself never happened, so a canonical
    // request with `cache_control` on any text / tool_use /
    // tool_result / thinking content block would emit the field
    // into the openai-compat wire body and 400 strict hosts.
    // Caught by `contract_egress::scenario_5_cache_control_positions::openai_compat_egress`.
    for (part_idx, part) in parts.iter_mut().enumerate() {
        if matches!(ctx.unmodeled, UnmodeledBlocks::Drop) {
            tally.citations |= strip_citations(ctx.tap, msg_idx, part_idx, part);
        }
        if let Some(obj) = part.as_object_mut()
            && obj.remove("cache_control").is_some()
            && let Some(tap) = ctx.tap
        {
            crate::wire_declare::declare(
                tap,
                EditSite::CacheMarkerStrip,
                format!("/messages/{msg_idx}/content/{part_idx}/cache_control"),
                EditKind::Remove,
            );
        }
    }
    true
}

/// Remove the `citations` of a text part, which Chat has no slot for. Returns
/// whether the part held any.
fn strip_citations(
    tap: Option<&WireTap>,
    msg_idx: usize,
    part_idx: usize,
    part: &mut Value,
) -> bool {
    let is_text = part.get("type").and_then(Value::as_str) == Some("text");
    let removed = part
        .as_object_mut()
        .filter(|_| is_text)
        .and_then(|part| part.remove("citations"));
    let Some(citations) = removed else {
        return false;
    };
    if let Some(tap) = tap {
        crate::wire_declare::declare(
            tap,
            EditSite::DialectFieldStrip,
            format!("/messages/{msg_idx}/content/{part_idx}/citations"),
            EditKind::Remove,
        );
    }
    citations.as_array().is_none_or(|held| !held.is_empty()) && !citations.is_null()
}

/// One assistant turn of the wire array [`lift`] receives.
pub struct AssistantTurn {
    index: usize,
    held_something: bool,
}

/// The assistant turns of `obj`, in order. Taken right before the lifts, for
/// [`remove_emptied_turns`]. `counts_reasoning` says that a turn which came
/// with `reasoning_details` alone held something too.
pub fn assistant_turns(obj: &Map<String, Value>, counts_reasoning: bool) -> Vec<AssistantTurn> {
    let has_entries = |msg: &Value, key: &str| {
        msg[key]
            .as_array()
            .is_some_and(|entries| !entries.is_empty())
    };
    let messages = obj.get("messages").and_then(Value::as_array);
    messages
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, msg)| is_assistant(msg))
        .map(|(index, msg)| AssistantTurn {
            index,
            held_something: has_entries(msg, "content")
                || (counts_reasoning && has_entries(msg, "reasoning_details")),
        })
        .collect()
}

/// Remove each assistant turn of a request from another wire that held
/// something and has no content left, nor anything else for the target to read. Runs
/// after the reasoning step: a turn whose reasoning was stripped has none
/// left. A request written for this wire keeps every turn.
///
/// `moved` holds the place, among the assistant turns, of each one whose
/// reasoning went out on a later turn: it held something too.
///
/// `received` is what [`assistant_turns`] read before the lifts. No lift and
/// no reasoning step adds, removes or reorders assistant turns, so the two
/// match in order, and each removal is declared at the index the turn had
/// then, as [`lift`] names it.
pub fn remove_emptied_turns(
    obj: &mut Map<String, Value>,
    req: &ChatRequest,
    received: &[AssistantTurn],
    moved: &[usize],
) {
    if matches!(UnmodeledBlocks::for_request(req), UnmodeledBlocks::Forward) {
        return;
    }
    let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let tap = crate::wire_declare::tap(req);
    let mut received = received.iter().enumerate();
    messages.retain(|msg| {
        if !is_assistant(msg) {
            return true;
        }
        let Some((place, turn)) = received.next() else {
            return true;
        };
        // TRANSLATION-DROP: structural -- a turn with nothing left to read is
        // removed; the loss is its blocks and reasoning, already counted where
        // they were dropped.
        let held_something = turn.held_something || moved.contains(&place);
        if !held_something || !has_nothing_to_read(msg) {
            return true;
        }
        if let Some(tap) = tap {
            crate::wire_declare::declare(
                tap,
                EditSite::DialectFieldStrip,
                format!("/messages/{}", turn.index),
                EditKind::Remove,
            );
        }
        false
    });
}

fn is_assistant(msg: &Value) -> bool {
    msg.get("role").and_then(Value::as_str) == Some("assistant")
}

/// The members beside `content` that give a target something to read.
const READABLE_MEMBERS: [&str; 5] = [
    "tool_calls",
    "refusal",
    "reasoning",
    "reasoning_content",
    "reasoning_details",
];

fn has_nothing_to_read(msg: &Value) -> bool {
    let holds = |key: &&str| match msg.get(*key) {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(entries)) => !entries.is_empty(),
        Some(_) => true,
    };
    msg.get("content") == Some(&Value::Null) && !READABLE_MEMBERS.iter().any(holds)
}

fn rewrite_parts(
    ctx: &LiftContext<'_>,
    msg_idx: usize,
    parts: &mut Vec<Value>,
    tally: &mut ContentDropTally,
) {
    let id = ctx.id;
    // Build a new vec; drop document blocks; rewrite image blocks.
    let original = std::mem::take(parts);
    for part in original {
        match part_kind(&part) {
            PartKind::AnthropicImage => match rewrite_image_part(&part) {
                Some(rewritten) => parts.push(rewritten),
                // Cross-dialect translation lane: an Anthropic-shape image
                // block whose `source` is neither the base64 nor the url form
                // this egress knows how to build a data / plain URL from.
                // Drop rather than forward -- the OpenAI-compat wire has one
                // image carrier, `image_url.url`, and an unrecognized source
                // yields no URL to put in it, so forwarding the raw Anthropic
                // block would 400 a strict host with a shape it cannot parse
                // instead of losing one block. Baked seed verdict: it stands
                // until this lane's own wire evidence contradicts it, and is
                // not eligible for deletion until then.
                // TRANSLATION-DROP: lane=openai-compat class=image_source_unrepresentable test=unsupported_image_source_drops_and_warns
                None => {
                    tally.image_source = true;
                    drop_unrepresentable(
                        id,
                        &format!("message {msg_idx}"),
                        "image block with unsupported source shape (expected base64 or url)",
                    );
                }
            },
            // Cross-dialect translation lane: an Anthropic-shape `document`
            // block reaching the OpenAI-compat egress. Drop rather than
            // forward -- OpenAI chat-completions message content has no
            // document member at all (its `file` block is a distinct shape
            // this canonical part is not, and carries no Anthropic `source`
            // union), so there is no wire slot to translate onto. Baked seed
            // verdict: it stands until this lane's own wire evidence
            // contradicts it, and is not eligible for deletion until then.
            // TRANSLATION-DROP: lane=openai-compat class=document_block_unrepresentable test=document_block_drops_and_warns
            PartKind::Document => {
                tally.document = true;
                drop_unrepresentable(
                    id,
                    &format!("message {msg_idx}"),
                    "document content block (no OpenAI equivalent)",
                );
            }
            PartKind::Unmodeled(tag) => match ctx.unmodeled {
                UnmodeledBlocks::Forward => {
                    debug!(
                        provider = id,
                        message_index = msg_idx,
                        block_type = %sanitize_for_log(tag),
                        "openai-compat egress: forwarding an unmodeled content block",
                    );
                    parts.push(part);
                }
                UnmodeledBlocks::Drop => {
                    if let Some(translated) = tool_reference_as_text(&part) {
                        tally.tool_reference_text = true;
                        parts.push(translated);
                        continue;
                    }
                    // A block written for another wire (an Anthropic client's
                    // `tool_addition`, a Responses client's own part types)
                    // has no Chat Completions content type, and a strict host
                    // rejects the whole request over it. The rest of the turn
                    // still ships.
                    // TRANSLATION-DROP: lane=openai-compat class=unknown_content_block_unrepresentable test=unmodeled_blocks_forward_on_their_own_wire_and_drop_counted_elsewhere
                    tally.unmodeled_block = true;
                    drop_unrepresentable(
                        id,
                        &format!("message {msg_idx}"),
                        &format!(
                            "unmodeled `{}` content block (no OpenAI equivalent)",
                            sanitize_for_log(tag)
                        ),
                    );
                }
            },
            PartKind::Other => {
                parts.push(part);
            }
        }
    }
}

/// Replace each part of a tool turn that holds inline media outside a media
/// slot with the media placeholder text block. A tool message carries text,
/// so the bytes would reach the model as text and carry no image.
// TRANSLATION-DROP: lane=openai-compat class=tool_result_media_unrepresentable test=a_tool_turn_part_holding_inline_media_becomes_the_placeholder
fn omit_tool_turn_media(
    id: &str,
    msg_idx: usize,
    parts: &mut [Value],
    tally: &mut ContentDropTally,
) {
    for part in parts.iter_mut() {
        if !super::tool_result::holds_unsent_media(part) {
            continue;
        }
        tally.tool_media = true;
        let tag = part.get("type").and_then(Value::as_str).unwrap_or("");
        drop_unrepresentable(
            id,
            &format!("message {msg_idx}"),
            &format!(
                "inline media in a `{}` tool message part (tool messages carry text only)",
                sanitize_for_log(tag)
            ),
        );
        *part = super::tool_result::media_placeholder_block();
    }
}

enum PartKind<'a> {
    AnthropicImage,
    Document,
    /// A `type` tag no canonical content part has.
    Unmodeled(&'a str),
    Other,
}

fn part_kind(part: &Value) -> PartKind<'_> {
    let Some(obj) = part.as_object() else {
        return PartKind::Other;
    };
    let Some(t) = obj.get("type").and_then(|v| v.as_str()) else {
        return PartKind::Other;
    };
    tag_kind(t)
}

fn tag_kind(tag: &str) -> PartKind<'_> {
    match tag {
        "image" => PartKind::AnthropicImage,
        "document" => PartKind::Document,
        known if is_known_part_tag(known) => PartKind::Other,
        unmodeled => PartKind::Unmodeled(unmodeled),
    }
}

/// Whether no canonical content part has the tag `tag`.
pub(super) fn is_unmodeled_tag(tag: &str) -> bool {
    matches!(tag_kind(tag), PartKind::Unmodeled(_))
}

/// The text block a `tool_reference` block becomes on this wire, which has
/// no content type naming a tool. `None` for any other block, and for a
/// `tool_reference` whose `tool_name` is missing, not a string, or blank.
pub(super) fn tool_reference_as_text(part: &Value) -> Option<Value> {
    let text = crate::tool_result_blocks::tool_reference_text(part)?;
    Some(serde_json::json!({"type": "text", "text": text}))
}

/// Whether this lift passes a part tagged `tag` on unchanged because the
/// tag is a canonical one it neither rewrites nor drops. The thinking,
/// tool_use and tool_result lifts may still reshape such a part.
pub(in crate::openai_compat) fn passes_known_tag_through(tag: &str) -> bool {
    matches!(tag_kind(tag), PartKind::Other)
}

/// Translate a single Anthropic-shape image block to OpenAI-shape.
/// Returns `None` if the source shape is unrecognized (the caller drops
/// it).
///
/// Every `?` and the `_` arm below funnel into ONE caller-side outcome:
/// `rewrite_parts`'s `None` arm, which is where the warn, the counter,
/// and the marker live. Nothing is lost or counted at this level.
// TRANSLATION-DROP: structural -- every exit here returns None to the caller's
// single marked drop arm, which owns the warn and the counter.
fn rewrite_image_part(part: &Value) -> Option<Value> {
    let source = part.get("source")?.as_object()?;
    let src_type = source.get("type").and_then(|v| v.as_str())?;
    let url = match src_type {
        "base64" => {
            let media_type = source.get("media_type").and_then(|v| v.as_str())?;
            let data = source.get("data").and_then(|v| v.as_str())?;
            format!("data:{media_type};base64,{data}")
        }
        "url" => source.get("url").and_then(|v| v.as_str())?.to_string(),
        _ => return None,
    };
    Some(serde_json::json!({
        "type": "image_url",
        "image_url": {"url": url}
    }))
}

#[cfg(test)]
#[path = "content_tests.rs"]
mod unmodeled_block_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::{Message, MessageContent, Role};
    use serde_json::json;

    fn empty_req() -> ChatRequest {
        ChatRequest {
            model: "m".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: Map::new(),
            }]
            .into(),
            ..Default::default()
        }
    }

    fn run(messages: Value) -> Result<Map<String, Value>> {
        let req = empty_req();
        let mut obj = Map::new();
        obj.insert("messages".into(), messages);
        lift("test", &mut obj, &req)?;
        Ok(obj)
    }

    #[test]
    fn anthropic_image_base64_lifts_to_data_url() {
        // Arrange
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "text", "text": "what's this?"},
                {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/png",
                        "data": "iVBORw0KGgo="
                    }
                }
            ]
        }]);

        // Act
        let obj = run(messages).unwrap();

        // Assert
        let parts = obj["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(
            parts[1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );
    }

    #[test]
    fn anthropic_image_url_lifts_to_image_url() {
        // Arrange
        let messages = json!([{
            "role": "user",
            "content": [
                {
                    "type": "image",
                    "source": {"type": "url", "url": "https://example.com/x.png"}
                }
            ]
        }]);

        // Act
        let obj = run(messages).unwrap();

        // Assert
        let parts = obj["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "image_url");
        assert_eq!(parts[0]["image_url"]["url"], "https://example.com/x.png");
    }

    #[test]
    fn document_block_warn_drops_in_default_mode() {
        // Arrange
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "text", "text": "see attached"},
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "AA=="}}
            ]
        }]);

        // Act
        let obj = run(messages).unwrap();

        // Assert -- document dropped, text remains
        let parts = obj["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], "text");
    }

    /// The `(openai-compat, class)` counter's current value, read back
    /// through the public snapshot.
    fn drop_count(class: &str) -> u64 {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == "openai-compat" && e.drop_class == class)
            .map_or(0, |e| e.drop_count)
    }

    /// The full emitted wire body of a single-user-message request, as the
    /// serialized string an upstream would receive. Asserting against this
    /// -- rather than against a typed view -- is what catches a dropped
    /// shape that actually rode to the upstream nested inside some other
    /// key's payload.
    fn emitted_wire(messages: Value) -> String {
        let obj = run(messages).expect("lenient lift must succeed");
        serde_json::to_string(&Value::Object(obj)).expect("wire body serializes")
    }

    /// NEGATIVE CONTROL: a document block is dropped, the drop surfaces
    /// through its WARN with structured fields, and the block's payload is
    /// gone from the EMITTED WIRE BODY -- not merely absent from a typed
    /// view of the parts array.
    #[test]
    fn document_block_drops_and_warns() {
        // Arrange -- a document alongside a representable text sibling.
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "text", "text": "see attached"},
                {"type": "document", "source": {
                    "type": "base64", "media_type": "application/pdf",
                    "data": "TUFSS0VSLURPQ1VNRU5U"
                }}
            ]
        }]);

        // Act
        let before = drop_count("document_block_unrepresentable");
        let mut wire = String::new();
        let events = routectl_testkit::capture_events(|| {
            wire = emitted_wire(messages);
        });
        let after = drop_count("document_block_unrepresentable");

        // Assert 1 -- the WARN fired, with the structured fields naming it.
        let warn = events
            .iter()
            .find(|e| e.level == tracing::Level::WARN)
            .unwrap_or_else(|| panic!("the drop must warn, got: {events:?}"));
        assert_eq!(warn.field("provider"), Some("test"));
        assert_eq!(warn.field("context"), Some("message 0"));
        assert_eq!(
            warn.field("what"),
            Some("document content block (no OpenAI equivalent)")
        );

        // Assert 2 -- the payload is absent from the EMITTED WIRE BODY.
        assert!(
            !wire.contains("TUFSS0VSLURPQ1VNRU5U"),
            "the document payload must not reach the wire in any form, got: {wire}"
        );
        assert!(
            !wire.contains("document"),
            "no document block may survive anywhere in the body, got: {wire}"
        );

        // Assert 3 -- the representable sibling survived in that same body.
        assert!(
            wire.contains("see attached"),
            "the representable text sibling must survive, got: {wire}"
        );

        assert_eq!(
            after - before,
            1,
            "the drop must be counted exactly once for the request"
        );
    }

    /// POSITIVE CONTROL for the fixture above: the same request shape with
    /// the document replaced by a representable image block must warn not
    /// at all and must land BOTH blocks on the wire. Without this, the
    /// negative control's absence assertions could pass on a lift that
    /// drops every block indiscriminately.
    #[test]
    fn representable_blocks_survive_without_warning() {
        // Arrange
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "text", "text": "see attached"},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png",
                    "data": "TUFSS0VSLUlNQUdF"
                }}
            ]
        }]);

        // Act
        let mut wire = String::new();
        let events = routectl_testkit::capture_events(|| {
            wire = emitted_wire(messages);
        });

        // Assert
        assert!(
            !events.iter().any(|e| e.level == tracing::Level::WARN),
            "a fully representable turn must not warn at all, got: {events:?}"
        );
        assert!(
            wire.contains("see attached") && wire.contains("TUFSS0VSLUlNQUdF"),
            "both representable blocks must reach the wire, got: {wire}"
        );
    }

    /// NEGATIVE CONTROL: an image block whose source shape yields no URL is
    /// dropped, warns with its own structured `what`, and its payload does
    /// not reach the emitted body.
    #[test]
    fn unsupported_image_source_drops_and_warns() {
        // Arrange -- an unrepresentable source alongside a representable
        // image sibling, so the positive control rides in the same body.
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "image", "source": {
                    "type": "future_source_kind", "blob": "TUFSS0VSLUJBRC1TUkM"
                }},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png",
                    "data": "TUFSS0VSLUdPT0Qt"
                }}
            ]
        }]);

        // Act
        let before = drop_count("image_source_unrepresentable");
        let mut wire = String::new();
        let events = routectl_testkit::capture_events(|| {
            wire = emitted_wire(messages);
        });
        let after = drop_count("image_source_unrepresentable");

        // Assert 1 -- the WARN fired with the source-shape wording.
        let warn = events
            .iter()
            .find(|e| e.level == tracing::Level::WARN)
            .unwrap_or_else(|| panic!("the drop must warn, got: {events:?}"));
        assert_eq!(
            warn.field("what"),
            Some("image block with unsupported source shape (expected base64 or url)")
        );

        // Assert 2 -- the unrepresentable block's payload is off the wire.
        assert!(
            !wire.contains("TUFSS0VSLUJBRC1TUkM") && !wire.contains("future_source_kind"),
            "the unrepresentable image must not reach the wire, got: {wire}"
        );

        // Assert 3 -- the representable sibling survived, lifted.
        assert!(
            wire.contains("data:image/png;base64,TUFSS0VSLUdPT0Qt"),
            "the representable image must survive as a data URL, got: {wire}"
        );

        assert_eq!(
            after - before,
            1,
            "the drop must be counted exactly once for the request"
        );
    }

    /// Two dropped documents in ONE request are ONE counted drop event.
    /// Counting per block would make the operator-facing rate report
    /// block volume rather than affected-request volume.
    #[test]
    fn two_dropped_documents_count_as_one_request_drop() {
        // Arrange
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "QQ=="}},
                {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "Qg=="}}
            ]
        }]);

        // Act
        let before = drop_count("document_block_unrepresentable");
        run(messages).unwrap();
        let after = drop_count("document_block_unrepresentable");

        // Assert
        assert_eq!(
            after - before,
            1,
            "two dropped blocks in one request must count once"
        );
    }

    #[test]
    fn string_content_is_no_op() {
        // Arrange -- legacy string content shape; lift must not touch it.
        let messages = json!([{"role": "user", "content": "plain string"}]);

        // Act
        let obj = run(messages).unwrap();

        // Assert
        assert_eq!(obj["messages"][0]["content"], "plain string");
    }

    #[test]
    fn known_blocks_this_lift_does_not_rewrite_pass_through() {
        // Arrange -- text + a tool_use block, which a later lift owns.
        let messages = json!([{
            "role": "user",
            "content": [
                {"type": "text", "text": "hi"},
                {"type": "tool_use", "id": "toolu_X", "name": "f", "input": {}}
            ]
        }]);

        // Act
        let obj = run(messages).unwrap();

        // Assert -- tool_use untouched (the tool_use lift handles it later)
        let parts = obj["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["type"], "tool_use");
    }

    #[test]
    fn no_messages_is_no_op() {
        // Arrange
        let req = empty_req();
        let mut obj = Map::new();

        // Act
        lift("test", &mut obj, &req).unwrap();

        // Assert
        assert!(obj.get("messages").is_none());
    }
}
