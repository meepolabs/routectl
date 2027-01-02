//! OpenRouter-normalized request/response schema.
//!
//! Shape reference: <https://openrouter.ai/docs/guides/best-practices/reasoning-tokens>
//!
//! Key design choice: routectl's outward schema mirrors OpenRouter so
//! any client that speaks OpenRouter speaks routectl. Reasoning is first-class:
//! `reasoning` config in request, `reasoning_details` array in response.
//!
//! v0.4.0 extension: the canonical now carries Anthropic-shape
//! features (cache_control on every block, top-level system, anthropic_beta,
//! cache usage stats) so an Anthropic-in / Anthropic-out and Anthropic-in /
//! Bedrock-Invoke-out request round-trips losslessly. Typed `ContentPart`,
//! `SystemContent`, and `ToolDef` replace the earlier `Vec<Value>`
//! passthroughs. See `crate::content_part`, `crate::system_content`,
//! `crate::tool_def`, `crate::cache_control`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::cache_control::CacheControl;
use crate::content_part::ContentPart;
use crate::system_content::SystemContent;
use crate::tool_def::ToolDef;

/// Read a `null` member as an absent one, for a member whose type has no
/// `null` of its own. Goes with `#[serde(default)]` on every such member of
/// the Chat reply types: some hosts write `null` where others leave the
/// member out.
fn null_as_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// Deserialize the OpenAI `stop` field, which the spec allows as EITHER
/// a bare string (`"###"`) OR an array of strings (`["A","B"]`). serde's
/// derive only accepts the array shape, so a bare string would fail and
/// 400 the whole request before any egress sees it. Normalizes both to
/// `Option<Vec<String>>`: a string becomes a one-element vec, an array
/// passes through, and absent/null stays `None`.
fn deserialize_stop<'de, D>(deserializer: D) -> std::result::Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrVec {
        One(String),
        Many(Vec<String>),
    }

    let opt = Option::<StringOrVec>::deserialize(deserializer)?;
    Ok(opt.map(|v| match v {
        StringOrVec::One(s) => vec![s],
        StringOrVec::Many(many) => many,
    }))
}

/// The canonical (OpenRouter-normalized) chat completion request. Every
/// ingress parses into this shape and every egress reads from it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatRequest {
    /// Target model identifier (alias or provider-native id).
    pub model: String,
    /// Conversation turns in order.
    ///
    /// Held behind `Arc<[Message]>` so the per-chain-entry `req.clone()`
    /// on the dispatch path is O(1) (a refcount bump), not a deep copy of
    /// every message body. Contract:
    /// 1. Cloning a `ChatRequest` shares this buffer; it does not copy it.
    /// 2. `Arc::make_mut(&mut req.messages)` is THE copy-on-write seam for
    ///    every in-place mutation. It pays one body copy only when the
    ///    buffer is shared (refcount > 1), keeping other clones pristine.
    ///    Mutate through `make_mut` exclusively.
    /// 3. Never reassign a freshly rebuilt `Arc::from(vec)` where a
    ///    `make_mut` edit is intended: doing so silently breaks the CoW
    ///    seam and forces an allocation on every call.
    pub messages: Arc<[Message]>,

    /// Top-level system prompt. Anthropic accepts a flat string or an
    /// array of typed text blocks with per-block `cache_control`. The
    /// OpenAI ingress lifts `Role::System` messages into this field at
    /// parse time; egresses read it directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<SystemContent>,

    /// Sampling temperature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Nucleus-sampling probability mass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    /// Maximum tokens to generate in the completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// OpenAI accepts `stop` as EITHER a bare string OR an array of
    /// strings; a bare string would otherwise serde-fail and 400 the
    /// whole request at the ingress. `deserialize_stop` normalizes both
    /// to `Vec<String>`. Serializes back out as an array (unchanged
    /// wire-out for the array form).
    #[serde(
        default,
        deserialize_with = "deserialize_stop",
        skip_serializing_if = "Option::is_none"
    )]
    pub stop: Option<Vec<String>>,
    /// Whether to stream the response as SSE chunks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// Number of completions to generate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    /// Sampling seed for reproducible outputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Whether to return token log-probabilities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logprobs: Option<bool>,
    /// Number of top alternatives to return per token when `logprobs` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_logprobs: Option<u32>,
    /// Per-token bias map applied to sampling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logit_bias: Option<Value>,
    /// Presence penalty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    /// Frequency penalty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    /// Opaque end-user identifier forwarded upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,

    /// Tool definitions. Typed `ToolDef::Custom` for caller-executed
    /// functions in every wire form, an OpenAI Chat function included (with
    /// `cache_control`, `defer_loading`, `strict`); `ToolDef::Other(Value)`
    /// for tool kinds routectl does not model, such as Anthropic builtins,
    /// hosted tools, and any future shape (passthrough).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ToolDef>>,
    /// Tool-selection directive, passed through verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    /// Structured-output directive in the OpenAI Chat-Completions shape:
    /// `{"type":"json_schema","json_schema":{"schema":{...},"name"?,
    /// "strict"?}}`, `{"type":"json_object"}`, or `{"type":"text"}`. The
    /// `json_schema` member is NESTED -- flat variants of the same
    /// directive (the shape the Responses wire spells) are normalized into
    /// it at the ingress, so this slot carries one shape whatever dialect
    /// produced it. An unrecognized tag rides through verbatim; each egress
    /// owns its own representability decision for it.
    ///
    /// Direction of travel: the openai and anthropic ingresses receive this
    /// shape natively (their wire spells it nested), and the Responses
    /// ingress normalizes its flat wire form into it. A NEW ingress whose
    /// dialect spells the directive differently MUST normalize at the
    /// producer. Every egress reads OUT of it (openai-responses flattens it back,
    /// anthropic-shape egresses map it onto `output_config.format`, gemini
    /// onto `responseMimeType`/`responseSchema`, openai-compat serializes
    /// it verbatim). An egress that serializes the slot without reading it
    /// depends on that normalization, so a producer emitting any other
    /// shape ships it straight onto the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,

    /// Top-level cache breakpoint (auto-cache mode). Counts toward the
    /// 4-breakpoint cap. Anthropic-only; egresses without prompt caching
    /// drop with a `tracing::warn!`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,

    /// Body-level Anthropic beta flags (e.g. `context-1m-2025-08-07`).
    /// Egresses to Anthropic-shape upstreams (Anthropic API,
    /// Bedrock-Invoke) merge this into the body's `anthropic_beta` array.
    /// Distinct from the `anthropic-beta` HTTP header which is configured
    /// per provider via `extra_headers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anthropic_beta: Vec<String>,

    /// Unified reasoning controls. Translated per-provider in `Provider::normalize_request`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningConfig>,

    /// Server-side chat-template kwargs (vLLM, DashScope, some NIM endpoints).
    /// Forwarded as-is to providers that accept them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_template_kwargs: Option<Value>,

    /// Long-tail provider knobs we don't normalize. Merged into upstream body verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_extras: Option<Value>,

    /// Transport-internal carrier for resolved-model knobs that the
    /// dispatch layer hands to the egress without bouncing through the
    /// wire. Never serialized -- `#[serde(skip)]` keeps the field
    /// invisible to TOML/JSON.
    ///
    /// Despite the "transport-internal" framing, this also ferries
    /// resolved per-model values (the openai-compat reasoning_dialect +
    /// history_reasoning, merged header_extras, the output ceiling). It is
    /// not just opaque transport state.
    /// The router populates it from `ResolvedModel` right before calling
    /// `provider.complete(req)` / `provider.stream(req)` so the
    /// `Provider` trait signature stays stable across all five concrete
    /// providers. The reasoning_dialect + history_reasoning knobs moved
    /// from `[providers.X]` to `[models.X]` in v0.6.0; future per-model
    /// transport knobs land here too.
    #[serde(skip)]
    pub routectl_internal: RoutectlInternal,
}

/// Which ingress dialect produced this canonical request. `Library`
/// is the default for consumers that construct a `ChatRequest`
/// directly (no ingress in the loop).
///
/// Also a forwarding-policy input, not only observability: the anthropic-api,
/// Bedrock (Invoke and the Converse bag), openai-compat and Gemini egresses
/// forward client `provider_extras` only for `Library` and for the ingress
/// whose dialect they speak (Anthropic for anthropic-api and Bedrock; Chat
/// Completions for openai-compat; none for Gemini). On those egresses every
/// other variant -- including any added later -- forwards only the
/// operator's `RoutectlInternal::operator_payload_extras`. A new variant
/// that should forward client extras somewhere needs its own arm there.
/// The OpenAI Responses egress is the exception: it forwards a fixed
/// allowlist of keys from the merged extras whatever their source, except
/// the two prompt-cache fields, which it forwards only for the Responses
/// ingress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RequestProvenance {
    /// Constructed directly, with no ingress in the loop.
    #[default]
    Library,
    /// Parsed by the Anthropic ingress.
    AnthropicIngress,
    /// Parsed by the OpenAI Chat Completions ingress.
    OpenaiIngress,
    /// Parsed by the OpenAI Responses ingress.
    ResponsesIngress,
}

/// Which spelling a Chat Completions client used for one assistant turn's
/// prior-turn reasoning. The Chat ingress folds both spellings onto
/// [`Message::reasoning`], so its per-message record of these is the only
/// place the client's own key survives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChatReasoningKey {
    /// The turn carried `reasoning` only.
    Reasoning,
    /// The turn carried `reasoning_content` only.
    ReasoningContent,
    /// The turn carried both keys, each non-null.
    Both,
}

impl ChatReasoningKey {
    /// The wire key or keys the turn carried its reasoning under.
    #[must_use]
    pub const fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Reasoning => &["reasoning"],
            Self::ReasoningContent => &["reasoning_content"],
            Self::Both => &["reasoning", "reasoning_content"],
        }
    }
}

/// One preserved Responses `input[]` item plus the number of MODELED
/// (non-passthrough) input items that preceded it in the inbound array.
/// With the entry's rank among the preserved items this gives the item's
/// index in the client's `input[]`. The Responses egress splices each entry
/// back in at that place among the items it emits, so a preserved
/// codex-only item keeps its original conversation position instead of
/// being shoved to the tail.
#[derive(Debug, Clone)]
pub struct ResponsesPassthroughItem {
    /// Count of modeled input items that appeared before this one in the
    /// inbound `input[]` array (the "modeled-prefix index").
    pub modeled_prefix: usize,
    /// The unmodeled Responses item, forwarded verbatim.
    pub item: Value,
}

/// What the OpenAI Responses ingress did with the client's
/// `type:"namespace"` tool containers. Their members are flattened into
/// `ChatRequest.tools` under their bare names so every egress declares them;
/// this record lets a same-dialect Responses egress send the containers
/// back as written instead of declaring each member a second time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResponsesNamespaces {
    /// Bare name of every flattened member -> the namespace it came from.
    /// A member whose name collides is absent.
    pub members: std::collections::BTreeMap<String, String>,
    /// Flattened members that carry no name (hosted tools).
    pub unnamed_members: Vec<ResponsesUnnamedMember>,
    /// Containers from the top-level `tools` array, in inbound order. The
    /// `additional_tools` input item carries its own containers and is
    /// replayed whole, so none of its containers appear here.
    pub containers: Vec<ResponsesNamespaceContainer>,
    /// Members left unflattened because their name clashed with a flat
    /// tool or with a member of another container.
    pub collisions: Vec<ResponsesNamespaceCollision>,
}

/// A flattened member with no name (a hosted tool). A flat tool may be
/// value-identical to it, so it is identified by its place among the
/// value-identical entries of `ChatRequest.tools`, not by value alone. Not
/// by raw index either: the router's capability strip removes tools by
/// type, which shifts indices but keeps the relative order of identical
/// values (it removes all of them or none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesUnnamedMember {
    /// How many `ToolDef::Other` entries equal to `raw` precede this member
    /// in `ChatRequest.tools`.
    pub occurrence: usize,
    /// The member as the client sent it.
    pub raw: Value,
}

/// One top-level `tools[]` namespace container, verbatim, with its index
/// in the inbound array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesNamespaceContainer {
    /// Position of the container in the inbound top-level `tools` array.
    pub index: usize,
    /// The container as the client sent it.
    pub raw: Value,
}

/// A namespace member kept out of `ChatRequest.tools` because its bare
/// name is declared more than once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesNamespaceCollision {
    /// The container's name.
    pub namespace: String,
    /// The member's bare name.
    pub tool: String,
}

/// The members of the client's `function_call` and `reasoning` input items
/// that canonical does not model, each item's members keyed by the wire
/// identity the Responses egress emits that item under. Canonical folds a
/// `function_call` into a `tool_calls` entry and a `reasoning` item into
/// `reasoning_details`, both of which other egresses serialize, so the
/// members live here, where only the Responses egress reads them.
///
/// A key the egress no longer emits (the router dropped the call, or the
/// reasoning item ships without its id) leaves its entry unemitted; it can
/// never land on another item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResponsesInputItemMembers {
    /// `function_call` item members, keyed by the item's `call_id` as the
    /// client wrote it (its `id` when it sent no `call_id`).
    pub function_call: std::collections::BTreeMap<String, ResponsesItemMemberEntry>,
    /// `reasoning` item members, keyed by the item `id`.
    pub reasoning: std::collections::BTreeMap<String, ResponsesItemMemberEntry>,
    /// Members of an item with no identity to emit them under: a
    /// `reasoning` item with no `id`, a `function_call` with neither
    /// `call_id` nor `id`, or a later item repeating a key already taken.
    pub unkeyed: Vec<ResponsesItemMemberEntry>,
}

impl ResponsesInputItemMembers {
    /// True when no item carries a member.
    pub fn is_empty(&self) -> bool {
        self.function_call.is_empty() && self.reasoning.is_empty() && self.unkeyed.is_empty()
    }

    /// Every entry, keyed or not.
    pub fn entries(&self) -> impl Iterator<Item = &ResponsesItemMemberEntry> {
        self.function_call
            .values()
            .chain(self.reasoning.values())
            .chain(&self.unkeyed)
    }
}

/// One client input item's unmodeled members and where the item sat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesItemMemberEntry {
    /// JSON pointer to the item in the client's body (for example
    /// `/input/3`), which an egress that cannot emit a member declares it
    /// removed under.
    pub client_pointer: String,
    /// The item's members, minus every member the item's canonical form
    /// models.
    pub members: Map<String, Value>,
}

/// The client `input[]` items one canonical message was built from, in the
/// client's order. An assistant turn folds its reasoning, message and call
/// items into separate fields that keep no order between them; the
/// Responses egress reads the order here. The identities let a reader tell
/// which items are still there after the message changed.
#[derive(Debug, Clone)]
pub struct ResponsesTurnItems {
    /// Role of the message the items were folded into.
    pub role: Role,
    /// The items, by ascending `index`. An item that left nothing in the
    /// message (a `reasoning` item with no content) is absent.
    pub items: Vec<ResponsesTurnItem>,
}

/// One client `input[]` item held by a canonical message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesTurnItem {
    /// Position of the item in the client's `input[]`.
    pub index: usize,
    /// What the item is, and how to find it in the message.
    pub kind: ResponsesTurnItemKind,
}

/// The kind and identity of a [`ResponsesTurnItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponsesTurnItemKind {
    /// A `message` item: the message's content.
    Message,
    /// A `function_call_output` item: the message's content. Canonical holds
    /// a list of one plain text as text and an empty list as null, so only
    /// `is_list` tells them from a string.
    ToolOutput {
        /// Whether the client sent `output` as a list.
        is_list: bool,
    },
    /// A `reasoning` item: `details` consecutive `reasoning_details`
    /// entries, each carrying `id`.
    Reasoning {
        /// The item's `id`.
        id: Option<String>,
        /// How many entries the item became.
        details: usize,
    },
    /// A `function_call` item: the `tool_calls` entry with this `id`, empty
    /// when the client sent none.
    FunctionCall {
        /// The entry's `id`.
        call_id: String,
    },
}

/// One per-block Responses `prompt_cache_breakpoint` the client sent,
/// recorded by the Responses ingress so a same-dialect Responses egress can
/// put it back on the `input_text` part it came from. The canonical content
/// part never carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesCacheBreakpoint {
    /// 0-based position of the block in the request's text-block stream,
    /// counted after in-array system/developer messages are lifted into
    /// `system`: a non-empty flat-text content counts one, and so does each
    /// non-empty text part, on user, system and unrecognized-role messages;
    /// assistant and tool messages count none. `None` when the block was
    /// lifted into `system` or sits where no breakpoint can ride (an
    /// assistant or tool turn, a non-text block, an empty text).
    pub ordinal: Option<usize>,
    /// Hex SHA-256 of the block's text, so a reader can tell whether the
    /// block at `ordinal` still holds the text the client marked.
    pub text_digest: String,
    /// The `prompt_cache_breakpoint` value, verbatim.
    pub value: Value,
    /// JSON pointer to the block in the client's body (for example
    /// `/input/0/content/0`).
    pub client_pointer: String,
}

/// Transport-internal carrier for resolved-model values the dispatch
/// layer hands to the egress without bouncing through the wire. In
/// practice it carries resolved per-model values (reasoning dialect,
/// history-reasoning policy, merged header_extras, the output ceiling)
/// alongside any pure-transport state. See
/// `ChatRequest::routectl_internal` for the contract.
///
/// The router's `apply_layered_overlays` rebuilds this carrier from
/// `Default` on every attempt, right before dispatch, carrying the
/// ingress-captured fields across. `max_output_tokens` is the
/// `[models.X]` value, lowered by a learned ceiling at dispatch. The
/// egress reads each field directly off this
/// struct, so the fields are flat (no shared sub-struct) by design.
///
/// Library consumers constructing a `ChatRequest` directly never set the
/// carrier, so each field's `Default` must be correct for a request the
/// router never touched: an `Option` is `None` (the egress falls back to
/// its own `self.cfg.*` value), a collection is empty, a flag is false,
/// and `max_output_tokens` is the `0` sentinel.
///
/// The whole carrier is `#[serde(skip)]` on `ChatRequest`, so NO field
/// here ever reaches a wire, a config file, or a persisted body -- that
/// holds for the resolved-knob fields and equally for the inbound capture
/// fields (`claude_code_headers`, `stainless_headers`,
/// `responses_input_passthrough`, `responses_cache_breakpoints`,
/// `responses_namespaces`, `responses_developer_turns`,
/// `responses_item_members`, `responses_item_order`,
/// `responses_thinking_left_out`, `inbound_session_key`,
/// `inbound_session_key_derived`, `forwarded_bearer`, `provenance`, `anthropic_thinking_display`,
/// `anthropic_thinking`, `chat_reasoning_keys`, `chat_reasoning_value_conflict`,
/// `chat_message_indices`, `chat_search_offered`), which
/// egresses read and re-emit deliberately rather than by serialization.
/// The same holds for `withheld_betas` and `search_results_as_json`, which the
/// router sets, the per-attempt
/// `translation_report`, `beta_assembly` and `wire_tap` slots, which only
/// providers write into, the wire-check carriage (`ingress_wire`, `declared_edits`),
/// the egress-local `claude_search_at`, and the per-request `observation` slot.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct RoutectlInternal {
    /// Per-model openai-compat reasoning dialect. `None` means the
    /// egress should fall back to its own `OpenAiCompatConfig`-side
    /// default (today: `ReasoningDialect::OpenAi`).
    pub reasoning_dialect: Option<crate::reasoning_dialect::ReasoningDialect>,
    /// Per-model openai-compat history-reasoning policy. `None` means
    /// fall back to the egress's own default.
    pub history_reasoning: Option<crate::reasoning_dialect::HistoryReasoning>,
    /// Merged header_extras map (provider + model, model-wins on key
    /// collision). The dispatch layer composes this and hands it to
    /// the egress; the egress's `build_headers` reads from here instead
    /// of `self.cfg.header_extras` so per-model headers reach the wire.
    /// `None` means the router was not in the loop (library consumer);
    /// the egress should fall back to its own `self.cfg.header_extras`.
    ///
    /// `anthropic-beta` is intentionally NOT in this map -- it rides on
    /// the canonical `ChatRequest.anthropic_beta` field and is composed
    /// from THREE sources (ingress lift + provider + model) by the
    /// dispatch layer. Keeping it out of `header_extras` here prevents
    /// double-handling by the Anthropic-API egress.
    pub header_extras: Option<std::collections::BTreeMap<String, String>>,
    /// Inbound `X-Claude-Code-*` headers captured by the Anthropic
    /// ingress (any header whose name, case-insensitive, starts with
    /// `x-claude-code-`). The Anthropic-API egress merges these into
    /// the outbound request for gateway cost attribution per the
    /// llm-gateway docs at <https://code.claude.com/docs/en/llm-gateway>.
    /// Other egresses ignore this. Order-preserving so multiple
    /// `X-Claude-Code-Agent-Id` headers (if a future shape ships them)
    /// are sent in inbound order. Empty when no matching headers were
    /// supplied; non-Anthropic ingresses (openai-compat) leave it empty.
    pub claude_code_headers: Vec<(String, String)>,

    /// Inbound `x-stainless-*` SDK fingerprint headers captured on the
    /// forwarded (pure-proxy) leg ONLY -- gated identically to
    /// [`Self::forwarded_bearer`] (the process's MITM seam nonce matches
    /// the inbound seam header AND a forwarded-credential provider is
    /// configured on the router). On that leg the Anthropic-API egress
    /// presents the CLIENT's real identity, so these client-supplied
    /// Stainless headers OVERRIDE routectl's minted cloak fingerprint
    /// (`default_claude_code_identity_headers`) on the outbound request.
    ///
    /// Deliberately a SEPARATE carrier from [`Self::claude_code_headers`]:
    /// that field is contractually `x-claude-code-*`-only (the egress
    /// iterates it as claude-code headers and the cloak `is_non_cc`
    /// heuristic scans it for `x-claude-code-session-id`), so overloading
    /// it would break those consumers. These are NON-secret SDK
    /// fingerprint values, so a plain `Vec` (no redacting wrapper) is
    /// correct. Order-preserving. Empty in own mode and for every
    /// non-forwarded path, keeping the carrier byte-identical to the
    /// pre-passthrough behavior.
    pub stainless_headers: Vec<(String, String)>,
    /// The per-model output ceiling the router resolves on every egress:
    /// the `[models.X]` value, lowered by a learned ceiling. Consumed by the Anthropic-shape egresses (anthropic-api,
    /// bedrock-invoke) as the wire `max_tokens` when the client sent none,
    /// and by Converse's legacy thinking window, which fits a budget under
    /// it. Converse sends no `max_tokens` the client did not
    /// (good-translator principle: do not inject where the upstream
    /// already handles it).
    ///
    /// Sentinel `0` means no ceiling is configured; a consumer then falls
    /// through to its hardcoded baseline (64000). A client value always
    /// wins.
    pub max_output_tokens: u32,

    /// Whether this attempt's egress sends `max_tokens` when the client
    /// sent none, filling it from [`Self::max_output_tokens`]. Set by the
    /// router per target; false on an egress that forwards omission.
    pub fills_max_tokens: bool,
    /// The client turned reasoning off, and the "none" that says so was
    /// replaced by a level or left out because the target refuses it. The
    /// egress then adds nothing that asks for reasoning.
    pub reasoning_off_repaired: bool,

    /// The `budget_tokens` in [`Self::anthropic_thinking`] was composed by the
    /// router for this attempt's output limit, so it follows that limit when
    /// it is lowered. False for a budget the client sent and for one raised to
    /// a minimum the target named. Starts false on every target.
    pub thinking_budget_composed: bool,

    /// The egress this attempt is sent with, for a reader that must know what
    /// its body will carry. Set by the router per target; `None` before a
    /// target is chosen, and for a caller that never sets it.
    pub egress: Option<crate::wire_check::EgressKind>,

    /// Operator-configured `anthropic-beta` flags composed by the
    /// dispatch layer from provider `header_extras["anthropic-beta"]`
    /// plus model `header_extras["anthropic-beta"]` -- the
    /// client/ingress-supplied betas are deliberately excluded.
    ///
    /// Invariant: operator betas always ship. An operator who pins a beta
    /// in config has already opted in, so the Anthropic-API egress unions
    /// these as a floor after the client-supplied set, even when the
    /// client set does not carry them.
    ///
    /// Empty for library consumers that construct a `ChatRequest`
    /// without the router; in that path the egress's own
    /// `cfg.header_extras` provider floor is the only operator source.
    pub operator_betas: Vec<String>,

    /// Operator-configured payload extras composed by the dispatch layer
    /// from provider + model `payload_extras` (deep-merged, model wins),
    /// EXCLUDING the ingress forward-compat sweep. `ChatRequest.provider_extras`
    /// carries the full union; an egress that withholds a client-sourced key
    /// reads this to restore the operator's own value for it, and the Gemini
    /// egress forwards only this layer for a request an ingress produced.
    ///
    /// `None` when neither layer configured payload extras, and for library
    /// consumers that construct a `ChatRequest` without the router.
    ///
    /// `Arc` so the once-per-attempt clone is a refcount bump.
    pub operator_payload_extras: Option<std::sync::Arc<serde_json::Value>>,

    /// Whether the ORIGINATING request presented a genuine Claude Code
    /// session capture, as a single bit.
    ///
    /// Exists for one reader: a background probe rebuilds its own
    /// `ChatRequest` rather than resending the admitted one, so it does not
    /// carry `claude_code_headers` -- and the Anthropic-API egress's
    /// `is_non_cc` decision (which gates the Claude-Code beta floor and the
    /// identity cloak) keys on the PRESENCE of an `x-claude-code-session-id`
    /// capture. Without this bit a probe built from a genuine-CC request
    /// would be classified non-CC and receive the floor the admitted request
    /// suppressed, so its beta header would differ from the one under test.
    ///
    /// A BIT rather than the headers themselves, deliberately: the session id
    /// is a correlation identifier, and a background scheduler retaining it
    /// across an arbitrary queueing delay would put it somewhere it is
    /// neither needed nor expected. Presence is the whole of what `is_non_cc`
    /// reads, so presence is all that is kept.
    ///
    /// `None` means "not stated" -- every ingress and library consumer leaves
    /// it unset, and the egress then falls back to scanning
    /// `claude_code_headers` exactly as before. Only the probe path sets it.
    pub originating_claude_code_session: Option<bool>,

    /// Whether this request is a BACKGROUND PROBE routectl built for itself
    /// rather than traffic a client sent.
    ///
    /// The Claude-Code classification has three consumers, and a probe wants
    /// two of them but not the third:
    ///
    /// - the beta floor and the cloak BODY transform are behavior. A probe
    ///   exists to reproduce the wire shape the admitted request was about to
    ///   send, so it must be classified and cloaked identically -- otherwise
    ///   it asks its question under a different envelope than the one under
    ///   test;
    /// - the classification CENSUS is measurement of client traffic. It exists
    ///   so an operator can see the genuine-CC / non-CC ratio move, which is
    ///   how a Claude Code update that stops sending the session header is
    ///   detected at all. A background probe is not a client request, and
    ///   counting it would move that ratio by an amount proportional to probe
    ///   scheduling rather than to anything a client did.
    ///
    /// So this bit does not change WHAT is sent -- it only excludes the
    /// request from the census. Default `false`: every ingress and library
    /// consumer is client traffic and is counted.
    pub background_probe: bool,

    /// Whether the caller logs a 429 of this attempt itself, once it knows
    /// if another target served the request. The egress then writes its own
    /// line for status 429 at DEBUG instead of WARN; every other status is
    /// unaffected. The router's fallback walk sets it on each attempt.
    /// Default `false`: a caller that does not report the 429 keeps the
    /// egress's WARN.
    pub caller_logs_rate_limit: bool,

    /// Which ingress dialect produced this canonical request. Set by the
    /// ingress adapter at parse time; defaults to `Library` for consumers
    /// that build a `ChatRequest` directly (no ingress in the loop).
    /// Never serialized to any upstream; it does select which extras layer
    /// the Gemini egress forwards (see [`RequestProvenance`]).
    pub provenance: RequestProvenance,

    /// Responses `input[]` items whose `type` this hub does not model,
    /// captured verbatim by the OpenAI Responses ingress. The OpenAI
    /// Responses egress re-emits each entry unchanged so a codex
    /// multi-turn conversation round-trips its native item kinds
    /// (`local_shell_call`, `custom_tool_call(_output)`,
    /// `tool_search_call`, `agent_message`, ...) instead of losing them
    /// on replay. This is the item-level analogue of
    /// `ContentPart::Other`, which preserves unmodeled CONTENT blocks.
    ///
    /// Preserve-and-passthrough only: ONLY the Responses egress sends
    /// these, the raw JSON verbatim -- no cross-dialect translation. Every
    /// other egress reads the field only to count the freeform tools, calls
    /// and results it leaves out ([`crate::tool_def::FreeformLoss`]), so a
    /// codex-only kind never corrupts a non-Responses upstream body.
    /// Each entry carries the count of MODELED input items that preceded
    /// it inbound (`modeled_prefix`), so the egress splices it back into
    /// its original conversation position instead of appending every
    /// preserved item to the tail. Like `claude_code_headers` this is
    /// inbound-request data, not a per-model knob; empty for library
    /// consumers and for every non-Responses ingress.
    pub responses_input_passthrough: Vec<ResponsesPassthroughItem>,

    /// Per-block `prompt_cache_breakpoint` values the OpenAI Responses
    /// ingress found on the client's content blocks, in input order. Only
    /// the Responses egress reads them; every other egress ignores the
    /// field. Inbound-request data like `responses_input_passthrough`;
    /// empty for library consumers and for every non-Responses ingress.
    pub responses_cache_breakpoints: Vec<ResponsesCacheBreakpoint>,

    /// Namespace containers the OpenAI Responses ingress flattened into
    /// `ChatRequest.tools`. Read by the Responses egress (to send the
    /// containers back) and by the Responses ingress's response render (to
    /// stamp `namespace` on returned calls to a member), so any context that
    /// renders a response for this request must carry it. Empty for library
    /// consumers and for every non-Responses ingress.
    pub responses_namespaces: ResponsesNamespaces,

    /// Indices into `ChatRequest.messages` of the system turns the OpenAI
    /// Responses ingress built from a `developer` item and kept in place,
    /// ascending. Canonical has no developer role, so only this record lets
    /// the Responses egress send such a turn back with the role the client
    /// wrote. Every other egress ignores it. Empty for library consumers
    /// and for every non-Responses ingress.
    pub responses_developer_turns: Vec<usize>,

    /// Unmodeled members of the client's `function_call` and `reasoning`
    /// input items, captured by the OpenAI Responses ingress. Only the
    /// Responses egress emits them, onto the item it sends under the same
    /// identity; a translation egress declares them removed. Empty for
    /// library consumers and for every non-Responses ingress.
    pub responses_item_members: ResponsesInputItemMembers,

    /// The client `input[]` items each entry of `ChatRequest.messages` was
    /// built from, recorded by the OpenAI Responses ingress, one entry per
    /// message. Only the Responses egress reads it, to emit each turn's
    /// items in the client's order and a listed tool output as a list; it
    /// ignores a record that no longer matches the messages. Empty for
    /// library consumers and for every non-Responses ingress.
    pub responses_item_order: Vec<ResponsesTurnItems>,

    /// The OpenAI Responses ingress left Claude thinking out of the client's
    /// history because a web search stood before it in its turn. Read once,
    /// before dispatch, to count the loss on the request's `observation`.
    pub responses_thinking_left_out: bool,

    /// INBOUND per-conversation key captured by EVERY ingress dialect from
    /// a HEADER candidate first, a BODY candidate second. The Anthropic
    /// ingress reads the `x-claude-code-session-id` header, falling back to
    /// body `metadata.session_id`. The OpenAI chat-completions and Responses
    /// ingresses read a curated allowlist of session headers -- the
    /// `OPENAI_SESSION_HEADERS` const in the CLI crate's
    /// `ingress::session_key` module is the single source of truth for that
    /// membership and its precedence order -- falling back to the body's
    /// top-level `prompt_cache_key`. The shared `resolve_session_key` in
    /// that module owns the tail of the resolution (trim, empty-as-absent,
    /// header-over-body precedence, the length bound, and the conflict
    /// WARN), so the dialects cannot drift apart on it.
    ///
    /// This is the CANONICAL inbound session identity: both the usage
    /// ledger's `UsageRecord.session_id` column (`build_usage_draft` reads
    /// this field directly) and the router's sticky pin key on this SAME
    /// value. A session identified only via a body fallback (no header)
    /// therefore still gets a durable ledger row -- there is no separate,
    /// header-only derivation to drift out of sync with this one.
    ///
    /// CAVEAT for every consumer: the field carries NO provenance, and not
    /// every source means the same thing. A header-derived key is a real
    /// per-conversation id. A `prompt_cache_key`-derived key is OpenAI's
    /// CACHE-PARTITION value and is NOT a guarantee of per-conversation
    /// uniqueness: a client that sets it to a stable per-user value (the
    /// natural cache-affinity choice) collapses all of that user's
    /// conversations onto one key. Treat the value as an opaque grouping
    /// key; never assume one key means exactly one conversation.
    ///
    /// Do NOT confuse this with the OUTBOUND per-credential
    /// `ClaudeCodeIdentity::session_id` value minted in
    /// `crates/routectl-providers/src/anthropic_api/cloak.rs` and stamped
    /// on the egress request: that one is stable for the provider's life
    /// (identical across every conversation on a seat) and is NOT a usable
    /// per-conversation key.
    ///
    /// `None` when the request carried no recognized identity source in
    /// either position, and for library consumers. Never serialized to any
    /// upstream (it rides on `routectl_internal`, which is
    /// `#[serde(skip)]`). Must not be logged raw.
    pub inbound_session_key: Option<String>,

    /// True only when [`Self::inbound_session_key`] is `Some` and routectl
    /// derived it from the conversation's opening because the client sent
    /// no conversation id. Set only by that derivation at request arrival.
    ///
    /// Two readers treat a derived key as no key: the prefix rewrite
    /// detector (two conversations with the same opening share a derived
    /// key, and interleaving them would read as rewrites) and the
    /// forwarded-auth WARN's client-session field. Every other reader uses
    /// the key as a key. Never serialized, never logged.
    pub inbound_session_key_derived: bool,

    /// INBOUND first-party bearer token captured for opt-in passthrough
    /// to the upstream. Wrapped in [`ForwardedBearer`] so the token is
    /// never printed by this struct's derived `Debug`.
    ///
    /// `None` when no first-party bearer was captured (non-passthrough
    /// paths and library consumers). Never serialized upstream (it rides
    /// on `routectl_internal`, which is `#[serde(skip)]`), never logged
    /// raw -- read it only via [`ForwardedBearer::expose`].
    pub forwarded_bearer: Option<ForwardedBearer>,

    /// INBOUND Anthropic `thinking.display` value captured verbatim as the
    /// client sent it. Single writer: the Anthropic ingress. Single reader:
    /// the thinking composer in the Anthropic-API egress, which re-emits the
    /// string unchanged instead of reconstructing it from the canonical
    /// boolean [`ReasoningConfig::exclude`].
    ///
    /// The canonical boolean models only the two values this hub
    /// understands, so any third value Anthropic adds would be lost in
    /// translation. This carrier keeps the original string alongside the
    /// boolean so an Anthropic-to-Anthropic request forwards a vocabulary
    /// this hub does not model.
    ///
    /// `None` for every other ingress, for library consumers, and when the
    /// inbound request carried no `thinking.display`.
    pub anthropic_thinking_display: Option<String>,

    /// INBOUND Anthropic `thinking` object as the client sent it, minus
    /// `display` (which stays in [`Self::anthropic_thinking_display`]).
    /// Single writer: the Anthropic ingress.
    ///
    /// The canonical [`ReasoningConfig`] cannot tell adaptive from enabled
    /// without a budget, cannot hold unknown thinking types or extra keys,
    /// and cannot say the client sent no thinking at all. Readers that
    /// emit or check an Anthropic-shape `thinking` read this carrier rather
    /// than re-deriving the shape from [`ReasoningConfig`].
    pub anthropic_thinking: AnthropicThinking,

    /// Client-lifted `anthropic-beta` flags the router decided this
    /// provider must not send. A provider removes these from the outbound
    /// beta set before emitting. Empty for library consumers.
    ///
    /// `Arc<[String]>` so the once-per-attempt carrier clone is a refcount
    /// bump; the empty default allocates nothing.
    pub withheld_betas: std::sync::Arc<[String]>,

    /// Whether the Bedrock Converse egress sends the search results inside
    /// tool results as JSON data instead of its own block for them. Set by the
    /// router on one attempt, for a target that refuses the block.
    pub search_results_as_json: bool,

    /// Slot where an egress records the tools it withheld or refused to
    /// translate on this attempt; the router reads it after the call. `None`
    /// means nobody is listening and the egress records nothing.
    pub translation_report: Option<crate::translation_report::TranslationReport>,

    /// Slot where an anthropic-vocabulary egress records the beta floor and
    /// body-implied beta set it computed while assembling this attempt; the
    /// router reads it after the call. `None` means nobody is listening and
    /// the egress records nothing.
    pub beta_assembly: Option<crate::beta_assembly_report::BetaAssemblyReport>,

    /// The request body exactly as the client sent it, captured once by the
    /// ingress after parsing. `None` for library consumers.
    pub ingress_wire: Option<crate::wire_check::IngressWire>,

    /// Body edits the ingress and router declared for this attempt.
    pub declared_edits: Vec<crate::wire_check::DeclaredEdit>,

    /// Slot where an egress deposits the body it sent and declares the
    /// edits it made on this attempt; the router reads it after the call.
    /// `None` means nobody is listening and the egress records nothing.
    pub wire_tap: Option<crate::wire_check::WireTap>,

    /// Request-owned observation slot the ingress creates and keeps a clone
    /// of; the router and providers bump it as they serve the request. Unlike
    /// the per-attempt slots it is carried across every fallback hop. `None`
    /// means nobody is listening (a library caller) and nothing is recorded.
    pub observation: Option<crate::request_observation::RequestObservation>,

    /// The first tool call / tool result pairing rule the request's
    /// transcript breaks, recorded once by the router before the chain walk.
    /// The transcript itself is forwarded unchanged; this fact says an
    /// upstream rejection of the request may be about the transcript rather
    /// than anything a target lacks, so it must not be learned from. `None`
    /// when the transcript is correctly paired, and for library consumers.
    pub transcript_defect: Option<crate::tool_pairing::ToolPairingDefect>,

    /// The reasoning key the Chat client wrote on each of its messages, by
    /// client index (see [`Self::chat_message_indices`]), recorded by the
    /// Chat ingress before it folds both spellings onto
    /// [`Message::reasoning`]. An entry is `None` for a message that carried
    /// no non-null reasoning and for every non-assistant message. Empty for
    /// every other ingress and for library consumers.
    pub chat_reasoning_keys: Vec<Option<ChatReasoningKey>>,

    /// True when at least one assistant turn carried both reasoning keys
    /// with different non-null values; canonical keeps the `reasoning`
    /// value. Set only by the Chat ingress.
    pub chat_reasoning_value_conflict: bool,

    /// The client's index of each entry of [`ChatRequest::messages`], in
    /// order, recorded by the Chat ingress after its system lift removed
    /// entries. An egress that names a message to the wire check maps
    /// through it, since the wire diff names messages by client index.
    /// Empty for every other ingress and for library consumers; it no longer
    /// describes `messages` once its length differs.
    pub chat_message_indices: Vec<usize>,

    /// Whether routectl added a hosted web search to [`ChatRequest::tools`] for
    /// the Chat client's search option. Kept here because the client can write
    /// any tool, one that looks the same included. Set only by
    /// [`crate::tool_def::offer_chat_search`].
    pub chat_search_offered: bool,

    /// The index in [`ChatRequest::tools`] of the web search routectl wrote in
    /// Claude's form in place of the client's. An index, because the client can
    /// write a tool that reads the same. Set only by the anthropic-api egress,
    /// on its own copy of the request; the router never carries it.
    pub claude_search_at: Option<usize>,
}

/// What an Anthropic client sent as `thinking`, in the three states a
/// reader must tell apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AnthropicThinking {
    /// Nothing was captured: a non-Anthropic ingress, a library consumer
    /// that built the request directly, or an Anthropic request whose
    /// `thinking` is not a JSON object (null, a scalar, an array), which has
    /// no shape to forward. Readers fall back to the canonical
    /// [`ReasoningConfig`].
    #[default]
    NotCaptured,
    /// An Anthropic client sent a request with no `thinking` field.
    SentNone,
    /// The client's `thinking` object with `display` removed; the type
    /// enforces both. Cloning is a refcount bump.
    Sent(ThinkingObject),
}

/// Key the client's `display` choice arrives under. It travels separately
/// (as `RoutectlInternal::anthropic_thinking_display`), so it never lives
/// inside a [`ThinkingObject`].
const DISPLAY_KEY: &str = "display";

/// Key holding the thinking mode (`enabled`, `adaptive`, `disabled`, ...).
const TYPE_KEY: &str = "type";

/// A client's Anthropic `thinking` object minus `display`.
///
/// The only constructor, [`ThinkingObject::from_client`], refuses anything
/// that is not a JSON object and removes `display`, and the only mutator,
/// [`ThinkingObject::set_thinking_type`], cannot reintroduce it, so a
/// reader never re-checks either property. Every other key, known or not,
/// is kept verbatim.
///
/// Cloning is a refcount bump; a mutation copies the object only when
/// another clone still shares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThinkingObject(Arc<Map<String, Value>>);

impl ThinkingObject {
    /// Build from the client's full `thinking` value.
    ///
    /// Returns `None` when the value is not a JSON object (null, a scalar,
    /// an array). Removes the top-level `display` key; a `display` nested
    /// inside another key is client data and is kept. An empty object is
    /// accepted: it is what the client sent, and the upstream judges it.
    ///
    /// The removed `display` is discarded, so a caller that needs it reads
    /// it from `thinking` before handing the value over.
    pub fn from_client(thinking: Value) -> Option<Self> {
        let Value::Object(mut object) = thinking else {
            return None;
        };
        object.remove(DISPLAY_KEY);
        Some(Self(Arc::new(object)))
    }

    /// The object, for an egress to emit as the wire `thinking`.
    pub fn as_object(&self) -> &Map<String, Value> {
        &self.0
    }

    /// The `type` value, or `None` when it is absent or not a string.
    pub fn thinking_type(&self) -> Option<&str> {
        self.0.get(TYPE_KEY).and_then(Value::as_str)
    }

    /// Replace `type`, inserting it when absent. Other clones keep the
    /// value they had.
    pub fn set_thinking_type(&mut self, thinking_type: impl Into<String>) {
        Arc::make_mut(&mut self.0).insert(TYPE_KEY.to_owned(), Value::String(thinking_type.into()));
    }

    #[cfg(test)]
    pub(crate) fn shares_allocation_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Fixed redaction placeholder shared by `ForwardedBearer`'s `Debug` and
/// `Display` impls. The wrapped token is never rendered.
const FORWARDED_BEARER_REDACTED: &str = "<redacted>";

/// A first-party inbound bearer token captured for opt-in passthrough to
/// the upstream.
///
/// The workspace has no `secrecy`/`Secret` type, and `RoutectlInternal`
/// derives `Debug`, so a bare `String` here would be printed verbatim by
/// `{:?}`. This newtype's hand-written `Debug` and `Display` impls print
/// a FIXED placeholder (`FORWARDED_BEARER_REDACTED`) and NEVER the token;
/// the raw value is reachable only through [`ForwardedBearer::expose`]. It
/// deliberately does not derive `Serialize`/`Deserialize` (the carrier
/// field is `#[serde(skip)]` anyway) so the token can never reach a wire.
#[derive(Clone)]
pub struct ForwardedBearer(String);

impl ForwardedBearer {
    /// Wrap a raw inbound bearer token.
    pub const fn new(token: String) -> Self {
        Self(token)
    }

    /// Read the raw token. This is the ONLY path to the wrapped value;
    /// callers must not log or serialize what it returns.
    pub const fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Debug for ForwardedBearer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ForwardedBearer({FORWARDED_BEARER_REDACTED})")
    }
}

impl std::fmt::Display for ForwardedBearer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(FORWARDED_BEARER_REDACTED)
    }
}

/// Role of a message author on the wire.
///
/// `Other` is the forward-compat carrier for a role tag this build does not
/// recognize, mirroring `ContentPart::Other`'s discriminant-preserving
/// convention: an unrecognized role string round-trips through routectl
/// (via the manual `Serialize`/`Deserialize` below) instead of failing
/// deserialization or silently collapsing onto a known variant. Each egress
/// decides independently how to translate it -- forwarding it verbatim
/// where the wire format allows an open role vocabulary, or mapping it to
/// the closest legal value with a logged fallback where it doesn't.
#[derive(Debug, Clone)]
pub enum Role {
    /// System / developer instructions.
    System,
    /// End-user turn.
    User,
    /// Model turn.
    Assistant,
    /// Tool-result turn.
    Tool,
    /// A role tag this build does not recognize, carrying the original
    /// wire string verbatim.
    Other(String),
}

impl Role {
    /// The lowercase wire string for this role: one of the four known
    /// tags, or the original unrecognized tag carried by `Other`.
    #[must_use]
    pub fn as_wire_str(&self) -> &str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
            Self::Other(tag) => tag,
        }
    }
}

impl Serialize for Role {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_wire_str())
    }
}

impl<'de> Deserialize<'de> for Role {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let tag = String::deserialize(deserializer)?;
        Ok(match tag.as_str() {
            "system" => Self::System,
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "tool" => Self::Tool,
            _ => Self::Other(tag),
        })
    }
}

/// One conversation turn in canonical form.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    /// Author role for this turn.
    pub role: Role,
    /// Message body (text, typed parts, or null).
    #[serde(default)]
    pub content: MessageContent,

    /// Echoed reasoning from a prior assistant turn (legacy plaintext shape).
    /// Providers may strip before resending (DeepSeek 400s on this).
    /// Upstream `reasoning_content` (DeepSeek/vLLM/NIM shape) is coalesced
    /// into this field by the openai-compat normalizer's preprocess step.
    /// We don't use a serde alias here because NIM sometimes emits BOTH
    /// keys (one of them null), which would deserialize-fail with
    /// "duplicate field `reasoning`".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,

    /// Echoed reasoning from a prior assistant turn (typed-blocks shape).
    /// Anthropic tool-use loops require these to be passed back unmodified.
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub reasoning_details: Vec<ReasoningDetail>,

    /// Optional author name (OpenAI function/tool naming).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Correlation id for a `Role::Tool` turn's result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Assistant tool-call requests (OpenAI shape), passed through verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<Value>>,

    /// OpenAI safety-refusal string. Returned on `choices[].message.refusal`
    /// alongside `content: null` when the model declines; canonical had no
    /// slot, so the client saw an empty assistant turn with no signal.
    /// On a request it holds the refusal of an earlier assistant turn the
    /// client sent back, and is `None` on every other message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,

    /// Unmodeled wire members of this node, for a same-dialect egress to
    /// re-emit. Never read or written by canonical serde.
    #[serde(skip)]
    pub extras: Map<String, Value>,
}

/// A message body: a flat string, typed content parts, or null.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    /// Flat text content.
    Text(String),
    /// Typed content parts. Round-trips Anthropic and OpenAI-shape blocks
    /// losslessly via `ContentPart` (see `crate::content_part`). Unknown
    /// block types fall to `ContentPart::Other` which preserves the
    /// original `type` discriminant and arbitrary fields.
    Parts(Vec<ContentPart>),
    /// Some upstreams (Clarifai-hosted models on OpenRouter, vLLM trailers)
    /// return `"content": null` when the entire output is reasoning. We
    /// accept it on the wire and serialize back as null. Also the default:
    /// an assistant tool-call turn carries `tool_calls` and no `content`,
    /// so `#[serde(default)]` on `Message.content` lands here.
    #[default]
    Null,
}

impl MessageContent {
    /// Whether this content carries a part that is not text: an image, a
    /// document, a tool block, or a forward-compat part.
    #[must_use]
    pub fn has_non_text_part(&self) -> bool {
        match self {
            Self::Parts(parts) => parts
                .iter()
                .any(|p| !matches!(p, ContentPart::Known(crate::KnownContentPart::Text { .. }))),
            Self::Text(_) | Self::Null => false,
        }
    }
}

impl Message {
    /// Whether a system-voice turn must stay at its position in `messages`
    /// instead of having its text lifted into the canonical system: it
    /// carries a non-text part, or unmodeled members on the message or on a
    /// text part. The canonical system holds text blocks only, so lifting
    /// such a turn would strip what it carries.
    #[must_use]
    pub fn stays_in_place(&self) -> bool {
        if self.content.has_non_text_part() || !self.extras.is_empty() {
            return true;
        }
        match &self.content {
            MessageContent::Parts(parts) => parts.iter().any(|p| {
                matches!(
                    p,
                    ContentPart::Known(crate::KnownContentPart::Text { extras, .. })
                        if !extras.is_empty()
                )
            }),
            MessageContent::Text(_) | MessageContent::Null => false,
        }
    }
}

/// How many messages at the start of `messages` are `Role::System`: the
/// leading run, ending at the first message of any other role
/// (`Role::Other` included).
///
/// The leading run is the system prompt. A system turn after the first
/// non-system turn is an instruction at its position, not part of it.
#[must_use]
pub fn leading_system_turn_count(messages: &[Message]) -> usize {
    messages
        .iter()
        .take_while(|m| matches!(m.role, Role::System))
        .count()
}

/// Unified reasoning request config. See OpenRouter docs for provider mapping.
///
/// - OpenAI o-series: `effort` -> `reasoning_effort`
/// - Anthropic: `max_tokens` -> `thinking.budget_tokens` (or `effort` mapped)
/// - DeepSeek: model selection (`-reasoner` variant)
/// - Qwen / vLLM: `enabled` -> `chat_template_kwargs.enable_thinking`
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReasoningConfig {
    /// "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
    ///
    /// `"none"` turns reasoning off; see [`Self::is_off`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Anthropic/Gemini-style budget. Mutually exclusive with `effort` per OpenRouter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Suppress reasoning content from response (still billed for tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<bool>,
    /// Enable reasoning with provider defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl ReasoningConfig {
    /// Effort token that turns reasoning off.
    pub const OFF_EFFORT: &'static str = "none";

    /// Whether this config asks for reasoning to be off: `enabled` is
    /// `Some(false)` or `effort` is `"none"`. An explicit `"none"` effort
    /// wins over `enabled: Some(true)`.
    #[must_use]
    pub fn is_off(&self) -> bool {
        self.enabled == Some(false) || self.effort.as_deref().is_some_and(Self::is_off_effort)
    }

    /// Whether this config asks for reasoning: it is not off
    /// ([`Self::is_off`], so an explicit `enabled: false` or a `"none"`
    /// effort wins over every other field), and it sets `enabled: true`, a
    /// budget, or an effort. A config carrying none of those asks for
    /// nothing.
    #[must_use]
    pub fn requests_reasoning(&self) -> bool {
        !self.is_off()
            && (self.enabled == Some(true) || self.max_tokens.is_some() || self.effort.is_some())
    }

    /// Whether a bare effort token means reasoning off. Exact,
    /// case-sensitive match on `"none"`.
    #[must_use]
    pub fn is_off_effort(token: &str) -> bool {
        token == Self::OFF_EFFORT
    }
}

/// `id`, `model`, and `created` are tolerated as missing on the wire:
/// some upstreams (e.g. NIM's gemma-3) omit `created` entirely, and
/// `id`/`model` may be absent on minimal responses. Empty strings and a
/// zero timestamp serialize back out, which is acceptable for OpenAI-style
/// clients that treat these fields as informational.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatResponse {
    /// Upstream response id (empty when the upstream omitted it).
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    /// Model that produced the response (empty when omitted).
    #[serde(default, deserialize_with = "null_as_default")]
    pub model: String,
    /// Unix creation timestamp (zero when omitted).
    #[serde(default, deserialize_with = "null_as_default")]
    pub created: i64,
    /// Completion choices.
    pub choices: Vec<Choice>,
    /// Token usage tallies, when the upstream reported them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Which configured provider answered. Internal only: never serialized
    /// onto a client response (usage, logs and status carry the served
    /// provider instead). Still accepted when deserializing.
    #[serde(default, skip_serializing)]
    pub routectl_provider: Option<String>,
    /// Forward-compat catchall for response top-level fields that
    /// canonical doesn't model. Mirrors the request-side
    /// `provider_extras` pattern: when an upstream returns a field
    /// routectl doesn't have a typed slot for (e.g. Anthropic's
    /// `context_management` from the `context-management-2025-06-27`
    /// beta, or any future spec field), it deserializes into
    /// `extras` and serializes back out alongside the typed fields.
    /// New Anthropic response fields ship through routectl with zero
    /// code edits.
    #[serde(default, flatten, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: serde_json::Map<String, serde_json::Value>,
    /// Transport-internal carrier for non-canonical upstream metadata
    /// (today: Anthropic's `anthropic-ratelimit-unified-*` quota/overage
    /// family parsed off the anthropic-api egress response headers).
    /// Skip-serialized so the client-facing wire shape is unchanged for
    /// every consumer; populated only on the egress path and read by
    /// usage-accounting observability. See `crate::upstream_meta`.
    #[serde(skip)]
    pub upstream_meta: Option<crate::upstream_meta::UpstreamMeta>,
}

/// One completion choice in a `ChatResponse`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choice {
    /// Zero-based choice index.
    #[serde(default, deserialize_with = "null_as_default")]
    pub index: u32,
    /// The assistant message for this choice.
    pub message: Message,
    /// Why generation stopped (`stop`, `length`, `tool_calls`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// The matched stop sequence (when the upstream surfaced one). Set
    /// by Anthropic-shape egresses from the wire `stop_sequence` field,
    /// and by openai-compat egress via a suffix-match heuristic against
    /// the request's `stop` list. The Anthropic ingress uses this to
    /// emit `stop_reason:"stop_sequence"` + `stop_sequence:"<value>"`
    /// instead of the lossy `end_turn` it would otherwise produce when
    /// `finish_reason` is the canonical `"stop"`. None means either
    /// the upstream stopped for another reason or routectl couldn't
    /// recover a match (openai-compat without a recoverable suffix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_stop_sequence: Option<String>,
    /// OpenAI per-choice `logprobs` object (token log-probabilities).
    /// Opaque passthrough: canonical does not model the shape, so the
    /// openai-compat egress deserializes it here and the OpenAI ingress
    /// re-serializes it verbatim. Absent on Anthropic/Bedrock upstreams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logprobs: Option<Value>,
}

/// Usage tallies. v0.4.0 extension: cache stats from Anthropic /
/// Bedrock-Invoke responses surface here (`cache_creation_input_tokens`,
/// `cache_read_input_tokens`, and the per-TTL breakdown).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens in the prompt.
    #[serde(default, deserialize_with = "null_as_default")]
    pub prompt_tokens: u32,
    /// Tokens generated in the completion.
    #[serde(default, deserialize_with = "null_as_default")]
    pub completion_tokens: u32,
    /// Sum of prompt and completion tokens.
    #[serde(default, deserialize_with = "null_as_default")]
    pub total_tokens: u32,
    /// Reasoning tokens billed, when the upstream reports them separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
    /// Tokens written to the prompt cache on this request (cache miss
    /// path). Anthropic / Bedrock-Invoke only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u32>,
    /// Tokens read from the prompt cache on this request (cache hit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u32>,
    /// Per-TTL breakdown of cache creations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<CacheCreation>,
    /// Server-side tool invocation counts (e.g. Anthropic's
    /// `web_search_requests`). Anthropic reports this as a
    /// `server_tool_use` object on the usage payload; routectl keeps it
    /// as an opaque JSON value so new server-tool kinds flow through
    /// without a schema change. Absent on upstreams that don't report
    /// it -- skip-serialized when None so the wire output is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_tool_use: Option<serde_json::Value>,
    /// Forward-compat catchall for usage sub-fields canonical doesn't
    /// model. Anthropic's `service_tier` (returned on every response)
    /// and any future spec additions deserialize here and serialize
    /// back out alongside the typed fields. Same shape as
    /// `ChatResponse.extras`.
    #[serde(default, flatten, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: serde_json::Map<String, serde_json::Value>,
}

impl Usage {
    /// Reconstruct `total_tokens` from the component counts when an
    /// upstream reported the parts but omitted (or zeroed) the
    /// aggregate. Some openai-compat hosts ship `prompt_tokens` /
    /// `completion_tokens` without `total_tokens`; without this,
    /// downstream accounting would record a zero total for a response
    /// that clearly consumed tokens. The nonzero-component guard keeps a
    /// genuinely empty usage object all-zero so a total is never
    /// invented. Must run at every normalize entry point before usage
    /// accounting reads the response, so the derived total is the single
    /// value the ledger ever sees.
    pub fn derive_total_if_absent(&mut self) {
        if self.total_tokens == 0 && (self.prompt_tokens > 0 || self.completion_tokens > 0) {
            self.total_tokens = self.prompt_tokens.saturating_add(self.completion_tokens);
            tracing::debug!(
                target: "routectl::usage",
                prompt_tokens = self.prompt_tokens,
                completion_tokens = self.completion_tokens,
                total_tokens = self.total_tokens,
                "derived absent usage total_tokens from component counts"
            );
        }
    }
}

/// Per-lifetime breakdown of cache writes for one request: lifetime in
/// seconds -> tokens written, ordered by lifetime. A zero entry is an
/// observed zero and is kept, so the Anthropic wire round-trips. A
/// zero-second lifetime has no wire spelling and is never stored. Holds at
/// most [`crate::cache_lifetime::MAX_CACHE_LIFETIME_ENTRIES`] lifetimes.
///
/// Wire form (serde in `crate::cache_lifetime`): deserializing parses any
/// duration-named member (`ephemeral_5m_input_tokens`, `ttl_30m_tokens`);
/// serializing renders `ephemeral_<duration>_input_tokens`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheCreation {
    lifetimes: std::collections::BTreeMap<u32, u32>,
}

impl CacheCreation {
    /// Build from `(lifetime seconds, tokens)` pairs. A repeated lifetime
    /// sums with saturation; a zero-second lifetime, and a new lifetime
    /// past the entry cap, are dropped.
    pub fn from_lifetimes(pairs: impl IntoIterator<Item = (u32, u32)>) -> Self {
        let mut creation = Self::default();
        for (seconds, tokens) in pairs {
            creation.add(seconds, tokens);
        }
        creation
    }

    /// Tokens written at `seconds` lifetime, `None` when not reported.
    pub fn get(&self, seconds: u32) -> Option<u32> {
        self.lifetimes.get(&seconds).copied()
    }

    /// `(lifetime seconds, tokens)` pairs in ascending lifetime order.
    pub fn iter(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.lifetimes.iter().map(|(s, t)| (*s, *t))
    }

    /// Sum of tokens over every lifetime.
    pub fn total(&self) -> u64 {
        self.lifetimes.values().map(|t| u64::from(*t)).sum()
    }

    /// Number of lifetimes reported.
    pub fn len(&self) -> usize {
        self.lifetimes.len()
    }

    /// Whether no lifetime is reported.
    pub fn is_empty(&self) -> bool {
        self.lifetimes.is_empty()
    }

    /// Add `tokens` at `seconds`; `false` when `seconds` is zero, or when
    /// the lifetime is new and the entry cap is already reached.
    pub(crate) fn add(&mut self, seconds: u32, tokens: u32) -> bool {
        if seconds == 0 {
            return false;
        }
        if let Some(existing) = self.lifetimes.get_mut(&seconds) {
            *existing = existing.saturating_add(tokens);
            return true;
        }
        if self.lifetimes.len() >= crate::cache_lifetime::MAX_CACHE_LIFETIME_ENTRIES {
            return false;
        }
        self.lifetimes.insert(seconds, tokens);
        true
    }
}

/// Result of a `count_tokens` probe call. Mirrors Anthropic's
/// `/v1/messages/count_tokens` response. Currently `input_tokens` is
/// the only required field; future cache breakdown fields (cache
/// creation/read tokens) ride in `extras` so the canonical can grow
/// without breaking serialization for existing callers.
///
/// Wire reference: <https://docs.anthropic.com/en/api/messages-count-tokens>
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenCount {
    /// Token count Anthropic reports for the supplied request.
    pub input_tokens: u32,
    /// Forward-compat catchall. Anthropic's response carries
    /// `cache_creation_input_tokens` and `cache_read_input_tokens`
    /// in some experimental beta surfaces; future adds land here
    /// and serialize back out alongside the typed field.
    #[serde(default, flatten, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: serde_json::Map<String, serde_json::Value>,
}

/// Streaming SSE chunk (delta).
///
/// `id` and `model` are tolerated as missing on the wire: some upstreams
/// emit cost/usage trailer chunks where these fields are absent. Empty
/// strings serialize back out, which is fine for OpenAI-style SSE clients
/// that only look at `choices[].delta`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatChunk {
    /// Upstream chunk id (empty when omitted).
    #[serde(default, deserialize_with = "null_as_default")]
    pub id: String,
    /// Model that produced the chunk (empty when omitted).
    #[serde(default, deserialize_with = "null_as_default")]
    pub model: String,
    /// Per-choice deltas carried by this chunk.
    #[serde(default, deserialize_with = "null_as_default")]
    pub choices: Vec<ChunkChoice>,
    /// Streaming usage update. Anthropic emits cache stats in
    /// `message_delta` events; routectl surfaces them here so OpenAI-SSE
    /// clients see the same totals at end-of-stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageDelta>,
    /// Transport-internal carrier for opaque SSE events that don't fit
    /// the canonical `ChunkDelta` shape. Populated by the Anthropic-API
    /// egress when an unknown `content_block` type is open; consumed by
    /// the matching Anthropic ingress for verbatim re-emission. Skip-
    /// serialized so the canonical wire shape is unchanged for library
    /// consumers and OpenAI-shape ingresses (which can't represent these
    /// blocks anyway).
    #[serde(skip)]
    pub opaque_events: Vec<crate::schema_opaque::OpaqueSseEvent>,
    /// Transport-internal carrier for non-canonical upstream metadata.
    /// Different families ride different chunks of a stream: the provider
    /// quota families from the response head and the first-event opening
    /// usage ride the FIRST canonical chunk, while the per-chunk
    /// `usage_input_source` provenance rides whichever later chunk carries
    /// the usage it describes (typically the terminal one). Consumers must
    /// read the family they need from the chunk that carries it, and must
    /// not assume a carrier holds a quota family (an opening-usage-only or
    /// provenance-only carrier is valid). Skip-serialized so the wire shape
    /// is unchanged. See `crate::upstream_meta`.
    #[serde(skip)]
    pub upstream_meta: Option<crate::upstream_meta::UpstreamMeta>,
}

/// One streaming choice delta within a `ChatChunk`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkChoice {
    /// Zero-based choice index this delta applies to.
    #[serde(default, deserialize_with = "null_as_default")]
    pub index: u32,
    /// The incremental delta for this choice. Empty when the wire has none:
    /// Azure OpenAI's asynchronous content filter sends its annotations, and
    /// a `content_filter` finish, on a choice without `delta`.
    #[serde(default, deserialize_with = "null_as_default")]
    pub delta: ChunkDelta,
    /// Why generation stopped, on the terminal chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// The matched stop sequence on the terminal chunk. Parallel to
    /// `Choice.matched_stop_sequence`; populated on the same chunk
    /// that carries the `finish_reason`. None on every non-terminal
    /// chunk and on terminal chunks where no stop sequence matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_stop_sequence: Option<String>,
}

/// Incremental content for one streaming choice.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChunkDelta {
    /// Author role, set on the opening delta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// Incremental text content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Incremental refusal text, the streamed counterpart of
    /// [`Message::refusal`]. Text a client is shown, not the evidence signal:
    /// that is `UpstreamMeta::refused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// Upstream `reasoning_content` is coalesced here by the SSE chunk
    /// preprocessor; see `coalesce_reasoning_content` in openai_compat/sse.rs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Incremental typed reasoning blocks.
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub reasoning_details: Vec<ReasoningDetail>,
    /// Incremental assistant tool-call requests, passed through verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<Value>>,
}

/// Streaming usage delta. Mirrors `Usage` but every field is optional
/// because chunks may carry partial info.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageDelta {
    /// Prompt token count, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u32>,
    /// Completion token count, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u32>,
    /// Total token count, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u32>,
    /// Reasoning token count, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
    /// Cache-write token count, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u32>,
    /// Cache-read token count, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u32>,
    /// Per-TTL cache-write breakdown, when carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<CacheCreation>,
    /// Server-side tool invocation counts streamed in Anthropic's
    /// `message_delta.usage.server_tool_use`. Opaque JSON for
    /// forward-compat; skip-serialized when None so the wire shape is
    /// unchanged for the common no-server-tool path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_tool_use: Option<serde_json::Value>,
    /// Usage members the upstream sent that this delta does not model,
    /// for a render of the producing dialect to re-emit. Never read or
    /// written by canonical serde, so a Chat Completions chunk never
    /// carries them.
    #[serde(skip)]
    pub extras: Map<String, Value>,
}

/// Top-level reasoning content on an assistant message. Mirrors OpenRouter's
/// dual-shape: legacy `reasoning` string + typed `reasoning_details` array.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Reasoning {
    /// Legacy plaintext form. Suitable for single-turn / simple workflows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Typed blocks. Required for Anthropic tool-use continuity and
    /// any encrypted/redacted reasoning payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<ReasoningDetail>,
}

/// One block of reasoning. `format` carries the provider-specific shape tag
/// (e.g. `"anthropic-claude-v1"`, `"openai-responses-v1"`, `"deepseek-v1"`).
///
/// `id`, `format`, and `index` are optional on the wire: OpenRouter omits
/// `id` for plain text reasoning blocks, and some upstreams never set
/// `format`/`index`. We accept the looser shape and let normalizers fill
/// defaults when they need them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReasoningDetail {
    /// Discriminator selecting the payload shape and egress handling.
    #[serde(rename = "type")]
    pub kind: ReasoningDetailKind,
    /// Provider block id, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Provider-specific shape tag (e.g. `anthropic-claude-v1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Index of the reasoning block this detail belongs to. On the
    /// Responses-family lanes (`openai-responses`, direct or Bedrock
    /// Mantle) `(id, kind, index)` identifies one vendor reasoning part:
    /// every fragment streamed for that part repeats it, so it is not
    /// unique per detail. Vector order is always event order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// The kind-specific fields (text, signature, encrypted content, ...).
    #[serde(flatten)]
    pub payload: Value,
}

/// Discriminator on a `ReasoningDetail`. Determines what fields the
/// detail's `payload` object carries and how downstream egresses
/// interpret it.
///
/// Four variants: three known shapes plus `Other`, the forward-compat
/// carrier. Every egress still matches this type exhaustively, but an
/// unrecognized wire tag now lands in `Other(String)` -- holding the
/// original tag verbatim -- instead of failing deserialization. That
/// keeps a reasoning-detail array a client echoed back readable even
/// when it carries a shape routectl does not yet model, per each
/// egress's own lane-class rule for unknown vocabulary. The Anthropic
/// block spellings (`thinking`, `redacted_thinking`) are accepted
/// INBOUND as aliases onto the canonical variant they already mean, so
/// a client echoing a `reasoning_details` array in Anthropic vocabulary
/// is not rejected at the ingress boundary. Aliases widen
/// deserialization only -- serialization always emits the canonical
/// `reasoning.*` spelling for a known variant, so the outbound wire
/// contract for those three is unchanged; `Other` serializes back to
/// its original tag so an unrecognized detail round-trips byte-for-byte
/// on its discriminator.
///
/// Hand-rolled `Serialize`/`Deserialize` rather than derive: serde's
/// `#[serde(other)]` catch-all only supports a unit variant, which
/// would discard the original tag and make `Other` indistinguishable
/// from any other unrecognized kind on re-serialization.
#[derive(Debug, Clone)]
pub enum ReasoningDetailKind {
    /// OpenAI Responses reasoning summary block. `payload.text`
    /// carries a one-paragraph summary the model surfaces alongside
    /// the answer; not the full chain-of-thought.
    Summary,
    /// OpenAI Responses encrypted reasoning. `payload.encrypted_content`
    /// is an opaque blob the model emits and expects back verbatim on
    /// follow-up turns for chain-of-thought continuity. Round-trip
    /// only; never displayed to the user.
    ///
    /// The Anthropic `redacted_thinking` block is the same thing under
    /// another name -- an opaque replay-only blob, carried in
    /// `payload.data` -- so it aliases here. Both payload spellings are
    /// already read by the Anthropic egress and by the ingress's
    /// `encrypted_detail_data`.
    Encrypted,
    /// Anthropic-shape thinking block. `payload.text` is the visible
    /// thinking content; `payload.signature` is mandatory for
    /// multi-turn replay (Anthropic 400s on follow-ups missing it).
    /// Format string `anthropic-claude-v1` distinguishes from other
    /// `Text`-kind details.
    ///
    /// The Anthropic `thinking` block aliases here. That block spells
    /// its text `thinking` rather than `text`, so an inbound detail in
    /// that vocabulary needs
    /// [`normalize_reasoning_detail_payloads`](crate::normalize_reasoning_detail_payloads)
    /// to land its text where every reader looks.
    Text,
    /// A `type` tag not among the known spellings above (including
    /// their aliases). Carries the tag verbatim so it can be logged,
    /// classified by lane, and re-emitted unchanged.
    Other(String),
}

const REASONING_DETAIL_KIND_SUMMARY: &str = "reasoning.summary";
const REASONING_DETAIL_KIND_ENCRYPTED: &str = "reasoning.encrypted";
const REASONING_DETAIL_KIND_ENCRYPTED_ALIAS: &str = "redacted_thinking";
const REASONING_DETAIL_KIND_TEXT: &str = "reasoning.text";
const REASONING_DETAIL_KIND_TEXT_ALIAS: &str = "thinking";

impl Serialize for ReasoningDetailKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let tag: &str = match self {
            Self::Summary => REASONING_DETAIL_KIND_SUMMARY,
            Self::Encrypted => REASONING_DETAIL_KIND_ENCRYPTED,
            Self::Text => REASONING_DETAIL_KIND_TEXT,
            Self::Other(tag) => tag,
        };
        serializer.serialize_str(tag)
    }
}

impl<'de> Deserialize<'de> for ReasoningDetailKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let tag = String::deserialize(deserializer)?;
        Ok(match tag.as_str() {
            REASONING_DETAIL_KIND_SUMMARY => Self::Summary,
            REASONING_DETAIL_KIND_ENCRYPTED | REASONING_DETAIL_KIND_ENCRYPTED_ALIAS => {
                Self::Encrypted
            }
            REASONING_DETAIL_KIND_TEXT | REASONING_DETAIL_KIND_TEXT_ALIAS => Self::Text,
            _ => Self::Other(tag),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// serde_json emits object keys in alphabetical order because the
    /// workspace does NOT enable serde_json's `preserve_order` feature (its
    /// `Map` is a `BTreeMap`). This byte-ordering premise is load-bearing for
    /// egress prompt-cache affinity: anthropic request bodies are serialized
    /// through a `to_value` sort/merge buffer and the resulting bytes are
    /// cached for prompt-cache prefix reuse. If `preserve_order` were ever
    /// enabled (directly or pulled in transitively by any dependency), keys
    /// would follow insertion order instead, request bytes would drift, and
    /// upstream cache affinity would break silently -- no semantic test would
    /// catch it, since the egress contract tests are order-blind. This test
    /// fails the instant that feature is turned on anywhere in the tree.
    #[test]
    fn serde_json_object_keys_serialize_alphabetically() {
        assert_eq!(
            serde_json::to_string(&json!({ "b": 1, "a": 2 })).unwrap(),
            r#"{"a":2,"b":1}"#,
            "serde_json must emit alphabetical object keys; a failure here \
             means the preserve_order feature has been enabled and the egress \
             cache-affinity byte premise is broken"
        );
    }

    /// A partial `usage` object that omits `total_tokens` must not sink
    /// the whole `ChatResponse` deserialization -- some openai-compat
    /// upstreams ship only the component counts. The missing aggregate
    /// defaults to 0 (the derive step fills it in downstream).
    #[test]
    fn chatresponse_with_partial_usage_deserializes() {
        let resp: ChatResponse = serde_json::from_value(json!({
            "choices": [],
            "usage": { "prompt_tokens": 12, "completion_tokens": 8 }
        }))
        .expect("partial usage (no total_tokens) must deserialize");
        let usage = resp.usage.expect("usage present");
        assert_eq!(usage.prompt_tokens, 12);
        assert_eq!(usage.completion_tokens, 8);
        assert_eq!(usage.total_tokens, 0, "absent aggregate defaults to 0");
    }

    /// The derive step reconstructs an absent aggregate from the
    /// component counts via `saturating_add`.
    #[test]
    fn derive_total_fills_absent_aggregate_from_components() {
        let mut usage = Usage {
            prompt_tokens: 12,
            completion_tokens: 8,
            total_tokens: 0,
            ..Usage::default()
        };
        usage.derive_total_if_absent();
        assert_eq!(usage.total_tokens, 20);
    }

    /// The nonzero-component guard keeps a genuinely empty usage object
    /// all-zero -- a total is never invented.
    #[test]
    fn derive_total_leaves_all_zero_usage_untouched() {
        let mut usage = Usage::default();
        usage.derive_total_if_absent();
        assert_eq!(usage.total_tokens, 0);
    }

    /// An already-present aggregate is authoritative and never overwritten,
    /// even when it diverges from the component sum.
    #[test]
    fn derive_total_preserves_present_aggregate() {
        let mut usage = Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 99,
            ..Usage::default()
        };
        usage.derive_total_if_absent();
        assert_eq!(usage.total_tokens, 99);
    }

    /// The reconstruction saturates rather than overflowing when the
    /// component counts sum past `u32::MAX`.
    #[test]
    fn derive_total_saturates_on_overflow() {
        let mut usage = Usage {
            prompt_tokens: u32::MAX,
            completion_tokens: 5,
            total_tokens: 0,
            ..Usage::default()
        };
        usage.derive_total_if_absent();
        assert_eq!(usage.total_tokens, u32::MAX);
    }

    /// A `RoutectlInternal` built via `Default` carries `Library`
    /// provenance, and a directly-constructed `ChatRequest` (no ingress)
    /// inherits that default.
    #[test]
    fn provenance_defaults_to_library() {
        assert_eq!(
            RoutectlInternal::default().provenance,
            RequestProvenance::Library
        );
        let req: ChatRequest = serde_json::from_value(json!({
            "model": "gpt-4o",
            "messages": []
        }))
        .unwrap();
        assert_eq!(req.routectl_internal.provenance, RequestProvenance::Library);
    }

    /// OpenAI permits `stop` as a bare string; canonical must accept it
    /// and normalize to a one-element vec instead of 400-ing the request.
    #[test]
    fn stop_accepts_bare_string() {
        let req: ChatRequest = serde_json::from_value(json!({
            "model": "gpt-4o",
            "messages": [],
            "stop": "END"
        }))
        .unwrap();
        assert_eq!(req.stop, Some(vec!["END".to_string()]));
    }

    /// The array form deserializes to the multi-element vec unchanged.
    #[test]
    fn stop_accepts_string_array() {
        let req: ChatRequest = serde_json::from_value(json!({
            "model": "gpt-4o",
            "messages": [],
            "stop": ["A", "B"]
        }))
        .unwrap();
        assert_eq!(req.stop, Some(vec!["A".to_string(), "B".to_string()]));
    }

    /// Absent `stop` stays `None` (the `default` path).
    #[test]
    fn stop_absent_is_none() {
        let req: ChatRequest = serde_json::from_value(json!({
            "model": "gpt-4o",
            "messages": []
        }))
        .unwrap();
        assert!(req.stop.is_none());
    }

    /// Regardless of inbound shape, `stop` serializes back out as an
    /// array (unchanged wire-out for the array form).
    #[test]
    fn stop_round_trips_out_as_array() {
        let req: ChatRequest = serde_json::from_value(json!({
            "model": "gpt-4o",
            "messages": [],
            "stop": "END"
        }))
        .unwrap();
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["stop"], json!(["END"]));
    }

    /// A safety refusal arrives as `message.refusal` with `content: null`.
    /// Canonical must carry it so the client still sees the signal.
    #[test]
    fn message_refusal_round_trips() {
        let raw = json!({
            "role": "assistant",
            "content": null,
            "refusal": "I can't help with that."
        });
        let msg: Message = serde_json::from_value(raw).unwrap();
        assert_eq!(msg.refusal.as_deref(), Some("I can't help with that."));
        let out = serde_json::to_value(&msg).unwrap();
        assert_eq!(out["refusal"], "I can't help with that.");
    }

    /// A message with no refusal serializes without the member.
    #[test]
    fn message_refusal_absent_is_omitted_on_serialize() {
        let msg = Message {
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: Map::new(),
        };
        let out = serde_json::to_value(&msg).unwrap();
        assert!(out.get("refusal").is_none(), "got {out}");
    }

    /// `Choice.logprobs` is an opaque OpenAI passthrough; it must
    /// deserialize and serialize back verbatim.
    #[test]
    fn choice_logprobs_round_trips() {
        let raw = json!({
            "index": 0,
            "message": {"role": "assistant", "content": "hi"},
            "finish_reason": "stop",
            "logprobs": {"content": [{"token": "hi", "logprob": -0.1}]}
        });
        let choice: Choice = serde_json::from_value(raw).unwrap();
        assert!(choice.logprobs.is_some());
        let out = serde_json::to_value(&choice).unwrap();
        assert_eq!(out["logprobs"]["content"][0]["token"], "hi");
    }

    /// Absent `logprobs` is omitted on serialize (no wire change).
    #[test]
    fn choice_logprobs_absent_is_omitted_on_serialize() {
        let choice = Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        };
        let out = serde_json::to_value(&choice).unwrap();
        assert!(out.get("logprobs").is_none(), "got {out}");
    }

    /// `Usage.server_tool_use` absent must serialize to NO `server_tool_use`
    /// key, keeping the wire output byte-identical for the common path
    /// where the upstream did not invoke a server-side tool.
    #[test]
    fn usage_server_tool_use_absent_is_omitted_on_serialize() {
        let usage = Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            ..Default::default()
        };
        let out = serde_json::to_value(&usage).unwrap();
        assert!(
            out.get("server_tool_use").is_none(),
            "absent server_tool_use must stay absent on the wire, got {out}"
        );
    }

    /// When present, `server_tool_use` round-trips through the canonical
    /// `Usage` as an opaque JSON object (forward-compatible with new
    /// server-tool kinds).
    #[test]
    fn usage_server_tool_use_round_trips() {
        let usage = Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            server_tool_use: Some(json!({"web_search_requests": 3})),
            ..Default::default()
        };
        let out = serde_json::to_value(&usage).unwrap();
        assert_eq!(out["server_tool_use"]["web_search_requests"], 3);
        let back: Usage = serde_json::from_value(out).unwrap();
        assert_eq!(
            back.server_tool_use,
            Some(json!({"web_search_requests": 3}))
        );
    }

    /// An assistant tool-call turn arrives with `tool_calls` and NO
    /// `content` key (the OpenAI Chat Completions shape on a function
    /// call). `#[serde(default)]` on `Message.content` + the
    /// `MessageContent::Null` default must accept it as Null rather than
    /// failing deserialization on a missing required field.
    #[test]
    fn message_without_content_deserializes_to_null() {
        let raw = json!({
            "role": "assistant",
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "f", "arguments": "{}"}
            }]
        });
        let msg: Message = serde_json::from_value(raw).unwrap();
        assert!(
            matches!(msg.content, MessageContent::Null),
            "got {:?}",
            msg.content
        );
        assert!(msg.tool_calls.is_some());
    }

    /// `MessageContent::default()` is now `Null` (was `Text("")`).
    #[test]
    fn message_content_default_is_null() {
        assert!(matches!(MessageContent::default(), MessageContent::Null));
    }

    /// `Choice.index` is `#[serde(default)]`; an upstream omitting it
    /// (some minimal response shapes) deserializes to 0 rather than
    /// 400-ing the whole response.
    #[test]
    fn choice_without_index_defaults_to_zero() {
        let raw = json!({
            "message": {"role": "assistant", "content": "hi"},
            "finish_reason": "stop"
        });
        let choice: Choice = serde_json::from_value(raw).unwrap();
        assert_eq!(choice.index, 0);
    }

    /// `ChunkChoice.index` is `#[serde(default)]`; an SSE chunk omitting
    /// it deserializes to 0.
    #[test]
    fn chunk_choice_without_index_defaults_to_zero() {
        let raw = json!({
            "delta": {"content": "tok"}
        });
        let choice: ChunkChoice = serde_json::from_value(raw).unwrap();
        assert_eq!(choice.index, 0);
    }

    /// A multi-turn message array where one message omits `content`
    /// (an assistant tool-call turn) deserializes cleanly -- the
    /// `#[serde(default)]` annotation must not regress the common
    /// content-present path either.
    #[test]
    fn message_array_with_one_content_omission_deserializes() {
        let raw = json!([
            {"role": "user", "content": "what files?"},
            {"role": "assistant", "tool_calls": [{
                "id": "c1", "type": "function",
                "function": {"name": "ls", "arguments": "{}"}
            }]},
            {"role": "tool", "tool_call_id": "c1", "content": "a b c"}
        ]);
        let msgs: Vec<Message> = serde_json::from_value(raw).unwrap();
        assert_eq!(msgs.len(), 3);
        assert!(matches!(msgs[0].content, MessageContent::Text(_)));
        assert!(matches!(msgs[1].content, MessageContent::Null));
        assert!(matches!(msgs[2].content, MessageContent::Text(_)));
    }

    /// A distinctive sentinel that must never appear in any Debug,
    /// Display, or serialized output of a `ForwardedBearer`.
    const SECRET_TOKEN: &str = "sk-live-DO-NOT-LEAK-abc123XYZ";

    /// A freshly-defaulted carrier has no forwarded bearer.
    #[test]
    fn forwarded_bearer_defaults_to_none() {
        assert!(RoutectlInternal::default().forwarded_bearer.is_none());
    }

    /// A carrier nobody installed a slot on records no observation.
    #[test]
    fn observation_defaults_to_none() {
        assert!(RoutectlInternal::default().observation.is_none());
    }

    /// A freshly-defaulted carrier has no forwarded Stainless headers, so
    /// own mode and every non-forwarded path stay byte-identical to the
    /// pre-passthrough carrier state.
    #[test]
    fn stainless_headers_default_to_empty() {
        assert!(RoutectlInternal::default().stainless_headers.is_empty());
    }

    /// The Stainless carrier rides on `routectl_internal` (`#[serde(skip)]`),
    /// so even a populated set leaves no trace on the serialized wire.
    #[test]
    fn stainless_headers_never_serialized_to_wire() {
        let mut req: ChatRequest = serde_json::from_value(json!({
            "model": "gpt-4o",
            "messages": []
        }))
        .unwrap();
        req.routectl_internal.stainless_headers =
            vec![("x-stainless-package-version".into(), "9.9.9-canary".into())];

        let wire = serde_json::to_string(&req).unwrap();

        assert!(
            !wire.contains("9.9.9-canary"),
            "stainless header value leaked to the wire: {wire}"
        );
        assert!(
            !wire.contains("stainless_headers"),
            "carrier field name leaked to the wire: {wire}"
        );
    }

    /// No request body can quiet an egress's rate-limit line: the carrier is
    /// skipped by serde, so a body naming it leaves the flag at its default.
    #[test]
    fn a_request_body_cannot_set_caller_logs_rate_limit() {
        for named in [
            json!({"routectl_internal": {"caller_logs_rate_limit": true}}),
            json!({"caller_logs_rate_limit": true}),
        ] {
            let mut body = json!({"model": "gpt-4o", "messages": []});
            body.as_object_mut()
                .unwrap()
                .extend(named.as_object().unwrap().clone());

            let req: ChatRequest = serde_json::from_value(body).unwrap();

            assert!(!req.routectl_internal.caller_logs_rate_limit, "{named}");
        }
    }

    /// Debug of the newtype alone prints a fixed placeholder and never
    /// the wrapped token -- the redaction contract is security-critical.
    #[test]
    fn forwarded_bearer_debug_redacts_token() {
        let bearer = ForwardedBearer::new(SECRET_TOKEN.to_string());

        let rendered = format!("{bearer:?}");

        assert!(
            !rendered.contains(SECRET_TOKEN),
            "Debug leaked the raw token: {rendered}"
        );
        assert!(
            rendered.contains("<redacted>"),
            "Debug missing the redaction placeholder: {rendered}"
        );
    }

    /// Display of the newtype alone prints a fixed placeholder and never
    /// the wrapped token (logs that use `{}` must stay safe too).
    #[test]
    fn forwarded_bearer_display_redacts_token() {
        let bearer = ForwardedBearer::new(SECRET_TOKEN.to_string());

        let rendered = format!("{bearer}");

        assert!(
            !rendered.contains(SECRET_TOKEN),
            "Display leaked the raw token: {rendered}"
        );
        assert!(
            rendered.contains("<redacted>"),
            "Display missing the redaction placeholder: {rendered}"
        );
    }

    /// Debug of a `RoutectlInternal` carrying `Some(ForwardedBearer(..))`
    /// must not leak the token via the derived struct Debug either.
    #[test]
    fn routectl_internal_debug_redacts_forwarded_bearer() {
        let internal = RoutectlInternal {
            forwarded_bearer: Some(ForwardedBearer::new(SECRET_TOKEN.to_string())),
            ..Default::default()
        };

        let rendered = format!("{internal:?}");

        assert!(
            !rendered.contains(SECRET_TOKEN),
            "carrier Debug leaked the raw token: {rendered}"
        );
        assert!(
            rendered.contains("<redacted>"),
            "carrier Debug missing the redaction placeholder: {rendered}"
        );
    }

    #[test]
    fn default_carrier_has_no_withheld_betas_and_no_beta_slots() {
        let internal = RoutectlInternal::default();

        assert!(internal.withheld_betas.is_empty());
        assert!(internal.translation_report.is_none());
        assert!(internal.beta_assembly.is_none());
    }

    #[test]
    fn default_carrier_has_no_wire_check_carriage() {
        let internal = RoutectlInternal::default();

        assert!(internal.ingress_wire.is_none());
        assert!(internal.declared_edits.is_empty());
        assert!(internal.wire_tap.is_none());
    }

    /// The raw token is reachable only through the explicit accessor.
    #[test]
    fn forwarded_bearer_expose_returns_raw_token() {
        let bearer = ForwardedBearer::new(SECRET_TOKEN.to_string());

        assert_eq!(bearer.expose(), SECRET_TOKEN);
    }

    /// The carrier field rides on `routectl_internal`, which is
    /// `#[serde(skip)]`, so a request carrying a bearer serializes with
    /// no trace of the token, the field, or the carrier on the wire.
    #[test]
    fn forwarded_bearer_never_serialized_to_wire() {
        let mut req: ChatRequest = serde_json::from_value(json!({
            "model": "gpt-4o",
            "messages": []
        }))
        .unwrap();
        req.routectl_internal.forwarded_bearer =
            Some(ForwardedBearer::new(SECRET_TOKEN.to_string()));

        let wire = serde_json::to_string(&req).unwrap();

        assert!(
            !wire.contains(SECRET_TOKEN),
            "token leaked to the wire: {wire}"
        );
        assert!(
            !wire.contains("forwarded_bearer"),
            "carrier field name leaked to the wire: {wire}"
        );
        assert!(
            !wire.contains("routectl_internal"),
            "skipped carrier leaked to the wire: {wire}"
        );
    }

    /// Positive control: a known kind still round-trips through its
    /// canonical wire tag, proving the hand-rolled `Deserialize` impl
    /// has not silently regressed the recognized-tag path while
    /// adding the `Other` catch-all.
    #[test]
    fn reasoning_detail_kind_known_tag_round_trips() {
        let kind: ReasoningDetailKind = serde_json::from_value(json!("reasoning.text")).unwrap();
        assert!(matches!(kind, ReasoningDetailKind::Text));
        assert_eq!(
            serde_json::to_value(&kind).unwrap(),
            json!("reasoning.text")
        );
    }

    /// Both `Encrypted` aliases still resolve to the same variant.
    #[test]
    fn reasoning_detail_kind_encrypted_alias_deserializes() {
        let canonical: ReasoningDetailKind =
            serde_json::from_value(json!("reasoning.encrypted")).unwrap();
        let alias: ReasoningDetailKind =
            serde_json::from_value(json!("redacted_thinking")).unwrap();
        assert!(matches!(canonical, ReasoningDetailKind::Encrypted));
        assert!(matches!(alias, ReasoningDetailKind::Encrypted));
    }

    /// An unrecognized "type" tag deserializes to `Other`, carrying the
    /// exact original tag rather than being dropped or erroring out.
    #[test]
    fn reasoning_detail_kind_unrecognized_tag_becomes_other() {
        let kind: ReasoningDetailKind =
            serde_json::from_value(json!("reasoning.future_kind")).unwrap();
        match kind {
            ReasoningDetailKind::Other(tag) => assert_eq!(tag, "reasoning.future_kind"),
            other => panic!("expected Other, got {other:?}"),
        }
    }

    /// `Other`'s carried tag serializes back byte-for-byte, so an
    /// unrecognized shape survives a full deserialize/serialize
    /// round-trip rather than being rewritten or discarded.
    #[test]
    fn reasoning_detail_kind_other_round_trips_original_tag() {
        let original = json!("some.vendor_specific_kind");
        let kind: ReasoningDetailKind = serde_json::from_value(original.clone()).unwrap();
        assert_eq!(serde_json::to_value(&kind).unwrap(), original);
    }

    /// Every KNOWN role still deserializes from, and serializes back to,
    /// exactly the wire spelling it used before `Other` was added. This is
    /// the wire-invisibility control for the widening: a hand-rolled serde
    /// impl that changed any of these four would silently rewrite the role
    /// on every request through some lane.
    #[test]
    fn every_known_role_round_trips_its_prior_wire_spelling() {
        for tag in ["system", "user", "assistant", "tool"] {
            let original = json!(tag);
            let role: Role = serde_json::from_value(original.clone()).unwrap();
            assert!(
                !matches!(role, Role::Other(_)),
                "{tag} must resolve to a known variant, not Other"
            );
            assert_eq!(
                serde_json::to_value(&role).unwrap(),
                original,
                "{tag} must serialize back to its original spelling"
            );
        }
    }

    /// An unrecognized role lands in `Other` carrying the exact tag, and
    /// round-trips byte-for-byte -- the paired positive case for the
    /// control above, so neither test passes vacuously.
    #[test]
    fn unrecognized_role_round_trips_as_other() {
        let original = json!("moderator");
        let role: Role = serde_json::from_value(original.clone()).unwrap();
        match &role {
            Role::Other(tag) => assert_eq!(tag, "moderator"),
            other => panic!("expected Other, got {other:?}"),
        }
        assert_eq!(serde_json::to_value(&role).unwrap(), original);
    }

    fn text_turn(role: Role) -> Message {
        Message {
            role,
            content: MessageContent::Text("x".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: Map::new(),
        }
    }

    #[test]
    fn leading_system_turn_count_stops_at_first_non_system_turn() {
        use Role::{Assistant, System, Tool, User};
        let rows: Vec<(&str, Vec<Role>, usize)> = vec![
            ("empty", vec![], 0),
            ("single system", vec![System], 1),
            (
                "two leading then later system",
                vec![System, System, User, System],
                2,
            ),
            ("user first", vec![User, System], 0),
            ("assistant first", vec![Assistant, System], 0),
            (
                "unrecognized role first",
                vec![Role::Other("x".into()), System],
                0,
            ),
            ("tool splits the run", vec![System, Tool, System], 1),
        ];
        for (name, roles, expected) in rows {
            let messages: Vec<Message> = roles.into_iter().map(text_turn).collect();
            assert_eq!(
                leading_system_turn_count(&messages),
                expected,
                "row: {name}"
            );
        }
    }
}

#[cfg(test)]
#[path = "schema_thinking_tests.rs"]
mod thinking_tests;

#[cfg(test)]
#[path = "schema_thinking_object_tests.rs"]
mod thinking_object_tests;

#[cfg(test)]
#[path = "schema_null_member_tests.rs"]
mod null_member_tests;
