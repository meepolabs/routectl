//! Conversation identity on egress: whether and where a conversation id is
//! sent to an upstream.
//!
//! One closed table decides it. A row is selected by the provider's exact
//! `https` host (via [`routectl_core::identity::is_exact_https_host_in`]:
//! no port other than the default, so an explicit `:443` matches and any
//! other port does not; no userinfo, no trailing dot, no subdomain) and by
//! its exact [`EgressKind`]. A host and kind with no row gets nothing; there is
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

use std::fmt::Write as _;

#[cfg(feature = "openai-compat")]
use routectl_core::ChatRequest;
use routectl_core::identity::is_exact_https_host_in;
use routectl_core::wire_check::EgressKind;
#[cfg(feature = "openai-compat")]
use routectl_core::wire_check::{EditKind, EditSite, WireTap};
#[cfg(feature = "openai-compat")]
use serde_json::{Map, Value};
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

/// Add `row`'s body-field conversation id to a finished request body.
///
/// Adds nothing when there is no row, the row is a header row, the request
/// yields no id for the row, the body already holds the row's field or a
/// field the row yields to, or `header_extras` (the effective operator map
/// the request's headers are built from) names a header the row yields to,
/// compared case-insensitively. An addition is declared to `tap` as a
/// cache-placement add at the field's pointer.
#[cfg(feature = "openai-compat")]
pub(crate) fn add_body_field(
    row: Option<&Row>,
    body: &mut Value,
    header_extras: &[(String, String)],
    req: &ChatRequest,
    tap: Option<&WireTap>,
) {
    let Some(row) = row else {
        return;
    };
    let Place::BodyField(field) = row.place else {
        return;
    };
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if obj.contains_key(field) || yields_to_operator_or_client(row, obj, header_extras) {
        return;
    }
    let internal = &req.routectl_internal;
    let Some(value) = conversation_id(
        row,
        internal.inbound_session_key.as_deref(),
        internal.conversation_fallback_id.as_deref(),
    ) else {
        return;
    };
    if let Some(tap) = tap {
        crate::wire_declare::declare(
            tap,
            EditSite::CachePlacement,
            format!("/{field}"),
            EditKind::Add,
        );
    }
    obj.insert(field.to_owned(), Value::String(value));
}

#[cfg(feature = "openai-compat")]
fn yields_to_operator_or_client(
    row: &Row,
    body: &Map<String, Value>,
    header_extras: &[(String, String)],
) -> bool {
    row.yields_to_body_fields
        .iter()
        .any(|field| body.contains_key(*field))
        || header_extras.iter().any(|(name, _)| {
            row.yields_to_headers
                .iter()
                .any(|yielded| name.eq_ignore_ascii_case(yielded))
        })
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
