//! Claude thinking as a Responses `reasoning` item, and back.
//!
//! A reply from an Anthropic-format lane carries its thinking as
//! `anthropic-claude-v1` details: a signed `Text` detail per thinking block
//! and an `Encrypted` detail per `redacted_thinking` block. The Responses
//! wire has no thinking block, so a signed thinking block renders as a
//! `reasoning` item whose summary is the thinking text and whose
//! `encrypted_content` is the signature inside a self-describing
//! [`reasoning_envelope`] naming the Anthropic scheme. The client echoes the
//! item back next turn, and [`restore`] turns it into the original thinking
//! detail, so an Anthropic lane replays the block with its signature and the
//! Responses egress drops it as foreign-format instead of forwarding it as
//! its own reasoning.
//!
//! Replay of one reply's Claude reasoning is all or nothing. The envelope
//! names a scheme, not a block kind, so a `redacted_thinking` blob cannot
//! round-trip; a reply carrying one renders none of its Claude items, so the
//! next turn replays either every block of the reply or none of them, never a
//! thinking block without its redacted sibling. A thinking block with no
//! signature is not rendered either: nothing could replay it, and its item
//! would come back indistinguishable from native Responses reasoning.

use serde_json::{Map, Value, json};

use routectl_core::{ChatRequest, ReasoningDetail, ReasoningDetailKind, reasoning_envelope};
use routectl_providers::translation_drop_metrics::record_translation_drop;

/// The format tag of reasoning produced by an Anthropic-format lane, and the
/// scheme its envelope names.
const ANTHROPIC_FORMAT: &str = "anthropic-claude-v1";

/// Drop class for Claude thinking left out of a request because it stood
/// after a web search of its turn.
const THINKING_AFTER_SEARCH: &str = "thinking_after_search_unsupported";

const LANE: &str = routectl_core::provider_kind::trace::OPENAI_RESPONSES;

/// Input item kinds that hold the output of a tool the client ran.
const TOOL_OUTPUT_ITEMS: &[&str] = &[
    "function_call_output",
    "custom_tool_call_output",
    "tool_search_output",
    "local_shell_call_output",
    "shell_call_output",
    "apply_patch_call_output",
    "computer_call_output",
];

/// Finds the Claude thinking in a client's `input[]` that stands after a web
/// search of its turn. Claude checks a thinking block against what stood
/// before it, and no Claude request carries the search, so such a block is
/// not sent back.
///
/// A turn is what stands between two items of the client's side: a message
/// that is not the assistant's, or a tool's output. Every other kind, an
/// unknown one included, leaves the turn open.
#[derive(Debug, Default)]
pub(super) struct TurnSearch {
    searched: bool,
}

impl TurnSearch {
    /// Take the next item, and say whether it is thinking to leave out.
    pub(super) fn leaves_out(&mut self, item: &Value) -> bool {
        let member = |key: &str| item.get(key).and_then(Value::as_str);
        let role = member("role");
        match member("type").unwrap_or("") {
            "web_search_call" => self.searched = true,
            "reasoning" => return self.searched && restore(item, None).is_some(),
            "message" if role != Some("assistant") => self.searched = false,
            "" if role.is_some_and(|role| role != "assistant") => self.searched = false,
            kind if TOOL_OUTPUT_ITEMS.contains(&kind) => self.searched = false,
            _ => {}
        }
        false
    }
}

/// Count a request that lost thinking [`TurnSearch`] left out. Called once
/// per request.
pub(super) fn count_thinking_after_search() {
    tracing::debug!(
        event = "claude_thinking_after_search_left_out",
        "openai-responses ingress: Claude thinking after a web search left out of the request"
    );
    record_translation_drop(LANE, THINKING_AFTER_SEARCH);
}

/// Note that loss on the request's observation slot, so the usage row counts
/// it. The parse ran before the slot existed.
pub(super) fn note_thinking_after_search(req: &ChatRequest) {
    let internal = &req.routectl_internal;
    if internal.responses_thinking_left_out
        && let Some(observation) = internal.observation.as_ref()
    {
        observation.note_translation_drop(LANE, THINKING_AFTER_SEARCH);
    }
}

/// Whether `d` came from an Anthropic-format lane.
pub(super) fn is_claude(d: &ReasoningDetail) -> bool {
    d.format.as_deref() == Some(ANTHROPIC_FORMAT)
}

/// Whether `d` is a Claude `redacted_thinking` block.
pub(super) fn is_claude_redacted(d: &ReasoningDetail) -> bool {
    is_claude(d) && matches!(d.kind, ReasoningDetailKind::Encrypted)
}

/// Whether the Claude items of a reply whose details are `details` render:
/// false when the reply carries a redacted thinking block.
pub(super) fn renders(details: &[ReasoningDetail]) -> bool {
    !details.iter().any(is_claude_redacted)
}

/// The `reasoning` item a Claude thinking detail renders as, or `None` for
/// anything else: a redacted block, or a thinking block with no signature.
pub(super) fn item(d: &ReasoningDetail) -> Option<Value> {
    if !is_claude(d) || !matches!(d.kind, ReasoningDetailKind::Text) {
        return None;
    }
    let signature = d
        .payload
        .get("signature")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let text = d.payload.get("text").and_then(Value::as_str).unwrap_or("");
    let summary: Vec<Value> = if text.is_empty() {
        Vec::new()
    } else {
        vec![json!({"type": "summary_text", "text": text})]
    };
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String("reasoning".into()));
    if let Some(id) = &d.id {
        obj.insert("id".into(), Value::String(id.clone()));
    }
    obj.insert("summary".into(), Value::Array(summary));
    obj.insert(
        "encrypted_content".into(),
        Value::String(reasoning_envelope::wrap(ANTHROPIC_FORMAT, None, signature)),
    );
    Some(Value::Object(obj))
}

/// The thinking text of a rendered Claude item: its one summary part's.
pub(super) fn item_text(item: &Value) -> &str {
    item.pointer("/summary/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// The Claude thinking detail an echoed `reasoning` input item stands for,
/// or `None` when its `encrypted_content` is not an envelope naming the
/// Anthropic scheme.
///
/// The envelope is client-supplied, so the restored detail claims no more
/// than a client could already claim by sending an `anthropic-claude-v1`
/// detail on another ingress: the Anthropic upstream verifies the
/// signature, and every other egress treats the detail as foreign.
pub(super) fn restore(item: &Value, id: Option<String>) -> Option<ReasoningDetail> {
    let envelope = item.get("encrypted_content").and_then(Value::as_str)?;
    let (scheme, _, signature) = reasoning_envelope::unwrap(envelope)?;
    if scheme != ANTHROPIC_FORMAT {
        return None;
    }
    let text: String = item
        .get("summary")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect();
    Some(ReasoningDetail {
        kind: ReasoningDetailKind::Text,
        id,
        format: Some(ANTHROPIC_FORMAT.to_string()),
        index: None,
        payload: json!({"text": text, "signature": signature}),
    })
}

/// Note a reply whose Claude reasoning renders no item because it carries a
/// redacted thinking block. Called once per reply.
pub(super) fn note_withheld() {
    tracing::debug!(
        event = "claude_reasoning_withheld",
        "openai-responses ingress: reply carries redacted thinking; \
         none of its Claude thinking renders as a reasoning item"
    );
}

/// Note a redacted thinking block that arrived after the stream already
/// sent Claude reasoning items: they cannot be withdrawn, so the next turn
/// replays them without it.
pub(super) fn note_redacted_after_streamed() {
    tracing::debug!(
        event = "claude_redacted_after_streamed_reasoning",
        "openai-responses ingress: redacted thinking arrived after Claude \
         reasoning items were streamed; their replay will lack it"
    );
}

/// A stream's Claude reasoning items not yet sent, and what the stream has
/// done with the reply's Claude reasoning so far.
///
/// Items are held until the reply's first text, its first Responses-family
/// reasoning, or its end, so a redacted block arriving before any of those
/// can still withhold every Claude item of the reply.
#[derive(Debug, Default)]
pub(super) struct ClaudeStreamHold {
    /// Rendered items waiting for the current base item to close, in arrival order.
    pub(super) held: Vec<Value>,
    /// Rendered items already streamed, paired with their output indices.
    pub(super) streamed_items: Vec<(u64, Value)>,
    /// The initial hold was released: an item may stream when no base item is open.
    pub(super) released: bool,
    /// A redacted block arrived before any item streamed: no Claude item of
    /// this reply streams.
    pub(super) withheld: bool,
    /// At least one Claude item was streamed.
    pub(super) streamed: bool,
    /// A redacted block arrived after an item streamed, and was noted.
    pub(super) late_redacted: bool,
}

#[cfg(test)]
#[path = "claude_reasoning_tests.rs"]
mod tests;
