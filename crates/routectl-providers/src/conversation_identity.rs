//! Conversation identity on egress: whether and where a conversation id is
//! sent to an upstream.
//!
//! One closed table decides it. A row is selected by the provider's exact
//! `https` host (via [`routectl_core::identity::is_exact_https_host_in`]:
//! no explicit port, no userinfo, no trailing dot, no subdomain) and by its
//! exact [`EgressKind`]. A host and kind with no row gets nothing; there is
//! no wildcard and no per-vendor fallback, and the Bedrock managed-surface
//! kinds have no rows.
//!
//! The value is always the lowercase hex SHA-256 of the conversation key
//! resolved at ingress, never the client's raw value. With no key, an
//! optional row sends nothing and a required row sends the request-scoped
//! fallback the router minted with [`mint_fallback_id`] (same 64-hex shape),
//! or a fresh one when the provider is called outside the router.
//!
//! A value the client or the operator already set for the row's place (or
//! for a place the row yields to) wins: routectl then adds nothing.
//!
//! A body-field addition is declared to the request's wire tap as a
//! cache-placement edit. A header row declares nothing: the tap
//! records body bytes and body edits only, so a header has no pointer there;
//! header rows are pinned by built-request tests instead.

// An openai-compat-only build reads none of the table yet: only the
// router's `mint_fallback_id` is reachable there.
#![cfg_attr(not(feature = "openai-responses"), allow(dead_code))]

use std::fmt::Write as _;

use routectl_core::identity::is_exact_https_host_in;
use routectl_core::wire_check::EgressKind;
use sha2::{Digest, Sha256};

/// Where a row's conversation id goes on the outgoing request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// An HTTP request header with this name.
    Header(&'static str),
    /// A top-level member of the JSON request body with this name.
    BodyField(&'static str),
}

/// One upstream that receives a conversation id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Row {
    /// Exact host the provider's `base_url` must name, over `https`.
    pub(crate) host: &'static str,
    /// Exact egress kind the provider must be.
    pub(crate) kind: EgressKind,
    /// Where the id goes.
    pub(crate) place: Place,
    /// Whether an id is sent even when the request carries no conversation
    /// key (the request-scoped fallback is used then).
    pub(crate) required: bool,
    /// Body members other than the row's own place whose presence in the
    /// finished body means routectl adds nothing: the upstream ranks them
    /// together, so adding the row's field would override the grouping the
    /// client or operator chose.
    pub(crate) yields_to_body_fields: &'static [&'static str],
    /// Operator `header_extras` names whose presence means routectl adds
    /// nothing, for the same reason.
    pub(crate) yields_to_headers: &'static [&'static str],
}

const PROMPT_CACHE_KEY: &str = "prompt_cache_key";

const ROWS: &[Row] = &[
    Row {
        host: "opencode.ai",
        kind: EgressKind::OpenaiCompat,
        place: Place::Header("x-opencode-session"),
        required: true,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    },
    Row {
        host: "chatgpt.com",
        kind: EgressKind::OpenaiResponses,
        place: Place::BodyField(PROMPT_CACHE_KEY),
        required: false,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    },
    Row {
        host: "api.openai.com",
        kind: EgressKind::OpenaiResponses,
        place: Place::BodyField(PROMPT_CACHE_KEY),
        required: false,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    },
    Row {
        host: "api.openai.com",
        kind: EgressKind::OpenaiCompat,
        place: Place::BodyField(PROMPT_CACHE_KEY),
        required: false,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    },
    Row {
        host: "openrouter.ai",
        kind: EgressKind::OpenaiCompat,
        place: Place::BodyField("session_id"),
        required: false,
        yields_to_body_fields: &[PROMPT_CACHE_KEY],
        yields_to_headers: &["x-session-id"],
    },
];

/// The row for a provider with this `base_url` and egress kind, if any.
pub(crate) fn row_for(base_url: &str, kind: EgressKind) -> Option<&'static Row> {
    ROWS.iter()
        .find(|row| row.kind == kind && is_exact_https_host_in(base_url, &[row.host]))
}

/// The conversation id to send for `row`, or `None` when nothing is sent.
///
/// `inbound_key` is the conversation key resolved at ingress;
/// `carried_fallback` is the request-scoped id the router minted when the
/// request had no key.
pub(crate) fn conversation_id(
    row: &Row,
    inbound_key: Option<&str>,
    carried_fallback: Option<&str>,
) -> Option<String> {
    if let Some(key) = inbound_key {
        return Some(sha256_hex(key));
    }
    if !row.required {
        return None;
    }
    Some(carried_fallback.map_or_else(mint_fallback_id, str::to_owned))
}

/// A fresh request-scoped conversation id for a request that carries no
/// conversation key: the hex SHA-256 of a random UUID, so it has the same
/// 64-hex shape as a hashed key. It is not a session key.
pub fn mint_fallback_id() -> String {
    sha256_hex(&uuid::Uuid::new_v4().to_string())
}

/// Lowercase hex SHA-256 of `input`, always 64 characters.
pub(crate) fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        // Writing into a String cannot fail.
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
#[path = "conversation_identity_tests.rs"]
mod conversation_identity_tests;
