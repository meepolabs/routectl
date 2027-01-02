//! Transport-internal carrier for non-canonical upstream metadata that
//! rides alongside a `ChatResponse` / `ChatChunk` without ever touching
//! the client-facing wire. It carries the provider quota families parsed
//! off egress response headers (Anthropic's `anthropic-ratelimit-unified-*`,
//! Codex's `x-codex-*`), on an Anthropic-shape stream the input side of
//! usage the upstream reported in its first event (`OpeningUsage`), and on
//! an OpenAI Chat Completions stream the envelope metadata the canonical
//! chunk has no slot for (`OpenAiChatEnvelope`), and on an OpenAI Responses
//! response the envelope values a Responses ingress echoes
//! (`ResponsesEnvelope`). It also names the wire dialect whose parser
//! produced the response, so a render can tell whether unmodeled members
//! it carries were written in its own dialect (see [`renders_unknowns`]).
//! Skip-serialized (see the `#[serde(skip)]` fields on `ChatResponse` /
//! `ChatChunk`); never on the wire.
//!
//! The opening usage deliberately does NOT ride canonical
//! `ChatChunk.usage`: that field is client-visible on OpenAI-shape
//! ingresses and usage accounting reads it as the stream's cumulative
//! counters, so an early value there would change a first frame and stamp
//! a truncated stream's ledger row with input-only numbers.
//!
//! Mirrors the transport-internal carrier precedent at
//! `crate::schema_opaque::OpaqueSseEvent`: `#[non_exhaustive]` so future
//! variants ship without breaking downstream library consumers, and a
//! skip-serialized field on the canonical response types.
//!
//! ## Naming choice
//!
//! Sub-structs are provider-NAMESPACED on purpose. `anthropic_unified`
//! names the Anthropic vendor family explicitly rather than hiding it
//! behind a neutral-sounding top-level field like `quota` or
//! `rate_limit`. A future provider with its own quota-header family adds
//! its own optional sub-struct (e.g. `openai_*`) next to this one; it
//! does NOT reinterpret Anthropic vocabulary. `codex` follows that
//! precedent with Codex-native `x-codex-*` field names; each further
//! provider quota family likewise gets its own sub-struct in this file
//! rather than being folded into an existing one. The unified-family field
//! names (`status`, `overage_status`, `utilization`,
//! `overage_utilization`, `representative_claim`, `reset`) are Anthropic
//! wire terms and only ever describe Anthropic data. Generalizing them
//! into neutral names would silently conflate semantics across vendors
//! whose quota models do not actually match.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::wire_check::IngressDialect;

/// Transport-internal upstream metadata carried beside a canonical
/// response. Provider-namespaced: each vendor's non-canonical metadata
/// gets its own optional sub-struct. `#[non_exhaustive]` so adding a new
/// provider's sub-struct is not a breaking change for downstream library
/// consumers that match on or construct this type.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct UpstreamMeta {
    /// Anthropic `anthropic-ratelimit-unified-*` quota/overage family,
    /// parsed off the anthropic-api egress response headers. `None` when
    /// no header of the family was present (the common case on the
    /// api-key path, which does not emit the family).
    pub anthropic_unified: Option<AnthropicUnifiedQuota>,
    /// Codex `x-codex-*` quota family, parsed off the Codex egress
    /// response headers. `None` when no header of the family was present.
    pub codex: Option<CodexQuota>,
    /// Input-side usage the upstream reported in its FIRST stream event,
    /// carried on the content-free opening chunk. `None` on every other
    /// chunk, on non-streaming responses, and when the first event carried
    /// no usage. Not a quota family: see [`Self::has_quota_family`].
    pub opening_usage: Option<OpeningUsage>,
    /// Where the cache-inclusive prompt count on this chunk's canonical
    /// `usage` came from, set by the parser that produced it. `None` on a
    /// chunk carrying no usage, and on usage from a parser that cannot say:
    /// a consumer must treat absence as unknown, never as terminal. Not a
    /// quota family.
    pub usage_input_source: Option<UsageInputSource>,
    /// Whether the endpoint that produced this chunk's canonical usage is
    /// the vendor's own (the first-party API host, or an AWS Bedrock
    /// stream), set by the parser beside `usage_input_source`. Independent
    /// of `opening_usage`, which a stream may never carry. `Some(false)`
    /// for any other compatible endpoint; `None` when the parser cannot
    /// say, which a consumer must treat as not established. Not a quota
    /// family.
    pub usage_from_vendor_endpoint: Option<bool>,
    /// OpenAI Chat Completions envelope metadata an upstream stamped on a
    /// stream chunk, for an OpenAI-shape ingress to echo. `None` when the
    /// chunk carried none. Not a quota family.
    pub openai_chat: Option<OpenAiChatEnvelope>,
    /// OpenAI Responses envelope values the upstream sent that canonical has
    /// no slot for, for a Responses ingress to echo. `None` when the
    /// response or chunk carried none. Not a quota family.
    pub openai_responses: Option<ResponsesEnvelope>,
    /// The wire dialect of the upstream body this response or chunk was
    /// parsed from, set by the parser. `None` when the parser does not
    /// stamp it, which a render must treat as a foreign dialect. Not a
    /// quota family.
    pub wire_dialect: Option<IngressDialect>,
    /// Whether the parser put this response's web searches and citations in
    /// another dialect's form. See [`Self::converted_search`].
    converted_search: bool,
    /// Whether the upstream marked this response or chunk as a refusal. Read
    /// only to keep a refused turn from counting as capability evidence;
    /// never rendered. See [`Self::refused`].
    refused: bool,
}

impl UpstreamMeta {
    /// Construct an `UpstreamMeta` carrying only the Anthropic unified
    /// quota family. The common shape today; a thin ctor keeps call
    /// sites free of struct-update churn when new sub-structs land.
    pub const fn from_anthropic_unified(quota: AnthropicUnifiedQuota) -> Self {
        Self {
            anthropic_unified: Some(quota),
            codex: None,
            opening_usage: None,
            usage_input_source: None,
            usage_from_vendor_endpoint: None,
            openai_chat: None,
            openai_responses: None,
            wire_dialect: None,
            converted_search: false,
            refused: false,
        }
    }

    /// Construct an `UpstreamMeta` carrying only the Codex quota family.
    pub const fn from_codex(quota: CodexQuota) -> Self {
        Self {
            anthropic_unified: None,
            codex: Some(quota),
            opening_usage: None,
            usage_input_source: None,
            usage_from_vendor_endpoint: None,
            openai_chat: None,
            openai_responses: None,
            wire_dialect: None,
            converted_search: false,
            refused: false,
        }
    }

    /// Construct an `UpstreamMeta` carrying only the opening usage.
    pub const fn from_opening_usage(opening: OpeningUsage) -> Self {
        Self {
            anthropic_unified: None,
            codex: None,
            opening_usage: Some(opening),
            usage_input_source: None,
            usage_from_vendor_endpoint: None,
            openai_chat: None,
            openai_responses: None,
            wire_dialect: None,
            converted_search: false,
            refused: false,
        }
    }

    /// Construct an `UpstreamMeta` carrying only the usage input source.
    pub const fn from_usage_input_source(source: UsageInputSource) -> Self {
        Self {
            anthropic_unified: None,
            codex: None,
            opening_usage: None,
            usage_input_source: Some(source),
            usage_from_vendor_endpoint: None,
            openai_chat: None,
            openai_responses: None,
            wire_dialect: None,
            converted_search: false,
            refused: false,
        }
    }

    /// Construct an `UpstreamMeta` carrying only the upstream OpenAI Chat
    /// Completions `system_fingerprint`.
    pub const fn from_system_fingerprint(fingerprint: String) -> Self {
        Self {
            anthropic_unified: None,
            codex: None,
            opening_usage: None,
            usage_input_source: None,
            usage_from_vendor_endpoint: None,
            openai_chat: Some(OpenAiChatEnvelope {
                system_fingerprint: Some(fingerprint),
                members: BTreeMap::new(),
                choice_members: BTreeMap::new(),
            }),
            openai_responses: None,
            wire_dialect: None,
            converted_search: false,
            refused: false,
        }
    }

    /// Construct an `UpstreamMeta` carrying only an OpenAI Responses
    /// envelope.
    pub const fn from_responses_envelope(envelope: ResponsesEnvelope) -> Self {
        Self {
            anthropic_unified: None,
            codex: None,
            opening_usage: None,
            usage_input_source: None,
            usage_from_vendor_endpoint: None,
            openai_chat: None,
            openai_responses: Some(envelope),
            wire_dialect: None,
            converted_search: false,
            refused: false,
        }
    }

    /// This carrier with the endpoint provenance of its usage recorded.
    #[must_use]
    pub const fn with_usage_from_vendor_endpoint(mut self, from_vendor: bool) -> Self {
        self.usage_from_vendor_endpoint = Some(from_vendor);
        self
    }

    /// This carrier with the wire dialect of the parsed upstream body
    /// recorded.
    #[must_use]
    pub const fn with_wire_dialect(mut self, dialect: IngressDialect) -> Self {
        self.wire_dialect = Some(dialect);
        self
    }

    /// This carrier with the mark that the parser put the response's web
    /// searches and citations in the client dialect's form.
    #[must_use]
    pub const fn with_converted_search(mut self) -> Self {
        self.converted_search = true;
        self
    }

    /// Whether the parser made the search items and citations of this response
    /// for the client's dialect. An upstream can send objects of those types
    /// itself; without this mark a render must not take them for the parser's.
    pub const fn converted_search(&self) -> bool {
        self.converted_search
    }

    /// The upstream OpenAI Chat Completions `system_fingerprint`, if carried.
    pub fn system_fingerprint(&self) -> Option<&str> {
        self.openai_chat
            .as_ref()
            .and_then(|envelope| envelope.system_fingerprint.as_deref())
    }

    /// The upstream OpenAI Responses `message` output item id, if carried.
    pub fn responses_message_item_id(&self) -> Option<&str> {
        self.openai_responses
            .as_ref()
            .and_then(|envelope| envelope.message_item_id.as_deref())
    }

    /// The upstream OpenAI Responses `output_text` part a chunk's text is, if
    /// carried: see [`ResponsesEnvelope::message_part`].
    pub fn responses_message_part(&self) -> Option<&(MessageItemKey, u32)> {
        self.openai_responses
            .as_ref()
            .and_then(|envelope| envelope.message_part.as_ref())
    }

    /// The upstream OpenAI Responses `created_at`, if carried.
    pub fn responses_created_at(&self) -> Option<i64> {
        self.openai_responses
            .as_ref()
            .and_then(|envelope| envelope.created_at)
    }

    /// A carrier holding only the mark that the upstream refused this
    /// response or chunk.
    #[must_use]
    pub fn refusal() -> Self {
        Self {
            refused: true,
            ..Self::default()
        }
    }

    /// Whether the upstream marked this response or chunk as a refusal.
    /// Sticky across [`Self::merge`]. A reader of capability evidence treats
    /// a stream with any refused chunk as refused; nothing renders it.
    pub const fn refused(&self) -> bool {
        self.refused
    }

    /// This carrier with the refusal mark removed, for a reader that must
    /// see the carrier as it would be without one.
    #[must_use]
    pub const fn without_refusal(mut self) -> Self {
        self.refused = false;
        self
    }

    /// True when this carrier holds a provider quota family. Opening usage
    /// alone is not a quota reading, so a one-shot quota consumer must keep
    /// waiting past a carrier for which this is false.
    pub const fn has_quota_family(&self) -> bool {
        self.anthropic_unified.is_some() || self.codex.is_some()
    }

    /// Combine two carriers that describe the same response. Each family is
    /// taken from `self` when present there, otherwise from `other`, so a
    /// response-head quota carrier and a stream-body opening carrier both
    /// survive on the one chunk they share.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        Self {
            anthropic_unified: self.anthropic_unified.or(other.anthropic_unified),
            codex: self.codex.or(other.codex),
            opening_usage: self.opening_usage.or(other.opening_usage),
            usage_input_source: self.usage_input_source.or(other.usage_input_source),
            usage_from_vendor_endpoint: self
                .usage_from_vendor_endpoint
                .or(other.usage_from_vendor_endpoint),
            openai_chat: match (self.openai_chat, other.openai_chat) {
                (Some(mine), Some(theirs)) => Some(mine.merge(theirs)),
                (mine, theirs) => mine.or(theirs),
            },
            openai_responses: match (self.openai_responses, other.openai_responses) {
                (Some(mine), Some(theirs)) => Some(mine.merge(theirs)),
                (mine, theirs) => mine.or(theirs),
            },
            wire_dialect: self.wire_dialect.or(other.wire_dialect),
            converted_search: self.converted_search || other.converted_search,
            refused: self.refused || other.refused,
        }
    }

    /// This carrier with the OpenAI Chat `system_fingerprint` removed: the
    /// envelope is dropped once no field of it remains, and the carrier
    /// itself becomes `None` once it holds nothing at all.
    #[must_use]
    pub fn without_system_fingerprint(mut self) -> Option<Self> {
        if let Some(envelope) = self.openai_chat.as_mut()
            && envelope.clear_system_fingerprint()
        {
            self.openai_chat = None;
        }
        (self != Self::default()).then_some(self)
    }
}

/// Whether a render of the `render` dialect may emit the unmodeled members
/// carried on a response with this `meta`: only when the upstream body was
/// parsed from that same dialect. An unstamped or absent carrier is
/// foreign.
pub fn renders_unknowns(render: IngressDialect, meta: Option<&UpstreamMeta>) -> bool {
    meta.and_then(|meta| meta.wire_dialect) == Some(render)
}

/// Provenance of the cache-inclusive prompt count on a chunk's canonical
/// usage. Describes what the parser saw on the wire, not who counted: an
/// upstream that is itself a proxy may report any number it likes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UsageInputSource {
    /// The upstream's own closing event reported the input side (for
    /// example a final usage object, a completed-response usage, or an
    /// Anthropic `message_delta` whose usage carries input fields). This is
    /// what the IMMEDIATE upstream reported; when that upstream is itself a
    /// proxy, it says nothing about how the proxy's own backend measured it.
    ExplicitFinal,
    /// The closing event reported output only; the input side was carried
    /// over from the stream's first event, and that event came from the
    /// vendor's own endpoint (the first-party Anthropic API, or an
    /// InvokeModel stream).
    VendorOpening,
    /// The closing event reported output only; the input side was carried
    /// over from the first event of an Anthropic-compatible endpoint that
    /// is not the vendor's own, so its producer is unverified.
    ProxyOpening,
    /// The count was reported by an event before the stream's terminal
    /// event and carried onto the closing chunk.
    InterimCarry,
    /// The closing event reported some input components but not the
    /// uncached input itself, and nothing positive was carried over; the
    /// total rests on treating the missing component as zero.
    PartialFinal,
}

impl UsageInputSource {
    /// Whether this source is terminal input evidence: the upstream's own
    /// closing report, or the vendor's own opening report on a stream whose
    /// closing event carries output only.
    pub const fn is_terminal_evidence(self) -> bool {
        matches!(self, Self::ExplicitFinal | Self::VendorOpening)
    }
}

/// Which upstream wire produced an [`OpeningUsage`]. Names the parser, not
/// the party that counted the tokens: an Anthropic Messages endpoint may be
/// the vendor itself or any Anthropic-compatible proxy in front of it, so
/// [`Self::AnthropicMessages`] alone does not establish that a model-side
/// tokenizer measured the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpeningUsageOrigin {
    /// The `message_start` event of an Anthropic Messages SSE stream.
    AnthropicMessages,
    /// The `message_start` event nested inside a Bedrock InvokeModel
    /// response stream.
    BedrockInvoke,
}

/// Input-side usage from an upstream stream's first event, preserved exactly
/// as the upstream reported it. The cache fields stay DISJOINT from
/// `input_tokens` (Anthropic semantics); nothing here is summed. It may
/// legitimately differ from the stream's terminal usage, since server-side
/// work can add input mid-response. `#[non_exhaustive]`: construct with
/// [`Self::new`] and assign the optional fields.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OpeningUsage {
    /// Which upstream wire the value was parsed from.
    pub origin: OpeningUsageOrigin,
    /// When the parser saw the first event, for comparing first-event
    /// arrival against first-content arrival.
    pub observed_at: std::time::Instant,
    /// Uncached input tokens.
    pub input_tokens: u32,
    /// Tokens written to the prompt cache, if reported.
    pub cache_creation_input_tokens: Option<u32>,
    /// Tokens read from the prompt cache, if reported.
    pub cache_read_input_tokens: Option<u32>,
    /// Per-TTL cache-write breakdown, if reported.
    pub cache_creation: Option<crate::schema::CacheCreation>,
    /// Whether the event came from the vendor's own endpoint (the
    /// first-party API host, or an InvokeModel stream). `false` for any
    /// other Anthropic-compatible endpoint, whose count is only what that
    /// immediate upstream reported.
    pub from_vendor_endpoint: bool,
}

impl OpeningUsage {
    /// An opening reading with only the required fields; the cache fields
    /// start absent.
    pub const fn new(
        origin: OpeningUsageOrigin,
        observed_at: std::time::Instant,
        input_tokens: u32,
    ) -> Self {
        Self {
            origin,
            observed_at,
            input_tokens,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            cache_creation: None,
            from_vendor_endpoint: false,
        }
    }
}

/// Anthropic `anthropic-ratelimit-unified-*` response-header family,
/// parsed tolerantly: every field keeps the RAW string value the
/// upstream sent, and a weird/unexpected value NEVER fails a request.
/// `#[non_exhaustive]` so future named fields ship without breaking
/// downstream library consumers.
///
/// Header-to-field mapping (suffix after `anthropic-ratelimit-unified-`):
///   - `status` -> `status`
///   - `overage-status` -> `overage_status`
///   - `5h-utilization` -> `utilization` (the 5h window is the
///     operational subscription signal; there is no bare `-utilization`)
///   - `overage-utilization` -> `overage_utilization`
///   - `representative-claim` -> `representative_claim`
///   - `reset` -> `reset`
///
/// Any other `anthropic-ratelimit-unified-<suffix>` header (the 7d
/// window, the per-window status/reset suffixes, the fallback-percentage,
/// or any future suffix) lands in `extras` as `(suffix, value)` so it is
/// observable without a code change.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct AnthropicUnifiedQuota {
    /// Raw `-status` value.
    pub status: Option<String>,
    /// Raw `-overage-status` value.
    pub overage_status: Option<String>,
    /// 5h-window utilization (a decimal fraction string like "0.21"),
    /// the operational subscription signal. Sourced from the
    /// `-5h-utilization` header; there is no bare `-utilization` header.
    pub utilization: Option<String>,
    /// Raw `-overage-utilization` value.
    pub overage_utilization: Option<String>,
    /// Raw `-representative-claim` value.
    pub representative_claim: Option<String>,
    /// Raw `-reset` value.
    pub reset: Option<String>,
    /// Any other `anthropic-ratelimit-unified-<suffix>` header captured
    /// for forward-compat, as `(suffix, value)` pairs in header order.
    pub extras: Vec<(String, String)>,
}

/// The `representative-claim` value that signals the active billing
/// attribution has flipped to overage (pay-as-you-go beyond the included
/// subscription quota).
pub const OVERAGE_CLAIM: &str = "overage";

impl AnthropicUnifiedQuota {
    /// True when the active billing attribution is overage, i.e. the
    /// `representative-claim` header equals `"overage"`. Steady-state
    /// (subscription quota) reports some other claim (e.g. `five_hour`).
    pub fn is_overage(&self) -> bool {
        self.representative_claim.as_deref() == Some(OVERAGE_CLAIM)
    }
}

/// Codex `x-codex-*` response-header quota family, parsed tolerantly:
/// every field keeps the RAW string value the upstream sent, and a
/// weird/unexpected value NEVER fails a request. `#[non_exhaustive]` so
/// future named fields ship without breaking downstream library
/// consumers.
///
/// Codex-NATIVE field names only: this family has its own quota model and
/// does not borrow Anthropic vocabulary.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct CodexQuota {
    /// Raw `x-codex-active-limit` value.
    pub active_limit: Option<String>,
    /// Raw `x-codex-primary-used-percent` value.
    pub primary_used_percent: Option<String>,
    /// Raw `x-codex-primary-reset-at` value, an epoch timestamp in
    /// SECONDS (not milliseconds).
    pub primary_reset_at: Option<String>,
    /// Any other `x-codex-<suffix>` header captured for forward-compat,
    /// as `(suffix, value)` pairs in header order.
    pub extras: Vec<(String, String)>,
}

/// OpenAI Chat Completions envelope fields an upstream stamps on a stream
/// chunk that the canonical `ChatChunk` has no slot for. OpenAI-native field
/// names only. `#[non_exhaustive]` so further envelope fields ship without
/// breaking downstream library consumers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct OpenAiChatEnvelope {
    /// The raw `system_fingerprint` value.
    pub system_fingerprint: Option<String>,
    /// Chunk top-level members canonical does not model, for the Chat
    /// render alone to re-emit.
    pub members: BTreeMap<String, Value>,
    /// Members of each choice canonical does not model, keyed by the
    /// choice `index`, for the Chat render alone to re-emit.
    pub choice_members: BTreeMap<u32, Map<String, Value>>,
}

impl OpenAiChatEnvelope {
    /// True when the envelope carries members and nothing else: no
    /// `system_fingerprint`.
    pub fn carries_only_members(&self) -> bool {
        self.system_fingerprint.is_none()
            && (!self.members.is_empty() || !self.choice_members.is_empty())
    }

    /// Combine two envelopes that describe the same chunk. The fingerprint
    /// is taken from `self` when present there, otherwise from `other`; the
    /// members are united, `self` winning a key both carry, per choice for
    /// the choice members.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let mut members = other.members;
        members.extend(self.members);
        let mut choice_members = other.choice_members;
        for (index, mine) in self.choice_members {
            choice_members.entry(index).or_default().extend(mine);
        }
        Self {
            system_fingerprint: self.system_fingerprint.or(other.system_fingerprint),
            members,
            choice_members,
        }
    }

    /// Remove the `system_fingerprint`, leaving every other field. Returns
    /// true when the envelope then carries nothing.
    pub fn clear_system_fingerprint(&mut self) -> bool {
        self.system_fingerprint = None;
        *self == Self::default()
    }
}

/// OpenAI Responses envelope values an upstream sent that the canonical
/// response has no slot for. OpenAI-native field names only.
/// `#[non_exhaustive]` so further envelope fields ship without breaking
/// downstream library consumers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ResponsesEnvelope {
    /// The raw `id` of the `message` output item this response or chunk
    /// belongs to. On a stream it rides only on the first text chunk of
    /// each message item, so items that interleave keep their own ids.
    pub message_item_id: Option<String>,
    /// The upstream `output_text` part a chunk's text belongs to: its
    /// message item's [`MessageItemKey`] and its position in the item's
    /// `content`. On a stream it rides on the first text chunk of each part
    /// and holds until the next one, so two message items stay apart
    /// whatever their ids. A chunk carrying refusal text names its
    /// `refusal` part here the same way. Stream only.
    pub message_part: Option<(MessageItemKey, u32)>,
    /// Every `message` output item of a complete response, in order, for the
    /// Responses render alone to split the canonical content back into.
    pub message_items: Vec<ResponsesMessageItem>,
    /// The raw `created_at` of the response, in epoch seconds.
    pub created_at: Option<i64>,
    /// Top-level response members canonical does not model, for the
    /// Responses render alone to re-emit.
    pub extras: Map<String, Value>,
    /// Output item members canonical does not model, as an item's
    /// `output_item.added` event carried them. Stream only.
    pub added_item_members: ResponsesItemMembers,
    /// Output item members canonical does not model, as the finished item
    /// carries them: on a stream, its `output_item.done` event.
    pub item_members: ResponsesItemMembers,
}

impl ResponsesEnvelope {
    /// An envelope carrying only a `message` output item id.
    pub fn of_message_item_id(id: String) -> Self {
        Self {
            message_item_id: Some(id),
            ..Self::default()
        }
    }

    /// An envelope carrying only the response `created_at`.
    pub fn of_created_at(created_at: i64) -> Self {
        Self {
            created_at: Some(created_at),
            ..Self::default()
        }
    }

    /// Combine two envelopes that describe the same response. Each field is
    /// taken from `self` when present there, otherwise from `other`; the
    /// extras and item members are united, `self` winning a key both carry.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let mut extras = other.extras;
        extras.extend(self.extras);
        let message_items = if self.message_items.is_empty() {
            other.message_items
        } else {
            self.message_items
        };
        Self {
            message_items,
            message_item_id: self.message_item_id.or(other.message_item_id),
            message_part: self.message_part.or(other.message_part),
            created_at: self.created_at.or(other.created_at),
            extras,
            added_item_members: self.added_item_members.merge(other.added_item_members),
            item_members: self.item_members.merge(other.item_members),
        }
    }
}

/// One `message` output item of a complete response: which parts of the
/// canonical content are its own. It holds none of their text.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResponsesMessageItem {
    /// The key its parts' members are carried under.
    pub key: MessageItemKey,
    /// The item's `id`, when it has a non-empty one.
    pub id: Option<String>,
    /// Each content part the canonical content holds, in order, with its
    /// position in the item's `content`.
    pub parts: Vec<(u32, ResponsesMessagePart)>,
}

impl ResponsesMessageItem {
    /// The item keyed `key` whose `id` is `id` (empty: none), without parts.
    pub fn new(key: MessageItemKey, id: &str) -> Self {
        Self {
            key,
            id: (!id.is_empty()).then(|| id.to_owned()),
            parts: Vec::new(),
        }
    }
}

/// What a content part of a [`ResponsesMessageItem`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResponsesMessagePart {
    /// An `output_text` part: the next `len` bytes of the content's text.
    Text {
        /// The length of its text in bytes.
        len: usize,
    },
    /// A `refusal` part: the content's next refusal.
    Refusal,
}

/// The members of Responses output items canonical does not model, each
/// item's members keyed by the wire identity the render emits it under.
/// Read only by the Responses render.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ResponsesItemMembers {
    /// `message` item members, keyed by the item `id`, for an item whose
    /// [`MessageItemKey`] is its id.
    pub message: BTreeMap<String, Map<String, Value>>,
    /// The members of every other `message` item, keyed by its
    /// [`MessageItemKey::Ordinal`].
    pub message_by_ordinal: BTreeMap<u32, Map<String, Value>>,
    /// `function_call` item members, keyed by the item `call_id`.
    pub function_call: BTreeMap<String, Map<String, Value>>,
    /// `reasoning` item members, keyed by the item `id`.
    pub reasoning: BTreeMap<String, Map<String, Value>>,
    /// Members of a `message` item's content parts, keyed by the item's
    /// [`MessageItemKey`] and the part's position in its `content`.
    pub message_parts: BTreeMap<(MessageItemKey, u32), Map<String, Value>>,
}

impl ResponsesItemMembers {
    /// Carry `members` for the `message` item keyed `key`.
    pub fn insert_message(&mut self, key: &MessageItemKey, members: Map<String, Value>) {
        match key {
            MessageItemKey::Id(id) => self.message.insert(id.clone(), members),
            MessageItemKey::Ordinal(at) => self.message_by_ordinal.insert(*at, members),
        };
    }

    /// The members of the `message` item keyed `key`, or of one known by its
    /// `id` alone (none: the empty id).
    pub fn message_members(
        &self,
        key: Option<&MessageItemKey>,
        id: Option<&str>,
    ) -> Option<&Map<String, Value>> {
        match key {
            Some(MessageItemKey::Id(id)) => self.message.get(id),
            Some(MessageItemKey::Ordinal(at)) => self.message_by_ordinal.get(at),
            None => self.message.get(id.unwrap_or_default()),
        }
    }

    /// True when no item or part carries a member.
    pub fn is_empty(&self) -> bool {
        self.message.is_empty()
            && self.message_by_ordinal.is_empty()
            && self.function_call.is_empty()
            && self.reasoning.is_empty()
            && self.message_parts.is_empty()
    }

    /// Unite two sets of item members, `self` winning an item or part both
    /// carry.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let mut message = other.message;
        message.extend(self.message);
        let mut message_by_ordinal = other.message_by_ordinal;
        message_by_ordinal.extend(self.message_by_ordinal);
        let mut function_call = other.function_call;
        function_call.extend(self.function_call);
        let mut reasoning = other.reasoning;
        reasoning.extend(self.reasoning);
        let mut message_parts = other.message_parts;
        message_parts.extend(self.message_parts);
        Self {
            message,
            message_by_ordinal,
            function_call,
            reasoning,
            message_parts,
        }
    }
}

/// Which `message` output item of one response a carried part belongs to.
/// An upstream may send an item with no `id`, or two items with the same
/// one, so the id alone cannot tell them apart.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum MessageItemKey {
    /// The item's `id`: non-empty, at most 256 bytes, and the first message
    /// item of the response to carry it.
    Id(String),
    /// The item's position among the message items of the response, for an
    /// item with no `id`, a longer one, or one an earlier message item
    /// already used.
    Ordinal(u32),
}

/// Longest item id, in bytes, used as a key. A key is copied for every part
/// of its item.
const MAX_KEY_ID_BYTES: usize = 256;

/// Hands out the [`MessageItemKey`] of each `message` output item of one
/// response, in the order the items appear. The parser walks the items
/// through one of these and sends each key on with the item's text
/// ([`ResponsesEnvelope::message_part`]). A render that walks the carried
/// `output_item.added` events of a stream through another gets the same keys.
#[derive(Debug, Clone, Default)]
pub struct MessageItemKeys {
    seen: std::collections::BTreeSet<String>,
    next_ordinal: u32,
}

impl MessageItemKeys {
    /// The key of the next message item, whose `id` is `id`.
    pub fn next(&mut self, id: &str) -> MessageItemKey {
        let ordinal = self.next_ordinal;
        self.next_ordinal = self.next_ordinal.saturating_add(1);
        let is_usable = !id.is_empty() && id.len() <= MAX_KEY_ID_BYTES;
        if is_usable && self.seen.insert(id.to_owned()) {
            MessageItemKey::Id(id.to_owned())
        } else {
            MessageItemKey::Ordinal(ordinal)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_overage_true_when_representative_claim_is_overage() {
        // Arrange
        let quota = AnthropicUnifiedQuota {
            representative_claim: Some("overage".into()),
            ..Default::default()
        };

        // Act + Assert
        assert!(quota.is_overage());
    }

    #[test]
    fn is_overage_false_for_non_overage_claim() {
        // Arrange
        let quota = AnthropicUnifiedQuota {
            representative_claim: Some("five_hour".into()),
            ..Default::default()
        };

        // Act + Assert
        assert!(!quota.is_overage());
    }

    #[test]
    fn is_overage_false_when_claim_absent() {
        // Arrange
        let quota = AnthropicUnifiedQuota::default();

        // Act + Assert
        assert!(!quota.is_overage());
    }

    #[test]
    fn from_anthropic_unified_wraps_quota_in_some() {
        // Arrange
        let quota = AnthropicUnifiedQuota {
            status: Some("allowed".into()),
            ..Default::default()
        };

        // Act
        let meta = UpstreamMeta::from_anthropic_unified(quota.clone());

        // Assert
        assert_eq!(meta.anthropic_unified, Some(quota));
    }

    #[test]
    fn default_upstream_meta_has_no_anthropic_unified() {
        // Arrange + Act
        let meta = UpstreamMeta::default();

        // Assert
        assert!(meta.anthropic_unified.is_none());
    }

    #[test]
    fn from_codex_wraps_quota_in_some_and_leaves_anthropic_unified_none() {
        // Arrange
        let quota = CodexQuota {
            active_limit: Some("weekly".into()),
            ..Default::default()
        };

        // Act
        let meta = UpstreamMeta::from_codex(quota.clone());

        // Assert
        assert_eq!(meta.codex, Some(quota));
        assert!(meta.anthropic_unified.is_none());
    }

    #[test]
    fn default_upstream_meta_has_no_codex() {
        // Arrange + Act
        let meta = UpstreamMeta::default();

        // Assert
        assert!(meta.codex.is_none());
    }

    fn opening(input_tokens: u32) -> OpeningUsage {
        OpeningUsage::new(
            OpeningUsageOrigin::AnthropicMessages,
            std::time::Instant::now(),
            input_tokens,
        )
    }

    #[test]
    fn opening_usage_alone_is_not_a_quota_family() {
        // Arrange
        let opening_only = UpstreamMeta::from_opening_usage(opening(7));
        let quota = UpstreamMeta::from_anthropic_unified(AnthropicUnifiedQuota::default());
        let codex = UpstreamMeta::from_codex(CodexQuota::default());

        // Act + Assert
        assert!(!opening_only.has_quota_family());
        assert!(quota.has_quota_family());
        assert!(codex.has_quota_family());
        assert!(!UpstreamMeta::default().has_quota_family());
    }

    #[test]
    fn merge_keeps_opening_usage_and_quota_from_either_side() {
        // Arrange
        let quota = AnthropicUnifiedQuota {
            status: Some("allowed".into()),
            ..Default::default()
        };
        let opening_side = UpstreamMeta::from_opening_usage(opening(42));
        let quota_side = UpstreamMeta::from_anthropic_unified(quota.clone());

        // Act
        let merged = opening_side.clone().merge(quota_side.clone());
        let reversed = quota_side.merge(opening_side);

        // Assert
        assert_eq!(merged, reversed);
        assert_eq!(merged.anthropic_unified, Some(quota));
        assert_eq!(merged.opening_usage.map(|o| o.input_tokens), Some(42));
    }

    #[test]
    fn a_system_fingerprint_survives_a_merge_from_either_side() {
        // Arrange
        let fp = UpstreamMeta::from_system_fingerprint("fp_x".into());
        let source = UpstreamMeta::from_usage_input_source(UsageInputSource::ExplicitFinal);

        // Act
        let merged = source.clone().merge(fp.clone());
        let reversed = fp.merge(source);

        // Assert
        assert_eq!(merged, reversed);
        assert_eq!(merged.system_fingerprint(), Some("fp_x"));
        assert_eq!(
            merged.usage_input_source,
            Some(UsageInputSource::ExplicitFinal)
        );
        assert!(!merged.has_quota_family());
    }

    fn envelope(fingerprint: Option<&str>) -> OpenAiChatEnvelope {
        OpenAiChatEnvelope {
            system_fingerprint: fingerprint.map(str::to_string),
            ..OpenAiChatEnvelope::default()
        }
    }

    fn object(value: serde_json::Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    fn carrying(members: Value, choice_members: &[(u32, Value)]) -> OpenAiChatEnvelope {
        OpenAiChatEnvelope {
            members: object(members).into_iter().collect(),
            choice_members: choice_members
                .iter()
                .map(|(index, members)| (*index, object(members.clone())))
                .collect(),
            ..OpenAiChatEnvelope::default()
        }
    }

    fn part_members(key: MessageItemKey, index: u32, logprobs: i64) -> ResponsesItemMembers {
        let mut members = ResponsesItemMembers::default();
        members.message_parts.insert(
            (key, index),
            Map::from_iter([("logprobs".to_owned(), Value::from(logprobs))]),
        );
        members
    }

    #[test]
    fn item_members_with_only_a_part_member_are_not_empty() {
        // Arrange
        let parts = part_members(MessageItemKey::Ordinal(0), 0, 1);

        // Act + Assert
        assert!(!parts.is_empty());
        assert!(ResponsesItemMembers::default().is_empty());
    }

    #[test]
    fn item_members_merge_unites_parts_with_self_winning_a_part() {
        // Arrange
        let shared = MessageItemKey::Id("msg_1".into());
        let mine = part_members(shared.clone(), 0, 1);
        let theirs = part_members(shared.clone(), 0, 2).merge(part_members(
            MessageItemKey::Ordinal(1),
            0,
            3,
        ));

        // Act
        let merged = mine.merge(theirs);

        // Assert
        assert_eq!(merged.message_parts.len(), 2);
        assert_eq!(merged.message_parts[&(shared, 0)]["logprobs"], 1);
        assert_eq!(
            merged.message_parts[&(MessageItemKey::Ordinal(1), 0)]["logprobs"],
            3
        );
    }

    /// An item with its own id and one without keep their members apart, in a
    /// merge too, where `self` wins an item both carry.
    #[test]
    fn message_members_are_found_under_the_items_own_key() {
        // Arrange
        let (named, unnamed) = (MessageItemKey::Id("m".into()), MessageItemKey::Ordinal(1));
        let carrying = |key: &MessageItemKey, phase: &str| {
            let mut members = ResponsesItemMembers::default();
            members.insert_message(key, object(serde_json::json!({"phase": phase})));
            members
        };
        let older = carrying(&named, "b").merge(carrying(&unnamed, "old"));

        // Act
        let merged = carrying(&unnamed, "a").merge(older);

        // Assert
        let phase = |key, id| merged.message_members(key, id).map(|m| m["phase"].clone());
        assert_eq!(phase(Some(&unnamed), Some("m")), Some("a".into()));
        assert_eq!(phase(Some(&named), None), Some("b".into()));
        assert_eq!(phase(None, Some("m")), Some("b".into()));
        assert_eq!(phase(Some(&MessageItemKey::Ordinal(2)), Some("m")), None);
        assert!(!carrying(&unnamed, "a").is_empty());
    }

    /// A fingerprint-only carrier can be built in a const context.
    #[test]
    fn a_fingerprint_carrier_is_const_constructible() {
        const fn fingerprint_only() -> UpstreamMeta {
            UpstreamMeta::from_system_fingerprint(String::new())
        }
        assert_eq!(fingerprint_only().system_fingerprint(), Some(""));
    }

    /// Each message item gets its own key: its id when it is non-empty, short
    /// enough and unused, its position among the message items otherwise.
    #[test]
    fn message_item_keys_never_share_a_key_or_use_an_empty_or_long_id() {
        // Arrange
        let longest = "m".repeat(256);
        let too_long = "m".repeat(257);
        let ids = ["msg_a", "", "msg_a", "msg_b", "", &longest, &too_long];
        let mut keys = MessageItemKeys::default();

        // Act
        let handed: Vec<MessageItemKey> = ids.iter().map(|id| keys.next(id)).collect();

        // Assert
        assert_eq!(
            handed,
            [
                MessageItemKey::Id("msg_a".into()),
                MessageItemKey::Ordinal(1),
                MessageItemKey::Ordinal(2),
                MessageItemKey::Id("msg_b".into()),
                MessageItemKey::Ordinal(4),
                MessageItemKey::Id(longest.clone()),
                MessageItemKey::Ordinal(6),
            ]
        );
    }

    #[test]
    fn envelope_merge_unites_members_with_self_winning_a_key() {
        // Arrange
        let mine = carrying(
            serde_json::json!({"provider": "mine", "service_tier": "flex"}),
            &[(0, serde_json::json!({"native_finish_reason": "mine"}))],
        );
        let theirs = carrying(
            serde_json::json!({"provider": "theirs", "obfuscation": "x"}),
            &[
                (
                    0,
                    serde_json::json!({"native_finish_reason": "theirs", "logprobs_note": 1}),
                ),
                (1, serde_json::json!({"native_finish_reason": "second"})),
            ],
        );

        // Act
        let merged = mine.merge(theirs);

        // Assert
        assert_eq!(
            Value::Object(merged.members.into_iter().collect()),
            serde_json::json!({"provider": "mine", "service_tier": "flex", "obfuscation": "x"})
        );
        assert_eq!(
            Value::Object(merged.choice_members[&0].clone()),
            serde_json::json!({"native_finish_reason": "mine", "logprobs_note": 1})
        );
        assert_eq!(
            Value::Object(merged.choice_members[&1].clone()),
            serde_json::json!({"native_finish_reason": "second"})
        );
    }

    #[test]
    fn clearing_the_fingerprint_reports_empty_only_when_no_member_is_carried() {
        let rows = [
            ("fingerprint only", envelope(Some("fp_x")), true),
            (
                "fingerprint and top-level members",
                OpenAiChatEnvelope {
                    system_fingerprint: Some("fp_x".into()),
                    ..carrying(serde_json::json!({"provider": "p"}), &[])
                },
                false,
            ),
            (
                "fingerprint and choice members",
                OpenAiChatEnvelope {
                    system_fingerprint: Some("fp_x".into()),
                    ..carrying(
                        serde_json::json!({}),
                        &[(0, serde_json::json!({"native_finish_reason": "stop"}))],
                    )
                },
                false,
            ),
        ];
        for (name, mut envelope, expected) in rows {
            // Act
            let empty = envelope.clear_system_fingerprint();

            // Assert
            assert_eq!(empty, expected, "{name}");
            assert_eq!(envelope.system_fingerprint, None, "{name}");
        }
    }

    #[test]
    fn an_envelope_carries_only_members_when_it_holds_members_and_no_fingerprint() {
        let rows = [
            ("empty", OpenAiChatEnvelope::default(), false),
            ("fingerprint only", envelope(Some("fp_x")), false),
            (
                "top-level members",
                carrying(serde_json::json!({"provider": "p"}), &[]),
                true,
            ),
            (
                "choice members",
                carrying(
                    serde_json::json!({}),
                    &[(0, serde_json::json!({"native_finish_reason": "stop"}))],
                ),
                true,
            ),
            (
                "members and fingerprint",
                OpenAiChatEnvelope {
                    system_fingerprint: Some("fp_x".into()),
                    ..carrying(serde_json::json!({"provider": "p"}), &[])
                },
                false,
            ),
        ];
        for (name, envelope, expected) in rows {
            assert_eq!(envelope.carries_only_members(), expected, "{name}");
        }
    }

    #[test]
    fn without_the_fingerprint_a_meta_keeps_its_carried_chat_members() {
        // Arrange
        let members = carrying(serde_json::json!({"provider": "p"}), &[]);
        let meta = UpstreamMeta {
            openai_chat: Some(OpenAiChatEnvelope {
                system_fingerprint: Some("fp_x".into()),
                ..members.clone()
            }),
            ..UpstreamMeta::default()
        };

        // Act
        let cleared = meta.without_system_fingerprint();

        // Assert
        assert_eq!(
            cleared.and_then(|meta| meta.openai_chat),
            Some(members),
            "the members survive the fingerprint dedup"
        );
    }

    #[test]
    fn envelope_merge_takes_each_field_from_self_then_other() {
        let rows = [
            ("both set", Some("fp_a"), Some("fp_b"), Some("fp_a")),
            ("self only", Some("fp_a"), None, Some("fp_a")),
            ("other only", None, Some("fp_b"), Some("fp_b")),
        ];
        for (name, mine, theirs, expected) in rows {
            // Act
            let merged = envelope(mine).merge(envelope(theirs));

            // Assert
            assert_eq!(merged.system_fingerprint.as_deref(), expected, "{name}");
        }
    }

    #[test]
    fn meta_merge_combines_two_envelopes_field_by_field() {
        // Arrange
        let empty_envelope = UpstreamMeta {
            openai_chat: Some(OpenAiChatEnvelope::default()),
            ..Default::default()
        };
        let fp = UpstreamMeta::from_system_fingerprint("fp_x".into());

        // Act
        let merged = empty_envelope.merge(fp);

        // Assert
        assert_eq!(merged.system_fingerprint(), Some("fp_x"));
    }

    fn responses_envelope(id: Option<&str>, created_at: Option<i64>) -> ResponsesEnvelope {
        ResponsesEnvelope {
            message_item_id: id.map(str::to_string),
            created_at,
            ..ResponsesEnvelope::default()
        }
    }

    #[test]
    fn responses_envelope_merge_takes_each_field_from_self_then_other() {
        let rows = [
            (
                "both set",
                responses_envelope(Some("msg_a"), Some(1)),
                responses_envelope(Some("msg_b"), Some(2)),
                responses_envelope(Some("msg_a"), Some(1)),
            ),
            (
                "self only",
                responses_envelope(Some("msg_a"), Some(1)),
                ResponsesEnvelope::default(),
                responses_envelope(Some("msg_a"), Some(1)),
            ),
            (
                "other only",
                ResponsesEnvelope::default(),
                responses_envelope(Some("msg_b"), Some(2)),
                responses_envelope(Some("msg_b"), Some(2)),
            ),
            (
                "one field each",
                ResponsesEnvelope::of_message_item_id("msg_a".into()),
                ResponsesEnvelope::of_created_at(7),
                responses_envelope(Some("msg_a"), Some(7)),
            ),
        ];
        for (name, mine, theirs, expected) in rows {
            // Act
            let merged = mine.merge(theirs);

            // Assert
            assert_eq!(merged, expected, "{name}");
        }
    }

    #[test]
    fn a_responses_envelope_survives_a_merge_with_a_quota_carrier_from_either_side() {
        // Arrange
        let envelope =
            UpstreamMeta::from_responses_envelope(responses_envelope(Some("msg_1"), Some(9)));
        let codex = UpstreamMeta::from_codex(CodexQuota::default());

        // Act
        let merged = codex.clone().merge(envelope.clone());
        let reversed = envelope.merge(codex.clone());

        // Assert
        assert_eq!(merged, reversed);
        assert_eq!(merged.codex, codex.codex);
        assert_eq!(merged.responses_message_item_id(), Some("msg_1"));
        assert_eq!(merged.responses_created_at(), Some(9));
    }

    #[test]
    fn meta_merge_combines_two_responses_envelopes_field_by_field() {
        // Arrange
        let created = UpstreamMeta::from_responses_envelope(ResponsesEnvelope::of_created_at(9));
        let item = UpstreamMeta::from_responses_envelope(ResponsesEnvelope::of_message_item_id(
            "msg_1".into(),
        ));

        // Act
        let merged = created.merge(item);

        // Assert
        assert_eq!(merged.responses_message_item_id(), Some("msg_1"));
        assert_eq!(merged.responses_created_at(), Some(9));
        assert!(!merged.has_quota_family());
    }

    #[test]
    fn clearing_the_only_envelope_field_reports_it_empty() {
        // Arrange
        let mut fp_only = envelope(Some("fp_x"));
        let mut already_empty = OpenAiChatEnvelope::default();

        // Act
        let fp_only_empty = fp_only.clear_system_fingerprint();
        let already_empty_empty = already_empty.clear_system_fingerprint();

        // Assert
        assert!(fp_only_empty);
        assert_eq!(fp_only, OpenAiChatEnvelope::default());
        assert!(already_empty_empty);
    }

    #[test]
    fn clearing_the_fingerprint_drops_an_emptied_envelope_and_keeps_other_families() {
        let rows = [
            (
                "fingerprint only",
                UpstreamMeta::from_system_fingerprint("fp_x".into()),
                None,
            ),
            (
                "fingerprint and usage source",
                UpstreamMeta::from_system_fingerprint("fp_x".into()).merge(
                    UpstreamMeta::from_usage_input_source(UsageInputSource::ExplicitFinal),
                ),
                Some(UpstreamMeta::from_usage_input_source(
                    UsageInputSource::ExplicitFinal,
                )),
            ),
        ];
        for (name, meta, expected) in rows {
            // Act
            let cleared = meta.without_system_fingerprint();

            // Assert
            assert_eq!(cleared, expected, "{name}");
        }
    }

    #[test]
    fn merge_prefers_self_when_both_sides_carry_a_family() {
        // Arrange
        let mine = UpstreamMeta::from_opening_usage(opening(1));
        let theirs = UpstreamMeta::from_opening_usage(opening(2));

        // Act
        let merged = mine.merge(theirs);

        // Assert
        assert_eq!(merged.opening_usage.map(|o| o.input_tokens), Some(1));
    }

    #[test]
    fn a_usage_source_is_not_a_quota_family_and_survives_a_quota_merge() {
        // Arrange
        let source = UpstreamMeta::from_usage_input_source(UsageInputSource::ExplicitFinal);
        let codex = UpstreamMeta::from_codex(CodexQuota::default());

        // Act
        let merged = codex.clone().merge(source.clone());

        // Assert
        assert!(!source.has_quota_family());
        assert_eq!(merged.codex, codex.codex);
        assert_eq!(
            merged.usage_input_source,
            Some(UsageInputSource::ExplicitFinal)
        );
    }

    #[test]
    fn only_explicit_and_vendor_sources_are_terminal_evidence() {
        assert!(UsageInputSource::ExplicitFinal.is_terminal_evidence());
        assert!(UsageInputSource::VendorOpening.is_terminal_evidence());
        assert!(!UsageInputSource::ProxyOpening.is_terminal_evidence());
        assert!(!UsageInputSource::InterimCarry.is_terminal_evidence());
        assert!(!UsageInputSource::PartialFinal.is_terminal_evidence());
    }

    #[test]
    fn codex_quota_retains_all_named_fields_and_extras() {
        // Arrange
        let quota = CodexQuota {
            active_limit: Some("weekly".into()),
            primary_used_percent: Some("42.5".into()),
            primary_reset_at: Some("1754179200".into()),
            extras: vec![("secondary-used-percent".into(), "7".into())],
        };

        // Act
        let echoed = quota.clone();

        // Assert
        assert_eq!(echoed.active_limit.as_deref(), Some("weekly"));
        assert_eq!(echoed.primary_used_percent.as_deref(), Some("42.5"));
        assert_eq!(echoed.primary_reset_at.as_deref(), Some("1754179200"));
        assert_eq!(
            echoed.extras,
            vec![("secondary-used-percent".to_string(), "7".to_string())]
        );
        assert_eq!(echoed, quota);
    }

    #[test]
    fn renders_unknowns_only_for_a_carrier_stamped_with_the_render_dialect() {
        for render in IngressDialect::ALL {
            // Arrange
            let unstamped = UpstreamMeta::default();
            let rows = IngressDialect::ALL.map(|tag| {
                (
                    tag.label(),
                    UpstreamMeta::default().with_wire_dialect(tag),
                    tag == render,
                )
            });

            // Act + Assert
            assert!(!renders_unknowns(render, None), "{render:?}: no carrier");
            assert!(
                !renders_unknowns(render, Some(&unstamped)),
                "{render:?}: unstamped carrier"
            );
            for (tag, meta, expected) in rows {
                assert_eq!(
                    renders_unknowns(render, Some(&meta)),
                    expected,
                    "{render:?} render, {tag} tag"
                );
            }
        }
    }

    #[test]
    fn meta_merge_keeps_the_wire_dialect_from_either_side_preferring_self() {
        // Arrange
        let anthropic = UpstreamMeta::default().with_wire_dialect(IngressDialect::Anthropic);
        let responses = UpstreamMeta::from_responses_envelope(ResponsesEnvelope::of_created_at(1))
            .with_wire_dialect(IngressDialect::Responses);
        let quota = UpstreamMeta::from_codex(CodexQuota::default());

        // Act
        let tag_from_other = quota.clone().merge(anthropic.clone()).wire_dialect;
        let tag_from_self = anthropic.clone().merge(quota).wire_dialect;
        let both = anthropic.merge(responses).wire_dialect;

        // Assert
        assert_eq!(tag_from_other, Some(IngressDialect::Anthropic));
        assert_eq!(tag_from_self, Some(IngressDialect::Anthropic));
        assert_eq!(both, Some(IngressDialect::Anthropic));
    }

    #[test]
    fn meta_merge_keeps_the_converted_search_mark_from_either_side() {
        let marked = UpstreamMeta::default().with_converted_search();
        let quota = UpstreamMeta::from_codex(CodexQuota::default());

        assert!(quota.clone().merge(marked.clone()).converted_search());
        assert!(marked.merge(quota.clone()).converted_search());
        assert!(!quota.clone().merge(quota).converted_search());
    }

    fn envelope_extras(pairs: &[(&str, i64)]) -> ResponsesEnvelope {
        let mut envelope = ResponsesEnvelope::default();
        for (key, value) in pairs {
            envelope.extras.insert((*key).into(), Value::from(*value));
        }
        envelope
    }

    #[test]
    fn responses_envelope_merge_unites_extras_with_self_winning_a_shared_key() {
        // Arrange
        let mine = envelope_extras(&[("service_tier", 1), ("shared", 1)]);
        let theirs = envelope_extras(&[("background", 2), ("shared", 2)]);

        // Act
        let merged = mine.merge(theirs);

        // Assert
        assert_eq!(
            merged.extras,
            envelope_extras(&[("background", 2), ("service_tier", 1), ("shared", 1)]).extras
        );
    }
}
