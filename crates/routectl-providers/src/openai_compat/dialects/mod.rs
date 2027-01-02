//! Per-dialect behavior, organized as one struct per dialect implementing
//! the [`Dialect`] trait. The dispatch table at the bottom of this module
//! maps the [`ReasoningDialect`] enum to a static reference of the
//! corresponding impl, so callers in `request.rs`/`response.rs`/`sse.rs`
//! can do `dialect.as_dyn().apply_request(...)` instead of matching on
//! the enum themselves.
//!
//! Adding a new dialect:
//!   1. Drop a new file in this directory with one struct + impl Dialect.
//!   2. Add a variant to [`ReasoningDialect`] in `../dialect.rs`.
//!   3. Add an arm to [`ReasoningDialect::as_dyn`] below.

pub mod deepseek;
pub mod openai;
pub mod openrouter;
pub mod passthrough;
pub mod raw_think_tag;
pub(crate) mod util;
pub mod vllm;

use std::borrow::Cow;
use std::cell::{Cell, Ref, RefCell};

use serde_json::Value;

use routectl_core::wire_check::{EditKind, EditSite, WireTap};
use routectl_core::{ChatReasoningKey, ChatRequest, Message, RequestProvenance, Result};

use super::dialect::ReasoningDialect;

mod streamed_reasoning;
pub use streamed_reasoning::StreamedReasoning;
pub(in crate::openai_compat) use streamed_reasoning::unshown_plain;

/// Per-dialect normalization hooks. All methods take `&self` and mutate
/// their inputs by reference, so impls can be zero-sized statics.
///
/// Default impls are no-ops -- a Passthrough-style dialect can implement
/// only `format_tag` and inherit the rest.
pub trait Dialect: Send + Sync {
    /// The `format` tag written into every `ReasoningDetail` produced by
    /// this dialect. Stable across versions; clients may use it to route
    /// to the right continuation logic.
    fn format_tag(&self) -> &'static str;

    /// Returns true if outgoing message history must have
    /// `reasoning_content` / `reasoning_details` / `reasoning` stripped
    /// before sending to the upstream (DeepSeek and vLLM 4xx otherwise).
    fn strip_history_reasoning(&self) -> bool {
        false
    }

    /// Mutate outgoing message history to keep reasoning in the shape
    /// this dialect's upstream takes, declaring every rename on `replay`:
    ///   - DeepSeek / Vllm: canonical `reasoning` goes out as
    ///     `reasoning_content` (DeepSeek v4+ requires echo-back).
    ///   - OpenRouter: plain-text reasoning goes out as a typed
    ///     `reasoning_details` entry; an existing array is kept as-is.
    ///   - OpenAI / Passthrough / RawThinkTag (the default): each
    ///     assistant turn's reasoning goes out under the one key the Chat
    ///     client wrote on that turn, with the canonical value: a turn that
    ///     carried both keys goes out under `reasoning_content` alone, and
    ///     a turn with no recorded key keeps canonical `reasoning`.
    ///
    /// Called by the egress runtime whenever history reasoning is not
    /// stripped: `history_reasoning = "preserve"`, or `"auto"` on a
    /// dialect that does not strip by default.
    fn preserve_history_reasoning(
        &self,
        id: &str,
        obj: &mut serde_json::Map<String, Value>,
        replay: &HistoryReplay<'_>,
    ) -> Result<()> {
        util::replay_under_client_keys(id, obj, replay)
    }

    /// Returns true if the response carries a `reasoning_content` field
    /// that should be lifted into `reasoning_details`. Used as a sanity
    /// flag for tests; the actual lifting happens in `apply_response`.
    fn lifts_reasoning_content(&self) -> bool {
        false
    }

    /// Mutate the outgoing request body in place: inject reasoning
    /// params, strip unsupported fields, etc. The serialized
    /// `ChatRequest` body is provided as a JSON object so dialect impls
    /// can edit any key.
    fn apply_request(
        &self,
        id: &str,
        obj: &mut serde_json::Map<String, Value>,
        req: &ChatRequest,
    ) -> Result<()> {
        let _ = (id, obj, req);
        Ok(())
    }

    /// The level [`Self::apply_request`] writes as `reasoning_effort` for
    /// `req`, or `None` when this dialect writes none.
    fn emitted_effort<'r>(&self, req: &'r ChatRequest) -> Option<Cow<'r, str>> {
        let _ = req;
        None
    }

    /// Mutate the deserialized response message in place: lift
    /// reasoning fields into `reasoning_details`, strip embedded
    /// `<think>` tags from content, etc. `client` is the caller the reply
    /// goes to, for a lift that depends on what it is shown.
    fn apply_response(&self, id: &str, msg: &mut Message, client: RequestProvenance) -> Result<()> {
        let _ = (id, msg, client);
        Ok(())
    }

    /// Mutate one parsed SSE chunk JSON in place. Called once per
    /// chunk after generic shape coalescing but before final
    /// deserialization into `ChatChunk`.
    ///
    /// `reasoning` is what the stream's lifts share, owned by the streaming
    /// caller. Dialects that emit no reasoning leave it untouched.
    fn apply_chunk(
        &self,
        id: &str,
        val: &mut Value,
        reasoning: &mut StreamedReasoning,
    ) -> Result<()> {
        let _ = (id, val, reasoning);
        Ok(())
    }
}

/// What the history-reasoning step knows about a request beyond its body:
/// the reasoning key the Chat client wrote on each message, where each edit
/// the step makes is declared to the wire check, and whether it stripped any
/// reasoning. The default knows no client key (every message reads as
/// canonical `reasoning`) and declares nothing.
#[derive(Default)]
pub struct HistoryReplay<'a> {
    req: Option<&'a ChatRequest>,
    leading: usize,
    tap: Option<&'a WireTap>,
    indices: MessageIndices<'a>,
    stripped: Cell<bool>,
    moved: RefCell<Vec<usize>>,
}

/// How a wire message index becomes the index the wire check names it by.
#[derive(Clone, Copy, Default)]
enum MessageIndices<'a> {
    /// No client record: the wire index is used as is.
    #[default]
    Wire,
    /// The client index of each canonical message of `req`, behind
    /// `leading` wire messages that have none (the lowered top-level
    /// system).
    Client {
        leading: usize,
        req: &'a ChatRequest,
    },
    /// The record no longer matches the wire body, so no message can be
    /// named and nothing is declared.
    Unmatched,
}

impl<'a> HistoryReplay<'a> {
    /// The replay context for `req` whose assembled body holds
    /// `wire_messages` messages, the first `leading` of them written by
    /// this egress rather than taken from `req.messages`.
    pub(in crate::openai_compat) fn new(
        req: &'a ChatRequest,
        leading: usize,
        wire_messages: usize,
    ) -> Self {
        let indices = if req.routectl_internal.chat_message_indices.is_empty() {
            MessageIndices::Wire
        } else if req.messages.len() + leading == wire_messages {
            MessageIndices::Client { leading, req }
        } else {
            MessageIndices::Unmatched
        };
        Self {
            req: Some(req),
            leading,
            tap: crate::wire_declare::tap(req),
            indices,
            stripped: Cell::new(false),
            moved: RefCell::default(),
        }
    }

    /// True when the step removed reasoning from some message without
    /// sending it under another name.
    pub(in crate::openai_compat) const fn stripped(&self) -> bool {
        self.stripped.get()
    }

    /// Whether the client's format sends a reply back as separate items, so its
    /// reasoning and its answer arrive as two assistant turns.
    pub(crate) fn splits_replies(&self) -> bool {
        self.req.is_some_and(|req| {
            req.routectl_internal.provenance == RequestProvenance::ResponsesIngress
        })
    }

    /// Note that the reasoning of an assistant turn, named by its place among
    /// them, goes out on a later turn.
    pub(crate) fn note_moved(&self, place: usize) {
        self.moved.borrow_mut().push(place);
    }

    /// The turns [`Self::note_moved`] noted.
    pub(in crate::openai_compat) fn moved(&self) -> Ref<'_, Vec<usize>> {
        self.moved.borrow()
    }

    /// Declare every reasoning slot of the message at wire index `wire`
    /// removed, under each spelling: the ingress may have folded the
    /// client's slot onto `reasoning`. `lost` records that a slot held
    /// reasoning, not only a null or empty value.
    pub(crate) fn declare_strip(&self, wire: usize, lost: bool) {
        if lost {
            self.stripped.set(true);
        }
        for key in util::HISTORY_REASONING_KEYS {
            self.declare(EditSite::HistoryReasoningStrip, wire, key, EditKind::Remove);
        }
    }

    /// The key the client wrote the reasoning of the message at wire index
    /// `wire` under: canonical `reasoning` for a request with no client
    /// record, `None` when the message carried no recorded key or the
    /// record no longer matches the body.
    pub(crate) fn client_key(&self, wire: usize) -> Option<ChatReasoningKey> {
        let Some(req) = self.req else {
            return Some(ChatReasoningKey::Reasoning);
        };
        if matches!(self.indices, MessageIndices::Unmatched) {
            return None;
        }
        wire.checked_sub(self.leading)
            .and_then(|index| crate::wire_declare::client_reasoning_key(req, index))
    }

    /// Declare an edit at `key` of the message at wire index `wire`, when
    /// a tap listens and the message can be named.
    pub(crate) fn declare(&self, site: EditSite, wire: usize, key: &str, kind: EditKind) {
        let Some(tap) = self.tap else {
            return;
        };
        if let Some(index) = self.client_index(wire) {
            let path: Cow<'static, str> = format!("/messages/{index}/{key}").into();
            crate::wire_declare::declare(tap, site, path, kind);
        }
    }

    fn client_index(&self, wire: usize) -> Option<usize> {
        match self.indices {
            MessageIndices::Wire => Some(wire),
            MessageIndices::Client { leading, req } => wire
                .checked_sub(leading)
                .and_then(|i| crate::wire_declare::client_message_index(req, i)),
            MessageIndices::Unmatched => None,
        }
    }
}

impl ReasoningDialect {
    /// Resolve to the static `Dialect` impl for this variant.
    /// All impls are zero-sized statics, so this is essentially a
    /// `match` returning `&'static dyn Dialect` -- no allocation.
    pub fn as_dyn(self) -> &'static dyn Dialect {
        match self {
            Self::OpenAi => &openai::OPENAI,
            Self::DeepSeek => &deepseek::DEEPSEEK,
            Self::Vllm => &vllm::VLLM,
            Self::RawThinkTag => &raw_think_tag::RAW_THINK_TAG,
            Self::OpenRouter => &openrouter::OPENROUTER,
            Self::Passthrough => &passthrough::PASSTHROUGH,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_resolves_to_a_dyn() {
        // Smoke test: each enum variant's as_dyn() must return a
        // non-default format_tag. If a new variant is added without a
        // dialects/* impl, this test fails to compile or returns "".
        for variant in [
            ReasoningDialect::OpenAi,
            ReasoningDialect::DeepSeek,
            ReasoningDialect::Vllm,
            ReasoningDialect::RawThinkTag,
            ReasoningDialect::OpenRouter,
            ReasoningDialect::Passthrough,
        ] {
            let tag = variant.as_dyn().format_tag();
            assert!(!tag.is_empty(), "{variant:?} has empty format_tag");
            assert_eq!(tag, variant.format_tag(), "trait/enum tags must agree");
            assert_eq!(
                variant.as_dyn().lifts_reasoning_content(),
                variant.lifts_reasoning_content(),
                "{variant:?}: trait/enum lifts must agree"
            );
        }
    }
}
