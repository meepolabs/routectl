#![deny(rustdoc::broken_intra_doc_links)]
#![warn(missing_docs)]
//! Core types and Provider trait for routectl.
//!
//! Schema follows the OpenRouter normalized shape so any client that speaks
//! OpenRouter speaks routectl. See `schema` for request/response types and
//! `provider` for the per-backend trait.

mod beta_assembly_report;
pub mod cache_control;
pub mod cache_decision;
pub mod cache_lifetime;
pub mod capability;
pub mod carrier_projection;
pub(crate) mod cloud_project;
pub mod config_dir;
pub mod content_part;
mod content_part_de;
pub mod context_reduction;
mod converse_errors;
mod doc_link;
pub mod eligibility;
pub mod error;
pub mod failure_class;
pub mod failure_scope;
mod finish_reason;
pub mod identity;
pub mod jwt;
pub mod log_safe;
mod member_slots;
mod message_extras;
pub mod parsed_error_body;
pub(crate) mod provider;
pub mod provider_kind;
pub(crate) mod reasoning_dialect;
pub mod reasoning_envelope;
pub mod reasoning_format;
pub mod reasoning_ingest;
pub mod refusal_reason;
mod replayed_reasoning;
mod reply_defect;
mod request_observation;
pub(crate) mod reserved;
pub mod safe_token;
pub mod schema;
pub(crate) mod schema_opaque;
pub mod system_content;
pub(crate) mod token_source;
pub mod tool_def;
pub(crate) mod tool_pairing;
mod translation_report;
pub mod upstream_meta;
pub mod upstream_reason;
mod upstream_scrub;
pub(crate) mod volatile;
pub mod warn_dedup;
pub mod wire_check;

/// Shared canonical-request / canonical-response builders for the
/// cross-crate contract tests. Compiled only under `cfg(test)` or the
/// `test-utils` feature so the fixtures never ship in release builds.
#[cfg(any(test, feature = "test-utils"))]
pub mod test_utils;

#[cfg(test)]
#[path = "source_walk_tests.rs"]
pub(crate) mod source_walk_tests;

pub use beta_assembly_report::{BetaAssembly, BetaAssemblyReport};
pub use cache_control::{
    Breakpoint, BreakpointPosition, CacheBreakpointSource, CacheControl, FrontSlot, FrozenFloor,
    OwnedBreakpoint, compute_frozen_floor, eligible_system_block_index, front_breakpoint_slot,
    mutable_suffix_start, system_block_is_wire_eligible, validate_source,
};
pub use cache_lifetime::{
    MAX_CACHE_LIFETIME_ENTRIES, format_cache_lifetime, parse_cache_lifetime,
    parse_cache_lifetime_member,
};
pub use capability::{
    BETA_ACCEPTED, CACHE_HIT, COMPUTER_USE, EVIDENCE_CLASSES, EvidenceSource, FORCED_TOOL_CHOICE,
    FailurePhase, PROMPT_CACHING, RECHECK_REFUSED, SCHEMA_MISMATCH, SCHEMA_PARSE,
    SEARCH_ABSENT_FORCED, SEARCH_BLOCKS, STRUCTURED_OUTPUT, SignalTier, THINKING, THINKING_BLOCKS,
    Verdict, WEB_SEARCH, WELL_KNOWN_CAPABILITY_KEYS, is_known_evidence_class,
    normalize_capability_key,
};
pub use carrier_projection::{Projectable, RequestPrefix, projection_bytes, write_projection};
pub use cloud_project::{CloudProjectCache, InMemoryProjectCache};
pub use content_part::{ContentPart, KnownContentPart, image_file_id};
pub use context_reduction::{
    ReductionDelta, ReductionOutcome, apply_json_minify, minify_json_whitespace,
};
pub use converse_errors::strip_converse_errors_prefix;
pub use eligibility::EligibilityReason;
pub use error::{DOCTOR_HINT, Error, Result};
pub use failure_class::{ReplayAttempt, ReplayRejection};
pub use failure_scope::{FailureScope, ScopeRow};
pub use finish_reason::{finish_reason_word, is_refused_or_cut, nearest_openai_finish_reason};
pub use log_safe::{
    DEFAULT_REDACT_PROMPTS, DEFAULT_TRACE_HEADERS, HDR_MSG_EGRESS, HDR_MSG_INGRESS,
    HDR_MSG_OUTGOING, HDR_MSG_UPSTREAM, LogKnob, LogKnobSource, MAX_PROVIDER_NAME_BYTES,
    MAX_TRACE_BODY_BYTES, REDACT_PROMPTS_ENV, StructuralSummary, TRACE_BODY_BYTES_ENV,
    TRACE_HEADERS_ENV, body_trace_enabled, bound_for_scrub, debug_upstream_error_body,
    debug_upstream_error_summary, extract_upstream_message, failed_read_for_log,
    header_trace_enabled, headers_to_json, hidden_error_text, holds_credential_key,
    is_hidden_or_control, is_redact_header, log_header_trace_status, log_redaction_status,
    log_trace_body_cap_status, process_env, redact_error_body_text, redact_parsed_error_body,
    redact_prompts_enabled, redact_prompts_in, render_operator_name, render_operator_text,
    resolve_redact_prompts, resolve_trace_body_bytes, resolve_trace_headers,
    sanitize_detail_for_log, sanitize_for_log, sanitize_for_log_with_cap, sanitize_upstream_body,
    sanitize_upstream_body_with_byte_cap, sanitize_upstream_body_with_cap, trace_body_cap,
    trace_egress_body, trace_egress_headers, trace_ingress_body, trace_ingress_headers,
    trace_outgoing_body, trace_outgoing_headers, trace_stream_summary, trace_structural_summary,
    trace_upstream_response_headers, trace_upstream_success_body, upstream_excerpt_for_log,
    upstream_label_for_log, upstream_words_for_log, wrap_stream_with_summary,
};
pub use message_extras::split_message_extras;
pub use parsed_error_body::{ParsedErrorBody, UpstreamBody, upstream_message_or_excerpt};
pub use provider::{ProbeOutcome, Provider};
pub use reasoning_dialect::{
    HistoryReasoning as CoreHistoryReasoning, ReasoningDialect as CoreReasoningDialect,
};
pub use reasoning_format::{
    ANTHROPIC_CLAUDE_V1, BEDROCK_MANTLE, CODEX_OAUTH, DEEPSEEK_V1, OPENAI_APIKEY,
    OPENAI_RESPONSES_V1, ReplayScheme, Replayability, VLLM_REASONING_V1,
    is_redacted_claude_thinking, is_replayable, is_responses_family, renders_reasoning_format,
    scheme_of, shown_reasoning_text, signed_claude_thinking,
};
pub use reasoning_ingest::normalize_reasoning_detail_payloads;
pub use refusal_reason::RefusalReason;
pub use replayed_reasoning::{
    RemovedReasoning, details_send_reasoning, is_replayed_format, remove_replayed_reasoning,
    replayed_envelope, sends_encrypted_reasoning, sent_signature,
};
pub use reply_defect::{ReplyDefect, ReplyFault, StreamFailureKind, read_reply};
pub use request_observation::{
    ObservationSnapshot, RequestObservation, ServedIdentity, SkipCounts, TriedModel, WalkCounts,
};
pub use reserved::is_canonical_request_key;
pub use safe_token::{MAX_SAFE_TOKEN_LEN, is_safe_token};
pub use schema::{
    AnthropicThinking, CacheCreation, ChatChunk, ChatReasoningKey, ChatRequest, ChatResponse,
    Choice, ChunkChoice, ChunkDelta, ForwardedBearer, Message, MessageContent, Reasoning,
    ReasoningConfig, ReasoningDetail, ReasoningDetailKind, RequestProvenance,
    ResponsesCacheBreakpoint, ResponsesInputItemMembers, ResponsesItemMemberEntry,
    ResponsesPassthroughItem, ResponsesTurnItem, ResponsesTurnItemKind, ResponsesTurnItems, Role,
    RoutectlInternal, ThinkingObject, TokenCount, Usage, UsageDelta, leading_system_turn_count,
};
pub use schema_opaque::OpaqueSseEvent;
pub use system_content::{SystemBlock, SystemContent};
pub use token_source::{AuthRecovery, Credential, CredentialIdentity, StaticToken, TokenSource};
pub use tool_def::{ChatFunctionForm, CustomTool, ToolDef};
pub use tool_pairing::{ToolPairingDefect, ToolPairingError, validate_tool_pairing};
pub use translation_report::{TranslationKey, TranslationReason, TranslationReport};
pub use upstream_meta::{
    AnthropicUnifiedQuota, CodexQuota, MessageItemKey, MessageItemKeys, OpenAiChatEnvelope,
    OpeningUsage, OpeningUsageOrigin, ResponsesEnvelope, ResponsesItemMembers,
    ResponsesMessageItem, ResponsesMessagePart, UpstreamMeta, UsageInputSource, renders_unknowns,
};
pub use upstream_reason::UpstreamReason;
pub use upstream_scrub::{
    names_aws_principal, scrub_upstream_text, scrub_upstream_value, upstream_text_for_log,
};
pub use volatile::{
    CallerPrefixAdvisory, CallerPrefixFinding, PrefixComponent, VolatileConfidence, VolatileKind,
    VolatileReport, scan_caller_prefix_advisory, scan_volatile,
};
pub use warn_dedup::{CappedWarnSet, WarnDecision};

/// Cross-crate cap on `body_excerpt` fields in upstream-error tracing
/// logs. Sized to fit a typical AWS IAM error body (User ARN + action +
/// resource ARN runs ~300 chars) plus headroom, while keeping log lines
/// scannable. Used by both the bedrock and openai-compat providers so
/// operators see consistent excerpt lengths across `body_excerpt=...`
/// fields when grepping logs.
pub const MAX_LOG_BODY_EXCERPT: usize = 512;

/// Shared producer/consumer ceiling on an upstream request-fault error
/// body that the capability matcher re-parses as JSON to extract the
/// rejected field. A request-fault (400/422) provider stores the raw
/// envelope in `Error::Upstream.body` UP TO this cap, and the matcher
/// parses `body` only when it is within the SAME cap -- so the two ends
/// cannot drift and truncate a real envelope into invalid JSON. Distinct
/// from [`MAX_LOG_BODY_EXCERPT`], which bounds the shorter, always-capped
/// excerpt rendered into logs; the log excerpt stays 512 even where the
/// matcher's source body grows to this ceiling. Sized to admit a verbose
/// validation envelope while bounding the JSON a hostile upstream can
/// force the routing path to parse.
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
