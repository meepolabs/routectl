//! Canonical `messages[]` -> Responses `input[]` translation.
//!
//! The Responses API has no role-tagged message envelope: each
//! `input[]` item is a top-level tagged union (`message` / `reasoning`
//! / `function_call` / `function_call_output`). User and assistant
//! turns become `Message` items with `role: "user" | "assistant"` and
//! content blocks; assistant `thinking` parts become `Reasoning`
//! items (with the canonical signature lifted into
//! `encrypted_content`); tool messages become `FunctionCallOutput`
//! items. ToolUse content parts on an assistant turn become standalone
//! `FunctionCall` items emitted alongside the `Message` for that turn;
//! OpenAI-shape `Message.tool_calls` (populated by the OpenAI ingress
//! instead of ToolUse content parts) are re-emitted the same way so a
//! following `function_call_output` is never dangling.
//!
//! Content-part policy, by whether a Responses wire slot can hold what the
//! caller sent:
//!
//! - FORWARDED: the value fits a slot, even if the upstream may reject it.
//!   An `image_url` whose url is absent or empty, an image source whose
//!   base64 `data` or `url` is absent or empty, and a file part naming none
//!   of `file_data`, `file_id`, `file_url` all ship as sent (`image_url: ""`,
//!   a bare `input_file`). The upstream decides, and its rejection is
//!   learnable. A content part this egress does not model ships as the
//!   client wrote it when the request arrived in the Responses dialect,
//!   except on Bedrock Mantle (see `UnknownParts`).
//!   Bedrock Mantle is the exception for media URLs: it fetches
//!   them itself, so a non-`https`/`data` (or empty) `image_url` or
//!   `file_url` is refused on that lane after translation.
//! - REFUSED (`unrepresentable`): no slot can hold the value -- an
//!   `image_url` that is not an object, an image `data` / `url` that is
//!   not a string, a file part whose only carriers are not strings, or an
//!   image named by file id in an assistant message.
//!   A user file whose only carrier is `file_url` is refused on Bedrock
//!   Mantle too, though the slot exists (see `translate_file_part`); so is
//!   an unmodeled `input_file` part of that shape from the Responses
//!   dialect, which that lane rebuilds as a modeled file part.
//!   The request FAILS with a `normalize_request` error (a `LocalRefusal`,
//!   whose text the client reads, for the image by file id) that names the
//!   offending field and content location, and never echoes a
//!   caller-controlled type tag or any raw content value.
//! - DROPPED: the part is well-formed but this egress has no slot for it (a
//!   canonical part kind the Responses API does not model, a forward-compat
//!   part from another dialect or bound for Bedrock Mantle, an unknown
//!   image-source kind, a tool-result part with no tool-output slot). The
//!   request is legitimate and serviceable, so the part DROPS with a WARN
//!   and the rest of the turn still ships;
//!   hard-failing here would turn working cross-dialect routes into 400s
//!   and make every new canonical part kind a breaking change at every
//!   egress that cannot emit it. The audience for that WARN is the
//!   operator, who can act on "this route cannot carry PDFs"; the caller
//!   is not told, because nothing was wrong with the request.
//!
//! Reasoning replay: a reasoning item is emitted when it carries a
//! non-empty `encrypted_content` this lane can validly replay, or -- from
//! `reasoning_details` -- when it carries a summary, in which case it
//! ships with neither an id nor a signature. A signature-less item naming
//! its upstream id is a hard "item not found" rejection, so no
//! translation path can produce one: every producer gates its own output
//! and a final sweep before emission enforces the floor structurally.
//!
//! A `redacted_thinking` blob that crossed a dialect with no slot for a
//! reasoning artifact's id and scheme carries both in a self-describing
//! envelope, restored here so continuity survives the round trip. The
//! restored pair is a CLIENT-CONTROLLED hint and passes through the same
//! replay gate as a natively tagged artifact.
//!
//! Tool-call ids: every `call_id` this module emits -- on a
//! `function_call` and on the `function_call_output` answering it --
//! passes through `tool_id::sanitize_tool_id`. The Responses API
//! correlates an output to its call BY `call_id`, and sanitization is
//! pure, so applying it at all four emit sites is what keeps one logical
//! id landing on one wire id no matter which ingress shape it arrived in
//! (a `ToolUse` part or the OpenAI-shape `tool_calls` field for the call;
//! a `ToolResult` part on a user turn or a `Role::Tool` message for the
//! output). Sanitizing a subset silently drops the tool result: the
//! output names a call the request never contained, so the model answers
//! without it.
//!
//! OPEN: whether the Responses API constrains `call_id`'s charset at all
//! is UNVERIFIED -- the API reference is auth-walled and every `call_id`
//! in this repo's fixtures is synthetic and already wire-safe, so neither
//! source establishes a constraint. Sanitizing is correct either way,
//! because the two sides must MATCH regardless. If a live capture ever
//! shows `call_id` is permissive, passing ids through verbatim on this
//! lane becomes the more faithful option; that is a lane-awareness change
//! to the shared sanitizer, not a change here.

use std::collections::BTreeMap;

use serde_json::Value;

use routectl_core::wire_check::{EditKind, EditSite, WireTap, forwards_unknowns};
use routectl_core::{
    ChatRequest, ContentPart, Error, KnownContentPart, Message, MessageContent, Replayability,
    RequestProvenance, ResponsesTurnItemKind, ResponsesTurnItems, Result, Role,
    details_send_reasoning, image_file_id, is_replayable, is_replayed_format, is_responses_family,
    replayed_envelope, sanitize_for_log, scheme_of, sent_signature,
};
use serde_json::Map;

use crate::bounded_diagnostics::BoundedLogSample;
use crate::skipped_format::render_skipped_format;

use super::extras::{PromptCacheField, PromptCacheWithheldTally, UnknownMemberWithheldTally};
use super::item_order::{self, Placement, TurnReasoning};
use super::mantle_guard::{ITEM_MEMBER, PART_MEMBER, TOOL_OUTPUT_PART_MEMBER, WithheldCarriers};
use super::system::SystemTurns;
use super::types::{
    CarriedMembers, FUNCTION_CALL_OUTPUT_ITEM_KEYS, FunctionCallOutputBody,
    FunctionCallOutputContentItem, INPUT_TEXT_KEYS, ImageRef, MESSAGE_ITEM_KEYS, OUTPUT_TEXT_KEYS,
    ReasoningContentItem, ReasoningSummaryItem, ResponseInputItem, ResponsesContentItem,
    TOOL_OUTPUT_TEXT_KEYS,
};
use super::{AuthKind, lane_scheme};
use crate::tool_result_blocks;
use crate::translation_drop_metrics::record_translation_drop;
use routectl_core::{ReasoningDetail, ReasoningDetailKind, RefusalReason};

#[path = "document.rs"]
mod document;
use document::{DocumentPart, document_file, user_document_item};

/// Per-request tally of the deliberate content drops this egress makes
/// while building `input[]`.
///
/// Exactly one instance exists per request and it is flushed exactly once,
/// from [`build_input`], on both the Ok and the Err arm. That is what makes
/// the counters per-REQUEST rather than per-block: a turn carrying three
/// unrepresentable image sources is one drop event for the request, not
/// three.
///
/// Only the process-wide counters flush from here. Each arm keeps its own
/// WARN/DEBUG record at its own site, because those records carry
/// arm-specific structured fields (the offending source kind, the bounded
/// sample of foreign format tags) that a request-level aggregate has no
/// shape for.
#[derive(Default)]
struct ResponsesDropTally {
    image_source_kind: bool,
    reasoning_detail_kind: bool,
    reasoning_format_foreign: bool,
    reasoning_scheme_incompatible: bool,
    reasoning_text_unsigned: bool,
    tool_result_part_unsupported: bool,
    content_part_unrepresentable: bool,
    document_source_kind: bool,
    document_citations: bool,
    document_content_block: bool,
    /// Whether an unmodeled part forwarded or rebuilt for this lane lost its
    /// `prompt_cache_breakpoint` to the auth-surface gate. Flushed into the
    /// request's shared prompt-cache tally, not counted here.
    forwarded_breakpoint_withheld: bool,
}

impl ResponsesDropTally {
    const fn record_image_source_kind(&mut self) {
        self.image_source_kind = true;
    }

    const fn record_reasoning_detail_kind(&mut self) {
        self.reasoning_detail_kind = true;
    }

    const fn record_reasoning_format_foreign(&mut self) {
        self.reasoning_format_foreign = true;
    }

    const fn record_reasoning_scheme_incompatible(&mut self) {
        self.reasoning_scheme_incompatible = true;
    }

    const fn record_reasoning_text_unsigned(&mut self) {
        self.reasoning_text_unsigned = true;
    }

    const fn record_tool_result_part_unsupported(&mut self) {
        self.tool_result_part_unsupported = true;
    }

    const fn record_content_part_unrepresentable(&mut self) {
        self.content_part_unrepresentable = true;
    }

    const fn record_forwarded_breakpoint_withheld(&mut self) {
        self.forwarded_breakpoint_withheld = true;
    }

    const fn record_document_source_kind(&mut self) {
        self.document_source_kind = true;
    }

    const fn record_document_citations(&mut self) {
        self.document_citations = true;
    }

    const fn record_document_content_block(&mut self) {
        self.document_content_block = true;
    }

    /// Bump one process-wide counter per drop class this request hit at
    /// least once. The lane's request-volume denominator is NOT bumped
    /// here: `request::translate_with_row` owns the single `record_translation_lane_seen`
    /// site for this lane.
    ///
    /// The consequence, stated because it is easy to misread a drop count on
    /// this lane: in the TEST binary the numerator and denominator have
    /// different reachability. Roughly twenty in-crate test callers invoke
    /// `build_input` directly, so they move these drop counters without moving
    /// `lane_seen`. In production `translate` is the only caller, so the two
    /// agree there. A drop RATE computed inside the test binary is therefore
    /// not meaningful; a delta on a single class still is, which is what the
    /// pinning tests assert.
    ///
    /// A dropped unmodeled content part is also declared on `tap` as one
    /// Remove under the client's `messages` content, once per request; so is a
    /// breakpoint the surface gate took off a forwarded one, which is
    /// recorded on `cache_withheld` rather than counted here. A document's
    /// dropped citations request and its dropped non-text inner blocks are
    /// each declared the same way at their own path.
    fn flush(&self, tap: Option<&WireTap>, cache_withheld: &mut PromptCacheWithheldTally) {
        if self.image_source_kind {
            record_translation_drop(super::LANE, "image_source_kind_unrepresentable");
        }
        if self.reasoning_detail_kind {
            record_translation_drop(super::LANE, "reasoning_detail_kind_unsupported");
        }
        if self.reasoning_format_foreign {
            record_translation_drop(super::LANE, "reasoning_format_foreign");
        }
        if self.reasoning_scheme_incompatible {
            record_translation_drop(super::LANE, "reasoning_scheme_incompatible");
        }
        if self.reasoning_text_unsigned {
            record_translation_drop(super::LANE, "reasoning_text_unsigned");
        }
        if self.tool_result_part_unsupported {
            record_translation_drop(super::LANE, "tool_result_part_unsupported");
        }
        if self.content_part_unrepresentable {
            record_translation_drop(super::LANE, "content_part_unrepresentable");
            if let Some(tap) = tap {
                crate::wire_declare::declare(
                    tap,
                    EditSite::DialectFieldStrip,
                    "/messages/*/content/*",
                    EditKind::Remove,
                );
            }
        }
        if self.document_source_kind {
            record_translation_drop(super::LANE, "document_source_unrepresentable");
        }
        if self.document_citations {
            record_translation_drop(super::LANE, "document_citations_unsupported");
            declare_part_strip(tap, "/messages/*/content/*/citations");
        }
        if self.document_content_block {
            record_translation_drop(super::LANE, "document_content_block_unsupported");
            declare_part_strip(tap, "/messages/*/content/*/source/content/*");
        }
        if self.forwarded_breakpoint_withheld {
            cache_withheld.record();
            if let Some(tap) = tap {
                crate::wire_declare::declare(
                    tap,
                    EditSite::AuthSurfaceGate,
                    format!("/input/*/content/*/{}", PromptCacheField::Breakpoint.key()),
                    EditKind::Remove,
                );
            }
        }
    }
}

/// Declare a Remove of `path` under the client's message content.
fn declare_part_strip(tap: Option<&WireTap>, path: &'static str) {
    if let Some(tap) = tap {
        crate::wire_declare::declare(tap, EditSite::DialectFieldStrip, path, EditKind::Remove);
    }
}

/// What this egress does with a content part it does not model.
///
/// A request that arrived in the Responses dialect sent that block to a
/// Responses API, so it is forwarded as written. From any other dialect the
/// block was shaped for a different wire and has no slot here, so it drops
/// and is counted.
///
/// Bedrock Mantle fetches urls in `input` under the operator's identity and
/// documents no list of the members it reads, so no client-shaped block
/// reaches it: an `input_file` is rebuilt from its modeled carrier fields
/// and every other unmodeled part drops and is counted, whatever the
/// dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnknownParts {
    Forward,
    RebuildFilesOnly,
    Drop,
}

impl UnknownParts {
    pub(super) fn for_request(provenance: RequestProvenance, auth_kind: AuthKind) -> Self {
        // A library caller builds canonical parts itself, so an unmodeled
        // block it holds was never written for this wire.
        if matches!(provenance, RequestProvenance::Library)
            || !forwards_unknowns(provenance, auth_kind.egress_kind())
        {
            return Self::Drop;
        }
        match auth_kind {
            AuthKind::BedrockMantle => Self::RebuildFilesOnly,
            AuthKind::ChatgptOauth | AuthKind::ApiKey => Self::Forward,
        }
    }
}

/// What one request's input build emits besides the modeled members.
#[derive(Debug, Clone, Copy)]
struct InputPolicy<'a> {
    auth_kind: AuthKind,
    unknown: UnknownParts,
    carriers: Carriers<'a>,
    /// Indices of the system turns that were `developer` items inbound.
    developer_turns: &'a [usize],
    /// Which system turns `system.rs` lifts into `instructions`.
    system_turns: SystemTurns,
}

/// What becomes of the members a message or modeled part carries (see
/// `Message::forwardable_extras`).
#[derive(Debug, Clone, Copy)]
enum Carriers<'a> {
    /// Emitted beside the node's typed members: the request's members were
    /// written for this wire.
    Emit,
    /// Bedrock Mantle, which fetches what it reads under the operator's
    /// identity and documents no list of the members it reads: each member
    /// the other surfaces would emit is withheld and noted.
    Withhold(&'a WithheldCarriers),
    /// The members were spelled for another dialect's wire.
    Foreign,
}

impl<'a> Carriers<'a> {
    fn of(
        provenance: RequestProvenance,
        auth_kind: AuthKind,
        withheld: &'a WithheldCarriers,
    ) -> Self {
        if !forwards_unknowns(provenance, auth_kind.egress_kind()) {
            return Self::Foreign;
        }
        match auth_kind {
            AuthKind::BedrockMantle => Self::Withhold(withheld),
            AuthKind::ChatgptOauth | AuthKind::ApiKey => Self::Emit,
        }
    }

    fn carried<'m>(
        self,
        members: impl Iterator<Item = (&'m String, &'m Value)>,
        wire_keys: &[&str],
        parent: &str,
    ) -> CarriedMembers {
        let carried = CarriedMembers::new(members, wire_keys);
        match self {
            Self::Emit => carried,
            Self::Withhold(withheld) => {
                withheld.note(parent, carried.keys());
                CarriedMembers::default()
            }
            Self::Foreign => CarriedMembers::default(),
        }
    }
}

/// The wire role of a system turn that rides `input[]` in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InPlaceSystemRole {
    /// The client sent a `developer` item.
    Developer,
    /// The client's `system`, forwarded as written.
    System,
    /// The client's `system`, sent as `developer` because the ChatGPT
    /// backend refuses a `system` message in `input[]`.
    SystemAsDeveloper,
}

impl InPlaceSystemRole {
    const fn wire(self) -> &'static str {
        match self {
            Self::Developer | Self::SystemAsDeveloper => "developer",
            Self::System => "system",
        }
    }
}

impl InputPolicy<'_> {
    /// The role system turn `index` rides `input[]` under, or `None` when it
    /// is a leading turn `system.rs` lifts into `instructions`.
    fn in_place_system_role(&self, index: usize, msg: &Message) -> Option<InPlaceSystemRole> {
        if self.system_turns.joins_instructions(index, msg) {
            return None;
        }
        Some(if self.developer_turns.binary_search(&index).is_ok() {
            InPlaceSystemRole::Developer
        } else if matches!(self.auth_kind, AuthKind::ChatgptOauth) {
            InPlaceSystemRole::SystemAsDeveloper
        } else {
            InPlaceSystemRole::System
        })
    }

    fn message_carried(&self, msg: &Message, wire_keys: &[&str]) -> CarriedMembers {
        self.carriers
            .carried(msg.forwardable_extras(), wire_keys, ITEM_MEMBER)
    }

    fn part_carried(&self, part: &KnownContentPart, wire_keys: &[&str]) -> CarriedMembers {
        self.carriers
            .carried(part.forwardable_extras(), wire_keys, PART_MEMBER)
    }

    /// Whether a tool output text `part` has a member this lane emits or
    /// withholds item by item, which only a typed item can hold.
    fn emits_tool_output_text_members(&self, part: &KnownContentPart) -> bool {
        !matches!(self.carriers, Carriers::Foreign)
            && part
                .forwardable_extras()
                .any(|(key, _)| !TOOL_OUTPUT_TEXT_KEYS.contains(&key.as_str()))
    }

    /// Whether the client wrote this tool output as a list for this wire, so
    /// it goes out as one. A library caller's parts were not written for it.
    fn keeps_tool_output_list(
        &self,
        turn: Option<&ResponsesTurnItems>,
        content: &MessageContent,
    ) -> bool {
        let sent_as_list = || {
            turn.is_some_and(|turn| {
                turn.items
                    .iter()
                    .any(|item| item.kind == ResponsesTurnItemKind::ToolOutput { is_list: true })
            })
        };
        self.unknown != UnknownParts::Drop
            && (matches!(content, MessageContent::Parts(_)) || sent_as_list())
    }

    fn tool_output_text_carried(&self, part: &KnownContentPart) -> CarriedMembers {
        self.carriers.carried(
            part.forwardable_extras(),
            TOOL_OUTPUT_TEXT_KEYS,
            TOOL_OUTPUT_PART_MEMBER,
        )
    }
}

/// [`build_input`] for a whole request: its provenance, messages and the
/// Responses ingress's record of which kept system turns were `developer`
/// items. A carried member Bedrock Mantle withholds is declared and recorded
/// on `member_withheld`, on the Ok and the Err arm alike. `placement` learns
/// the client's position of each item.
pub(super) fn build_request_input(
    id: &str,
    auth_kind: AuthKind,
    req: &ChatRequest,
    tap: Option<&WireTap>,
    cache_withheld: &mut PromptCacheWithheldTally,
    member_withheld: &mut UnknownMemberWithheldTally,
    placement: &mut Placement<'_>,
) -> Result<Vec<ResponseInputItem>> {
    let provenance = req.routectl_internal.provenance;
    let withheld = WithheldCarriers::default();
    let policy = InputPolicy {
        auth_kind,
        unknown: UnknownParts::for_request(provenance, auth_kind),
        carriers: Carriers::of(provenance, auth_kind, &withheld),
        developer_turns: &req.routectl_internal.responses_developer_turns,
        system_turns: SystemTurns::of(provenance, &req.messages),
    };
    let mut rewritten = Vec::new();
    let out = build_input_with(
        id,
        policy,
        &req.messages,
        tap,
        cache_withheld,
        &mut rewritten,
        placement,
    );
    declare_system_role_rewrites(req, &rewritten);
    withheld.flush(id, tap, member_withheld);
    out
}

/// Declare the role rewrite of each system turn in `rewritten`, the
/// canonical indices of the turns that went out as a `developer` item for
/// the ChatGPT backend. Messages are named by the client's index; a
/// Responses client's turns are `input[]` items, so that rewrite is declared
/// once under a wildcard item, only when some turn was rewritten.
fn declare_system_role_rewrites(req: &ChatRequest, rewritten: &[usize]) {
    let Some(tap) = crate::wire_declare::tap(req) else {
        return;
    };
    if req.routectl_internal.provenance == RequestProvenance::ResponsesIngress {
        if !rewritten.is_empty() {
            crate::wire_declare::declare(
                tap,
                EditSite::AuthSurfaceGate,
                "/input/*/role",
                EditKind::Rewrite,
            );
        }
        return;
    }
    for &index in rewritten {
        if let Some(client) = crate::wire_declare::client_message_index(req, index) {
            crate::wire_declare::declare(
                tap,
                EditSite::AuthSurfaceGate,
                format!("/messages/{client}/role"),
                EditKind::Rewrite,
            );
        }
    }
}

/// Walk the canonical `messages[]` and produce a flat `input[]` array
/// in Responses-shape. A system message that joins `instructions`
/// ([`SystemTurns`]) is dropped here; any other rides in place; each
/// non-system turn may produce 1+ input items (e.g. an assistant turn with
/// both thinking and text emits `Reasoning` + `Message`), in the client's
/// order where it is known (see [`item_order`]).
///
/// `auth_kind` names the lane this request is bound for: replay
/// portability is a property of the (artifact lane, target lane) pair,
/// so every reasoning artifact is gated against it before egress.
///
/// `provenance` decides what happens to a content part this egress does not
/// model (see [`UnknownParts`]).
///
/// A breakpoint this lane withholds from a forwarded unmodeled part is
/// recorded on `cache_withheld`, which the caller flushes.
#[cfg(test)]
pub(super) fn build_input(
    id: &str,
    auth_kind: AuthKind,
    provenance: RequestProvenance,
    messages: &[Message],
    tap: Option<&WireTap>,
    cache_withheld: &mut PromptCacheWithheldTally,
) -> Result<Vec<ResponseInputItem>> {
    let withheld = WithheldCarriers::default();
    let policy = InputPolicy {
        auth_kind,
        unknown: UnknownParts::for_request(provenance, auth_kind),
        carriers: Carriers::of(provenance, auth_kind, &withheld),
        developer_turns: &[],
        system_turns: SystemTurns::of(provenance, messages),
    };
    let out = build_input_with(
        id,
        policy,
        messages,
        tap,
        cache_withheld,
        &mut Vec::new(),
        &mut Placement::default(),
    );
    let mut member_withheld = UnknownMemberWithheldTally::default();
    withheld.flush(id, tap, &mut member_withheld);
    member_withheld.flush(&routectl_core::ChatRequest::default());
    out
}

fn build_input_with(
    id: &str,
    policy: InputPolicy<'_>,
    messages: &[Message],
    tap: Option<&WireTap>,
    cache_withheld: &mut PromptCacheWithheldTally,
    rewritten: &mut Vec<usize>,
    placement: &mut Placement<'_>,
) -> Result<Vec<ResponseInputItem>> {
    let mut tally = ResponsesDropTally::default();
    let out = build_input_tallied(id, policy, messages, &mut tally, rewritten, placement);
    // Flushed before the `?`-free return so a request that FAILS after
    // dropping something still reports the drop it already made.
    tally.flush(tap, cache_withheld);
    out
}

fn build_input_tallied(
    id: &str,
    policy: InputPolicy<'_>,
    messages: &[Message],
    tally: &mut ResponsesDropTally,
    rewritten: &mut Vec<usize>,
    placement: &mut Placement<'_>,
) -> Result<Vec<ResponseInputItem>> {
    let mut out: Vec<ResponseInputItem> = Vec::with_capacity(messages.len());
    for (index, msg) in messages.iter().enumerate() {
        match &msg.role {
            // A leading system turn is not lost here: `system.rs` lifts its
            // text into `instructions` after the top-level `req.system`, with
            // the billing/attribution block withheld, so emitting it again as
            // an input item would duplicate it. Any other system turn (see
            // `SystemTurns`) rides in place as a message item instead;
            // `system.rs` skips it. On ChatGPT-OAuth it rides as `developer`,
            // since that backend refuses a `system` message in `input[]`.
            // TRANSLATION-DROP: structural -- a leading system turn is lifted into `instructions` by the system translation, and any other system turn is emitted in place below
            Role::System => {
                if let Some(role) = policy.in_place_system_role(index, msg) {
                    let emitted =
                        translate_system_message(id, policy, role.wire(), msg, &mut out, tally)?;
                    if emitted && role == InPlaceSystemRole::SystemAsDeveloper {
                        rewritten.push(index);
                    }
                }
            }
            Role::User => translate_user_message(id, policy, msg, &mut out, tally)?,
            Role::Assistant => {
                let turn = placement.turn(index);
                translate_assistant_message(id, policy, turn, msg, &mut out, tally, placement)?;
            }
            Role::Tool => {
                let turn = placement.turn(index);
                translate_tool_message(id, policy, turn, msg, &mut out, tally)?;
            }
            // This function serves callers whose ingress dialect is
            // openai_responses itself as well as callers translating in
            // from other dialects. Unlike Anthropic/Gemini/Converse, the
            // Responses wire role is a plain string with no closed
            // vocabulary, so the faithful move for both classes of caller
            // is to forward the original tag verbatim rather than
            // collapsing it onto "user" -- still logged once so a caller
            // translating in from elsewhere can see the choice made. This
            // is a forward-compat seed: not yet eligible for removal until
            // real unrecognized-role traffic is observed. Nothing is lost:
            // the tag rides to the wire verbatim and the turn's content
            // goes through the same tool-result lift and content build a
            // `Role::User` turn does.
            Role::Other(tag) => {
                translate_other_message(id, policy, tag, msg, &mut out, tally)?;
            }
        }
        placement.fill(index, out.len());
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Per-role translation
// ---------------------------------------------------------------------------

fn translate_user_message(
    id: &str,
    policy: InputPolicy<'_>,
    msg: &Message,
    out: &mut Vec<ResponseInputItem>,
    tally: &mut ResponsesDropTally,
) -> Result<()> {
    // Lift any `tool_result` parts into FunctionCallOutput input items.
    // The Anthropic ingress emits tool outputs as
    // `ContentPart::ToolResult` on a user-role message (the Anthropic
    // wire shape); the Responses API needs them as separate
    // `function_call_output` input items keyed by call_id. Without
    // this lift, the upstream 400s with "No tool output found for
    // function call <id>".
    extract_tool_results(id, policy, &msg.content, out, tally)?;

    let content = build_user_content(id, policy, &msg.content, tally)?;
    if content.is_empty() {
        tracing::debug!(
            provider = id,
            role = "user",
            "skipping empty user message after Responses translation"
        );
        return Ok(());
    }
    out.push(ResponseInputItem::Message {
        role: "user".into(),
        content,
        carried: policy.message_carried(msg, MESSAGE_ITEM_KEYS),
    });
    Ok(())
}

/// An unrecognized-role turn: forwarded verbatim as its original wire
/// role string (see the `Role::Other` arm in `build_input`), reusing the
/// same tool-result lift and content build as `translate_user_message`
/// since Responses input items share one shape regardless of role tag.
fn translate_other_message(
    id: &str,
    policy: InputPolicy<'_>,
    tag: &str,
    msg: &Message,
    out: &mut Vec<ResponseInputItem>,
    tally: &mut ResponsesDropTally,
) -> Result<()> {
    tracing::debug!(
        provider = id,
        role = %sanitize_for_log(tag),
        "responses egress: unrecognized message role forwarded verbatim"
    );
    // A `developer` turn keeps system authority on this wire, so the
    // billing/attribution block is withheld from it in place; `system.rs`
    // records the withhold.
    let Some(msg) = crate::system_filter::without_billing_attribution(msg) else {
        return Ok(());
    };
    let msg = &msg;
    extract_tool_results(id, policy, &msg.content, out, tally)?;

    let content = build_user_content(id, policy, &msg.content, tally)?;
    if content.is_empty() {
        tracing::debug!(
            provider = id,
            role = %sanitize_for_log(tag),
            "skipping empty message after Responses translation"
        );
        return Ok(());
    }
    out.push(ResponseInputItem::Message {
        role: tag.to_string(),
        content,
        carried: policy.message_carried(msg, MESSAGE_ITEM_KEYS),
    });
    Ok(())
}

/// A system turn that stays in place (a non-text part, or carried members),
/// emitted where it sits as a message item under `role` through the same
/// content build a user turn takes. The billing/attribution part is
/// withheld first; `system.rs` sees the same part and records the withhold,
/// so it is counted once per request. Returns whether an item was emitted:
/// a turn that is wholly that block, or has no content left, emits none.
fn translate_system_message(
    id: &str,
    policy: InputPolicy<'_>,
    role: &str,
    msg: &Message,
    out: &mut Vec<ResponseInputItem>,
    tally: &mut ResponsesDropTally,
) -> Result<bool> {
    let Some(msg) = crate::system_filter::without_billing_attribution(msg) else {
        return Ok(false);
    };
    let content = build_user_content(id, policy, &msg.content, tally)?;
    if content.is_empty() {
        return Ok(false);
    }
    out.push(ResponseInputItem::Message {
        role: role.to_owned(),
        content,
        carried: policy.message_carried(&msg, MESSAGE_ITEM_KEYS),
    });
    Ok(true)
}

/// Walk a user-message content and emit one FunctionCallOutput input
/// item per `tool_result` part. The Anthropic Messages wire shape ships
/// tool outputs as user-turn content blocks; the Responses API wants
/// them as sibling input items, so we lift them out before
/// `build_user_content` walks the remaining parts.
///
/// An empty `tool_use_id` forwards as an empty `call_id`, exactly as
/// `translate_tool_message` forwards an absent or empty `tool_call_id` on
/// the canonical `Role::Tool` shape. Nothing here pairs an output with its
/// call, so whether the id names one is the upstream's call.
fn extract_tool_results(
    id: &str,
    policy: InputPolicy<'_>,
    content: &MessageContent,
    out: &mut Vec<ResponseInputItem>,
    tally: &mut ResponsesDropTally,
) -> Result<()> {
    let MessageContent::Parts(parts) = content else {
        return Ok(());
    };
    for p in parts {
        // Every non-ToolResult part is skipped by this pass ONLY: the
        // caller runs `build_user_content` over the same parts slice
        // immediately afterwards, which is where each of those parts is
        // translated or deliberately dropped with its own record. Nothing
        // is lost at this `continue`.
        // TRANSLATION-DROP: structural -- selects tool_result parts; the caller's content build walks the remaining parts
        let ContentPart::Known(KnownContentPart::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        }) = p
        else {
            continue;
        };
        let output = tool_result_to_output_body(id, policy, content, tally)?;
        let output = if *is_error == Some(true) {
            mark_failed_output(output)
        } else {
            output
        };
        out.push(ResponseInputItem::FunctionCallOutput {
            call_id: crate::tool_id::sanitize_tool_id(tool_use_id).into_owned(),
            output,
            carried: CarriedMembers::default(),
        });
    }
    Ok(())
}

/// Open `output` with [`tool_result_blocks::FAILED_RESULT_MARK`], since a
/// `function_call_output` has no error flag: a prefix on a flat string, a
/// leading text item before typed items.
fn mark_failed_output(output: FunctionCallOutputBody) -> FunctionCallOutputBody {
    let mark = tool_result_blocks::FAILED_RESULT_MARK;
    match output {
        FunctionCallOutputBody::Text(text) => FunctionCallOutputBody::Text(format!("{mark}{text}")),
        FunctionCallOutputBody::Items(mut items) => {
            items.insert(
                0,
                FunctionCallOutputContentItem::InputText {
                    text: mark.to_string(),
                    carried: CarriedMembers::default(),
                },
            );
            FunctionCallOutputBody::Items(items)
        }
    }
}

/// Translate the Anthropic-shape `tool_result.content` value into a
/// FunctionCallOutputBody. Anthropic's content slot is permissive: a
/// flat string, an array of blocks, or any JSON value. An array of text
/// blocks collapses to a flat string; any other array goes through the same
/// typed item build the canonical tool turn uses, so an image becomes an
/// `input_image` item. A value outside an array keeps its
/// JSON text unless it holds inline media, which is built as a one-block
/// array instead: media never rides as text.
fn tool_result_to_output_body(
    id: &str,
    policy: InputPolicy<'_>,
    content: &Value,
    tally: &mut ResponsesDropTally,
) -> Result<FunctionCallOutputBody> {
    if let Some(s) = content.as_str() {
        return Ok(FunctionCallOutputBody::Text(s.to_string()));
    }
    if let Some(arr) = content.as_array() {
        if let Some(text) = joined_text_blocks(arr) {
            return Ok(FunctionCallOutputBody::Text(text));
        }
        let parts: Vec<ContentPart> = arr.iter().map(tool_result_block_part).collect();
        return build_tool_output_items(id, policy, &parts, tally);
    }
    if tool_result_blocks::carries_inline_media(content) {
        let parts = [tool_result_block_part(content)];
        return build_tool_output_items(id, policy, &parts, tally);
    }
    // Anything else: serialize the value so the model gets the raw
    // structured output. Better than dropping the payload.
    let serialized = serde_json::to_string(content).unwrap_or_else(|e| {
        tracing::warn!(
            provider = id,
            error = %e,
            "tool_result content failed to serialize; emitting empty output"
        );
        String::new()
    });
    Ok(FunctionCallOutputBody::Text(serialized))
}

/// The `text` fields of `blocks` joined by newlines, when every block is a
/// `{type: "text", text: "..."}` block; `None` otherwise.
fn joined_text_blocks(blocks: &[Value]) -> Option<String> {
    let mut buf = String::new();
    for v in blocks {
        let (Some("text"), Some(text)) = (
            v.get("type").and_then(Value::as_str),
            v.get("text").and_then(Value::as_str),
        ) else {
            return None;
        };
        if !buf.is_empty() {
            buf.push('\n');
        }
        buf.push_str(text);
    }
    Some(buf)
}

/// The canonical part one Anthropic-shape tool result block becomes.
///
/// A modeled block parses into its typed part. A `tool_reference` becomes
/// text naming the tool, which this wire has no content type for. A bare
/// string is text unless it is a base64 data URI. Any other block keeps
/// reaching the model as its JSON text, unless it holds inline media: then
/// it stays an unmodeled part, so the item build drops it with its record
/// rather than sending the bytes as text.
fn tool_result_block_part(block: &Value) -> ContentPart {
    if let Some(text) = tool_result_blocks::tool_reference_text(block) {
        return text_content_part(text);
    }
    if let Some(s) = block.as_str()
        && !tool_result_blocks::carries_inline_media(block)
    {
        return text_content_part(s.to_string());
    }
    let parsed = serde_json::from_value::<ContentPart>(block.clone()).ok();
    if let Some(part @ ContentPart::Known(_)) = parsed {
        return part;
    }
    if tool_result_blocks::carries_inline_media(block) {
        return parsed.unwrap_or_else(|| opaque_part(block));
    }
    text_content_part(serde_json::to_string(block).unwrap_or_default())
}

fn text_content_part(text: String) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text,
        citations: None,
        cache_control: None,
        extras: Map::new(),
    })
}

/// An untyped block held as an unmodeled part with an empty tag, so the
/// item build's unsupported-part drop handles it like any other.
fn opaque_part(block: &Value) -> ContentPart {
    let extras = match block {
        Value::Object(map) => map.clone(),
        other => Map::from_iter([("value".to_string(), other.clone())]),
    };
    ContentPart::Other {
        type_tag: String::new(),
        cache_control: None,
        extras,
    }
}

/// Assistant turn translation. Walks each part, splitting into a
/// reasoning-item stream + a message-content stream + a tool-call
/// stream, then emits the items in the order a Responses client sent them
/// (`turn`, see [`item_order`]). Without that record the order is
/// [reasoning?, message?, tool_calls...], since no other dialect says how
/// they interleaved.
///
/// Reasoning replay (critical correctness path): the Responses-side
/// canonical channel for prior-turn reasoning is
/// `msg.reasoning_details` (the response translator stamps every
/// reasoning block there with the producing lane's format tag and
/// preserves the upstream `encrypted_content` signature). Routing
/// reasoning solely through content-parts would lose the signature
/// because `ContentPart::Thinking` has no slot for the JWT payload.
///
/// Mutual-exclusion rule: `reasoning_details` (the response-side
/// channel) and `ContentPart::Thinking` (the request-side channel)
/// MUST NOT both populate on the same assistant turn. When they do,
/// prefer `reasoning_details` and skip Thinking parts to avoid
/// duplicate Reasoning items on the wire. Log at debug so the
/// duplicate is visible during triage.
fn translate_assistant_message(
    id: &str,
    policy: InputPolicy<'_>,
    turn: Option<&ResponsesTurnItems>,
    msg: &Message,
    out: &mut Vec<ResponseInputItem>,
    tally: &mut ResponsesDropTally,
    placement: &mut Placement<'_>,
) -> Result<()> {
    let auth_kind = policy.auth_kind;
    let mut reasoning = TurnReasoning::default();
    let mut message_content: Vec<ResponsesContentItem> = Vec::new();
    let mut tool_calls: Vec<ResponseInputItem> = Vec::new();

    // First, lift reasoning_details into Reasoning input items.
    // Only entries tagged with a Responses-family format participate;
    // other formats (e.g. Anthropic) ride a different replay shape that
    // the canonical hub doesn't translate here.
    for run in item_order::reasoning_runs(turn, &msg.reasoning_details) {
        let mut lifted = Vec::new();
        lift_reasoning_details(&run.details, auth_kind, &mut lifted, tally);
        reasoning.extend(run.index, lifted);
    }
    let suppress_thinking_parts =
        details_send_reasoning(&msg.reasoning_details, lane_scheme(auth_kind));
    let mut thinking_items: Vec<ResponseInputItem> = Vec::new();

    let mut content_has_tool_use = false;
    match &msg.content {
        MessageContent::Text(t) if !t.is_empty() => {
            message_content.push(ResponsesContentItem::OutputText {
                text: t.clone(),
                carried: CarriedMembers::default(),
            });
        }
        // An empty-string or Null assistant content carries no text to
        // emit, and a Responses `message` item with an empty `content`
        // array is what the arm below would produce -- which the caller
        // already declines to push. A reasoning-only or tool-call-only
        // assistant turn is legitimate and its other surfaces still ship.
        // TRANSLATION-DROP: structural -- an empty or null assistant content has no text to carry
        MessageContent::Text(_) | MessageContent::Null => {}
        MessageContent::Parts(parts) => {
            content_has_tool_use = parts
                .iter()
                .any(|p| matches!(p, ContentPart::Known(KnownContentPart::ToolUse { .. })));
            for p in parts {
                match p {
                    ContentPart::Known(known) => walk_assistant_part(
                        id,
                        policy,
                        known,
                        suppress_thinking_parts,
                        &mut thinking_items,
                        &mut message_content,
                        &mut tool_calls,
                    )?,
                    ContentPart::Other {
                        type_tag, extras, ..
                    } => {
                        let part = UnknownPart { type_tag, extras };
                        message_content.extend(unknown_content_part(
                            id,
                            auth_kind,
                            policy.unknown,
                            &part,
                            tally,
                        )?);
                    }
                }
            }
        }
    }

    // Re-emit OpenAI-shape `Message.tool_calls` as `function_call` input
    // items. The OpenAI ingress populates `tool_calls` rather than
    // emitting `KnownContentPart::ToolUse` content parts; without this a
    // turn whose calls live only on `tool_calls` produces no
    // `function_call`, and the following `function_call_output` is
    // dangling ("No tool output found for function call <id>"). The guard
    // skips re-emission when content already carried ToolUse parts (the
    // walk above already pushed those) so the call isn't doubled. The
    // Responses wire carries `arguments` as the same JSON STRING, so a
    // non-empty string is sent as the client wrote it, never reparsed.
    append_function_calls_from_tool_calls(msg, content_has_tool_use, &mut tool_calls);

    reasoning.extend(None, thinking_items);
    let message = (!message_content.is_empty()).then(|| ResponseInputItem::Message {
        role: "assistant".into(),
        content: message_content,
        carried: policy.message_carried(msg, MESSAGE_ITEM_KEYS),
    });
    item_order::emit_turn(turn, msg, reasoning, message, tool_calls, out, placement);
    Ok(())
}

/// The text this egress sends for `typed` from `msg` on a lane of
/// `auth_kind`, by the rules of [`lift_reasoning_details`], or `None` when
/// it sends none: the [`reasoning_item_text`] of a summary detail this lane
/// may replay, or of a text detail whose reasoning group carries a
/// signature. A thinking part has no format tag, so no lane replays it.
pub(super) fn sent_reasoning_text<'a>(
    msg: &'a Message,
    typed: crate::plaintext_reasoning::TypedReasoning<'a>,
    auth_kind: AuthKind,
) -> Option<&'a str> {
    let crate::plaintext_reasoning::TypedReasoning::Detail(detail) = typed else {
        return None;
    };
    let lane = lane_scheme(auth_kind);
    if !is_replayed_format(detail.format.as_deref(), lane) {
        return None;
    }
    let sent = match detail.kind {
        ReasoningDetailKind::Summary => true,
        ReasoningDetailKind::Text => {
            sent_signature(&msg.reasoning_details, detail.id.as_deref(), lane).is_some()
        }
        ReasoningDetailKind::Encrypted | ReasoningDetailKind::Other(_) => false,
    };
    sent.then(|| reasoning_item_text(detail)).flatten()
}

/// The text a summary or text detail contributes to its reasoning item.
fn reasoning_item_text(detail: &ReasoningDetail) -> Option<&str> {
    detail.payload.get("text").and_then(Value::as_str)
}

/// Final structural gate on the reasoning items an assistant turn is
/// about to emit. A Reasoning item survives when it carries a non-empty
/// `encrypted_content`, or when it carries a summary and names no id. A
/// signature-less item naming an id is a hard "item not found" rejection,
/// and a signature-less item with no summary carries nothing.
///
/// Every producer already declines to build a non-surviving item. This
/// sweep is deliberately redundant: it makes the floor a property of the
/// emission point rather than of each producer, so a future path cannot
/// reintroduce the hole by forgetting the check at its own site.
pub(super) fn retain_replayable_reasoning(items: &mut Vec<ResponseInputItem>) {
    items.retain(|item| match item {
        ResponseInputItem::Reasoning {
            id,
            summary,
            encrypted_content,
            ..
        } => !encrypted_content.is_empty() || (id.is_none() && !summary.is_empty()),
        _ => true,
    });
}

/// Put back the `namespace` the Responses ingress took off each replayed
/// `function_call` history item, from the request's record of which
/// namespace declared each tool. A call to a flat tool stays without one.
pub(super) fn restamp_namespaces(
    items: &mut [ResponseInputItem],
    tool_namespaces: &BTreeMap<String, String>,
) {
    for item in items {
        if let ResponseInputItem::FunctionCall {
            name, namespace, ..
        } = item
            && let Some(declared) = tool_namespaces.get(name.as_str())
        {
            *namespace = Some(declared.clone());
        }
    }
}

/// Re-emit OpenAI-shape `Message.tool_calls` as Responses `function_call`
/// input items. See `translate_assistant_message` for the orphaned-output
/// failure this prevents. No-op when `tool_calls` is empty or when the
/// content already carried `ToolUse` parts (avoids double-emission).
fn append_function_calls_from_tool_calls(
    msg: &Message,
    content_has_tool_use: bool,
    tool_calls: &mut Vec<ResponseInputItem>,
) {
    let Some(raw_calls) = msg.tool_calls.as_ref().filter(|tc| !tc.is_empty()) else {
        return;
    };
    if content_has_tool_use {
        return;
    }
    for call in crate::tool_calls::string_arguments_tool_calls(raw_calls) {
        tool_calls.push(ResponseInputItem::FunctionCall {
            call_id: call.id,
            name: call.name,
            arguments: call.arguments,
            namespace: None,
            carried: CarriedMembers::default(),
        });
    }
}

/// Walk `reasoning_details` and emit one Reasoning input item per
/// distinct upstream item id (or one fall-through item when no id is
/// preserved). Multiple details sharing the same `id` collapse to a
/// single Reasoning item carrying the union of summary, content, and
/// encrypted_content surfaces.
///
/// Two independent gates run per detail:
///
/// - RECOGNITION: only Responses-family tags participate. Anything else
///   (e.g. Anthropic) comes from a different upstream and replaying it
///   here would corrupt the wire. The check goes through
///   `is_responses_family` rather than an equality test against one tag,
///   so a newly minted lane tag is recognized instead of silently
///   vanishing.
/// - REPLAY: proven-incompatible (artifact scheme, lane scheme) pairs are
///   stripped -- the upstream validator rejects them outright. Pairs that
///   are not established either way are carried OPTIMISTICALLY: carrying
///   once is how an unproven pair gets settled, and a rejection is the
///   router's to learn from. This layer never retries and never learns.
fn lift_reasoning_details(
    details: &[ReasoningDetail],
    auth_kind: AuthKind,
    out: &mut Vec<ResponseInputItem>,
    tally: &mut ResponsesDropTally,
) {
    if details.is_empty() {
        return;
    }
    // Bucket by id (None-id details ride a single unnamed bucket).
    // Preserve arrival order via the `order` vector so output is
    // deterministic.
    let mut order: Vec<Option<String>> = Vec::new();
    let mut groups: std::collections::HashMap<Option<String>, ReasoningGroup> =
        std::collections::HashMap::new();
    let mut skipped_count: u32 = 0;
    // Rendered before the distinctness test so each entry is
    // length-bounded at collection time, tags differing only in control
    // characters share one slot, and under prompt redaction every
    // unrecognized tag shares the placeholder's slot.
    let mut skipped_formats: BoundedLogSample<String> = BoundedLogSample::new();
    let mut stripped_count: u32 = 0;
    let mut unsupported_kind_count: u32 = 0;
    // The `Other` discriminator is CLIENT-CONTROLLED, so it is sanitized
    // before the distinctness test -- same collection-time bounding the
    // format sample uses, for the same log-injection reason.
    let mut unsupported_kinds: BoundedLogSample<String> = BoundedLogSample::new();
    let lane = lane_scheme(auth_kind);

    for d in details {
        let format = d.format.as_deref();
        // A foreign-tagged detail was minted by an upstream in a different
        // dialect; its payload is not a token this egress's `reasoning`
        // item can carry, and forwarding it corrupts the upstream's replay
        // gate. Cross-dialect only: the Responses ingress stamps
        // `openai-responses-v1` on every detail it produces, which is a
        // Responses-family tag, so a same-dialect request never reaches
        // this gate. Seed per foundations sec 14, deletion-blocked pending
        // per-lane wire evidence.
        // TRANSLATION-DROP: lane=openai-responses class=reasoning_format_foreign test=foreign_format_detail_drops_from_the_wire_and_counts
        if !is_responses_family(format) {
            skipped_count += 1;
            skipped_formats.push_distinct(render_skipped_format(
                format,
                routectl_core::redact_prompts_enabled(),
            ));
            tally.record_reasoning_format_foreign();
            continue;
        }
        // A Responses-family artifact whose replay scheme the TARGET lane
        // is proven to reject: the upstream validator refuses it outright,
        // so shipping it turns a serviceable request into a 400. Only a
        // PROVEN-incompatible pair is stripped; an unestablished pair is
        // carried optimistically by the same gate. Same-dialect reachable
        // (a Responses client's own artifact steered at a different
        // Responses lane), but nothing is lost that the far side would
        // have accepted -- the far side is the one rejecting it. Seed per
        // foundations sec 14, deletion-blocked pending per-lane evidence.
        // TRANSLATION-DROP: lane=openai-responses class=reasoning_scheme_incompatible test=scheme_incompatible_detail_drops_from_the_wire_and_counts
        if is_replayable(scheme_of(format), lane) == Replayability::Strip {
            stripped_count += 1;
            tally.record_reasoning_scheme_incompatible();
            continue;
        }
        let key = d.id.clone();
        if !groups.contains_key(&key) {
            order.push(key.clone());
            groups.insert(key.clone(), ReasoningGroup::default());
        }
        let group = groups.get_mut(&key).expect("inserted above");
        match &d.kind {
            ReasoningDetailKind::Summary => {
                if let Some(text) = reasoning_item_text(d) {
                    group.summary.push(ReasoningSummaryItem::SummaryText {
                        text: text.to_string(),
                    });
                }
            }
            ReasoningDetailKind::Text => {
                if let Some(text) = reasoning_item_text(d) {
                    group.content.push(ReasoningContentItem::ReasoningText {
                        text: text.to_string(),
                    });
                }
            }
            ReasoningDetailKind::Encrypted => {
                if let Some(sig) = d.payload.get("encrypted_content").and_then(|v| v.as_str()) {
                    if group.encrypted_content.is_none() {
                        group.encrypted_content = Some(sig.to_string());
                    } else {
                        // Multiple Encrypted details on the same id:
                        // surface as an inner reasoning_encrypted
                        // content block so no signature is lost.
                        group
                            .content
                            .push(ReasoningContentItem::ReasoningEncrypted {
                                encrypted_content: sig.to_string(),
                            });
                    }
                }
            }
            // Unrecognized kind: this egress's `reasoning` item has no
            // slot for an arbitrary shape (summary/content/
            // encrypted_content are the complete set), so it contributes
            // nothing to the group -- the same forward-shaped no-op every
            // arm above already applies when its own expected payload
            // field is absent.
            //
            // Cross-dialect only. The Responses ingress is the sole
            // same-dialect producer of `reasoning_details`, and both of its
            // constructing helpers emit only Summary / Encrypted / Text --
            // an unknown inner reasoning-content type dies at the inner
            // helper's own catch-all before a detail is ever built. An
            // `Other` kind therefore arises only from `Deserialize` mapping
            // an unrecognized discriminator on the canonical schema, which
            // a Chat Completions client reaches by deserializing
            // `ChatRequest` wholesale. Seed per foundations sec 14,
            // deletion-blocked pending per-lane wire evidence.
            // TRANSLATION-DROP: lane=openai-responses class=reasoning_detail_kind_unsupported test=unrecognized_detail_kind_drops_from_the_wire_and_counts
            ReasoningDetailKind::Other(tag) => {
                unsupported_kind_count += 1;
                unsupported_kinds.push_distinct(sanitize_for_log(tag));
                tally.record_reasoning_detail_kind();
            }
        }
    }

    let mut empty_encrypted_count: u32 = 0;
    let mut unsigned_text_count: u32 = 0;
    for key in order {
        let group = groups.remove(&key).expect("recorded in order");
        let encrypted_content = group.encrypted_content.unwrap_or_default();
        if !encrypted_content.is_empty() {
            out.push(ResponseInputItem::Reasoning {
                id: key,
                summary: group.summary,
                content: group.content,
                encrypted_content,
                carried: CarriedMembers::default(),
            });
            continue;
        }
        // No signature: re-injecting the item by its upstream id is a hard
        // "item not found" rejection, so the id never ships. The upstream
        // item id is a reasoning-replay artifact and must never reach a log
        // line at any level -- only bounded counts are logged here.
        //
        // The reasoning text has no verified signature-less carrier: only
        // the id-less summary shape has been observed accepted upstream, so
        // shipping `reasoning_text` beside it risks failing the whole
        // request. Same-dialect reachable: the Responses ingress attaches an
        // `Encrypted` detail only for a non-empty inbound signature.
        // TRANSLATION-DROP: lane=openai-responses class=reasoning_text_unsigned test=unsigned_reasoning_text_drops_from_the_wire_and_counts
        if !group.content.is_empty() {
            unsigned_text_count += 1;
            tally.record_reasoning_text_unsigned();
        }
        // TRANSLATION-DROP: structural -- a signature-less group with no summary carries nothing replayable but its id, which must not ship
        if group.summary.is_empty() {
            empty_encrypted_count += 1;
            continue;
        }
        out.push(ResponseInputItem::Reasoning {
            id: None,
            summary: group.summary,
            content: Vec::new(),
            encrypted_content,
            carried: CarriedMembers::default(),
        });
    }
    if empty_encrypted_count > 0 {
        tracing::debug!(
            skipped_empty_encrypted = empty_encrypted_count,
            "openai-responses: skipped reasoning replay item(s) with empty encrypted_content"
        );
    }
    if unsigned_text_count > 0 {
        tracing::debug!(
            dropped = unsigned_text_count,
            "openai-responses: dropped reasoning_text from reasoning item(s) with no encrypted_content"
        );
    }

    if skipped_count > 0 {
        tracing::debug!(
            skipped = skipped_count,
            formats = ?skipped_formats.items(),
            formats_truncated = skipped_formats.truncated(),
            "openai-responses: skipped reasoning_details entries with a non-Responses-family format"
        );
    }
    if stripped_count > 0 {
        tracing::debug!(
            stripped = stripped_count,
            lane = ?lane,
            "openai-responses: stripped reasoning_details entries whose replay scheme the target lane rejects"
        );
    }
    if unsupported_kind_count > 0 {
        tracing::debug!(
            dropped = unsupported_kind_count,
            kinds = ?unsupported_kinds.items(),
            kinds_truncated = unsupported_kinds.truncated(),
            "openai-responses: dropped reasoning_details entries whose kind has no Responses reasoning-item slot"
        );
    }
}

#[derive(Default)]
struct ReasoningGroup {
    summary: Vec<ReasoningSummaryItem>,
    content: Vec<ReasoningContentItem>,
    encrypted_content: Option<String>,
}

/// Translate a canonical `Role::Tool` message into a
/// `function_call_output` input item.
///
/// An absent or empty `tool_call_id` forwards as an empty `call_id`; see
/// `extract_tool_results` for the same rule on the Anthropic-shape lane.
///
/// `turn` is the client's record of the message. A Responses client's string
/// stays a string and its list a list, less the items this lane cannot send;
/// a list left with none goes out as an empty string.
fn translate_tool_message(
    id: &str,
    policy: InputPolicy<'_>,
    turn: Option<&ResponsesTurnItems>,
    msg: &Message,
    out: &mut Vec<ResponseInputItem>,
    tally: &mut ResponsesDropTally,
) -> Result<()> {
    let raw_call_id = msg.tool_call_id.as_deref().unwrap_or("");
    let call_id = crate::tool_id::sanitize_tool_id(raw_call_id).into_owned();
    let is_list = policy.keeps_tool_output_list(turn, &msg.content);
    let output = match &msg.content {
        MessageContent::Text(text) if is_list => {
            FunctionCallOutputBody::Items(vec![FunctionCallOutputContentItem::InputText {
                text: text.clone(),
                carried: CarriedMembers::default(),
            }])
        }
        MessageContent::Null if is_list => FunctionCallOutputBody::Items(Vec::new()),
        MessageContent::Parts(parts) if is_list => {
            build_tool_output_items(id, policy, parts, tally)?
        }
        MessageContent::Text(t) => FunctionCallOutputBody::Text(t.clone()),
        MessageContent::Null => FunctionCallOutputBody::Text(String::new()),
        MessageContent::Parts(parts) => build_tool_output_body(id, policy, parts, tally)?,
    };
    out.push(ResponseInputItem::FunctionCallOutput {
        call_id,
        output,
        carried: policy.message_carried(msg, FUNCTION_CALL_OUTPUT_ITEM_KEYS),
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-part translation
// ---------------------------------------------------------------------------

fn build_user_content(
    id: &str,
    policy: InputPolicy<'_>,
    content: &MessageContent,
    tally: &mut ResponsesDropTally,
) -> Result<Vec<ResponsesContentItem>> {
    let auth_kind = policy.auth_kind;
    match content {
        MessageContent::Text(t) if t.is_empty() => Ok(Vec::new()),
        MessageContent::Text(t) => Ok(vec![ResponsesContentItem::InputText {
            text: t.clone(),
            prompt_cache_breakpoint: None,
            carried: CarriedMembers::default(),
        }]),
        MessageContent::Null => Ok(Vec::new()),
        MessageContent::Parts(parts) => {
            let mut out: Vec<ResponsesContentItem> = Vec::with_capacity(parts.len());
            for p in parts {
                match p {
                    ContentPart::Known(known @ KnownContentPart::Text { text, .. }) => {
                        if !text.is_empty() {
                            out.push(ResponsesContentItem::InputText {
                                text: text.clone(),
                                prompt_cache_breakpoint: None,
                                carried: policy.part_carried(known, INPUT_TEXT_KEYS),
                            });
                        }
                    }
                    ContentPart::Known(KnownContentPart::Image { source, .. }) => {
                        if let Some(item) = translate_image_source(id, source, tally)? {
                            out.push(item);
                        }
                    }
                    ContentPart::Known(known @ KnownContentPart::ImageUrl { image_url, .. }) => {
                        let (image, detail) =
                            read_image_url(id, image_url, PartLocation::UserMessage)?;
                        let carried = policy.part_carried(known, image.block_keys());
                        out.push(ResponsesContentItem::InputImage {
                            image,
                            detail,
                            carried,
                        });
                    }
                    ContentPart::Known(KnownContentPart::ToolResult { .. }) => {
                        // Lifted to FunctionCallOutput in
                        // `extract_tool_results`; skip silently here.
                    }
                    ContentPart::Known(KnownContentPart::File { file, .. }) => {
                        out.push(translate_file_part(id, auth_kind, file)?);
                    }
                    ContentPart::Known(KnownContentPart::Document {
                        source,
                        title,
                        citations,
                        ..
                    }) => {
                        let doc = DocumentPart {
                            source,
                            title: title.as_deref(),
                            citations: citations.as_ref(),
                        };
                        out.extend(user_document_item(id, auth_kind, &doc, tally)?);
                    }
                    ContentPart::Known(other) => {
                        tracing::warn!(
                            provider = id,
                            part_type = other.type_tag(),
                            "dropping unsupported content part on Responses egress"
                        );
                    }
                    ContentPart::Other {
                        type_tag, extras, ..
                    } => {
                        let part = UnknownPart { type_tag, extras };
                        out.extend(unknown_content_part(
                            id,
                            auth_kind,
                            policy.unknown,
                            &part,
                            tally,
                        )?);
                    }
                }
            }
            Ok(out)
        }
    }
}

/// Per-part walker for an assistant turn. Routes each part into the
/// appropriate output bucket: `Thinking` -> reasoning items;
/// `RedactedThinking` -> a restored reasoning item when the blob is a
/// self-describing envelope, otherwise nothing (an opaque foreign blob is
/// not a valid token for the `encrypted_content` slot); `Text` -> message
/// content (output_text); `ToolUse` -> a separate `FunctionCall` input
/// item. Every other known part drops with a WARN; an unmodeled part never
/// reaches this walker (see [`unknown_content_part`]).
///
/// `suppress_thinking_parts` is true when `reasoning_details` already
/// produced Reasoning items: in that case Thinking + RedactedThinking
/// content parts are skipped (with a debug log) to avoid duplicate
/// Reasoning items on the wire. The canonical schema invariant is
/// that the two surfaces are mutually exclusive; we prefer the
/// response-side `reasoning_details` because it carries the JWT
/// signature in a slot that ContentPart::Thinking lacks.
fn walk_assistant_part(
    id: &str,
    policy: InputPolicy<'_>,
    p: &KnownContentPart,
    suppress_thinking_parts: bool,
    reasoning: &mut Vec<ResponseInputItem>,
    message_content: &mut Vec<ResponsesContentItem>,
    tool_calls: &mut Vec<ResponseInputItem>,
) -> Result<()> {
    let auth_kind = policy.auth_kind;
    match p {
        KnownContentPart::Text { text, .. } => {
            if !text.is_empty() {
                message_content.push(ResponsesContentItem::OutputText {
                    text: text.clone(),
                    carried: policy.part_carried(p, OUTPUT_TEXT_KEYS),
                });
            }
        }
        KnownContentPart::Thinking {
            thinking,
            signature,
            extras: _,
        } => {
            if suppress_thinking_parts {
                tracing::debug!(
                    provider = id,
                    role = "assistant",
                    "skipping Thinking content-part because reasoning_details already emitted Reasoning items"
                );
            } else {
                reasoning.extend(translate_thinking_part(
                    thinking,
                    signature.as_deref(),
                    None,
                    auth_kind,
                ));
            }
        }
        KnownContentPart::RedactedThinking { data, extras: _ } => {
            if suppress_thinking_parts {
                tracing::debug!(
                    provider = id,
                    role = "assistant",
                    "skipping RedactedThinking content-part because reasoning_details already emitted Reasoning items"
                );
            } else {
                // A RedactedThinking content-part carries an opaque blob
                // with no format tag of its own. When it is a
                // Responses-family artifact that crossed a dialect with no
                // slot for its id and scheme, both ride inside a
                // self-describing envelope and are restored here --
                // without which the artifact is unreplayable on the lane
                // that issued it and reasoning continuity is lost.
                //
                // The restored (scheme, id) is CLIENT-CONTROLLED and is a
                // HINT ONLY. It is fed into exactly the same replay gate a
                // natively tagged detail passes through, so a claim can
                // never be what admits a blob to a lane. A non-envelope
                // blob -- an Anthropic-native redacted_thinking above all
                // -- restores nothing and is not forwarded: it is not a
                // valid token for this slot.
                reasoning.extend(decode_redacted_thinking(data, auth_kind));
            }
        }
        KnownContentPart::ToolUse {
            id: tu_id,
            name,
            input,
            ..
        } => {
            tool_calls.push(ResponseInputItem::FunctionCall {
                call_id: crate::tool_id::sanitize_tool_id(tu_id).into_owned(),
                name: name.clone(),
                arguments: serde_json::to_string(input).map_err(|e| {
                    Error::Internal(format!("provider `{id}`: serialize tool arguments: {e}"))
                })?,
                namespace: None,
                carried: CarriedMembers::default(),
            });
        }
        KnownContentPart::ImageUrl { image_url, .. } if image_file_id(image_url).is_some() => {
            return Err(tool_result_blocks::image_by_file_id_refusal(
                id,
                "an image given by file id cannot be sent in an assistant message: \
                 send it in a user message",
            ));
        }
        other => {
            tracing::warn!(
                provider = id,
                part_type = other.type_tag(),
                role = "assistant",
                "dropping unsupported assistant content part on Responses egress"
            );
        }
    }
    Ok(())
}

/// The signature to forward as `encrypted_content`, or `None` when there
/// is nothing this lane can validly replay.
///
/// A signature survives only when its source `format` is a
/// Responses-family tag whose replay scheme the target lane does not
/// reject. Otherwise it is not a token this lane's validator will accept,
/// and forwarding it corrupts the replay gate on the upstream server.
///
/// An unproven (artifact, lane) pair is carried optimistically: this layer
/// neither retries nor learns, and carrying once is what lets the pair be
/// settled from a real upstream verdict.
///
/// An absent or empty signature is `None` for the same reason a rejected
/// one is: an item whose `encrypted_content` is empty has no replayable
/// content, and re-injecting it by its upstream id is either a no-op or a
/// hard "item not found" rejection.
fn replayable_signature(
    signature: Option<&str>,
    format: Option<&str>,
    auth_kind: AuthKind,
) -> Option<String> {
    if !is_replayed_format(format, lane_scheme(auth_kind)) {
        return None;
    }
    signature.filter(|s| !s.is_empty()).map(str::to_string)
}

/// Restore a reasoning artifact from a `redacted_thinking` blob that
/// crossed a dialect with no slot for its id and scheme.
///
/// Returns `None` for every blob that is not a well-formed envelope --
/// a dialect-native redacted blob, a truncated or malformed envelope, an
/// unknown envelope version -- which leaves the caller holding an opaque
/// foreign blob and emitting no item, exactly as it would without this
/// decode.
///
/// SECURITY: the envelope is CLIENT-CONTROLLED. Anyone can mint one
/// claiming any scheme and any id, so the unwrapped pair is a HINT and
/// never an authorization. The claimed scheme is fed into the same replay
/// gate a natively tagged detail passes through, which means a claim of a
/// scheme the target lane rejects strips the artifact regardless of what
/// was claimed. The gate decides; the claim never does.
///
/// The blob rides through byte-identical to the bytes the provider
/// originally issued, so prompt-cache affinity upstream is untouched.
fn decode_redacted_thinking(data: &str, auth_kind: AuthKind) -> Option<ResponseInputItem> {
    let (_, claimed_id, blob) = replayed_envelope(data, lane_scheme(auth_kind))?;
    Some(ResponseInputItem::Reasoning {
        id: claimed_id.map(str::to_string),
        summary: Vec::new(),
        content: Vec::new(),
        encrypted_content: blob.to_string(),
        carried: CarriedMembers::default(),
    })
}

/// Translate a canonical Thinking block to a Responses-shape `Reasoning`
/// input item, or `None` when the block has no signature this lane can
/// replay (see [`replayable_signature`]).
///
/// Returning `Option` rather than an item with empty `encrypted_content`
/// is what keeps the empty-item floor structural: the walk path and the
/// `reasoning_details` lift path cannot drift apart on whether an
/// unreplayable item is emitted, because no producer can build one.
pub(super) fn translate_thinking_part(
    thinking: &str,
    signature: Option<&str>,
    format: Option<&str>,
    auth_kind: AuthKind,
) -> Option<ResponseInputItem> {
    let encrypted_content = replayable_signature(signature, format, auth_kind)?;
    let summary = if thinking.is_empty() {
        Vec::new()
    } else {
        vec![ReasoningSummaryItem::SummaryText {
            text: thinking.to_string(),
        }]
    };
    Some(ResponseInputItem::Reasoning {
        id: None,
        summary,
        content: Vec::new(),
        encrypted_content,
        carried: CarriedMembers::default(),
    })
}

/// The carrier fields of a file part, shared by the user-turn `input_file`
/// and the tool-output `input_file` so both positions read the same fields.
struct FileCarrier {
    file_data: Option<String>,
    file_id: Option<String>,
    file_url: Option<String>,
    filename: Option<String>,
}

impl FileCarrier {
    fn into_tool_output_item(self) -> FunctionCallOutputContentItem {
        FunctionCallOutputContentItem::InputFile {
            file_data: self.file_data,
            file_id: self.file_id,
            file_url: self.file_url,
            filename: self.filename,
        }
    }
}

/// Read a file part's carrier fields from its object: the nested `file`
/// object of an OpenAI-shape `File` part, or the flat fields of a native
/// Responses `input_file` block. `file_data` is a `data:<mime>;base64,<...>`
/// URI for an inline upload, `file_id` references a previously-uploaded
/// file, `file_url` names a fetchable file; `filename` is optional. A field
/// that is absent, empty or not a string is left off the wire.
///
/// A part naming no carrier still forwards as an `input_file`, and the
/// upstream decides whether it names enough. A part whose only carriers are
/// non-strings fails the request instead: the carrier slots are strings,
/// so what the caller sent has no slot.
fn file_carrier(id: &str, fields: Option<&serde_json::Map<String, Value>>) -> Result<FileCarrier> {
    let raw = |key: &str| fields.and_then(|m| m.get(key));
    let field = |key: &str| {
        raw(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let carrier = FileCarrier {
        file_data: field("file_data"),
        file_id: field("file_id"),
        file_url: field("file_url"),
        filename: field("filename"),
    };
    let names_no_string_carrier =
        carrier.file_data.is_none() && carrier.file_id.is_none() && carrier.file_url.is_none();
    let carries_a_non_string = FILE_CARRIER_KEYS
        .iter()
        .any(|key| raw(key).is_some_and(|v| !v.is_string() && !v.is_null()));
    if names_no_string_carrier && carries_a_non_string {
        return Err(Error::normalize_request(
            id,
            "file content part has no string carrier: file_data, file_id and \
             file_url are absent, empty or not strings",
            RefusalReason::Unrepresentable,
        ));
    }
    Ok(carrier)
}

const FILE_CARRIER_KEYS: [&str; 3] = ["file_data", "file_id", "file_url"];

/// Whether this lane leaves a user-turn file's `file_url` off the wire.
/// Bedrock Mantle does, beside a non-empty `file_data` or `file_id`: the
/// part still names its bytes without the url. A Mantle part whose only
/// carrier is the url is refused instead (see `translate_file_part`).
pub(super) fn withholds_user_file_url(auth_kind: AuthKind, file: &Value) -> bool {
    file.as_object()
        .is_some_and(|fields| withholds_file_url_field(auth_kind, fields))
}

/// [`withholds_user_file_url`] over a file part's carrier fields.
fn withholds_file_url_field(auth_kind: AuthKind, fields: &Map<String, Value>) -> bool {
    matches!(auth_kind, AuthKind::BedrockMantle)
        && non_empty_str(fields, "file_url")
        && (non_empty_str(fields, "file_data") || non_empty_str(fields, "file_id"))
}

fn non_empty_str(fields: &Map<String, Value>, key: &str) -> bool {
    fields
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

/// The refusal for a user file whose only carrier is `file_url` on Bedrock
/// Mantle, which forwards no client-supplied file url: a file must arrive
/// inline or by file id there.
fn url_only_file_refusal(id: &str) -> Error {
    Error::normalize_request(
        id,
        "file content part on a user message carries only file_url, which \
         bedrock-mantle does not forward: send file_data or file_id",
        RefusalReason::Unrepresentable,
    )
}

/// Whether `auth_kind` refuses a user file whose only carrier is `file_url`.
const fn refuses_url_only_file(auth_kind: AuthKind, carrier: &FileCarrier) -> bool {
    matches!(auth_kind, AuthKind::BedrockMantle)
        && carrier.file_url.is_some()
        && carrier.file_data.is_none()
        && carrier.file_id.is_none()
}

/// Translate an OpenAI-shape `File` part's nested `file` object into a
/// `ResponsesContentItem::InputFile`. On Bedrock Mantle a part whose only
/// carrier is `file_url` fails the request.
fn translate_file_part(
    id: &str,
    auth_kind: AuthKind,
    file: &Value,
) -> Result<ResponsesContentItem> {
    let carrier = file_carrier(id, file.as_object())?;
    if refuses_url_only_file(auth_kind, &carrier) {
        return Err(url_only_file_refusal(id));
    }
    let FileCarrier {
        file_data,
        file_id,
        file_url,
        filename,
    } = carrier;
    let file_url = file_url.filter(|_| !withholds_user_file_url(auth_kind, file));
    Ok(ResponsesContentItem::InputFile {
        file_data,
        file_id,
        file_url,
        filename,
    })
}

/// A content part this egress does not model, as the ingress preserved it.
struct UnknownPart<'a> {
    type_tag: &'a str,
    extras: &'a Map<String, Value>,
}

/// The wire item for an unmodeled content part, or `None` when it drops.
///
/// Forwarded verbatim, rebuilt as a modeled `input_file`, or dropped, per
/// [`UnknownParts`]. A rebuilt `input_file` goes through
/// `translate_file_part`, so only its carrier fields can ship and the
/// Mantle file url rule applies to it as to a modeled file part.
fn unknown_content_part(
    id: &str,
    auth_kind: AuthKind,
    unknown: UnknownParts,
    part: &UnknownPart<'_>,
    tally: &mut ResponsesDropTally,
) -> Result<Option<ResponsesContentItem>> {
    match unknown {
        UnknownParts::Forward => Ok(Some(forward_unknown_part(auth_kind, part, tally))),
        UnknownParts::RebuildFilesOnly if part.type_tag == "input_file" => {
            let fields = Value::Object(part.extras.clone());
            let rebuilt = translate_file_part(id, auth_kind, &fields)?;
            if part.extras.contains_key(PromptCacheField::Breakpoint.key()) {
                tally.record_forwarded_breakpoint_withheld();
            }
            Ok(Some(rebuilt))
        }
        // TRANSLATION-DROP: lane=openai-responses class=content_part_unrepresentable test=unknown_user_part_forwards_same_dialect_and_counts_otherwise
        UnknownParts::RebuildFilesOnly | UnknownParts::Drop => {
            tracing::warn!(
                provider = id,
                part_type = %sanitize_for_log(part.type_tag),
                "dropping forward-compat content part on Responses egress"
            );
            tally.record_content_part_unrepresentable();
            Ok(None)
        }
    }
}

/// The part as the client wrote it, less a `prompt_cache_breakpoint` the
/// auth surface does not take: the block carries its own breakpoint, so this
/// is the one place that decides whether it ships.
fn forward_unknown_part(
    auth_kind: AuthKind,
    part: &UnknownPart<'_>,
    tally: &mut ResponsesDropTally,
) -> ResponsesContentItem {
    let mut block = part.extras.clone();
    let breakpoint = PromptCacheField::Breakpoint;
    if breakpoint.admission(auth_kind) != super::extras::Admission::Verbatim
        && block.remove(breakpoint.key()).is_some()
    {
        tally.record_forwarded_breakpoint_withheld();
    }
    block.insert("type".into(), Value::String(part.type_tag.to_string()));
    ResponsesContentItem::Verbatim(block)
}

/// Whether this lane withholds the `file_url` of an unmodeled `input_file`
/// part forwarded from the Responses dialect.
pub(super) fn withholds_forwarded_file_url(
    auth_kind: AuthKind,
    type_tag: &str,
    extras: &Map<String, Value>,
) -> bool {
    type_tag == "input_file" && withholds_file_url_field(auth_kind, extras)
}

/// Build a tool-output `input_file` item from a file part's carrier fields.
fn tool_output_file_item(
    id: &str,
    fields: Option<&serde_json::Map<String, Value>>,
) -> Result<FunctionCallOutputContentItem> {
    file_carrier(id, fields).map(FileCarrier::into_tool_output_item)
}

/// Where an image or document part sits, for the refusal text.
#[derive(Clone, Copy)]
enum PartLocation {
    UserMessage,
    ToolResult,
}

impl PartLocation {
    const fn label(self) -> &'static str {
        match self {
            Self::UserMessage => "on a user message",
            Self::ToolResult => "in a tool result",
        }
    }
}

/// Read the string `key` of an image or document object (`part` names which,
/// for the refusal text) for a wire string slot. An absent, null or empty
/// value forwards as `""`: the slot holds it and only the upstream can
/// object. A value of any other JSON type has no string form to carry, so it
/// fails the request.
fn string_slot(id: &str, obj: &Value, key: &str, at: PartLocation, part: &str) -> Result<String> {
    str_slot(id, obj, key, at, part).map(str::to_owned)
}

/// Borrowing form of [`string_slot`], for a value only read into a larger
/// string.
fn str_slot<'a>(
    id: &str,
    obj: &'a Value,
    key: &str,
    at: PartLocation,
    part: &str,
) -> Result<&'a str> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) => Ok(s.as_str()),
        Some(_) => Err(Error::normalize_request(
            id,
            format!(
                "{part} content part {} has a non-string `{key}`",
                at.label()
            ),
            RefusalReason::Unrepresentable,
        )),
    }
}

/// Read an OpenAI-shape `image_url` object into the wire's image reference
/// and optional `detail`. An object naming its image by file id keeps the
/// id; otherwise an absent or empty url forwards as `""`. An
/// `image_url` that is not an object has no url field to read, so it fails
/// the request.
fn read_image_url(
    id: &str,
    image_url: &Value,
    at: PartLocation,
) -> Result<(ImageRef, Option<String>)> {
    if !image_url.is_object() {
        return Err(Error::normalize_request(
            id,
            format!("image_url content part {} is not an object", at.label()),
            RefusalReason::Unrepresentable,
        ));
    }
    let image = match image_file_id(image_url) {
        Some(file_id) => ImageRef::FileId(file_id.to_string()),
        None => ImageRef::Url(string_slot(id, image_url, "url", at, "image")?),
    };
    let detail = image_url
        .get("detail")
        .and_then(|d| d.as_str())
        .map(str::to_string);
    Ok((image, detail))
}

/// Translate a canonical `Image` source block to a
/// `ResponsesContentItem::InputImage`.
///
/// An absent or empty base64 `data` or `url` forwards verbatim into the
/// `image_url` string; a non-string one fails the request. An unrecognized
/// source shape is a forward-compat extension this egress cannot
/// represent, so it yields `Ok(None)` and a WARN.
///
/// The unrecognized-kind drop is CROSS-DIALECT ONLY. The Responses ingress
/// produces no `KnownContentPart::Image` at all -- an `input_image` block
/// becomes the OpenAI-shape `ImageUrl` carrier, which takes the sibling arm
/// in `build_user_content` and never reaches here. An `Image` part with a
/// `source.type` outside `base64` / `url` therefore arrives only from an
/// Anthropic-shape or forward-compat client. Seed per foundations sec 14,
/// deletion-blocked pending per-lane wire evidence.
fn translate_image_source(
    id: &str,
    source: &serde_json::Value,
    tally: &mut ResponsesDropTally,
) -> Result<Option<ResponsesContentItem>> {
    let kind = source.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match kind {
        "base64" => {
            let media_type = source
                .get("media_type")
                .and_then(|m| m.as_str())
                .unwrap_or("application/octet-stream");
            let data = str_slot(id, source, "data", PartLocation::UserMessage, "image")?;
            Ok(Some(ResponsesContentItem::InputImage {
                image: ImageRef::Url(format!("data:{media_type};base64,{data}")),
                detail: None,
                carried: CarriedMembers::default(),
            }))
        }
        "url" => {
            let url = string_slot(id, source, "url", PartLocation::UserMessage, "image")?;
            Ok(Some(ResponsesContentItem::InputImage {
                image: ImageRef::Url(url),
                detail: None,
                carried: CarriedMembers::default(),
            }))
        }
        // TRANSLATION-DROP: lane=openai-responses class=image_source_kind_unrepresentable test=unknown_user_image_source_kind_drops_from_the_wire_and_counts
        other => {
            tracing::warn!(
                provider = id,
                source_kind = other,
                "dropping image part with unknown source kind in a content part on Responses egress"
            );
            tally.record_image_source_kind();
            Ok(None)
        }
    }
}

/// Build a `FunctionCallOutputBody` from parts no Responses client listed
/// (see [`InputPolicy::keeps_tool_output_list`]). When every part is plain
/// text with no member this lane emits, the result collapses to a flat
/// string, which has nowhere to keep a part's members. Otherwise each part
/// becomes a typed item; a body left with no item after drops collapses to an
/// empty string, as a null content does. An image or file part no slot can
/// hold fails the request.
fn build_tool_output_body(
    id: &str,
    policy: InputPolicy<'_>,
    parts: &[ContentPart],
    tally: &mut ResponsesDropTally,
) -> Result<FunctionCallOutputBody> {
    let all_plain_text = parts.iter().all(|p| match p {
        ContentPart::Known(known @ KnownContentPart::Text { .. }) => {
            !policy.emits_tool_output_text_members(known)
        }
        _ => false,
    });
    if all_plain_text {
        let mut buf = String::new();
        for p in parts {
            if let ContentPart::Known(KnownContentPart::Text { text, .. }) = p {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(text);
            }
        }
        return Ok(FunctionCallOutputBody::Text(buf));
    }
    build_tool_output_items(id, policy, parts, tally)
}

/// The typed half of [`build_tool_output_body`]: each part becomes an item,
/// with no flat-string collapse. A body left with no item after drops
/// collapses to an empty string.
fn build_tool_output_items(
    id: &str,
    policy: InputPolicy<'_>,
    parts: &[ContentPart],
    tally: &mut ResponsesDropTally,
) -> Result<FunctionCallOutputBody> {
    let mut items: Vec<FunctionCallOutputContentItem> = Vec::with_capacity(parts.len());
    for p in parts {
        if let Some(item) = translate_tool_output_part(id, policy, p, tally)? {
            items.push(item);
        }
    }
    if items.is_empty() {
        return Ok(FunctionCallOutputBody::Text(String::new()));
    }
    Ok(FunctionCallOutputBody::Items(items))
}

/// Whether this lane forwards file parts inside a tool output.
// Bedrock Mantle has no evidence that it accepts `input_file` in a tool output.
const fn forwards_tool_output_files(auth_kind: AuthKind) -> bool {
    !matches!(auth_kind, AuthKind::BedrockMantle)
}

/// Translate one tool-result part into a typed output item, or `Ok(None)`
/// when the part has no tool-output slot on this lane.
fn translate_tool_output_part(
    id: &str,
    policy: InputPolicy<'_>,
    part: &ContentPart,
    tally: &mut ResponsesDropTally,
) -> Result<Option<FunctionCallOutputContentItem>> {
    let auth_kind = policy.auth_kind;
    match part {
        ContentPart::Known(known @ KnownContentPart::Text { text, .. }) => {
            Ok(Some(FunctionCallOutputContentItem::InputText {
                text: text.clone(),
                carried: policy.tool_output_text_carried(known),
            }))
        }
        ContentPart::Known(KnownContentPart::Image { source, .. }) => {
            translate_tool_image_source(id, source, tally)
        }
        ContentPart::Known(KnownContentPart::ImageUrl { image_url, .. }) => {
            translate_tool_image_url(id, image_url).map(Some)
        }
        ContentPart::Known(KnownContentPart::File { file, .. })
            if forwards_tool_output_files(auth_kind) =>
        {
            tool_output_file_item(id, file.as_object()).map(Some)
        }
        ContentPart::Known(KnownContentPart::Document {
            source,
            title,
            citations,
            ..
        }) if forwards_tool_output_files(auth_kind) => {
            let doc = DocumentPart {
                source,
                title: title.as_deref(),
                citations: citations.as_ref(),
            };
            let carrier = document_file(id, &doc, PartLocation::ToolResult, tally)?;
            Ok(carrier.map(FileCarrier::into_tool_output_item))
        }
        ContentPart::Other {
            type_tag, extras, ..
        } if type_tag == "input_file" && forwards_tool_output_files(auth_kind) => {
            tool_output_file_item(id, Some(extras)).map(Some)
        }
        // TRANSLATION-DROP: lane=openai-responses class=tool_result_part_unsupported test=tool_result_unsupported_parts_drop_from_the_wire_and_count_once
        other => {
            tracing::warn!(
                provider = id,
                part_type = %sanitize_for_log(other.type_tag()),
                role = "tool",
                "dropping unsupported tool result part on Responses egress"
            );
            tally.record_tool_result_part_unsupported();
            Ok(media_omitted_item(other))
        }
    }
}

/// The text item left where a dropped part held inline media, so the model
/// sees the tool returned something there; `None` for any other dropped
/// part.
fn media_omitted_item(part: &ContentPart) -> Option<FunctionCallOutputContentItem> {
    serde_json::to_value(part)
        .is_ok_and(|v| tool_result_blocks::carries_inline_media(&v))
        .then(|| FunctionCallOutputContentItem::InputText {
            text: tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER.to_string(),
            carried: CarriedMembers::default(),
        })
}

/// Translate an OpenAI-shape `image_url` object inside a tool result.
fn translate_tool_image_url(id: &str, image_url: &Value) -> Result<FunctionCallOutputContentItem> {
    let (image, detail) = read_image_url(id, image_url, PartLocation::ToolResult)?;
    Ok(FunctionCallOutputContentItem::InputImage { image, detail })
}

/// Translate an Anthropic-shape image source inside a tool result to a
/// `FunctionCallOutputContentItem::InputImage`.
///
/// An absent or empty base64 `data` or `url` forwards verbatim; a
/// non-string one fails the request; an unrecognized source kind yields
/// `Ok(None)` and a WARN.
///
/// Same reachability as [`translate_image_source`]: cross-dialect only.
/// The Responses ingress models a tool output's content blocks through the
/// same `parse_content_block` walk, which mints the OpenAI-shape `ImageUrl`
/// carrier for `input_image` and never a `KnownContentPart::Image`. Seed per
/// foundations sec 14, deletion-blocked pending per-lane wire evidence.
fn translate_tool_image_source(
    id: &str,
    source: &serde_json::Value,
    tally: &mut ResponsesDropTally,
) -> Result<Option<FunctionCallOutputContentItem>> {
    let kind = source.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match kind {
        "base64" => {
            let media_type = source
                .get("media_type")
                .and_then(|m| m.as_str())
                .unwrap_or("application/octet-stream");
            let data = str_slot(id, source, "data", PartLocation::ToolResult, "image")?;
            Ok(Some(FunctionCallOutputContentItem::InputImage {
                image: ImageRef::Url(format!("data:{media_type};base64,{data}")),
                detail: None,
            }))
        }
        "url" => {
            let url = string_slot(id, source, "url", PartLocation::ToolResult, "image")?;
            Ok(Some(FunctionCallOutputContentItem::InputImage {
                image: ImageRef::Url(url),
                detail: None,
            }))
        }
        // TRANSLATION-DROP: lane=openai-responses class=image_source_kind_unrepresentable test=unknown_tool_result_image_source_kind_drops_from_the_wire_and_counts
        other => {
            tracing::warn!(
                provider = id,
                source_kind = other,
                role = "tool",
                "dropping image part with unknown source kind in tool result on Responses egress"
            );
            tally.record_image_source_kind();
            Ok(None)
        }
    }
}

#[cfg(test)]
mod messages_tests {
    use serde_json::json;

    use routectl_core::{
        BEDROCK_MANTLE, CODEX_OAUTH, OPENAI_APIKEY, OPENAI_RESPONSES_V1, ReasoningDetail,
        ReasoningDetailKind,
    };

    use super::super::types::ResponseInputItem;
    use super::super::{AuthKind, OPENAI_RESPONSES_FORMAT};
    use super::{ResponsesDropTally, lift_reasoning_details, translate_thinking_part};
    use crate::bounded_diagnostics::MAX_LOGGED_DIAGNOSTIC_ITEMS;

    /// Drive the lift with a throwaway tally that is never flushed, so a
    /// test exercising the lift in isolation asserts its OUTPUT and its LOG
    /// records without touching the drop registry. The counter-delta
    /// assertions live in the drop-policy fragment, which drives the lift
    /// through `build_input` (the site that does flush) instead.
    fn lift(details: &[ReasoningDetail], lane: AuthKind, out: &mut Vec<ResponseInputItem>) {
        let mut tally = ResponsesDropTally::default();
        lift_reasoning_details(details, lane, out, &mut tally);
    }

    fn make_detail(
        format: Option<&str>,
        kind: ReasoningDetailKind,
        payload: serde_json::Value,
    ) -> ReasoningDetail {
        ReasoningDetail {
            kind,
            id: None,
            format: format.map(str::to_string),
            index: None,
            payload,
        }
    }

    // -------------------------------------------------------------------
    // Finding 5: lift_reasoning_details skips non-openai-responses-v1
    // entries and aggregates the dropped formats for debug logging.
    // -------------------------------------------------------------------

    #[test]
    fn lift_skips_anthropic_format_details() {
        // Arrange: one detail with anthropic-claude-v1 format.
        let details = vec![make_detail(
            Some("anthropic-claude-v1"),
            ReasoningDetailKind::Text,
            json!({"text": "some reasoning"}),
        )];

        // Act
        let mut out = Vec::new();
        lift(&details, AuthKind::ChatgptOauth, &mut out);

        // Assert: no items emitted for anthropic-format details.
        assert!(
            out.is_empty(),
            "expected no Reasoning items from anthropic-claude-v1 details"
        );
    }

    #[test]
    fn lift_skips_format_less_details() {
        // Arrange: detail with no format tag.
        let details = vec![make_detail(
            None,
            ReasoningDetailKind::Text,
            json!({"text": "some reasoning"}),
        )];

        // Act
        let mut out = Vec::new();
        lift(&details, AuthKind::ChatgptOauth, &mut out);

        // Assert: no items emitted for format-less details.
        assert!(
            out.is_empty(),
            "expected no Reasoning items from format-less details"
        );
    }

    #[test]
    fn lift_includes_openai_responses_v1_details() {
        // Arrange: a v1 detail carrying an encrypted_content signature
        // (the only shape that can be validly replayed).
        let details = vec![make_detail(
            Some(OPENAI_RESPONSES_FORMAT),
            ReasoningDetailKind::Encrypted,
            json!({"encrypted_content": "SIG"}),
        )];

        // Act
        let mut out = Vec::new();
        lift(&details, AuthKind::ChatgptOauth, &mut out);

        // Assert: openai-responses-v1 details produce a Reasoning item.
        assert_eq!(
            out.len(),
            1,
            "expected one Reasoning item from openai-responses-v1 detail"
        );
    }

    /// An unrecognized kind has no slot in this egress's `reasoning`
    /// item -- summary/content/encrypted_content are the complete set --
    /// so it must be dropped, the same silent no-op every other arm in
    /// `lift_reasoning_details` already applies when its own expected
    /// payload field is absent. Paired with the recognized-kind test
    /// above as the positive control.
    #[test]
    fn lift_skips_unrecognized_kind_detail() {
        // Arrange
        let details = vec![make_detail(
            Some(OPENAI_RESPONSES_FORMAT),
            ReasoningDetailKind::Other("future.kind".to_string()),
            json!({"text": "some future payload"}),
        )];

        // Act
        let mut out = Vec::new();
        lift(&details, AuthKind::ChatgptOauth, &mut out);

        // Assert
        assert!(
            out.is_empty(),
            "expected no Reasoning items from an unrecognized-kind detail"
        );
    }

    #[test]
    fn lift_skips_v1_detail_with_empty_encrypted_content() {
        // Arrange: a v1 detail with no encrypted_content (text only).
        // It cannot be validly replayed, so it must be dropped to avoid
        // a dangling reasoning id on the wire.
        let details = vec![make_detail(
            Some(OPENAI_RESPONSES_FORMAT),
            ReasoningDetailKind::Text,
            json!({"text": "the reasoning text"}),
        )];

        // Act
        let mut out = Vec::new();
        lift(&details, AuthKind::ChatgptOauth, &mut out);

        // Assert
        assert!(
            out.is_empty(),
            "expected no Reasoning items for a v1 detail with empty encrypted_content"
        );
    }

    #[test]
    fn skip_path_never_logs_the_reasoning_item_id() {
        // The empty-encrypted_content skip path drops a reasoning item
        // that carries an upstream id. That id is a reasoning-replay
        // artifact and must never reach a log line at any level -- capture
        // every emitted event and assert the id appears in neither the
        // message nor any field value.
        const SECRET_ID: &str = "rs_SECRET_ITEM_ID_DO_NOT_LOG";
        let details = vec![ReasoningDetail {
            kind: ReasoningDetailKind::Text,
            id: Some(SECRET_ID.to_string()),
            format: Some(OPENAI_RESPONSES_FORMAT.to_string()),
            index: None,
            payload: json!({"text": "the reasoning text"}),
        }];

        let events = routectl_testkit::capture_events(|| {
            let mut out = Vec::new();
            lift(&details, AuthKind::ChatgptOauth, &mut out);
            assert!(out.is_empty(), "empty-encrypted item must be skipped");
        });

        for ev in &events {
            assert!(
                !ev.message.contains(SECRET_ID),
                "reasoning item id leaked into a log message: {:?}",
                ev.message
            );
            for (name, value) in &ev.fields {
                assert!(
                    !value.contains(SECRET_ID),
                    "reasoning item id leaked into log field {name}={value}"
                );
            }
        }
    }

    #[test]
    fn lift_replays_v1_detail_with_non_empty_encrypted_content() {
        // Arrange: a v1 detail that carries both text and a signature.
        let details = vec![
            make_detail(
                Some(OPENAI_RESPONSES_FORMAT),
                ReasoningDetailKind::Text,
                json!({"text": "the reasoning text"}),
            ),
            make_detail(
                Some(OPENAI_RESPONSES_FORMAT),
                ReasoningDetailKind::Encrypted,
                json!({"encrypted_content": "SIG"}),
            ),
        ];

        // Act
        let mut out = Vec::new();
        lift(&details, AuthKind::ChatgptOauth, &mut out);

        // Assert: a single Reasoning item carrying the signature.
        assert_eq!(out.len(), 1, "expected one replayed Reasoning item");
        let ResponseInputItem::Reasoning {
            encrypted_content, ..
        } = &out[0]
        else {
            panic!("expected ResponseInputItem::Reasoning");
        };
        assert_eq!(encrypted_content, "SIG");
    }

    #[test]
    fn lift_mixed_formats_only_includes_v1() {
        // Arrange: mix of openai-responses-v1 and anthropic-claude-v1.
        // The v1 entries carry a signature so the v1 item is replayable.
        let details = vec![
            make_detail(
                Some(OPENAI_RESPONSES_FORMAT),
                ReasoningDetailKind::Text,
                json!({"text": "openai reasoning"}),
            ),
            make_detail(
                Some(OPENAI_RESPONSES_FORMAT),
                ReasoningDetailKind::Encrypted,
                json!({"encrypted_content": "SIG"}),
            ),
            make_detail(
                Some("anthropic-claude-v1"),
                ReasoningDetailKind::Text,
                json!({"text": "anthropic reasoning"}),
            ),
        ];

        // Act
        let mut out = Vec::new();
        lift(&details, AuthKind::ChatgptOauth, &mut out);

        // Assert: only the v1 item is included.
        assert_eq!(
            out.len(),
            1,
            "expected exactly one item (the openai-responses-v1 detail)"
        );
    }

    /// Split a `Debug`-rendered slice-of-String field value into its
    /// element strings so the sample's length and contents can be
    /// asserted without pinning the whole rendering byte-for-byte.
    fn debug_list_entries(rendered: &str) -> Vec<String> {
        let inner = rendered
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim();
        if inner.is_empty() {
            return Vec::new();
        }
        inner.split(", ").map(|e| e.trim().to_string()).collect()
    }

    /// Run the lift over `details` and return the aggregated
    /// foreign-format DEBUG record.
    fn format_skip_event(details: &[ReasoningDetail]) -> routectl_testkit::CapturedEvent {
        let events = routectl_testkit::capture_events(|| {
            let mut out = Vec::new();
            lift(details, AuthKind::ChatgptOauth, &mut out);
        });
        let matches: Vec<_> = events
            .iter()
            .filter(|e| {
                e.message.contains(
                    "openai-responses: skipped reasoning_details entries with a non-Responses-family format",
                )
            })
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "exactly one aggregated format record expected; got events: {events:?}"
        );
        matches[0].clone()
    }

    fn foreign_format_detail(format: Option<&str>) -> ReasoningDetail {
        make_detail(
            format,
            ReasoningDetailKind::Text,
            json!({"text": "some reasoning"}),
        )
    }

    /// More DISTINCT foreign formats than the log cap must leave the
    /// rendered sample at the cap with `formats_truncated` set, while
    /// `skipped` stays the exact total.
    #[test]
    fn lift_caps_distinct_skipped_formats_and_flags_truncation() {
        // Arrange: 12 details over 9 distinct foreign formats.
        let mut details: Vec<_> = (0..9)
            .map(|i| foreign_format_detail(Some(&format!("foreign-format-{i}"))))
            .collect();
        details.extend((0..3).map(|i| foreign_format_detail(Some(&format!("foreign-format-{i}")))));

        // Act
        let event = format_skip_event(&details);

        // Assert
        assert_eq!(event.field("skipped"), Some("12"));
        assert_eq!(
            event.field("formats_truncated"),
            Some("true"),
            "a rejected distinct format must flag the sample as truncated"
        );
        let entries = debug_list_entries(event.field("formats").expect("formats field present"));
        assert_eq!(entries.len(), MAX_LOGGED_DIAGNOSTIC_ITEMS);
    }

    /// The defect this guards: deriving the truncation flag from
    /// offered-vs-stored counts. Many details sharing one format store a
    /// single entry that represents them all, so nothing was dropped.
    #[test]
    fn lift_reports_no_truncation_when_one_skipped_format_repeats() {
        // Arrange
        let details: Vec<_> = (0..10)
            .map(|_| foreign_format_detail(Some("anthropic-claude-v1")))
            .collect();

        // Act
        let event = format_skip_event(&details);

        // Assert
        assert_eq!(event.field("skipped"), Some("10"));
        assert_eq!(
            event.field("formats_truncated"),
            Some("false"),
            "repeats of a stored format drop nothing, so the sample is whole"
        );
        let entries = debug_list_entries(event.field("formats").expect("formats field present"));
        assert_eq!(entries, vec!["\"anthropic-claude-v1\""]);
    }

    /// A caller-supplied tag reaches the record sanitized: no raw control
    /// character, length-capped, and tags differing only in control
    /// characters share one slot. An absent tag keeps its placeholder.
    #[test]
    fn lift_sanitizes_skipped_format_tags_and_keeps_the_absent_placeholder() {
        // Arrange
        let long_tag = "z".repeat(1000);
        let details = vec![
            foreign_format_detail(Some("evil\nformat\r\0tag")),
            foreign_format_detail(Some("evil\rformat\n\0tag")),
            foreign_format_detail(Some(&long_tag)),
            foreign_format_detail(None),
        ];

        // Act
        let event = format_skip_event(&details);

        // Assert
        let rendered = event.field("formats").expect("formats field present");
        for raw in ['\n', '\r', '\0'] {
            assert!(
                !rendered.contains(raw),
                "a raw control character reached the log field: {rendered:?}"
            );
        }
        assert!(
            !rendered.contains(&long_tag),
            "an oversized tag must be length-capped; got: {rendered}"
        );
        let entries = debug_list_entries(rendered);
        assert_eq!(
            entries.len(),
            3,
            "tags differing only in control chars must share one slot; got: {entries:?}"
        );
        assert!(
            entries.contains(&"\"<none>\"".to_string()),
            "an absent format must render as a placeholder; got: {entries:?}"
        );
    }

    // -------------------------------------------------------------------
    // Finding 6: translate_thinking_part gates signature on format.
    // -------------------------------------------------------------------

    #[test]
    fn anthropic_format_thinking_does_not_leak_signature_into_encrypted_content() {
        // Arrange: ContentPart::Thinking path passes format = None
        // (KnownContentPart::Thinking carries no format field).
        let thinking = "I reasoned carefully about this.";
        let signature = Some("anthropic_sig_MUST_NOT_APPEAR");

        // Act
        let item = translate_thinking_part(thinking, signature, None, AuthKind::ChatgptOauth);

        // Assert: the signature is not replayable on this lane, so no item
        // is produced at all -- there is nothing for it to leak into.
        assert!(
            item.is_none(),
            "an unreplayable signature must produce no reasoning item"
        );
    }

    #[test]
    fn openai_responses_format_forwards_signature_to_encrypted_content() {
        // Arrange: openai-responses-v1 path (came from reasoning_details).
        let thinking = "Some intermediate reasoning";
        let signature = Some("test-openai-sig-not-real");

        // Act
        let item = translate_thinking_part(
            thinking,
            signature,
            Some(OPENAI_RESPONSES_FORMAT),
            AuthKind::ChatgptOauth,
        );

        // Assert: the signature IS forwarded.
        let Some(ResponseInputItem::Reasoning {
            encrypted_content, ..
        }) = item
        else {
            panic!("expected ResponseInputItem::Reasoning");
        };
        assert_eq!(
            encrypted_content, "test-openai-sig-not-real",
            "openai-responses-v1 signature must be forwarded as encrypted_content"
        );
    }

    #[test]
    fn openai_responses_format_no_signature_emits_no_item() {
        // Arrange: openai-responses-v1 format, no signature available.
        let thinking = "Some reasoning";

        // Act
        let item = translate_thinking_part(
            thinking,
            None,
            Some(OPENAI_RESPONSES_FORMAT),
            AuthKind::ChatgptOauth,
        );

        // Assert: nothing to replay -> no item, rather than an item whose
        // upstream id would dangle.
        assert!(
            item.is_none(),
            "a signature-less thinking block must produce no reasoning item"
        );
    }

    // -------------------------------------------------------------------
    // Egress replay gate: family recognition + per-lane carry/strip.
    // -------------------------------------------------------------------

    fn signed_detail(format: &str) -> ReasoningDetail {
        make_detail(
            Some(format),
            ReasoningDetailKind::Encrypted,
            json!({"encrypted_content": "SIG"}),
        )
    }

    fn lifted_count(format: &str, lane: AuthKind) -> usize {
        let mut out = Vec::new();
        lift(&[signed_detail(format)], lane, &mut out);
        out.len()
    }

    #[test]
    fn lift_carries_a_detail_toward_a_lane_of_the_same_proven_family() {
        assert_eq!(
            lifted_count(CODEX_OAUTH, AuthKind::ChatgptOauth),
            1,
            "codex-lane detail must replay onto a codex lane"
        );
        assert_eq!(
            lifted_count(OPENAI_APIKEY, AuthKind::ApiKey),
            1,
            "api-key-lane detail must replay onto an api-key lane"
        );
        assert_eq!(
            lifted_count(CODEX_OAUTH, AuthKind::ApiKey),
            1,
            "the two first-party lanes share one validator family"
        );
        assert_eq!(
            lifted_count(BEDROCK_MANTLE, AuthKind::BedrockMantle),
            1,
            "mantle-lane detail must replay onto a mantle lane"
        );
    }

    #[test]
    fn lift_strips_a_detail_toward_a_lane_of_a_different_proven_family() {
        assert_eq!(
            lifted_count(CODEX_OAUTH, AuthKind::BedrockMantle),
            0,
            "codex-lane detail is proven-incompatible with a mantle lane"
        );
        assert_eq!(
            lifted_count(BEDROCK_MANTLE, AuthKind::ChatgptOauth),
            0,
            "mantle-lane detail is proven-incompatible with a codex lane"
        );
    }

    #[test]
    fn lift_carries_a_gray_zone_detail_optimistically() {
        // The compatibility tag names no lane, so no pair involving it is
        // proven either way. Carrying it once is how the pair gets
        // settled; the provider neither retries nor learns.
        assert_eq!(
            lifted_count(OPENAI_RESPONSES_V1, AuthKind::BedrockMantle),
            1,
            "a gray-zone detail must be carried once, not stripped"
        );
        assert_eq!(
            lifted_count(OPENAI_RESPONSES_V1, AuthKind::ChatgptOauth),
            1,
            "a gray-zone detail must be carried once, not stripped"
        );
    }

    fn thinking_signature(format: Option<&str>, lane: AuthKind) -> Option<String> {
        let item = translate_thinking_part("reasoned", Some("SIG"), format, lane)?;
        let ResponseInputItem::Reasoning {
            encrypted_content, ..
        } = item
        else {
            panic!("expected ResponseInputItem::Reasoning");
        };
        Some(encrypted_content)
    }

    #[test]
    fn thinking_part_forwards_the_signature_for_every_recognized_lane_tag() {
        assert_eq!(
            thinking_signature(Some(CODEX_OAUTH), AuthKind::ChatgptOauth).as_deref(),
            Some("SIG")
        );
        assert_eq!(
            thinking_signature(Some(OPENAI_APIKEY), AuthKind::ApiKey).as_deref(),
            Some("SIG")
        );
        assert_eq!(
            thinking_signature(Some(BEDROCK_MANTLE), AuthKind::BedrockMantle).as_deref(),
            Some("SIG")
        );
    }

    #[test]
    fn thinking_part_drops_the_signature_across_proven_families() {
        assert!(
            thinking_signature(Some(CODEX_OAUTH), AuthKind::BedrockMantle).is_none(),
            "a codex-lane signature must not reach a mantle lane"
        );
        assert!(
            thinking_signature(Some(BEDROCK_MANTLE), AuthKind::ChatgptOauth).is_none(),
            "a mantle-lane signature must not reach a codex lane"
        );
    }

    #[test]
    fn thinking_part_forwards_a_gray_zone_signature_optimistically() {
        assert_eq!(
            thinking_signature(Some(OPENAI_RESPONSES_V1), AuthKind::BedrockMantle).as_deref(),
            Some("SIG")
        );
    }
}

#[cfg(test)]
mod tool_calls_field_tests {
    use serde_json::json;

    use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent, Role};

    use super::super::AuthKind;
    use super::super::types::ResponseInputItem;
    use super::build_input;

    fn user_text(text: &str) -> Message {
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text(text.into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// An assistant turn whose tool call rides ONLY on the OpenAI-shape
    /// `tool_calls` field (content null/empty, no ToolUse content part)
    /// must emit a `function_call` input item carrying the call_id, name,
    /// and forwarded arguments string -- so the following
    /// `function_call_output` is not dangling.
    #[test]
    fn assistant_openai_tool_calls_field_emits_function_call_item() {
        // Arrange
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Null,
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": "{\"city\":\"SF\"}"},
                })]),
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Text("sunny".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("call_1".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert: a function_call item carries the call data.
        let fc_idx = out
            .iter()
            .position(|i| {
                matches!(
                    i,
                    ResponseInputItem::FunctionCall { call_id, name, arguments, .. }
                        if call_id == "call_1"
                            && name == "get_weather"
                            && arguments == "{\"city\":\"SF\"}"
                )
            })
            .expect("tool_calls field must produce a matching function_call item");

        // The function_call_output references the same id and follows
        // the function_call (not orphaned).
        let fco_idx = out
            .iter()
            .position(|i| {
                matches!(i, ResponseInputItem::FunctionCallOutput { call_id, .. } if call_id == "call_1")
            })
            .expect("function_call_output must be present");
        assert!(
            fc_idx < fco_idx,
            "function_call must precede its function_call_output"
        );
    }

    /// A tool call with a missing id is synthesized to a non-empty
    /// call_id so the Responses upstream does not reject an empty id.
    #[test]
    fn assistant_tool_call_missing_id_is_synthesized_on_responses() {
        // Arrange
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Null,
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "function": {"name": "f", "arguments": "{}"},
                })]),
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert
        let call_id = out
            .iter()
            .find_map(|i| match i {
                ResponseInputItem::FunctionCall { call_id, .. } => Some(call_id),
                _ => None,
            })
            .expect("missing-id tool call must still produce a function_call item");
        assert!(
            !call_id.is_empty(),
            "missing id must be synthesized non-empty, got empty"
        );
    }

    /// When the assistant turn ALREADY carries a ToolUse content part,
    /// setting `tool_calls` as well must NOT double-emit the function_call
    /// item (the content-part walk already emitted it).
    #[test]
    fn assistant_tool_use_content_part_not_doubled_by_tool_calls_field() {
        // Arrange
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![ContentPart::Known(
                    KnownContentPart::ToolUse {
                        id: "call_1".into(),
                        name: "get_weather".into(),
                        input: json!({"city": "SF"}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    },
                )]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": "{\"city\":\"SF\"}"},
                })]),
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert: exactly one function_call item, not two.
        let count = out
            .iter()
            .filter(|i| matches!(i, ResponseInputItem::FunctionCall { .. }))
            .count();
        assert_eq!(
            count, 1,
            "function_call must not be doubled when both content part and tool_calls are set"
        );
    }

    /// An id that REQUIRES escaping must reach the wire as the SAME value
    /// on the `function_call` and on the `function_call_output` that
    /// answers it. The Responses API correlates output to call by
    /// `call_id`, so a sanitized call plus a raw output silently loses the
    /// tool result: the model answers without ever seeing it.
    ///
    /// This variant exercises the canonical `Role::Tool` output path.
    #[test]
    fn escaping_id_correlates_call_and_output_via_tool_role_message() {
        // Arrange
        let raw = "call.foo:1";
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Null,
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": raw,
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": "{}"},
                })]),
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Text("sunny".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some(raw.into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert
        assert_eq!(
            emitted_call_id(&out),
            emitted_output_call_id(&out),
            "function_call and function_call_output must carry the same call_id"
        );
    }

    /// Same correlation invariant on the Anthropic-shape lane: the tool
    /// result arrives as a `ToolResult` content part on a USER turn and is
    /// lifted by `extract_tool_results`, while the call arrives as a
    /// `ToolUse` content part on the assistant turn.
    #[test]
    fn escaping_id_correlates_call_and_output_via_tool_result_part() {
        // Arrange
        let raw = "call.foo:1";
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![ContentPart::Known(
                    KnownContentPart::ToolUse {
                        id: raw.into(),
                        name: "get_weather".into(),
                        input: json!({}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    },
                )]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Parts(vec![ContentPart::Known(
                    KnownContentPart::ToolResult {
                        tool_use_id: raw.into(),
                        content: json!("sunny"),
                        is_error: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    },
                )]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert
        assert_eq!(
            emitted_call_id(&out),
            emitted_output_call_id(&out),
            "function_call and function_call_output must carry the same call_id"
        );
    }

    /// The two ingress shapes for one logical call must land on the same
    /// wire id: an `id` arriving as a `ToolUse` content part and the same
    /// `id` arriving on the OpenAI-shape `tool_calls` field.
    #[test]
    fn escaping_id_agrees_across_both_call_emit_shapes() {
        // Arrange
        let raw = "call.foo:1";
        let via_part = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![ContentPart::Known(
                    KnownContentPart::ToolUse {
                        id: raw.into(),
                        name: "f".into(),
                        input: json!({}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    },
                )]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ];
        let via_field = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Null,
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": raw,
                    "type": "function",
                    "function": {"name": "f", "arguments": "{}"},
                })]),
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let part_out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &via_part,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();
        let field_out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &via_field,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert
        assert_eq!(
            emitted_call_id(&part_out),
            emitted_call_id(&field_out),
            "one logical id must reach the wire identically from either ingress shape"
        );
    }

    /// A wire-safe id is untouched by the correlation fix -- the common
    /// case must not be mangled.
    #[test]
    fn wire_safe_id_passes_through_unchanged_on_both_sides() {
        // Arrange
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Null,
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": "call_abc-1",
                    "type": "function",
                    "function": {"name": "f", "arguments": "{}"},
                })]),
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("call_abc-1".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert
        assert_eq!(emitted_call_id(&out), "call_abc-1");
        assert_eq!(emitted_output_call_id(&out), "call_abc-1");
    }

    fn emitted_call_id(items: &[ResponseInputItem]) -> &str {
        items
            .iter()
            .find_map(|i| match i {
                ResponseInputItem::FunctionCall { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .expect("a function_call item must be emitted")
    }

    fn emitted_output_call_id(items: &[ResponseInputItem]) -> &str {
        items
            .iter()
            .find_map(|i| match i {
                ResponseInputItem::FunctionCallOutput { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .expect("a function_call_output item must be emitted")
    }

    /// A single-turn assistant text message with no tool_calls produces a
    /// single assistant Message item and no function_call items.
    #[test]
    fn assistant_plain_text_turn_unchanged_without_tool_calls() {
        // Arrange
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Text("just text".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .unwrap();

        // Assert: no function_call items; the assistant Message survives.
        assert!(
            out.iter()
                .all(|i| !matches!(i, ResponseInputItem::FunctionCall { .. })),
            "no function_call items expected on a plain text turn"
        );
        let assistant_msg = out
            .iter()
            .find(|i| matches!(i, ResponseInputItem::Message { role, .. } if role == "assistant"));
        assert!(assistant_msg.is_some(), "assistant Message must survive");
    }
}

#[cfg(test)]
mod role_other_field_tests {
    use routectl_core::{Message, MessageContent, Role};

    use super::super::AuthKind;
    use super::super::types::ResponseInputItem;
    use super::build_input;

    fn user_text(text: &str) -> Message {
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text(text.into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn other_text(tag: &str, text: &str) -> Message {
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

    /// The FIDELITY-faithful move for Responses (unlike the other three
    /// egresses): the wire role field is a plain string, so an
    /// unrecognized role forwards VERBATIM rather than collapsing to
    /// "user" -- plus exactly one DEBUG naming the tag.
    #[test]
    fn unrecognized_role_forwards_verbatim_with_debug() {
        // Arrange
        let messages = vec![other_text("narrator", "hello there")];

        // Act
        let mut out = Vec::new();
        let events = routectl_testkit::capture_events(|| {
            out = build_input(
                "test",
                AuthKind::ChatgptOauth,
                routectl_core::RequestProvenance::Library,
                &messages,
                None,
                &mut super::super::extras::PromptCacheWithheldTally::default(),
            )
            .unwrap();
        });

        // Assert
        assert_eq!(out.len(), 1, "the turn must survive translation");
        assert!(
            matches!(&out[0], ResponseInputItem::Message { role, .. } if role == "narrator"),
            "must forward the original tag verbatim, got: {:?}",
            out[0]
        );
        let debug_events: Vec<_> = events
            .iter()
            .filter(|e| e.level == tracing::Level::DEBUG && e.field("role") == Some("narrator"))
            .collect();
        assert_eq!(
            debug_events.len(),
            1,
            "exactly one DEBUG must name the unrecognized role tag, got: {events:?}"
        );
    }

    /// Sibling positive control: a recognized `Role::User` turn takes the
    /// ordinary path and emits no such DEBUG, proving the assertion above
    /// actually exercises the `Role::Other` arm rather than firing
    /// regardless of role.
    #[test]
    fn known_user_role_emits_no_unrecognized_role_debug() {
        // Arrange
        let messages = vec![user_text("hello there")];

        // Act
        let mut out = Vec::new();
        let events = routectl_testkit::capture_events(|| {
            out = build_input(
                "test",
                AuthKind::ChatgptOauth,
                routectl_core::RequestProvenance::Library,
                &messages,
                None,
                &mut super::super::extras::PromptCacheWithheldTally::default(),
            )
            .unwrap();
        });

        // Assert
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], ResponseInputItem::Message { role, .. } if role == "user"));
        assert!(
            !events
                .iter()
                .any(|e| e.message.contains("unrecognized message role")),
            "a recognized role must not trip the unrecognized-role fallback, got: {events:?}"
        );
    }
}

/// Both ingress shapes for a tool output treat an absent or empty
/// correlating id the same way: the output forwards with an empty
/// `call_id`, never dropped and never refused.
#[cfg(test)]
mod empty_tool_id_policy_tests {
    use serde_json::json;

    use routectl_core::{ContentPart, KnownContentPart, Message, MessageContent, Role};

    use super::super::AuthKind;
    use super::super::types::ResponseInputItem;
    use super::build_input;

    fn user_text(text: &str) -> Message {
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text(text.into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// A `Role::Tool` message carrying `tool_call_id`, which may be
    /// absent (`None`) or present-but-empty.
    fn tool_role_message(tool_call_id: Option<&str>) -> Message {
        Message {
            refusal: None,
            role: Role::Tool,
            content: MessageContent::Text("sunny".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: tool_call_id.map(str::to_string),
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// A user turn whose content is a single Anthropic-shape
    /// `ToolResult` part. The canonical `tool_use_id` is a plain
    /// `String`, so an absent id is only representable as an empty one.
    fn tool_result_turn(tool_use_id: &str) -> Message {
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![ContentPart::Known(
                KnownContentPart::ToolResult {
                    tool_use_id: tool_use_id.into(),
                    content: json!("sunny"),
                    is_error: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                },
            )]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    fn output_call_ids(out: &[ResponseInputItem]) -> Vec<&str> {
        out.iter()
            .filter_map(|i| match i {
                ResponseInputItem::FunctionCallOutput { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn absent_or_empty_tool_call_id_on_tool_role_message_forwards_an_empty_call_id() {
        for (name, tool_call_id) in [("empty", Some("")), ("absent", None)] {
            // Arrange
            let messages = vec![user_text("hi"), tool_role_message(tool_call_id)];

            // Act
            let out = build_input(
                "test",
                AuthKind::ChatgptOauth,
                routectl_core::RequestProvenance::Library,
                &messages,
                None,
                &mut super::super::extras::PromptCacheWithheldTally::default(),
            )
            .unwrap_or_else(|e| panic!("{name}: the output must forward, got {e}"));

            // Assert
            assert_eq!(output_call_ids(&out), vec![""], "{name}");
        }
    }

    #[test]
    fn empty_tool_use_id_on_tool_result_part_forwards_an_empty_call_id() {
        // Arrange
        let messages = vec![user_text("hi"), tool_result_turn("")];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .expect("the output must forward");

        // Assert
        assert_eq!(output_call_ids(&out), vec![""]);
    }

    /// A call missing its id on the `tool_calls` field gets a synthesized
    /// `call_<index>` id, while its empty-id result forwards as `""`: the
    /// two do not match on the wire. The egress repairs neither side; the
    /// pairing check names the transcript defective, so the router lays an
    /// upstream rejection of it to the transcript rather than to the lane.
    #[test]
    fn an_empty_id_result_beside_a_synthesized_call_id_is_a_pairing_defect_forwarded_unrepaired() {
        // Arrange
        let messages = vec![
            user_text("hi"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Null,
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "function": {"name": "f", "arguments": "{}"},
                })]),
                extras: serde_json::Map::new(),
            },
            tool_role_message(Some("")),
        ];
        assert_eq!(
            routectl_core::validate_tool_pairing(&messages).map_err(|e| e.defect()),
            Err(routectl_core::ToolPairingDefect::EmptyResultId),
            "premise: the pairing check flags the transcript"
        );

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .expect("the transcript must forward");

        // Assert
        let call_ids: Vec<&str> = out
            .iter()
            .filter_map(|i| match i {
                ResponseInputItem::FunctionCall { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(call_ids, vec!["call_0"]);
        assert_eq!(output_call_ids(&out), vec![""]);
    }

    #[test]
    fn non_empty_tool_call_id_on_tool_role_message_emits_the_output() {
        // Arrange
        let messages = vec![user_text("hi"), tool_role_message(Some("call_1"))];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .expect("a valid tool_call_id must translate");

        // Assert
        assert_eq!(output_call_ids(&out), vec!["call_1"]);
    }

    #[test]
    fn non_empty_tool_use_id_on_tool_result_part_emits_the_output() {
        // Arrange
        let messages = vec![user_text("hi"), tool_result_turn("call_1")];

        // Act
        let out = build_input(
            "test",
            AuthKind::ChatgptOauth,
            routectl_core::RequestProvenance::Library,
            &messages,
            None,
            &mut super::super::extras::PromptCacheWithheldTally::default(),
        )
        .expect("a valid tool_use_id must translate");

        // Assert
        assert_eq!(output_call_ids(&out), vec!["call_1"]);
    }
}

/// `ContentPart::Other.type_tag` is the verbatim wire `type` string with no
/// charset validation on the ingress path, and both drop-warn arms render it
/// into a `part_type` tracing field. A raw `\n` there would forge a whole log
/// line; a raw ANSI CSI sequence would let a caller scroll an operator's
/// terminal. Both arms must therefore emit only printable ASCII.
#[cfg(test)]
mod part_type_log_injection_tests {
    use routectl_core::{ContentPart, Message, MessageContent, Role};

    use super::super::AuthKind;
    use super::build_input;

    /// A `type_tag` carrying every injection primitive at once: a newline
    /// (forges a log line), a carriage return (rewrites the current one), and
    /// an ANSI CSI erase-display sequence (scrolls prior output away).
    const HOSTILE_TYPE_TAG: &str = "video_url\nforged=1\r\x1b[2Jgone";

    fn hostile_part() -> ContentPart {
        ContentPart::Other {
            type_tag: HOSTILE_TYPE_TAG.into(),
            cache_control: None,
            extras: serde_json::Map::new(),
        }
    }

    fn msg_with_hostile_part(role: Role) -> Message {
        Message {
            refusal: None,
            role,
            content: MessageContent::Parts(vec![hostile_part()]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// Every `part_type` field emitted while normalizing `role`'s hostile
    /// part, as rendered by the subscriber.
    fn rendered_part_types(role: Role) -> Vec<String> {
        let messages = vec![msg_with_hostile_part(role)];
        let events = routectl_testkit::capture_events(|| {
            build_input(
                "test",
                AuthKind::ChatgptOauth,
                routectl_core::RequestProvenance::Library,
                &messages,
                None,
                &mut super::super::extras::PromptCacheWithheldTally::default(),
            )
            .expect("a forward-compat part warn-drops rather than failing");
        });
        events
            .iter()
            .filter_map(|e| e.field("part_type"))
            .map(str::to_string)
            .collect()
    }

    fn assert_no_raw_control_chars(rendered: &[String], role: &str) {
        assert!(
            !rendered.is_empty(),
            "the {role} forward-compat arm must emit a part_type field"
        );
        for value in rendered {
            assert!(
                !value.chars().any(|c| c.is_control()),
                "{role} part_type must carry no raw control char; got {value:?}"
            );
            for forbidden in ['\n', '\r', '\u{1b}'] {
                assert!(
                    !value.contains(forbidden),
                    "{role} part_type must not carry {forbidden:?}; got {value:?}"
                );
            }
            assert!(
                value.starts_with("video_url"),
                "{role} part_type must keep its printable prefix; got {value:?}"
            );
        }
    }

    #[test]
    fn user_forward_compat_part_type_is_control_char_free_in_logs() {
        // Arrange + Act
        let rendered = rendered_part_types(Role::User);

        // Assert
        assert_no_raw_control_chars(&rendered, "user");
    }

    #[test]
    fn assistant_forward_compat_part_type_is_control_char_free_in_logs() {
        // Arrange + Act
        let rendered = rendered_part_types(Role::Assistant);

        // Assert
        assert_no_raw_control_chars(&rendered, "assistant");
    }
}
