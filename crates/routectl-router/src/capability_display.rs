//! The panel-only display tokens a read-only surface (the doctor capability
//! matrix, the status surface) renders for a capability cell, and the source
//! tags naming which tier a shown signal came from.
//!
//! The cell itself is resolved by the precedence seam's display mode,
//! [`resolve_display`](crate::capability_precedence::resolve_display), which
//! picks among these tokens.

use routectl_providers::openai_compat::PARALLEL_TOOL_CALLS_KEY;

/// Display verdict token for an operator route-away override cell. A
/// PANEL-ONLY token, distinct from the core
/// [`Verdict`](routectl_core::capability::Verdict) vocabulary: an
/// override is an operator assertion, not a learned or catalog signal,
/// and the core verdict enum is a versioned, internal ledger contract that
/// must not grow display-only states.
pub const FORCED_UNSUPPORTED: &str = "forced_unsupported";

/// Display verdict token for an operator force-supported override cell.
/// PANEL-ONLY -- see [`FORCED_UNSUPPORTED`].
pub const FORCED_SUPPORTED: &str = "forced_supported";

/// Display verdict token for a matrix cell whose nicknames resolve to
/// different verdicts (one carries a nickname-scoped override the other does
/// not), so no lane-wide verdict, source or layer describes it. PANEL-ONLY,
/// like the override tokens: never part of the core verdict vocabulary.
pub const VERDICT_MIXED: &str = "mixed";

/// Source tag: an operator override decided the cell.
pub const SOURCE_OVERRIDE: &str = "override";
/// Source tag: a learned observation from live traffic.
pub const SOURCE_LIVE: &str = "live";
/// Source tag: a learned observation from an out-of-band probe.
pub const SOURCE_PROBE: &str = "probe";
/// Source tag: the shipped beta seed.
pub const SOURCE_SEED: &str = "seed";

/// Display verdict token for a beta flag the lane cannot carry at all.
/// PANEL-ONLY, like the override tokens.
pub const VERDICT_UNREPRESENTABLE: &str = "unrepresentable";

/// Source tag: an operator wire floor pins the capability.
pub const SOURCE_PIN: &str = "pin";
/// Source tag: the lane cannot represent the capability on its wire.
pub const SOURCE_REPRESENTABILITY: &str = "representability";

/// Evidence token: a learned negative still waiting for corroboration. It
/// routes nothing. PANEL-ONLY, like every token here.
pub const EVIDENCE_PENDING: &str = "pending";
/// Evidence token: a corroborated learned negative of the advisory kind,
/// which is shown but routes nothing until a probe settles it.
pub const EVIDENCE_ADVISORY: &str = "advisory";
/// Evidence token: a learned negative with routing authority, acting or
/// lapsed into a re-probe.
pub const EVIDENCE_AUTHORITATIVE: &str = "authoritative";
/// Evidence token: a verified-working learned positive.
pub const EVIDENCE_VERIFIED: &str = "verified";

/// The field path a ranked effort rewrite folds its levels into; each level
/// row's path is this path, a dot, and the level token.
const EFFORT_PATH: &str = "output_config.effort";

/// The plain-language name a surface shows for a capability key in place of
/// the key itself. Every well-known key, every closed-table field path and
/// the effort path has an approved sentence-case label. Any other key,
/// including every beta flag, reads as itself with its underscores spaced and
/// its namespace prefix kept, so the technical key stays recognisable.
pub fn capability_label(key: &str) -> String {
    let approved = match (
        crate::field_capability::field_capability_path(key),
        crate::beta_capability::beta_flag_of(key),
    ) {
        (Some(path), _) => field_label(path),
        (None, Some(_)) => None,
        (None, None) => well_known_label(key),
    };
    approved.map_or_else(|| key.replace('_', " "), str::to_string)
}

fn well_known_label(key: &str) -> Option<&'static str> {
    use routectl_core::capability::{
        COMPUTER_USE, FORCED_TOOL_CHOICE, MODEL_ACCESS, PROMPT_CACHING, REASONING_REPLAY,
        STRUCTURED_OUTPUT, THINKING, WEB_SEARCH,
    };
    Some(match key {
        WEB_SEARCH => "Web search",
        COMPUTER_USE => "Computer use",
        STRUCTURED_OUTPUT => "Structured output",
        PROMPT_CACHING => "Prompt caching",
        THINKING => "Extended thinking",
        REASONING_REPLAY => "Reasoning replay",
        FORCED_TOOL_CHOICE => "Forced tool choice",
        MODEL_ACCESS => "Model access",
        _ => return None,
    })
}

fn field_label(path: &str) -> Option<&'static str> {
    if let Some(level) = path
        .strip_prefix(EFFORT_PATH)
        .and_then(|rest| rest.strip_prefix('.'))
    {
        return effort_level_label(level);
    }
    Some(match path {
        EFFORT_PATH => "Effort level",
        "max_tokens" => "Output limit",
        "temperature" => "Temperature",
        "top_p" => "Top-p",
        "presence_penalty" => "Presence penalty",
        "frequency_penalty" => "Frequency penalty",
        PARALLEL_TOOL_CALLS_KEY => "Parallel tool calls",
        "searchResult" => "Search result blocks",
        "thinking.enabled.display" => "Thinking display",
        "thinking.type.enabled" => "Enabled thinking",
        "thinking.type.disabled" => "Disabled thinking",
        "thinking.type.adaptive" => "Adaptive thinking",
        _ => return None,
    })
}

fn effort_level_label(level: &str) -> Option<&'static str> {
    Some(match level {
        "minimal" => "Minimal effort",
        "low" => "Low effort",
        "medium" => "Medium effort",
        "high" => "High effort",
        "xhigh" => "Extra high effort",
        "max" => "Max effort",
        "none" => "Effort none",
        _ => return None,
    })
}

#[cfg(test)]
#[path = "capability_display_tests.rs"]
mod capability_display_tests;
