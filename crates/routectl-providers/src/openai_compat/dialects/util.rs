//! Helpers shared between dialect impls. Everything here is
//! `pub(super)` -- only siblings in `dialects/` should reach in.
//!
//! These helpers all mutate their inputs in place to fit the trait's
//! `&mut`-by-reference shape; a return is reserved for genuine errors.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use routectl_core::wire_check::{EditKind, EditSite, WireTap};
use routectl_core::{
    ChatReasoningKey, ChatRequest, Error, Message, MessageContent, ReasoningDetail,
    RequestProvenance, Result,
};

use super::{HistoryReplay, StreamedReasoning, unshown_plain};

use crate::openai_compat::dialect::reads_typed_reasoning_only;
use crate::openai_compat::util::{build_reasoning_detail, reasoning_detail_with_id};

/// Whether reasoning is "on for wire purposes" -- the single predicate that
/// gates BOTH the vLLM `chat_template_kwargs.enable_thinking` flag and the
/// `reasoning_effort` emission, so the two can never disagree.
///
/// Contract (exact), in precedence order:
///   `enabled == Some(false)`                                        -> false
///   `effort == Some("none")`                                        -> false
///   `enabled == Some(true) || effort.is_some() || max_tokens`       -> true
///   otherwise (no reasoning config, or a config with no signal)      -> false
///
/// A present `effort`/`max_tokens` with `enabled` unset is a reasoning signal
/// (this is what the OpenAI ingress produces when promoting a top-level
/// `reasoning_effort`); explicit `Some(false)` always wins.
///
/// Both disable intents are checked BEFORE any enable signal. An `effort` of
/// "none" is a reasoning-OFF request, so it outranks a contradictory
/// `enabled: true` or a stray budget: were it not to, `enable_thinking` would
/// go on the wire as `true` while `wire_effort` omits `reasoning_effort` -- the
/// caller billed for thinking it explicitly declined.
///
/// Shared by the DeepSeek and vLLM dialects; hoisted here so they cannot drift.
pub(super) fn reasoning_enabled_for_wire(req: &ChatRequest) -> bool {
    let Some(r) = req.reasoning.as_ref() else {
        return false;
    };
    if r.is_off() {
        return false;
    }
    r.enabled == Some(true) || r.effort.is_some() || r.max_tokens.is_some()
}

/// Insert `reasoning_effort` into the outgoing body iff `effort` is a level.
/// `None` writes nothing: the client named no effort, or it turned reasoning
/// off on a dialect that says so in another way. The OpenAI dialect passes
/// "none" for that client instead.
///
/// Shared by the OpenAI, DeepSeek and vLLM dialects.
///
/// Declares the insert as an Add.
pub(super) fn insert_reasoning_effort(
    obj: &mut serde_json::Map<String, Value>,
    effort: Option<&str>,
    tap: Option<&WireTap>,
) {
    let Some(effort) = effort else {
        return;
    };
    if let Some(tap) = tap {
        crate::wire_declare::declare(
            tap,
            EditSite::EffortInjection,
            "/reasoning_effort",
            EditKind::Add,
        );
    }
    obj.insert("reasoning_effort".into(), Value::String(effort.to_string()));
}

/// Derive a `reasoning_effort` string from the canonical reasoning config.
/// Returns `Some(effort)` when the request carries a reasoning signal;
/// returns `None` when reasoning is absent or explicitly disabled.
///
/// Precedence: explicit `effort` > derived from `max_tokens` > None.
///
/// Shared by the DeepSeek and vLLM dialects (identical derivation). Gated by
/// [`reasoning_enabled_for_wire`] so the effort emission and vLLM's
/// `enable_thinking` flag are driven by one predicate.
pub(super) fn derive_reasoning_effort(req: &ChatRequest) -> Option<String> {
    // Disabled (or signal-less) reasoning must not leak an effort onto the
    // wire, even when the model's output_config set a default effort level.
    if !reasoning_enabled_for_wire(req) {
        return None;
    }
    let r = req.reasoning.as_ref()?;
    // Explicit effort wins over everything; passthrough verbatim.
    if let Some(effort) = r.effort.as_deref() {
        return Some(effort.to_string());
    }
    // Derive from max_tokens when effort is absent. These dialects take
    // only two levels, so the shared budget table collapses onto them.
    if let Some(budget) = r.max_tokens {
        let effort = match crate::effort::level_from_budget(budget) {
            "high" | "xhigh" | "max" => "high",
            _ => "medium",
        };
        return Some(effort.to_string());
    }
    None
}

/// Move `msg.reasoning` (a plain string) into a typed `reasoning_details`
/// block tagged with `format_tag`, after the host's own. A client that reads
/// typed reasoning alone is not given the text those already show it.
///
/// `msg.reasoning` is left empty after the lift: the typed array is the
/// canonical representation. The response preprocessor coalesces an
/// upstream's `reasoning_content` into it before this runs.
pub(super) fn lift_unshown_reasoning(
    msg: &mut Message,
    format_tag: &str,
    client: RequestProvenance,
) {
    let Some(plain) = msg.reasoning.take() else {
        return;
    };
    let count = msg.reasoning_details.len() as u32;
    let (text, index) = if reads_typed_reasoning_only(client) {
        let last = msg.reasoning_details.iter().filter_map(|d| d.index).max();
        let after_host = last.map_or(count, |i| i.saturating_add(1));
        let unshown = unshown_plain(&plain, &msg.reasoning_details, client);
        (unshown, after_host)
    } else {
        (&*plain, count)
    };
    if !text.is_empty() {
        let detail = build_reasoning_detail(text, format_tag, index);
        msg.reasoning_details.push(detail);
    }
}

/// Strip `<think>...</think>` blocks from `msg.content`, lifting their
/// contents into a typed `reasoning_details` entry tagged `format_tag`.
/// No-op when content has no think tags or is non-text.
pub(super) fn lift_think_tags(_id: &str, msg: &mut Message, format_tag: &str) -> Result<()> {
    let content = match &msg.content {
        MessageContent::Text(t) => t.clone(),
        // Parts/Null: not expected from reasoning-model endpoints.
        MessageContent::Parts(_) | MessageContent::Null => return Ok(()),
    };

    let re = think_tag_regex();
    let mut reasoning_text = String::new();
    let stripped = re.replace_all(&content, |caps: &regex::Captures| {
        reasoning_text.push_str(caps.get(1).map_or("", |m| m.as_str()));
        ""
    });

    if reasoning_text.is_empty() {
        return Ok(());
    }

    let detail = build_reasoning_detail(
        &reasoning_text,
        format_tag,
        msg.reasoning_details.len() as u32,
    );
    msg.reasoning_details.push(detail);
    msg.content = MessageContent::Text(stripped.trim_start().to_string());
    Ok(())
}

fn think_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // DOTALL via `(?s)` so `.` matches newlines inside think blocks.
        Regex::new(r"(?s)<think>(.*?)</think>").expect("static regex is valid")
    })
}

/// Wrap `delta.reasoning` (a coalesced string) of every choice into a typed
/// `reasoning_details` entry, and leave `delta.reasoning` for the clients that
/// read it. [`StreamedReasoning`] says which id and index an entry gets, and
/// what of the text the client was already shown.
pub(super) fn lift_reasoning_runs(
    id: &str,
    val: &mut Value,
    format_tag: &str,
    reasoning: &mut StreamedReasoning,
) -> Result<()> {
    for (choice, delta) in choice_deltas(val) {
        reasoning.dedupe_details(choice, delta, format_tag);
        let text = plain_reasoning(delta).unwrap_or("");
        if let Some((text, run_id, index)) = reasoning.lift(choice, text) {
            let detail = reasoning_detail_with_id(run_id, &text, format_tag, index);
            push_detail(id, delta, detail)?;
        }
        if carries_answer(delta) {
            reasoning.end_run(choice);
        }
        if ["content", "refusal"]
            .iter()
            .any(|key| delta.get(*key).is_some_and(holds_something))
        {
            reasoning.note_answer_text(choice);
        }
    }
    Ok(())
}

/// The index and delta of each choice of a chunk. None for a usage-only
/// frame (`stream_options.include_usage`), which carries no `choices` key and
/// passes through untouched.
fn choice_deltas(
    val: &mut Value,
) -> impl Iterator<Item = (u32, &mut serde_json::Map<String, Value>)> {
    let choices = val.get_mut("choices").and_then(Value::as_array_mut);
    choices.into_iter().flatten().filter_map(|choice| {
        let index = choice.get("index").and_then(Value::as_u64).unwrap_or(0);
        let delta = choice.get_mut("delta")?.as_object_mut()?;
        Some((u32::try_from(index).unwrap_or(u32::MAX), delta))
    })
}

/// The non-empty text of `delta.reasoning`.
fn plain_reasoning(delta: &serde_json::Map<String, Value>) -> Option<&str> {
    let text = delta.get("reasoning").and_then(Value::as_str)?;
    (!text.is_empty()).then_some(text)
}

/// Whether `delta` holds a part of the answer: text, refusal text or a call.
fn carries_answer(delta: &serde_json::Map<String, Value>) -> bool {
    ["content", "refusal", "tool_calls"]
        .iter()
        .any(|key| delta.get(*key).is_some_and(holds_something))
}

/// Append `detail` to the delta's `reasoning_details`, where `null` counts as
/// none. A value of any other type stays as sent, for the typed read to
/// refuse.
fn push_detail(
    id: &str,
    delta: &mut serde_json::Map<String, Value>,
    detail: ReasoningDetail,
) -> Result<()> {
    let detail = serde_json::to_value(detail)
        .map_err(|e| Error::streaming(format!("provider `{id}`: detail serialize: {e}")))?;
    let details = delta.entry("reasoning_details").or_insert(Value::Null);
    if details.is_null() {
        *details = Value::Array(Vec::new());
    }
    if let Some(details) = details.as_array_mut() {
        details.push(detail);
    }
    Ok(())
}

/// Strip `reasoning_content`, `reasoning_details`, and `reasoning` from
/// every message in the outgoing request body. DeepSeek 400s when an
/// echoed assistant message carries any of these.
///
/// Visibility: `pub(in crate::openai_compat)` so the egress runtime in
/// `super::super::request::normalize` can call it directly. The
/// strip-or-preserve choice is owned by the runtime, not the dialect
/// trait, because it depends on the per-provider `history_reasoning`
/// TOML knob (which dialects don't see).
///
/// SEED-VERDICT: acceptance-seed -- a stripping dialect accepts the stripped
/// history, so no rejection could retire the strip, and it rewrites assistant
/// turns: prefix-changing, retirable only by a canary showing the unstripped
/// history accepted, and no canary samples this site yet.
pub(in crate::openai_compat) fn strip_history_reasoning(
    id: &str,
    obj: &mut serde_json::Map<String, Value>,
    replay: &HistoryReplay<'_>,
) -> Result<()> {
    for (index, m) in message_objects(id, obj)? {
        remove_reasoning_keys(m).declare(replay, index);
    }
    Ok(())
}

/// Remove the `reasoning_details` of each assistant turn that holds nothing
/// there but plain text, declaring and recording each as a strip. A turn with
/// one entry of any other kind keeps them all: a signature, encrypted data, a
/// summary or a kind this code does not know may be what its host checks.
///
/// SEED-VERDICT: acceptance-seed -- a host accepts the stripped history, so no
/// rejection could retire the strip, and it rewrites assistant turns:
/// prefix-changing, retirable only by a canary showing the unstripped history
/// accepted, and no canary samples this site yet.
pub(in crate::openai_compat) fn strip_plain_history_reasoning(
    id: &str,
    obj: &mut serde_json::Map<String, Value>,
    replay: &HistoryReplay<'_>,
) -> Result<()> {
    for (index, m) in message_objects(id, obj)? {
        let is_plain = is_assistant(m)
            && m.get("reasoning_details")
                .and_then(Value::as_array)
                .is_some_and(|entries| {
                    !entries.is_empty() && entries.iter().all(is_unsigned_text_entry)
                });
        if is_plain {
            m.remove("reasoning_details");
            replay.declare_strip(index, true);
        }
    }
    Ok(())
}

/// A plain text entry, or one whose only other member is a signature that
/// holds nothing, as some clients write for a block that came without one.
pub(super) fn is_unsigned_text_entry(entry: &Value) -> bool {
    entry.as_object().is_some_and(|obj| {
        is_text_entry_with(obj, |key, value| {
            key == "signature" && !holds_something(value)
        })
    })
}

/// The per-message reasoning slots the history strip removes.
pub(super) const HISTORY_REASONING_KEYS: [&str; 3] =
    ["reasoning_content", "reasoning_details", "reasoning"];

/// Every object in the body's `messages`, with its wire index.
fn message_objects<'m>(
    id: &str,
    obj: &'m mut serde_json::Map<String, Value>,
) -> Result<impl Iterator<Item = (usize, &'m mut serde_json::Map<String, Value>)>> {
    let messages = obj
        .get_mut("messages")
        .and_then(|v| v.as_array_mut())
        .ok_or_else(|| Error::Internal(format!("provider `{id}`: messages is not an array")))?;
    Ok(messages
        .iter_mut()
        .enumerate()
        .filter_map(|(index, msg)| msg.as_object_mut().map(|m| (index, m))))
}

/// Remove every reasoning slot from `m`, saying what went.
fn remove_reasoning_keys(m: &mut serde_json::Map<String, Value>) -> Removed {
    let mut removed = Removed::Nothing;
    for value in HISTORY_REASONING_KEYS
        .iter()
        .filter_map(|key| m.remove(*key))
    {
        if holds_something(&value) {
            removed = Removed::Reasoning;
        } else if removed == Removed::Nothing {
            removed = Removed::EmptySlot;
        }
    }
    removed
}

/// What [`remove_reasoning_keys`] took off one message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Removed {
    Nothing,
    /// Only null or empty slots.
    EmptySlot,
    /// At least one slot holding reasoning.
    Reasoning,
}

impl Removed {
    /// Declare the removal from the message at wire index `index`; only
    /// removed reasoning counts as a strip.
    fn declare(self, replay: &HistoryReplay<'_>, index: usize) {
        if self != Self::Nothing {
            replay.declare_strip(index, self == Self::Reasoning);
        }
    }
}

/// True for a member value that holds something: not null, not an empty
/// string, not an empty array.
const fn holds_something(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(entries) => !entries.is_empty(),
        _ => true,
    }
}

fn is_assistant(m: &serde_json::Map<String, Value>) -> bool {
    m.get("role").and_then(Value::as_str) == Some("assistant")
}

/// The reasoning slots one message carried before a rename moved its
/// reasoning onto a single target slot.
#[derive(Default)]
struct Carried {
    reasoning: bool,
    reasoning_content: bool,
    reasoning_details: bool,
}

impl Carried {
    fn of(m: &serde_json::Map<String, Value>) -> Self {
        Self {
            reasoning: m.contains_key("reasoning"),
            reasoning_content: m.contains_key("reasoning_content"),
            reasoning_details: m.contains_key("reasoning_details"),
        }
    }
}

/// Declare that the reasoning of the message at wire index `index`, which
/// carried `before`, now sits under `emitted` alone. Canonical `reasoning`
/// stands for every key the client wrote on that message (none when the
/// message cannot be matched to the client's): each such key other than
/// `emitted` is removed, and `emitted` is added unless the client already
/// sent that slot. A `reasoning_details` array lowered to text is declared
/// removed only when `details_carried`: every entry was a plain text entry
/// and the emitted text is their joined text. Otherwise the array stays a
/// finding, since the lowering dropped something it held.
fn declare_renamed(
    replay: &HistoryReplay<'_>,
    index: usize,
    before: &Carried,
    emitted: &str,
    details_carried: bool,
) {
    let site = EditSite::HistoryReasoningRename;
    let mut sent = Vec::with_capacity(3);
    if before.reasoning {
        sent.extend_from_slice(replay.client_key(index).map_or(&[], ChatReasoningKey::keys));
    }
    if before.reasoning_content {
        sent.push("reasoning_content");
    }
    if before.reasoning_details {
        sent.push("reasoning_details");
    }
    for key in sent
        .iter()
        .filter(|key| **key != emitted && (details_carried || **key != "reasoning_details"))
    {
        replay.declare(site, index, key, EditKind::Remove);
    }
    if !sent.contains(&emitted) {
        replay.declare(site, index, emitted, EditKind::Add);
    }
}

/// Write each assistant turn's canonical `reasoning` under the one key the
/// Chat client wrote on that turn. A turn the client wrote under both keys
/// goes out under `reasoning_content` alone, since an upstream that reads
/// `reasoning` as an alias of `reasoning_content` rejects a message carrying
/// both; the dropped `reasoning` is declared. A turn with no recorded key,
/// or one the client wrote under `reasoning`, stays as serialized.
pub(super) fn replay_under_client_keys(
    id: &str,
    obj: &mut serde_json::Map<String, Value>,
    replay: &HistoryReplay<'_>,
) -> Result<()> {
    for (index, m) in message_objects(id, obj)? {
        if !is_assistant(m) {
            continue;
        }
        let key = replay.client_key(index);
        if !matches!(
            key,
            Some(ChatReasoningKey::ReasoningContent | ChatReasoningKey::Both)
        ) {
            continue;
        }
        let Some(value) = m.remove("reasoning") else {
            continue;
        };
        m.insert("reasoning_content".to_string(), value);
        if key == Some(ChatReasoningKey::Both) {
            replay.declare(
                EditSite::HistoryReasoningRename,
                index,
                "reasoning",
                EditKind::Remove,
            );
        }
    }
    Ok(())
}

/// Preserve outgoing assistant reasoning as a `reasoning_content`
/// string field for dialects that echo it back under that name; the
/// canonical schema uses `reasoning` for OpenRouter compat, so we rename.
/// Falls back to lowering `reasoning_details` to a joined text string.
///
/// An assistant turn with no non-empty reasoning source leaves without the
/// key, whether or not it carries `tool_calls`. Every rename is declared
/// on `replay`, and reasoning removed with nothing sent in its place is
/// declared and recorded as a strip. A reply the client sent back in parts is
/// joined first (see [`join_split_reasoning`]).
pub(super) fn preserve_history_reasoning_content(
    id: &str,
    obj: &mut serde_json::Map<String, Value>,
    replay: &HistoryReplay<'_>,
) -> Result<()> {
    if replay.splits_replies() {
        join_split_reasoning(id, obj, replay)?;
    }
    for (index, m) in message_objects(id, obj)? {
        if !is_assistant(m) {
            // DeepSeek 400s if reasoning fields appear on user/tool messages.
            remove_reasoning_keys(m).declare(replay, index);
            continue;
        }
        let before = Carried::of(m);
        let lowered = m
            .get("reasoning_details")
            .map(|details| lower_reasoning_details_to_text(details, id));
        match reasoning_content_text(m, lowered.as_ref()) {
            Some(text) => {
                let details_carried = lowered
                    .as_ref()
                    .is_some_and(|lowered| lowered.carried_by(&text));
                remove_reasoning_keys(m);
                m.insert("reasoning_content".into(), Value::String(text));
                declare_renamed(replay, index, &before, "reasoning_content", details_carried);
            }
            None => {
                remove_reasoning_keys(m).declare(replay, index);
            }
        }
    }
    Ok(())
}

/// Move the entries of each assistant turn that holds nothing but reasoning
/// onto the assistant turn right after it, when that one has none of its own;
/// several such turns in a row move in order. Any other turn stays as it is.
/// The emptied turns are noted on `replay`, for the step that removes them.
fn join_split_reasoning(
    id: &str,
    obj: &mut serde_json::Map<String, Value>,
    replay: &HistoryReplay<'_>,
) -> Result<()> {
    let mut waiting: Vec<(usize, &mut serde_json::Map<String, Value>)> = Vec::new();
    let mut place = 0;
    for (_, m) in message_objects(id, obj)? {
        if !is_assistant(m) {
            waiting.clear();
            continue;
        }
        if holds_only_reasoning_entries(m) {
            waiting.push((place, m));
        } else if has_reasoning(m) {
            waiting.clear();
        } else if !waiting.is_empty() {
            let mut entries = Vec::new();
            for (from, turn) in std::mem::take(&mut waiting) {
                if let Some(Value::Array(moved)) = turn.remove("reasoning_details") {
                    entries.extend(moved);
                }
                replay.note_moved(from);
            }
            m.insert("reasoning_details".into(), Value::Array(entries));
        }
        place += 1;
    }
    Ok(())
}

fn has_reasoning(m: &serde_json::Map<String, Value>) -> bool {
    let mut slots = HISTORY_REASONING_KEYS.iter().filter_map(|key| m.get(*key));
    slots.any(holds_something)
}

/// Whether `reasoning_details` is the only member of the turn, beside its
/// role, that holds something.
fn holds_only_reasoning_entries(m: &serde_json::Map<String, Value>) -> bool {
    m.get("content") == Some(&Value::Null)
        && m.get("reasoning_details").is_some_and(holds_something)
        && m.iter().all(|(key, value)| {
            matches!(key.as_str(), "role" | "reasoning_details") || !holds_something(value)
        })
}

/// The text one assistant message's reasoning goes out as under
/// `reasoning_content`: an existing string there, else a non-empty
/// `reasoning` string, else its `reasoning_details` lowered to text.
/// `Value::Null` in `reasoning` counts as absent so NIM's dual-null shape
/// doesn't preempt the `reasoning_details` fallback. `None` when nothing
/// non-empty is there. `lowered` is the message's `reasoning_details`
/// already lowered, so the array is walked once per message.
fn reasoning_content_text(
    m: &serde_json::Map<String, Value>,
    lowered: Option<&Lowered>,
) -> Option<String> {
    let non_empty = |key: &str| {
        m.get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    if m.contains_key("reasoning_content") {
        return non_empty("reasoning_content");
    }
    if m.get("reasoning").is_some_and(|v| !v.is_null()) {
        return non_empty("reasoning");
    }
    lowered
        .map(|lowered| lowered.text.clone())
        .filter(|text| !text.is_empty())
}

/// Preserve outgoing assistant reasoning as a structured
/// `reasoning_details` array. OpenRouter accepts the Anthropic-aligned
/// typed shape verbatim. Plain text alone (`reasoning`, else
/// `reasoning_content`) goes out as a single typed text entry tagged with
/// `format_tag`. Every rename is declared on `replay`, and reasoning
/// removed with nothing sent in its place is declared and recorded as a
/// strip.
pub(super) fn preserve_history_reasoning_details(
    id: &str,
    obj: &mut serde_json::Map<String, Value>,
    format_tag: &str,
    replay: &HistoryReplay<'_>,
) -> Result<()> {
    for (index, m) in message_objects(id, obj)? {
        if !is_assistant(m) {
            remove_reasoning_keys(m).declare(replay, index);
            continue;
        }
        let before = Carried::of(m);
        let plaintext = ["reasoning", "reasoning_content"]
            .into_iter()
            .find_map(|key| {
                m.get(key)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string)
            });
        if let Some(details) = m.get("reasoning_details") {
            if before.reasoning || before.reasoning_content {
                let carried = plaintext
                    .as_deref()
                    .is_none_or(|text| details_carry_text(details, text));
                m.remove("reasoning");
                m.remove("reasoning_content");
                if carried {
                    declare_renamed(replay, index, &before, "reasoning_details", false);
                } else {
                    replay.declare_strip(index, true);
                }
            }
            continue;
        }
        let removed = remove_reasoning_keys(m);
        match plaintext {
            Some(text) => {
                m.insert(
                    "reasoning_details".into(),
                    serde_json::json!([{
                        "type": "reasoning.text",
                        "format": format_tag,
                        "index": 0,
                        "text": text,
                    }]),
                );
                declare_renamed(replay, index, &before, "reasoning_details", false);
            }
            None => removed.declare(replay, index),
        }
    }
    Ok(())
}

/// True when `details` already holds `text`: one entry's `text` or
/// `summary`, or all of them joined in order.
fn details_carry_text(details: &Value, text: &str) -> bool {
    let Some(entries) = details.as_array() else {
        return false;
    };
    let texts: Vec<&str> = entries
        .iter()
        .filter_map(|entry| {
            entry
                .get("text")
                .or_else(|| entry.get("summary"))
                .and_then(Value::as_str)
        })
        .collect();
    texts.contains(&text) || texts.concat() == text
}

/// A `reasoning_details` array lowered to one string.
struct Lowered {
    text: String,
    /// Every entry was a plain text entry ([`is_plain_text_entry`]), so the
    /// joined text holds all the array carried that a plain-text slot can.
    whole: bool,
}

impl Lowered {
    /// True when sending `text` in place of the array loses nothing: every
    /// entry is a plain text entry, and their joined text is `text` or holds
    /// no text at all (the emitted text then came from another key).
    fn carried_by(&self, text: &str) -> bool {
        self.whole && (self.text.is_empty() || self.text == text)
    }
}

/// The members a plain text entry may carry beside its text: block
/// identity and ordering, which the joined string keeps in its order and
/// a `reasoning_content` slot has no place for.
const PLAIN_TEXT_ENTRY_KEYS: [&str; 5] = ["type", "id", "format", "index", "text"];

/// A `reasoning.text` entry holding a string `text` and nothing but
/// [`PLAIN_TEXT_ENTRY_KEYS`]: a signature or any other member would be
/// dropped by lowering.
fn is_plain_text_entry(obj: &serde_json::Map<String, Value>) -> bool {
    is_text_entry_with(obj, |_, _| false)
}

/// [`is_plain_text_entry`], which may also hold the members `allows` takes.
fn is_text_entry_with(
    obj: &serde_json::Map<String, Value>,
    allows: impl Fn(&str, &Value) -> bool,
) -> bool {
    obj.get("type").and_then(Value::as_str) == Some("reasoning.text")
        && obj.get("text").is_some_and(Value::is_string)
        && obj
            .iter()
            .all(|(key, value)| PLAIN_TEXT_ENTRY_KEYS.contains(&key.as_str()) || allows(key, value))
}

/// Lower a `reasoning_details` array (Anthropic-aligned typed shape)
/// to plaintext by joining each entry's `text` (or `payload.text`)
/// in order. Non-text entries are logged at DEBUG and skipped.
fn lower_reasoning_details_to_text(details: &Value, provider_id: &str) -> Lowered {
    let Some(arr) = details.as_array() else {
        return Lowered {
            text: String::new(),
            whole: false,
        };
    };
    let mut parts: Vec<String> = Vec::new();
    let mut whole = true;
    for d in arr {
        let Some(obj) = d.as_object() else {
            whole = false;
            continue;
        };
        whole &= is_plain_text_entry(obj);
        if let Some(text) = obj.get("text").and_then(|v| v.as_str()) {
            parts.push(text.to_string());
            continue;
        }
        // Anthropic-aligned schema nests text under `payload.text`.
        if let Some(text) = obj
            .get("payload")
            .and_then(|p| p.get("text"))
            .and_then(|v| v.as_str())
        {
            parts.push(text.to_string());
            continue;
        }
        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("?");
        tracing::debug!(
            provider = provider_id,
            detail_type = %routectl_core::upstream_text_for_log(kind),
            "preserve_history_reasoning_content: non-text reasoning detail dropped during lowering",
        );
    }
    Lowered {
        text: parts.join(""),
        whole,
    }
}

/// Set of OpenAI/DeepSeek-style request fields that reasoning-only
/// models reject. Applied via [`drop_sampling_params`].
pub(in crate::openai_compat) const SAMPLING_DROP: &[&str] = &[
    "temperature",
    "top_p",
    "presence_penalty",
    "frequency_penalty",
    "logprobs",
    "top_logprobs",
];

pub(super) fn drop_sampling_params(
    obj: &mut serde_json::Map<String, Value>,
    tap: Option<&WireTap>,
) {
    for key in SAMPLING_DROP {
        if obj.remove(*key).is_some()
            && let Some(tap) = tap
        {
            crate::wire_declare::declare(
                tap,
                EditSite::SamplingParamsStrip,
                format!("/{key}"),
                EditKind::Remove,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body_with_messages(messages: Value) -> serde_json::Map<String, Value> {
        let mut obj = serde_json::Map::new();
        obj.insert("messages".into(), messages);
        obj
    }

    // ----- strip_history_reasoning -----

    #[test]
    fn strip_history_reasoning_removes_all_three_fields_from_assistant() {
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning_content": "hidden",
            "reasoning_details": [{"type":"reasoning.text","text":"d"}],
            "reasoning": "r",
        }]));
        strip_history_reasoning("test", &mut obj, &HistoryReplay::default()).unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        assert!(m.get("reasoning_content").is_none());
        assert!(m.get("reasoning_details").is_none());
        assert!(m.get("reasoning").is_none());
        // Non-reasoning fields untouched.
        assert_eq!(m["content"], "ok");
    }

    #[test]
    fn strip_history_reasoning_no_op_when_no_reasoning_fields() {
        let mut obj = body_with_messages(json!([{"role":"user","content":"hi"}]));
        let before = obj["messages"][0].clone();
        strip_history_reasoning("test", &mut obj, &HistoryReplay::default()).unwrap();
        assert_eq!(obj["messages"][0], before);
    }

    // ----- preserve_history_reasoning_content -----

    #[test]
    fn preserve_content_renames_reasoning_to_reasoning_content_on_assistant() {
        // Canonical lands as `reasoning` on the wire (per the schema's
        // serde rename). DeepSeek v4 wants it as `reasoning_content`.
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning": "I considered the options",
        }]));
        preserve_history_reasoning_content("test", &mut obj, &HistoryReplay::default()).unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        assert_eq!(
            m.get("reasoning_content").and_then(|v| v.as_str()),
            Some("I considered the options")
        );
        assert!(m.get("reasoning").is_none());
        assert!(m.get("reasoning_details").is_none());
    }

    #[test]
    fn preserve_content_keeps_existing_reasoning_content_intact() {
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning_content": "already there",
            "reasoning": "should be dropped",
            "reasoning_details": [{"type":"reasoning.text","text":"d"}],
        }]));
        preserve_history_reasoning_content("test", &mut obj, &HistoryReplay::default()).unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        assert_eq!(m["reasoning_content"], "already there");
        assert!(m.get("reasoning").is_none());
        assert!(m.get("reasoning_details").is_none());
    }

    #[test]
    fn preserve_content_lowers_reasoning_details_array_to_string() {
        // When only the typed array is present, lower it to a single
        // joined string so DeepSeek can echo it as `reasoning_content`.
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning_details": [
                {"type":"reasoning.text","text":"first ","format":"deepseek-v1"},
                {"type":"reasoning.text","text":"second","format":"deepseek-v1"},
            ],
        }]));
        preserve_history_reasoning_content("test", &mut obj, &HistoryReplay::default()).unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        assert_eq!(m["reasoning_content"], "first second");
        assert!(m.get("reasoning_details").is_none());
    }

    #[test]
    fn preserve_content_logs_each_dropped_detail_once() {
        // Arrange
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning_details": [
                {"type": "reasoning.text", "text": "kept"},
                {"type": "reasoning.encrypted", "data": "b3BhcXVl"},
            ],
        }]));

        // Act
        let events = routectl_testkit::capture_events(|| {
            preserve_history_reasoning_content("test", &mut obj, &HistoryReplay::default())
                .unwrap();
        });

        // Assert
        let drops = events
            .iter()
            .filter(|e| e.message.contains("non-text reasoning detail dropped"))
            .count();
        assert_eq!(drops, 1);
        assert_eq!(obj["messages"][0]["reasoning_content"], "kept");
    }

    #[test]
    fn preserve_content_strips_reasoning_from_non_assistant_messages() {
        // DeepSeek 400s if reasoning fields appear on user/tool
        // messages too. Belt-and-braces: strip them from any role
        // that isn't assistant.
        let mut obj = body_with_messages(json!([
            {"role":"user","content":"hi","reasoning":"shouldnotbehere"},
            {"role":"tool","content":"r","reasoning_content":"alsono"},
        ]));
        preserve_history_reasoning_content("test", &mut obj, &HistoryReplay::default()).unwrap();
        let user = obj["messages"][0].as_object().unwrap();
        let tool = obj["messages"][1].as_object().unwrap();
        assert!(user.get("reasoning").is_none());
        assert!(tool.get("reasoning_content").is_none());
    }

    #[test]
    fn preserve_content_drops_empty_reasoning() {
        // Empty reasoning string is not worth round-tripping; drop.
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning": "",
        }]));
        preserve_history_reasoning_content("test", &mut obj, &HistoryReplay::default()).unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        assert!(m.get("reasoning_content").is_none());
        assert!(m.get("reasoning").is_none());
    }

    #[test]
    fn preserve_content_adds_no_key_to_a_reasoningless_tool_call_turn() {
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "",
            "tool_calls": [{"id": "call_1", "type": "function",
                            "function": {"name": "lookup", "arguments": "{}"}}],
        }]));
        preserve_history_reasoning_content("test", &mut obj, &HistoryReplay::default()).unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        assert!(m.get("reasoning_content").is_none(), "got {m:?}");
        assert!(m.get("tool_calls").is_some());
    }

    // ----- preserve_history_reasoning_details -----

    #[test]
    fn preserve_details_keeps_existing_array_drops_legacy_slots() {
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning_details": [{"type":"reasoning.text","text":"already"}],
            "reasoning": "stale legacy",
            "reasoning_content": "stale legacy",
        }]));
        preserve_history_reasoning_details(
            "test",
            &mut obj,
            "deepseek-v1",
            &HistoryReplay::default(),
        )
        .unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        assert!(m.get("reasoning_details").is_some());
        assert_eq!(m["reasoning_details"][0]["text"], "already");
        assert!(m.get("reasoning").is_none());
        assert!(m.get("reasoning_content").is_none());
    }

    #[test]
    fn preserve_details_lifts_reasoning_string_into_typed_array() {
        let mut obj = body_with_messages(json!([{
            "role": "assistant",
            "content": "ok",
            "reasoning": "thought process",
        }]));
        preserve_history_reasoning_details(
            "test",
            &mut obj,
            "openrouter-v1",
            &HistoryReplay::default(),
        )
        .unwrap();
        let m = obj["messages"][0].as_object().unwrap();
        let arr = m["reasoning_details"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["type"], "reasoning.text");
        assert_eq!(arr[0]["format"], "openrouter-v1");
        assert_eq!(arr[0]["text"], "thought process");
        assert_eq!(arr[0]["index"], 0);
    }

    /// derive_reasoning_effort suppresses effort when reasoning is
    /// explicitly disabled (`enabled == Some(false)`), even if an effort
    /// value is present. The hoisted single definition guards both
    /// DeepSeek and vLLM.
    #[test]
    fn derive_reasoning_effort_none_when_disabled() {
        use routectl_core::{ChatRequest, ReasoningConfig};
        let req = ChatRequest {
            reasoning: Some(ReasoningConfig {
                effort: Some("high".into()),
                max_tokens: Some(16000),
                enabled: Some(false),
                exclude: None,
            }),
            ..Default::default()
        };
        assert!(
            derive_reasoning_effort(&req).is_none(),
            "disabled reasoning must derive no effort"
        );
    }

    /// `effort: "none"` is reasoning-OFF: no effort is derived, so the
    /// DeepSeek/vLLM egresses emit no `reasoning_effort` at all rather than
    /// sending a positive level in its place.
    #[test]
    fn derive_reasoning_effort_none_when_effort_is_none_token() {
        use routectl_core::{ChatRequest, ReasoningConfig};
        let req = ChatRequest {
            reasoning: Some(ReasoningConfig {
                effort: Some("none".into()),
                max_tokens: None,
                enabled: None,
                exclude: None,
            }),
            ..Default::default()
        };
        assert!(
            derive_reasoning_effort(&req).is_none(),
            "effort:none must derive no effort"
        );
    }

    /// A budget-only request maps through the shared budget table onto the
    /// two levels DeepSeek and vLLM take: the medium band and below derive
    /// "medium"; the high, xhigh and max bands derive "high".
    #[test]
    fn derive_reasoning_effort_maps_budget_to_two_levels() {
        use routectl_core::{ChatRequest, ReasoningConfig};
        let cases: [(&str, u32, &str); 6] = [
            ("zero", 0, "medium"),
            ("low band top", 1024, "medium"),
            ("medium band top", 8192, "medium"),
            ("high band bottom", 8193, "high"),
            ("xhigh band bottom", 24577, "high"),
            ("max band", 128_000, "high"),
        ];
        for (name, budget, expected) in cases {
            let req = ChatRequest {
                reasoning: Some(ReasoningConfig {
                    effort: None,
                    max_tokens: Some(budget),
                    enabled: None,
                    exclude: None,
                }),
                ..Default::default()
            };
            assert_eq!(
                derive_reasoning_effort(&req).as_deref(),
                Some(expected),
                "case {name}: budget {budget}"
            );
        }
    }

    /// The shared wire-enabled predicate: explicit Some(false) wins;
    /// an empty or absent config is off.
    #[test]
    fn reasoning_enabled_for_wire_contract() {
        use routectl_core::{ChatRequest, ReasoningConfig};

        let with = |r: Option<ReasoningConfig>| ChatRequest {
            reasoning: r,
            ..Default::default()
        };
        let cfg = |enabled, effort: Option<&str>, max_tokens| ReasoningConfig {
            effort: effort.map(str::to_string),
            max_tokens,
            enabled,
            exclude: None,
        };

        // No reasoning config -> off.
        assert!(!reasoning_enabled_for_wire(&with(None)));
        // Explicit false wins even with effort + max_tokens present.
        assert!(!reasoning_enabled_for_wire(&with(Some(cfg(
            Some(false),
            Some("high"),
            Some(16000)
        )))));
        // enabled unset + effort -> on.
        assert!(reasoning_enabled_for_wire(&with(Some(cfg(
            None,
            Some("high"),
            None
        )))));
        // enabled unset + effort "none" -> off. "none" is reasoning-OFF, not
        // a positive signal; treating it as one would turn thinking on.
        assert!(!reasoning_enabled_for_wire(&with(Some(cfg(
            None,
            Some("none"),
            None
        )))));
        // enabled unset + max_tokens -> on.
        assert!(reasoning_enabled_for_wire(&with(Some(cfg(
            None,
            None,
            Some(4096)
        )))));
        // enabled true, no other signal -> on.
        assert!(reasoning_enabled_for_wire(&with(Some(cfg(
            Some(true),
            None,
            None
        )))));
        // Config present but no signal -> off.
        assert!(!reasoning_enabled_for_wire(&with(Some(cfg(
            None, None, None
        )))));
    }

    /// A usage-only terminal frame (no `choices` key) must pass
    /// through `lift_reasoning_runs` as `Ok(())` rather than
    /// aborting the stream with a missing-choices error. The usage object
    /// is left untouched.
    #[test]
    fn lift_reasoning_runs_passes_usage_only_frame() {
        let mut val = json!({
            "id": "chunk-final",
            "model": "test",
            "usage": {"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30}
        });
        let mut reasoning = StreamedReasoning::default();
        let result = lift_reasoning_runs("test", &mut val, "deepseek-v1", &mut reasoning);
        assert!(result.is_ok(), "usage-only frame must not error");
        // Usage object preserved verbatim; no choices were synthesized.
        assert_eq!(val["usage"]["total_tokens"], 30);
        assert!(val.get("choices").is_none());
        assert_eq!(
            reasoning.next_index(),
            0,
            "no reasoning detail -> index unchanged"
        );
    }

    /// A list keeps its entries, `null` counts as none, and a value of any
    /// other type is left as sent for the typed read to refuse.
    #[test]
    fn a_lifted_reasoning_delta_joins_the_details_the_chunk_has() {
        let sent = json!({"type": "reasoning.text", "text": "sent"});
        // (details in the chunk, how many entries the lift leaves; None: untouched)
        let rows = [
            (None, Some(1)),
            (Some(Value::Null), Some(1)),
            (Some(json!([sent])), Some(2)),
            (Some(json!("text")), None),
            (Some(json!({"text": "t"})), None),
        ];
        for (details, entries) in rows {
            let mut val = json!({"choices": [{"delta": {"reasoning": "why"}}]});
            if let Some(details) = &details {
                val["choices"][0]["delta"]["reasoning_details"] = details.clone();
            }

            let lifted = lift_reasoning_runs(
                "test",
                &mut val,
                "deepseek-v1",
                &mut StreamedReasoning::default(),
            );

            assert!(lifted.is_ok(), "{details:?}");
            let left = &val["choices"][0]["delta"]["reasoning_details"];
            match entries {
                Some(count) => {
                    let left = left.as_array().expect("a list");
                    assert_eq!(left.len(), count, "{details:?}");
                    assert_eq!(left[count - 1]["text"], "why", "{details:?}");
                }
                None => assert_eq!(Some(left), details.as_ref()),
            }
        }
    }

    #[test]
    fn lower_reasoning_details_with_unicode_type_does_not_panic() {
        // A non-ASCII `type` field (legitimate for non-English locales or
        // fuzzing) must not panic the log rendering: 100 four-byte emoji
        // put most byte offsets inside a multi-byte char.
        let multi_byte_type = "\u{1F4A1}".repeat(100); // 100 light bulb emoji
        let details = json!([{
            "type": multi_byte_type,
            // No `text` field -> falls through to the DEBUG line that
            // logs `kind`.
        }]);
        // Must not panic.
        let _ = lower_reasoning_details_to_text(&details, "test");
    }

    #[test]
    fn a_non_text_reasoning_detail_type_is_scrubbed_in_its_debug_line() {
        use crate::upstream_log::tests::{assert_tag_scrubbed, planted_tags};
        for (row, tag, expected, planted) in planted_tags() {
            let details = json!([{"type": tag}]);

            let events = routectl_testkit::capture_events(|| {
                let _ = lower_reasoning_details_to_text(&details, "test");
            });

            assert_tag_scrubbed(
                row,
                &events,
                (tracing::Level::DEBUG, "non-text reasoning detail dropped"),
                "detail_type",
                &expected,
                planted,
            );
        }
    }
}
