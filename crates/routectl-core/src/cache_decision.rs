//! Cache-injection decision vocabulary shared across routectl-core
//! consumers.
//!
//! Single namespace source for the tokens the `cache_auto_decision` log
//! emits and the usage ledger's `cache_front_decision` /
//! `cache_terminal_decision` columns hold. One of them,
//! [`AUTO_SKIPPED_K_BELOW_BREAK_EVEN`], is only in stored rows. The router's
//! `CacheInjection::strategy_str` maps its variants onto these consts, so
//! the emitted spelling and any reader's expectation meet on one literal.
//!
//! These tokens are a FROZEN CONTRACT: every one is written verbatim to a
//! ledger column and read back by the operator-facing reports, so a
//! renamed token silently re-classifies every historical row. Add new
//! tokens; never rename or repurpose an existing one.
//!
//! The vocabulary is CLOSED in the emitting direction (the router's enum
//! is exhaustive) but readers stay open-set-tolerant: a row carrying an
//! unrecognized token is skipped, never panicked on.
//!
//! Production code names the individual consts. The exhaustive list exists
//! only for tests that check another surface (the usage schema comment, the
//! cli thrash signal) against every token, so it compiles only under `test`
//! or the `test-utils` feature.

/// A breakpoint was injected in this marker's slot and validated. The one
/// token in the vocabulary that means caching actually happened.
pub const AUTO_EMITTED: &str = "auto_emitted";

/// The caller already supplied at least one breakpoint, so auto-emit
/// deferred entirely. A request-level fact evaluated FIRST: it takes
/// precedence over every [`AUTO_SKIPPED_GLOBAL_DISABLED`]-style reason.
pub const CALLER_SUPPLIED: &str = "caller_supplied";

/// The stable cacheable prefix carries high-confidence volatile tokens, so
/// caching it would write-without-read every request.
pub const VOLATILE_VETOED: &str = "volatile_vetoed";

/// Global `[cache] auto_emit_top_level_breakpoint = false` -- the master
/// kill for both markers.
pub const AUTO_SKIPPED_GLOBAL_DISABLED: &str = "auto_skipped:global_disabled";

/// The front marker is off by default for the target's provider kind.
/// Rows written by older releases may also carry it for a marker a
/// since-retired per-provider switch turned off.
pub const AUTO_SKIPPED_PROVIDER_DISABLED: &str = "auto_skipped:provider_disabled";

/// The target's egress cannot carry this marker to the wire, or its
/// capability is unknown and the gate failed closed.
pub const AUTO_SKIPPED_NO_CAPABILITY: &str = "auto_skipped:no_capability";

/// Injecting would push the breakpoint count past the per-request maximum.
pub const AUTO_SKIPPED_BREAKPOINT_CAP: &str = "auto_skipped:breakpoint_cap";

/// The request offers no slot this marker could occupy -- a front marker on
/// a flat-string system with no typed custom tool.
pub const AUTO_SKIPPED_NO_PLACEMENT_REGION: &str = "auto_skipped:no_placement_region";

/// Read-only: found in rows written by older versions, never written now.
/// Both markers were skipped because the session's measured reuse was below a
/// break-even figure, so a request carrying it on both columns is ONE request.
pub const AUTO_SKIPPED_K_BELOW_BREAK_EVEN: &str = "auto_skipped:k_below_break_even";

/// Injection was attempted but validating the COMBINED breakpoint sequence
/// failed, so the whole candidate was discarded.
pub const AUTO_SKIPPED_VALIDATION_ROLLED_BACK: &str = "auto_skipped:validation_rolled_back";

/// Every cache-decision token. Exhaustive: the emitting enum is closed, so
/// unlike the open-ended capability-key vocabulary this list IS the whole
/// contract, which is what lets a test assert another surface covers it.
#[cfg(any(test, feature = "test-utils"))]
pub const CACHE_DECISION_TOKENS: &[&str] = &[
    AUTO_EMITTED,
    CALLER_SUPPLIED,
    VOLATILE_VETOED,
    AUTO_SKIPPED_GLOBAL_DISABLED,
    AUTO_SKIPPED_PROVIDER_DISABLED,
    AUTO_SKIPPED_NO_CAPABILITY,
    AUTO_SKIPPED_BREAKPOINT_CAP,
    AUTO_SKIPPED_NO_PLACEMENT_REGION,
    AUTO_SKIPPED_K_BELOW_BREAK_EVEN,
    AUTO_SKIPPED_VALIDATION_ROLLED_BACK,
];

#[cfg(test)]
#[path = "cache_decision_tests.rs"]
mod tests;
