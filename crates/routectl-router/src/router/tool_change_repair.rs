//! The mid-conversation tool-change repair: a Bedrock refusal of the
//! `tool_addition` / `tool_removal` blocks a prior system turn carries.
//!
//! A model that does not take mid-conversation tool changes refuses the
//! whole request with one exact message. The learning engine answers it the
//! way it answers a named beta flag: strip the blocks from the attempt, retry
//! the same target once, and only when that repaired attempt succeeds mint a
//! [`TOOL_CHANGES`] negative for the lane. The key is a droppable
//! ([`crate::capability_strip`]), so a later request on the lane has the
//! blocks stripped before dispatch and never draws the refusal.
//!
//! The phrase is read here and nowhere else: the generic capability resolver
//! does not know it, so the bare refusal mints nothing and the only route to
//! a negative is a repaired success.

use routectl_core::wire_check::{EditKind, EditSite, IngressDialect};
use routectl_core::{ChatRequest, Error};

use super::DispatchTarget;
use super::class_observe::upstream_facts;
use super::edit_declare::{declare, fidelity_dialect};
use crate::capability_strip::strip_tool_change_blocks;
use crate::feature_keys::{TOOL_CHANGES, derive_history_feature_keys};

/// The message Bedrock InvokeModel returns, verbatim, when the model does
/// not take `tool_addition` / `tool_removal` blocks.
pub(super) const TOOL_CHANGES_REJECTION: &str =
    "tool_addition/tool_removal is not supported on this model";

/// The only status the refusal arrives on.
const TOOL_CHANGES_REJECTION_STATUS: u16 = 400;

/// Whether `err` is the exact Bedrock tool-change refusal: a 400 whose lifted
/// type is `ValidationException` and whose flat `message` is
/// [`TOOL_CHANGES_REJECTION`] byte for byte, bare or inside one Converse
/// errors wrapper.
pub(super) fn is_tool_changes_rejection(provider_kind: &str, err: &Error) -> bool {
    if provider_kind != routectl_core::provider_kind::config::BEDROCK {
        return false;
    }
    let facts = upstream_facts(err);
    if facts.status != Some(TOOL_CHANGES_REJECTION_STATUS) {
        return false;
    }
    let validation = facts.upstream_type.is_some_and(|t| {
        routectl_providers::aws_exception_type_is(t, routectl_providers::VALIDATION_EXCEPTION_TYPE)
    });
    validation
        && err
            .parsed_body()
            .and_then(|parsed| parsed.value().get("message"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|message| {
                routectl_core::strip_converse_errors_prefix(message) == TOOL_CHANGES_REJECTION
            })
}

/// Whether `req` carries a tool-change block in a system turn: the same
/// reading the [`TOOL_CHANGES`] feature key is derived from.
pub(super) fn carries_tool_changes(req: &ChatRequest) -> bool {
    derive_history_feature_keys(&req.messages)
        .iter()
        .any(|key| key == TOOL_CHANGES)
}

/// Strip the tool-change blocks off a per-attempt request and declare each
/// removal where the client's Anthropic body holds it, under `site`. Only an
/// Anthropic-ingress attempt on a fidelity lane is declared: its message and
/// part indices are the client's own. Returns whether anything was removed.
pub(super) fn strip_and_declare(
    target: &DispatchTarget,
    req: &mut ChatRequest,
    site: EditSite,
) -> bool {
    let declares = fidelity_dialect(target, req) == Some(IngressDialect::Anthropic);
    let removed = strip_tool_change_blocks(req);
    if declares {
        for (message, part) in &removed {
            declare(
                req,
                site,
                format!("/messages/{message}/content/{part}"),
                EditKind::Remove,
            );
        }
    }
    !removed.is_empty()
}

#[cfg(test)]
#[path = "tool_change_repair_tests.rs"]
mod tests;
