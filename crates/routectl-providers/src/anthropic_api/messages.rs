//! Canonical `messages[]` -> Anthropic wire `messages[]` translation.
//!
//! Per-role dispatch (`translate_messages`): User content rides through
//! `translate_simple_content`; Assistant turns route through
//! `build_assistant_content` (which threads `reasoning_details` back as
//! Thinking / RedactedThinking blocks and re-emits OpenAI-shape
//! `tool_calls` as ToolUse blocks for multi-turn replay); `Role::System`
//! is either left to the legacy lift, FORWARDED in place as a wire
//! `role: "system"` turn, carried into the adjacent user turn where a
//! system turn cannot stand, or handed back to the lift when that user turn
//! cannot hold all of it, per the [`SystemTurnPolicy`] the caller resolves;
//! Role::Tool becomes a synthesized user-role message carrying a
//! tool_result block, and a run of consecutive Role::Tool turns folds into
//! ONE such message with one block per turn.
//!
//! `normalize_replay_invariants` applies two outgoing invariants before
//! translation: a hard reject for `Role::Tool` turns missing a
//! tool_call_id, and (gated on `history_reasoning`) a strip of unsigned
//! Thinking blocks that real Anthropic would 400 on replay. That strip
//! can empty a turn; a turn left with nothing the wire can serialize is
//! dropped wholesale rather than shipped as `content: []`. Forward-
//! compat: `ContentPart::Other` passes through verbatim via
//! `ContentBlock::Other`.
//!
//! Diagnostics for the whole egress attempt are aggregated, never
//! per-item: `ReasoningSkipTally` pools the reasoning-skip categories,
//! `SystemTurnTally` pools the forwarded-system-turn counts, and
//! `ForeignEnvelopeTally` (owned upstream in `request::normalize`, since
//! cache reinjection also builds `redacted_thinking` blocks) pools the
//! envelope events, so one request defect costs one line rather than one
//! per turn. The reasoning-skip tally emits at WARN; the system-turn and
//! envelope tallies emit at DEBUG.

use std::borrow::Cow;
use std::collections::HashSet;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64_STANDARD;
use serde_json::{Map, Value, json};

use routectl_core::{
    CacheControl, ChatRequest, ContentPart, CoreHistoryReasoning, Error, KnownContentPart, Message,
    MessageContent, ReasoningDetail, ReasoningDetailKind, RefusalReason, Result, Role,
    sanitize_for_log,
};

use crate::bounded_diagnostics::BoundedLogSample;
use crate::skipped_format::render_skipped_format;

use super::carriers::Carriers;
use super::envelope_policy::ForeignEnvelopeTally;
#[cfg(test)]
use super::envelope_policy::passthrough_tally;
use super::parts::{parse_file_document_source, parse_image_url_source, strip_text_after_tool_use};
use super::types::{AnthropicContent, AnthropicMessage, AnthropicRole, ContentBlock};

/// Walk the canonical `ChatRequest` messages and apply two outgoing
/// replay invariants. `history_reasoning` gates ONLY the second
/// (unsigned-thinking strip); the tool_call_id reject is unconditional.
///
/// - Hard-reject (Err) any `Role::Tool` turn that lacks a non-empty
///   `tool_call_id`. This runs REGARDLESS of `history_reasoning` -- it
///   is a separate correctness invariant, not part of the
///   thinking-strip. The egress builds that turn's wire tool_result
///   block itself from `tool_call_id` (sanitized to match its
///   tool_use), so it has no id to build or correlate. A client-authored
///   `tool_result` content part (typed or passthrough) is NOT checked:
///   a typed part's `tool_use_id` is only sanitized like its tool_use
///   (empty stays empty) and a passthrough part is relayed verbatim, so
///   an empty or absent id is forwarded for the upstream to judge.
/// - STRIP any `Thinking` content block whose `signature` is missing,
///   empty, or not Claude-shaped (a foreign signature minted by another
///   provider on a cross-provider turn) from each message's `Parts`
///   content -- UNLESS `history_reasoning` is `Preserve`. Cross-provider
///   fallback (a prior turn handled by deepseek which signs with its own
///   uuid format, then the next turn falls back to Anthropic) and SDKs
///   that fail to round-trip the signature field would otherwise 400 real
///   Anthropic with a confusing upstream error. Strip drops just the
///   offending block; Claude-signed thinking blocks pass through unchanged
///   and so does every other block type.
///
///   `Preserve` skips the strip entirely: deepseek v4's `/anthropic`
///   endpoint (provider kind anthropic-api) emits unsigned thinking AND
///   400s the next turn unless that thinking is echoed back verbatim
///   (`The content[].thinking in the thinking mode must be passed back
///   to the API.`). `Auto` and the unset/None default both strip --
///   there is no dialect-default concept for this egress, so Auto means
///   strip, which is real-Anthropic-safe. Only explicit `Preserve`
///   changes behavior.
/// - Leave out every search block made here from another provider's reply
///   (`hosted_search::is_own_block`), under every policy: Claude refuses the
///   request for one. Each lane declares and counts them at its own entry.
/// - When stripping leaves a message with no content blocks AND no
///   `reasoning_details` AND no `tool_calls`, drop the whole message.
///   Anthropic's wire spec rejects `content: []`; emitting the empty
///   message would just trade one 400 for another. The
///   `build_assistant_content` path still fills the wire content array
///   from `reasoning_details` / `tool_calls` when those are present,
///   so we keep the message in that case. An assistant turn that arrived
///   as reasoning alone, none of it in a form this wire sends (another
///   provider's details, or plain text), is dropped by the same rule; one
///   that arrived with nothing at all is the client's own and is kept.
///   Preserve never strips, so
///   this drop path does not run under Preserve. One exception: a message
///   whose nearest preceding turn that reaches the wire is a `Role::System`
///   turn the lift did not consume is KEPT, since a wire `system` turn must
///   precede an `assistant` turn or end the array and the drop would strand
///   it. The kept turn ships through `build_assistant_content`'s
///   empty-blocks backstop. A system turn the lift consumed, or the
///   forwarded screen drops (empty, blank, or only the billing
///   fingerprint), never reaches the wire, so it is looked past rather than
///   counted.
///
/// One structured DEBUG line fires per request when stripping occurs,
/// carrying the provider id, the exact count of dropped blocks, the
/// exact count of affected messages, and a bounded sample of the
/// affected message indices flagged when it is only a sample. Block
/// content is never logged (could be reasoning over sensitive data).
/// Preserve strips nothing, so the line does not fire under Preserve.
/// A SECOND aggregated DEBUG line covers the whole-turn drops above (the
/// per-block line counts blocks, not turns), likewise once per request.
///
/// The keep-decision for a reasoning-only turn runs through
/// `message_has_emittable_reasoning` / `is_anthropic_emittable_detail` --
/// the same predicate `emit_reasoning_blocks` gates on -- so the drop
/// here and the emit downstream cannot drift into keeping a turn that
/// then emits nothing.
///
/// `system_turns` is the policy resolved for `req.messages`, in its
/// indices: it gates ONLY the preceding-system drop-refusal above, so a lane
/// that never ships a wire system turn keeps its previous drop behavior.
///
/// Returns `Cow::Borrowed(&req.messages)` on the no-strip path (Preserve,
/// or Strip/Auto with nothing to strip) so unmodified requests don't pay
/// a clone.
#[cfg(test)]
pub(super) fn normalize_replay_invariants<'a>(
    id: &'a str,
    req: &'a ChatRequest,
    history_reasoning: CoreHistoryReasoning,
    system_turns: SystemTurnPolicy,
    envelopes: &mut ForeignEnvelopeTally,
) -> Result<Cow<'a, [Message]>> {
    normalize_replay_invariants_tracked(id, req, history_reasoning, system_turns, envelopes)
        .map(|kept| kept.messages)
}

/// The messages the replay invariants leave.
pub(super) struct ReplayKept<'a> {
    pub(super) messages: Cow<'a, [Message]>,
    /// The index in `req.messages` of each kept message; `None` when nothing
    /// was removed, so each message keeps its own index.
    pub(super) source_indices: Option<Vec<usize>>,
    /// The reasoning details of the turns dropped whole, for the walk over
    /// the kept messages to add to and report.
    pub(super) skips: ReasoningSkipTally<'a>,
}

/// [`normalize_replay_invariants`], also naming where each kept message
/// stood in `req.messages`.
pub(super) fn normalize_replay_invariants_tracked<'a>(
    id: &'a str,
    req: &'a ChatRequest,
    history_reasoning: CoreHistoryReasoning,
    system_turns: SystemTurnPolicy,
    envelopes: &mut ForeignEnvelopeTally,
) -> Result<ReplayKept<'a>> {
    // Tool-result tool_call_id check stays a hard fail REGARDLESS of
    // history_reasoning -- it is a separate correctness invariant, not
    // part of the thinking-strip. Anthropic 400s a multi-turn body with
    // tool_use ids that lack matching tool_results.
    for (i, msg) in req.messages.iter().enumerate() {
        if matches!(msg.role, Role::Tool) && msg.tool_call_id.as_deref().unwrap_or("").is_empty() {
            return Err(Error::normalize_request(
                id,
                format!(
                    "messages[{i}] is a tool_result (Role::Tool) without tool_call_id; \
                     Anthropic requires the id of the tool_use this is answering",
                ),
                RefusalReason::ToolCallIdMissing,
            ));
        }
    }

    // Preserve skips the unsigned-thinking strip: deepseek v4's
    // `/anthropic` endpoint emits unsigned thinking AND 400s the next turn
    // unless it is echoed back verbatim, so stripping would break every
    // multi-turn replay. A foreign reasoning envelope is omitted under
    // every policy: no target that omits it can accept it.
    let strip_unsigned = match history_reasoning {
        CoreHistoryReasoning::Preserve => false,
        CoreHistoryReasoning::Auto | CoreHistoryReasoning::Strip => true,
    };

    // Pre-scan: is there anything to remove? No -> return Borrowed (no
    // clone). Yes -> rebuild on the second pass.
    // SEED-VERDICT: acceptance-seed -- Anthropic accepts the stripped history,
    // so no rejection could retire the strip, and it rewrites replayed turns:
    // prefix-changing, retirable only by a canary showing the unstripped
    // history accepted, and no canary samples this site yet.
    let needs_rebuild = req.messages.iter().any(|m| {
        (strip_unsigned && (message_has_unsigned_thinking(m) || holds_only_unsent_reasoning(m)))
            || message_has_omitted_envelope(m, envelopes)
            || message_has_own_search_block(m)
    });
    let mut skips = ReasoningSkipTally::new(id);
    if !needs_rebuild {
        return Ok(ReplayKept {
            messages: Cow::Borrowed(&req.messages),
            source_indices: None,
            skips,
        });
    }

    // Rebuild path: walk every message, removing what the target cannot
    // accept. Drop the message wholesale when removal leaves nothing the
    // wire can serialize.
    let mut out: Vec<Message> = Vec::with_capacity(req.messages.len());
    let mut source_indices: Vec<usize> = Vec::with_capacity(req.messages.len());
    let mut dropped_blocks: usize = 0;
    // The samples bound what reaches the log record; the counters beside
    // them stay exact. A sample's stored length is NOT the magnitude once
    // it caps, so no logged count is ever read back off a sample.
    let mut affected_message_count: usize = 0;
    let mut affected_messages: BoundedLogSample<usize> = BoundedLogSample::new();
    let mut dropped_turn_count: usize = 0;
    let mut dropped_turn_indices: BoundedLogSample<usize> = BoundedLogSample::new();
    let tap = super::wire_edits::tap_of(req);
    for (i, msg) in req.messages.iter().enumerate() {
        let rebuilt = rebuild_message(i, msg, strip_unsigned, envelopes, tap);
        if rebuilt.unsigned_stripped > 0 {
            dropped_blocks += rebuilt.unsigned_stripped;
            affected_message_count += 1;
            affected_messages.push(i);
        }
        let has_tool_calls = msg.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty());
        let has_emittable_reasoning = message_has_emittable_reasoning(&rebuilt.message);
        let droppable = rebuilt.content_empty
            && !has_tool_calls
            && !has_emittable_reasoning
            && !follows_wire_system_turn(&out, &source_indices, system_turns);
        // Removal emptied this message and there is no other content the
        // wire can serialize: no tool_calls, and every reasoning_detail is
        // non-emittable. Anthropic's wire spec rejects content: [] for
        // both roles. A message with tool_calls is NEVER dropped -- that
        // would orphan the next tool_result turn -- and neither is a tool
        // turn emptied by an omitted envelope, which still answers its
        // tool_use and ships an empty result instead.
        let drop = if rebuilt.envelopes_omitted {
            droppable && !matches!(msg.role, Role::Tool)
        } else {
            let was_emptied = matches!(msg.content, MessageContent::Parts(_))
                || (strip_unsigned && holds_only_unsent_reasoning(msg));
            was_emptied && droppable
        };
        if drop {
            for detail in &rebuilt.message.reasoning_details {
                skips.record(i, detail);
            }
            dropped_turn_count += 1;
            dropped_turn_indices.push(i);
            let site = if rebuilt.unsigned_stripped > 0 {
                routectl_core::wire_check::EditSite::SignatureStrip
            } else if message_has_own_search_block(msg) {
                routectl_core::wire_check::EditSite::DialectFieldStrip
            } else {
                routectl_core::wire_check::EditSite::HistoryReasoningStrip
            };
            let client = crate::wire_declare::client_message_index(req, i).unwrap_or(i);
            super::wire_edits::declare(
                tap,
                site,
                format!("/messages/{client}"),
                routectl_core::wire_check::EditKind::Remove,
            );
            continue;
        }
        out.push(rebuilt.message);
        source_indices.push(i);
    }

    // One structured DEBUG event per request: the strip is an expected
    // transform, not an operator fault. Block content stays OUT of the
    // log line (could be reasoning over sensitive data); only counts
    // and indices reach the operator. Provider id is always present
    // so an operator triaging a noisy upstream can grep by it.
    if dropped_blocks > 0 {
        tracing::debug!(
            provider = id,
            dropped_blocks,
            affected_messages_count = affected_message_count,
            affected_messages = ?affected_messages.items(),
            affected_messages_truncated = affected_messages.truncated(),
            "stripping unsigned thinking blocks from outgoing request: \
             Anthropic requires a signature on replayed Thinking blocks. \
             Cross-provider fallback or SDKs that fail to round-trip the \
             signature field would otherwise 400 the request. Routectl \
             drops just the unsigned blocks; signed thinking blocks and \
             other content pass through unchanged."
        );
    }

    // Separate aggregated DEBUG line when removal emptied a whole assistant
    // turn (the per-block strip event above only covers individual dropped
    // blocks). Distinct field/message so operators can tell "some blocks
    // stripped" from "an entire turn omitted". No content is logged.
    if dropped_turn_count > 0 {
        tracing::debug!(
            provider = id,
            dropped_turns = dropped_turn_count,
            dropped_message_indices = ?dropped_turn_indices.items(),
            dropped_message_indices_truncated = dropped_turn_indices.truncated(),
            "dropping assistant turn(s) from outgoing request: stripping \
             left no wire-serializable content (no Anthropic-emittable \
             reasoning and no tool_calls). Emitting content: [] would 400 \
             upstream, so the turn is omitted; tool_result correlation is \
             unaffected because a dropped turn carries no tool_use."
        );
    }

    Ok(ReplayKept {
        messages: Cow::Owned(out),
        source_indices: Some(source_indices),
        skips,
    })
}

/// One message after the replay-invariant removals, with what was removed.
struct RebuiltMessage {
    message: Message,
    unsigned_stripped: usize,
    envelopes_omitted: bool,
    /// The content left nothing to serialize: an empty `Parts`, `Null`, or
    /// empty text.
    content_empty: bool,
}

/// Remove from `msg` the search blocks made here, which the lane entry
/// declares, and, declaring each at its client index, the unsigned thinking
/// blocks (when `strip_unsigned`) and every `redacted_thinking` block or
/// `Encrypted` reasoning detail whose data the target omits.
fn rebuild_message(
    index: usize,
    msg: &Message,
    strip_unsigned: bool,
    envelopes: &mut ForeignEnvelopeTally,
    tap: Option<&routectl_core::wire_check::WireTap>,
) -> RebuiltMessage {
    let mut unsigned_stripped = 0usize;
    let mut omitted = 0usize;
    let content = match &msg.content {
        MessageContent::Parts(parts) => {
            if strip_unsigned {
                super::wire_edits::declare_unsigned_thinking_strip(
                    tap,
                    index,
                    parts,
                    is_unsigned_thinking_part,
                );
            }
            let mut kept: Vec<ContentPart> = Vec::with_capacity(parts.len());
            for (block, part) in parts.iter().enumerate() {
                if crate::hosted_search::is_own_block(part) {
                    continue;
                }
                if strip_unsigned && is_unsigned_thinking_part(part) {
                    unsigned_stripped += 1;
                } else if omits_envelope_part(part, envelopes) {
                    omitted += 1;
                    super::wire_edits::declare(
                        tap,
                        routectl_core::wire_check::EditSite::HistoryReasoningStrip,
                        format!("/messages/{index}/content/{block}"),
                        routectl_core::wire_check::EditKind::Remove,
                    );
                } else {
                    kept.push(part.clone());
                }
            }
            MessageContent::Parts(kept)
        }
        other => other.clone(),
    };
    let details_before = msg.reasoning_details.len();
    let reasoning_details: Vec<ReasoningDetail> = msg
        .reasoning_details
        .iter()
        .filter(|d| !omits_envelope_detail(d, envelopes))
        .cloned()
        .collect();
    omitted += details_before - reasoning_details.len();
    let content_empty = match &content {
        MessageContent::Parts(kept) => kept.is_empty(),
        MessageContent::Text(t) => t.is_empty(),
        MessageContent::Null => true,
    };
    RebuiltMessage {
        message: Message {
            refusal: None,
            role: msg.role.clone(),
            content,
            reasoning: msg.reasoning.clone(),
            reasoning_details,
            name: msg.name.clone(),
            tool_call_id: msg.tool_call_id.clone(),
            tool_calls: msg.tool_calls.clone(),
            extras: msg.extras.clone(),
        },
        unsigned_stripped,
        envelopes_omitted: omitted > 0,
        content_empty,
    }
}

/// The `data` of a typed `redacted_thinking` content part.
fn redacted_part_data(p: &ContentPart) -> Option<&str> {
    match p {
        ContentPart::Known(KnownContentPart::RedactedThinking { data, .. }) => Some(data),
        _ => None,
    }
}

/// The `data` an `Encrypted` detail would ship as a `redacted_thinking`
/// block through `emit_reasoning_blocks`; `None` for any detail that
/// never ships as one.
fn redacted_detail_data(d: &ReasoningDetail) -> Option<&str> {
    if !matches!(d.kind, ReasoningDetailKind::Encrypted) || !is_anthropic_emittable_detail(d) {
        return None;
    }
    d.payload.get("data").and_then(|v| v.as_str())
}

/// Whether `p` is omitted on this target, counting it when it is.
fn omits_envelope_part(p: &ContentPart, envelopes: &mut ForeignEnvelopeTally) -> bool {
    redacted_part_data(p).is_some_and(|data| envelopes.omit(data))
}

/// Whether `d` is omitted on this target, counting it when it is.
fn omits_envelope_detail(d: &ReasoningDetail, envelopes: &mut ForeignEnvelopeTally) -> bool {
    redacted_detail_data(d).is_some_and(|data| envelopes.omit(data))
}

/// True iff `msg` carries a content part or reasoning detail this target
/// omits. Counts nothing: the rebuild pass is the single counter.
fn message_has_omitted_envelope(msg: &Message, envelopes: &ForeignEnvelopeTally) -> bool {
    let in_parts = match &msg.content {
        MessageContent::Parts(parts) => parts
            .iter()
            .filter_map(redacted_part_data)
            .any(|data| envelopes.omits(data)),
        MessageContent::Text(_) | MessageContent::Null => false,
    };
    in_parts
        || msg
            .reasoning_details
            .iter()
            .filter_map(redacted_detail_data)
            .any(|data| envelopes.omits(data))
}

/// True iff `p` is a `Thinking` block whose `signature` cannot ride a
/// real-Anthropic replay: missing, empty, OR present-but-not Claude-
/// shaped (a foreign signature minted by gpt/gemini on a cross-provider
/// turn). Anthropic 400s on every one of these. Pulled out so the
/// pre-scan and the rebuild walk share a single predicate.
fn is_unsigned_thinking_part(p: &ContentPart) -> bool {
    matches!(
        p,
        ContentPart::Known(KnownContentPart::Thinking { signature, .. })
            if !is_claude_shaped_signature(signature.as_deref().unwrap_or(""))
    )
}

/// True iff `sig` has the SHAPE of a genuine Claude thinking-block
/// signature. Real Anthropic accepts only its own signatures on replay;
/// a foreign signature (e.g. a gpt/gemini uuid) 400s the request, so any
/// signature that fails this shape check is stripped upstream.
///
/// Claude signatures are base64. The first char encodes layer depth:
///   - `E`: single-layer base64; decoded payload's first byte is 0x12.
///   - `R`: double-layer; decode once -> the inner string is itself an
///     E-prefixed single-layer Claude signature.
///
/// A `<word>#` cache prefix may precede the E/R marker; strip one such
/// leading segment before inspecting. Anything else -- other prefix,
/// malformed base64, decoded byte0 != 0x12, empty -- is not Claude-shaped.
/// SEED-VERDICT: structural -- routectl can neither mint nor verify a
/// signature, only check its shape; a block that fails the shape cannot be made
/// acceptable, so no upstream evidence could relax this check.
fn is_claude_shaped_signature(sig: &str) -> bool {
    // A historical cache key (`modelGroup#<sig>`) may prefix the raw
    // signature; inspect only the segment after the first `#`.
    let sig = sig.split_once('#').map_or(sig, |(_, rest)| rest);
    match sig.as_bytes().first() {
        Some(b'E') => is_e_layer_claude_signature(sig),
        Some(b'R') => {
            // Decode the outer layer; the inner bytes must themselves be
            // a UTF-8 E-prefixed single-layer Claude signature.
            let Ok(inner) = B64_STANDARD.decode(sig) else {
                return false;
            };
            match std::str::from_utf8(&inner) {
                Ok(inner_sig) => is_e_layer_claude_signature(inner_sig),
                Err(_) => false,
            }
        }
        _ => false,
    }
}

/// True iff `sig` is an `E`-prefixed single-layer Claude signature: valid
/// base64 whose decoded payload's first byte is 0x12. Non-panicking; any
/// decode failure or non-0x12 leading byte returns false.
fn is_e_layer_claude_signature(sig: &str) -> bool {
    if sig.as_bytes().first() != Some(&b'E') {
        return false;
    }
    match B64_STANDARD.decode(sig) {
        Ok(bytes) => bytes.first() == Some(&0x12),
        Err(_) => false,
    }
}

/// True iff any `Parts` content block on `msg` is an unsigned
/// `Thinking` block.
fn message_has_unsigned_thinking(msg: &Message) -> bool {
    if let MessageContent::Parts(parts) = &msg.content {
        parts.iter().any(is_unsigned_thinking_part)
    } else {
        false
    }
}

/// Whether `msg` is an assistant turn of reasoning alone, none of which this
/// wire sends: typed details with no Anthropic block form, or plain text. A
/// turn that came with no reasoning either was empty when it arrived.
fn holds_only_unsent_reasoning(msg: &Message) -> bool {
    let has_no_content = match &msg.content {
        MessageContent::Null => true,
        MessageContent::Text(text) => text.is_empty(),
        MessageContent::Parts(parts) => parts.is_empty(),
    };
    let has_reasoning = !msg.reasoning_details.is_empty()
        || msg
            .reasoning
            .as_deref()
            .is_some_and(|text| !text.is_empty());
    matches!(msg.role, Role::Assistant)
        && has_no_content
        && has_reasoning
        && msg.tool_calls.as_ref().is_none_or(Vec::is_empty)
        && !message_has_emittable_reasoning(msg)
}

/// Whether `msg` holds a search block made here from another provider's reply.
fn message_has_own_search_block(msg: &Message) -> bool {
    matches!(&msg.content, MessageContent::Parts(parts)
        if parts.iter().any(crate::hosted_search::is_own_block))
}

/// Whether the turn about to be appended to `out` follows a system turn that
/// reaches the wire as a `role: "system"` message where it stands, whatever
/// comes next. On the Anthropic wire a `system` turn must precede an
/// `assistant` turn or end the array, so dropping the assistant turn after
/// one would leave it followed by a user turn, a shape the upstream rejects.
/// The run of system turns directly before the turn is checked: a lifted or
/// screened-out turn leaves no wire message to strand, and a position-checked
/// one, whatever it carries, is placed by whatever turn ends up after it, so
/// neither can be stranded by the drop. `sources` names the request index of
/// each message in `out`, the index the policy speaks in.
fn follows_wire_system_turn(
    out: &[Message],
    sources: &[usize],
    system_turns: SystemTurnPolicy,
) -> bool {
    out.iter()
        .zip(sources)
        .rev()
        .take_while(|(m, _)| matches!(m.role, Role::System))
        .any(|(m, source)| {
            system_turns.always_in_place(*source) && forwarded_system_turn_reaches_wire(&m.content)
        })
}

/// True iff `detail` will produce an Anthropic content block in
/// `emit_reasoning_blocks`. A `Text` detail needs the
/// `anthropic-claude-v1` format AND a non-empty signature (Anthropic
/// 400s a Thinking block with no signature). An `Encrypted` detail needs
/// only that format (RedactedThinking carries no signature). A `Summary`
/// detail is never an Anthropic block.
///
/// Shared by the `normalize_replay_invariants` keep-decision and the
/// `emit_reasoning_blocks` gate so the two cannot drift: a turn is kept
/// for its reasoning ONLY when that reasoning will actually emit at least
/// one block. Without this, a turn kept because it merely HAS
/// reasoning_details can emit zero blocks (all unsigned or foreign
/// format) and reach the wire as an invalid `content: []`.
fn is_anthropic_emittable_detail(detail: &ReasoningDetail) -> bool {
    match detail.kind {
        ReasoningDetailKind::Text => {
            detail.format.as_deref() == Some(super::ANTHROPIC_FORMAT)
                && detail
                    .payload
                    .get("signature")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty())
        }
        ReasoningDetailKind::Encrypted => detail.format.as_deref() == Some(super::ANTHROPIC_FORMAT),
        // An unrecognized kind is a cross-dialect translation drop: no Anthropic block
        // shape is defined for it, same as Summary.
        ReasoningDetailKind::Summary | ReasoningDetailKind::Other(_) => false,
    }
}

/// The text the Anthropic-shaped assembly sends for `typed` on a request
/// whose history policy is `history_reasoning`, or `None` when it sends
/// none: a text detail [`is_anthropic_emittable_detail`] accepts carries
/// [`thinking_detail_text`], and a thinking part the unsigned-thinking
/// strip keeps carries its own text.
pub fn sent_reasoning_text(
    history_reasoning: CoreHistoryReasoning,
    typed: crate::plaintext_reasoning::TypedReasoning<'_>,
) -> Option<&str> {
    use crate::plaintext_reasoning::TypedReasoning;
    match typed {
        TypedReasoning::Detail(detail) => (matches!(detail.kind, ReasoningDetailKind::Text)
            && is_anthropic_emittable_detail(detail))
        .then(|| thinking_detail_text(detail)),
        TypedReasoning::Part(part) => (history_reasoning == CoreHistoryReasoning::Preserve
            || !is_unsigned_thinking_part(part))
        .then(|| crate::plaintext_reasoning::thinking_text(part))
        .flatten(),
    }
}

/// The thinking text a replayed text detail becomes on the wire.
fn thinking_detail_text(detail: &ReasoningDetail) -> &str {
    detail
        .payload
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

/// True iff `msg` carries at least one reasoning detail that
/// `emit_reasoning_blocks` will turn into an Anthropic content block.
fn message_has_emittable_reasoning(msg: &Message) -> bool {
    msg.reasoning_details
        .iter()
        .any(is_anthropic_emittable_detail)
}

fn translate_content_part(p: &ContentPart, carriers: Carriers) -> ContentBlock {
    match p {
        ContentPart::Known(k) => translate_known_part(k, carriers),
        ContentPart::Other {
            type_tag,
            cache_control,
            extras,
        } => ContentBlock::Other {
            type_tag: type_tag.clone(),
            cache_control: cache_control.clone(),
            extras: extras.clone(),
        },
    }
}

fn translate_known_part(k: &KnownContentPart, carriers: Carriers) -> ContentBlock {
    let extras = carriers.part(k);
    match k {
        KnownContentPart::Text {
            text,
            citations,
            cache_control,
            ..
        } => ContentBlock::Text {
            text: text.clone(),
            cache_control: cache_control.clone(),
            citations: citations.clone(),
            extras,
        },
        KnownContentPart::Image {
            source,
            cache_control,
            ..
        } => ContentBlock::Image {
            source: source.clone(),
            cache_control: cache_control.clone(),
            extras,
        },
        // OpenAI-shape ImageUrl translates to an Anthropic image
        // block. Two URL shapes need different Anthropic source forms:
        //
        //   - HTTPS direct  ->  {type: "url", url: "..."}
        //   - data: URI     ->  {type: "base64", media_type: "...", data: "..."}
        //
        // Bedrock + Anthropic API both reject data: URIs in the URL
        // source form ("URL sources are not supported"); they require
        // the base64 source. OpenAI multimodal clients (claude-code's
        // OpenAI-compat fallback, vanilla OpenAI SDK, etc.) embed
        // images via `data:image/<fmt>;base64,<payload>`, so we parse
        // the data: prefix here and rewrite. Anything else
        // (https://, gs://, malformed) flows through as URL source --
        // upstream will surface a clean error if it isn't supported.
        KnownContentPart::ImageUrl {
            image_url,
            cache_control,
            ..
        } => {
            let url = image_url.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let source = parse_image_url_source(url);
            ContentBlock::Image {
                source,
                cache_control: cache_control.clone(),
                extras,
            }
        }
        KnownContentPart::Document {
            source,
            title,
            citations,
            cache_control,
            ..
        } => ContentBlock::Document {
            source: source.clone(),
            title: title.clone(),
            citations: citations.clone(),
            cache_control: cache_control.clone(),
            extras,
        },
        // OpenAI-shape file part. A base64 PDF upload
        // (`file.file_data` = `data:application/pdf;base64,<b64>`)
        // becomes an Anthropic document block with a base64 source --
        // Bedrock + Anthropic both require this shape and 400 on the
        // raw OpenAI `file` block otherwise. Any part we cannot
        // faithfully translate (file_id-only reference, non-base64
        // file_data, non-PDF media type, empty payload) falls back to
        // re-emitting the original block verbatim as ContentBlock::Other
        // so it still reaches the Anthropic upstream (which surfaces a
        // clean error) rather than being silently dropped here.
        KnownContentPart::File {
            file,
            cache_control,
            ..
        } => {
            if let Some((source, title)) = parse_file_document_source(file) {
                ContentBlock::Document {
                    source,
                    title,
                    citations: None,
                    cache_control: cache_control.clone(),
                    extras,
                }
            } else {
                let media_type = file
                    .get("file_data")
                    .and_then(|v| v.as_str())
                    .and_then(|d| d.strip_prefix("data:"))
                    .and_then(|rest| rest.split_once(";base64,"))
                    .map(|(mt, _)| mt.split(';').next().unwrap_or(mt).to_ascii_lowercase());
                let reason = match file.get("file_data").and_then(|v| v.as_str()) {
                    None => "no inline file_data (file_id reference or unsupported shape)",
                    Some(d) if !d.starts_with("data:") || !d.contains(";base64,") => {
                        "file_data is not a base64 data URI"
                    }
                    Some(_) => "file_data media type is not application/pdf",
                };
                tracing::warn!(
                    media_type = media_type.as_deref().unwrap_or("<none>"),
                    reason,
                    "cannot translate OpenAI file part to an Anthropic document; \
                 passing the block through verbatim (upstream will reject if unsupported)"
                );
                let mut verbatim = extras;
                verbatim.insert("file".to_string(), file.clone());
                ContentBlock::Other {
                    type_tag: "file".to_string(),
                    cache_control: cache_control.clone(),
                    extras: verbatim,
                }
            }
        }
        KnownContentPart::ToolUse {
            id,
            name,
            input,
            cache_control,
            ..
        } => ContentBlock::ToolUse {
            id: crate::tool_id::sanitize_tool_id(id).into_owned(),
            name: name.clone(),
            input: input.clone(),
            cache_control: cache_control.clone(),
            extras,
        },
        KnownContentPart::ToolResult {
            tool_use_id,
            content,
            is_error,
            cache_control,
            ..
        } => ContentBlock::ToolResult {
            // Same normalization as the tool_use id it answers, so the
            // pair still correlates on the wire. An empty id stays empty.
            tool_use_id: crate::tool_id::sanitize_tool_id(tool_use_id).into_owned(),
            content: content.clone(),
            cache_control: cache_control.clone(),
            is_error: *is_error,
            extras,
        },
        KnownContentPart::Thinking {
            thinking,
            signature,
            ..
        } => ContentBlock::Thinking {
            thinking: thinking.clone(),
            // Wire requires signature; absent on canonical means we fall
            // back to empty. Multi-turn callers should always set this;
            // build_assistant_content errors when reasoning_details lack
            // a signature.
            signature: Some(signature.clone().unwrap_or_default()),
            cache_control: None,
            extras,
        },
        KnownContentPart::RedactedThinking { data, .. } => ContentBlock::RedactedThinking {
            data: data.clone(),
            cache_control: None,
            extras,
        },
    }
}

/// Aggregated reasoning-skip diagnostics for ONE outbound provider
/// attempt: every assistant turn in the request pools into these
/// counters, and `flush` emits at most one WARN per category. Without
/// the pooling a long transcript emitted O(turns) WARN lines for one
/// upstream defect.
///
/// The three categories stay SEPARATE lines because their remediations
/// differ (a missing signature is an upstream streaming defect; a
/// foreign format tag is a cross-provider replay; the backstop is a
/// predicate-drift alarm), so one attempt legitimately emits more than
/// one line. Retries and fallback attempts each build their own tally.
pub(super) struct ReasoningSkipTally<'a> {
    provider: &'a str,
    unsigned_count: usize,
    unsigned_turns: usize,
    /// Index of the turn the most recent unsigned skip came from, so
    /// `unsigned_turns` counts turns rather than details. Correct because
    /// `translate_messages_threaded` walks the messages in index order --
    /// a turn is never revisited after a later one has been recorded.
    unsigned_last_turn: Option<usize>,
    unsigned_locations: BoundedLogSample<(usize, Option<u32>)>,
    format_count: usize,
    format_values: BoundedLogSample<String>,
    backstop_count: usize,
}

impl<'a> ReasoningSkipTally<'a> {
    fn new(provider: &'a str) -> Self {
        Self {
            provider,
            unsigned_count: 0,
            unsigned_turns: 0,
            unsigned_last_turn: None,
            unsigned_locations: BoundedLogSample::new(),
            format_count: 0,
            format_values: BoundedLogSample::new(),
            backstop_count: 0,
        }
    }

    /// Record `detail`, which [`is_anthropic_emittable_detail`] refused, under
    /// the reason it is skipped for: a format that is not
    /// `anthropic-claude-v1`, or that format with no signature. A summary and
    /// an unrecognized kind are never a wire block, so neither is recorded.
    fn record(&mut self, message_index: usize, detail: &ReasoningDetail) {
        match detail.kind {
            ReasoningDetailKind::Text | ReasoningDetailKind::Encrypted
                if detail.format.as_deref() != Some(super::ANTHROPIC_FORMAT) =>
            {
                self.record_format(detail.format.as_deref());
            }
            ReasoningDetailKind::Text => self.record_unsigned(message_index, detail.index),
            ReasoningDetailKind::Encrypted
            | ReasoningDetailKind::Summary
            | ReasoningDetailKind::Other(_) => {}
        }
    }

    /// Record one reasoning detail skipped for a missing or empty
    /// signature. `message_index` is the canonical request index and
    /// `detail_index` the upstream-supplied index WITHIN that message --
    /// each message's `reasoning_details` has its own index space, so a
    /// bare detail index pooled across turns cannot be located. A `None`
    /// detail index stays `None` rather than being flattened to a
    /// plausible integer.
    fn record_unsigned(&mut self, message_index: usize, detail_index: Option<u32>) {
        self.unsigned_count = self.unsigned_count.saturating_add(1);
        if self.unsigned_last_turn != Some(message_index) {
            self.unsigned_turns = self.unsigned_turns.saturating_add(1);
            self.unsigned_last_turn = Some(message_index);
        }
        self.unsigned_locations.push((message_index, detail_index));
    }

    /// Record one reasoning detail skipped because its format tag is not
    /// `anthropic-claude-v1`. The tag is rendered BEFORE the distinctness
    /// test: that bounds each entry's length as it is collected, collapses
    /// tags differing only in control characters into one slot instead of
    /// letting them each claim one, and (under prompt redaction) collapses
    /// every unrecognized tag into the single placeholder slot rather than
    /// letting caller-chosen strings each claim one.
    fn record_format(&mut self, format: Option<&str>) {
        self.format_count = self.format_count.saturating_add(1);
        self.format_values.push_distinct(render_skipped_format(
            format,
            routectl_core::redact_prompts_enabled(),
        ));
    }

    /// Record one assistant turn whose wire content assembled empty and
    /// needed the empty-text backstop.
    const fn record_backstop(&mut self) {
        self.backstop_count = self.backstop_count.saturating_add(1);
    }

    /// Emit one WARN per non-empty category. Called exactly once, by
    /// `translate_messages`, after the threaded walk returns -- never
    /// from `Drop`, so the emission is explicit and testable.
    ///
    /// No reasoning payload reaches a log field (it could be reasoning
    /// over sensitive data); only counts, canonical indices, and rendered
    /// format tags do (see [`render_skipped_format`] for the
    /// redaction-knob split). Every count is its own exact counter --
    /// never a sample's stored length, which caps.
    fn flush(&self) {
        if self.unsigned_count > 0 {
            tracing::warn!(
                provider = self.provider,
                skipped_count = self.unsigned_count,
                turns_affected = self.unsigned_turns,
                skipped_locations = ?self.unsigned_locations.items(),
                skipped_locations_truncated = self.unsigned_locations.truncated(),
                "skipping Thinking blocks on replay: signature missing or empty \
                 (multi-block thinking history is now partially echoed; \
                 pin the session to one provider family if it matters)"
            );
        }
        if self.format_count > 0 {
            tracing::warn!(
                provider = self.provider,
                skipped_count = self.format_count,
                skipped_formats = ?self.format_values.items(),
                formats_truncated = self.format_values.truncated(),
                "skipping reasoning blocks on replay: format is not anthropic-claude-v1 \
                 (non-Anthropic format details cannot be echoed as Anthropic Thinking blocks)"
            );
        }
        if self.backstop_count > 0 {
            tracing::warn!(
                provider = self.provider,
                event = "empty_content_backstop",
                backstop_count = self.backstop_count,
                "assistant content assembled empty after reasoning/tool_call \
                 emission; inserting one empty text block so an invalid \
                 content: [] never reaches the wire (last-resort backstop)."
            );
        }
    }
}

/// Reconstruct an Anthropic content array for an assistant message that
/// carries reasoning_details (tool-use continuity). thinking blocks with
/// signatures must be passed back verbatim.
///
/// `message_index` is this turn's index in the canonical request array,
/// threaded in so the aggregated diagnostics can name the turn a skipped
/// detail came from. It is never inferred from the output array: system
/// removal and tool-run folding make output positions a different
/// coordinate system.
fn build_assistant_content(
    id: &str,
    message_index: usize,
    msg: &Message,
    carriers: Carriers,
    skips: &mut ReasoningSkipTally<'_>,
) -> Result<AnthropicContent> {
    let has_tool_calls = msg.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty());
    if msg.reasoning_details.is_empty() && !has_tool_calls {
        // No multi-turn reasoning to thread back AND no OpenAI-shape
        // tool_calls field to re-emit; fall through to the generic
        // content translation (Text or Parts), but strip trailing
        // text-after-tool_use first (see helper docstring).
        let content = translate_assistant_simple_content(&msg.content, carriers);
        return Ok(backstop_empty_blocks(content, skips));
    }

    let mut blocks = emit_reasoning_blocks(message_index, &msg.reasoning_details, skips)?;
    let emitted_tool_ids = append_assistant_message_blocks(&mut blocks, &msg.content, carriers);
    if let Some(tool_calls) = msg.tool_calls.as_ref() {
        emit_tool_use_blocks_from_calls(id, tool_calls, &mut blocks, &emitted_tool_ids)?;
    }
    Ok(backstop_empty_blocks(
        AnthropicContent::Blocks(blocks),
        skips,
    ))
}

/// Last-resort backstop against an assistant turn assembling to
/// `content: []`, which Anthropic rejects: substitute one empty text block
/// and record the event on the aggregated tally.
///
/// Guards BOTH assembly paths of `build_assistant_content`. The
/// reasoning/tool_call path can assemble empty when
/// `normalize_replay_invariants` did not inspect the turn (it returns
/// Borrowed early on the Preserve and no-strip paths, so a Null-content
/// turn carrying only unsigned reasoning_details reaches here). The plain
/// path can assemble empty when the unsigned-thinking strip emptied the
/// turn's `Parts` and the whole-turn drop was refused to keep a preceding
/// system turn in a legal position. Should be rare on the first path:
/// frequent firing there means the emittability predicate drifted from the
/// emit behavior. The WARN is aggregated per attempt via the tally rather
/// than emitted per turn.
fn backstop_empty_blocks(
    content: AnthropicContent,
    skips: &mut ReasoningSkipTally<'_>,
) -> AnthropicContent {
    match content {
        AnthropicContent::Blocks(blocks) if blocks.is_empty() => {
            skips.record_backstop();
            AnthropicContent::Blocks(vec![ContentBlock::Text {
                text: String::new(),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            }])
        }
        other => other,
    }
}

/// Re-emit OpenAI-shape `tool_calls` (the canonical
/// representation produced by `walk_content_blocks` on the
/// response side) as Anthropic `ContentBlock::ToolUse` entries
/// for multi-turn replay. Without this, an OpenAI-ingress
/// request whose assistant history carries `tool_calls` -- or a
/// caller that echoes a canonical Message returned by routectl
/// straight back as a multi-turn turn -- would silently drop the
/// tool_use blocks, and the next user turn's `tool_result` would
/// fail upstream with "tool_use ids were found without
/// preceding tool_use blocks".
///
/// OpenAI shape: `{id, type: "function", function: {name, arguments}}`
/// where `arguments` is a JSON-encoded STRING. Anthropic shape:
/// `ContentBlock::ToolUse { id, name, input: Value }` where
/// `input` is the parsed JSON object. We attempt parsing first
/// and fall back to wrapping the raw string under
/// `{"_arguments": "..."}` so the upstream can return a useful
/// error rather than us silently producing a malformed body.
///
/// `already_emitted` holds the RAW (pre-sanitization) ids of any ToolUse
/// content-part blocks `append_assistant_message_blocks` already pushed. A
/// canonical assistant message produced by the response parser fills BOTH
/// channels for one tool call (a ToolUse content part AND a `tool_calls`
/// entry with the same id), so emitting from both would put two tool_use
/// blocks with the same id on the wire -- which Anthropic rejects. We skip
/// any call whose RAW id is already present; the content-part channel wins
/// because it preserves interleaving with surrounding text. Deduping on the
/// raw id (not the sanitized one) means two distinct calls whose ids differ
/// only by an escaped char (e.g. `call.a` and `call:a`) both survive, and
/// because sanitization is injective they reach the wire under distinct ids.
fn emit_tool_use_blocks_from_calls(
    id: &str,
    tool_calls: &[Value],
    blocks: &mut Vec<ContentBlock>,
    already_emitted: &HashSet<String>,
) -> Result<()> {
    for call in tool_calls {
        let raw_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if already_emitted.contains(raw_id) {
            // Same tool call already emitted from the ToolUse content-part
            // channel; emitting it again would duplicate the id on the wire.
            continue;
        }
        let tool_id = crate::tool_id::sanitize_tool_id(raw_id).into_owned();
        let function = call.get("function");
        let name = function
            .and_then(|f| f.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let arguments_raw = function
            .and_then(|f| f.get("arguments"))
            .and_then(|v| v.as_str())
            .unwrap_or("{}");
        let input = if arguments_raw.is_empty() {
            json!({})
        } else {
            serde_json::from_str(arguments_raw).unwrap_or_else(|e| {
                tracing::warn!(
                    provider = id,
                    tool_id = %sanitize_for_log(&tool_id),
                    error = %e,
                    "tool_call.arguments not valid JSON; wrapping under _arguments for upstream",
                );
                json!({ "_arguments": arguments_raw })
            })
        };
        blocks.push(ContentBlock::ToolUse {
            id: tool_id,
            name,
            input,
            cache_control: None,
            extras: serde_json::Map::new(),
        });
    }
    Ok(())
}

/// Translate `reasoning_details` into Anthropic `Thinking` /
/// `RedactedThinking` blocks for echo on a multi-turn assistant turn.
/// Index-ordered so an upstream that re-orders reasoning blocks
/// doesn't surprise the downstream signature check. Anthropic rejects
/// a `Thinking` block on echo without the `signature` field; when a
/// detail's signature is missing or empty (Anthropic 4.5 occasionally
/// omits `signature_delta` on tool-only thinking turns), the detail
/// is logged at WARN and skipped so replay doesn't 400 on a
/// guaranteed-malformed echo. WARN level (not DEBUG) so operators
/// see the partial echo and can correlate with upstream cache misses
/// or quality drift -- mixed signed/unsigned histories lose ordering
/// fidelity. See CLAUDE.md "Anthropic streaming reasoning replay".
///
/// The `format` tag on a `ReasoningDetail` is CLIENT-SUPPLIED on the
/// request schema, so a caller can tag any payload `anthropic-claude-v1`
/// and reach the `RedactedThinking` arm below with arbitrary `data`,
/// wrapped envelope included. `normalize_replay_invariants` therefore
/// removes such a detail before this runs on a target that omits it, as it
/// does for a content part; `is_anthropic_emittable_detail` decides
/// emittability only and is not a barrier here.
///
/// Skips are recorded into `skips` rather than logged here: the WARNs are
/// aggregated across every assistant turn of one outbound attempt and
/// emitted once, by `translate_messages`. `message_index` labels which
/// canonical turn each skip came from.
fn emit_reasoning_blocks(
    message_index: usize,
    details: &[ReasoningDetail],
    skips: &mut ReasoningSkipTally<'_>,
) -> Result<Vec<ContentBlock>> {
    let mut sorted = details.to_vec();
    sorted.sort_by_key(|d| d.index.unwrap_or(0));

    let mut blocks: Vec<ContentBlock> = Vec::with_capacity(sorted.len());
    for detail in &sorted {
        if !is_anthropic_emittable_detail(detail) {
            skips.record(message_index, detail);
            continue;
        }
        match detail.kind {
            ReasoningDetailKind::Text => {
                let thinking = thinking_detail_text(detail).to_string();
                let signature = detail
                    .payload
                    .get("signature")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                blocks.push(ContentBlock::Thinking {
                    thinking,
                    signature: Some(signature.to_string()),
                    cache_control: None,
                    extras: serde_json::Map::new(),
                });
            }
            ReasoningDetailKind::Encrypted => {
                let data = detail
                    .payload
                    .get("data")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                blocks.push(ContentBlock::RedactedThinking {
                    data: data.to_string(),
                    cache_control: None,
                    extras: serde_json::Map::new(),
                });
            }
            // Neither Summary nor an unrecognized kind (Other) reaches
            // this branch in practice -- both are never-emittable per
            // `is_anthropic_emittable_detail` -- but the match must stay
            // exhaustive.
            ReasoningDetailKind::Summary | ReasoningDetailKind::Other(_) => {}
        }
    }
    Ok(blocks)
}

/// Append the assistant message's text/parts content AFTER the
/// reasoning blocks already pushed. For Text, emits a single Text
/// block (skipped on empty/Null since reasoning-only assistant turns
/// are valid). For Parts, translates each block (after stripping
/// trailing text-after-tool_use, which both Bedrock and Anthropic
/// reject with "tool_use ids were found without tool_result blocks
/// immediately after").
///
/// ToolUse content parts get their id run through `sanitize_tool_id`
/// here -- the same normalization `emit_tool_use_blocks_from_calls`
/// applies -- so a tool call surfacing on both channels cannot reach the
/// wire with two divergent ids. Returns the set of RAW (pre-sanitization)
/// ids emitted as ToolUse blocks so the tool_calls channel can skip only
/// genuine duplicates (same source id), never two distinct calls that
/// merely sanitize to the same value.
fn append_assistant_message_blocks(
    blocks: &mut Vec<ContentBlock>,
    content: &MessageContent,
    carriers: Carriers,
) -> HashSet<String> {
    let mut emitted_tool_ids: HashSet<String> = HashSet::new();
    match content {
        MessageContent::Text(t) if !t.is_empty() => blocks.push(ContentBlock::Text {
            text: t.clone(),
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        }),
        MessageContent::Text(_) | MessageContent::Null => {}
        MessageContent::Parts(parts) => {
            let cleaned = strip_text_after_tool_use(parts);
            for p in &cleaned {
                let (block, tool_id) = translate_assistant_content_part(p, carriers);
                if let Some(tool_id) = tool_id {
                    emitted_tool_ids.insert(tool_id);
                }
                blocks.push(block);
            }
        }
    }
    emitted_tool_ids
}

/// Translate one assistant content part, sanitizing a ToolUse part's id
/// so it matches the normalization the tool_calls channel and the
/// tool_result correlation site (`build_tool_message`) apply -- an
/// unsanitized tool_use id would orphan its sanitized tool_result.
/// Returns the RAW (pre-sanitization) id when the part is a ToolUse so
/// callers can dedupe against the tool_calls channel on the unambiguous
/// source identity: two distinct raw ids (e.g. `call.a` and `call:a`) are
/// separate tool calls and must both survive. The emitted wire block
/// carries the sanitized id, which is injective, so the two do not
/// collide on the wire either. Non-ToolUse parts delegate to the generic
/// `translate_content_part`.
fn translate_assistant_content_part(
    p: &ContentPart,
    carriers: Carriers,
) -> (ContentBlock, Option<String>) {
    let block = translate_content_part(p, carriers);
    match p {
        ContentPart::Known(KnownContentPart::ToolUse { id, .. }) => (block, Some(id.clone())),
        _ => (block, None),
    }
}

/// Assistant-message variant of `translate_simple_content` that strips
/// trailing text-after-tool_use before per-part translation. Called
/// only from `build_assistant_content`. Text/Null arms delegate to
/// `translate_simple_content` so the two stay in lockstep -- only the
/// `Parts` arm needs the strip.
fn translate_assistant_simple_content(c: &MessageContent, carriers: Carriers) -> AnthropicContent {
    match c {
        MessageContent::Parts(parts) => {
            let cleaned = strip_text_after_tool_use(parts);
            AnthropicContent::Blocks(
                cleaned
                    .iter()
                    .map(|p| translate_assistant_content_part(p, carriers).0)
                    .collect(),
            )
        }
        // Text/Null arms are identical to `translate_simple_content`;
        // delegate to keep them in one place.
        _ => translate_simple_content(c, carriers),
    }
}

/// Translate plain message content (no multi-turn reasoning context).
/// Text -> AnthropicContent::Text (cheaper wire form). Parts ->
/// AnthropicContent::Blocks via per-part translation.
fn translate_simple_content(c: &MessageContent, carriers: Carriers) -> AnthropicContent {
    match c {
        MessageContent::Text(t) => AnthropicContent::Text(t.clone()),
        MessageContent::Null => AnthropicContent::Text(String::new()),
        MessageContent::Parts(parts) => AnthropicContent::Blocks(
            parts
                .iter()
                .map(|p| translate_content_part(p, carriers))
                .collect(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Tool-role messages
// ---------------------------------------------------------------------------

/// Fold a run of canonical tool-result turns into ONE user-role message
/// carrying one `tool_result` block per turn, in submission order. A
/// single-element run yields exactly the one-block message this seam has
/// always emitted. Mirrors the Bedrock Converse egress, whose
/// `push_or_coalesce` merges the same synthesized user turns: real
/// Anthropic combines consecutive user turns server-side, but a strict
/// Anthropic-compatible gateway rejects them.
///
/// The joined message carries the union of the run's carried members, the
/// earlier turn winning a name two of them carry; each later member that
/// loses is returned as `(canonical index, name)` for the caller to declare.
///
/// `media_dropped` is set when a tool turn's file part lost its inline bytes
/// to the media placeholder (see [`tool_result_part_value`]).
fn build_tool_message(
    run: &[&Message],
    first: usize,
    carriers: Carriers,
    media_dropped: &mut bool,
) -> (AnthropicMessage, Vec<(usize, String)>) {
    let (extras, replaced) = carriers.joined_messages(run, first);
    let message = AnthropicMessage {
        role: AnthropicRole::User,
        content: AnthropicContent::Blocks(
            run.iter()
                .copied()
                .map(|m| build_tool_result_block(m, carriers, media_dropped))
                .collect(),
        ),
        extras,
    };
    (message, replaced)
}

fn build_tool_result_block(
    msg: &Message,
    carriers: Carriers,
    media_dropped: &mut bool,
) -> ContentBlock {
    // Sanitize to the same charset the tool_use emit uses so a result
    // for an OpenAI-origin id (`call.foo:1`) still correlates with its
    // tool_use block after both are mapped to the same wire id.
    let tool_use_id =
        crate::tool_id::sanitize_tool_id(msg.tool_call_id.as_deref().unwrap_or("")).into_owned();
    // Anthropic tool_result.content accepts either a string or an array
    // of content blocks. We honor whichever shape the canonical message
    // carries.
    let content_val = match &msg.content {
        MessageContent::Text(t) => Value::String(t.clone()),
        MessageContent::Parts(parts) => Value::Array(
            parts
                .iter()
                .map(|p| tool_result_part_value(p, carriers, media_dropped))
                .collect(),
        ),
        MessageContent::Null => Value::Null,
    };
    ContentBlock::ToolResult {
        tool_use_id,
        content: ensure_min_tool_result_content(content_val),
        cache_control: None,
        is_error: None,
        extras: serde_json::Map::new(),
    }
}

/// One canonical tool-turn part as a `tool_result.content` element. A file
/// part with no document form here that still holds inline bytes becomes the
/// media placeholder text, and `media_dropped` is set: the opaque `file`
/// block it would otherwise become carries the bytes in a JSON field, not a
/// media slot. A file reference with no bytes keeps that opaque block.
fn tool_result_part_value(p: &ContentPart, carriers: Carriers, media_dropped: &mut bool) -> Value {
    if let ContentPart::Known(KnownContentPart::File { file, .. }) = p
        && parse_file_document_source(file).is_none()
        && crate::tool_result_blocks::carries_inline_media(file)
    {
        *media_dropped = true;
        return json!({
            "type": "text",
            "text": crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER,
        });
    }
    serde_json::to_value(translate_content_part(p, carriers)).unwrap_or(Value::Null)
}

/// Anthropic rejects `tool_result.content: null` and `content: []`
/// (content must be a string or a non-empty array of content blocks).
/// Empty tool output is a legal, common shape -- a Null-content or
/// empty-array tool message maps to an empty string. Mirrors the Bedrock
/// Converse egress `ensure_min_tool_result_content` guard so the two
/// Anthropic-shape seams agree on the same canonical input; the string
/// form matches Converse's empty-string Text block.
fn ensure_min_tool_result_content(content: Value) -> Value {
    match &content {
        Value::Null => Value::String(String::new()),
        Value::Array(arr) if arr.is_empty() => Value::String(String::new()),
        _ => content,
    }
}

// ---------------------------------------------------------------------------
// Per-role dispatch
// ---------------------------------------------------------------------------

/// Iterate the canonical messages and produce the Anthropic-shaped
/// per-role list.
///
/// `Role::System` turns are governed by `policy`, in the indices of
/// `messages`: a turn the legacy lift already consumed into the wire
/// `system` field is not re-emitted, which would duplicate it; every other
/// one is emitted IN PLACE at its original position as a wire
/// `role: "system"` message, or, when the policy checks its position and the
/// next wire message is a user turn, carried as text into a user message.
///
/// A run of CONSECUTIVE `Role::Tool` turns (the parallel-tool-call reply
/// shape) folds into one user message carrying one `tool_result` block per
/// turn -- see `build_tool_message`. Any non-tool turn ends the run, so
/// tool results separated by an assistant or system turn stay in separate
/// messages and nothing is reordered across the boundary.
///
/// The reasoning-skip and system-turn tallies, by contrast, are flushed
/// HERE. `skips` arrives holding what the turns dropped whole before this
/// walk lost, so one attempt still reports each category once. Every fallible step lives
/// in `translate_messages_threaded`, so no `?` can return past the flush
/// -- the single-emission guarantee is structural rather than a discipline
/// each early return has to remember.
///
/// The accounted-identity ledger the threaded walk fills is verified here
/// before the messages are returned: every position this walk consumes is
/// either emitted or charged to one named lossy term, so an arm that
/// forgets to account for what it dropped fails the request instead of
/// deleting content silently.
///
/// `source_indices` names the client's index of each walked message when an
/// earlier pass removed some (`None`: nothing was removed); every edit the
/// walk declares names the client's index through it.
pub(super) fn translate_messages(
    mut skips: ReasoningSkipTally<'_>,
    messages: &[Message],
    source_indices: Option<&[usize]>,
    policy: SystemTurnPolicy,
    fingerprint: &mut super::request::ClientFingerprintStripTally,
    tap: Option<&routectl_core::wire_check::WireTap>,
    carriers: Carriers,
) -> Result<TranslatedMessages> {
    let id = skips.provider;
    let client = ClientIndices(source_indices);
    let mut system_turns = SystemTurnTally::new(id);
    let mut wire = WireMessages::for_tap(messages.len(), tap, carriers);
    wire.unplaceable_in_place = policy.relocated_after();
    let out = translate_messages_threaded(
        client,
        messages,
        wire,
        policy,
        &mut skips,
        &mut system_turns,
    );
    // The THIRD withhold site on this lane, sharing the caller's tally so a
    // request stripping here and on a canonical surface still counts once.
    // A request can reach both this and the legacy lift (a leading run lifted,
    // a later turn screened here), and the class is counted per request,
    // not per surface.
    if system_turns.billing_blocks_stripped > 0 || system_turns.billing_turns_dropped > 0 {
        fingerprint.record();
    }
    skips.flush();
    system_turns.flush();
    let (wire, ledger) = out?;
    ledger.verify(id, wire.messages.len())?;
    declare_dropped_system_turns(tap, client, &system_turns);
    declare_carried_system_turns(tap, client, &system_turns.carried_turns, &wire.carry_edits);
    declare_joined_member_rewrites(tap, client, &wire.joined_member_rewrites);
    declare_seam_member_adds(tap, client, &wire.seam_member_adds);
    Ok(TranslatedMessages {
        tool_result_media_dropped: wire.tool_result_media_dropped,
        messages: wire.messages,
        origins: WireOrigins(wire.origins),
        lifted_later: wire
            .lifted
            .iter()
            .map(|&walked| client.of(walked))
            .collect(),
    })
}

/// The wire `messages[]` a walk built, and what it left to the lift.
pub(super) struct TranslatedMessages {
    pub(super) messages: Vec<AnthropicMessage>,
    pub(super) origins: WireOrigins,
    /// Client index of each position-checked system turn (a later one, or a
    /// leading one kept beside a canonical `system`) that could stand neither
    /// in place nor in the adjacent user message, in request order: the
    /// caller lifts its text into `system` after the leading run.
    pub(super) lifted_later: Vec<usize>,
    /// Whether a tool turn's file part lost its inline bytes to the media
    /// placeholder; the caller counts it on its own lane.
    pub(super) tool_result_media_dropped: bool,
}

/// Maps the index of a walked message to the client's index of that message.
#[derive(Clone, Copy)]
struct ClientIndices<'a>(Option<&'a [usize]>);

impl ClientIndices<'_> {
    /// The client's index of walked message `walked`. Every walked message
    /// was kept from the request, so it is always named.
    fn of(self, walked: usize) -> usize {
        self.0
            .and_then(|sources| sources.get(walked).copied())
            .unwrap_or(walked)
    }
}

/// The message in the walked `messages` each wire message started from, in
/// wire order. A message joined from several turns (a folded tool run, a
/// same-role pair across a dropped turn) names the first, so it carries more
/// blocks than that turn: a reader matches the turn's blocks before relying
/// on an entry. Empty when unknown.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WireOrigins(Vec<usize>);

impl WireOrigins {
    /// Re-index through `source_indices`, the position each walked message
    /// held before an earlier pass removed messages (`None`: nothing was
    /// removed). Unknown when any entry falls outside it.
    pub(super) fn through(self, source_indices: Option<&[usize]>) -> Self {
        let Some(sources) = source_indices else {
            return self;
        };
        self.0
            .iter()
            .map(|&walked| sources.get(walked).copied())
            .collect::<Option<Vec<usize>>>()
            .map_or_else(Self::default, Self)
    }

    /// The message wire message `wire` started from, if known.
    pub fn source_of(&self, wire: usize) -> Option<usize> {
        self.0.get(wire).copied()
    }
}

/// Declare each carried member of a later turn in a folded tool run that the
/// earlier turn's same-named member replaced on the joined message.
fn declare_joined_member_rewrites(
    tap: Option<&routectl_core::wire_check::WireTap>,
    client: ClientIndices<'_>,
    rewrites: &[(usize, String)],
) {
    for (index, key) in rewrites {
        let index = client.of(*index);
        if let Some(path) = crate::wire_declare::member_pointer(&format!("/messages/{index}"), key)
        {
            super::wire_edits::declare(
                tap,
                routectl_core::wire_check::EditSite::DialectFieldStrip,
                path,
                routectl_core::wire_check::EditKind::Rewrite,
            );
        }
    }
}

/// Declare each carried member a same-role join across a dropped system turn
/// added to the earlier turn.
fn declare_seam_member_adds(
    tap: Option<&routectl_core::wire_check::WireTap>,
    client: ClientIndices<'_>,
    adds: &[(usize, String)],
) {
    for (index, key) in adds {
        let index = client.of(*index);
        if let Some(path) = crate::wire_declare::member_pointer(&format!("/messages/{index}"), key)
        {
            super::wire_edits::declare(
                tap,
                routectl_core::wire_check::EditSite::DialectFieldStrip,
                path,
                routectl_core::wire_check::EditKind::Add,
            );
        }
    }
}

/// Declare each forwarded system turn the screen dropped, and each same-role
/// pair a drop then left adjacent and joined, at the client's indices. A
/// join rewrites the earlier turn's content and removes the later turn.
fn declare_dropped_system_turns(
    tap: Option<&routectl_core::wire_check::WireTap>,
    client: ClientIndices<'_>,
    system_turns: &SystemTurnTally<'_>,
) {
    use routectl_core::wire_check::{EditKind, EditSite};

    for (index, site) in &system_turns.dropped_turns {
        let index = client.of(*index);
        super::wire_edits::declare(tap, *site, format!("/messages/{index}"), EditKind::Remove);
    }
    let site = EditSite::DialectFieldStrip;
    for (into, merged) in &system_turns.merged_turns {
        let (into, merged) = (client.of(*into), client.of(*merged));
        super::wire_edits::declare(
            tap,
            site,
            format!("/messages/{into}/content"),
            EditKind::Rewrite,
        );
        super::wire_edits::declare(tap, site, format!("/messages/{merged}"), EditKind::Remove);
    }
}

/// Declare each system turn whose text was carried into an adjacent user
/// message, at the client's indices: the turn removed, and the change to the
/// message it landed in. A carried turn is a moved system turn, so it shares
/// the lift's site.
fn declare_carried_system_turns(
    tap: Option<&routectl_core::wire_check::WireTap>,
    client: ClientIndices<'_>,
    carried: &[usize],
    edits: &[CarryEdit],
) {
    use routectl_core::wire_check::{EditKind, EditSite};

    let site = EditSite::SystemMessageLift;
    for index in carried {
        let index = client.of(*index);
        super::wire_edits::declare(tap, site, format!("/messages/{index}"), EditKind::Remove);
    }
    for edit in edits {
        let (kind, path) = match *edit {
            CarryEdit::ContentRewrite { into } => (
                EditKind::Rewrite,
                format!("/messages/{}/content", client.of(into)),
            ),
            CarryEdit::BlockAdd { into, block } => (
                EditKind::Add,
                format!("/messages/{}/content/{block}", client.of(into)),
            ),
        };
        super::wire_edits::declare(tap, site, path, kind);
    }
}

/// Test-only shim: drive `translate_messages` without threading a
/// fingerprint tally. Production always threads the caller's tally so the
/// forwarded-turn withhold joins the per-request count; a test asserting
/// message SHAPE has no tally to share and would otherwise have to invent
/// one at every call site.
#[cfg(test)]
pub(super) fn translate_messages_untallied(
    id: &str,
    messages: &[Message],
    policy: SystemTurnPolicy,
) -> Result<Vec<AnthropicMessage>> {
    let mut fingerprint = super::request::ClientFingerprintStripTally::default();
    translate_messages(
        ReasoningSkipTally::new(id),
        messages,
        None,
        policy,
        &mut fingerprint,
        None,
        Carriers::Emit,
    )
    .map(|translated| translated.messages)
}

/// Which canonical `Role::System` turns the legacy lift consumed into the
/// wire `system` field, and where each other one reaches the wire.
///
/// Resolved by the caller from canonical-`system` presence, the lane, the
/// request's provenance and its leading system-turn run, and passed in, never
/// derived here: the walk and the branch that built the wire `system` field
/// must agree on which turns the lift took, and a walk that re-derived it
/// could disagree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SystemTurnPolicy {
    /// Every `Role::System` turn was consumed by the legacy lift: the lane's
    /// target API has no in-message system role.
    Lift,
    /// The first `leading` messages are the leading system-turn run, which
    /// the legacy lift consumed when `lift_leading` is set (no canonical
    /// top-level `system` ships). Every other `Role::System` turn reaches the
    /// wire, placed per `later`: a leading turn the lift left (one beside a
    /// canonical `system`) is placed as a later one is. `relocated_after`
    /// is set when a pass after the assembly removes every system turn from
    /// the body and places each itself: the leading run then rides where it
    /// stands, and so does a turn the walk would otherwise lift, so that the
    /// pass sees where each stood.
    Place {
        leading: usize,
        lift_leading: bool,
        relocated_after: bool,
        later: LaterSystemTurns,
    },
}

/// Where a `Role::System` turn the lift did not consume reaches the wire: a
/// later turn, one after the leading run, or a leading turn kept beside a
/// canonical `system`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum LaterSystemTurns {
    /// In place as a `role: "system"` message wherever the client put it:
    /// a client speaking the Anthropic wire sent that shape itself.
    AsSent,
    /// In place where the wire accepts a system turn (an `assistant` turn
    /// follows, or nothing does), members included. Before any other turn, a
    /// position the wire rejects, the turn never stays: decided on the wire
    /// turn it would be, its blocks ride in the adjacent user message when
    /// that message can hold all of it (text, image and document blocks, and
    /// no member that rides the message itself). Otherwise its text is
    /// lifted into `system` after the leading run (after the canonical
    /// `system` when one ships), and what the lift cannot carry is counted
    /// and declared as for any lifted turn.
    PositionChecked,
}

impl SystemTurnPolicy {
    /// No turn lifted; every system turn rides in place as sent.
    #[cfg(test)]
    pub(super) const FORWARD: Self = Self::Place {
        leading: 0,
        lift_leading: false,
        relocated_after: false,
        later: LaterSystemTurns::AsSent,
    };

    /// Whether the lift consumed the `Role::System` turn at `index`.
    pub(super) const fn lifts(self, index: usize) -> bool {
        match self {
            Self::Lift => true,
            Self::Place {
                leading,
                lift_leading,
                ..
            } => lift_leading && index < leading,
        }
    }

    /// The messages the lift reads: all of them, the leading run, or none.
    /// The slice starts at index 0, so its indices are the request's own.
    pub(super) fn lifted_messages(self, messages: &[Message]) -> &[Message] {
        match self {
            Self::Lift => messages,
            Self::Place {
                leading,
                lift_leading: true,
                ..
            } => &messages[..leading.min(messages.len())],
            Self::Place { .. } => &[],
        }
    }

    /// Whether the system turn at `index` is placed by its position rather
    /// than shipped where it stands: every turn the lift did not consume, the
    /// leading run's included unless it stays in place, once the request is
    /// position-checked.
    const fn position_checks(self, index: usize) -> bool {
        match self {
            Self::Lift => false,
            Self::Place {
                leading,
                relocated_after,
                later,
                ..
            } => {
                matches!(later, LaterSystemTurns::PositionChecked)
                    && !self.lifts(index)
                    && (index >= leading || !relocated_after)
            }
        }
    }

    /// The same policy over the messages left after an earlier pass removed
    /// some (`source_indices` names where each kept one stood; `None`:
    /// nothing was removed). The leading run is a prefix of the request, so
    /// what is kept of it is a prefix of the kept messages.
    pub(super) fn through(self, source_indices: Option<&[usize]>) -> Self {
        match (self, source_indices) {
            (
                Self::Place {
                    leading,
                    lift_leading,
                    relocated_after,
                    later,
                },
                Some(sources),
            ) => Self::Place {
                leading: sources.iter().take_while(|&&s| s < leading).count(),
                lift_leading,
                relocated_after,
                later,
            },
            (policy, _) => policy,
        }
    }

    /// Whether the system turn at `index` reaches the wire as a
    /// `role: "system"` message whatever follows it, once it survives the
    /// screen. A position-checked turn never does: what follows it decides.
    const fn always_in_place(self, index: usize) -> bool {
        !self.lifts(index) && !self.position_checks(index)
    }

    /// Whether a pass after the assembly relocates every system turn, so a
    /// turn the walk cannot place rides where it stands instead of being
    /// lifted.
    const fn relocated_after(self) -> bool {
        matches!(
            self,
            Self::Place {
                relocated_after: true,
                ..
            }
        )
    }
}

/// Aggregated system-turn diagnostics for ONE outbound attempt: one DEBUG
/// line naming how many turns were forwarded, and one DEBUG line when the
/// screen stripped a billing/attribution block or omitted an empty turn.
/// That line counts billing BLOCKS, so a turn that loses only its billing
/// block is reported the same as a turn removed wholesale, and counts empty
/// turns separately; it fires at most once per request. No message content
/// reaches either line.
struct SystemTurnTally<'a> {
    provider: &'a str,
    forwarded: usize,
    carried: usize,
    lifted: usize,
    billing_blocks_stripped: usize,
    billing_turns_dropped: usize,
    empty_turns_dropped: usize,
    breakpoints_moved: usize,
    breakpoints_dropped: usize,
    merges_skipped: usize,
    /// Canonical index of each forwarded system turn the screen dropped,
    /// with the site that dropped it.
    dropped_turns: Vec<(usize, routectl_core::wire_check::EditSite)>,
    /// `(into, merged)` canonical indices of the same-role pairs joined
    /// across a dropped turn.
    merged_turns: Vec<(usize, usize)>,
    /// Canonical index of each system turn whose text rode in an adjacent
    /// user message.
    carried_turns: Vec<usize>,
}

impl<'a> SystemTurnTally<'a> {
    const fn new(provider: &'a str) -> Self {
        Self {
            provider,
            forwarded: 0,
            carried: 0,
            lifted: 0,
            billing_blocks_stripped: 0,
            billing_turns_dropped: 0,
            empty_turns_dropped: 0,
            breakpoints_moved: 0,
            breakpoints_dropped: 0,
            merges_skipped: 0,
            dropped_turns: Vec::new(),
            merged_turns: Vec::new(),
            carried_turns: Vec::new(),
        }
    }

    const fn record_placed(&mut self, in_place: usize, carried: usize, lifted: usize) {
        self.forwarded = self.forwarded.saturating_add(in_place);
        self.carried = self.carried.saturating_add(carried);
        self.lifted = self.lifted.saturating_add(lifted);
    }

    const fn record_forwarded(&mut self) {
        self.forwarded = self.forwarded.saturating_add(1);
    }

    const fn record_billing_stripped(&mut self, blocks: usize) {
        self.billing_blocks_stripped = self.billing_blocks_stripped.saturating_add(blocks);
    }

    const fn record_billing_dropped_turn(&mut self) {
        self.billing_turns_dropped = self.billing_turns_dropped.saturating_add(1);
    }

    const fn record_empty_dropped_turn(&mut self) {
        self.empty_turns_dropped = self.empty_turns_dropped.saturating_add(1);
    }

    const fn record_merges_skipped(&mut self, skipped: usize) {
        self.merges_skipped = self.merges_skipped.saturating_add(skipped);
    }

    const fn record_breakpoint(&mut self, fate: BreakpointFate) {
        match fate {
            BreakpointFate::Moved => {
                self.breakpoints_moved = self.breakpoints_moved.saturating_add(1);
            }
            BreakpointFate::Dropped => {
                self.breakpoints_dropped = self.breakpoints_dropped.saturating_add(1);
            }
        }
    }

    fn flush(&self) {
        if self.forwarded > 0 || self.carried > 0 || self.lifted > 0 {
            tracing::debug!(
                provider = self.provider,
                system_turns_forwarded = self.forwarded,
                system_turns_carried_into_user_turn = self.carried,
                system_turns_lifted_into_system = self.lifted,
                "placing mid-conversation system turns: in place as a system turn, or in \
                 the adjacent user turn where a system turn cannot stand, or lifted into \
                 the system field when that user turn cannot hold all of it"
            );
        }
        if self.billing_blocks_stripped > 0 || self.empty_turns_dropped > 0 {
            tracing::debug!(
                provider = self.provider,
                system_blocks_stripped = self.billing_blocks_stripped,
                system_turns_dropped = self.billing_turns_dropped,
                system_turns_dropped_empty = self.empty_turns_dropped,
                system_turn_breakpoints_moved = self.breakpoints_moved,
                system_turn_breakpoints_dropped = self.breakpoints_dropped,
                system_turn_merges_skipped = self.merges_skipped,
                "anthropic-api egress: forwarded Role::System and developer turns screened; \
                 Claude Code billing/attribution blocks are dropped, and a turn left with no \
                 content, or arriving empty or blank-text-only, is omitted entirely",
            );
        }
    }
}

/// Accounted-identity ledger over ONE `messages[]` walk. The invariant is
/// NOT "in == out": the tool-run fold legitimately collapses N turns into
/// one message, the three system-turn terms below are deliberate losses, and
/// a same-role pair a dropped system turn left adjacent merges into one
/// message. Each is counted explicitly, so the identity holds exactly and an
/// unaccounted drop is a hard error rather than silent deletion.
#[derive(Default)]
struct MessageLedger {
    consumed: usize,
    tool_turns_consumed: usize,
    tool_runs_emitted: usize,
    system_turns_consumed_by_lift: usize,
    system_turns_dropped_by_billing_strip: usize,
    system_turns_dropped_as_empty: usize,
    merged_across_dropped_system_turn: usize,
    system_turns_carried_into_user_turn: usize,
}

impl MessageLedger {
    /// How many wire messages the accounted terms say this walk must have
    /// emitted. Saturating because every term counts positions the walk
    /// itself visited, so none can exceed `consumed`.
    const fn expected_emitted(&self) -> usize {
        let folded = self
            .tool_turns_consumed
            .saturating_sub(self.tool_runs_emitted);
        self.consumed
            .saturating_sub(folded)
            .saturating_sub(self.system_turns_consumed_by_lift)
            .saturating_sub(self.system_turns_dropped_by_billing_strip)
            .saturating_sub(self.system_turns_dropped_as_empty)
            .saturating_sub(self.merged_across_dropped_system_turn)
            .saturating_sub(self.system_turns_carried_into_user_turn)
    }

    fn verify(&self, id: &str, emitted: usize) -> Result<()> {
        let expected = self.expected_emitted();
        if emitted == expected {
            return Ok(());
        }
        Err(Error::normalize_request(
            id,
            format!(
                "message translation lost content: emitted {emitted} wire messages, \
                 accounted for {expected} (consumed {}, tool turns {} folded into {} \
                 messages, system turns {} consumed by the legacy lift, {} dropped \
                 by the billing/attribution screen and {} dropped as empty, {} \
                 messages merged across a dropped system turn, {} system turns \
                 carried into a user turn)",
                self.consumed,
                self.tool_turns_consumed,
                self.tool_runs_emitted,
                self.system_turns_consumed_by_lift,
                self.system_turns_dropped_by_billing_strip,
                self.system_turns_dropped_as_empty,
                self.merged_across_dropped_system_turn,
                self.system_turns_carried_into_user_turn,
            ),
            RefusalReason::TranslationAccounting,
        ))
    }
}

/// The per-role walk itself, threading the reasoning-skip tally through
/// every assistant turn and filling the accounted-identity ledger. Holds
/// every `?` in the translation so its caller can flush the tallies
/// unconditionally.
fn translate_messages_threaded(
    client: ClientIndices<'_>,
    messages: &[Message],
    mut wire: WireMessages,
    policy: SystemTurnPolicy,
    skips: &mut ReasoningSkipTally<'_>,
    system_turns: &mut SystemTurnTally<'_>,
) -> Result<(WireMessages, MessageLedger)> {
    let id = skips.provider;
    let carriers = wire.carriers;
    let mut ledger = MessageLedger {
        consumed: messages.len(),
        ..MessageLedger::default()
    };
    let mut i = 0usize;
    while i < messages.len() {
        let msg = &messages[i];
        match &msg.role {
            Role::System => {
                if policy.lifts(i) {
                    ledger.system_turns_consumed_by_lift += 1;
                } else {
                    let placement = if policy.always_in_place(i) {
                        Placement::InPlace
                    } else {
                        Placement::ByPosition
                    };
                    emit_forwarded_system_turn(
                        i,
                        msg,
                        placement,
                        &mut wire,
                        &mut ledger,
                        system_turns,
                    );
                }
                i += 1;
            }
            Role::User => {
                wire.push(
                    i,
                    AnthropicMessage {
                        role: AnthropicRole::User,
                        content: translate_simple_content(&msg.content, carriers),
                        extras: carriers.message(msg),
                    },
                    &mut ledger,
                );
                i += 1;
            }
            Role::Assistant => {
                wire.push(
                    i,
                    AnthropicMessage {
                        role: AnthropicRole::Assistant,
                        content: build_assistant_content(id, client.of(i), msg, carriers, skips)?,
                        extras: carriers.message(msg),
                    },
                    &mut ledger,
                );
                i += 1;
            }
            Role::Tool => {
                let (run, run_end) = collect_tool_run(messages, i);
                ledger.tool_turns_consumed += run.len();
                ledger.tool_runs_emitted += 1;
                let (joined, replaced) =
                    build_tool_message(&run, i, carriers, &mut wire.tool_result_media_dropped);
                wire.joined_member_rewrites.extend(replaced);
                wire.push(i, joined, &mut ledger);
                i = run_end;
            }
            // This function serves callers whose ingress dialect is
            // Anthropic's own as well as callers translating in from other
            // dialects; `AnthropicRole` has no slot for an unrecognized tag,
            // so the closest legal wire value -- `user`, mirroring the
            // ingress-side default for an unrecognized role -- is the
            // shared answer either way, logged once rather than coerced
            // silently. This is a forward-compat seed: not yet eligible for
            // removal until real unrecognized-role traffic is observed.
            Role::Other(tag) => {
                tracing::debug!(
                    provider = id,
                    role = %sanitize_for_log(tag),
                    "anthropic egress: unrecognized message role forwarded as user"
                );
                emit_other_role_turn(i, msg, &mut wire, &mut ledger, system_turns);
                i += 1;
            }
        }
    }
    wire.release_held();
    system_turns.record_merges_skipped(wire.merges_skipped);
    system_turns.record_placed(wire.held_in_place, wire.carried.len(), wire.lifted.len());
    ledger.system_turns_carried_into_user_turn += wire.carried.len();
    ledger.system_turns_consumed_by_lift += wire.lifted.len();
    system_turns.merged_turns = std::mem::take(&mut wire.merged);
    system_turns.carried_turns = std::mem::take(&mut wire.carried);
    Ok((wire, ledger))
}

/// The wire `messages[]` under construction. A forwarded system turn the
/// screen drops leaves a seam where it stood; the next message pushed across
/// that seam joins its predecessor when both carry the same conversational
/// role, so the drop never manufactures an adjacent user/user or
/// assistant/assistant pair the caller did not send. Mirrors
/// `build_tool_message`: real Anthropic combines consecutive same-role turns
/// server-side, but a strict Anthropic-compatible gateway rejects them.
///
/// The merge is best-effort: when joining the two would need a reorder to
/// be legal (see `merge_keeps_block_order_legal`), the pair is left
/// adjacent, the same shape a caller-sent same-role pair ships as.
struct WireMessages {
    messages: Vec<AnthropicMessage>,
    /// Whether a tool turn's file part lost its inline bytes to the media
    /// placeholder.
    tool_result_media_dropped: bool,
    after_dropped_system_turn: bool,
    merges_skipped: usize,
    /// Canonical index of the message each wire message started from.
    origins: Vec<usize>,
    /// Whether the joins below are recorded: only for an admitted tap, the
    /// one consumer of the joins they name.
    records_joins: bool,
    /// `(into, merged)` canonical indices of each same-role pair joined
    /// across a dropped system turn.
    merged: Vec<(usize, usize)>,
    /// Whether the request's carried members ride the wire.
    carriers: Carriers,
    /// `(canonical index, name)` of each carried member of a later turn in
    /// a folded tool run, or in a same-role pair joined across a dropped
    /// system turn, that the earlier turn's same-named member replaced.
    joined_member_rewrites: Vec<(usize, String)>,
    /// `(canonical index, name)` of each carried member a same-role join
    /// across a dropped system turn added to the earlier turn from the later.
    seam_member_adds: Vec<(usize, String)>,
    /// Position-checked system turns waiting for the next wire message,
    /// which decides where they go.
    held: Vec<HeldSystemTurn>,
    /// How many held turns were released in place as `role: "system"`.
    held_in_place: usize,
    /// Whether a held turn no user message can take whole stays in place
    /// rather than being left to the lift (see
    /// [`SystemTurnPolicy::relocated_after`]).
    unplaceable_in_place: bool,
    /// Canonical index of each held turn whose text was carried into an
    /// adjacent user message.
    carried: Vec<usize>,
    /// Canonical index of each held turn a user message could not take
    /// whole, left for the caller to lift into `system`.
    lifted: Vec<usize>,
    /// What each carry did to the user message it landed in, at walked
    /// indices; recorded only when `records_joins`.
    carry_edits: Vec<CarryEdit>,
}

/// One change a carry made to the user message it landed in, naming that
/// message by its walked index.
#[derive(Clone, Copy)]
enum CarryEdit {
    /// A string content became an array.
    ContentRewrite { into: usize },
    /// An array content gained the block at `block`.
    BlockAdd { into: usize, block: usize },
}

/// A position-checked system turn that survived the screen, not yet placed.
struct HeldSystemTurn {
    origin: usize,
    message: AnthropicMessage,
}

impl HeldSystemTurn {
    /// Whether a user message can take this turn whole: every block is one a
    /// user message carries anywhere (text, image, document), and no member
    /// rides the message itself, which has no slot for it inside another.
    fn fits_a_user_message(&self) -> bool {
        self.message.extras.is_empty()
            && match &self.message.content {
                AnthropicContent::Text(_) => true,
                AnthropicContent::Blocks(blocks) => blocks.iter().all(|block| {
                    matches!(
                        block,
                        ContentBlock::Text { .. }
                            | ContentBlock::Image { .. }
                            | ContentBlock::Document { .. }
                    )
                }),
            }
    }
}

/// How a system turn the lift did not consume is placed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Placement {
    /// As a `role: "system"` message where it stands.
    InPlace,
    /// Where the next wire message allows: see
    /// [`LaterSystemTurns::PositionChecked`].
    ByPosition,
}

/// What joining a later message's carried members into an earlier one did.
struct JoinedMembers {
    /// Names the earlier message did not carry, now carried from the later.
    added: Vec<String>,
    /// Names both carried with different values; the earlier value is kept.
    replaced: Vec<String>,
}

/// Union `later` into `earlier`, the earlier message winning a name both
/// carry: the same rule as a folded tool run.
fn join_members(earlier: &mut Map<String, Value>, later: Map<String, Value>) -> JoinedMembers {
    let mut joined = JoinedMembers {
        added: Vec::new(),
        replaced: Vec::new(),
    };
    for (key, value) in later {
        match earlier.get(&key) {
            None => {
                joined.added.push(key.clone());
                earlier.insert(key, value);
            }
            Some(kept) if *kept != value => joined.replaced.push(key),
            Some(_) => {}
        }
    }
    joined
}

/// Where a cache breakpoint carried by a dropped system turn ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BreakpointFate {
    /// Re-anchored on the last block of the preceding wire message that can
    /// bear one.
    Moved,
    /// No preceding wire message had a block that can bear one.
    Dropped,
}

impl WireMessages {
    /// An empty list for `capacity` messages, recording joins only when
    /// `tap` is admitted.
    fn for_tap(
        capacity: usize,
        tap: Option<&routectl_core::wire_check::WireTap>,
        carriers: Carriers,
    ) -> Self {
        Self {
            messages: Vec::with_capacity(capacity),
            tool_result_media_dropped: false,
            after_dropped_system_turn: false,
            merges_skipped: 0,
            origins: Vec::with_capacity(capacity),
            records_joins: tap.is_some_and(routectl_core::wire_check::WireTap::is_admitted),
            merged: Vec::new(),
            carriers,
            joined_member_rewrites: Vec::new(),
            seam_member_adds: Vec::new(),
            held: Vec::new(),
            held_in_place: 0,
            unplaceable_in_place: false,
            carried: Vec::new(),
            lifted: Vec::new(),
            carry_edits: Vec::new(),
        }
    }

    /// Hold a position-checked system turn until the next wire message.
    fn hold(&mut self, origin: usize, message: AnthropicMessage) {
        self.held.push(HeldSystemTurn { origin, message });
    }

    /// Ship every held turn in place: the message that follows them is not a
    /// user turn, or nothing follows.
    fn release_held(&mut self) {
        for held in std::mem::take(&mut self.held) {
            self.messages.push(held.message);
            self.origins.push(held.origin);
            self.held_in_place += 1;
        }
    }

    /// Carry every held turn into a user message, since a system turn
    /// directly before user turn `next` is a position the wire rejects:
    /// appended to the preceding wire message when that is a user message,
    /// otherwise placed at the start of `next`, after any `tool_result`
    /// blocks, which must lead it. A turn no user message can take whole is
    /// left to the lift instead, or with `unplaceable_in_place` shipped in
    /// place before `next`.
    fn carry_held(&mut self, next_origin: usize, next: &mut AnthropicMessage) {
        let (held, unplaceable): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(HeldSystemTurn::fits_a_user_message);
        if !held.is_empty() {
            self.carry_into_user(held, next_origin, next);
        }
        if self.unplaceable_in_place {
            self.held = unplaceable;
            self.release_held();
        } else {
            self.lifted.extend(unplaceable.iter().map(|h| h.origin));
        }
    }

    /// Carry `held` into the preceding wire message when that is a user
    /// message, else into the start of `next` after its `tool_result` blocks.
    fn carry_into_user(
        &mut self,
        held: Vec<HeldSystemTurn>,
        next_origin: usize,
        next: &mut AnthropicMessage,
    ) {
        self.carried.extend(held.iter().map(|h| h.origin));
        let carried: Vec<ContentBlock> = held
            .into_iter()
            .flat_map(|h| content_into_blocks(h.message.content))
            .collect();
        let preceding_user = self
            .messages
            .last_mut()
            .zip(self.origins.last().copied())
            .filter(|(last, _)| matches!(last.role, AnthropicRole::User));
        let (target, into, at) = match preceding_user {
            Some((last, into)) => {
                let at = block_count(&last.content);
                (last, into, at)
            }
            None => {
                let at = leading_tool_results(&next.content);
                (next, next_origin, at)
            }
        };
        if self.records_joins {
            self.carry_edits
                .extend(carry_edits(into, &target.content, at, carried.len()));
        }
        let mut blocks = content_into_blocks(std::mem::replace(
            &mut target.content,
            AnthropicContent::Blocks(Vec::new()),
        ));
        blocks.splice(at..at, carried);
        target.content = AnthropicContent::Blocks(blocks);
    }

    fn push(&mut self, origin: usize, mut msg: AnthropicMessage, ledger: &mut MessageLedger) {
        if !self.held.is_empty() {
            if matches!(msg.role, AnthropicRole::User) {
                self.carry_held(origin, &mut msg);
            } else {
                self.release_held();
            }
        }
        let across_seam = std::mem::take(&mut self.after_dropped_system_turn);
        if across_seam
            && let Some(last) = self.messages.last_mut()
            && is_same_conversational_role(&last.role, &msg.role)
        {
            if !merge_keeps_block_order_legal(last, &msg) {
                self.merges_skipped += 1;
                self.messages.push(msg);
                self.origins.push(origin);
                return;
            }
            let mut blocks = content_into_blocks(std::mem::replace(
                &mut last.content,
                AnthropicContent::Blocks(Vec::new()),
            ));
            blocks.extend(content_into_blocks(msg.content));
            last.content = AnthropicContent::Blocks(blocks);
            let joined = join_members(&mut last.extras, msg.extras);
            ledger.merged_across_dropped_system_turn += 1;
            if self.records_joins
                && let Some(&into) = self.origins.last()
            {
                self.merged.push((into, origin));
                self.seam_member_adds
                    .extend(joined.added.into_iter().map(|key| (into, key)));
                self.joined_member_rewrites
                    .extend(joined.replaced.into_iter().map(|key| (origin, key)));
            }
            return;
        }
        self.messages.push(msg);
        self.origins.push(origin);
    }

    /// Record that a forwarded system turn was dropped here. A cache
    /// breakpoint on it is moved rather than lost: the router counts a
    /// marker anywhere in `messages[]` as caller-supplied and withholds its
    /// own placement, so dropping it would ship the request with no
    /// breakpoint at all. The preceding message ends exactly where the
    /// dropped turn's prefix ended, so the move keeps the cached prefix and
    /// the breakpoint count can only fall.
    fn drop_system_turn(&mut self, breakpoint: Option<CacheControl>) -> Option<BreakpointFate> {
        self.after_dropped_system_turn = true;
        let cc = breakpoint?;
        Some(if self.anchor_breakpoint(cc) {
            BreakpointFate::Moved
        } else {
            BreakpointFate::Dropped
        })
    }

    fn anchor_breakpoint(&mut self, cc: CacheControl) -> bool {
        let Some(last) = self.messages.last_mut() else {
            return false;
        };
        if let AnthropicContent::Text(text) = &last.content {
            if text.trim().is_empty() {
                return false;
            }
            last.content = AnthropicContent::Blocks(vec![plain_text_block(text.clone())]);
        }
        let AnthropicContent::Blocks(blocks) = &mut last.content else {
            return false;
        };
        let Some(slot) = blocks.iter_mut().rev().find_map(breakpoint_slot) else {
            return false;
        };
        // A marker already on the anchor block wins: the two collapse into
        // one breakpoint at the same prefix boundary.
        if slot.is_none() {
            *slot = Some(cc);
        }
        true
    }
}

const fn is_same_conversational_role(a: &AnthropicRole, b: &AnthropicRole) -> bool {
    matches!(
        (a, b),
        (AnthropicRole::User, AnthropicRole::User)
            | (AnthropicRole::Assistant, AnthropicRole::Assistant)
    )
}

/// Whether appending `later`'s blocks to `earlier` yields a message Anthropic
/// accepts without reordering anything: `tool_result` blocks must lead a
/// user message, and thinking blocks must lead an assistant message. Thinking
/// already in `earlier` stays first, so only `later` is checked for it.
fn merge_keeps_block_order_legal(earlier: &AnthropicMessage, later: &AnthropicMessage) -> bool {
    match later.role {
        AnthropicRole::User => {
            !(starts_with_tool_result(&later.content) && has_non_tool_result(&earlier.content))
        }
        AnthropicRole::Assistant => !has_thinking(&later.content),
        AnthropicRole::System => true,
    }
}

fn starts_with_tool_result(content: &AnthropicContent) -> bool {
    matches!(
        content,
        AnthropicContent::Blocks(blocks)
            if matches!(blocks.first(), Some(ContentBlock::ToolResult { .. }))
    )
}

fn has_non_tool_result(content: &AnthropicContent) -> bool {
    match content {
        AnthropicContent::Text(text) => !text.is_empty(),
        AnthropicContent::Blocks(blocks) => blocks
            .iter()
            .any(|b| !matches!(b, ContentBlock::ToolResult { .. })),
    }
}

fn has_thinking(content: &AnthropicContent) -> bool {
    matches!(
        content,
        AnthropicContent::Blocks(blocks) if blocks.iter().any(|b| matches!(
            b,
            ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. }
        ))
    )
}

/// Block form of a message's content, for a merge. An empty string carrier
/// becomes no block: Anthropic rejects an empty text block.
fn content_into_blocks(content: AnthropicContent) -> Vec<ContentBlock> {
    match content {
        AnthropicContent::Text(text) if text.is_empty() => Vec::new(),
        AnthropicContent::Text(text) => vec![plain_text_block(text)],
        AnthropicContent::Blocks(blocks) => blocks,
    }
}

/// How many blocks `content` holds in block form.
fn block_count(content: &AnthropicContent) -> usize {
    match content {
        AnthropicContent::Text(text) => usize::from(!text.is_empty()),
        AnthropicContent::Blocks(blocks) => blocks.len(),
    }
}

/// How many `tool_result` blocks lead `content`; they must stay first.
fn leading_tool_results(content: &AnthropicContent) -> usize {
    match content {
        AnthropicContent::Text(_) => 0,
        AnthropicContent::Blocks(blocks) => blocks
            .iter()
            .take_while(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .count(),
    }
}

/// The edits carrying `count` blocks into message `into` at block `at` makes
/// to its content: a string becomes an array, which rewrites it whole, and
/// an array gains one element per block.
fn carry_edits(into: usize, content: &AnthropicContent, at: usize, count: usize) -> Vec<CarryEdit> {
    match content {
        AnthropicContent::Text(_) => vec![CarryEdit::ContentRewrite { into }],
        AnthropicContent::Blocks(_) => (at..at + count)
            .map(|block| CarryEdit::BlockAdd { into, block })
            .collect(),
    }
}

fn plain_text_block(text: String) -> ContentBlock {
    ContentBlock::Text {
        text,
        cache_control: None,
        citations: None,
        extras: serde_json::Map::new(),
    }
}

/// The `cache_control` slot of a block Anthropic accepts a breakpoint on.
/// Thinking blocks cannot bear one, and Anthropic rejects a breakpoint on
/// blank text.
fn breakpoint_slot(block: &mut ContentBlock) -> Option<&mut Option<CacheControl>> {
    match block {
        ContentBlock::Text {
            text,
            cache_control,
            ..
        } if !text.trim().is_empty() => Some(cache_control),
        ContentBlock::Text { .. }
        | ContentBlock::Thinking { .. }
        | ContentBlock::RedactedThinking { .. } => None,
        ContentBlock::Image { cache_control, .. }
        | ContentBlock::Document { cache_control, .. }
        | ContentBlock::ToolUse { cache_control, .. }
        | ContentBlock::ToolResult { cache_control, .. }
        | ContentBlock::Other { cache_control, .. } => Some(cache_control),
    }
}

/// Screen one forwarded system turn and either emit it in place or drop it,
/// charging the drop to its ledger term and carrying its breakpoint over the
/// seam.
fn emit_forwarded_system_turn(
    index: usize,
    msg: &Message,
    placement: Placement,
    wire: &mut WireMessages,
    ledger: &mut MessageLedger,
    system_turns: &mut SystemTurnTally<'_>,
) {
    let content = &msg.content;
    let screened = screen_forwarded_system_content(content);
    system_turns.record_billing_stripped(screened.blocks_stripped);
    match screened.verdict {
        SystemTurnVerdict::Forward(kept) => {
            let message = AnthropicMessage {
                role: AnthropicRole::System,
                content: translate_simple_content(&kept, wire.carriers),
                extras: wire.carriers.message(msg),
            };
            match placement {
                Placement::InPlace => {
                    wire.push(index, message, ledger);
                    system_turns.record_forwarded();
                }
                Placement::ByPosition => wire.hold(index, message),
            }
            return;
        }
        SystemTurnVerdict::DroppedBilling => {
            system_turns.record_billing_dropped_turn();
            ledger.system_turns_dropped_by_billing_strip += 1;
            system_turns.dropped_turns.push((
                index,
                routectl_core::wire_check::EditSite::ClientFingerprintStrip,
            ));
        }
        SystemTurnVerdict::DroppedEmpty => {
            system_turns.record_empty_dropped_turn();
            ledger.system_turns_dropped_as_empty += 1;
            system_turns.dropped_turns.push((
                index,
                routectl_core::wire_check::EditSite::DialectFieldStrip,
            ));
        }
    }
    if let Some(fate) = wire.drop_system_turn(last_breakpoint(content)) {
        system_turns.record_breakpoint(fate);
    }
}

/// Emit one unrecognized-role turn as `user`. A `developer` turn speaks with
/// system authority, so the billing/attribution block is withheld from it the
/// same way it is from a forwarded system turn, before the coercion erases the
/// role that marked it; a turn left with nothing is dropped like one.
fn emit_other_role_turn(
    index: usize,
    msg: &Message,
    wire: &mut WireMessages,
    ledger: &mut MessageLedger,
    system_turns: &mut SystemTurnTally<'_>,
) {
    let carriers = wire.carriers;
    let user_turn = |content: &MessageContent| AnthropicMessage {
        role: AnthropicRole::User,
        content: translate_simple_content(content, carriers),
        extras: carriers.message(msg),
    };
    if !crate::system_filter::system_message_carries_billing_block(msg) {
        wire.push(index, user_turn(&msg.content), ledger);
        return;
    }
    let parts_before = match &msg.content {
        MessageContent::Parts(parts) => parts.len(),
        MessageContent::Text(_) | MessageContent::Null => 1,
    };
    if let Some(kept) = crate::system_filter::without_billing_attribution(msg) {
        let parts_after = match &kept.content {
            MessageContent::Parts(parts) => parts.len(),
            MessageContent::Text(_) | MessageContent::Null => 1,
        };
        system_turns.record_billing_stripped(parts_before.saturating_sub(parts_after));
        wire.push(index, user_turn(&kept.content), ledger);
        return;
    }
    system_turns.record_billing_stripped(parts_before);
    system_turns.record_billing_dropped_turn();
    ledger.system_turns_dropped_by_billing_strip += 1;
    system_turns.dropped_turns.push((
        index,
        routectl_core::wire_check::EditSite::ClientFingerprintStrip,
    ));
    if let Some(fate) = wire.drop_system_turn(last_breakpoint(&msg.content)) {
        system_turns.record_breakpoint(fate);
    }
}

/// The last cache breakpoint a turn carries, if any. A turn carrying several
/// collapses to its last one, the boundary that covers the longest prefix.
fn last_breakpoint(content: &MessageContent) -> Option<CacheControl> {
    match content {
        MessageContent::Parts(parts) => parts.iter().rev().find_map(|p| p.cache_control().cloned()),
        MessageContent::Text(_) | MessageContent::Null => None,
    }
}

/// Whether a forwarded `Role::System` turn with `content` survives the
/// screen and ships in place, rather than being dropped as empty or as the
/// billing fingerprint alone.
fn forwarded_system_turn_reaches_wire(content: &MessageContent) -> bool {
    matches!(
        screen_forwarded_system_content(content).verdict,
        SystemTurnVerdict::Forward(_)
    )
}

/// Screen one forwarded `Role::System` turn's content before it reaches
/// the wire.
///
/// Two rules:
/// - Content that would translate to an empty system turn (`Null`, an empty
///   string, `Parts` carrying no blocks, or a kept set whose every block is
///   blank text) drops the turn. Anthropic rejects a system turn with no
///   content, and such a turn carries nothing the model would read, so it
///   is omitted rather than shipped or refused. The blank test mirrors
///   `SystemContent::is_blank` on the canonical path; a non-text block is
///   never blank.
/// - Every block that can carry text runs through the shared Claude Code
///   billing/attribution predicate -- a typed text block, an unrecognized
///   block carrying a `text` field, and a document source alike. Forwarding
///   verbatim would otherwise open a third bypass of the strip that already
///   covers the canonical `system` and the legacy lift, leaking the client
///   fingerprint to a non-Anthropic host. Matching blocks are dropped.
///
/// `blocks_stripped` counts the dropped billing BLOCKS, so a turn that
/// loses only part of its content is reported as loudly as one removed
/// wholesale.
fn screen_forwarded_system_content(content: &MessageContent) -> ScreenedSystemContent {
    match content {
        MessageContent::Null => ScreenedSystemContent::empty(0),
        MessageContent::Text(text) => {
            if crate::system_filter::is_billing_attribution_block(text) {
                ScreenedSystemContent {
                    verdict: SystemTurnVerdict::DroppedBilling,
                    blocks_stripped: 1,
                }
            } else if text.trim().is_empty() {
                ScreenedSystemContent::empty(0)
            } else {
                ScreenedSystemContent {
                    verdict: SystemTurnVerdict::Forward(MessageContent::Text(text.clone())),
                    blocks_stripped: 0,
                }
            }
        }
        MessageContent::Parts(parts) => screen_forwarded_system_parts(parts),
    }
}

fn screen_forwarded_system_parts(parts: &[ContentPart]) -> ScreenedSystemContent {
    let kept: Vec<ContentPart> = parts
        .iter()
        .filter(|p| !crate::system_filter::is_billing_attribution_part(p))
        .cloned()
        .collect();
    let blocks_stripped = parts.len().saturating_sub(kept.len());
    if kept.is_empty() && blocks_stripped > 0 {
        return ScreenedSystemContent {
            verdict: SystemTurnVerdict::DroppedBilling,
            blocks_stripped,
        };
    }
    // `all` is vacuously true on an empty set, so an empty `Parts` lands
    // here as well.
    if kept.iter().all(is_blank_text_part) {
        return ScreenedSystemContent::empty(blocks_stripped);
    }
    ScreenedSystemContent {
        verdict: SystemTurnVerdict::Forward(MessageContent::Parts(kept)),
        blocks_stripped,
    }
}

/// Outcome of the forwarded-system screen: what happens to the turn, and how
/// many billing blocks the screen removed, so the aggregated line counts
/// partial strips too.
struct ScreenedSystemContent {
    verdict: SystemTurnVerdict,
    blocks_stripped: usize,
}

impl ScreenedSystemContent {
    const fn empty(blocks_stripped: usize) -> Self {
        Self {
            verdict: SystemTurnVerdict::DroppedEmpty,
            blocks_stripped,
        }
    }
}

/// What the screen decided for one forwarded system turn. The two drop
/// arms are separate ledger terms because only the billing drop withholds
/// client content.
enum SystemTurnVerdict {
    /// The surviving content ships in place.
    Forward(MessageContent),
    /// Every block was the billing/attribution fingerprint.
    DroppedBilling,
    /// Nothing non-blank survived: the turn arrived empty or blank, or was
    /// left blank once its billing block was stripped.
    DroppedEmpty,
}

/// True iff `p` is a typed text block whose text is whitespace-only. Any
/// other block shape carries content the wire can serialize, so it is not
/// blank for the empty-turn test.
fn is_blank_text_part(p: &ContentPart) -> bool {
    matches!(
        p,
        ContentPart::Known(KnownContentPart::Text { text, .. }) if text.trim().is_empty()
    )
}

/// Gather the run of tool turns starting at `start`, returning the turns
/// and the index of the first message that ends the run. A User,
/// Assistant, or System turn ends the run: a system turn can now reach the
/// wire in place, so folding tool results across one would either delete
/// it or reorder it behind the coalesced tool message.
fn collect_tool_run(messages: &[Message], start: usize) -> (Vec<&Message>, usize) {
    let mut run: Vec<&Message> = Vec::new();
    let mut i = start;
    while let Some(msg) = messages.get(i) {
        match msg.role {
            Role::Tool => run.push(msg),
            // An unrecognized role ends a tool run the same as any other
            // non-Tool role; no separate handling is warranted here.
            Role::User | Role::Assistant | Role::System | Role::Other(_) => break,
        }
        i += 1;
    }
    (run, i)
}

#[cfg(test)]
mod translate_file_part_tests {
    use super::ContentBlock;
    use super::{Carriers, translate_content_part};
    use routectl_core::{ContentPart, KnownContentPart};
    use serde_json::json;

    fn file_part(file: serde_json::Value) -> ContentPart {
        ContentPart::Known(KnownContentPart::File {
            file,
            cache_control: None,
            extras: serde_json::Map::new(),
        })
    }

    #[test]
    fn pdf_data_uri_translates_to_document_block_with_base64_source() {
        let part = file_part(json!({
            "filename": "draft.pdf",
            "file_data": "data:application/pdf;base64,JVBERi0xLjQ="
        }));
        match translate_content_part(&part, Carriers::Emit) {
            ContentBlock::Document {
                source,
                title,
                citations,
                ..
            } => {
                assert_eq!(source["type"], "base64");
                assert_eq!(source["media_type"], "application/pdf");
                assert_eq!(source["data"], "JVBERi0xLjQ=");
                assert_eq!(title.as_deref(), Some("draft.pdf"));
                assert!(citations.is_none());
            }
            other => panic!("expected Document, got {other:?}"),
        }
    }

    #[test]
    fn file_id_only_falls_back_to_other_passthrough() {
        // No inline bytes -> verbatim passthrough as a `file` block so an
        // Anthropic upstream surfaces a clean error rather than a silent
        // drop. The original nested `file` object is preserved.
        let part = file_part(json!({"file_id": "file-abc"}));
        match translate_content_part(&part, Carriers::Emit) {
            ContentBlock::Other {
                type_tag, extras, ..
            } => {
                assert_eq!(type_tag, "file");
                assert_eq!(extras["file"], json!({"file_id": "file-abc"}));
            }
            other => panic!("expected Other passthrough, got {other:?}"),
        }
    }

    #[test]
    fn non_pdf_media_type_falls_back_to_other_passthrough_without_panic() {
        let part = file_part(json!({
            "filename": "note.txt",
            "file_data": "data:text/plain;base64,aGVsbG8="
        }));
        match translate_content_part(&part, Carriers::Emit) {
            ContentBlock::Other { type_tag, .. } => assert_eq!(type_tag, "file"),
            other => panic!("expected Other passthrough, got {other:?}"),
        }
    }

    #[test]
    fn empty_base64_payload_falls_back_to_other_passthrough() {
        let part = file_part(json!({
            "filename": "draft.pdf",
            "file_data": "data:application/pdf;base64,"
        }));
        match translate_content_part(&part, Carriers::Emit) {
            ContentBlock::Other { type_tag, .. } => assert_eq!(type_tag, "file"),
            other => panic!("expected Other passthrough, got {other:?}"),
        }
    }

    #[test]
    fn pdf_file_part_honors_block_level_cache_control() {
        use routectl_core::CacheControl;
        let part = ContentPart::Known(KnownContentPart::File {
            file: json!({
                "filename": "draft.pdf",
                "file_data": "data:application/pdf;base64,JVBERi0xLjQ="
            }),
            cache_control: Some(CacheControl::ephemeral_5m()),
            extras: serde_json::Map::new(),
        });
        match translate_content_part(&part, Carriers::Emit) {
            ContentBlock::Document { cache_control, .. } => {
                assert!(cache_control.is_some());
            }
            other => panic!("expected Document, got {other:?}"),
        }
    }

    // Starts from a RAW Anthropic response body (not a pre-parsed
    // ContentBlock) so a missed deser site cannot be masked. A pure-text
    // response collapses to MessageContent::Text and would not exercise
    // the Part egress, so a tool_use block rides along to force Parts.
    #[test]
    fn text_block_citations_survive_raw_json_round_trip() {
        use routectl_core::MessageContent;

        let raw = json!({
            "id": "msg_01",
            "model": "claude-opus-4-8",
            "content": [
                {
                    "type": "text",
                    "text": "The sky is blue.",
                    "citations": [{
                        "type": "char_location",
                        "cited_text": "sky is blue",
                        "document_index": 0,
                        "document_title": "Colors",
                        "start_char_index": 4,
                        "end_char_index": 15
                    }]
                },
                {
                    "type": "tool_use",
                    "id": "t1",
                    "name": "lookup",
                    "input": {"q": "sky"}
                }
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });

        let resp = crate::anthropic_api::response::normalize("test", raw).expect("normalize");
        let MessageContent::Parts(parts) = &resp.choices[0].message.content else {
            panic!("expected Parts content for a text + tool_use response");
        };
        let text_part = parts
            .iter()
            .find(|p| matches!(p, ContentPart::Known(KnownContentPart::Text { .. })))
            .expect("text part present");

        let wire = serde_json::to_value(translate_content_part(text_part, Carriers::Emit))
            .expect("serialize");

        assert_eq!(wire["type"], "text");
        assert_eq!(wire["text"], "The sky is blue.");
        assert_eq!(
            wire["citations"][0]["cited_text"], "sky is blue",
            "text-block citations must survive ingress -> canonical -> egress"
        );
    }
}

#[cfg(test)]
mod thinking_signature_tests {
    use super::{
        B64_STANDARD, SystemTurnPolicy, is_claude_shaped_signature, is_unsigned_thinking_part,
        normalize_replay_invariants, passthrough_tally,
    };
    use base64::Engine;
    use routectl_core::{
        ChatRequest, ContentPart, CoreHistoryReasoning, KnownContentPart, Message, MessageContent,
        Role,
    };

    /// A genuine E-shaped Claude signature: base64 of a payload whose
    /// first byte is 0x12.
    fn e_signature() -> String {
        B64_STANDARD.encode([0x12u8, 0x34, 0x56, 0x78])
    }

    /// A genuine R-shaped Claude signature: base64 of the E-signature's
    /// own bytes (double-layer).
    fn r_signature() -> String {
        B64_STANDARD.encode(e_signature().as_bytes())
    }

    fn thinking_part(signature: Option<String>) -> ContentPart {
        ContentPart::Known(KnownContentPart::Thinking {
            thinking: "step by step".to_string(),
            signature,
            extras: serde_json::Map::new(),
        })
    }

    fn assistant_with_parts(parts: Vec<ContentPart>) -> Message {
        Message {
            refusal: None,
            role: Role::Assistant,
            content: MessageContent::Parts(parts),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    #[test]
    fn e_prefixed_signature_with_0x12_payload_is_claude_shaped() {
        // Arrange
        let sig = e_signature();
        // Act / Assert
        assert!(is_claude_shaped_signature(&sig));
    }

    #[test]
    fn r_prefixed_double_layer_signature_is_claude_shaped() {
        // Arrange
        let sig = r_signature();
        // Act / Assert
        assert!(is_claude_shaped_signature(&sig));
    }

    #[test]
    fn uuid_signature_is_not_claude_shaped() {
        // Arrange -- a gpt/gemini-style uuid, not base64-prefixed by E/R.
        let sig = "550e8400-e29b-41d4-a716-446655440000";
        // Act / Assert
        assert!(!is_claude_shaped_signature(sig));
    }

    #[test]
    fn base64_with_non_0x12_first_byte_is_not_claude_shaped() {
        // Arrange -- E-prefixed valid base64 but decoded byte0 != 0x12.
        let sig = B64_STANDARD.encode([0x99u8, 0x34, 0x56]);
        // a base64 of arbitrary bytes is unlikely to start with 'E';
        // force the E-path with a crafted payload whose base64 begins 'E'.
        // 0x10.. encodes to a leading 'E' in standard base64.
        let crafted = B64_STANDARD.encode([0x10u8, 0x00, 0x00]);
        // Act / Assert
        assert!(!is_claude_shaped_signature(&sig));
        assert!(crafted.starts_with('E'));
        assert!(!is_claude_shaped_signature(&crafted));
    }

    #[test]
    fn malformed_base64_is_not_claude_shaped_without_panic() {
        // Arrange -- E-prefixed but not valid base64 (illegal chars/len).
        let sig = "E!!!not base64!!!";
        // Act / Assert
        assert!(!is_claude_shaped_signature(sig));
    }

    #[test]
    fn empty_signature_is_not_claude_shaped() {
        assert!(!is_claude_shaped_signature(""));
    }

    #[test]
    fn cache_prefixed_e_signature_is_claude_shaped() {
        // Arrange -- a `<word>#` cache prefix precedes the real signature.
        let sig = format!("some-model-group#{}", e_signature());
        // Act / Assert
        assert!(is_claude_shaped_signature(&sig));
    }

    #[test]
    fn predicate_strips_thinking_with_foreign_signature() {
        // Arrange
        let part = thinking_part(Some("550e8400-e29b-41d4-a716-446655440000".to_string()));
        // Act / Assert
        assert!(is_unsigned_thinking_part(&part));
    }

    #[test]
    fn predicate_keeps_thinking_with_e_signature() {
        let part = thinking_part(Some(e_signature()));
        assert!(!is_unsigned_thinking_part(&part));
    }

    #[test]
    fn predicate_strips_thinking_with_empty_signature() {
        let part = thinking_part(Some(String::new()));
        assert!(is_unsigned_thinking_part(&part));
    }

    #[test]
    fn egress_strips_foreign_signed_thinking_preserves_claude_signed() {
        // Arrange -- one foreign-signed (strip), one E-signed and one
        // R-signed thinking block (preserve), plus a text part.
        let foreign = thinking_part(Some("not-a-claude-sig".to_string()));
        let e_kept = thinking_part(Some(e_signature()));
        let r_kept = thinking_part(Some(r_signature()));
        let text = ContentPart::Known(KnownContentPart::Text {
            text: "answer".to_string(),
            citations: None,
            cache_control: None,
            extras: serde_json::Map::new(),
        });
        let msg = assistant_with_parts(vec![foreign, e_kept, r_kept, text]);
        let req = ChatRequest {
            messages: vec![msg].into(),
            ..Default::default()
        };

        // Act
        let out = normalize_replay_invariants(
            "anthropic",
            &req,
            CoreHistoryReasoning::Auto,
            SystemTurnPolicy::Lift,
            &mut passthrough_tally(),
        )
        .expect("strip should not error");

        // Assert -- foreign thinking dropped; both Claude-signed kept.
        let MessageContent::Parts(parts) = &out[0].content else {
            panic!("expected Parts content");
        };
        let thinking_sigs: Vec<&str> = parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Known(KnownContentPart::Thinking { signature, .. }) => {
                    Some(signature.as_deref().unwrap_or(""))
                }
                _ => None,
            })
            .collect();
        assert_eq!(thinking_sigs.len(), 2);
        assert!(thinking_sigs.contains(&e_signature().as_str()));
        assert!(thinking_sigs.contains(&r_signature().as_str()));
        // Text part survives.
        assert_eq!(parts.len(), 3);
    }

    #[test]
    fn stripping_unsigned_thinking_keeps_every_rebuilt_message_carrier() {
        // Arrange: the stripped message and a later Parts message both carry
        // a member; only the first holds an unsigned thinking block.
        let text = || {
            ContentPart::Known(KnownContentPart::Text {
                text: "answer".to_string(),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            })
        };
        let carried = |value: &str| {
            let mut extras = serde_json::Map::new();
            extras.insert("output_config".into(), serde_json::json!({"note": value}));
            extras
        };
        let mut stripped = assistant_with_parts(vec![thinking_part(None), text()]);
        stripped.extras = carried("stripped");
        let mut untouched = assistant_with_parts(vec![text()]);
        untouched.extras = carried("untouched");
        let req = ChatRequest {
            messages: vec![stripped, untouched].into(),
            ..Default::default()
        };

        // Act
        let out = normalize_replay_invariants(
            "anthropic",
            &req,
            CoreHistoryReasoning::Auto,
            SystemTurnPolicy::Lift,
            &mut passthrough_tally(),
        )
        .expect("strip should not error");

        // Assert
        assert!(
            matches!(out, std::borrow::Cow::Owned(_)),
            "premise: the strip ran"
        );
        let MessageContent::Parts(parts) = &out[0].content else {
            panic!("expected Parts content");
        };
        assert_eq!(parts.len(), 1, "premise: the unsigned block was removed");
        assert_eq!(out[0].extras, carried("stripped"));
        assert_eq!(out[1].extras, carried("untouched"));
    }

    #[test]
    fn egress_strips_empty_signed_thinking() {
        // Arrange
        let empty = thinking_part(Some(String::new()));
        let text = ContentPart::Known(KnownContentPart::Text {
            text: "answer".to_string(),
            citations: None,
            cache_control: None,
            extras: serde_json::Map::new(),
        });
        let req = ChatRequest {
            messages: vec![assistant_with_parts(vec![empty, text])].into(),
            ..Default::default()
        };

        // Act
        let out = normalize_replay_invariants(
            "anthropic",
            &req,
            CoreHistoryReasoning::Auto,
            SystemTurnPolicy::Lift,
            &mut passthrough_tally(),
        )
        .expect("strip should not error");

        // Assert -- only the text part remains.
        let MessageContent::Parts(parts) = &out[0].content else {
            panic!("expected Parts content");
        };
        assert_eq!(parts.len(), 1);
        assert!(matches!(
            &parts[0],
            ContentPart::Known(KnownContentPart::Text { .. })
        ));
    }
}

#[cfg(test)]
mod tool_id_correlation_tests {
    use super::{ContentBlock, SystemTurnPolicy, translate_messages_untallied};
    use crate::anthropic_api::types::{AnthropicContent, AnthropicMessage};
    use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent, Role};
    use serde_json::json;

    fn user_msg() -> Message {
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn assistant_with_tool_call(id: &str) -> Message {
        Message {
            refusal: None,
            role: Role::Assistant,
            content: MessageContent::Null,
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![json!({
                "id": id,
                "type": "function",
                "function": {"name": "f", "arguments": "{}"},
            })]),
            extras: serde_json::Map::new(),
        }
    }

    fn tool_result(id: &str) -> Message {
        Message {
            refusal: None,
            role: Role::Tool,
            content: MessageContent::Text("ok".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: Some(id.into()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn tool_use_id(out: &[AnthropicMessage]) -> String {
        out.iter()
            .find_map(|m| match &m.content {
                AnthropicContent::Blocks(blocks) => blocks.iter().find_map(|b| match b {
                    ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .expect("tool_use block must be present")
    }

    fn tool_result_id(out: &[AnthropicMessage]) -> String {
        out.iter()
            .find_map(|m| match &m.content {
                AnthropicContent::Blocks(blocks) => blocks.iter().find_map(|b| match b {
                    ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .expect("tool_result block must be present")
    }

    /// An OpenAI-origin id with `.`/`:` is sanitized identically at the
    /// tool_use emit AND the tool_result correlation site, so the result
    /// is not orphaned.
    #[test]
    fn openai_origin_tool_id_sanitized_consistently_across_anthropic_egress() {
        // Arrange
        let messages = vec![
            user_msg(),
            assistant_with_tool_call("call.foo:1"),
            tool_result("call.foo:1"),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translation must not error");

        // Assert
        assert_eq!(tool_use_id(&out), "esc_call_2efoo_3a1");
        assert_eq!(tool_result_id(&out), "esc_call_2efoo_3a1");
        assert_eq!(tool_use_id(&out), tool_result_id(&out));
    }

    /// A valid id round-trips unchanged through both the tool_use emit and
    /// the tool_result correlation site.
    #[test]
    fn valid_tool_id_round_trips_unchanged_through_anthropic_egress() {
        // Arrange
        let messages = vec![
            user_msg(),
            assistant_with_tool_call("call_abc-1_2"),
            tool_result("call_abc-1_2"),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translation must not error");

        // Assert
        assert_eq!(tool_use_id(&out), "call_abc-1_2");
        assert_eq!(tool_result_id(&out), "call_abc-1_2");
    }

    /// Two DISTINCT source tool ids that differ only in characters the
    /// former lossy sanitizer folded to `_` (`call.a` / `call:a` -> both
    /// `call_a`) must reach the wire as DISTINCT tool_use ids -- Anthropic
    /// rejects a message carrying two tool_use blocks with the same id.
    #[test]
    fn colliding_source_tool_ids_emit_distinct_wire_ids() {
        // Arrange -- one assistant turn carrying both calls.
        let mut assistant = assistant_with_tool_call("call.a");
        let Some(calls) = assistant.tool_calls.as_mut() else {
            panic!("fixture must carry tool_calls");
        };
        calls.push(json!({
            "id": "call:a",
            "type": "function",
            "function": {"name": "f", "arguments": "{}"},
        }));
        let messages = vec![user_msg(), assistant];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translation must not error");

        // Assert
        let ids = tool_use_ids(&out);
        assert_eq!(ids.len(), 2, "both distinct source calls must survive");
        assert_ne!(ids[0], ids[1], "wire ids must not collide");
    }

    /// The collision fix must not break pairing: with a colliding id pair
    /// each tool_result still correlates to exactly one tool_use, and to
    /// the right one.
    #[test]
    fn colliding_source_tool_ids_keep_use_result_correlation() {
        // Arrange
        let mut assistant = assistant_with_tool_call("call.a");
        let Some(calls) = assistant.tool_calls.as_mut() else {
            panic!("fixture must carry tool_calls");
        };
        calls.push(json!({
            "id": "call:a",
            "type": "function",
            "function": {"name": "f", "arguments": "{}"},
        }));
        let messages = vec![
            user_msg(),
            assistant,
            tool_result("call.a"),
            tool_result("call:a"),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translation must not error");

        // Assert -- the two result ids are distinct and are exactly the
        // two emitted tool_use ids, so neither result is orphaned nor
        // mispaired onto the other call.
        let uses = tool_use_ids(&out);
        let results = tool_result_ids(&out);
        assert_eq!(results.len(), 2);
        assert_ne!(results[0], results[1]);
        assert_eq!(uses, results);
    }

    /// A wire-safe id over the 64-byte `toolUseId` ceiling folds to the
    /// digest form at BOTH the tool_use emit and the tool_result
    /// correlation site, so the result is not orphaned. The expected value
    /// is the literal the Bedrock Converse lane pins too -- the fold must
    /// not depend on which lane sanitizes the id, or a fallback chain that
    /// emits the use on one lane and replays the result on another breaks
    /// correlation.
    #[test]
    fn over_long_wire_safe_tool_id_folds_consistently_across_anthropic_egress() {
        // Arrange -- 65 bytes, entirely in the target charset.
        let raw = "a".repeat(65);
        let messages = vec![
            user_msg(),
            assistant_with_tool_call(&raw),
            tool_result(&raw),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translation must not error");

        // Assert
        let expected = format!("esct_{}_8087e9a889f8a14c", "a".repeat(42));
        assert_eq!(tool_use_id(&out), expected);
        assert_eq!(tool_result_id(&out), expected);
        assert_eq!(expected.len(), 64);
    }

    fn parts_turn(role: Role, part: KnownContentPart) -> Message {
        Message {
            content: MessageContent::Parts(vec![ContentPart::Known(part)]),
            role,
            ..user_msg()
        }
    }

    /// A tool_use / tool_result exchange carried entirely on typed content
    /// parts, the shape the Messages ingress produces.
    fn content_part_exchange(use_id: &str, result_id: &str) -> Vec<Message> {
        vec![
            user_msg(),
            parts_turn(
                Role::Assistant,
                KnownContentPart::ToolUse {
                    id: use_id.into(),
                    name: "f".into(),
                    input: json!({}),
                    cache_control: None,
                    extras: serde_json::Map::new(),
                },
            ),
            parts_turn(
                Role::User,
                KnownContentPart::ToolResult {
                    tool_use_id: result_id.into(),
                    content: json!("ok"),
                    is_error: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                },
            ),
        ]
    }

    #[test]
    fn content_part_tool_result_id_matches_its_sanitized_tool_use() {
        let rows = [
            ("escaped id", "call.a:1", "esc_call_2ea_3a1"),
            ("wire-safe id", "call_a1", "call_a1"),
        ];
        for (name, raw, wire) in rows {
            // Arrange
            let messages = content_part_exchange(raw, raw);

            // Act
            let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
                .expect("translation must not error");

            // Assert
            assert_eq!(tool_use_id(&out), wire, "{name}: tool_use");
            assert_eq!(tool_result_id(&out), wire, "{name}: tool_result");
        }
    }

    /// An empty id names no call: it is forwarded empty, never minted into
    /// an id that could pair with something.
    #[test]
    fn content_part_tool_result_empty_id_is_forwarded_empty() {
        // Arrange
        let messages = content_part_exchange("call.a:1", "");

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translation must not error");

        // Assert
        assert_eq!(tool_use_id(&out), "esc_call_2ea_3a1");
        assert_eq!(tool_result_id(&out), "");
    }

    fn tool_use_ids(out: &[AnthropicMessage]) -> Vec<String> {
        collect_block_ids(out, |b| match b {
            ContentBlock::ToolUse { id, .. } => Some(id.clone()),
            _ => None,
        })
    }

    fn tool_result_ids(out: &[AnthropicMessage]) -> Vec<String> {
        collect_block_ids(out, |b| match b {
            ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
            _ => None,
        })
    }

    fn collect_block_ids(
        out: &[AnthropicMessage],
        pick: impl Fn(&ContentBlock) -> Option<String>,
    ) -> Vec<String> {
        out.iter()
            .filter_map(|m| match &m.content {
                AnthropicContent::Blocks(blocks) => Some(blocks),
                _ => None,
            })
            .flatten()
            .filter_map(pick)
            .collect()
    }
}

#[cfg(test)]
mod role_other_egress_tests {
    use super::{AnthropicRole, SystemTurnPolicy, translate_messages_untallied};
    use crate::anthropic_api::types::AnthropicMessage;
    use routectl_core::{Message, MessageContent, Role};

    fn user_msg() -> Message {
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn other_msg(tag: &str, text: &str) -> Message {
        Message {
            refusal: None,
            role: Role::Other(tag.to_string()),
            content: MessageContent::Text(text.into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn roles(out: &[AnthropicMessage]) -> Vec<&AnthropicRole> {
        out.iter().map(|m| &m.role).collect()
    }

    /// An unrecognized role forwards as an Anthropic `user` message and
    /// emits exactly one DEBUG naming the original tag.
    #[test]
    fn unrecognized_role_forwards_as_user_with_debug() {
        // Arrange
        let messages = vec![other_msg("narrator", "hello there")];

        // Act
        let mut out = Vec::new();
        let events = routectl_testkit::capture_events(|| {
            out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
                .expect("translation must not error");
        });

        // Assert
        assert_eq!(out.len(), 1, "the turn must survive translation");
        assert!(
            matches!(roles(&out)[0], AnthropicRole::User),
            "must forward as the closest legal role"
        );
        let debug_events: Vec<_> = events
            .iter()
            .filter(|e| e.level == tracing::Level::DEBUG && e.field("role") == Some("narrator"))
            .collect();
        assert_eq!(
            debug_events.len(),
            1,
            "exactly one DEBUG must name the dropped role tag, got: {events:?}"
        );
    }

    /// Sibling positive control: a recognized `Role::User` turn takes the
    /// ordinary path and emits no such DEBUG, proving the assertion above
    /// actually exercises the `Role::Other` arm rather than firing
    /// regardless of role.
    #[test]
    fn known_user_role_emits_no_unrecognized_role_debug() {
        // Arrange
        let messages = vec![user_msg()];

        // Act
        let mut out = Vec::new();
        let events = routectl_testkit::capture_events(|| {
            out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
                .expect("translation must not error");
        });

        // Assert
        assert_eq!(out.len(), 1);
        assert!(matches!(roles(&out)[0], AnthropicRole::User));
        assert!(
            !events
                .iter()
                .any(|e| e.message.contains("unrecognized message role")),
            "a recognized role must not trip the unrecognized-role fallback, got: {events:?}"
        );
    }

    fn tool_msg(id: &str) -> Message {
        Message {
            refusal: None,
            role: Role::Tool,
            content: MessageContent::Text("ok".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: Some(id.into()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// `collect_tool_run` treats an unrecognized role exactly like any
    /// other non-Tool role: it ends the run without folding the turn in.
    #[test]
    fn unrecognized_role_ends_a_tool_run() {
        // Arrange
        let messages = [tool_msg("call_1"), other_msg("narrator", "after the run")];

        // Act
        let (run, end) = super::collect_tool_run(&messages, 0);

        // Assert
        assert_eq!(run.len(), 1, "only the Tool turn joins the run");
        assert_eq!(end, 1, "the walk must stop at the unrecognized-role turn");
    }
}

#[cfg(test)]
mod empty_content_backstop_tests {
    use super::{
        Carriers, ReasoningSkipTally, SystemTurnPolicy, build_assistant_content,
        normalize_replay_invariants, passthrough_tally, translate_messages_untallied,
    };
    use crate::anthropic_api::ANTHROPIC_FORMAT;
    use crate::anthropic_api::types::{AnthropicContent, ContentBlock};
    use routectl_core::{
        ChatRequest, ContentPart, CoreHistoryReasoning, KnownContentPart, Message, MessageContent,
        ReasoningDetail, ReasoningDetailKind, Role,
    };
    use serde_json::{Value, json};

    /// A `reasoning.text` detail with the given format and signature.
    /// A `None` signature omits the field entirely (unsigned); an empty
    /// string sets it to `""` (also unsigned).
    fn text_detail(format: Option<&str>, signature: Option<&str>) -> ReasoningDetail {
        let mut payload = serde_json::Map::new();
        payload.insert("text".to_string(), json!("chain of thought"));
        if let Some(sig) = signature {
            payload.insert("signature".to_string(), json!(sig));
        }
        ReasoningDetail {
            kind: ReasoningDetailKind::Text,
            id: None,
            format: format.map(str::to_string),
            index: Some(0),
            payload: Value::Object(payload),
        }
    }

    /// An unsigned Thinking part (signature None) -- foreign to a Claude
    /// replay, so it triggers the unsigned-thinking strip in
    /// `normalize_replay_invariants`.
    fn unsigned_thinking_part() -> ContentPart {
        ContentPart::Known(KnownContentPart::Thinking {
            thinking: "step".to_string(),
            signature: None,
            extras: serde_json::Map::new(),
        })
    }

    fn assistant(
        content: MessageContent,
        reasoning_details: Vec<ReasoningDetail>,
        tool_calls: Option<Vec<Value>>,
    ) -> Message {
        Message {
            refusal: None,
            role: Role::Assistant,
            content,
            reasoning: None,
            reasoning_details,
            name: None,
            tool_call_id: None,
            tool_calls,
            extras: serde_json::Map::new(),
        }
    }

    fn tool_call(id: &str) -> Value {
        json!({
            "id": id,
            "type": "function",
            "function": {"name": "f", "arguments": "{}"},
        })
    }

    /// Unsigned-only reasoning, no residual content after the strip, and
    /// no tool_calls: the whole assistant turn is dropped (emitting
    /// content: [] would 400), and the aggregated drop DEBUG line fires.
    #[test]
    fn unsigned_only_reasoning_turn_is_dropped_with_aggregated_warn() {
        // Arrange -- Parts hold only an unsigned thinking block (triggers
        // the strip); reasoning_details are unsigned (non-emittable).
        let msg = assistant(
            MessageContent::Parts(vec![unsigned_thinking_part()]),
            vec![text_detail(Some(ANTHROPIC_FORMAT), Some(""))],
            None,
        );
        let req = ChatRequest {
            messages: vec![msg].into(),
            ..Default::default()
        };

        // Act
        let events = routectl_testkit::capture_events(|| {
            let out = normalize_replay_invariants(
                "anthropic",
                &req,
                CoreHistoryReasoning::Auto,
                SystemTurnPolicy::Lift,
                &mut passthrough_tally(),
            )
            .expect("normalize must not error");
            // Assert -- the turn is gone.
            assert!(
                out.is_empty(),
                "unsigned-only reasoning turn must be dropped"
            );
        });

        // Assert -- the aggregated whole-turn drop line fired exactly once, at DEBUG.
        let drop_lines: Vec<_> = events
            .iter()
            .filter(|e| e.field("dropped_turns").is_some())
            .collect();
        assert_eq!(
            drop_lines.len(),
            1,
            "one drop line expected; got {events:?}"
        );
        assert_eq!(drop_lines[0].level, tracing::Level::DEBUG);
        assert_eq!(drop_lines[0].field("dropped_turns"), Some("1"));
    }

    /// Reasoning details in a non-anthropic format (even with a non-empty
    /// signature) are not emittable, so a reasoning-only turn with them is
    /// dropped rather than emitted as an empty content array.
    #[test]
    fn non_anthropic_format_reasoning_turn_is_dropped() {
        // Arrange
        let msg = assistant(
            MessageContent::Parts(vec![unsigned_thinking_part()]),
            vec![text_detail(
                Some("openai-responses-v1"),
                Some("sig-present"),
            )],
            None,
        );
        let req = ChatRequest {
            messages: vec![msg].into(),
            ..Default::default()
        };

        // Act
        let out = normalize_replay_invariants(
            "anthropic",
            &req,
            CoreHistoryReasoning::Auto,
            SystemTurnPolicy::Lift,
            &mut passthrough_tally(),
        )
        .expect("normalize must not error");

        // Assert
        assert!(
            out.is_empty(),
            "non-anthropic-format reasoning-only turn must be dropped"
        );
    }

    /// Same non-emittable reasoning shape, but WITH tool_calls: the turn is
    /// KEPT (dropping it would orphan the next tool_result) and its wire
    /// content is non-empty (the tool_call becomes a ToolUse block).
    #[test]
    fn reasoning_only_turn_with_tool_calls_is_kept_with_non_empty_wire_content() {
        // Arrange
        let msg = assistant(
            MessageContent::Parts(vec![unsigned_thinking_part()]),
            vec![text_detail(Some(ANTHROPIC_FORMAT), Some(""))],
            Some(vec![tool_call("call_1")]),
        );
        let req = ChatRequest {
            messages: vec![msg].into(),
            ..Default::default()
        };

        // Act -- normalize keeps it, then translate to the wire shape.
        let normalized = normalize_replay_invariants(
            "anthropic",
            &req,
            CoreHistoryReasoning::Auto,
            SystemTurnPolicy::Lift,
            &mut passthrough_tally(),
        )
        .expect("normalize must not error");
        assert_eq!(
            normalized.len(),
            1,
            "a turn with tool_calls is never dropped"
        );
        let wire = translate_messages_untallied("anthropic", &normalized, SystemTurnPolicy::Lift)
            .expect("translate must not error");

        // Assert -- wire content is a non-empty block array with a ToolUse.
        let AnthropicContent::Blocks(blocks) = &wire[0].content else {
            panic!("expected Blocks content");
        };
        assert!(!blocks.is_empty(), "wire content must not be empty");
        assert!(
            blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. })),
            "tool_call must survive as a ToolUse block"
        );
    }

    /// The backstop path: a Null-content turn carrying only unsigned
    /// reasoning_details never passes through the strip rebuild (Null is
    /// skipped there), so `build_assistant_content` assembles zero blocks.
    /// The backstop inserts one empty text block and records itself in the
    /// per-attempt tally; the WARN fires on the tally's flush, not here.
    #[test]
    fn build_assistant_content_backstops_empty_blocks_with_warn() {
        // Arrange
        let msg = assistant(
            MessageContent::Null,
            vec![text_detail(Some(ANTHROPIC_FORMAT), Some(""))],
            None,
        );

        // Act
        let mut captured = None;
        let mut skips = ReasoningSkipTally::new("anthropic");
        let events = routectl_testkit::capture_events(|| {
            captured = Some(
                build_assistant_content("anthropic", 0, &msg, Carriers::Emit, &mut skips)
                    .expect("build must not error"),
            );
            skips.flush();
        });

        // Assert -- exactly one empty text block, never content: [].
        let AnthropicContent::Blocks(blocks) = captured.expect("content produced") else {
            panic!("expected Blocks content");
        };
        assert_eq!(blocks.len(), 1, "backstop inserts exactly one block");
        assert!(
            matches!(&blocks[0], ContentBlock::Text { text, .. } if text.is_empty()),
            "backstop block is an empty text block"
        );

        // Assert -- the aggregated backstop WARN fired on flush.
        let backstop_warn = events.iter().find(|e| {
            e.level == tracing::Level::WARN && e.field("event") == Some("empty_content_backstop")
        });
        assert!(backstop_warn.is_some(), "backstop WARN must fire");
    }
}

#[cfg(test)]
mod tool_use_dedup_tests {
    use super::{
        AnthropicContent, Carriers, ContentBlock, ReasoningSkipTally, SystemTurnPolicy,
        build_assistant_content, build_tool_message, translate_messages_untallied,
    };
    use crate::anthropic_api::types::AnthropicMessage;
    use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent, Role};
    use serde_json::{Value, json};

    /// `build_assistant_content` with the diagnostics plumbing these
    /// tool_use tests do not exercise: turn index 0 and a throwaway
    /// per-attempt tally that is never flushed (no skip category is
    /// reachable from a tool_use-only message).
    fn assistant_content_of(msg: &Message) -> AnthropicContent {
        let mut skips = ReasoningSkipTally::new("anthropic");
        build_assistant_content("anthropic", 0, msg, Carriers::Emit, &mut skips)
            .expect("build must not error")
    }

    fn tool_use_part(id: &str) -> ContentPart {
        ContentPart::Known(KnownContentPart::ToolUse {
            id: id.to_string(),
            name: "lookup".to_string(),
            input: json!({"q": "sky"}),
            cache_control: None,
            extras: serde_json::Map::new(),
        })
    }

    fn tool_call(id: &str) -> Value {
        json!({
            "id": id,
            "type": "function",
            "function": {"name": "lookup", "arguments": "{\"q\":\"sky\"}"},
        })
    }

    fn assistant(content: MessageContent, tool_calls: Option<Vec<Value>>) -> Message {
        Message {
            refusal: None,
            role: Role::Assistant,
            content,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls,
            extras: serde_json::Map::new(),
        }
    }

    fn tool_use_blocks(content: &AnthropicContent) -> Vec<(&String, &Value)> {
        let AnthropicContent::Blocks(blocks) = content else {
            panic!("expected Blocks content");
        };
        blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolUse { id, input, .. } => Some((id, input)),
                _ => None,
            })
            .collect()
    }

    /// A message carrying BOTH a ToolUse content part and a tool_calls
    /// entry for the SAME id emits exactly one tool_use block -- the
    /// content-part channel wins and the tool_calls channel skips the dup.
    #[test]
    fn both_channels_same_id_emits_single_tool_use_block() {
        // Arrange
        let msg = assistant(
            MessageContent::Parts(vec![tool_use_part("t1")]),
            Some(vec![tool_call("t1")]),
        );

        // Act
        let content = assistant_content_of(&msg);

        // Assert
        let uses = tool_use_blocks(&content);
        assert_eq!(uses.len(), 1, "one tool call must emit exactly one block");
        assert_eq!(uses[0].0, "t1");
    }

    /// The ToolUse content-part channel runs sanitize_tool_id, so an
    /// OpenAI-origin id (`call.foo:1`) surfacing on the content-part
    /// channel alone lands on the same wire id the tool_calls channel
    /// would produce -- ids cannot diverge by source channel.
    #[test]
    fn tool_use_content_part_id_is_sanitized() {
        // Arrange -- only the content-part channel carries the tool call.
        let msg = assistant(
            MessageContent::Parts(vec![tool_use_part("call.foo:1")]),
            None,
        );

        // Act
        let content = assistant_content_of(&msg);

        // Assert
        let uses = tool_use_blocks(&content);
        assert_eq!(uses.len(), 1);
        assert_eq!(uses[0].0, "esc_call_2efoo_3a1");
    }

    /// Both channels carry the SAME logical tool call under an
    /// OpenAI-origin id. Sanitized identically on both sides, they collapse
    /// to one block -- no divergent-id double emission.
    #[test]
    fn both_channels_openai_id_sanitized_and_deduped() {
        // Arrange
        let msg = assistant(
            MessageContent::Parts(vec![tool_use_part("call.foo:1")]),
            Some(vec![tool_call("call.foo:1")]),
        );

        // Act
        let content = assistant_content_of(&msg);

        // Assert
        let uses = tool_use_blocks(&content);
        assert_eq!(uses.len(), 1, "divergent-id double emission must not occur");
        assert_eq!(uses[0].0, "esc_call_2efoo_3a1");
    }

    /// Non-overlapping ids on the two channels both survive: only matching
    /// ids are deduped.
    #[test]
    fn distinct_ids_on_each_channel_both_emit() {
        // Arrange
        let msg = assistant(
            MessageContent::Parts(vec![tool_use_part("t1")]),
            Some(vec![tool_call("t2")]),
        );

        // Act
        let content = assistant_content_of(&msg);

        // Assert
        let uses = tool_use_blocks(&content);
        assert_eq!(uses.len(), 2, "distinct tool calls both emit");
        let ids: Vec<&str> = uses.iter().map(|(id, _)| id.as_str()).collect();
        assert!(ids.contains(&"t1") && ids.contains(&"t2"));
    }

    /// Round-trip: an Anthropic tool_use response, normalized to canonical
    /// (which fills both the `parts` and `tool_calls` channels), then fed
    /// back as the next request's history, produces a single valid
    /// tool_use block rather than a duplicate-id body.
    #[test]
    fn anthropic_tool_use_response_round_trips_to_single_block() {
        // Arrange -- raw Anthropic response with a text + tool_use content.
        let raw = json!({
            "id": "msg_01",
            "model": "claude-opus-4-8",
            "content": [
                {"type": "text", "text": "looking it up"},
                {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {"q": "sky"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        let resp = crate::anthropic_api::response::normalize("test", raw).expect("normalize");
        let assistant_msg = resp.choices[0].message.clone();
        // Precondition: the parser filled both channels.
        assert!(
            assistant_msg
                .tool_calls
                .as_ref()
                .is_some_and(|tc| !tc.is_empty()),
            "response parser must fill tool_calls"
        );
        assert!(
            matches!(&assistant_msg.content, MessageContent::Parts(p)
                if p.iter().any(|part| matches!(part,
                    ContentPart::Known(KnownContentPart::ToolUse { .. })))),
            "response parser must fill a ToolUse content part"
        );

        // Act -- thread it back through the egress.
        let out =
            translate_messages_untallied("anthropic", &[assistant_msg], SystemTurnPolicy::Lift)
                .expect("translate");

        // Assert -- exactly one tool_use block, id preserved.
        let uses = tool_use_blocks(&out[0].content);
        assert_eq!(uses.len(), 1, "round-trip must not duplicate the tool_use");
        assert_eq!(uses[0].0, "toolu_1");
    }

    /// Two DISTINCT tool calls whose raw ids differ only by a char the
    /// former lossy sanitizer folded to `_` (`call.a` on the content-part
    /// channel, `call:a` on the tool_calls channel) are separate calls:
    /// both must be emitted, AND under DISTINCT wire ids. Deduping on the
    /// sanitized id would collapse them and silently drop one; emitting
    /// both under one wire id is itself a 400.
    #[test]
    fn distinct_raw_ids_that_formerly_sanitized_equal_emit_distinct_wire_ids() {
        // Arrange
        let msg = assistant(
            MessageContent::Parts(vec![tool_use_part("call.a")]),
            Some(vec![tool_call("call:a")]),
        );

        // Act
        let content = assistant_content_of(&msg);

        // Assert: both survive, under ids that do not collide.
        let uses = tool_use_blocks(&content);
        assert_eq!(
            uses.len(),
            2,
            "distinct raw ids must both emit, neither dropped by dedup"
        );
        assert_ne!(uses[0].0, uses[1].0, "wire ids must not collide");
    }

    fn tool_msg(content: MessageContent) -> Message {
        Message {
            refusal: None,
            role: Role::Tool,
            content,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: Some("toolu_1".to_string()),
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn joined(run: &[&Message]) -> AnthropicMessage {
        build_tool_message(run, 0, Carriers::Emit, &mut false).0
    }

    fn tool_result_content(m: &AnthropicMessage) -> &Value {
        let AnthropicContent::Blocks(blocks) = &m.content else {
            panic!("expected Blocks content");
        };
        blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult { content, .. } => Some(content),
                _ => None,
            })
            .expect("tool_result block present")
    }

    /// A Null-content tool message maps to an empty string, never JSON
    /// null (which api.anthropic.com rejects) -- mirrors the Converse
    /// ensure_min_tool_result_content guard.
    #[test]
    fn null_content_tool_result_maps_to_empty_string() {
        // Arrange / Act
        let m = joined(&[&tool_msg(MessageContent::Null)]);

        // Assert
        assert_eq!(tool_result_content(&m), &Value::String(String::new()));
    }

    /// An empty Parts array would serialize to `content: []`, also
    /// rejected; the guard collapses it to an empty string too.
    #[test]
    fn empty_parts_tool_result_maps_to_empty_string() {
        // Arrange / Act
        let m = joined(&[&tool_msg(MessageContent::Parts(Vec::new()))]);

        // Assert
        assert_eq!(tool_result_content(&m), &Value::String(String::new()));
    }

    /// Non-empty text content is untouched by the guard.
    #[test]
    fn non_empty_text_tool_result_is_preserved() {
        // Arrange / Act
        let m = joined(&[&tool_msg(MessageContent::Text("ok".to_string()))]);

        // Assert
        assert_eq!(tool_result_content(&m), &Value::String("ok".to_string()));
    }
}

#[cfg(test)]
mod tool_result_coalescing_tests {
    use super::{ContentBlock, SystemTurnPolicy, translate_messages_untallied};
    use crate::anthropic_api::types::{AnthropicContent, AnthropicMessage, AnthropicRole};
    use routectl_core::{
        CacheControl, ContentPart, KnownContentPart, Message, MessageContent, Role,
    };

    fn user(text: &str) -> Message {
        plain(Role::User, MessageContent::Text(text.to_string()), None)
    }

    fn assistant(text: &str) -> Message {
        plain(
            Role::Assistant,
            MessageContent::Text(text.to_string()),
            None,
        )
    }

    fn tool_result(id: &str, content: MessageContent) -> Message {
        plain(Role::Tool, content, Some(id.to_string()))
    }

    fn plain(role: Role, content: MessageContent, tool_call_id: Option<String>) -> Message {
        Message {
            refusal: None,
            role,
            content,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn text(s: &str) -> MessageContent {
        MessageContent::Text(s.to_string())
    }

    fn roles(out: &[AnthropicMessage]) -> Vec<&'static str> {
        out.iter()
            .map(|m| match m.role {
                AnthropicRole::User => "user",
                AnthropicRole::Assistant => "assistant",
                AnthropicRole::System => "system",
            })
            .collect()
    }

    fn tool_result_ids(m: &AnthropicMessage) -> Vec<&str> {
        let AnthropicContent::Blocks(blocks) = &m.content else {
            panic!("expected Blocks content");
        };
        blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Three parallel tool results fold into ONE user message carrying
    /// three tool_result blocks in submission order, each keeping its own
    /// tool_use_id. A strict Anthropic-compatible gateway rejects the
    /// consecutive user turns the unmerged shape would emit.
    #[test]
    fn parallel_tool_results_coalesce_into_one_user_message() {
        // Arrange
        let messages = vec![
            user("weather?"),
            assistant("looking it up"),
            tool_result("call_1", text("sunny")),
            tool_result("call_2", text("noon")),
            tool_result("call_3", text("72F")),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translate");

        // Assert
        assert_eq!(roles(&out), vec!["user", "assistant", "user"]);
        assert_eq!(
            tool_result_ids(&out[2]),
            vec!["call_1", "call_2", "call_3"],
            "every tool_use_id must survive in submission order"
        );
    }

    /// A lone tool result still emits exactly one user message with one
    /// tool_result block -- the merge must not change the single-result
    /// wire shape.
    #[test]
    fn single_tool_result_emits_one_block_unchanged() {
        // Arrange
        let messages = vec![
            user("weather?"),
            assistant("looking it up"),
            tool_result("call_1", text("sunny")),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translate");

        // Assert
        assert_eq!(roles(&out), vec!["user", "assistant", "user"]);
        assert_eq!(tool_result_ids(&out[2]), vec!["call_1"]);
    }

    /// An intervening assistant turn ends the run: two tool-result groups
    /// separated by an assistant turn stay two user messages, and no
    /// result migrates across the boundary.
    #[test]
    fn tool_results_separated_by_assistant_turn_stay_separate_messages() {
        // Arrange
        let messages = vec![
            user("weather?"),
            assistant("first call"),
            tool_result("call_1", text("sunny")),
            assistant("second call"),
            tool_result("call_2", text("noon")),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translate");

        // Assert
        assert_eq!(
            roles(&out),
            vec!["user", "assistant", "user", "assistant", "user"]
        );
        assert_eq!(tool_result_ids(&out[2]), vec!["call_1"]);
        assert_eq!(tool_result_ids(&out[4]), vec!["call_2"]);
    }

    /// A user turn between two tool results is likewise a run boundary --
    /// coalescing never reorders a tool result past a caller turn.
    #[test]
    fn tool_results_separated_by_user_turn_stay_separate_messages() {
        // Arrange
        let messages = vec![
            assistant("call one"),
            tool_result("call_1", text("sunny")),
            user("and the time?"),
            tool_result("call_2", text("noon")),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translate");

        // Assert
        assert_eq!(roles(&out), vec!["assistant", "user", "user", "user"]);
        assert_eq!(tool_result_ids(&out[1]), vec!["call_1"]);
        assert_eq!(tool_result_ids(&out[3]), vec!["call_2"]);
    }

    /// Per-block metadata on a coalesced tool result's nested content
    /// survives the merge: a cache_control marker on a Part inside the
    /// second of two results still ships.
    #[test]
    fn nested_block_cache_control_survives_coalescing() {
        // Arrange
        let marked = MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
            text: "cached output".to_string(),
            cache_control: Some(CacheControl::ephemeral_5m()),
            citations: None,
            extras: serde_json::Map::new(),
        })]);
        let messages = vec![
            assistant("two calls"),
            tool_result("call_1", text("sunny")),
            tool_result("call_2", marked),
        ];

        // Act
        let out = translate_messages_untallied("anthropic", &messages, SystemTurnPolicy::Lift)
            .expect("translate");

        // Assert
        let AnthropicContent::Blocks(blocks) = &out[1].content else {
            panic!("expected Blocks content");
        };
        assert_eq!(blocks.len(), 2, "both results must ride one message");
        let ContentBlock::ToolResult { content, .. } = &blocks[1] else {
            panic!("expected a tool_result block");
        };
        assert!(
            content[0]["cache_control"].is_object(),
            "nested per-block cache_control must survive, got: {content}"
        );
    }
}

#[cfg(test)]
#[path = "messages_tests.rs"]
mod sidecar_tests;
