//! Ingress adapter trait and shared types.
//!
//! routectl supports multiple ingress dialects: OpenAI Chat Completions
//! (`/v1/chat/completions`) and, in v0.4.0, Anthropic Messages
//! (`/v1/messages`). Each adapter knows how to:
//!
//! 1. Parse a request body into the canonical `ChatRequest`.
//! 2. Render a canonical `ChatResponse` into wire JSON for the client.
//! 3. Render a canonical `ChatChunk` into one or more SSE events.
//! 4. Produce an end-of-stream marker (e.g. OpenAI's `[DONE]`,
//!    Anthropic's `message_stop`).
//!
//! The trait is small on purpose: anything beyond translation belongs in
//! the router (alias resolution, retry, fallback) or core.

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::TryRng;
use rand::rngs::SysRng;
use std::collections::{BTreeMap, HashSet};

use routectl_core::wire_check::IngressDialect;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ContentPart, Error, KnownContentPart, Message,
    MessageContent, RefusalReason, Result, Role, SystemBlock, SystemContent, renders_unknowns,
};
use routectl_providers::{is_billing_attribution_block, is_client_safe_token};
use serde_json::Value;

pub mod anthropic;
pub(crate) mod conversation_key;
pub mod openai;
pub mod openai_responses;
mod openai_search;
mod openai_tool_identity;
mod response_edits;
pub mod session_key;
pub(crate) mod shown_choice;
mod shown_opening;

pub use conversation_key::ConversationKeySalt;
pub use response_edits::ResponseEdits;
pub use shown_opening::ShownOpening;

/// Header used by harnesses that can override the canonical `model`
/// field directly to pin routing to a specific configured alias.
pub const ALIAS_HEADER: &str = "x-routectl-alias";

/// Seam header the MITM front-proxy (`proxy::split`) stamps on the
/// re-injected api.anthropic.com inference leg, and ONLY that leg. It is a
/// HINT consumed by the forwarded-mode capture gate in
/// `handlers::ingress_handle`; the config-side per-provider forwarded
/// credential (`Router::has_forwarded_provider`) is the real authority.
/// Shared between the proxy set site and the ingress read site so the two
/// cannot drift on the literal.
pub(crate) const MITM_PROXIED_HEADER: &str = "x-routectl-mitm-proxied";

/// Number of random bytes backing [`MitmSeamNonce`] -- 128 bits, ample
/// guess-resistance for a loopback-only, per-process value whose only job is
/// proving "this request came through the reinject leg", not resisting a
/// cryptographic adversary.
const MITM_SEAM_NONCE_BYTES: usize = 16;

/// Per-process random value that makes `MITM_PROXIED_HEADER` unspoofable
/// in practice. The MITM front-proxy's re-inject leg (`proxy::split`) is the
/// ONLY legitimate stamper: it stamps this exact value, generated once at
/// server bootstrap (`server::serve_on_listener`) and shared
/// with every ingress checker (`handlers::pure_proxy_admission`,
/// `handlers::ingress_handle`) via `AppState`.
///
/// Bare `headers.contains_key(...)` used to be the whole check -- any direct
/// caller could set the header and be treated as having arrived through the
/// MITM inference path. `MitmSeamNonce::is_present_in` instead compares the
/// header's VALUE against this nonce: a wrong value and a missing header are
/// BOTH `false` (indistinguishable seam-absent), so a spoofer gains nothing
/// over sending no header at all.
///
/// Plain byte-equality (not constant-time) is deliberate: the threat model
/// is a local, loopback-only caller guessing an exact 128-bit value, not a
/// remote timing side channel.
pub struct MitmSeamNonce(String);

impl MitmSeamNonce {
    /// Generate a fresh nonce from the OS CSPRNG. Panics if the CSPRNG
    /// fails -- mirrors `routectl_auth::oauth::pkce::Pkce::generate`: on
    /// Linux/macOS this means the kernel is out of entropy at boot, which is
    /// unrecoverable for any cryptographic use in this process anyway.
    pub fn generate() -> Self {
        let mut bytes = [0u8; MITM_SEAM_NONCE_BYTES];
        SysRng
            .try_fill_bytes(&mut bytes)
            .expect("SysRng failed to fill the MITM seam nonce");
        Self(URL_SAFE_NO_PAD.encode(bytes))
    }

    /// The exact `HeaderValue` the reinject leg stamps and every checker
    /// compares against.
    pub fn header_value(&self) -> HeaderValue {
        HeaderValue::from_str(&self.0).expect("base64url output is always a valid header value")
    }

    /// `true` only when `headers` carries [`MITM_PROXIED_HEADER`] with a
    /// value that matches this nonce byte-for-byte. A wrong value and an
    /// absent header both return `false`.
    pub(crate) fn is_present_in(&self, headers: &HeaderMap) -> bool {
        headers
            .get(MITM_PROXIED_HEADER)
            .is_some_and(|v| v.as_bytes() == self.0.as_bytes())
    }
}

impl std::fmt::Debug for MitmSeamNonce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MitmSeamNonce(<redacted>)")
    }
}

/// Fallback wire `error.type` for a non-status error -- a render or
/// transport failure that carries no HTTP status to classify. Status-
/// bearing upstream errors instead map through `anthropic_error_type`.
/// Matches the Anthropic SSE `error.type` vocabulary
/// (`api_error` / `overloaded_error` / ...) which both OpenAI and
/// Anthropic clients tolerate. Routed through one constant so the
/// dialect impls and their tests cannot drift on the magic string.
pub(crate) const STREAM_ERROR_TYPE: &str = "api_error";

/// Character cap on a stream terminal error message. Control characters are
/// filtered as in a log field, but the cap must exceed the longest message
/// the handler builds (lead-in, the bounded upstream detail and its truncation
/// marker, the reason suffix), or the terminal event would cut the detail the
/// non-stream envelope delivers whole.
pub(crate) const STREAM_ERROR_MESSAGE_CAP: usize = 2 * routectl_core::MAX_LOG_BODY_EXCERPT;

/// Resolved classifier for a mid-stream terminal error event, derived
/// from the upstream `Error` so the terminal SSE event carries a
/// status-aware (and, when present, upstream-aware) `error.type` instead
/// of a hardcoded `api_error`. Built once in the handler and handed to
/// each dialect's `render_error_eos`, which reads the field matching its
/// wire shape.
///
/// - `anthropic_type`: the Anthropic-vocabulary `error.type` (delegated
///   to `handlers::ingress_handle::anthropic_error_type` so stream and
///   non-stream agree on every status -> vocab mapping, including
///   `rate_limit_error` for 429, `overloaded_error` for 503/529, and
///   upstream-supplied valid-vocab pass-through).
/// - `openai_type` / `openai_code`: the upstream's own classifier when
///   present, else the Anthropic type / a generic fallback -- mirroring
///   the non-stream OpenAI envelope so stream and non-stream agree.
#[derive(Debug, Clone)]
pub struct StreamErrorClass {
    pub anthropic_type: String,
    pub openai_type: String,
    pub openai_code: String,
}

impl StreamErrorClass {
    /// Derive the terminal-error classifier from the upstream `Error`.
    /// An upstream type or code failing [`is_client_safe_token`] is dropped,
    /// so the status-mapped class stands in for it. A local refusal carries
    /// its own type on every field and a local credential error the class
    /// its non-stream envelope carries; any other non-`Upstream` error
    /// (render failures, transport errors with no HTTP status) falls back to
    /// the generic `api_error` bucket.
    pub(crate) fn from_error(e: &Error) -> Self {
        match e {
            Error::Upstream {
                status,
                upstream_type,
                upstream_code,
                ..
            } => {
                let upstream_type = upstream_type.as_deref().filter(|t| is_client_safe_token(t));
                let upstream_code = upstream_code.as_deref().filter(|c| is_client_safe_token(c));
                let st = StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY);
                let anthropic_type = crate::handlers::ingress_handle::anthropic_error_type(
                    "upstream_error",
                    st,
                    upstream_type,
                )
                .to_string();
                let openai_type =
                    upstream_type.map_or_else(|| anthropic_type.clone(), str::to_string);
                let openai_code = upstream_code
                    .or(upstream_type)
                    .map_or_else(|| anthropic_type.clone(), str::to_string);
                Self {
                    anthropic_type,
                    openai_type,
                    openai_code,
                }
            }
            Error::Credential { .. } => {
                let (status, err_type) = crate::handlers::ingress_handle::error_status_and_type(e);
                let anthropic_type =
                    crate::handlers::ingress_handle::anthropic_error_type(err_type, status, None)
                        .to_string();
                Self {
                    anthropic_type,
                    openai_type: err_type.to_string(),
                    openai_code: err_type.to_string(),
                }
            }
            Error::LocalRefusal { .. } | Error::CapabilityUnsupportedEverywhere { .. } => {
                let local = crate::handlers::ingress_handle::LOCAL_REFUSAL_TYPE.to_string();
                Self {
                    anthropic_type: local.clone(),
                    openai_type: local.clone(),
                    openai_code: local,
                }
            }
            Error::LocallyUnavailable { reason, .. } => {
                let token = reason.as_str().to_string();
                Self {
                    anthropic_type: token.clone(),
                    openai_type: token.clone(),
                    openai_code: token,
                }
            }
            _ => Self {
                anthropic_type: STREAM_ERROR_TYPE.to_string(),
                openai_type: STREAM_ERROR_TYPE.to_string(),
                openai_code: STREAM_ERROR_TYPE.to_string(),
            },
        }
    }
}

/// The leading system-role messages one [`lift_system_messages`] call moved
/// into `req.system`, named by their index in `messages` before the lift, so
/// an ingress declares exactly the edits the lift made. A system message it
/// left in place (after the leading run, or one that stays in place) is not
/// named.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LiftedSystem {
    /// Pre-lift indices of the lifted messages, ascending.
    pub(crate) indices: Vec<usize>,
    /// Whether the first lifted message carried flat `Text` content.
    pub(crate) first_was_text: bool,
}

/// Lift the text of the leading run of `Role::System` messages in
/// `req.messages` (every one before the first message of another role, see
/// [`routectl_core::leading_system_turn_count`]) into `req.system` and
/// remove those messages from the array. Returns which messages were
/// lifted. No-op when the conversation does not open with a System message.
///
/// A System message after the leading run is an instruction at its
/// position, not part of the system prompt: it stays in `req.messages` at
/// its index as `Role::System`, and each egress places it. Lifting it would
/// move it to the start and change the system prefix a prompt cache keys on.
///
/// A System message carrying any non-text part (an image, a document, a
/// forward-compat part) or unmodeled members (on the message or on a text
/// part) is NOT lifted: `req.system` holds text only, so the whole message
/// stays in `req.messages` at its position, untouched, and each egress
/// forwards it or counts what its wire cannot carry. A message mixing text
/// and non-text parts stays whole too; splitting it would reorder its text
/// ahead of the parts it was written beside.
///
/// Lifting strategy:
/// - `MessageContent::Text` messages contribute a `SystemBlock` with no
///   `cache_control` (same as before v0.7.0).
/// - `MessageContent::Parts` messages contribute one `SystemBlock` per text
///   part, preserving `cache_control` and `citations` from each part.
///
/// Output shape:
/// - When no lifted block carries `cache_control` or `citations` and no
///   entry is a billing/attribution block, the result is concatenated into
///   `SystemContent::Text` (backward-compatible).
/// - When any block carries `cache_control` or `citations`, the result is
///   `SystemContent::Blocks` so the per-block cache breakpoints survive the
///   ingress boundary and reach the Anthropic / Bedrock egress intact.
/// - When the existing system text or any lifted block is a billing/
///   attribution block, the result is also `SystemContent::Blocks`, so each
///   egress withholds that block alone instead of testing a joined string.
pub(crate) fn lift_system_messages(req: &mut ChatRequest) -> LiftedSystem {
    let mut lifted = LiftedSystem::default();
    let leading = routectl_core::leading_system_turn_count(&req.messages);
    if !req.messages[..leading].iter().any(is_liftable) {
        return lifted;
    }
    let mut lifted_blocks: Vec<SystemBlock> = Vec::new();
    let mut kept = Vec::with_capacity(req.messages.len());
    for (index, m) in req.messages.iter().enumerate() {
        if index >= leading || !is_liftable(m) {
            kept.push(m.clone());
            continue;
        }
        if lifted.indices.is_empty() {
            lifted.first_was_text = matches!(m.content, MessageContent::Text(_));
        }
        lifted.indices.push(index);
        match &m.content {
            MessageContent::Text(t) => {
                lifted_blocks.push(SystemBlock {
                    kind: "text".into(),
                    text: t.clone(),
                    cache_control: None,
                    citations: None,
                    extras: serde_json::Map::new(),
                });
            }
            MessageContent::Parts(parts) => {
                for p in parts {
                    if let ContentPart::Known(KnownContentPart::Text {
                        text,
                        citations,
                        cache_control,
                        extras: _,
                    }) = p
                    {
                        lifted_blocks.push(SystemBlock {
                            kind: "text".into(),
                            text: text.clone(),
                            cache_control: cache_control.clone(),
                            citations: citations.clone(),
                            extras: serde_json::Map::new(),
                        });
                    }
                }
            }
            MessageContent::Null => {}
        }
    }
    req.messages = kept.into();

    if lifted_blocks.is_empty() {
        return lifted;
    }

    let needs_blocks = lifted_blocks
        .iter()
        .any(|b| b.cache_control.is_some() || b.citations.is_some())
        || carries_billing_attribution(req.system.as_ref(), &lifted_blocks);

    match req.system.take() {
        Some(SystemContent::Text(existing)) if !needs_blocks => {
            let lifted_text = lifted_blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            req.system = Some(SystemContent::Text(format!("{existing}\n{lifted_text}")));
        }
        Some(SystemContent::Text(existing)) => {
            let mut blocks = vec![SystemBlock {
                kind: "text".into(),
                text: existing,
                cache_control: None,
                citations: None,
                extras: serde_json::Map::new(),
            }];
            blocks.extend(lifted_blocks);
            req.system = Some(SystemContent::Blocks(blocks));
        }
        Some(SystemContent::Blocks(mut blocks)) => {
            blocks.extend(lifted_blocks);
            req.system = Some(SystemContent::Blocks(blocks));
        }
        None if !needs_blocks => {
            let lifted_text = lifted_blocks
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            req.system = Some(SystemContent::Text(lifted_text));
        }
        None => {
            req.system = Some(SystemContent::Blocks(lifted_blocks));
        }
    }
    lifted
}

/// Join each choice's text answer into the single text a client of another
/// dialect gets for it. The Messages parser keeps text blocks apart so a
/// Messages render can return their boundaries, citations and members;
/// other parsers keep them apart only for members. Text parts another
/// upstream sent apart with no members, and content with any other part,
/// stay as they are.
pub(crate) fn join_text_kept_apart(resp: &mut ChatResponse) {
    let from_messages = renders_unknowns(IngressDialect::Anthropic, resp.upstream_meta.as_ref());
    for choice in &mut resp.choices {
        if let Some(text) = text_kept_apart(&choice.message.content, from_messages) {
            choice.message.content = MessageContent::Text(text);
        }
    }
}

/// The OpenAI finish reason nearest to a stop reason of Claude or Bedrock
/// that the provider parsers pass through as it is; `None` for a reason with
/// no near one (`pause_turn`) and for any other value.
pub(crate) fn nearest_openai_finish_reason(reason: &str) -> Option<&'static str> {
    match reason {
        "refusal" | "guardrail_intervened" | "content_filtered" => Some("content_filter"),
        "model_context_window_exceeded" => Some("length"),
        _ => None,
    }
}

/// The joined text of a `content` made only of text parts, when they come
/// from a Messages upstream or at least one carries members.
fn text_kept_apart(content: &MessageContent, from_messages: bool) -> Option<String> {
    let MessageContent::Parts(parts) = content else {
        return None;
    };
    let mut kept_apart = from_messages;
    let mut text = String::new();
    for part in parts {
        let ContentPart::Known(KnownContentPart::Text {
            text: piece,
            extras,
            ..
        }) = part
        else {
            return None;
        };
        kept_apart |= !extras.is_empty();
        text.push_str(piece);
    }
    kept_apart.then_some(text)
}

/// Whether [`lift_system_messages`] may move `m` into `req.system` when it
/// sits in the leading run: a system turn that need not stay in place.
fn is_liftable(m: &Message) -> bool {
    matches!(m.role, Role::System) && !m.stays_in_place()
}

/// True when the existing system text or any lifted block is a Claude Code
/// billing/attribution block. Egresses withhold that block by testing the
/// leading text of each entry, so it must stay its own block rather than be
/// joined behind (or ahead of) legitimate system text.
fn carries_billing_attribution(existing: Option<&SystemContent>, lifted: &[SystemBlock]) -> bool {
    let existing_text = match existing {
        Some(SystemContent::Text(text)) => Some(text.as_str()),
        _ => None,
    };
    existing_text
        .into_iter()
        .chain(lifted.iter().map(|b| b.text.as_str()))
        .any(is_billing_attribution_block)
}

/// Read the `x-routectl-alias` header. Returns the trimmed header
/// value when present and non-empty; otherwise `None`. The ingress
/// uses this to override the wire `model` field when the client
/// can't easily change it (e.g. Claude Code, the OpenAI SDK behind
/// a fixed `model:` config).
///
/// v0.6.0 collapsed the `[ingress.X.aliases]` per-dialect maps into
/// the top-level `[aliases]` table. The ingress is now alias-agnostic:
/// it reads the wire `model` value (or the override header) and
/// forwards it verbatim to the router, which does all the alias
/// resolution (one resolver for dispatch and config readers: the
/// router's alias precedence and expansion in `router/alias_match.rs`).
pub fn read_alias_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(ALIAS_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

// Client `anthropic-beta` flags arrive in the body's `anthropic_beta` array
// and, on the Anthropic dialect, in the `anthropic-beta` header. Every source
// goes through `normalize_client_betas`, so each canonical entry is exactly
// one trimmed flag: the router decides per flag whether a lane withholds it,
// and that decision only holds if it sees the spelling the egress ships.

/// The most distinct client beta flags one request may carry.
///
/// Claude Code sends fewer than ten per request; the cap bounds the per-flag
/// work every dispatch target repeats, far above any real client.
pub const MAX_CLIENT_BETA_FLAGS: usize = 64;

/// Normalize the OpenAI token-cap alias `max_completion_tokens` to the
/// canonical `max_tokens` before serde deserialization. `ChatRequest` has no
/// field for the alias, so serde would otherwise drop the cap.
///
/// Rules:
/// - Only `max_completion_tokens` present: rename it to `max_tokens`.
/// - Both present: keep `max_tokens` (wins), remove
///   `max_completion_tokens` so it neither overwrites nor lingers as
///   an unknown canonical key that the forward-compat sweep skips.
/// - Only `max_tokens`: no-op.
///
/// Returns what the fold did, for [`declare_max_completion_tokens_fold`].
pub(crate) fn normalize_max_completion_tokens(body: &mut Value) -> MaxCompletionTokensFold {
    let Some(obj) = body.as_object_mut() else {
        return MaxCompletionTokensFold::None;
    };
    let Some(mct_val) = obj.remove("max_completion_tokens") else {
        return MaxCompletionTokensFold::None;
    };
    if obj.contains_key("max_tokens") {
        return MaxCompletionTokensFold::Dropped;
    }
    obj.insert("max_tokens".into(), mct_val);
    MaxCompletionTokensFold::Renamed
}

/// What folding the `max_completion_tokens` alias did to the body, as the
/// wire check sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MaxCompletionTokensFold {
    /// No `max_completion_tokens` arrived; nothing changed.
    None,
    /// The alias moved to `max_tokens`.
    Renamed,
    /// The client's own `max_tokens` won and the alias was dropped.
    Dropped,
}

/// Declare the `max_completion_tokens` fold on the parsed request, so the
/// wire check reads it as an edit rather than a loss.
pub(crate) fn declare_max_completion_tokens_fold(
    req: &mut ChatRequest,
    fold: MaxCompletionTokensFold,
) {
    use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite};

    let edits: &[(&'static str, EditKind)] = match fold {
        MaxCompletionTokensFold::None => &[],
        MaxCompletionTokensFold::Renamed => &[
            ("/max_completion_tokens", EditKind::Relocate),
            ("/max_tokens", EditKind::Relocate),
        ],
        MaxCompletionTokensFold::Dropped => &[("/max_completion_tokens", EditKind::Remove)],
    };
    for (path, kind) in edits {
        if let Ok(edit) = DeclaredEdit::new(EditSite::LegacyFieldFold, *path, *kind) {
            req.routectl_internal.declared_edits.push(edit);
        }
    }
}

/// Split every entry on `,`, trim each piece, and keep the first occurrence of
/// each non-empty flag whose bytes are all visible ASCII (`0x21..=0x7E`), in
/// source order. A flag holding any other byte (a control byte, DEL, a space,
/// or non-ASCII) is dropped; one call logs at most one warning, carrying the
/// drop count and the longest dropped length, never the values.
///
/// # Errors
///
/// [`Error::Validation`] when more than [`MAX_CLIENT_BETA_FLAGS`] distinct
/// flags survive, so the ingress answers 400 in its own envelope.
pub(crate) fn normalize_client_betas<'a>(
    dialect: &str,
    entries: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<String>> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut flags: Vec<String> = Vec::new();
    let mut dropped: usize = 0;
    let mut value_len_max: usize = 0;
    let mut over_cap = false;
    for piece in entries.into_iter().flat_map(|entry| entry.split(',')) {
        let flag = piece.trim();
        if flag.is_empty() {
            continue;
        }
        if !is_safe_beta_value(flag) {
            dropped += 1;
            value_len_max = value_len_max.max(flag.len());
            continue;
        }
        if !seen.insert(flag) {
            continue;
        }
        if flags.len() == MAX_CLIENT_BETA_FLAGS {
            over_cap = true;
            break;
        }
        flags.push(flag.to_string());
    }
    if dropped > 0 {
        tracing::warn!(
            dialect,
            dropped,
            value_len_max,
            "ingress: anthropic-beta values contain a byte outside visible ASCII; dropping",
        );
    }
    if over_cap {
        return Err(Error::Validation(
            format!(
                "{dialect} ingress: more than {MAX_CLIENT_BETA_FLAGS} distinct anthropic-beta flags"
            ),
            RefusalReason::BetaHeaderCap,
        ));
    }
    Ok(flags)
}

/// Accept a flag only when every byte is visible ASCII.
///
/// `HeaderValue::to_str` already refuses control bytes on the header path,
/// but a body string can carry any byte, and a flag ships on the upstream
/// `anthropic-beta` header on some egresses: a byte the upstream header
/// builder refuses there fails the request as a transport error against the
/// seat rather than a client error.
fn is_safe_beta_value(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_graphic())
}

#[cfg(test)]
#[path = "client_betas_tests.rs"]
mod client_betas_tests;

#[cfg(test)]
mod read_alias_header_tests {
    use super::*;

    fn h(name: &str, val: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            axum::http::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            val.parse().unwrap(),
        );
        h
    }

    #[test]
    fn header_with_value_returns_trimmed_string() {
        assert_eq!(
            read_alias_header(&h(ALIAS_HEADER, "  fast  ")),
            Some("fast".into())
        );
    }

    #[test]
    fn missing_header_returns_none() {
        assert_eq!(read_alias_header(&HeaderMap::new()), None);
    }

    #[test]
    fn empty_header_value_returns_none() {
        assert_eq!(read_alias_header(&h(ALIAS_HEADER, "   ")), None);
    }
}

#[cfg(test)]
mod mitm_seam_nonce_tests {
    use axum::http::{HeaderName, HeaderValue};

    use super::*;

    fn headers_with(name: &str, value: HeaderValue) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(HeaderName::from_bytes(name.as_bytes()).unwrap(), value);
        h
    }

    #[test]
    fn is_present_in_matches_the_exact_stamped_value() {
        let nonce = MitmSeamNonce::generate();
        let headers = headers_with(MITM_PROXIED_HEADER, nonce.header_value());
        assert!(nonce.is_present_in(&headers));
    }

    #[test]
    fn is_present_in_rejects_a_spoofed_wrong_value() {
        let nonce = MitmSeamNonce::generate();
        let headers = headers_with(MITM_PROXIED_HEADER, HeaderValue::from_static("1"));
        assert!(
            !nonce.is_present_in(&headers),
            "a bare/spoofed header value must never match the real nonce"
        );
    }

    #[test]
    fn is_present_in_rejects_a_different_processs_nonce() {
        let a = MitmSeamNonce::generate();
        let b = MitmSeamNonce::generate();
        let headers = headers_with(MITM_PROXIED_HEADER, b.header_value());
        assert!(!a.is_present_in(&headers));
    }

    #[test]
    fn is_present_in_is_false_when_the_header_is_absent() {
        let nonce = MitmSeamNonce::generate();
        assert!(!nonce.is_present_in(&HeaderMap::new()));
    }

    #[test]
    fn two_generates_produce_different_values() {
        let a = MitmSeamNonce::generate();
        let b = MitmSeamNonce::generate();
        assert_ne!(a.header_value(), b.header_value());
    }

    #[test]
    fn debug_never_renders_the_raw_value() {
        let nonce = MitmSeamNonce::generate();
        let rendered = format!("{nonce:?}");
        assert!(!rendered.contains(&nonce.0));
        assert!(rendered.contains("<redacted>"));
    }
}

#[cfg(test)]
mod stream_error_class_tests {
    use super::*;

    /// The stream-path classifier delegates to the same status -> vocab
    /// table as the non-stream envelope, so a 429 upstream surfaces
    /// `rate_limit_error` on the terminal SSE error event instead of the
    /// generic `api_error`. Pins parity with the non-stream path.
    #[test]
    fn upstream_429_maps_to_rate_limit_error() {
        let class = StreamErrorClass::from_error(&Error::upstream("p", 429, "slow down"));
        assert_eq!(class.anthropic_type, "rate_limit_error");
    }

    /// Regression guard: 401/403/413 must keep their specific Anthropic
    /// types on the stream path (they previously collapsed to
    /// `api_error` because the stream path hand-rolled a narrower match).
    #[test]
    fn upstream_status_maps_to_specific_types() {
        let cases: &[(u16, &str)] = &[
            (401, "authentication_error"),
            (403, "permission_error"),
            (413, "request_too_large"),
            (503, "overloaded_error"),
            (529, "overloaded_error"),
        ];
        for (status, expected) in cases {
            let class = StreamErrorClass::from_error(&Error::upstream("p", *status, "x"));
            assert_eq!(
                class.anthropic_type, *expected,
                "{status} should map to {expected}"
            );
        }
    }

    /// A valid upstream-supplied Anthropic vocab member wins over the
    /// status-derived guess (502 would otherwise be api_error).
    #[test]
    fn valid_upstream_type_passes_through() {
        let err = Error::upstream_full("p", 502, "x", None, Some("rate_limit_error".into()), None);
        let class = StreamErrorClass::from_error(&err);
        assert_eq!(class.anthropic_type, "rate_limit_error");
    }

    fn stream_upstream_400(upstream_type: Option<&str>, upstream_code: Option<&str>) -> Error {
        Error::upstream_full(
            "p",
            400,
            "x",
            None,
            upstream_type.map(str::to_string),
            upstream_code.map(str::to_string),
        )
    }

    fn stream_unsafe_tokens() -> [(&'static str, String); 3] {
        [
            (
                "twelve-digit run",
                "invalid_request_123456789012".to_string(),
            ),
            ("129 bytes", "a".repeat(129)),
            ("contains a space", "invalid request".to_string()),
        ]
    }

    fn fields(class: &StreamErrorClass) -> [&str; 3] {
        [
            &class.anthropic_type,
            &class.openai_type,
            &class.openai_code,
        ]
    }

    /// An upstream type failing the client-token filter is dropped, so the
    /// terminal event carries the class the same error has with no type.
    #[test]
    fn stream_unsafe_upstream_type_yields_the_status_mapped_class() {
        let baseline = StreamErrorClass::from_error(&stream_upstream_400(None, None));
        for (name, token) in stream_unsafe_tokens() {
            let class = StreamErrorClass::from_error(&stream_upstream_400(Some(&token), None));

            assert_eq!(fields(&class), fields(&baseline), "{name}");
        }
    }

    #[test]
    fn stream_unsafe_upstream_code_falls_back_to_the_upstream_type() {
        for (name, token) in stream_unsafe_tokens() {
            let err = stream_upstream_400(Some("invalid_request_error"), Some(&token));

            let class = StreamErrorClass::from_error(&err);

            assert_eq!(class.openai_type, "invalid_request_error", "{name}");
            assert_eq!(class.openai_code, "invalid_request_error", "{name}");
        }
    }

    #[test]
    fn stream_safe_upstream_type_and_code_pass_through() {
        let err = stream_upstream_400(Some("invalid_request_error"), Some("rate_limit_exceeded"));

        let class = StreamErrorClass::from_error(&err);

        assert_eq!(class.anthropic_type, "invalid_request_error");
        assert_eq!(class.openai_type, "invalid_request_error");
        assert_eq!(class.openai_code, "rate_limit_exceeded");
    }

    /// A local credential error carries the class its non-stream envelope
    /// carries, on all three fields.
    #[tokio::test]
    async fn credential_error_matches_the_non_stream_envelope_class() {
        use crate::handlers::ingress_handle::map_error;
        use axum::body::to_bytes;

        let credential = || Error::Credential {
            detail: "oauth refresh failed".into(),
            reason: routectl_core::UpstreamReason::CredentialExpired,
            parked_until_ms: None,
        };
        let envelope = |shape| async move {
            let resp = map_error(shape, credential());
            let bytes = to_bytes(resp.into_body(), 8 * 1024).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()["error"].clone()
        };
        let openai = envelope(ErrorEnvelopeShape::OpenAi).await;
        let anthropic = envelope(ErrorEnvelopeShape::Anthropic).await;

        let class = StreamErrorClass::from_error(&credential());

        assert_eq!(class.anthropic_type, anthropic["type"]);
        assert_eq!(class.openai_type, openai["type"]);
        assert_eq!(class.openai_code, openai["code"]);
    }

    /// Non-`Upstream` errors (no HTTP status) fall back to the generic
    /// `api_error` bucket on every field.
    #[test]
    fn non_upstream_error_falls_back_to_api_error() {
        let class = StreamErrorClass::from_error(&Error::Streaming("render failed".into()));
        assert_eq!(class.anthropic_type, STREAM_ERROR_TYPE);
        assert_eq!(class.openai_type, STREAM_ERROR_TYPE);
        assert_eq!(class.openai_code, STREAM_ERROR_TYPE);
    }

    /// End-to-end: a native-Anthropic in-band `error` event decoded by
    /// the real SSE state machine reaches this classifier as a structured
    /// `Error::Upstream` and renders the preserved `error.type`
    /// (`overloaded_error`) on the terminal SSE frame -- not the generic
    /// `api_error` the previous `Error::Streaming` collapse produced. This
    /// ties the provider-side decode to the client-facing terminal error,
    /// converging the streaming and non-stream failure surfaces.
    #[test]
    fn in_stream_anthropic_error_renders_preserved_type() {
        use routectl_providers::anthropic_api::sse::SseState;

        let mut state = SseState::default();
        let payload = r#"{"type":"error","error":{"type":"overloaded_error","message":"slow"}}"#;
        let decoded = state
            .parse_event("test-anthropic", payload)
            .expect_err("in-band error event must surface as Err");

        let class = StreamErrorClass::from_error(&decoded);
        assert_eq!(
            class.anthropic_type, "overloaded_error",
            "the decoded in-stream error.type must reach the client, not api_error"
        );
        assert_eq!(class.openai_type, "overloaded_error");
    }
}

/// One server-sent event ready to write to the response stream.
///
/// `event` carries the SSE `event:` field for named events (Anthropic
/// emits `message_start`, `content_block_delta`, etc.). OpenAI omits
/// the field, which serializes as a bare `data: ...` frame.
#[derive(Debug, Clone)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

impl SseEvent {
    pub fn unnamed(data: impl Into<String>) -> Self {
        Self {
            event: None,
            data: data.into(),
        }
    }

    /// Ends the client's stream in place of a closed channel, and is never
    /// written: its sender can then see the connection let go of the stream.
    pub const fn end_of_stream() -> Self {
        Self {
            event: Some(String::new()),
            data: String::new(),
        }
    }

    /// Whether this is [`Self::end_of_stream`]; no format has an empty name.
    pub fn is_end_of_stream(&self) -> bool {
        self.event.as_deref() == Some("")
    }

    pub fn named(event: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            event: Some(event.into()),
            data: data.into(),
        }
    }
}

/// Per-stream state. Each ingress adapter defines a concrete state
/// type; the handler holds a `Box<dyn IngressStreamState>` while the
/// stream runs. Marker trait so we don't leak concrete state shapes
/// into the trait surface.
pub trait IngressStreamState: Send {
    /// Allow downcasting to the concrete state when the adapter needs
    /// to read its own typed fields. Implementations should return
    /// `self` cast to `&mut dyn Any`.
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

/// Wire shape used to render error responses for a given ingress
/// dialect. The Anthropic ingress emits Anthropic's standard error
/// envelope (`{"type":"error","error":{"type","message"}}`); the
/// OpenAI ingress emits OpenAI's (`{"error":{"message","type","code"}}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorEnvelopeShape {
    OpenAi,
    Anthropic,
}

/// Request-derived context handed to `IngressAdapter::new_stream_state`
/// so a dialect's initial stream state can carry request-scoped values
/// the upstream chunk stream does not surface early enough. The handler
/// builds this from the `ChatRequest` before dispatch moves the request
/// into the router.
///
/// Today it carries:
/// - `input_tokens_estimate`: the opening input count a synthesized
///   `message_start` reports when no upstream first-event usage replaces
///   it. On a dialect that reports opening usage it is the selected
///   opening (session anchor, session ratio, model ratio, calibrated or
///   raw estimate); otherwise the display estimate from
///   `routectl_router::estimate_meter_tokens` (serialized bytes / 4,
///   never zero for a nonempty request).
/// - `model`: the resolved request model, used as the early-frame model
///   id when the upstream stream's first chunk carries no model string.
/// - `render`: the request-scoped values the complete-body render also
///   reads (see [`RenderContext`]).
/// - `early_opening`: the in-flight attempt's first-event opening usage,
///   read from the router's attempt slot before the dispatch committed
///   (see [`ShownOpening`]). When set, the Anthropic early frame renders it
///   field for field (input plus the disjoint cache fields) in place of
///   `input_tokens_estimate`; when that attempt then does not serve, the
///   response check declares it as it declares the estimate, plus an Add at
///   each `/usage` cache path it rendered. `None` leaves the early frame on
///   the estimate.
///
/// The Anthropic adapter reads `input_tokens_estimate`, `model` and
/// `early_opening`; the Responses adapter reads `render`; the OpenAI
/// adapter ignores the context entirely.
#[derive(Debug, Clone, Default)]
pub struct StreamRequestContext {
    pub input_tokens_estimate: u64,
    pub model: String,
    pub render: RenderContext,
    pub early_opening: Option<ShownOpening>,
}

/// Request-derived values a renderer needs that the canonical response
/// does not carry, built by the handler from the `ChatRequest` before
/// dispatch moves the request into the router.
///
/// - `tool_namespaces`: bare tool name -> the Responses namespace the
///   client declared it in. The Responses renderer stamps `namespace` on a
///   returned `function_call` whose name is here; a client resolves a call
///   by (namespace, name), so a call missing its namespace is resolved
///   against the default one. Empty for every other ingress.
#[derive(Debug, Clone, Default)]
pub struct RenderContext {
    pub tool_namespaces: BTreeMap<String, String>,
}

impl RenderContext {
    /// The render context for `req`.
    pub fn of(req: &ChatRequest) -> Self {
        Self {
            tool_namespaces: req.routectl_internal.responses_namespaces.members.clone(),
        }
    }
}

/// Finish a non-streaming render: emit the direction-4 egress-body trace
/// for the rendered wire `Value`, then serialize it to the response body
/// bytes exactly once. Adapters build their dialect `Value` internally and
/// funnel it through here so the trace fires before the single
/// `serde_json::to_vec` and the handler receives ready-to-send `Bytes`.
/// The trace call moved here from the handler (which no longer holds the
/// `Value`); it stays a no-op unless `TRACE` is enabled.
pub(crate) fn render_value_to_bytes(id: &str, value: Value) -> Result<bytes::Bytes> {
    routectl_core::trace_egress_body(id, &value);
    let wire = serde_json::to_vec(&value)
        .map_err(|e| Error::Internal(format!("{id} ingress: serialize response body: {e}")))?;
    Ok(bytes::Bytes::from(wire))
}

/// Translation surface for one ingress dialect. See module docs.
pub trait IngressAdapter: Send + Sync {
    fn id(&self) -> &str;

    /// The wire dialect this ingress parses. Names the lane a request this
    /// ingress refuses is counted under. NO default impl, like
    /// [`Self::error_envelope_shape`].
    fn dialect(&self) -> IngressDialect;

    /// Whether a reply in this dialect holds one answer, so a stream of
    /// several choices is reduced to one before it is rendered.
    fn holds_one_answer(&self) -> bool {
        self.dialect() != IngressDialect::Chat
    }

    /// Wire shape this ingress uses to render error envelopes. The
    /// generic ingress driver (`handlers::ingress_handle`) branches on
    /// this so 4xx/5xx responses match the dialect the client expects:
    /// Anthropic clients (claude-code, official SDK) parse
    /// `{"type":"error","error":{...}}`; OpenAI clients parse the
    /// flat `{"error":{...}}`. NO default impl: every adapter must
    /// declare its envelope so the choice is reviewable in code.
    fn error_envelope_shape(&self) -> ErrorEnvelopeShape;

    /// Parse an incoming JSON body + headers into the canonical
    /// `ChatRequest`. Takes the raw request bytes so a dialect can go
    /// straight from the wire to canonical without the extractor first
    /// materializing a `serde_json::Value` (the removed double-parse).
    /// A top-level JSON syntax failure surfaces as `Error::Json`, which
    /// the handler renders as a 400 malformed-body rejection; every
    /// other error maps to its own 4xx/5xx class.
    fn parse_request(&self, headers: &HeaderMap, body: &[u8]) -> Result<ChatRequest>;

    /// Test-only convenience: parse a `serde_json::Value` by serializing
    /// it back to bytes and running the real byte-oriented parse path.
    /// Keeps the large existing suite of `Value`-driven parse tests
    /// expressive without each call site hand-rolling the round-trip.
    #[cfg(test)]
    fn parse_request_value(&self, headers: &HeaderMap, body: Value) -> Result<ChatRequest> {
        let bytes = serde_json::to_vec(&body).expect("test request body serializes");
        self.parse_request(headers, &bytes)
    }

    /// Render a canonical `ChatResponse` into the wire JSON response body
    /// bytes for the client. The adapter builds its dialect `Value`
    /// internally (the load-bearing sort/merge buffer) and finishes with a
    /// single `serde_json::to_vec`, so the non-streaming path serializes to
    /// the wire exactly once (the handler returns these bytes directly
    /// rather than re-serializing a `Value` through `axum::Json`). Use
    /// `render_value_to_bytes` to emit the egress-body trace and perform
    /// that final serialization uniformly across adapters.
    fn render_response(&self, resp: ChatResponse) -> Result<bytes::Bytes>;

    /// [`Self::render_response`], declaring into `edits` every response edit
    /// the render makes on purpose, with the request-derived values in
    /// `ctx`. An empty `ctx` renders the same bytes as
    /// [`Self::render_response`].
    fn render_response_declared(
        &self,
        resp: ChatResponse,
        _ctx: &RenderContext,
        _edits: &mut ResponseEdits,
    ) -> Result<bytes::Bytes> {
        self.render_response(resp)
    }

    /// Test-only convenience: render a `ChatResponse` and decode the wire
    /// bytes back into a `serde_json::Value` so the large existing suite of
    /// `Value`-asserting render tests keeps expressing itself against the
    /// canonical wire shape. With `preserve_order` off the encode/decode
    /// round-trip is lossless (both directions sort keys), so the decoded
    /// `Value` equals the adapter's internal render. Mirrors
    /// [`Self::parse_request_value`].
    #[cfg(test)]
    fn render_response_value(&self, resp: ChatResponse) -> Result<Value> {
        let bytes = self.render_response(resp)?;
        Ok(serde_json::from_slice(&bytes).expect("rendered response body is valid JSON"))
    }

    /// Initial state for a new streaming response. `ctx` carries
    /// request-scoped values (local input-token estimate, resolved
    /// model) the dialect state may need before the upstream stream
    /// surfaces them; adapters that need neither ignore it.
    fn new_stream_state(&self, ctx: &StreamRequestContext) -> Box<dyn IngressStreamState>;

    /// SSE events to flush as the FIRST body bytes when the handler goes
    /// warm-hold (the dispatch outran the early-flush grace window).
    /// Emitting these BEFORE awaiting the still-pending dispatch is what
    /// forces the response head out and defeats the client-side headers
    /// wall: a first body-stream poll that blocks on the dispatch never
    /// flushes the head. Emit-then-dispatch is the invariant the warm
    /// render task relies on.
    ///
    /// The Anthropic adapter emits a synthesized `message_start` and marks
    /// the state started, so the real first-content chunk dedups it (no
    /// duplicate `message_start`). Its usage is the context's
    /// `early_opening` field for field when one was set, else the
    /// input-token estimate from `state`. The OpenAI and Responses dialects emit nothing
    /// here -- their axum `KeepAlive` comment frame is the flush trigger.
    /// Default: no-op, so a dialect with no synthetic head compiles
    /// against the trait unchanged.
    fn early_frame(&self, _state: &mut dyn IngressStreamState) -> Vec<SseEvent> {
        Vec::new()
    }

    /// Declare into `edits` the response edits the frames [`Self::early_frame`]
    /// already sent made, for a response check installed after they went
    /// out. Called once the dispatch has resolved, so an Anthropic early
    /// frame that showed an opening knows whether that attempt served: if it
    /// did, the usage is the serving upstream's own and nothing is declared;
    /// if not, it is declared like the estimate. Default: nothing, matching
    /// the default empty early frame.
    fn declare_early_frame_edits(
        &self,
        _state: &mut dyn IngressStreamState,
        _edits: &mut ResponseEdits,
    ) {
    }

    /// Whether this dialect's first stream event reports the turn's input
    /// usage to the client, so the handler selects an opening count (and
    /// measures the request against the session anchor) for its streams.
    /// Default `false`: a dialect that reports usage only at the end does
    /// no opening work at all.
    fn reports_opening_usage(&self) -> bool {
        false
    }

    /// Render one canonical chunk into zero or more SSE events. Adapters
    /// own per-stream state via `state` (block-index counter for
    /// Anthropic, no-op for OpenAI).
    fn render_chunk(
        &self,
        chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
    ) -> Result<Vec<SseEvent>>;

    /// [`Self::render_chunk`], declaring into `edits` every response edit
    /// the render makes on purpose. Same events either way.
    fn render_chunk_declared(
        &self,
        chunk: ChatChunk,
        state: &mut dyn IngressStreamState,
        _edits: &mut ResponseEdits,
    ) -> Result<Vec<SseEvent>> {
        self.render_chunk(chunk, state)
    }

    /// Final SSE events to emit after the upstream stream ends. OpenAI
    /// emits `[DONE]`; Anthropic may emit a final `message_stop` if
    /// the stream ended without an explicit stop event.
    fn render_eos(&self, state: &mut dyn IngressStreamState) -> Vec<SseEvent>;

    /// [`Self::render_eos`], declaring into `edits` every response edit
    /// the final events make on purpose. Same events either way.
    fn render_eos_declared(
        &self,
        state: &mut dyn IngressStreamState,
        _edits: &mut ResponseEdits,
    ) -> Vec<SseEvent> {
        self.render_eos(state)
    }

    /// Final SSE events to emit when an upstream stream errored
    /// mid-stream. Returns dialect-specific TERMINAL ERROR events so
    /// SDK consumers see a clean failure rather than network
    /// truncation. This is NOT the same as `render_eos`: that emits a
    /// SUCCESS terminator (`[DONE]` / `message_stop`) which would
    /// falsely signal a clean completion. The error variant emits a
    /// FAILURE terminator that the SDK can distinguish.
    ///
    /// `error` carries a sanitized client-safe summary of the failure.
    /// The caller in `handlers::ingress_handle` strips provider names,
    /// upstream response bodies, and tokens before passing it here,
    /// but adapters MUST further filter via
    /// `routectl_core::sanitize_for_log` to drop control characters
    /// that would otherwise break SSE wire framing or forge log lines
    /// on text-format subscribers downstream.
    ///
    /// `class` carries the status-aware (and, when present,
    /// upstream-aware) `error.type` / `error.code` so the terminal event
    /// reflects the real failure class (`overloaded_error` for 503/529,
    /// the upstream's own type when valid) instead of a hardcoded
    /// `api_error`. Each adapter reads the field matching its wire shape.
    ///
    /// Wire shapes:
    ///
    /// - Anthropic: one `event: error` named SSE event with payload
    ///   `{"type":"error","error":{"type":<class.anthropic_type>,"message":...}}`.
    ///   The error event is itself terminal in the Anthropic SSE
    ///   format -- no further events follow.
    /// - OpenAI: one bare `data: {"error":{...}}` chunk followed by
    ///   one bare `data: [DONE]` chunk. OpenAI clients consume
    ///   `[DONE]` as the universal stream terminator; the preceding
    ///   error chunk tells the SDK the stream failed cleanly.
    fn render_error_eos(
        &self,
        _state: &mut dyn IngressStreamState,
        _error: &dyn std::fmt::Display,
        _class: &StreamErrorClass,
    ) -> Vec<SseEvent> {
        // Default no-op so a third-party adapter that does not yet have
        // a dialect-specific error envelope can compile against the
        // trait. The handler in `handlers::ingress_handle` falls back
        // to a network-truncation close (the Drop summary still emits
        // `finish_reason=truncated`) when an adapter returns no events.
        // First-party adapters (`openai.rs`, `anthropic/`) override.
        Vec::new()
    }
}

#[cfg(test)]
#[path = "cache_read_presence_render_tests.rs"]
mod cache_read_presence_render_tests;

#[cfg(test)]
#[path = "opening_usage_render_tests.rs"]
mod opening_usage_render_tests;

#[cfg(test)]
#[path = "tool_use_two_hop_tests.rs"]
mod tool_use_two_hop_tests;

#[cfg(test)]
#[path = "openai_system_lift_tests.rs"]
mod openai_system_lift_tests;

#[cfg(test)]
#[path = "openai_reasoning_replay_tests.rs"]
mod openai_reasoning_replay_tests;

#[cfg(test)]
#[path = "system_lift_fingerprint_tests.rs"]
mod system_lift_fingerprint_tests;

#[cfg(test)]
#[path = "system_lift_carrier_tests.rs"]
mod system_lift_carrier_tests;

#[cfg(test)]
#[path = "openai_message_extras_tests.rs"]
mod openai_message_extras_tests;

#[cfg(test)]
#[path = "openai_chat_carriers_render_tests.rs"]
mod openai_chat_carriers_render_tests;

#[cfg(test)]
#[path = "openai_usage_details_tests.rs"]
mod openai_usage_details_tests;

#[cfg(test)]
#[path = "thinking_carrier_ingress_tests.rs"]
mod thinking_carrier_ingress_tests;

#[cfg(test)]
#[path = "max_completion_tokens_fold_tests.rs"]
mod max_completion_tokens_fold_tests;
