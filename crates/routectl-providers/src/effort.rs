//! Shared effort helpers for the egresses.
//!
//! Two rules say what a request that turns reasoning off sends. An OpenAI-format
//! body (Chat on the default dialect, Responses) states it as an effort of
//! "none" (`openai_effort`). Every other egress that translates the canonical
//! effort leaves the effort field out (`wire_effort`), beside its own way to
//! turn reasoning off where it has one. Any other token rides as sent. The
//! budget tables map effort levels to and from Anthropic-style thinking
//! budgets. `egress_effort` answers which effort an egress's body carries,
//! before the body exists.

use std::borrow::Cow;

use routectl_core::ChatRequest;
use routectl_core::wire_check::EgressKind;

/// The six canonical effort tokens, in rank order from lowest to
/// highest. This is the single source of truth for the valid effort
/// vocabulary; the router's effort repair rows import this constant
/// instead of maintaining a separate copy.
pub const VALID_EFFORT_TOKENS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// The effort a translating egress whose format has no effort of "none" emits
/// for the caller's `requested`.
///
/// Returns `None` when the caller's intent is reasoning-OFF (`requested ==
/// "none"`): the egress omits the effort field or emits its own disable form.
/// The OpenAI formats state "none" instead, see `openai_effort`. Any other
/// token, including one outside [`VALID_EFFORT_TOKENS`], is returned as sent:
/// the upstream judges it, and a refused level is repaired per lane. An
/// effort the client sent on the anthropic-api `output_config` carrier is not
/// translated: that egress forwards it as sent, "none" included.
#[cfg(any(
    feature = "openai-compat",
    feature = "anthropic-api",
    feature = "bedrock"
))]
pub(crate) fn wire_effort(requested: &str) -> Option<&str> {
    if routectl_core::ReasoningConfig::is_off_effort(requested) {
        return None;
    }
    Some(requested)
}

/// The effort an OpenAI-format body states for `reasoning`: "none" when the
/// client turned reasoning off (by an effort of "none", by `enabled: false`
/// whatever else is set, or by a budget of zero with no effort), else the
/// client's effort as sent. A reasoning model that is sent no effort thinks at
/// its default level, so leaving "none" out would turn reasoning back on.
///
/// `None` when the client named neither: a budget above zero is each egress's
/// own to translate.
#[cfg(any(feature = "openai-compat", feature = "openai-responses"))]
pub(crate) fn openai_effort(reasoning: &routectl_core::ReasoningConfig) -> Option<&str> {
    const OFF: &str = routectl_core::ReasoningConfig::OFF_EFFORT;
    if reasoning.is_off() {
        return Some(OFF);
    }
    reasoning
        .effort
        .as_deref()
        .or_else(|| (reasoning.max_tokens == Some(0)).then_some(OFF))
}

/// The `output_config.effort` level routectl composes for Anthropic from a
/// canonical `level`. Anthropic's effort enum starts at `low`, so
/// `"minimal"` becomes `"low"`; every other token, including one outside
/// [`VALID_EFFORT_TOKENS`], is returned as given for the upstream to judge.
/// An effort the client itself sent on `output_config` is never passed
/// through here.
#[cfg(feature = "anthropic-api")]
#[must_use]
pub fn anthropic_effort_level(level: &str) -> &str {
    match level {
        "minimal" => "low",
        other => other,
    }
}

/// The effort level the body `egress` builds for `req` on the wire model
/// `upstream` carries, for a caller that must know before the body exists.
/// Each arm asks the code that writes the field there, so an extras value the
/// egress leaves out is not read.
///
/// On Gemini and an egress this build does not include, the canonical effort as
/// it is: what those bodies do with it depends on the provider's own settings,
/// and no learned effort refusal applies there.
#[must_use]
#[cfg_attr(not(feature = "bedrock"), allow(unused_variables))]
pub fn egress_effort<'r>(
    egress: EgressKind,
    upstream: &str,
    req: &'r ChatRequest,
) -> Option<Cow<'r, str>> {
    match egress {
        #[cfg(feature = "anthropic-api")]
        EgressKind::AnthropicApi => {
            let req = &*crate::without_allowed_list(egress, upstream, req);
            // A converted search choice forces a call, which strips thinking.
            let converted = crate::hosted_search::convert_for_claude(req);
            let req = converted.as_ref().map_or(req, |(converted, _)| converted);
            crate::anthropic_api::emitted_effort(req).map(Cow::Owned)
        }
        #[cfg(feature = "anthropic-api")]
        EgressKind::AnthropicApiMantle | EgressKind::BedrockInvoke => {
            let req = &*crate::without_allowed_list(egress, upstream, req);
            crate::anthropic_api::emitted_effort(req).map(Cow::Owned)
        }
        #[cfg(feature = "bedrock")]
        EgressKind::BedrockConverse => {
            let req = &*crate::without_allowed_list(egress, upstream, req);
            crate::bedrock::converse::extras::emitted_effort(upstream, req).map(Cow::Owned)
        }
        #[cfg(feature = "openai-responses")]
        EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle => {
            crate::openai_responses::extras::emitted_effort(req).map(Cow::Borrowed)
        }
        #[cfg(feature = "openai-compat")]
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => {
            crate::openai_compat::emitted_effort(req)
        }
        _ => req.reasoning.as_ref()?.effort.as_deref().map(Cow::Borrowed),
    }
}

/// Exact effort-level -> `budget_tokens` lookup. Returns `None` for any
/// level outside the table so callers can fall back to their own
/// estimate rather than guess. This is the forward direction of the
/// effort<->budget bijection; `level_from_budget` is the reverse.
///
/// The table is independent of `VALID_EFFORT_TOKENS`:
/// it carries a "none" level (budget 0) and exact per-level budgets.
#[cfg(any(feature = "gemini", feature = "anthropic-api"))]
pub(crate) fn budget_from_level(level: &str) -> Option<u32> {
    match level {
        "none" => Some(0),
        "minimal" => Some(512),
        "low" => Some(1024),
        "medium" => Some(8192),
        "high" => Some(24576),
        "xhigh" => Some(32768),
        "max" => Some(128_000),
        _ => None,
    }
}

/// Reverse of `budget_from_level`: map a `budget_tokens` value back to
/// the effort level whose threshold band contains it. Bands:
///
///   0           -> none
///   1..=512     -> minimal
///   513..=1024  -> low
///   1025..=8192 -> medium
///   8193..=24576 -> high
///   24577..=32768 -> xhigh
///   32769..     -> max
#[cfg(any(
    feature = "gemini",
    feature = "openai-responses",
    feature = "openai-compat"
))]
pub(crate) const fn level_from_budget(budget: u32) -> &'static str {
    match budget {
        0 => "none",
        1..=512 => "minimal",
        513..=1024 => "low",
        1025..=8192 => "medium",
        8193..=24576 => "high",
        24577..=32768 => "xhigh",
        _ => "max",
    }
}

/// Pure JSON utility: remove `output_config.effort` from `obj`, and
/// drop the now-empty `output_config` object only if removing `effort`
/// actually removed something. Any orthogonal sibling (e.g.
/// structured-output `format`) is preserved, and a caller-supplied empty
/// `output_config {}` that carried no `effort` is left untouched.
///
/// This encodes NO business rule about WHEN orphaned effort should be
/// dropped -- each call site decides that and calls this only when the
/// strip is warranted.
#[cfg(feature = "bedrock")]
pub(crate) fn drop_orphaned_output_config_effort(
    obj: &mut serde_json::Map<String, serde_json::Value>,
) {
    let Some(oc) = obj.get_mut("output_config").and_then(|v| v.as_object_mut()) else {
        return;
    };
    if oc.remove("effort").is_some() && oc.is_empty() {
        obj.remove("output_config");
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(feature = "gemini", feature = "anthropic-api"))]
    use super::budget_from_level;
    #[cfg(feature = "openai-responses")]
    use super::level_from_budget;
    #[cfg(any(
        feature = "openai-compat",
        feature = "anthropic-api",
        feature = "bedrock"
    ))]
    use super::wire_effort;
    #[cfg(feature = "anthropic-api")]
    use super::{VALID_EFFORT_TOKENS, anthropic_effort_level};

    // A positive token is returned verbatim.
    #[cfg(any(
        feature = "openai-compat",
        feature = "anthropic-api",
        feature = "bedrock"
    ))]
    #[test]
    fn positive_effort_returns_verbatim() {
        assert_eq!(wire_effort("max"), Some("max"));
        assert_eq!(wire_effort("xhigh"), Some("xhigh"));
    }

    // "none" is reasoning-OFF: the helper returns None so an egress whose format
    // has no such effort omits the field. It must NEVER resolve to a positive level.
    #[cfg(any(
        feature = "openai-compat",
        feature = "anthropic-api",
        feature = "bedrock"
    ))]
    #[test]
    fn none_maps_to_omit() {
        assert_eq!(wire_effort("none"), None);
    }

    // A token outside the known vocabulary rides as sent.
    #[cfg(any(
        feature = "openai-compat",
        feature = "anthropic-api",
        feature = "bedrock"
    ))]
    #[test]
    fn unknown_effort_passes_through_verbatim() {
        assert_eq!(
            wire_effort("turbo"),
            Some("turbo"),
            "an unknown token must pass through"
        );
    }

    // Every canonical level but "minimal" is already in Anthropic's range and
    // rides as given; an unknown token passes through for the upstream.
    #[cfg(feature = "anthropic-api")]
    #[test]
    fn anthropic_effort_level_lifts_only_minimal() {
        let expected = [
            ("minimal", "low"),
            ("low", "low"),
            ("medium", "medium"),
            ("high", "high"),
            ("xhigh", "xhigh"),
            ("max", "max"),
            ("turbo", "turbo"),
        ];
        let tokens: Vec<&str> = expected.iter().take(6).map(|(token, _)| *token).collect();
        assert_eq!(
            tokens, VALID_EFFORT_TOKENS,
            "every canonical token has a row"
        );
        for (token, level) in expected {
            assert_eq!(anthropic_effort_level(token), level, "{token}");
        }
    }

    // Forward table: every defined level maps to its exact budget.
    #[cfg(any(feature = "gemini", feature = "anthropic-api"))]
    #[test]
    fn budget_from_level_returns_exact_table_value_for_each_level() {
        assert_eq!(budget_from_level("none"), Some(0));
        assert_eq!(budget_from_level("minimal"), Some(512));
        assert_eq!(budget_from_level("low"), Some(1024));
        assert_eq!(budget_from_level("medium"), Some(8192));
        assert_eq!(budget_from_level("high"), Some(24576));
        assert_eq!(budget_from_level("xhigh"), Some(32768));
        assert_eq!(budget_from_level("max"), Some(128_000));
    }

    // Forward table: an unknown level yields None so callers can fall back.
    #[cfg(any(feature = "gemini", feature = "anthropic-api"))]
    #[test]
    fn budget_from_level_returns_none_for_unknown_level() {
        assert_eq!(budget_from_level("ludicrous"), None);
    }

    // Reverse table: each threshold boundary maps to the correct band.
    #[cfg(feature = "openai-responses")]
    #[test]
    fn level_from_budget_maps_thresholds_to_bands() {
        assert_eq!(level_from_budget(0), "none");
        assert_eq!(level_from_budget(512), "minimal");
        assert_eq!(level_from_budget(513), "low");
        assert_eq!(level_from_budget(1024), "low");
        assert_eq!(level_from_budget(1025), "medium");
        assert_eq!(level_from_budget(8192), "medium");
        assert_eq!(level_from_budget(8193), "high");
        assert_eq!(level_from_budget(24576), "high");
        assert_eq!(level_from_budget(24577), "xhigh");
        assert_eq!(level_from_budget(32768), "xhigh");
        assert_eq!(level_from_budget(32769), "max");
        assert_eq!(level_from_budget(128000), "max");
    }
}

#[cfg(test)]
#[cfg(feature = "bedrock")]
mod orphan_effort_tests {
    use super::drop_orphaned_output_config_effort;
    use serde_json::{Value, json};

    fn as_map(v: &mut Value) -> &mut serde_json::Map<String, Value> {
        v.as_object_mut().expect("object")
    }

    // effort is the sole sub-key -> the empty output_config is removed.
    #[test]
    fn effort_only_removes_output_config() {
        let mut body = json!({"model": "m", "output_config": {"effort": "high"}});
        drop_orphaned_output_config_effort(as_map(&mut body));
        assert!(body.get("output_config").is_none(), "got: {body}");
        assert_eq!(body["model"], "m", "siblings outside output_config survive");
    }

    // effort plus an orthogonal sibling -> effort goes, format + the
    // output_config object survive.
    #[test]
    fn effort_with_format_sibling_keeps_format() {
        let mut body =
            json!({"output_config": {"effort": "max", "format": {"type": "json_schema"}}});
        drop_orphaned_output_config_effort(as_map(&mut body));
        assert!(body["output_config"].get("effort").is_none(), "got: {body}");
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
    }

    // No effort present -> a caller-supplied empty output_config{} is NOT
    // removed (the gate keys on `remove("effort").is_some()`).
    #[test]
    fn no_effort_leaves_empty_output_config_untouched() {
        let mut body = json!({"output_config": {}});
        drop_orphaned_output_config_effort(as_map(&mut body));
        assert!(
            body.get("output_config").is_some(),
            "empty output_config without effort must survive: {body}"
        );
    }

    // No output_config at all -> total no-op.
    #[test]
    fn absent_output_config_is_a_noop() {
        let mut body = json!({"model": "m"});
        drop_orphaned_output_config_effort(as_map(&mut body));
        assert_eq!(body, json!({"model": "m"}));
    }
}
