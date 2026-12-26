//! Pure, stateless positive-evidence detectors over a terminal successful
//! [`ChatResponse`]: a complete response as returned, or the minimal response
//! a streamed reply's evidence fold builds at the stream's natural end.
//!
//! Each detector reads STRUCTURAL evidence from the canonical response --
//! never "no error occurred" -- and emits a [`CapabilityObservation`]. A
//! shared clean-stop gate runs FIRST and fails closed: unless the response
//! is an unambiguous clean success (exactly one choice, no refusal mark,
//! refusal field or refusal content block, a finish_reason in the explicit
//! allow set), every detector is skipped and `detect` returns an empty
//! vector. New or degraded stop vocabulary can never misclassify.
//!
//! The module carries no clock, no I/O, and no config or registry access:
//! `now` and admission belong to stage two (the caller), so this stage is
//! never replayed. The two-stage contract is described on the private
//! `router::capability_observe` module -- a plain code span, not an
//! intra-doc link: that module is private, so a link cannot resolve and
//! `rustdoc::broken_intra_doc_links` (denied at this crate root) turns it
//! into a hard error under `cargo doc --document-private-items`.
//!
//! Detectors emit only well-known capability keys and the pinned
//! evidence-class tokens from `routectl_core::capability`; token literals
//! are never re-declared here.

use routectl_core::capability::{
    CACHE_HIT, PROMPT_CACHING, SCHEMA_MISMATCH, SCHEMA_PARSE, SEARCH_ABSENT_FORCED, SEARCH_BLOCKS,
    STRUCTURED_OUTPUT, SignalTier, THINKING, THINKING_BLOCKS, WEB_SEARCH,
};
use routectl_core::{
    ChatResponse, Choice, ContentPart, KnownContentPart, Message, MessageContent, UpstreamMeta,
    Usage,
};
use serde_json::Value;

/// Finish-reason tokens that count as a clean stop. These are the
/// CANONICAL post-normalization tokens: the Anthropic-shape egress
/// collapses `end_turn`/`stop_sequence` to `"stop"` and `tool_use` to
/// `"tool_calls"`, while `pause_turn` passes through verbatim. The set is
/// closed and fail-closed: `"length"`, `"content_filter"`, an absent
/// finish_reason, and any unknown token all reject.
const CLEAN_STOP_ALLOW: &[&str] = &["stop", "tool_calls", "pause_turn"];

/// Content-block `type` discriminant of a model refusal surfaced as a
/// forward-compat [`ContentPart::Other`] block (the Responses dialect maps
/// its refusal output content this way).
const REFUSAL_TYPE_TAG: &str = "refusal";

/// Content-block `type` discriminant of a web search's result, carried as a
/// forward-compat [`ContentPart::Other`] block (no typed search block exists
/// in the canonical schema).
///
/// The generic `server_tool_use` block is deliberately not read: it is shared
/// with code execution and other server tools, so keying on its bare `type`
/// would over-attribute.
pub const SEARCH_RESULT_TYPE_TAG: &str = "web_search_tool_result";

/// What the search result blocks of one reply show. The later variant wins
/// when blocks differ.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum SearchOutcome {
    /// The reply holds none.
    #[default]
    NoBlock,
    /// Every search failed. The upstream did try, so this shows neither that
    /// it can search nor that it ignored a forced search.
    Failed,
    /// A search returned a list of results, an empty one included.
    Ran,
}

impl SearchOutcome {
    /// What one search result block shows by its `content`: a list when the
    /// search ran, an object holding an `error_code` when it failed.
    pub fn of_block(content: Option<&Value>) -> Self {
        if content.is_some_and(Value::is_array) {
            Self::Ran
        } else {
            Self::Failed
        }
    }

    /// What an output item of type `kind` shows when it is a Claude search
    /// converted for a Responses client; `None` for any other item.
    pub fn of_converted_item(kind: &str, item: &serde_json::Map<String, Value>) -> Option<Self> {
        routectl_providers::converted_search_ran(kind, item)
            .map(|ran| if ran { Self::Ran } else { Self::Failed })
    }
}

/// Usage `server_tool_use` sub-keys whose positive integer count proves a
/// web search ran. The `server_tool_use` object is a per-server-tool
/// counter map (Anthropic reports `web_search_requests` there), so the
/// detector keys ONLY on the search-specific counter -- summing every
/// integer would credit web search for an unrelated server tool such as
/// code execution.
const WEB_SEARCH_REQUEST_KEYS: &[&str] = &["web_search_requests"];

/// Every capability key a detector here can emit. An evidence reader keys its
/// learned lanes on this list ahead of detection, so an observation for a key
/// missing from it is never admitted: a new detector adds its key here.
pub const DETECTABLE_CAPABILITIES: [&str; 4] =
    [STRUCTURED_OUTPUT, WEB_SEARCH, PROMPT_CACHING, THINKING];

/// The uniform detector shape: request intent, the clean-stop choice, and
/// the response usage in; at most one observation out.
type Detector = fn(&DetectorContext, &Choice, Option<&Usage>) -> Option<CapabilityObservation>;

/// Every detector `detect` runs, in emission order.
const DETECTORS: &[Detector] = &[
    detect_structured_output,
    detect_web_search,
    detect_prompt_caching,
    detect_thinking,
];

/// Per-capability request intent, derived router-side while the request is
/// still in hand. Detectors read intent from here; they never consult the
/// config, the registry, or a clock.
#[derive(Debug, Clone, Default)]
pub struct DetectorContext {
    /// A structured-output format (or strict tool) was requested.
    pub strict_output_requested: bool,
    /// Top-level required property names of the requested output schema.
    /// Empty when no schema keys were declared: a parseable body then
    /// yields no observation, since parsing alone does not show the
    /// upstream enforced the schema.
    pub requested_schema_required_keys: Vec<String>,
    /// A web-search tool was forced via `tool_choice` (not merely offered
    /// as `auto`). Only a forced request produces a suspected-absence
    /// observation.
    pub forced_web_search: bool,
    /// Extended thinking / reasoning was requested.
    pub reasoning_requested: bool,
    /// Prompt caching was requested (cache breakpoints present).
    pub cache_requested: bool,
}

/// Which side of a capability an observation attests to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationDirection {
    /// Structural proof the capability worked on this response.
    Verified,
    /// The capability was requested (or forced) but the expected evidence
    /// was absent on an otherwise clean response.
    SuspectAbsence,
}

/// A single positive-detection observation. Carries only what stage-two
/// admission may consult; `source` and `ts` are added at stage-two
/// admission, never here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityObservation {
    /// Canonical capability key (a well-known key const).
    pub capability_key: &'static str,
    /// Pinned evidence-class token attributing the observation.
    pub evidence_class: &'static str,
    /// Whether the capability was verified working or suspected absent.
    pub direction: ObservationDirection,
    /// Confidence tier: `SelfIdentifying` for structural proof,
    /// `Inferred` for a suspected absence that needs corroboration.
    pub tier: SignalTier,
}

/// Run the clean-stop gate, then every detector, over a terminal
/// successful response (complete, or folded from a stream). Returns an empty vector when the
/// gate rejects; otherwise one observation per detector that fired.
pub fn detect(ctx: &DetectorContext, resp: &ChatResponse) -> Vec<CapabilityObservation> {
    let Some(choice) = clean_stop_choice(resp) else {
        return Vec::new();
    };

    let usage = resp.usage.as_ref();
    DETECTORS
        .iter()
        .filter_map(|detector| detector(ctx, choice, usage))
        .collect()
}

/// The single clean-stop choice, or `None` when the gate rejects. Requires
/// exactly one choice, a finish_reason in the allow set, and no refusal,
/// whether carried as the provider's refusal mark, as the message's refusal
/// field or as a refusal content block.
fn clean_stop_choice(resp: &ChatResponse) -> Option<&Choice> {
    let [choice] = resp.choices.as_slice() else {
        return None;
    };
    let reason = choice.finish_reason.as_deref()?;
    if !CLEAN_STOP_ALLOW.contains(&reason) {
        return None;
    }
    let is_marked = resp
        .upstream_meta
        .as_ref()
        .is_some_and(UpstreamMeta::refused);
    if is_marked || choice.message.refusal.is_some() || has_refusal_block(&choice.message) {
        return None;
    }
    Some(choice)
}

/// Whether the message carries a refusal content block. Only the refusal
/// discriminant counts; any other unknown block leaves the gate open.
fn has_refusal_block(message: &Message) -> bool {
    let MessageContent::Parts(parts) = &message.content else {
        return false;
    };
    parts.iter().any(|part| {
        matches!(
            part,
            ContentPart::Other { type_tag, .. } if type_tag == REFUSAL_TYPE_TAG
        )
    })
}

fn detect_structured_output(
    ctx: &DetectorContext,
    choice: &Choice,
    _usage: Option<&Usage>,
) -> Option<CapabilityObservation> {
    if !ctx.strict_output_requested {
        return None;
    }

    match message_text(&choice.message).and_then(|text| parse_json(&text)) {
        Some(_) if ctx.requested_schema_required_keys.is_empty() => None,
        Some(value) => {
            if required_keys_present(&value, &ctx.requested_schema_required_keys) {
                return Some(verified(STRUCTURED_OUTPUT, SCHEMA_PARSE));
            }
            Some(CapabilityObservation {
                capability_key: STRUCTURED_OUTPUT,
                evidence_class: SCHEMA_MISMATCH,
                direction: ObservationDirection::SuspectAbsence,
                tier: SignalTier::Inferred,
            })
        }
        // A strict-TOOL response carries its payload inside a tool_use
        // block's input rather than as message text. That shape is gated
        // here but NOT verified in v1 (shallow parse of a tool payload is
        // deferred), so it yields no observation. Prose or an unparseable
        // body with no tool_use block is a suspected absence.
        None if has_tool_use(&choice.message) => None,
        None => Some(suspect(STRUCTURED_OUTPUT, SCHEMA_MISMATCH)),
    }
}

fn detect_web_search(
    ctx: &DetectorContext,
    choice: &Choice,
    usage: Option<&Usage>,
) -> Option<CapabilityObservation> {
    let outcome = search_outcome(&choice.message);
    if web_search_requests_positive(usage) || outcome == SearchOutcome::Ran {
        return Some(verified(WEB_SEARCH, SEARCH_BLOCKS));
    }
    // tool_choice=auto with no evidence never produces an observation;
    // only a forced request does.
    if ctx.forced_web_search && outcome == SearchOutcome::NoBlock {
        return Some(suspect(WEB_SEARCH, SEARCH_ABSENT_FORCED));
    }
    None
}

fn detect_prompt_caching(
    _ctx: &DetectorContext,
    _choice: &Choice,
    usage: Option<&Usage>,
) -> Option<CapabilityObservation> {
    let usage = usage?;
    let created = usage.cache_creation_input_tokens.unwrap_or(0) > 0;
    let read = usage.cache_read_input_tokens.unwrap_or(0) > 0;
    let per_ttl = usage
        .cache_creation
        .as_ref()
        .is_some_and(cache_creation_populated);
    (created || read || per_ttl).then(|| verified(PROMPT_CACHING, CACHE_HIT))
}

fn detect_thinking(
    ctx: &DetectorContext,
    choice: &Choice,
    usage: Option<&Usage>,
) -> Option<CapabilityObservation> {
    if !ctx.reasoning_requested {
        return None;
    }
    // Thinking blocks are lifted to reasoning_details by the normalizer and
    // are never present as ContentPart, so this reads reasoning_details and
    // the usage counter -- not the content blocks.
    let details_present = !choice.message.reasoning_details.is_empty();
    let tokens_positive = usage
        .and_then(|u| u.reasoning_tokens)
        .is_some_and(|n| n > 0);
    (details_present || tokens_positive).then(|| verified(THINKING, THINKING_BLOCKS))
}

/// Concatenated text of every text block in the assistant message, or
/// `None` when the message carries no text.
fn message_text(message: &Message) -> Option<String> {
    match &message.content {
        MessageContent::Text(text) => Some(text.clone()),
        MessageContent::Parts(parts) => {
            let mut buf = String::new();
            for part in parts {
                if let ContentPart::Known(KnownContentPart::Text { text, .. }) = part {
                    buf.push_str(text);
                }
            }
            (!buf.is_empty()).then_some(buf)
        }
        MessageContent::Null => None,
    }
}

/// Whether the message carries a tool-call request in either wire shape.
fn has_tool_use(message: &Message) -> bool {
    if message.tool_calls.as_ref().is_some_and(|c| !c.is_empty()) {
        return true;
    }
    matches!(&message.content, MessageContent::Parts(parts)
    if parts.iter().any(|p| matches!(
        p,
        ContentPart::Known(KnownContentPart::ToolUse { .. })
    )))
}

/// Parse the whole body as a single JSON value. Trailing prose after a
/// JSON value fails the parse, so a mixed body is not mistaken for
/// structured output.
fn parse_json(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text).ok()
}

/// Whether every declared top-level required key is present. A non-object
/// body satisfies only an empty requirement (shallow shape check -- deep
/// conformance is a later probe's job).
fn required_keys_present(value: &Value, required: &[String]) -> bool {
    match value.as_object() {
        Some(object) => required.iter().all(|key| object.contains_key(key)),
        None => required.is_empty(),
    }
}

/// Whether the usage `server_tool_use` object reports a positive
/// web-search request count. Keys only on the search-specific counter --
/// an unrelated server tool's count must not credit web search.
fn web_search_requests_positive(usage: Option<&Usage>) -> bool {
    usage
        .and_then(|u| u.server_tool_use.as_ref())
        .and_then(Value::as_object)
        .is_some_and(|object| {
            WEB_SEARCH_REQUEST_KEYS.iter().any(|key| {
                object
                    .get(*key)
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n > 0)
            })
        })
}

/// What the message's search result blocks show together.
fn search_outcome(message: &Message) -> SearchOutcome {
    let MessageContent::Parts(parts) = &message.content else {
        return SearchOutcome::NoBlock;
    };
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Other {
                type_tag, extras, ..
            } if type_tag == SEARCH_RESULT_TYPE_TAG => {
                Some(SearchOutcome::of_block(extras.get("content")))
            }
            ContentPart::Other {
                type_tag, extras, ..
            } => SearchOutcome::of_converted_item(type_tag, extras),
            ContentPart::Known(_) => None,
        })
        .max()
        .unwrap_or_default()
}

/// Whether a per-lifetime cache-creation breakdown reports any tokens
/// written, at any lifetime.
fn cache_creation_populated(creation: &routectl_core::schema::CacheCreation) -> bool {
    creation.iter().any(|(_, tokens)| tokens > 0)
}

/// A verified (`SelfIdentifying`) observation.
const fn verified(
    capability_key: &'static str,
    evidence_class: &'static str,
) -> CapabilityObservation {
    CapabilityObservation {
        capability_key,
        evidence_class,
        direction: ObservationDirection::Verified,
        tier: SignalTier::SelfIdentifying,
    }
}

/// A suspected-absence (`Inferred`) observation.
const fn suspect(
    capability_key: &'static str,
    evidence_class: &'static str,
) -> CapabilityObservation {
    CapabilityObservation {
        capability_key,
        evidence_class,
        direction: ObservationDirection::SuspectAbsence,
        tier: SignalTier::Inferred,
    }
}

#[cfg(test)]
#[path = "capability_detect_tests.rs"]
mod tests;
