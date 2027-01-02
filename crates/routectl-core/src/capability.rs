//! Capability-key vocabulary shared across routectl-core consumers.
//!
//! Single namespace source for the well-known capability keys: the
//! router's `feature_keys.rs` (alias-chain pre-filter), its learned
//! verdicts and the operator's `[capability.overrides]` cells all key off
//! these same strings, so a learned negative and an override meet on
//! identical keys. Verdicts are learned from upstream evidence or set by
//! an override; `Assumed` is never minted and only reads back from older
//! ledger rows. The vocabulary is open-ended (`derive_feature_keys`
//! accepts arbitrary string keys); this module documents only the
//! well-known subset.

/// Feature key for web-search tool use.
pub const WEB_SEARCH: &str = "web_search";

/// Feature key for computer-use tool use.
pub const COMPUTER_USE: &str = "computer_use";

/// Feature key for requests that need constrained decoding -- either an
/// `output_config.format` structured output or a strict tool.
pub const STRUCTURED_OUTPUT: &str = "structured_output";

/// Feature key for prompt-caching requests.
pub const PROMPT_CACHING: &str = "prompt_caching";

/// Feature key for extended-thinking / reasoning requests.
pub const THINKING: &str = "thinking";

/// Feature key for REPLAY of a prior reasoning artifact -- an encrypted
/// blob or signed thinking block echoed back on a follow-up turn.
///
/// Deliberately DISTINCT from [`THINKING`]: that key controls whether a
/// target may GENERATE reasoning at all, while this one controls only
/// whether a previously-issued artifact may be replayed to it. Collapsing
/// the two would turn reasoning off entirely for a lane that merely
/// rejects a foreign lane's blob.
pub const REASONING_REPLAY: &str = "reasoning_replay";

/// Feature key for a `tool_choice` that forces the model to call a tool.
pub const FORCED_TOOL_CHOICE: &str = "forced_tool_choice";

/// Capability key for a model the signed-in account may use. Not a request
/// feature: the router adds it itself, and a client tool type never becomes
/// it. A fact under it is kept in memory only, never in the usage ledger.
pub const MODEL_ACCESS: &str = "model_access";

/// All well-known capability keys. Not exhaustive: both `derive_feature_keys`
/// and the catalog's capability map accept arbitrary tool-type strings
/// beyond this list, which documents the ones routectl itself knows
/// about.
pub const WELL_KNOWN_CAPABILITY_KEYS: &[&str] = &[
    WEB_SEARCH,
    COMPUTER_USE,
    STRUCTURED_OUTPUT,
    PROMPT_CACHING,
    THINKING,
    REASONING_REPLAY,
    FORCED_TOOL_CHOICE,
];

/// Evidence class for a verified structured-output observation: the
/// response body parsed and every top-level required schema property was
/// present.
///
/// Evidence-class tokens are a versioned, internal ledger contract: each
/// is written verbatim to a capability ledger and read back on replay, so
/// changing a token silently re-classifies every historical row. Replay
/// is open-set-tolerant: an unrecognized class is skipped, never panicked
/// on.
pub const SCHEMA_PARSE: &str = "schema_parse";

/// Evidence class for a suspected-absent structured-output observation: a
/// strict or forced request returned prose or an unparseable body on a
/// clean stop. Versioned, internal contract -- see [`SCHEMA_PARSE`].
pub const SCHEMA_MISMATCH: &str = "schema_mismatch";

/// Evidence class for a verified web-search observation: canonical
/// search-result content blocks or usage server-tool evidence were
/// present. Versioned, internal contract -- see [`SCHEMA_PARSE`].
pub const SEARCH_BLOCKS: &str = "search_blocks";

/// Evidence class for a suspected-absent web-search observation: a
/// forced-search request produced no search evidence. Versioned, internal
/// contract -- see [`SCHEMA_PARSE`].
pub const SEARCH_ABSENT_FORCED: &str = "search_absent_forced";

/// Evidence class for a verified prompt-caching observation: a cache read
/// or creation was observed. Positive-only -- the negative side stays
/// with the existing backstop vocabulary. Versioned, internal contract --
/// see [`SCHEMA_PARSE`].
pub const CACHE_HIT: &str = "cache_hit";

/// Evidence class for a verified thinking observation: reasoning or
/// redacted-reasoning blocks were present when reasoning was requested.
/// Positive-only. Versioned, internal contract -- see [`SCHEMA_PARSE`].
pub const THINKING_BLOCKS: &str = "thinking_blocks";

/// Evidence class for a verified beta flag: a re-probe sent the flag and the
/// upstream accepted the request without the provider stripping it.
/// Positive-only. Versioned, internal contract -- see [`SCHEMA_PARSE`].
pub const BETA_ACCEPTED: &str = "beta_accepted";

/// Class of a `broken` row recording that a re-probe of a resident negative
/// was refused again, so replay backs its deadline off as the live settlement
/// did. Versioned, internal contract -- see [`SCHEMA_PARSE`].
///
/// Not in [`EVIDENCE_CLASSES`]: that list admits `verified` and `suspect` rows,
/// and this class may never make either.
pub const RECHECK_REFUSED: &str = "recheck_refused";

/// Every evidence-class token a positive-detection row may carry. A warm-rebuild replayer checks
/// membership through [`is_known_evidence_class`] to fail closed on a row
/// carrying a class it does not recognize, rather than replaying it blind.
pub const EVIDENCE_CLASSES: &[&str] = &[
    SCHEMA_PARSE,
    SCHEMA_MISMATCH,
    SEARCH_BLOCKS,
    SEARCH_ABSENT_FORCED,
    CACHE_HIT,
    THINKING_BLOCKS,
    BETA_ACCEPTED,
];

/// Whether `token` is a recognized evidence class. Open-set-tolerant:
/// consumers use this to skip a row whose class is absent or unrecognized
/// rather than panicking.
pub fn is_known_evidence_class(token: &str) -> bool {
    EVIDENCE_CLASSES.contains(&token)
}

/// Whether a learned negative came from a provider that names the
/// unsupported capability outright, or from an inferred free-text match.
///
/// The `as_str` tokens are a versioned, internal ledger contract: they
/// land in the usage ledger's `signal_tier` column and any future
/// warm-rebuild replayer reads them back. Changing a token silently
/// re-tiers historical rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalTier {
    /// The provider's error identifies the unsupported capability
    /// directly (e.g. an openai-compat `unsupported_parameter` token).
    /// A single observation is enough to act.
    SelfIdentifying,
    /// The capability was inferred from a whole-phrase match against a
    /// free-text error body. Requires corroboration before acting.
    Inferred,
}

impl SignalTier {
    /// Stable ledger token for this tier. Versioned, internal contract --
    /// see the type docs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SelfIdentifying => "self-identifying",
            Self::Inferred => "inferred",
        }
    }

    /// Open-set-tolerant parse of a persisted tier token. Unknown tokens
    /// yield `None` -- never a panic, never a silent default -- so a warm
    /// rebuild skips a row written by a newer tier vocabulary rather than
    /// crashing.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "self-identifying" => Some(Self::SelfIdentifying),
            "inferred" => Some(Self::Inferred),
            _ => None,
        }
    }
}

/// Which detection phase attributed a learned negative.
///
/// The `as_str` tokens are a versioned, internal ledger contract: they
/// land in the learned-capability ledger and any future warm-rebuild
/// replayer reads them back. Changing a token silently re-attributes
/// historical rows. `parse` is open-set-tolerant: an unknown token yields
/// `None` rather than panicking, so a ledger row written by a newer phase
/// vocabulary never crashes an older replayer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailurePhase {
    /// Wire-token strip phase: a droppable capability named directly by
    /// the provider's validation error.
    F1,
    /// Feature-naming phase: a non-droppable capability inferred from a
    /// per-provider deterministic pattern.
    F2,
    /// Positive-detection phase.
    F3,
}

impl FailurePhase {
    /// Stable ledger token for this phase. Versioned, internal contract --
    /// see the type docs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::F1 => "f1",
            Self::F2 => "f2",
            Self::F3 => "f3",
        }
    }

    /// Open-set-tolerant parse of a persisted phase token. Unknown
    /// tokens yield `None` -- never a panic, never a silent default.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "f1" => Some(Self::F1),
            "f2" => Some(Self::F2),
            "f3" => Some(Self::F3),
            _ => None,
        }
    }
}

/// Whether the evidence behind a learned negative came from live traffic
/// or from an out-of-band probe.
///
/// The `as_str` tokens are a versioned, internal ledger contract read
/// back by any future warm-rebuild replayer. `parse` is open-set-tolerant:
/// an unknown token yields `None` rather than panicking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceSource {
    /// Observed on a real client request in flight.
    Live,
    /// Observed by a routectl-issued probe.
    Probe,
}

impl EvidenceSource {
    /// Stable ledger token for this source. Versioned, internal contract --
    /// see the type docs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Probe => "probe",
        }
    }

    /// Open-set-tolerant parse of a persisted source token. Unknown
    /// tokens yield `None` -- never a panic, never a silent default.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "live" => Some(Self::Live),
            "probe" => Some(Self::Probe),
            _ => None,
        }
    }
}

/// The derived read-model verdict for a capability against a target.
///
/// This is a DERIVED view: only the negative verdicts persist in the
/// ledger; `Unknown` is computed at read time and `Assumed` only reads back
/// from older rows. The
/// `as_str` tokens are a versioned, internal ledger contract shared with
/// any warm-rebuild replayer. `Assumed(bool)` maps to `"assumed"`
/// regardless of the bool -- the bool is the assumption's polarity, not part
/// of the token; the phase inside `LearnedBroken` is likewise carried in a
/// sibling ledger field, not encoded in the verdict token. Reconstruct a
/// persisted verdict through `from_parts`, which reads those sibling
/// columns; it is open-set-tolerant so an unrecognized token never panics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A support assumption with no learned evidence behind it; the bool
    /// carries its polarity. Nothing mints it any more: it is kept so ledger
    /// rows carrying the `assumed` token still read back through
    /// `from_parts`.
    Assumed(bool),
    /// Confirmed working by positive detection.
    VerifiedWorking,
    /// Learned unsupported, attributed to the carried phase.
    LearnedBroken(FailurePhase),
    /// A suspect-absence negative from positive detection (phase F3): the
    /// capability was requested or forced but its expected evidence was
    /// absent on an otherwise clean response. Always persisted with phase
    /// `f3` and a recognized evidence class.
    SuspectIgnored,
    /// A previously learned negative that a successful re-probe settled.
    /// A ledger-event token in the shared verdict vocabulary rather than a
    /// resident read-model state: on warm rebuild it removes the resident
    /// entry for its key, so a probe-settled negative does not resurrect
    /// across a restart.
    Cleared,
    /// No signal in either direction.
    Unknown,
}

impl Verdict {
    /// Stable ledger token for this verdict. Versioned, internal contract --
    /// see the type docs. The bool in `Assumed` and the phase in
    /// `LearnedBroken` are not encoded here; they live in sibling ledger
    /// fields.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Assumed(_) => "assumed",
            Self::VerifiedWorking => "verified",
            Self::LearnedBroken(_) => "broken",
            Self::SuspectIgnored => "suspect",
            Self::Cleared => "cleared",
            Self::Unknown => "unknown",
        }
    }

    /// The attributed phase when this verdict is a learned negative;
    /// `None` for every other variant.
    pub const fn broken_phase(self) -> Option<FailurePhase> {
        match self {
            Self::LearnedBroken(phase) => Some(phase),
            _ => None,
        }
    }

    /// Reconstruct a verdict from a persisted ledger row: the verdict
    /// token plus the sibling `phase` and `prior` columns that carry the
    /// data the token itself does not encode. This is the documented
    /// entry point for ledger replay -- open-set-tolerant, so an
    /// unrecognized token yields `Unknown` and never panics.
    ///
    /// A data-carrying token whose sibling column is absent degrades to
    /// `Unknown` rather than fabricating a value: a `"broken"` row with
    /// no phase or an `"assumed"` row with no prior is malformed, and
    /// guessing a phase or truthiness would report a type-correct but
    /// wrong verdict downstream.
    pub fn from_parts(token: &str, phase: Option<FailurePhase>, prior: Option<bool>) -> Self {
        match token {
            "assumed" => match prior {
                Some(prior) => Self::Assumed(prior),
                None => Self::Unknown,
            },
            "verified" => Self::VerifiedWorking,
            "broken" => match phase {
                Some(phase) => Self::LearnedBroken(phase),
                None => Self::Unknown,
            },
            "suspect" => Self::SuspectIgnored,
            "cleared" => Self::Cleared,
            _ => Self::Unknown,
        }
    }
}

/// Known top-level Bedrock Converse request-bag prefixes. A Converse
/// body nests capability fields inside these bags, so a validation-error
/// path such as `additionalModelRequestFields.anthropic_beta` names the
/// capability in the segment immediately after the bag -- not in a
/// deeper smithy segment.
const BEDROCK_REQUEST_BAG_PREFIXES: &[&str] = &["additionalModelRequestFields", "toolConfig"];

/// Normalize a raw capability key to the canonical form shared by the
/// learned-capability registry, the usage-ledger writer, and the future
/// warm-rebuild replayer -- all of which must key off identical strings.
///
/// Conservative by design (open namespace): every provider kind other
/// than the exact `bedrock` routing kind passes its key through
/// unchanged, so an unknown key a provider names is a first-class
/// citizen. `bedrock` is the sole `kind_str()` token for Bedrock; the
/// `bedrock-invoke` / `bedrock-converse` labels are tracing-only and
/// never reach this seam, so the match is an exact literal.
///
/// Bedrock validation errors reference dotted smithy field paths where
/// the capability name sits at the HEAD of the path and deeper segments
/// are structural nesting (`toolSpec`, `inputSchema`, `json`). A Bedrock
/// key is therefore reduced to:
///
/// - the segment immediately FOLLOWING a known top-level request-bag
///   prefix (`additionalModelRequestFields`, `toolConfig`) when the path
///   starts with one -- e.g. `additionalModelRequestFields.anthropic_beta`
///   -> `anthropic_beta`, `toolConfig.tools.toolSpec.inputSchema` ->
///   `tools`;
/// - otherwise the FIRST non-empty segment -- e.g. `.anthropic_beta` ->
///   `anthropic_beta`, a bare `web_search` -> `web_search`.
///
/// When the path carries no non-empty segment at all (empty string, or
/// only separators like `...`), the raw string is returned verbatim so
/// distinct garbage never collapses onto one shared persisted key. This
/// keeps the reduction idempotent: the result of one pass has no leading
/// bag prefix, so a second pass returns it unchanged.
///
/// A key in the envelope-field namespace (`field:`-prefixed) is
/// exempt from the Bedrock reduction and returned verbatim: reducing a
/// dotted field key to its head segment would fuse distinct fields onto one
/// permanent token that could never be un-minted. This function does not
/// decide where such a key came from: upstream text can carry one (a
/// rejection echoing a client-chosen tool type), so keeping the namespace
/// to keys the router's field-repair guard minted is the learn path's job,
/// not this normalizer's. Testing the raw key is not enough for that: the
/// Bedrock reduction can itself produce a field-namespace key from a dotted
/// key outside the namespace (`toolConfig.<field key>` keeps the embedded
/// segment), so a producer of non-field keys must test this function's
/// OUTPUT.
pub fn normalize_capability_key(raw: &str, provider_kind: &str) -> String {
    if provider_kind == crate::provider_kind::config::BEDROCK && !is_field_namespace_key(raw) {
        return normalize_bedrock_key(raw);
    }
    raw.to_string()
}

/// The namespace name of envelope-field capability keys, without its `:`
/// separator. Only the name is held here; the router's field-capability
/// module owns the prefix and the only constructor. If the two ever
/// disagree, field keys on Bedrock reduce again and the router refuses
/// their identity -- the drift fails closed rather than minting a fused key.
const FIELD_NAMESPACE: &str = "field";

/// True when `raw` sits in the envelope-field namespace.
fn is_field_namespace_key(raw: &str) -> bool {
    raw.split_once(':')
        .is_some_and(|(namespace, _)| namespace == FIELD_NAMESPACE)
}

/// Whether a request asks for constrained decoding, the
/// [`STRUCTURED_OUTPUT`] feature: a canonical `response_format` requesting
/// json (`json_schema` / `json_object`), an `output_config.format` set to a
/// non-null value in `provider_extras`, or any strict tool
/// (`ToolDef::Custom` with `strict == Some(true)`, or `ToolDef::Other`
/// carrying `"strict": true`, a Chat freeform tool aside: it has no such
/// member). A `{"type":"text"}` directive, a non-object,
/// or an absent value is not a structured-output request.
#[must_use]
pub fn requests_structured_output(
    tools: &[crate::ToolDef],
    provider_extras: Option<&serde_json::Value>,
    response_format: Option<&serde_json::Value>,
) -> bool {
    let json_response_format = response_format
        .and_then(serde_json::Value::as_object)
        .and_then(|o| o.get("type"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|t| matches!(t, "json_schema" | "json_object"));
    if json_response_format {
        return true;
    }
    let has_format = provider_extras
        .and_then(|v| v.get("output_config"))
        .and_then(|oc| oc.get("format"))
        .is_some_and(|fmt| !fmt.is_null());
    has_format
        || tools.iter().any(|tool| match tool {
            crate::ToolDef::Custom(c) => c.strict == Some(true),
            crate::ToolDef::Other(v) => {
                !crate::tool_def::is_chat_freeform_tool(v)
                    && v.get("strict").and_then(serde_json::Value::as_bool) == Some(true)
            }
        })
}

fn normalize_bedrock_key(raw: &str) -> String {
    let mut segments = raw.split('.').filter(|segment| !segment.is_empty());
    let Some(first) = segments.next() else {
        return raw.to_string();
    };
    if BEDROCK_REQUEST_BAG_PREFIXES.contains(&first)
        && let Some(following) = segments.next()
    {
        return following.to_string();
    }
    first.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn well_known_capability_keys_contains_each_const() {
        assert!(WELL_KNOWN_CAPABILITY_KEYS.contains(&WEB_SEARCH));
        assert!(WELL_KNOWN_CAPABILITY_KEYS.contains(&COMPUTER_USE));
        assert!(WELL_KNOWN_CAPABILITY_KEYS.contains(&STRUCTURED_OUTPUT));
        assert!(WELL_KNOWN_CAPABILITY_KEYS.contains(&PROMPT_CACHING));
        assert!(WELL_KNOWN_CAPABILITY_KEYS.contains(&THINKING));
        assert!(WELL_KNOWN_CAPABILITY_KEYS.contains(&REASONING_REPLAY));
        assert!(WELL_KNOWN_CAPABILITY_KEYS.contains(&FORCED_TOOL_CHOICE));
    }

    #[test]
    fn reasoning_replay_is_distinct_from_thinking() {
        // Generation and replay are separate capabilities: a lane may
        // reject a foreign replay artifact while still reasoning fine.
        assert_ne!(REASONING_REPLAY, THINKING);
        assert_eq!(REASONING_REPLAY, "reasoning_replay");
    }

    #[test]
    fn well_known_capability_key_tokens_are_pinned() {
        assert_eq!(WEB_SEARCH, "web_search");
        assert_eq!(COMPUTER_USE, "computer_use");
        assert_eq!(STRUCTURED_OUTPUT, "structured_output");
        assert_eq!(PROMPT_CACHING, "prompt_caching");
        assert_eq!(THINKING, "thinking");
        assert_eq!(REASONING_REPLAY, "reasoning_replay");
        assert_eq!(FORCED_TOOL_CHOICE, "forced_tool_choice");
    }

    #[test]
    fn evidence_class_tokens_are_pinned() {
        assert_eq!(SCHEMA_PARSE, "schema_parse");
        assert_eq!(SCHEMA_MISMATCH, "schema_mismatch");
        assert_eq!(SEARCH_BLOCKS, "search_blocks");
        assert_eq!(SEARCH_ABSENT_FORCED, "search_absent_forced");
        assert_eq!(CACHE_HIT, "cache_hit");
        assert_eq!(THINKING_BLOCKS, "thinking_blocks");
        assert_eq!(BETA_ACCEPTED, "beta_accepted");
        assert_eq!(RECHECK_REFUSED, "recheck_refused");
    }

    #[test]
    fn is_known_evidence_class_recognizes_exactly_the_seven_pinned_tokens() {
        for token in EVIDENCE_CLASSES {
            assert!(is_known_evidence_class(token), "{token} must be recognized");
        }
        assert_eq!(EVIDENCE_CLASSES.len(), 7);
        assert!(!is_known_evidence_class("bogus_class"));
        assert!(!is_known_evidence_class(RECHECK_REFUSED));
        assert!(!is_known_evidence_class(""));
        assert!(!is_known_evidence_class("SCHEMA_PARSE"));
    }

    #[test]
    fn self_identifying_tier_maps_to_contract_token() {
        // Arrange
        let tier = SignalTier::SelfIdentifying;

        // Act
        let token = tier.as_str();

        // Assert
        assert_eq!(token, "self-identifying");
    }

    #[test]
    fn inferred_tier_maps_to_contract_token() {
        // Arrange
        let tier = SignalTier::Inferred;

        // Act
        let token = tier.as_str();

        // Assert
        assert_eq!(token, "inferred");
    }

    #[test]
    fn extracts_bedrock_bag_field_after_known_prefix() {
        // Arrange
        let raw = "additionalModelRequestFields.anthropic_beta";

        // Act
        let key = normalize_capability_key(raw, "bedrock");

        // Assert
        assert_eq!(key, "anthropic_beta");
    }

    #[test]
    fn extracts_bag_field_from_deeply_nested_bedrock_path() {
        // A deep Converse path resolves to the segment right after the
        // `toolConfig` bag, not the smithy leaf (`inputSchema` would match
        // nothing in the feature-key vocabulary).
        let raw = "toolConfig.tools.toolSpec.inputSchema";

        // Act -- `bedrock` is the only routing kind Bedrock ever presents.
        let key = normalize_capability_key(raw, "bedrock");

        // Assert
        assert_eq!(key, "tools");
    }

    #[test]
    fn bedrock_key_without_dots_passes_through() {
        // Arrange
        let raw = "web_search";

        // Act
        let key = normalize_capability_key(raw, "bedrock");

        // Assert
        assert_eq!(key, "web_search");
    }

    #[test]
    fn bedrock_leading_dot_yields_first_nonempty_segment() {
        // Arrange
        let raw = ".anthropic_beta";

        // Act
        let key = normalize_capability_key(raw, "bedrock");

        // Assert
        assert_eq!(key, "anthropic_beta");
    }

    #[test]
    fn bedrock_trailing_dot_after_bag_prefix_extracts_following_segment() {
        // Arrange
        let raw = "toolConfig.tools.";

        // Act
        let key = normalize_capability_key(raw, "bedrock");

        // Assert
        assert_eq!(key, "tools");
    }

    #[test]
    fn bedrock_all_dots_falls_back_to_raw() {
        // No non-empty segment -- keep the raw token so distinct garbage
        // never collapses onto one shared persisted key.
        let raw = "...";

        // Act
        let key = normalize_capability_key(raw, "bedrock");

        // Assert
        assert_eq!(key, "...");
    }

    #[test]
    fn non_bedrock_provider_passes_dotted_key_through_unchanged() {
        // Arrange -- open namespace: only Bedrock strips.
        let raw = "additionalModelRequestFields.anthropic_beta";

        // Act
        let key = normalize_capability_key(raw, "anthropic-api");

        // Assert
        assert_eq!(key, "additionalModelRequestFields.anthropic_beta");
    }

    #[test]
    fn openai_compat_passes_self_identifying_token_through_unchanged() {
        // Arrange
        let raw = "unsupported_parameter";

        // Act
        let key = normalize_capability_key(raw, "openai-compat");

        // Assert
        assert_eq!(key, "unsupported_parameter");
    }

    #[test]
    fn unknown_provider_kind_passes_key_through_unchanged() {
        // Arrange -- an unknown provider kind is a first-class namespace.
        let raw = "some.vendor.capability";

        // Act
        let key = normalize_capability_key(raw, "future-vendor");

        // Assert
        assert_eq!(key, "some.vendor.capability");
    }

    #[test]
    fn empty_key_returns_empty_for_any_provider() {
        // Arrange / Act / Assert
        assert_eq!(normalize_capability_key("", "bedrock"), "");
        assert_eq!(normalize_capability_key("", "anthropic-api"), "");
    }

    #[test]
    fn tracing_only_bedrock_labels_do_not_strip() {
        // `bedrock-invoke` / `bedrock-converse` are tracing labels, never
        // routing kinds; only the exact `bedrock` kind reaches this seam,
        // so these must pass through untouched.
        let raw = "toolConfig.tools.toolSpec.inputSchema";
        assert_eq!(normalize_capability_key(raw, "bedrock-invoke"), raw);
        assert_eq!(normalize_capability_key(raw, "bedrock-converse"), raw);
    }

    #[test]
    fn bedrock_normalization_is_idempotent() {
        // Arrange
        let raw = "additionalModelRequestFields.anthropic_beta";

        // Act
        let once = normalize_capability_key(raw, "bedrock");
        let twice = normalize_capability_key(&once, "bedrock");

        // Assert
        assert_eq!(once, twice);
    }

    #[test]
    fn deeply_nested_bedrock_normalization_is_idempotent() {
        // Arrange -- the new bag-following rule must still fixpoint.
        let raw = "toolConfig.tools.toolSpec.inputSchema";

        // Act
        let once = normalize_capability_key(raw, "bedrock");
        let twice = normalize_capability_key(&once, "bedrock");

        // Assert
        assert_eq!(once, "tools");
        assert_eq!(once, twice);
    }

    #[test]
    fn bedrock_raw_fallback_is_idempotent() {
        // Arrange -- a segment-less path returns raw; a second pass must
        // return the same raw.
        let raw = "...";

        // Act
        let once = normalize_capability_key(raw, "bedrock");
        let twice = normalize_capability_key(&once, "bedrock");

        // Assert
        assert_eq!(once, "...");
        assert_eq!(once, twice);
    }

    #[test]
    fn passthrough_normalization_is_idempotent() {
        // Arrange
        let raw = "some.vendor.capability";

        // Act
        let once = normalize_capability_key(raw, "anthropic-api");
        let twice = normalize_capability_key(&once, "anthropic-api");

        // Assert
        assert_eq!(once, twice);
    }

    #[test]
    fn a_field_namespace_key_passes_through_bedrock_normalization_unchanged() {
        for path in ["thinking.enabled.display", "a.b", "x"] {
            let raw = format!("{FIELD_NAMESPACE}:{path}");
            assert_eq!(
                normalize_capability_key(&raw, "bedrock"),
                raw,
                "a field key must not be reduced: {raw}"
            );
        }
    }

    #[test]
    fn a_key_outside_the_field_namespace_still_reduces_on_bedrock() {
        for (raw, reduced) in [
            ("anthropic.claude-v2:1", "anthropic"),
            ("fields:a.b", "fields:a"),
            ("Field:a.b", "Field:a"),
            (":a.b", ":a"),
            (
                "additionalModelRequestFields.anthropic_beta",
                "anthropic_beta",
            ),
        ] {
            assert_eq!(
                normalize_capability_key(raw, "bedrock"),
                reduced,
                "{raw} is outside the field namespace and must reduce as before"
            );
        }
    }

    #[test]
    fn reexported_from_crate_root() {
        // Arrange / Act -- pin the public re-export surface.
        let key = crate::normalize_capability_key("toolConfig.tools", "bedrock");
        let tier = crate::SignalTier::Inferred;

        // Assert
        assert_eq!(key, "tools");
        assert_eq!(tier.as_str(), "inferred");
    }

    #[test]
    fn failure_phase_tokens_are_pinned() {
        assert_eq!(FailurePhase::F1.as_str(), "f1");
        assert_eq!(FailurePhase::F2.as_str(), "f2");
        assert_eq!(FailurePhase::F3.as_str(), "f3");
    }

    #[test]
    fn failure_phase_round_trips_through_its_token() {
        for phase in [FailurePhase::F1, FailurePhase::F2, FailurePhase::F3] {
            assert_eq!(FailurePhase::parse(phase.as_str()), Some(phase));
        }
    }

    #[test]
    fn failure_phase_parse_rejects_garbage_without_panic() {
        assert_eq!(FailurePhase::parse("f4"), None);
        assert_eq!(FailurePhase::parse(""), None);
        assert_eq!(FailurePhase::parse("F1"), None);
    }

    #[test]
    fn evidence_source_tokens_are_pinned() {
        assert_eq!(EvidenceSource::Live.as_str(), "live");
        assert_eq!(EvidenceSource::Probe.as_str(), "probe");
    }

    #[test]
    fn evidence_source_round_trips_through_its_token() {
        for source in [EvidenceSource::Live, EvidenceSource::Probe] {
            assert_eq!(EvidenceSource::parse(source.as_str()), Some(source));
        }
    }

    #[test]
    fn evidence_source_parse_rejects_garbage_without_panic() {
        assert_eq!(EvidenceSource::parse("synthetic"), None);
        assert_eq!(EvidenceSource::parse(""), None);
    }

    #[test]
    fn signal_tier_tokens_are_pinned() {
        assert_eq!(SignalTier::SelfIdentifying.as_str(), "self-identifying");
        assert_eq!(SignalTier::Inferred.as_str(), "inferred");
    }

    #[test]
    fn signal_tier_round_trips_through_its_token() {
        for tier in [SignalTier::SelfIdentifying, SignalTier::Inferred] {
            assert_eq!(SignalTier::parse(tier.as_str()), Some(tier));
        }
    }

    #[test]
    fn signal_tier_parse_rejects_garbage_without_panic() {
        assert_eq!(SignalTier::parse("structural"), None);
        assert_eq!(SignalTier::parse("SELF-IDENTIFYING"), None);
        assert_eq!(SignalTier::parse(""), None);
    }

    #[test]
    fn verdict_tokens_are_pinned() {
        assert_eq!(Verdict::Assumed(true).as_str(), "assumed");
        assert_eq!(Verdict::Assumed(false).as_str(), "assumed");
        assert_eq!(Verdict::VerifiedWorking.as_str(), "verified");
        assert_eq!(Verdict::LearnedBroken(FailurePhase::F1).as_str(), "broken");
        assert_eq!(Verdict::LearnedBroken(FailurePhase::F2).as_str(), "broken");
        assert_eq!(Verdict::SuspectIgnored.as_str(), "suspect");
        assert_eq!(Verdict::Cleared.as_str(), "cleared");
        assert_eq!(Verdict::Unknown.as_str(), "unknown");
    }

    #[test]
    fn verdict_from_parts_round_trips_with_sibling_columns() {
        // Assumed carries its prior truthiness via the prior column.
        assert_eq!(
            Verdict::from_parts("assumed", None, Some(true)),
            Verdict::Assumed(true)
        );
        assert_eq!(
            Verdict::from_parts("assumed", None, Some(false)),
            Verdict::Assumed(false)
        );
        // Broken carries its phase via the phase column -- every phase,
        // not a fabricated default.
        for phase in [FailurePhase::F1, FailurePhase::F2, FailurePhase::F3] {
            assert_eq!(
                Verdict::from_parts("broken", Some(phase), None),
                Verdict::LearnedBroken(phase)
            );
        }
        // Data-free tokens ignore the sibling columns.
        assert_eq!(
            Verdict::from_parts("verified", None, None),
            Verdict::VerifiedWorking
        );
        assert_eq!(
            Verdict::from_parts("suspect", None, None),
            Verdict::SuspectIgnored
        );
        assert_eq!(Verdict::from_parts("cleared", None, None), Verdict::Cleared);
        assert_eq!(Verdict::from_parts("unknown", None, None), Verdict::Unknown);
    }

    #[test]
    fn verdict_from_parts_is_open_set_tolerant() {
        assert_eq!(
            Verdict::from_parts("gibberish", Some(FailurePhase::F1), Some(true)),
            Verdict::Unknown
        );
        assert_eq!(Verdict::from_parts("", None, None), Verdict::Unknown);
        assert_eq!(
            Verdict::from_parts("VERIFIED", None, None),
            Verdict::Unknown
        );
    }

    #[test]
    fn verdict_from_parts_degrades_when_sibling_column_missing() {
        // A data-carrying token with its sibling column absent degrades
        // to Unknown rather than fabricating a phase or a prior.
        assert_eq!(Verdict::from_parts("broken", None, None), Verdict::Unknown);
        assert_eq!(Verdict::from_parts("assumed", None, None), Verdict::Unknown);
        // A stray sibling column on a data-free token is ignored.
        assert_eq!(
            Verdict::from_parts("broken", None, Some(true)),
            Verdict::Unknown
        );
    }

    #[test]
    fn learned_broken_exposes_its_phase() {
        assert_eq!(
            Verdict::LearnedBroken(FailurePhase::F2).broken_phase(),
            Some(FailurePhase::F2)
        );
        assert_eq!(Verdict::VerifiedWorking.broken_phase(), None);
        assert_eq!(Verdict::Assumed(true).broken_phase(), None);
        assert_eq!(Verdict::Unknown.broken_phase(), None);
    }

    #[test]
    fn verdict_types_reexported_from_crate_root() {
        // Pin the public re-export surface for the new contract types.
        let phase = crate::FailurePhase::F2;
        let source = crate::EvidenceSource::Probe;
        let verdict = crate::Verdict::LearnedBroken(phase);

        assert_eq!(phase.as_str(), "f2");
        assert_eq!(source.as_str(), "probe");
        assert_eq!(verdict.as_str(), "broken");
        assert_eq!(verdict.broken_phase(), Some(crate::FailurePhase::F2));
    }

    #[test]
    fn well_known_keys_and_evidence_classes_reexported_from_crate_root() {
        // Pin the public re-export surface consumed by the detector crate.
        assert_eq!(crate::PROMPT_CACHING, "prompt_caching");
        assert_eq!(crate::THINKING, "thinking");
        assert_eq!(crate::SCHEMA_PARSE, "schema_parse");
        assert_eq!(crate::SCHEMA_MISMATCH, "schema_mismatch");
        assert_eq!(crate::SEARCH_BLOCKS, "search_blocks");
        assert_eq!(crate::SEARCH_ABSENT_FORCED, "search_absent_forced");
        assert_eq!(crate::CACHE_HIT, "cache_hit");
        assert_eq!(crate::THINKING_BLOCKS, "thinking_blocks");
    }
}
