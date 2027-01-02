#![deny(rustdoc::broken_intra_doc_links)]
#![warn(missing_docs)]
//! Provider implementations.
//!
//! At least one provider feature (`openai-compat`, `anthropic-api`,
//! `openai-responses`, `gemini`, `bedrock`) must be enabled; a build with
//! none is rejected at compile time.
//!
//! The default build includes `openai-compat`, `anthropic-api`, and
//! `bedrock`. To build this providers library without the AWS SDK
//! dependency tree:
//!
//!   cargo check -p routectl-providers --no-default-features \
//!     --features openai-compat,anthropic-api
//!
//! The OpenAI chat-lane rule (which model ids drop sampling params and send
//! `max_completion_tokens`) lives in `model_profile` as one predicate. Only
//! the openai-compat egress reads it, so it is gated on that feature to stay
//! dead-code-free in lean single-feature builds.

// A build with no provider feature is not a supported target: this crate
// exists to hold provider implementations, and every provider feature is
// what pulls in `reqwest`. Without this guard the failure surfaces as ten
// unresolved-import errors in `http_client` / `header_trace` instead of the
// actual requirement.
#[cfg(not(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
)))]
compile_error!(
    "routectl-providers requires at least one provider feature \
     (openai-compat, anthropic-api, openai-responses, gemini, bedrock). \
     For the leanest supported build use: \
     --no-default-features --features openai-compat,anthropic-api"
);

/// Test-only global allocator: lets a test assert that an egress path
/// allocates independently of an input's size. Only compiled into the lib
/// test binary, never into the shipped library, and only with the one lane
/// whose tests measure allocations -- elsewhere `count_allocs` is dead code.
#[cfg(all(test, feature = "openai-responses"))]
#[global_allocator]
static ALLOC_PROBE: alloc_probe::ProbeAllocator = alloc_probe::ProbeAllocator;

#[cfg(all(test, feature = "openai-responses"))]
pub(crate) mod alloc_probe;

// Collection-time bounding for the diagnostic samples the egresses attach to
// aggregated WARN records. Dependency-free, so the gate is on the lanes that
// actually collect samples rather than on any one provider: the two
// anthropic-vocabulary egresses plus the OpenAI-Responses one. A gemini-only
// build collects no samples and would otherwise carry the whole module dead.
#[cfg(any(
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-responses"
))]
pub(crate) mod bounded_diagnostics;

#[cfg(feature = "openai-compat")]
pub(crate) mod model_profile;

// The reasoning-format vocabulary, shared by every lane that tags Anthropic
// reasoning details, and its log rendering, used by the two egresses that
// report skipped foreign-dialect reasoning details by tag.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-compat",
    feature = "openai-responses"
))]
pub(crate) mod skipped_format;

// Shared leak-guard: log once per request at DEBUG naming which of the canonical
// sampling knobs (`n`, `seed`, `logprobs`, `top_logprobs`, `logit_bias`,
// `presence_penalty`, `frequency_penalty`) an egress received but cannot
// translate; each caller passes the subset it does honor. Gated on the
// egresses that call in; openai-compat forwards them under their canonical
// names and never calls in.
#[cfg(any(
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "gemini",
    feature = "openai-responses"
))]
pub(crate) mod sampling_drop_guard;

// Reqwest-backed, so gated on "any provider feature" rather than left
// unconditional: a build with no provider has no `reqwest`, and this gate is
// what lets the crate-level `compile_error!` above be the only error reported.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
pub(crate) mod http_client;
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
pub use http_client::{is_valid_user_agent, loggable_url, unreachable_text};

// Shared single-shot reachability probe for the HTTP-based egresses
// (`Provider::probe`). Gated on the three OpenAI/Anthropic-shape
// providers that share the GET-a-free-models-list mechanic; bedrock
// probes its credential chain directly and needs nothing here.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses"
))]
pub(crate) mod probe;

// Shared effort helpers for the egresses. Unconditional (no
// feature gate) because its ungated surface is dependency-free and is exported
// to `routectl-router`, which imports `VALID_EFFORT_TOKENS` (the single source
// of truth for the valid effort vocabulary) regardless of which provider
// features this crate was built with.
pub mod effort;

// Process-wide translation-drop counters, keyed on (lane, drop_class).
// Unconditional (no feature gate), same rationale as `effort`: dependency-free
// and exported to `routectl-router` so its metrics snapshot can read the
// counters regardless of which provider features this crate was built with.
pub mod translation_drop_metrics;

// Process-wide missing-stream-terminal counter. Unconditional for the same
// reason as `translation_drop_metrics`: the router's metrics snapshot reads it
// whatever provider features this crate was built with.
pub mod stream_terminal_metrics;

// What each egress tells the router about the thinking, structured-output and
// forced-choice controls its finished body went out without.
pub(crate) mod withheld_capability;
pub use withheld_capability::{
    egress_can_forbid_calls, egress_carries_tool, egress_states_one_call, egress_withholds_choice,
};

// A choice that limits a turn to some of its tools, per egress format.
pub(crate) mod allowed_tools;
pub use allowed_tools::without_allowed_list;

// The carried-tool rule agrees with the body each egress builds.
#[cfg(all(
    test,
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
mod carried_tool_egress_tests;

// Tools that are no functions reach an Anthropic-shaped body only from a client
// of that format.
#[cfg(all(
    test,
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
mod foreign_tool_kind_egress_tests;

// What each egress sends for a choice that limits a turn to some of its tools.
#[cfg(all(
    test,
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
mod allowed_tools_tests;

// The effort answer agrees with the body each egress builds.
#[cfg(all(
    test,
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
mod effort_egress_tests;

// Each egress reports the controls its finished body went out without.
#[cfg(all(test, feature = "anthropic-api", feature = "bedrock"))]
mod withheld_capability_egress_tests;

// Shared helpers for the Bedrock mantle lanes. The URL builders and the
// service-scope constant are pure and dependency-free, so they stay
// unconditional (`routectl-router` derives lane base URLs from a region
// without pulling in the AWS SDK); only the `sign` wrapper, which reaches
// into the bedrock signer, is gated on `bedrock`.
pub mod mantle;

// Canonical AWS region parsing shared by every region-derived endpoint
// builder and signer. Unconditional and dependency-free for the same reason
// as `mantle`. Only the yes/no check and its error leave the crate (the
// router's config validation); partitions and DNS suffixes stay internal.
pub(crate) mod aws_region;
pub use aws_region::{InvalidAwsRegion, validate_aws_region};

// Bedrock model-id vendor classification. Unconditional and dependency-free:
// the router's config gates read it whatever provider features are enabled.
pub mod anthropic_family;

// Shared, lazily-gated dir-2 / dir-3 header-trace helpers. Gated like
// `http_client` (both lean on `reqwest`, which any provider feature pulls
// in); every provider calls into it, so there is no dead code in a
// feature-gated build.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
pub(crate) mod header_trace;

// Shared WARN emitter for upstream HTTP failures. Folds the
// 401/403-vs-else auth-warn split into one place so every egress emits
// the same message wording and field shape. Gated on the egress
// features that produce upstream errors (every provider does).
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod upstream_log;

// Shared end-of-stream verdict for the egress lanes whose wire closes each
// turn with an explicit terminal event; each lane injects its own predicate.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "openai-compat",
    feature = "gemini"
))]
pub(crate) mod stream_completion;

// The one reader of event streams, for every lane whose wire is one.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod event_stream;

// The error a broken event stream ends in, and the log of tolerated defects.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod reply_read;

// Shared parser for the standard HTTP `Retry-After` response header.
// Gated on the provider features that bring in `reqwest` + `time`
// (every provider does). The module stays crate-internal; only the parser
// is exported, for callers outside the provider egresses that read a
// vendor's rate-limit reply themselves.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod retry_after;
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-responses",
    feature = "gemini"
))]
pub use retry_after::parse_retry_after;

// Shared lifter for the upstream provider correlation id (`x-request-id` /
// `x-oai-request-id` / `cf-ray`) off a response header map. Same feature
// gate + crate-internal visibility as `retry_after`: provider egresses call
// it directly at the error seam, and the router only ever sees the lifted
// id via `Error::Upstream`.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod upstream_request_id;

// The one read of a non-success upstream response (capped body, gated
// Retry-After, correlation id, AWS header lift, classifier tokens). Every
// HTTP lane routes its error mapping through it; the AWS half inside is
// gated on the lanes that can front a Bedrock upstream.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod upstream_error;

// Scope rows are recognized only on the Anthropic OAuth lane.
#[cfg(feature = "anthropic-api")]
pub(crate) mod upstream_scope;

#[cfg(all(
    test,
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses"
))]
mod seat_reason_tests;

#[cfg(all(
    test,
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "gemini",
    feature = "openai-compat",
    feature = "openai-responses"
))]
mod rate_limit_line_tests;

#[cfg(all(
    test,
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "gemini",
    feature = "openai-compat",
    feature = "openai-responses"
))]
mod error_text_log_tests;

// Shared tool-call id charset sanitizer. Anthropic and Bedrock Converse
// require `tool_use.id` to match `^[a-zA-Z0-9_-]+$`; an OpenAI-origin id
// with `.`/`:`/`/` 400s the upstream. Applied at every id-emit site and
// every tool_result correlation site so a sanitized id and its result
// stay equal. Gated on anthropic-api / bedrock (the egresses that enforce
// the charset) so a lean openai-compat-only build carries no dead code.
#[cfg(any(
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-responses"
))]
pub(crate) mod tool_id;

// Readings of Anthropic-shape tool result blocks (inline media, the
// `tool_reference` text form) shared by the egresses that rebuild those
// blocks for another wire.
pub(crate) mod tool_result_blocks;

// Shared reading of OpenAI-shape `Message.tool_calls` entries. The
// bedrock-converse and openai-responses egresses re-emit those calls as
// their native tool-use items so a following tool_result turn is not
// orphaned upstream; both consume its parse step, while the anthropic-api
// and gemini egresses keep their own. All four refuse a past freeform call
// through it; the openai-compat egress sends one as written.
#[cfg(any(
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "gemini",
    feature = "openai-responses"
))]
pub(crate) mod tool_calls;

// Shared filter that drops the Claude Code billing/attribution system
// block before any egress forwards it to an upstream. Used by every
// provider egress.
#[cfg(any(
    feature = "openai-compat",
    feature = "bedrock",
    feature = "openai-responses",
    feature = "anthropic-api",
    feature = "gemini"
))]
pub(crate) mod system_filter;
#[cfg(any(
    feature = "openai-compat",
    feature = "bedrock",
    feature = "openai-responses",
    feature = "anthropic-api",
    feature = "gemini"
))]
pub use system_filter::is_billing_attribution_block;

// Placement of later system turns into the adjacent user message, shared by
// the egresses whose wire has no in-message system role.
#[cfg(any(feature = "bedrock", feature = "gemini"))]
pub(crate) mod later_turn_placement;

// Body re-signer for the billing-header checksum. When routectl mutates
// the canonical body on the egress path (effort injection, tool-id
// sanitize, signature strip), any checksum the ingress client computed
// is invalidated. This module re-signs the existing billing block
// in-place so the bytes transmitted match an upstream recompute.
#[cfg(feature = "anthropic-api")]
pub(crate) mod claude_signing;

// Shared Anthropic `error.type` -> synthetic HTTP status mapping. Both
// the native Anthropic SSE path and the Bedrock-Converse eventstream map
// in-stream error events through this one table so they classify
// identically to the sync path. Gated on the two anthropic-vocabulary
// egresses (crate-level, NOT bedrock-only, so the lean anthropic-api
// build sees it); a lean openai-compat-only build carries no dead code.
#[cfg(any(feature = "anthropic-api", feature = "bedrock"))]
pub(crate) mod anthropic_error;

// The withheld client-beta decision both anthropic-vocabulary egresses apply
// before the wire. Gated like `anthropic_error`, so the lean anthropic-api
// build carries it and an openai-compat-only build does not.
#[cfg(any(feature = "anthropic-api", feature = "bedrock"))]
pub(crate) mod beta_withhold;
#[cfg(any(feature = "anthropic-api", feature = "bedrock"))]
pub use beta_withhold::THINKING_DISPLAY_UPDATES_BETA;

// Shared redaction + token lift for AWS/Bedrock upstream error envelopes. A
// 403 AccessDenied body names the caller principal ARN, account id, and
// resource ARN; the single classifier here keeps that out of both the
// client-facing message and the log line. Used by the native bedrock lane,
// the anthropic-api mantle lift, AND both OpenAI readers (which lift AWS
// tokens as a fallback when a mantle upstream returns a flat AWS envelope
// instead of the native error shape), so it is crate-level -- every lane
// that can front a mantle (Bedrock) upstream sees it, and no lane links the
// AWS SDK just to redact an error body.
#[cfg(any(
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses"
))]
pub(crate) mod aws_error;

// The AWS exception-discriminator vocabulary, re-exported for the downstream
// crates that gate on a `__type` / `x-amzn-errortype` token. Every consumer
// compares through `aws_exception_type_is` (or the already-stripped
// `upstream_type` the lift lands) so the namespaced wire form
// (`com.amazon.coral.validate#ValidationException`) can never be silently
// missed by an exact match against the bare name. `is_client_safe_token` is
// the bound a client-facing `error.type` / `error.code` / correlation id must
// pass, so the cli envelope sinks apply the same verdict the 403 scrub does.
// The rest of `aws_error` stays crate-private: the redaction and lift entry
// points are lane-internal.
#[cfg(any(
    feature = "anthropic-api",
    feature = "bedrock",
    feature = "openai-compat",
    feature = "openai-responses"
))]
pub use aws_error::{VALIDATION_EXCEPTION_TYPE, aws_exception_type_is, is_client_safe_token};

// Egress-side wire-tap reporting: deposit the bytes sent and declare the
// body edits made on the way. Gated on the egresses that report through it.
#[cfg(any(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini",
    feature = "anthropic-api"
))]
pub(crate) mod wire_declare;

// The unmodeled members of cache markers, and which of them each
// Anthropic-shaped or Converse egress removes.
#[cfg(feature = "anthropic-api")]
pub(crate) mod cache_marker_members;

// The managed-key predicate shared by every egress whose extras merge drops
// routectl-written keys (bedrock implies anthropic-api; openai-responses
// forwards an allowlist instead), and the carried-member withhold every
// translating egress shares.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod managed_keys;

// The client's choice about parallel tool calls, which every egress reads
// from either form it is written in.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod parallel_tools;

// Plain-text prior-turn reasoning, which the egresses that replay only signed
// or encrypted reasoning remove, declare and count.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod plaintext_reasoning;

// Prior-turn refusals, which each egress sends as text when its wire has no
// place for the form the client wrote. Bedrock implies `anthropic-api`.
#[cfg(any(
    feature = "anthropic-api",
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini"
))]
pub(crate) mod history_refusal;

// The Responses-dialect reasoning remainder, which the Anthropic-shaped and
// Converse egresses declare removed and count when a control is lost.
#[cfg(feature = "anthropic-api")]
pub(crate) mod responses_reasoning;

#[cfg(any(feature = "openai-compat", feature = "openai-responses"))]
pub mod conversation_identity;

#[cfg(feature = "openai-compat")]
pub mod openai_compat;

#[cfg(feature = "anthropic-api")]
pub mod anthropic_api;

// The operator's own value for a client-identity body key an egress
// withholds from a third-party upstream, and the declaration of the withhold.
#[cfg(any(feature = "bedrock", feature = "openai-responses"))]
pub(crate) mod operator_extras;

#[cfg(feature = "bedrock")]
pub mod bedrock;

#[cfg(feature = "openai-responses")]
pub mod openai_responses;

#[cfg(feature = "gemini")]
pub mod gemini;

// Cross-lane guard for the opening-role-chunk contract. Needs all four
// role-emitting egress lanes compiled in.
#[cfg(all(
    test,
    feature = "gemini",
    feature = "openai-responses",
    feature = "anthropic-api",
    feature = "bedrock"
))]
mod streaming_role_parity_tests;

// Cross-lane guard: a Responses hosted-MCP tool and its credentials reach a
// Responses upstream unchanged and no Anthropic-shaped or Converse body.
#[cfg(all(
    test,
    feature = "openai-responses",
    feature = "anthropic-api",
    feature = "bedrock"
))]
mod hosted_mcp_tool_egress_tests;

// Cross-lane guard: the Responses hosted web search tool is withheld from an
// Anthropic-shaped body, while Anthropic's own dated tool still ships.
#[cfg(all(test, feature = "anthropic-api", feature = "bedrock"))]
mod hosted_web_search_tool_egress_tests;

// Cross-lane guard: a Chat client's function tool reaches every egress in
// that egress's own function shape, and its unmodeled members reach only the
// openai-compat wire.
#[cfg(all(
    test,
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
mod chat_function_tool_egress_tests;

// Conversion of a hosted web search between Claude's format and OpenAI
// Responses. Gated on the egresses that send or receive one of the two.
#[cfg(any(feature = "anthropic-api", feature = "openai-responses"))]
pub(crate) mod hosted_search;
#[cfg(feature = "anthropic-api")]
pub use hosted_search::converted_search_ran;

// Which client search results Bedrock Converse is sent as its own block.
#[cfg(feature = "bedrock")]
pub(crate) mod search_results;
#[cfg(feature = "bedrock")]
pub use search_results::converse_can_send_search_results_as_json;

/// Always false: a build without `bedrock` has no Converse egress. The router
/// asks whatever provider features it has.
#[cfg(not(feature = "bedrock"))]
pub const fn converse_can_send_search_results_as_json(_: &routectl_core::ChatRequest) -> bool {
    false
}

// Every lane's request entry counts a client request once per observation
// slot, and once per call without one.
#[cfg(all(
    test,
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
mod translation_drop_observation_tests;

// Every terminal-checked lane counts a cut stream once on the request's slot
// and on the process total, and counts nothing else.
#[cfg(all(
    test,
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "bedrock",
    feature = "gemini"
))]
mod stream_terminal_observation_tests;

// Every lane tells a reply it could not read from a cut, a stop of its own and
// a provider error by the error the reply ends in.
#[cfg(all(
    test,
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "bedrock",
    feature = "gemini"
))]
mod reply_read_failure_tests;

// Every lane carrying its own excerpt of an upstream error body renders the
// error with each credential redacted before the excerpt cut.
#[cfg(all(
    test,
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
mod carried_excerpt_scrub_tests;

// An absent, a zero and a positive cache-read count on every adapter.
#[cfg(all(
    test,
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
mod cache_read_presence_tests;

// Several thinking blocks and tool calls in one Messages reply stay in order
// through both lanes that parse that reply shape.
#[cfg(all(test, feature = "anthropic-api", feature = "bedrock"))]
mod anthropic_reply_order_tests;

// Each provider's own `provider_kind=` token agrees with the shared table.
#[cfg(test)]
mod provider_kind_tests;
