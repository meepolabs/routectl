//! Resolves a use-time upstream rejection to the CANONICAL capability it
//! names -- the single closed-set resolver shared by learn capture,
//! act-side route-away/strip lookup (via the same canonical key namespace),
//! and probe same-capability settlement. Its output keys on the request's
//! capability namespace (the `derive_feature_keys` vocabulary), so a learned
//! negative and a later dispatch-time lookup meet on identical strings.
//!
//! Data-driven, keyed by provider `kind` (the `class_policy` pattern), and
//! deliberately outside `routectl-core` -- the failure classifier stays
//! body-parse free, and this is not a `Provider` trait method. Each arm also
//! attributes a detection PHASE: the wire-token arms are `FailurePhase::F1`
//! (the upstream named a parameter or field path), the feature-naming arm is
//! `FailurePhase::F2` (the upstream named the feature in prose). Arms:
//!
//! - SELF-IDENTIFYING: the classifier already lifted the rejection to
//!   [`FailureClass::FeatureUnsupported`]. For openai-compat, the class
//!   carries an `error.code` TOKEN (`unsupported_parameter`, ...), which is
//!   NOT a capability key; the field that actually names the offending
//!   capability is `error.param` -- a WIRE param name (`response_format`,
//!   ...), which is not itself the request-capability key either. So this
//!   arm maps `/error/param` onto the canonical request-capability namespace
//!   through a CLOSED set: an explicit translation table
//!   ([`OPENAI_PARAM_TRANSLATIONS`], e.g. `response_format` ->
//!   `structured_output`) for wire params that name a capability under a
//!   different key than the request side, plus a passthrough for a param
//!   that -- after [`canonical_tool_key`] + `normalize_capability_key` -- is
//!   ALREADY a well-known capability key (a typed built-in tool an upstream
//!   rejects by `type`). A param outside that closed set, or an absent
//!   `param`, yields `None` -- the loop never learns a capability the request
//!   side cannot look up under the same key -- EXCEPT the small closed set of
//!   paramless rejections that still name a correct target-level route-away
//!   (a geo/region block), for which the code token itself is the canonical
//!   key. For other providers (Bedrock, as its token table grows) the class
//!   carries a field path and is normalized directly. One observation is
//!   trustworthy. A whole `error.message` that equals, byte for byte, a
//!   captured rejection naming one capability is self-identifying too: the
//!   exact-phrase tables ([`BEDROCK_VALIDATION_PHRASES`],
//!   [`ANTHROPIC_EXACT_PHRASES`]) compare case-sensitively, so only the
//!   captured wording matches.
//! - INFERRED: a generic [`FailureClass::BadRequest`] whose free-text
//!   `error.message` names a capability only in prose. Matched by
//!   whole-phrase equality (case-insensitive) against a small per-provider
//!   table of phrases grounded in real captured / documented 400 envelopes.
//!   Precision over recall: an unverified phrase is omitted, and a
//!   near-miss or embedded phrase never matches.
//! - FEATURE-NAMING (F2): a [`FailureClass::BadRequest`] whose free-text
//!   `error.message` names the offending FEATURE explicitly. Matched by the
//!   anchored-template pipeline (the Bedrock-validation discipline reused for
//!   the nested `/error/message` shape) against per-provider CLOSED tables
//!   that ship EMPTY -- so F2 never fires on real traffic until a captured
//!   envelope grounds a pattern, mirroring the wire-token tables' precision.
//!
//! Every other class, provider, or malformed body yields `None` -- the
//! resolver never manufactures a false positive.

use routectl_core::capability::{
    FailurePhase, REASONING_REPLAY, STRUCTURED_OUTPUT, SignalTier, WELL_KNOWN_CAPABILITY_KEYS,
    normalize_capability_key,
};
use routectl_core::error::Error;
use routectl_core::failure_class::{ClassifiedFailure, FailureClass};
use routectl_core::{is_safe_token, strip_converse_errors_prefix};

use crate::feature_keys::{FORCED_TOOL_CHOICE, canonical_tool_key};

/// The openai-compat provider `kind` string. For this family the
/// `FeatureUnsupported` class carries an `error.code` token rather than a
/// capability, so the resolver reads `/error/param` instead.
const OPENAI_COMPAT_KIND: &str = routectl_core::provider_kind::config::OPENAI_COMPAT;

/// The native AWS Bedrock provider `kind` string. On a generic `BadRequest`
/// this family reports the rejected field in a FLAT `{"__type","message"}`
/// envelope, not the nested `/error/message` shape the inferred arm reads --
/// so it gets its own top-level reader and an anchored-template extraction
/// path rather than the whole-phrase table.
const BEDROCK_KIND: &str = routectl_core::provider_kind::config::BEDROCK;

/// The native OpenAI Responses provider `kind` string. Its lanes differ in
/// which reasoning artifacts they accept on replay, so its inferred table
/// carries the replay-rejection phrase.
const OPENAI_RESPONSES_KIND: &str = routectl_core::provider_kind::config::OPENAI_RESPONSES;

/// Closed-set translation of an openai-compat `error.param` WIRE param name
/// onto the canonical request-capability key the request side derives and
/// the act side looks up. openai names the offending field by its wire key
/// (`response_format` for constrained decoding), which the request side keys
/// under a DIFFERENT canonical name (`structured_output`); without this
/// mapping a learned negative keyed on the raw wire param would never meet
/// the request-derived key, so the loop would never route away.
///
/// EXTENSION POINT: add a `(wire_param, canonical_key)` row here when a new
/// provider body surface must map onto an existing canonical capability. A
/// param whose canonicalized form is ALREADY a well-known capability key
/// (a typed built-in tool an upstream rejects by `type`) passes through
/// without a row; every other param yields `None` (no-learn), keeping the
/// set closed.
const OPENAI_PARAM_TRANSLATIONS: &[(&str, &str)] = &[("response_format", STRUCTURED_OUTPUT)];

/// The openai `error.code` tokens that refuse a parameter named elsewhere in
/// the envelope, so name no capability themselves.
const OPENAI_REFUSED_PARAM_CODES: [&str; 2] = ["unsupported_parameter", "unsupported_value"];

/// openai-compat `error.code` tokens whose rejection carries no
/// `/error/param` yet still names a correct route-away: a geo/region block
/// applies to the whole account, not a single request field. For these the
/// code token itself is the canonical key. Every other paramless openai
/// rejection yields `None` (no-learn).
///
/// DORMANT at capture: this token is a target-level geo signal, not a
/// request-derived feature, so `derive_feature_keys` never produces it and
/// the request-membership gate in `observe_for_learning` blocks the learn.
/// A target-level route-away for geo-blocks needs its own mechanism (out of
/// scope here); the resolver arm stays so that mechanism can reuse it.
const OPENAI_PARAMLESS_ROUTE_AWAY: &[&str] = &["unsupported_country_region_territory"];

/// A learned capability key. Feature keys are open-namespace strings
/// shared with operator overrides and the alias-chain pre-filter.
type FeatureKey = String;

/// Capability key for assistant-message prefill. Open-namespace key (not
/// one of the well-known `routectl_core::capability` consts): the registry
/// namespace is open, so a capability the upstream names by prose is a
/// first-class key.
///
/// DORMANT until an act-side derivation for this capability exists. The
/// resolver emits `prefill` for a matched phrase, but `derive_feature_keys`
/// has no rule that produces it, so the capture-side request-membership gate
/// (`request_features.contains(key)` in `observe_for_learning`) blocks the
/// learn: learn-side output is not yet a subset of the act-side vocabulary.
/// The table and matcher stay wired so the day an act-side derivation lands,
/// the loop closes with no matcher change.
pub const PREFILL: &str = "prefill";

/// One inferred-rejection phrase: a free-text `error.message` that names
/// `capability`. Comparison is case-insensitive over the trimmed message.
struct InferredPhrase {
    /// The upstream `error.message` phrase.
    phrase: &'static str,
    /// When true the phrase is a PREFIX anchor rather than the whole
    /// message. Reserved for a rejection whose message ends in a variable
    /// tail (an enumeration of accepted values, a echoed identifier) whose
    /// exact rendering is not captured: full equality on an unverified
    /// tail is precision the evidence does not support and leaves the row
    /// permanently dead, while an anchored prefix still fails closed on a
    /// reworded or embedded message.
    prefix_anchored: bool,
    /// The capability key the phrase names.
    capability: &'static str,
}

impl InferredPhrase {
    /// Whether a trimmed upstream message matches this row. `get` rather
    /// than a slice index so a multi-byte boundary at the anchor length
    /// degrades to a non-match instead of panicking on hostile input.
    fn matches(&self, message: &str) -> bool {
        if self.prefix_anchored {
            return message
                .get(..self.phrase.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(self.phrase));
        }
        self.phrase.eq_ignore_ascii_case(message)
    }
}

/// The message a model that refuses a forced `tool_choice` returns, verbatim
/// and identical on the first-party Messages API and on Bedrock (both
/// InvokeModel and, inside its wrapper, Converse). It names both forcing
/// modes at once, so it carries no signal about which one was sent.
pub const FORCED_TOOL_CHOICE_REJECTION: &str =
    "tool_choice: type \"tool\" and \"any\" are not supported for this model.";

/// Anthropic Messages API inferred-rejection phrases. Small by design;
/// each phrase is grounded in a real captured / documented 400 envelope
/// (sources cited in the module tests). Unverified capabilities wait.
const ANTHROPIC_INFERRED: &[InferredPhrase] = &[InferredPhrase {
    phrase: "Prefilling assistant messages is not supported for this model.",
    prefix_anchored: false,
    capability: PREFILL,
}];

/// Anthropic Messages API rejections whose whole `error.message` names one
/// capability and is pinned against a committed capture, so equality is
/// case-sensitive and byte-exact. A row belongs here only while a test welds
/// its phrase to the captured body; a phrase without that weld stays in
/// [`ANTHROPIC_INFERRED`].
const ANTHROPIC_EXACT_PHRASES: &[(&str, &str)] =
    &[(FORCED_TOOL_CHOICE_REJECTION, FORCED_TOOL_CHOICE)];

/// OpenAI Responses inferred-rejection phrases. The content-validating lane
/// family checks the encrypted-content PREFIX and rejects a blob minted by
/// the id-validating family with this message; it names the replay of a
/// prior artifact, not the ability to reason, so it resolves to
/// [`REASONING_REPLAY`] and never to `thinking`.
///
/// Prefix-anchored on the tail-free phrase, matching the anchor the
/// structured classifier's replay signature uses: the real message ends in
/// a parenthesized list of accepted content prefixes whose exact rendering
/// is not captured, so whole-phrase equality against a guessed tail would
/// leave this row dead on real traffic.
const OPENAI_RESPONSES_INFERRED: &[InferredPhrase] = &[InferredPhrase {
    phrase: "encrypted content missing recognized prefix",
    prefix_anchored: true,
    capability: REASONING_REPLAY,
}];

/// Anchored-template extractions for a provider's F2 FEATURE-NAMING rejection
/// message: a `BadRequest` whose free-text `error.message` names the
/// offending FEATURE explicitly (self-identifying) rather than a wire token.
/// Each entry is a `(prefix, suffix)` literal template bracketing exactly ONE
/// extracted token; the whole trimmed message must equal `prefix + token +
/// suffix`, so wording drift, an extra sentence, or a missing anchor all fail
/// closed -- the [`BEDROCK_VALIDATION_TEMPLATES`] discipline reused for the
/// nested `/error/message` shape.
///
/// Ships EMPTY (precision over recall): no entry without a real captured
/// envelope, mirroring the wire-token tables' discipline exactly. Provisional
/// shapes live in test data only, so F2 never fires on real traffic until a
/// pattern is grounded.
const ANTHROPIC_FEATURE_NAMING_TEMPLATES: &[(&str, &str)] = &[];

/// Closed-set translation of a normalized F2 feature-naming token onto the
/// canonical request-capability key the request side derives and the act side
/// looks up (the [`OPENAI_PARAM_TRANSLATIONS`] pattern). A token outside this
/// set yields `None` (no-learn), keeping the set closed.
///
/// Ships EMPTY alongside the template table.
const ANTHROPIC_FEATURE_NAMING_TRANSLATIONS: &[(&str, &str)] = &[];

/// Resolve a classified rejection to the CANONICAL capability it names, the
/// signal tier of that evidence, and the DETECTION PHASE that attributed it,
/// or `None` when the rejection names no capability this resolver can
/// attribute. The single shared resolver: its output keys on the
/// request-capability namespace so learn capture, the act-side lookup, and
/// probe settlement all meet on identical strings.
///
/// Every wire-token arm attributes [`FailurePhase::F1`] (the upstream named a
/// wire parameter or field path). The feature-naming arm attributes
/// [`FailurePhase::F2`] (the upstream named the offending feature in prose);
/// its per-provider tables ship EMPTY, so F2 never fires on real traffic
/// until a captured envelope grounds a pattern.
pub fn resolve_requested_capability(
    provider_kind: &str,
    err: &Error,
    cf: &ClassifiedFailure,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    match &cf.class {
        FailureClass::FeatureUnsupported { capability } => {
            resolve_self_identifying(provider_kind, err, capability)
        }
        FailureClass::BadRequest if provider_kind == BEDROCK_KIND => match_bedrock_validation(err),
        // Self-identifying arms outrank inferred prose, so they are tried
        // first; with the shipped-empty F2 tables the feature-naming arm always
        // falls through on real traffic.
        FailureClass::BadRequest => match_feature_naming(provider_kind, err)
            .or_else(|| match_anthropic_tool_rejection(provider_kind, err))
            .or_else(|| match_anthropic_exact_phrase(provider_kind, err))
            .or_else(|| match_inferred(provider_kind, err)),
        _ => None,
    }
}

/// Whether the failure names a capability the target's model lacks, read by
/// the failure decision to scope a native 400 or 422 to the `[models]` entry
/// instead of the whole endpoint, so another model on the same origin stays
/// reachable for the rest of the request.
///
/// A thin wrapper over [`resolve_requested_capability`], called with the
/// class the classifier gave and the target's
/// provider kind. Every row added to the resolver therefore also narrows
/// routing scope, and must be as exact as a learn row already has to be. It
/// reads neither the `[capability]` switch nor whether the credential is
/// forwarded, and is the same on every dispatch surface: how far a failure
/// reaches does not depend on whether this daemon learns from it.
pub fn names_requested_capability(
    provider_kind: &str,
    err: &Error,
    native: &ClassifiedFailure,
) -> bool {
    resolve_requested_capability(provider_kind, err, native).is_some()
}

/// The self-identifying arm. For openai-compat the class token is an
/// `error.code`, not a capability, so the real capability is read from
/// `/error/param`; other providers carry a field path in the token and are
/// normalized directly.
fn resolve_self_identifying(
    provider_kind: &str,
    err: &Error,
    upstream_token: &str,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    if provider_kind == OPENAI_COMPAT_KIND {
        return resolve_openai_param(err, upstream_token);
    }
    // The class token here is an `error.code` too, one that says a parameter or
    // its value is refused and not which.
    if provider_kind == OPENAI_RESPONSES_KIND
        && OPENAI_REFUSED_PARAM_CODES.contains(&upstream_token)
    {
        return None;
    }
    Some((
        normalize_capability_key(upstream_token, provider_kind),
        SignalTier::SelfIdentifying,
        FailurePhase::F1,
    ))
}

/// openai-compat: map `/error/param` onto the canonical request-capability
/// namespace through the closed set (an explicit translation row, then a
/// well-known tool-type passthrough), so a learned key lands where the
/// request side derives it. A missing param yields `None` unless the code
/// token is a paramless route-away.
fn resolve_openai_param(
    err: &Error,
    upstream_token: &str,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    if let Some(param) = upstream_error_field(err, "param") {
        return resolve_openai_param_surface(param.trim());
    }
    if OPENAI_PARAMLESS_ROUTE_AWAY.contains(&upstream_token) {
        return Some((
            upstream_token.to_string(),
            SignalTier::SelfIdentifying,
            FailurePhase::F1,
        ));
    }
    None
}

/// Resolve a raw openai `error.param` surface against the closed set: an
/// explicit translation row first, then a well-known tool-type passthrough
/// (canonicalized via `canonical_tool_key` + `normalize_capability_key`),
/// else `None`. The set is closed so an arbitrary rejected wire param never
/// learns a key the act side cannot look up.
fn resolve_openai_param_surface(param: &str) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    // Share one date-stripped input across both closed-set paths so a dated
    // variant of a translated surface (`response_format_20250305`) still
    // resolves rather than silently falling through to no-learn.
    let base = canonical_tool_key(param);
    if let Some((_, canonical)) = OPENAI_PARAM_TRANSLATIONS
        .iter()
        .find(|(surface, _)| *surface == base)
    {
        return Some((
            (*canonical).to_string(),
            SignalTier::SelfIdentifying,
            FailurePhase::F1,
        ));
    }
    let canonical = normalize_capability_key(base, OPENAI_COMPAT_KIND);
    if WELL_KNOWN_CAPABILITY_KEYS.contains(&canonical.as_str()) {
        return Some((canonical, SignalTier::SelfIdentifying, FailurePhase::F1));
    }
    None
}

/// Match the upstream `error.message` against the provider's inferred
/// table: whole-phrase equality, or an anchored PREFIX for a row whose
/// message carries a variable tail. Both are case-insensitive over the
/// trimmed message and both fail closed on an embedded or reworded phrase.
fn match_inferred(
    provider_kind: &str,
    err: &Error,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    let table = inferred_table_for(provider_kind)?;
    let message = upstream_error_field(err, "message")?;
    let needle = message.trim();
    let matched = table.iter().find(|entry| entry.matches(needle))?;
    Some((
        matched.capability.to_string(),
        SignalTier::Inferred,
        FailurePhase::F1,
    ))
}

/// The inferred phrase table for a provider `kind`, or `None` when the
/// provider has no inferred matcher.
fn inferred_table_for(provider_kind: &str) -> Option<&'static [InferredPhrase]> {
    match provider_kind {
        routectl_core::provider_kind::config::ANTHROPIC_API => Some(ANTHROPIC_INFERRED),
        OPENAI_RESPONSES_KIND => Some(OPENAI_RESPONSES_INFERRED),
        _ => None,
    }
}

/// The F2 feature-naming arm: a `BadRequest` whose free-text `error.message`
/// names the offending FEATURE explicitly. Reads the nested `/error/message`,
/// then runs the provider's anchored-template pipeline. With the shipped-empty
/// tables this always yields `None`, so F2 never fires on real traffic.
fn match_feature_naming(
    provider_kind: &str,
    err: &Error,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    let (templates, translations) = feature_naming_tables_for(provider_kind)?;
    let message = upstream_error_field(err, "message")?;
    extract_feature_naming_capability(&message, provider_kind, templates, translations)
}

/// The `(templates, translations)` feature-naming tables for a provider
/// `kind`, or `None` when the provider has no feature-naming matcher in this
/// slice. Both tables ship EMPTY, so a present provider still yields no match.
type PatternTable = &'static [(&'static str, &'static str)];

fn feature_naming_tables_for(provider_kind: &str) -> Option<(PatternTable, PatternTable)> {
    match provider_kind {
        routectl_core::provider_kind::config::ANTHROPIC_API => Some((
            ANTHROPIC_FEATURE_NAMING_TEMPLATES,
            ANTHROPIC_FEATURE_NAMING_TRANSLATIONS,
        )),
        _ => None,
    }
}

/// True when `provider_kind` carries a feature-naming (F2) table at all
/// (currently or empty). The learn-side drift observer uses it to fire ONLY
/// for a provider whose F2 table exists yet matched nothing -- a deterministic
/// feature-carrying rejection that a grounded pattern could have attributed --
/// rather than for every unresolved rejection on every provider.
pub fn has_feature_naming_table(provider_kind: &str) -> bool {
    feature_naming_tables_for(provider_kind).is_some()
}

/// Run the feature-naming anchored-template pipeline over a trimmed `message`
/// (the [`extract_bedrock_capability`] precedent): the first template whose
/// anchors bracket the message extracts its single token; the token must be
/// token-shaped ASCII ([`is_safe_token`]) or the match fails closed; the
/// normalized token must resolve through the closed `translations` set to a
/// canonical capability. The upstream named the feature explicitly, so a match
/// is self-identifying evidence at [`FailurePhase::F2`]. Split from the table
/// consts so tests can drive the engine with provisional shapes without
/// touching the shipped-empty production tables.
fn extract_feature_naming_capability(
    message: &str,
    provider_kind: &str,
    templates: &[(&str, &str)],
    translations: &[(&str, &str)],
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    let needle = message.trim();
    let token = templates
        .iter()
        .find_map(|&(prefix, suffix)| extract_anchored_token(needle, prefix, suffix))?;
    if !is_safe_token(token) {
        return None;
    }
    let normalized = normalize_capability_key(token, provider_kind);
    let capability = translations
        .iter()
        .find_map(|&(surface, canonical)| (normalized == surface).then_some(canonical))?;
    Some((
        capability.to_string(),
        SignalTier::SelfIdentifying,
        FailurePhase::F2,
    ))
}

/// Extract `error.<field>` (a string) from the body parse an
/// [`Error::Upstream`] carries ([`Error::parsed_body`]); the body text is
/// never parsed here, so the routing path cannot be made to re-parse a large
/// upstream body. Shared by the self-identifying `param` read and the
/// inferred `message` read. Any non-upstream error variant, a body over
/// [`routectl_core::MAX_ERROR_BODY_BYTES`] (it carries no parse), a non-JSON
/// body, a missing field, or a non-string value yields `None`.
fn upstream_error_field(err: &Error, field: &str) -> Option<String> {
    let error = err.parsed_body()?.value().get("error")?;
    error.get(field)?.as_str().map(str::to_string)
}

/// The upstream `error.param` string, for observability enrichment on the
/// learn event -- emitted ONLY when [`is_safe_token`] holds. Shares the
/// same over-cap / non-JSON / missing-field guard as the resolver's read;
/// carries the capability the upstream named, never a request body / message
/// / prompt. An unsafe (oversized, whitespace/control-laden, or empty) param
/// yields `None` so the log boundary never trusts the raw upstream field.
pub fn upstream_param(err: &Error) -> Option<String> {
    upstream_error_field(err, "param").filter(|param| is_safe_token(param))
}

/// The `__type` discriminant an AWS Bedrock request-validation 400 carries.
/// Aliases the providers crate's single source of truth for the token, so the
/// matcher's gate and the lane that lifts it cannot drift. Used only for drift
/// observability at the learn site (a rejection whose lifted type is this yet
/// matched no template is visible wording drift), never to attribute a
/// capability.
const BEDROCK_VALIDATION_EXCEPTION_TYPE: &str = routectl_providers::VALIDATION_EXCEPTION_TYPE;

/// How a Bedrock validation template's extracted token becomes a capability
/// key. Both steps fail closed on a token that is not token-shaped ASCII
/// ([`is_safe_token`]).
#[derive(Debug, Clone, Copy)]
enum TokenKey<'a> {
    /// Open set: a rejected tool type keys exactly as `derive_feature_keys`
    /// keys a `tools[]` entry of that type ([`tool_type_key`]), so any dated
    /// version of any tool lands on the key the request side derives.
    ToolType,
    /// Closed set: the token, normalized via [`normalize_capability_key`],
    /// must hit a translation row.
    Translated(&'a [(&'a str, &'a str)]),
}

/// One anchored Bedrock validation template: the whole message must equal
/// `prefix + token + suffix`, and `key` turns the token into a capability.
#[derive(Debug, Clone, Copy)]
struct BedrockTemplate<'a> {
    prefix: &'a str,
    suffix: &'a str,
    key: TokenKey<'a>,
}

/// Anchored-template extractions for a Bedrock `ValidationException`
/// message, each with exactly ONE extracted token between literal anchors;
/// wording drift, an extra sentence, or a missing anchor all fail closed.
///
/// Grounded byte-for-byte in captured bedrock-runtime 400 envelopes:
/// - a rejected tool type, single-quoted
///   (`tool type '<type>' is not supported for this model`), keyed through
///   the open [`TokenKey::ToolType`] step;
/// - a rejected request field, pydantic-style prefix
///   (`<field>: Extra inputs are not permitted`), keyed through the closed
///   [`BEDROCK_TOKEN_TRANSLATIONS`] set. A field name with no row stays
///   dormant: the seam extracts, but nothing is learned.
const BEDROCK_VALIDATION_TEMPLATES: &[BedrockTemplate<'static>] = &[
    BedrockTemplate {
        prefix: "tool type '",
        suffix: "' is not supported for this model",
        key: TokenKey::ToolType,
    },
    BedrockTemplate {
        prefix: "",
        suffix: ": Extra inputs are not permitted",
        key: TokenKey::Translated(BEDROCK_TOKEN_TRANSLATIONS),
    },
];

/// Closed-set translation of a normalized Bedrock field-template token onto
/// the canonical request-capability key the request side derives and the act
/// side looks up (the [`OPENAI_PARAM_TRANSLATIONS`] pattern). A token outside
/// this set yields `None` (no-learn), keeping the field leg closed: a rejected
/// wire field name is not a `derive_feature_keys`-producible key.
const BEDROCK_TOKEN_TRANSLATIONS: &[(&str, &str)] = &[("advisor", "advisor")];

/// Whole-message Bedrock `ValidationException` rejections that name a
/// capability without bracketing a token, so the anchored-template engine
/// cannot read them. Matched by exact equality after the discriminator gate,
/// on the bare message (InvokeModel) or on the message inside exactly one
/// Converse errors wrapper ([`strip_converse_errors_prefix`]).
///
/// The structured-output row is a full phrase rather than a field-template
/// translation because Bedrock normalization reduces every `output_config.*`
/// path to `output_config`, which would also catch rejections of its other
/// members.
const BEDROCK_VALIDATION_PHRASES: &[(&str, &str)] = &[
    (FORCED_TOOL_CHOICE_REJECTION, FORCED_TOOL_CHOICE),
    (
        "output_config.format: Extra inputs are not permitted",
        STRUCTURED_OUTPUT,
    ),
];

/// The Bedrock `BadRequest` arm: gate on the lifted `ValidationException`
/// discriminator, then read the flat validation message and run the
/// anchored-template extraction pipeline. The discriminator gate fires
/// BEFORE the message read: the captured must-not-learn rejections (a bad
/// model id, an unknown beta flag) share the exact flat-envelope shape of
/// the learnable one, so shape alone cannot discriminate -- only the lifted
/// type may unlock a match. A rejection without the lifted discriminator
/// yields `None` (a visible, recoverable non-learn) rather than risking a
/// silent false attribution from a shape fallback. The trimmed message loses
/// at most one Converse errors wrapper before ANY leg reads it, so a
/// Converse-wrapped rejection resolves exactly as its bare InvokeModel form.
fn match_bedrock_validation(err: &Error) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    if !is_bedrock_validation_exception(err) {
        return None;
    }
    let message = bedrock_validation_message(err)?;
    let unwrapped = strip_converse_errors_prefix(message.trim());
    extract_bedrock_capability(unwrapped, BEDROCK_VALIDATION_TEMPLATES)
        .or_else(|| match_bedrock_tool_rejection(unwrapped))
        .or_else(|| match_bedrock_validation_phrase(unwrapped))
}

/// Most digits a `tools.<index>` head may carry in the pydantic tag rejection.
const MAX_TOOL_INDEX_DIGITS: usize = 5;

const PYDANTIC_TOOLS_HEAD: &str = "tools.";
const PYDANTIC_TAG_SEAM: &str = ": Input tag '";
const PYDANTIC_TAG_TAIL: &str = " found using 'type' does not match any of the expected tags: ";

const TOOL_TYPES_SEAM: &str = " does not support tool types: ";
const SUGGESTION_SEAM: &str = ". Did you mean one of ";
const LIST_SEPARATOR: &str = ", ";
const LIST_DELIMITERS: [char; 3] = [',', '\'', '?'];

/// The middle-anchored Bedrock tool-type rejections the single-token
/// templates cannot bracket, because each ends in a variable list of
/// accepted types. Each extractor reads the already-trimmed, already-unwrapped
/// message as-is, parses it whole from head to the end of that list, and
/// fails closed on any deviation;
/// the extracted type keys through [`tool_type_key`].
fn match_bedrock_tool_rejection(unwrapped: &str) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    let token = extract_pydantic_tool_tag(unwrapped)
        .or_else(|| extract_unsupported_tool_type(unwrapped))?;
    rejected_tool_type_capability(token)
}

/// The first-party Messages API arm for a refused tool type: the nested
/// `error.message` carries the same `'<model>' does not support tool types:
/// <type>. Did you mean one of <list>` rejection Bedrock returns, so it runs
/// through the same extractor and keys identically. The first-party surface
/// never wraps the message, so no Converse prefix is removed.
fn match_anthropic_tool_rejection(
    provider_kind: &str,
    err: &Error,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    if provider_kind != routectl_core::provider_kind::config::ANTHROPIC_API {
        return None;
    }
    let message = upstream_error_field(err, "message")?;
    rejected_tool_type_capability(extract_unsupported_tool_type(message.trim())?)
}

/// The first-party Messages API arm for a whole-message rejection pinned
/// against a capture: the nested `error.message`, untrimmed, must equal a row
/// of [`ANTHROPIC_EXACT_PHRASES`] byte for byte. The first-party surface
/// never wraps the message, so no Converse prefix is removed.
fn match_anthropic_exact_phrase(
    provider_kind: &str,
    err: &Error,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    if provider_kind != routectl_core::provider_kind::config::ANTHROPIC_API {
        return None;
    }
    let message = upstream_error_field(err, "message")?;
    let (_, capability) = ANTHROPIC_EXACT_PHRASES
        .iter()
        .find(|(phrase, _)| *phrase == message)?;
    Some((
        (*capability).to_string(),
        SignalTier::SelfIdentifying,
        FailurePhase::F1,
    ))
}

/// A tool type an upstream named as refused, keyed through [`tool_type_key`].
/// The upstream named the wire tool type, so the match is self-identifying
/// [`FailurePhase::F1`] evidence.
fn rejected_tool_type_capability(token: &str) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    let capability = tool_type_key(token)?;
    Some((capability, SignalTier::SelfIdentifying, FailurePhase::F1))
}

/// The tool type in
/// `tools.<index>: Input tag '<type>' found using 'type' does not match any of the expected tags: <list>`,
/// where `<list>` runs to the end of the message as `', '`-separated
/// single-quoted [`is_list_item`] entries. The `tools.<index>` head is what
/// keeps the same pydantic tag rejection on a `messages.*` path (a refused
/// content block, not a tool) from learning; the anchored list is what keeps
/// a message carrying anything after the captured sentence from learning.
fn extract_pydantic_tool_tag(message: &str) -> Option<&str> {
    let (head, rest) = message.split_once(PYDANTIC_TAG_SEAM)?;
    if !is_tools_index_head(head) {
        return None;
    }
    let (token, tail) = rest.split_once('\'')?;
    let tags = tail.strip_prefix(PYDANTIC_TAG_TAIL)?;
    (is_list_item(token) && is_quoted_tag_list(tags)).then_some(token)
}

/// True when `tags` is the whole remainder of a pydantic tag rejection:
/// one or more `'<item>'` entries joined by `", "`, nothing after the last.
fn is_quoted_tag_list(tags: &str) -> bool {
    tags.split(LIST_SEPARATOR).all(|entry| {
        entry
            .strip_prefix('\'')
            .and_then(|quoted| quoted.strip_suffix('\''))
            .is_some_and(is_list_item)
    })
}

/// True when `suggestions` is the whole remainder of a tool-type rejection
/// after [`SUGGESTION_SEAM`]: one or more [`is_list_item`] entries joined by
/// `", "` and closed by the `?` that ends the message.
fn is_suggestion_list(suggestions: &str) -> bool {
    suggestions
        .strip_suffix('?')
        .is_some_and(|list| list.split(LIST_SEPARATOR).all(is_list_item))
}

/// A safe token that carries none of the list grammar's own delimiters, so a
/// list entry can never swallow a separator, a quote or the closing `?`.
fn is_list_item(item: &str) -> bool {
    is_safe_token(item) && !item.contains(LIST_DELIMITERS)
}

/// True for `tools.` followed by 1 to [`MAX_TOOL_INDEX_DIGITS`] ASCII digits.
fn is_tools_index_head(head: &str) -> bool {
    head.strip_prefix(PYDANTIC_TOOLS_HEAD).is_some_and(|index| {
        (1..=MAX_TOOL_INDEX_DIGITS).contains(&index.len())
            && index.bytes().all(|b| b.is_ascii_digit())
    })
}

/// The tool type in
/// `'<model>' does not support tool types: <type>. Did you mean one of <list>?`,
/// where the [`is_suggestion_list`] `<list>?` runs to the end of the message.
/// Exactly one rejected type is accepted: a comma-separated pair names more
/// than one capability, and a message without the suggestion seam, or with
/// anything after the closing `?`, is not the captured shape.
fn extract_unsupported_tool_type(message: &str) -> Option<&str> {
    let (model, rest) = message.strip_prefix('\'')?.split_once('\'')?;
    if !is_safe_token(model) {
        return None;
    }
    let (token, suggestions) = rest
        .strip_prefix(TOOL_TYPES_SEAM)?
        .split_once(SUGGESTION_SEAM)?;
    (is_list_item(token) && is_suggestion_list(suggestions)).then_some(token)
}

/// The exact-phrase leg of the Bedrock arm: the already-unwrapped message
/// must equal a [`BEDROCK_VALIDATION_PHRASES`] row. The upstream named the
/// refused capability, so a match is self-identifying [`FailurePhase::F1`]
/// evidence like the template leg.
fn match_bedrock_validation_phrase(
    unwrapped: &str,
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    let (_, capability) = BEDROCK_VALIDATION_PHRASES
        .iter()
        .find(|(phrase, _)| *phrase == unwrapped)?;
    Some((
        (*capability).to_string(),
        SignalTier::SelfIdentifying,
        FailurePhase::F1,
    ))
}

/// Run the anchored-template pipeline over an already-trimmed, already-unwrapped
/// validation `message`, read as-is: re-trimming here would let whitespace left
/// behind a removed Converse wrapper pass as a clean match. The first template
/// whose anchors bracket the message extracts its single token, and that
/// template's [`TokenKey`] step alone decides the capability. Split from the
/// table consts so tests can drive the engine with fixture shapes. A Bedrock
/// validation rejection names a wire token, so a match is [`FailurePhase::F1`].
fn extract_bedrock_capability(
    message: &str,
    templates: &[BedrockTemplate<'_>],
) -> Option<(FeatureKey, SignalTier, FailurePhase)> {
    let (token, key) = templates.iter().find_map(|template| {
        extract_anchored_token(message, template.prefix, template.suffix)
            .map(|token| (token, template.key))
    })?;
    let capability = match key {
        TokenKey::ToolType => tool_type_key(token),
        TokenKey::Translated(translations) => translated_key(token, translations),
    }?;
    Some((capability, SignalTier::SelfIdentifying, FailurePhase::F1))
}

/// The capability key for a tool type an upstream rejected:
/// [`canonical_tool_key`] of the type, exactly the key
/// `derive_feature_keys` emits for a `tools[]` entry of that type, so the
/// request-membership gate admits it. Open set by design; an unsafe token, or
/// one that is nothing but a date suffix, yields `None`.
/// [`normalize_capability_key`] is deliberately not applied: it splits on `.`.
/// A type with any `.`-separated segment in the envelope-field namespace
/// yields `None`: that namespace is minted only by the field-repair guard, and
/// the registry's Bedrock normalization can reduce a dotted type to the
/// embedded segment.
fn tool_type_key(token: &str) -> Option<FeatureKey> {
    if !is_safe_token(token) || crate::field_capability::token_reaches_field_namespace(token) {
        return None;
    }
    let key = canonical_tool_key(token);
    (!key.is_empty()).then(|| key.to_string())
}

/// The capability key a closed `translations` set assigns to `token` after
/// Bedrock normalization, or `None` for an unsafe or untranslated token.
fn translated_key(token: &str, translations: &[(&str, &str)]) -> Option<FeatureKey> {
    if !is_safe_token(token) {
        return None;
    }
    let normalized = normalize_capability_key(token, BEDROCK_KIND);
    translations
        .iter()
        .find_map(|&(surface, canonical)| (normalized == surface).then(|| canonical.to_string()))
}

/// Extract the single token an anchored template brackets: the whole message
/// must start with `prefix` and end with `suffix`, and the token is exactly
/// what remains between them. A message that does not carry both anchors
/// yields `None` (no fuzzy `contains`).
fn extract_anchored_token<'a>(message: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    message.strip_prefix(prefix)?.strip_suffix(suffix)
}

/// Read a top-level string field from a FLAT AWS error envelope
/// (`{"__type","message"}`) through the body parse an [`Error::Upstream`]
/// carries. Distinct from [`upstream_error_field`], which reads the NESTED
/// `/error/<field>` shape and returns `None` on this flat body. Any
/// non-upstream variant, an over-cap body (it carries no parse), a non-JSON
/// body, a missing field, or a non-string value yields `None`.
fn bedrock_flat_field(err: &Error, field: &str) -> Option<String> {
    err.parsed_body()?
        .value()
        .get(field)?
        .as_str()
        .map(str::to_string)
}

/// The flat Bedrock validation `message`, or `None` when the body is not a
/// flat envelope (e.g. the nested `/error/message` shape).
fn bedrock_validation_message(err: &Error) -> Option<String> {
    bedrock_flat_field(err, "message")
}

/// True when `err` carries a Bedrock `ValidationException`, read from the
/// lifted [`Error::Upstream::upstream_type`] rather than re-parsed from the
/// raw body. The native lane emits the namespaced wire form
/// (`com.amazon.coral.validate#ValidationException`) in the body but lifts the
/// bare `ValidationException` onto `upstream_type`; matching the lifted token
/// is what makes this predicate fire on real production input (a raw-body
/// match on the bare name is dead against the namespaced shape).
///
/// The comparison runs through
/// [`routectl_providers::aws_exception_type_is`], so a discriminator that
/// arrives still namespaced -- an upstream or intermediary that bypassed the
/// provider lift -- matches identically to the bare token instead of being
/// silently missed.
///
/// The learn site uses it to bump a drift counter when the matcher attributed
/// no capability yet the rejection WAS a validation fault -- so wording drift
/// is visible instead of silently reintroducing repeat 400s.
pub fn is_bedrock_validation_exception(err: &Error) -> bool {
    matches!(
        err,
        Error::Upstream {
            upstream_type: Some(t),
            ..
        } if routectl_providers::aws_exception_type_is(t, BEDROCK_VALIDATION_EXCEPTION_TYPE)
    )
}

#[cfg(test)]
mod tests {
    use super::resolve_requested_capability;
    use super::upstream_param;
    use super::{
        ANTHROPIC_EXACT_PHRASES, BEDROCK_TOKEN_TRANSLATIONS, BEDROCK_VALIDATION_EXCEPTION_TYPE,
        BEDROCK_VALIDATION_PHRASES, BEDROCK_VALIDATION_TEMPLATES, BedrockTemplate,
        FORCED_TOOL_CHOICE_REJECTION, TokenKey, bedrock_validation_message,
        extract_bedrock_capability, extract_feature_naming_capability, extract_pydantic_tool_tag,
        extract_unsupported_tool_type, is_bedrock_validation_exception, tool_type_key,
    };
    use crate::capability_strip::{CapabilityAction, action_for};
    use crate::feature_keys::{FORCED_TOOL_CHOICE, derive_feature_keys, tool_choice_force};
    use routectl_core::capability::{COMPUTER_USE, FailurePhase, STRUCTURED_OUTPUT, SignalTier};
    use routectl_core::error::Error;
    use routectl_core::failure_class::{ClassifiedFailure, FailureClass, MatchedBy, classify};
    use routectl_core::{ChatRequest, MAX_ERROR_BODY_BYTES, MAX_SAFE_TOKEN_LEN, ToolDef};

    /// The verbatim Anthropic Messages API 400 body for a prefill
    /// rejection.
    const PREFILL_BODY: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Prefilling assistant messages is not supported for this model."}}"#;

    fn upstream(status: u16, body: &str, ty: Option<&str>, code: Option<&str>) -> Error {
        Error::upstream_full(
            "p",
            status,
            body,
            None,
            ty.map(str::to_string),
            code.map(str::to_string),
        )
    }

    fn cf(class: FailureClass) -> ClassifiedFailure {
        ClassifiedFailure {
            class,
            matched_by: MatchedBy::Status,
        }
    }

    fn anthropic_body(message: &str) -> String {
        serde_json::json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "message": message}
        })
        .to_string()
    }

    // --- Arm 1: self-identifying ---

    /// An openai-compat 400 whose `error.code` lifts to FeatureUnsupported
    /// and whose `error.param` names the offending capability.
    fn openai_unsupported_body(code: &str, param: &str) -> String {
        serde_json::json!({
            "error": {
                "type": "invalid_request_error",
                "code": code,
                "param": param,
                "message": "Unsupported parameter."
            }
        })
        .to_string()
    }

    #[test]
    fn openai_resolves_tool_type_param_via_passthrough() {
        // The classifier lifts the `error.code` token into FeatureUnsupported,
        // but the code token is NOT a capability -- the resolver must return
        // the canonicalized `/error/param` when it names a well-known
        // tool-type capability (a typed built-in an upstream rejects by type),
        // date suffix stripped.
        for (code, param, canonical) in [
            ("unsupported_parameter", "web_search_20250305", "web_search"),
            ("unsupported_value", "computer_use", "computer_use"),
        ] {
            // Arrange
            let body = openai_unsupported_body(code, param);
            let err = upstream(400, &body, Some("invalid_request_error"), Some(code));
            let classified = classify(&err, Some("openai-compat"));

            // Act
            let got = resolve_requested_capability("openai-compat", &err, &classified);

            // Assert
            assert_eq!(
                got,
                Some((
                    canonical.to_string(),
                    SignalTier::SelfIdentifying,
                    FailurePhase::F1
                )),
                "code {code} param {param}"
            );
        }
    }

    #[test]
    fn openai_translates_response_format_to_structured_output() {
        // openai names constrained decoding by its wire param
        // (`response_format`); the request side keys the same capability as
        // `structured_output`. The closed-set translation table maps the two
        // so a learned negative meets the request-derived key.
        let body = openai_unsupported_body("unsupported_parameter", "response_format");
        let err = upstream(
            400,
            &body,
            Some("invalid_request_error"),
            Some("unsupported_parameter"),
        );
        let classified = classify(&err, Some("openai-compat"));

        let got = resolve_requested_capability("openai-compat", &err, &classified);

        assert_eq!(
            got,
            Some((
                "structured_output".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn openai_translates_dated_variant_of_a_translated_param() {
        // A dated variant of a translated wire surface is date-stripped
        // BEFORE the translation lookup, so it still resolves rather than
        // falling through the closed set to no-learn.
        let body = openai_unsupported_body("unsupported_parameter", "response_format_20250305");
        let err = upstream(
            400,
            &body,
            Some("invalid_request_error"),
            Some("unsupported_parameter"),
        );
        let classified = classify(&err, Some("openai-compat"));

        let got = resolve_requested_capability("openai-compat", &err, &classified);

        assert_eq!(
            got,
            Some((
                "structured_output".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn openai_param_outside_the_closed_set_does_not_learn() {
        // A param that is neither a translation-table wire surface nor a
        // well-known tool-type key names a capability the request side cannot
        // look up under the same key -- the closed set yields None (no-learn),
        // so an arbitrary rejected body param never poisons routing.
        for param in ["reasoning", "temperature", "max_tokens", "seed", "stop"] {
            let body = openai_unsupported_body("unsupported_parameter", param);
            let err = upstream(
                400,
                &body,
                Some("invalid_request_error"),
                Some("unsupported_parameter"),
            );
            let classified = classify(&err, Some("openai-compat"));
            let got = resolve_requested_capability("openai-compat", &err, &classified);
            assert_eq!(got, None, "param {param}");
        }
    }

    #[test]
    fn openai_paramless_rejection_does_not_learn() {
        // A `unsupported_parameter` / `unsupported_value` rejection with no
        // `/error/param` names no capability -- the resolver must NOT fall
        // back to the code token (it is not a capability key).
        for code in ["unsupported_parameter", "unsupported_value"] {
            let err = upstream(400, "{}", Some("invalid_request_error"), Some(code));
            let classified = classify(&err, Some("openai-compat"));
            let got = resolve_requested_capability("openai-compat", &err, &classified);
            assert_eq!(got, None, "code {code}");
        }
    }

    #[test]
    fn openai_country_region_rejection_falls_back_to_the_code_token() {
        // A geo/region block carries no `/error/param` yet still names a
        // correct target-level route-away: the closed-set fallback keys on
        // the code token itself.
        let code = "unsupported_country_region_territory";
        let err = upstream(400, "{}", Some("invalid_request_error"), Some(code));
        let classified = classify(&err, Some("openai-compat"));
        let got = resolve_requested_capability("openai-compat", &err, &classified);
        assert_eq!(
            got,
            Some((
                code.to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    /// On openai-responses the two codes that refuse some parameter name no
    /// capability, whatever parameter they come with; the region code does.
    #[test]
    fn an_openai_responses_code_is_a_capability_only_when_it_names_one() {
        let region = "unsupported_country_region_territory";
        for (code, named) in [
            ("unsupported_parameter", None),
            ("unsupported_value", None),
            (region, Some(region.to_string())),
        ] {
            for body in ["{}", r#"{"error":{"param":"tools"}}"#] {
                let err = upstream(400, body, Some("invalid_request_error"), Some(code));
                let classified = classify(&err, Some(super::OPENAI_RESPONSES_KIND));

                let got =
                    resolve_requested_capability(super::OPENAI_RESPONSES_KIND, &err, &classified);

                assert_eq!(got.map(|(key, _, _)| key), named, "{code} {body}");
            }
        }
    }

    #[test]
    fn feature_unsupported_capability_is_normalized_for_bedrock() {
        // Non-openai providers carry a field path in the class token; the
        // resolver normalizes it directly (a Bedrock request-bag field path
        // reduces to the bag field). No `/error/param` read for this family.
        let class = FailureClass::FeatureUnsupported {
            capability: "additionalModelRequestFields.anthropic_beta".to_string(),
        };

        // Act
        let got =
            resolve_requested_capability("bedrock", &upstream(400, "{}", None, None), &cf(class));

        // Assert
        assert_eq!(
            got,
            Some((
                "anthropic_beta".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn feature_unsupported_takes_precedence_and_ignores_body() {
        // A FeatureUnsupported class on a non-openai provider wins arm 1
        // regardless of body: the inferred body-parse never runs.
        let class = FailureClass::FeatureUnsupported {
            capability: "web_search".to_string(),
        };

        // Act -- body matches the inferred table, but arm 1 short-circuits.
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, PREFILL_BODY, None, None),
            &cf(class),
        );

        // Assert
        assert_eq!(
            got,
            Some((
                "web_search".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    // --- Arm 2: openai-responses inferred replay rejection ---

    /// An OpenAI Responses 400 body a content-prefix-validating lane
    /// returns for a foreign replay artifact. The message's parenthesized
    /// tail is the VARIABLE part the row deliberately does not pin.
    const REPLAY_REJECTION_BODY: &str = r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#;

    fn replay_rejection() -> Error {
        upstream(
            400,
            REPLAY_REJECTION_BODY,
            Some("invalid_request_error"),
            Some("validation_error"),
        )
    }

    #[test]
    fn openai_responses_replay_rejection_maps_to_reasoning_replay() {
        // A lane whose replay validator rejects a foreign artifact names
        // the REPLAY capability, not the ability to reason.
        let err = replay_rejection();
        let classified = classify(&err, Some("openai-responses"));

        // Sanity: neither token is in a lift set, so the rejection arrives
        // as a plain BadRequest -- which is what routes it to this arm.
        assert_eq!(classified.class, FailureClass::BadRequest);

        // Act
        let got = resolve_requested_capability("openai-responses", &err, &classified);

        // Assert -- resolves to the replay key, never to `thinking`.
        assert_eq!(
            got,
            Some((
                "reasoning_replay".to_string(),
                SignalTier::Inferred,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn openai_responses_inferred_phrase_is_scoped_to_its_provider_kind() {
        // The same body from another provider must not resolve: the
        // inferred tables are keyed by provider kind.
        let err = replay_rejection();
        let classified = classify(&err, Some("anthropic-api"));

        // Act / Assert
        assert_eq!(
            resolve_requested_capability("anthropic-api", &err, &classified),
            None
        );
    }

    #[test]
    fn openai_responses_row_matches_any_accepted_prefix_tail() {
        // The row is anchored, not whole-phrase: the parenthesized tail
        // enumerating accepted content prefixes is upstream wording that
        // may drift, and pinning it would leave the row dead. Every
        // rendering carrying the anchor must resolve.
        for message in [
            "encrypted content missing recognized prefix",
            "encrypted content missing recognized prefix (expected `rsn_` or `smry_`)",
            "encrypted content missing recognized prefix (expected rsn_ or smry_)",
            "Encrypted content missing recognized prefix.",
        ] {
            let err = upstream(
                400,
                &anthropic_body(message),
                Some("invalid_request_error"),
                None,
            );
            let classified = classify(&err, Some("openai-responses"));
            assert_eq!(
                resolve_requested_capability("openai-responses", &err, &classified),
                Some((
                    "reasoning_replay".to_string(),
                    SignalTier::Inferred,
                    FailurePhase::F1
                )),
                "message {message}"
            );
        }
    }

    #[test]
    fn openai_responses_near_miss_phrase_does_not_match() {
        // Anchored at the HEAD: an embedded, truncated, or reworded
        // message fails closed rather than learning off a partial match.
        for message in [
            "400: encrypted content missing recognized prefix (expected `rsn_` or `smry_`).",
            "encrypted content missing prefix (expected `rsn_` or `smry_`)",
            "encrypted content missing recognize",
            "",
        ] {
            let err = upstream(
                400,
                &anthropic_body(message),
                Some("invalid_request_error"),
                None,
            );
            let classified = classify(&err, Some("openai-responses"));
            assert_eq!(
                resolve_requested_capability("openai-responses", &err, &classified),
                None,
                "message {message}"
            );
        }
    }

    #[test]
    fn anthropic_row_stays_whole_phrase_under_the_anchored_matcher() {
        // Only the replay row opts into prefix anchoring; a non-anchored
        // row must still reject a message that merely STARTS with it.
        let err = upstream(
            400,
            &anthropic_body(
                "Prefilling assistant messages is not supported for this model. Retry.",
            ),
            Some("invalid_request_error"),
            None,
        );
        let classified = classify(&err, Some("anthropic-api"));

        // Act / Assert
        assert_eq!(
            resolve_requested_capability("anthropic-api", &err, &classified),
            None
        );
    }

    #[test]
    fn a_generic_openai_responses_bad_request_is_not_a_replay_rejection() {
        // An ordinary 400 on this provider must not resolve to the replay
        // key -- the row is one anchored phrase, not a family of 400s.
        let err = upstream(
            400,
            &anthropic_body("Invalid value for 'temperature'."),
            Some("invalid_request_error"),
            None,
        );
        let classified = classify(&err, Some("openai-responses"));

        // Act / Assert
        assert_eq!(
            resolve_requested_capability("openai-responses", &err, &classified),
            None
        );
    }

    // --- Arm 2: Anthropic inferred whole-phrase ---

    #[test]
    fn anthropic_prefill_phrase_maps_to_prefill_inferred() {
        // Source: Anthropic Messages API errors doc, "Prefill not
        // supported" (platform.claude.com/docs/en/api/errors). The 400 body
        // carries the phrase in free-text error.message.
        let err = upstream(400, PREFILL_BODY, Some("invalid_request_error"), None);
        let classified = classify(&err, Some("anthropic-api"));

        // Sanity: a generic invalid_request_error stays BadRequest.
        assert_eq!(classified.class, FailureClass::BadRequest);

        // Act
        let got = resolve_requested_capability("anthropic-api", &err, &classified);

        // Assert
        assert_eq!(
            got,
            Some((
                "prefill".to_string(),
                SignalTier::Inferred,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn anthropic_prefill_phrase_match_is_case_insensitive() {
        // Arrange
        let body = anthropic_body("PREFILLING ASSISTANT MESSAGES IS NOT SUPPORTED FOR THIS MODEL.");

        // Act
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, &body, None, None),
            &cf(FailureClass::BadRequest),
        );

        // Assert
        assert_eq!(
            got,
            Some((
                "prefill".to_string(),
                SignalTier::Inferred,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn anthropic_prefill_phrase_matches_ignoring_surrounding_whitespace() {
        // Arrange
        let body =
            anthropic_body("  Prefilling assistant messages is not supported for this model.  ");

        // Act
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, &body, None, None),
            &cf(FailureClass::BadRequest),
        );

        // Assert
        assert_eq!(
            got,
            Some((
                "prefill".to_string(),
                SignalTier::Inferred,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn near_miss_anthropic_phrase_does_not_match() {
        // A truncated variant is not the verified whole phrase -- no fuzzy
        // contains, so it must not learn.
        let body = anthropic_body("Prefilling assistant messages is not supported.");

        // Act
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, &body, None, None),
            &cf(FailureClass::BadRequest),
        );

        // Assert
        assert_eq!(got, None);
    }

    #[test]
    fn phrase_embedded_in_larger_message_does_not_match() {
        // Whole-phrase means the message IS the phrase; a phrase buried in
        // a larger message is a different, unverified shape -> no match.
        let body = anthropic_body(
            "Error: Prefilling assistant messages is not supported for this model. Please adjust.",
        );

        // Act
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, &body, None, None),
            &cf(FailureClass::BadRequest),
        );

        // Assert
        assert_eq!(got, None);
    }

    // --- Arm 2: malformed / missing bodies ---

    #[test]
    fn garbage_body_yields_none() {
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, "not json at all {{{", None, None),
            &cf(FailureClass::BadRequest),
        );
        assert_eq!(got, None);
    }

    #[test]
    fn empty_body_yields_none() {
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, "", None, None),
            &cf(FailureClass::BadRequest),
        );
        assert_eq!(got, None);
    }

    #[test]
    fn body_without_error_message_field_yields_none() {
        for body in [
            r#"{"foo":"bar"}"#,
            r#"{"error":{"type":"invalid_request_error"}}"#,
            r#"{"error":"just a string, not an object"}"#,
        ] {
            let got = resolve_requested_capability(
                "anthropic-api",
                &upstream(400, body, None, None),
                &cf(FailureClass::BadRequest),
            );
            assert_eq!(got, None, "body {body}");
        }
    }

    #[test]
    fn non_string_error_message_yields_none() {
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, r#"{"error":{"message":42}}"#, None, None),
            &cf(FailureClass::BadRequest),
        );
        assert_eq!(got, None);
    }

    #[test]
    fn oversized_body_yields_none() {
        // A body over the parse ceiling is never JSON-parsed, so even a body
        // that would otherwise match the inferred phrase yields None: a
        // malicious upstream cannot force a large-JSON parse on this path.
        let phrase = "Prefilling assistant messages is not supported for this model.";
        let padding = "x".repeat(64 * 1024 + 1);
        let body = anthropic_body(&format!("{padding}{phrase}"));
        assert!(body.len() > 64 * 1024, "sanity: body exceeds the cap");

        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, &body, None, None),
            &cf(FailureClass::BadRequest),
        );
        assert_eq!(got, None);
    }

    // --- Provider + class gating ---

    #[test]
    fn matching_phrase_on_non_anthropic_kind_yields_none() {
        // The inferred table is keyed by provider_kind; of these kinds only
        // anthropic-api has one.
        for kind in ["openai-compat", "bedrock", "gemini", "future-vendor"] {
            let got = resolve_requested_capability(
                kind,
                &upstream(400, PREFILL_BODY, None, None),
                &cf(FailureClass::BadRequest),
            );
            assert_eq!(got, None, "kind {kind}");
        }
    }

    #[test]
    fn matching_phrase_but_wrong_class_yields_none() {
        // Arm 2 only fires on BadRequest; any other class never body-parses.
        for class in [
            FailureClass::RateLimited,
            FailureClass::Auth,
            FailureClass::ContentPolicy,
            FailureClass::ContextWindow,
            FailureClass::ServerError,
            FailureClass::NetworkError,
            FailureClass::Overloaded,
            FailureClass::Timeout,
            FailureClass::RefusedReply,
            FailureClass::Unknown,
        ] {
            let got = resolve_requested_capability(
                "anthropic-api",
                &upstream(400, PREFILL_BODY, None, None),
                &cf(class.clone()),
            );
            assert_eq!(got, None, "class {class:?}");
        }
    }

    #[test]
    fn non_upstream_error_with_bad_request_class_yields_none() {
        // Only Error::Upstream carries a body to parse.
        let got = resolve_requested_capability(
            "anthropic-api",
            &Error::Streaming("connection reset".into()),
            &cf(FailureClass::BadRequest),
        );
        assert_eq!(got, None);
    }

    // --- upstream_param log-boundary sanitization ---

    #[test]
    fn upstream_param_emits_a_token_shaped_value() {
        let err = upstream(
            400,
            &openai_unsupported_body("unsupported_parameter", "web_search"),
            None,
            None,
        );
        assert_eq!(upstream_param(&err).as_deref(), Some("web_search"));
    }

    #[test]
    fn upstream_param_drops_oversized_value() {
        let param = "a".repeat(65);
        let err = upstream(
            400,
            &openai_unsupported_body("unsupported_parameter", &param),
            None,
            None,
        );
        assert_eq!(upstream_param(&err), None);
    }

    #[test]
    fn upstream_param_drops_control_and_whitespace_values() {
        for param in ["web search", "web_search\n", "\tinject", "line\r\nbreak"] {
            let err = upstream(
                400,
                &openai_unsupported_body("unsupported_parameter", param),
                None,
                None,
            );
            assert_eq!(
                upstream_param(&err),
                None,
                "param {param:?} must be dropped"
            );
        }
    }

    /// Prefix `body` with a UTF-8 BOM. The carried parse strips it under the
    /// shared body rules while `serde_json::from_str` on the raw text rejects
    /// it, so a reader that answers on this body read the carried parse rather
    /// than the body string.
    fn bom_prefixed(body: &str) -> String {
        format!("\u{feff}{body}")
    }

    #[test]
    fn upstream_error_fields_come_from_the_carried_parse() {
        let body = bom_prefixed(&openai_unsupported_body(
            "unsupported_parameter",
            "web_search",
        ));
        let err = upstream(400, &body, None, None);
        assert!(serde_json::from_str::<serde_json::Value>(&body).is_err());

        assert_eq!(upstream_param(&err).as_deref(), Some("web_search"));
    }

    #[test]
    fn bedrock_flat_field_comes_from_the_carried_parse() {
        let body = bom_prefixed(&flat_validation_body("flat message"));
        let err = upstream(400, &body, None, None);
        assert!(serde_json::from_str::<serde_json::Value>(&body).is_err());

        assert_eq!(
            bedrock_validation_message(&err).as_deref(),
            Some("flat message")
        );
    }

    // --- Bedrock validation arm: flat reader + anchored-template engine ---

    /// Real captured bedrock-runtime InvokeModel 400 `ValidationException`
    /// envelopes: byte-exact bodies + the header-lifted discriminator. The
    /// production template + translation tables are grounded in these; the
    /// fixture drives them (and their near-miss variants) end-to-end.
    const BEDROCK_CAPTURE_FIXTURE: &str =
        include_str!("../tests/fixtures/bedrock_validation_capture.json");

    fn capture_fixture() -> serde_json::Value {
        serde_json::from_str(BEDROCK_CAPTURE_FIXTURE).expect("valid capture fixture json")
    }

    fn fixture_pairs<'a>(
        fixture: &'a serde_json::Value,
        array: &str,
        a: &str,
        b: &str,
    ) -> Vec<(&'a str, &'a str)> {
        fixture[array]
            .as_array()
            .expect("fixture array")
            .iter()
            .map(|row| {
                (
                    row[a].as_str().expect("fixture field a"),
                    row[b].as_str().expect("fixture field b"),
                )
            })
            .collect()
    }

    /// A flat AWS Bedrock `ValidationException` envelope carrying `message`.
    fn flat_validation_body(message: &str) -> String {
        serde_json::json!({ "__type": "ValidationException", "message": message }).to_string()
    }

    /// The lifted, namespace-stripped discriminator a native-lane
    /// `ValidationException` lands on `Error::Upstream.upstream_type`.
    fn lifted_type(fx: &serde_json::Value) -> String {
        fx["lifted_type"]
            .as_str()
            .expect("fixture lifted_type")
            .to_string()
    }

    /// Each captured canary, driven through the full resolver with a VALID
    /// lifted discriminator, resolves to its expected outcome: the
    /// advisor-tool rejection, bare or inside one Converse wrapper, to the
    /// `advisor` capability at SelfIdentifying; the middle-anchored pydantic
    /// and AWS tool-type rejections to `web_search` / `computer_use`;
    /// the two must-not-learn controls (unknown beta flag, bad model id --
    /// same flat shape, same valid header) and the untranslated field-name
    /// rejections (bare or Converse-wrapped) and the tool-change and toolset
    /// rejections all to `None` (no-learn).
    #[test]
    fn bedrock_capture_canaries_resolve_to_expected_capability() {
        let fx = capture_fixture();
        let ty = lifted_type(&fx);
        let canaries = fx["canaries"].as_object().expect("canaries object");
        for (name, canary) in canaries {
            let body = canary["body"].as_str().expect("canary body");
            let err = upstream(400, body, Some(&ty), None);
            let got = resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest));
            match canary["expect_capability"].as_str() {
                Some(expected) => assert_eq!(
                    got,
                    Some((
                        expected.to_string(),
                        SignalTier::SelfIdentifying,
                        FailurePhase::F1
                    )),
                    "canary {name} must learn {expected}"
                ),
                None => assert_eq!(got, None, "canary {name} must not learn"),
            }
        }
    }

    /// The learnable advisor rejection carrying NO discriminator (absent or
    /// a wrong `upstream_type`) yields `None`: the arm gates on the lifted
    /// `ValidationException` before the message is ever read, so a stripped
    /// header cannot silently false-learn on the shared flat shape.
    #[test]
    fn bedrock_arm_requires_lifted_discriminator() {
        let fx = capture_fixture();
        let body = fx["canaries"]["advisor-tool"]["body"]
            .as_str()
            .expect("advisor body");
        for wrong_type in [None, Some("ThrottlingException")] {
            let err = upstream(400, body, wrong_type, None);
            assert_eq!(
                resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
                None,
                "no lifted ValidationException -> no learn (type {wrong_type:?})"
            );
        }
    }

    /// Near-miss / drifted variants of each real template fail closed: a
    /// changed verb, a trailing sentence, a missing seam, a doubled Converse
    /// wrapper, and a whitespace-bearing (unsafe) extracted token all yield
    /// `None`.
    #[test]
    fn bedrock_near_miss_variants_yield_none() {
        let fx = capture_fixture();
        let ty = lifted_type(&fx);
        let near = fx["near_miss_messages"]
            .as_object()
            .expect("near_miss_messages object");
        for (name, message) in near {
            let body = flat_validation_body(message.as_str().expect("near-miss message"));
            let err = upstream(400, &body, Some(&ty), None);
            assert_eq!(
                resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
                None,
                "near-miss {name} must not learn"
            );
        }
    }

    /// The fixture's `translations` rows as `(token, capability)` pairs.
    fn fixture_translations(fx: &serde_json::Value) -> Vec<(&str, &str)> {
        fixture_pairs(fx, "translations", "token", "capability")
    }

    /// The fixture's `templates` rows as engine templates, each keyed by the
    /// step its `key` field names; a `translated` row reads `translations`.
    fn fixture_templates<'a>(
        fx: &'a serde_json::Value,
        translations: &'a [(&'a str, &'a str)],
    ) -> Vec<BedrockTemplate<'a>> {
        fx["templates"]
            .as_array()
            .expect("fixture templates")
            .iter()
            .map(|row| BedrockTemplate {
                prefix: row["prefix"].as_str().expect("template prefix"),
                suffix: row["suffix"].as_str().expect("template suffix"),
                key: match row["key"].as_str().expect("template key") {
                    "tool_type" => TokenKey::ToolType,
                    "translated" => TokenKey::Translated(translations),
                    other => panic!("unknown template key step {other}"),
                },
            })
            .collect()
    }

    /// A template's key step, comparable across fixture and production.
    fn template_shape<'a>(template: &BedrockTemplate<'a>) -> (&'a str, &'a str, String) {
        let step = match template.key {
            TokenKey::ToolType => "tool_type".to_string(),
            TokenKey::Translated(rows) => format!("translated{rows:?}"),
        };
        (template.prefix, template.suffix, step)
    }

    #[test]
    fn bedrock_fixture_tables_mirror_production() {
        let fx = capture_fixture();
        let translations = fixture_translations(&fx);
        let fixture: Vec<_> = fixture_templates(&fx, &translations)
            .iter()
            .map(template_shape)
            .collect();
        let production: Vec<_> = BEDROCK_VALIDATION_TEMPLATES
            .iter()
            .map(template_shape)
            .collect();

        assert_eq!(fixture, production);
        assert_eq!(translations, BEDROCK_TOKEN_TRANSLATIONS);
    }

    /// The fixture tables, driven directly: the tool-type template keys the
    /// advisor token at SelfIdentifying; the field-name token extracts
    /// through the same engine but has no closed-set row, so it stays dormant.
    #[test]
    fn bedrock_engine_translates_advisor_and_leaves_field_dormant() {
        let fx = capture_fixture();
        let translations = fixture_translations(&fx);
        let templates = fixture_templates(&fx, &translations);

        let advisor = "tool type 'advisor' is not supported for this model";
        assert_eq!(
            extract_bedrock_capability(advisor, &templates),
            Some((
                "advisor".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );

        let field = "routectl_envelope_probe_field: Extra inputs are not permitted";
        assert_eq!(
            extract_bedrock_capability(field, &templates),
            None,
            "an extracted field name with no closed-set row stays dormant"
        );
    }

    #[test]
    fn bedrock_engine_fails_closed_on_oversized_token() {
        // A structurally-anchored match whose extracted token exceeds the
        // token-shape length cap fails closed rather than surfacing a blob.
        let fx = capture_fixture();
        let translations = fixture_translations(&fx);
        let templates = fixture_templates(&fx, &translations);
        for template in &templates {
            let oversized = format!(
                "{}{}{}",
                template.prefix,
                "a".repeat(MAX_SAFE_TOKEN_LEN + 1),
                template.suffix
            );

            assert_eq!(
                extract_bedrock_capability(&oversized, &templates),
                None,
                "template {:?}",
                template.prefix
            );
        }
    }

    #[test]
    fn tool_type_step_keys_a_type_as_the_request_side_does() {
        for (token, expected) in [
            ("web_search_20250305", "web_search"),
            ("computer_20250124", "computer_use"),
            ("computer_toolset_20260801", "computer_toolset"),
            ("advisor", "advisor"),
            ("future_tool_20991231", "future_tool"),
        ] {
            assert_eq!(
                tool_type_key(token).as_deref(),
                Some(expected),
                "tool type {token}"
            );
        }
    }

    #[test]
    fn tool_type_step_matches_derive_feature_keys_for_the_same_type() {
        for token in [
            "web_search_20250305",
            "computer_20250124",
            "computer_toolset_20260801",
            "advisor",
        ] {
            let derived = derive_feature_keys(
                &[ToolDef::Other(serde_json::json!({ "type": token }))],
                None,
                None,
            );

            assert_eq!(
                tool_type_key(token).into_iter().collect::<Vec<_>>(),
                derived
            );
        }
    }

    #[test]
    fn tool_type_step_fails_closed_on_unusable_tokens() {
        for token in ["", "two words", "_20250305"] {
            assert_eq!(tool_type_key(token), None, "token {token:?}");
        }
    }

    /// Mutation checks: drop the namespace refusal in `tool_type_key` -> red;
    /// reduce it to a whole-token test -> red on the dotted rows, which
    /// Bedrock normalization would store as the embedded field key.
    #[test]
    fn tool_type_step_refuses_a_type_in_the_field_namespace() {
        let key = crate::field_capability::field_capability_key("thinking.enabled.display")
            .expect("a qualified path");
        let segment = crate::field_capability::field_capability_key("thinking").expect("a path");
        for tool_type in [
            key.clone(),
            format!(".{segment}.enabled"),
            format!("toolConfig.{segment}"),
            format!("additionalModelRequestFields.{segment}"),
        ] {
            let body = flat_validation_body(&format!(
                "tools.0: Input tag '{tool_type}' found using 'type' does not match any of \
                 the expected tags: 'bash_20250124', 'custom'"
            ));
            let err = upstream(400, &body, Some("ValidationException"), None);

            assert_eq!(tool_type_key(&tool_type), None, "{tool_type}");
            assert_eq!(
                resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
                None,
                "{tool_type}: the echoed field-namespace tool type resolves to no capability"
            );
        }
    }

    #[test]
    fn unseen_tool_type_rejection_learns_with_no_table_edit() {
        let body = flat_validation_body(
            "tool type 'future_tool_20991231' is not supported for this model",
        );
        let err = upstream(400, &body, Some("ValidationException"), None);

        assert_eq!(
            resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
            Some((
                "future_tool".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn bedrock_field_leg_stays_closed() {
        for message in [
            "routectl_envelope_probe_field: Extra inputs are not permitted",
            "output_config.effort: Extra inputs are not permitted",
        ] {
            let body = flat_validation_body(message);
            let err = upstream(400, &body, Some("ValidationException"), None);

            assert_eq!(
                resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
                None,
                "{message}"
            );
        }
    }

    #[test]
    fn keys_the_open_tool_leg_can_learn_route_away() {
        for key in [
            "web_search",
            COMPUTER_USE,
            STRUCTURED_OUTPUT,
            "unseen_tool_key",
        ] {
            assert_eq!(action_for(key), CapabilityAction::RouteAway, "key {key}");
        }
    }

    /// A canonical request whose membership vocabulary carries `key`, or
    /// `None` when no builder is named for it.
    fn canonical_request_for(key: &str) -> Option<ChatRequest> {
        let request = match key {
            "advisor" => ChatRequest {
                tools: Some(vec![ToolDef::Other(
                    serde_json::json!({"type": "advisor", "name": "advisor"}),
                )]),
                ..ChatRequest::default()
            },
            FORCED_TOOL_CHOICE => ChatRequest {
                tool_choice: Some(serde_json::json!({"type": "any"})),
                ..ChatRequest::default()
            },
            STRUCTURED_OUTPUT => ChatRequest {
                provider_extras: Some(serde_json::json!({
                    "output_config": {"format": {"type": "json_schema", "schema": {}}}
                })),
                ..ChatRequest::default()
            },
            _ => return None,
        };
        Some(request)
    }

    /// The request-membership vocabulary a learned key must belong to.
    fn membership_vocabulary(req: &ChatRequest) -> Vec<String> {
        derive_feature_keys(
            req.tools.as_deref().unwrap_or(&[]),
            req.provider_extras.as_ref(),
            req.response_format.as_ref(),
        )
        .into_iter()
        .chain(tool_choice_force(req.tool_choice.as_ref()).map(|_| FORCED_TOOL_CHOICE.to_string()))
        .collect()
    }

    #[test]
    fn every_closed_bedrock_row_target_is_request_producible() {
        let rows = BEDROCK_TOKEN_TRANSLATIONS
            .iter()
            .map(|row| ("translation", row))
            .chain(BEDROCK_VALIDATION_PHRASES.iter().map(|row| ("phrase", row)));
        for (table, (surface, target)) in rows {
            let request = canonical_request_for(target).unwrap_or_else(|| {
                panic!("{table} row {surface:?}: no request builder for {target}")
            });

            assert!(
                membership_vocabulary(&request)
                    .iter()
                    .any(|key| key == target),
                "{table} row {surface:?}: builder does not produce {target}"
            );
        }
    }

    #[test]
    fn bedrock_flat_reader_reads_message_and_predicate_uses_lifted_type() {
        // The flat reader pulls `message` from the body; the
        // validation-exception predicate reads the lifted, namespace-stripped
        // `upstream_type` (what the native lane lands from the namespaced wire
        // form), not the raw body.
        let body = flat_validation_body("some rejection");
        let err = upstream(400, &body, Some(BEDROCK_VALIDATION_EXCEPTION_TYPE), None);
        assert_eq!(
            bedrock_validation_message(&err).as_deref(),
            Some("some rejection")
        );
        assert!(is_bedrock_validation_exception(&err));
    }

    #[test]
    fn bedrock_validation_predicate_matches_namespaced_upstream_type_identically() {
        // A discriminator that reaches `upstream_type` STILL NAMESPACED (an
        // intermediary or a future lane that bypassed the provider lift) must
        // gate exactly as the bare token does -- the namespaced form is never
        // silently missed.
        let fx = capture_fixture();
        let body = fx["canaries"]["advisor-tool"]["body"]
            .as_str()
            .expect("advisor body")
            .to_string();
        let bare = upstream(400, &body, Some(BEDROCK_VALIDATION_EXCEPTION_TYPE), None);
        // The bare form is the learnable case, so the parity assertions below
        // compare a real attribution, not two `None`s.
        assert!(
            resolve_requested_capability("bedrock", &bare, &cf(FailureClass::BadRequest)).is_some()
        );
        for namespaced_type in [
            "com.amazon.coral.validate#ValidationException",
            "com.amazon.coral.service#ValidationException",
        ] {
            let namespaced = upstream(400, &body, Some(namespaced_type), None);
            assert_eq!(
                is_bedrock_validation_exception(&namespaced),
                is_bedrock_validation_exception(&bare),
                "namespaced `{namespaced_type}` must gate as the bare token does"
            );
            assert_eq!(
                resolve_requested_capability("bedrock", &namespaced, &cf(FailureClass::BadRequest)),
                resolve_requested_capability("bedrock", &bare, &cf(FailureClass::BadRequest)),
                "namespaced `{namespaced_type}` must resolve as the bare token does"
            );
        }
        // A DIFFERENT namespaced exception still fails the gate: the
        // reduction is not a substring match.
        assert!(!is_bedrock_validation_exception(&upstream(
            400,
            &body,
            Some("com.amazon.coral.service#ThrottlingException"),
            None
        )));
    }

    #[test]
    fn bedrock_validation_predicate_matches_lifted_token_not_raw_body() {
        // The namespaced wire form in the body is NOT matched by the
        // predicate: only the lifted, stripped `upstream_type` fires it. This
        // is the drift fix -- a raw-body match on the bare name was dead on
        // real namespaced production input.
        let namespaced =
            r#"{"__type":"com.amazon.coral.validate#ValidationException","message":"x"}"#;
        assert!(
            !is_bedrock_validation_exception(&upstream(400, namespaced, None, None)),
            "no lifted type -> predicate stays false even though the body names it"
        );
        assert!(
            is_bedrock_validation_exception(&upstream(
                400,
                namespaced,
                Some("ValidationException"),
                None
            )),
            "the native-lane lift of the stripped token fires the predicate"
        );
    }

    #[test]
    fn bedrock_flat_reader_returns_none_on_nested_envelope() {
        // The nested `/error/message` shape (anthropic/openai) is NOT the
        // flat AWS envelope: the top-level reader finds no `message` /
        // `__type`, and the full resolver's bedrock arm yields None.
        let body = r#"{"error":{"type":"invalid_request_error","message":"nested"}}"#;
        let err = upstream(400, body, None, None);
        assert_eq!(bedrock_validation_message(&err), None);
        assert!(!is_bedrock_validation_exception(&err));
        assert_eq!(
            resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
            None
        );
    }

    #[test]
    fn bedrock_over_cap_body_is_not_parsed() {
        // A flat envelope over the parse ceiling is never JSON-parsed by the
        // message reader.
        let padding = "x".repeat(MAX_ERROR_BODY_BYTES + 1);
        let body = flat_validation_body(&padding);
        assert!(
            body.len() > MAX_ERROR_BODY_BYTES,
            "sanity: body exceeds cap"
        );
        let err = upstream(400, &body, None, None);
        assert_eq!(bedrock_validation_message(&err), None);
    }

    #[test]
    fn bedrock_flat_reader_reads_message_over_log_excerpt() {
        // A validation message longer than the log excerpt cap but within the
        // matcher ceiling is read intact: the flat reader is bounded by
        // MAX_ERROR_BODY_BYTES, not the shorter log excerpt the producer once
        // capped the body at, so a verbose real envelope still reaches the
        // matcher.
        let long_message = "reject_".repeat(200);
        assert!(
            long_message.len() > routectl_core::MAX_LOG_BODY_EXCERPT,
            "sanity: message exceeds the log excerpt cap"
        );
        let body = flat_validation_body(&long_message);
        assert!(
            body.len() <= MAX_ERROR_BODY_BYTES,
            "sanity: body is within the parse ceiling"
        );
        let err = upstream(400, &body, Some(BEDROCK_VALIDATION_EXCEPTION_TYPE), None);
        assert_eq!(
            bedrock_validation_message(&err).as_deref(),
            Some(long_message.as_str())
        );
    }

    #[test]
    fn bedrock_non_upstream_error_yields_none() {
        // Only Error::Upstream carries a body to parse.
        let err = Error::Streaming("connection reset".into());
        assert_eq!(bedrock_validation_message(&err), None);
        assert!(!is_bedrock_validation_exception(&err));
        assert_eq!(
            resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
            None
        );
    }

    #[test]
    fn flat_validation_on_non_bedrock_kind_yields_none() {
        // The flat-envelope + anchored-template path is bedrock-only; a flat
        // ValidationException on another kind takes that kind's arm (the
        // inferred whole-phrase table, which has no such phrase) -> None.
        let body =
            flat_validation_body("The parameter response_schema is not supported for this model.");
        for kind in ["openai-compat", "anthropic-api", "gemini"] {
            assert_eq!(
                resolve_requested_capability(
                    kind,
                    &upstream(400, &body, None, None),
                    &cf(FailureClass::BadRequest),
                ),
                None,
                "kind {kind}"
            );
        }
    }

    // --- First-party refused tool type: the Bedrock extractor, nested body ---

    /// The captured first-party Messages API 400 for a `computer_20250124`
    /// tool sent to a model that does not offer it.
    const ANTHROPIC_TOOL_TYPE_FIXTURE: &str = include_str!(
        "../tests/fixtures/rejections/anthropic-api/tool-type-computer-unsupported-messages.json"
    );

    /// `(body, lifted_type)` of the committed first-party tool-type rejection.
    fn anthropic_tool_type_rejection() -> (String, String) {
        let fx: serde_json::Value =
            serde_json::from_str(ANTHROPIC_TOOL_TYPE_FIXTURE).expect("valid tool-type fixture");
        (
            fx["body"].as_str().expect("fixture body").to_string(),
            fx["lifted_type"]
                .as_str()
                .expect("fixture lifted_type")
                .to_string(),
        )
    }

    #[test]
    fn anthropic_tool_type_rejection_resolves_to_computer_use() {
        // Arrange: the captured body, classified for real.
        let (body, ty) = anthropic_tool_type_rejection();
        let err = upstream(400, &body, Some(&ty), None);
        let classified = classify(&err, Some("anthropic-api"));
        assert_eq!(classified.class, FailureClass::BadRequest);

        // Act
        let got = resolve_requested_capability("anthropic-api", &err, &classified);

        // Assert
        assert_eq!(
            got,
            Some((
                COMPUTER_USE.to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn anthropic_tool_type_rejection_is_scoped_to_its_provider_kind() {
        let (body, ty) = anthropic_tool_type_rejection();
        let err = upstream(400, &body, Some(&ty), None);
        for kind in ["openai-compat", "openai-responses", "bedrock", "gemini"] {
            assert_eq!(
                resolve_requested_capability(kind, &err, &cf(FailureClass::BadRequest)),
                None,
                "kind {kind}"
            );
        }
    }

    /// Every tool-type sentence the extractor must refuse, carried in the
    /// first-party nested body: two rejected types, no suggestion list, a
    /// model id that is not token-shaped, the Converse wrapper the first-party
    /// surface never sends, a sentence ahead of the model id, a sentence about
    /// something other than tool types, and the pydantic tag rejection this
    /// surface has no capture for.
    #[test]
    fn anthropic_tool_type_near_misses_do_not_resolve() {
        let fx = capture_fixture();
        let near = &fx["near_miss_messages"];
        let message = |key: &str| {
            near[key]
                .as_str()
                .unwrap_or_else(|| panic!("near-miss {key}"))
                .to_string()
        };
        let (body, _) = anthropic_tool_type_rejection();
        let captured: serde_json::Value = serde_json::from_str(&body).expect("fixture body json");
        let captured = captured["error"]["message"]
            .as_str()
            .expect("captured message");
        let cases = [
            ("two_tokens", message("aws_two_tokens")),
            ("no_suggestion", message("aws_no_suggestion")),
            ("model_with_space", message("aws_model_with_space")),
            (
                "converse_wrapper",
                format!("The model returned the following errors: {captured}"),
            ),
            ("leading_sentence", format!("Invalid request. {captured}")),
            (
                "other_noun",
                captured.replacen(" tool types: ", " thinking types: ", 1),
            ),
            (
                "pydantic_tag",
                "tools.0: Input tag 'computer_20250124' found using 'type' does not match \
                 any of the expected tags: 'custom'"
                    .to_string(),
            ),
        ];
        for (name, message) in &cases {
            let got = resolve_requested_capability(
                "anthropic-api",
                &upstream(400, &anthropic_body(message), None, None),
                &cf(FailureClass::BadRequest),
            );
            assert_eq!(got, None, "near-miss {name} must not learn");
        }
        let control = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, &anthropic_body(captured), None, None),
            &cf(FailureClass::BadRequest),
        );
        assert!(
            control.is_some(),
            "the same harness resolves the captured message"
        );
    }

    // --- Tool-type rejection grammar: whole message, anchored at the tail ---

    /// The `message` of a captured Bedrock canary's flat body.
    fn canary_message(fx: &serde_json::Value, name: &str) -> String {
        let body = fx["canaries"][name]["body"]
            .as_str()
            .unwrap_or_else(|| panic!("canary {name}"));
        let body: serde_json::Value = serde_json::from_str(body).expect("canary body json");
        body["message"]
            .as_str()
            .expect("canary message")
            .to_string()
    }

    /// Every captured `does not support tool types` message, as `(name, message)`.
    fn captured_unsupported_tool_type_messages() -> Vec<(&'static str, String)> {
        let fx = capture_fixture();
        let (body, _) = anthropic_tool_type_rejection();
        let first_party: serde_json::Value =
            serde_json::from_str(&body).expect("fixture body json");
        vec![
            (
                "bedrock_sonnet_4_6",
                canary_message(&fx, "computer-aws-sonnet-4-6"),
            ),
            (
                "bedrock_sonnet_5",
                canary_message(&fx, "computer-aws-sonnet-5"),
            ),
            (
                "anthropic_haiku_5_5",
                first_party["error"]["message"]
                    .as_str()
                    .expect("captured message")
                    .to_string(),
            ),
        ]
    }

    /// Rejected rows built from one accepted capture, so each row differs from
    /// a message the extractor accepts by exactly the named deviation.
    fn unsupported_tool_type_rejected_rows(captured: &str) -> Vec<(&'static str, String)> {
        let (head, _) = captured
            .split_once(". Did you mean one of ")
            .expect("captured suggestion seam");
        vec![
            ("trailing_sentence", format!("{captured} Please retry.")),
            ("doubled_terminator", format!("{captured}?")),
            ("text_after_terminator", format!("{captured}x")),
            ("terminator_inside_last_entry", format!("{captured}x?")),
            (
                "missing_terminator",
                captured
                    .strip_suffix('?')
                    .expect("captured ends in ?")
                    .to_string(),
            ),
            ("empty_list", format!("{head}. Did you mean one of ?")),
            ("empty_trailing_entry", captured.replacen('?', ", ?", 1)),
            ("no_seam", format!("{head}.")),
            (
                "pair",
                captured.replacen("computer_20250124.", "computer_20250124, bash_20250124.", 1),
            ),
            (
                "pair_without_space",
                captured.replacen("computer_20250124.", "computer_20250124,bash_20250124.", 1),
            ),
        ]
    }

    #[test]
    fn unsupported_tool_type_grammar_accepts_captures_and_rejects_tail_drift() {
        let fx = capture_fixture();
        let near = &fx["near_miss_messages"];
        let mut failures = Vec::new();
        for (base, captured) in captured_unsupported_tool_type_messages() {
            assert_eq!(
                extract_unsupported_tool_type(&captured),
                Some("computer_20250124"),
                "captured {base} must extract its tool type"
            );
            for (row, message) in unsupported_tool_type_rejected_rows(&captured) {
                if let Some(token) = extract_unsupported_tool_type(&message) {
                    failures.push(format!("{base}/{row} extracted {token}"));
                }
            }
        }
        for row in ["aws_two_tokens", "aws_no_suggestion"] {
            let message = near[row].as_str().expect("fixture near-miss");
            if let Some(token) = extract_unsupported_tool_type(message) {
                failures.push(format!("fixture/{row} extracted {token}"));
            }
        }
        assert!(failures.is_empty(), "rejected rows extracted: {failures:?}");
    }

    /// The captured `tools.<index>` pydantic tag rejection.
    fn captured_pydantic_tool_tag_message() -> String {
        canary_message(&capture_fixture(), "web-search-pydantic-sonnet-4-6")
    }

    /// Rejected rows built from the accepted pydantic capture, each differing
    /// from it by exactly the named deviation.
    fn pydantic_tool_tag_rejected_rows(captured: &str) -> Vec<(&'static str, String)> {
        let (head, _) = captured
            .split_once(" does not match any of the expected tags: ")
            .expect("captured tag seam");
        vec![
            ("trailing_sentence", format!("{captured} Please retry.")),
            ("text_after_last_quote", format!("{captured}x")),
            ("quote_inside_last_entry", format!("{captured}x'")),
            ("unquoted_entry", captured.replacen("'custom'", "custom", 1)),
            (
                "half_quoted_entry",
                captured.replacen("'custom'", "'custom", 1),
            ),
            (
                "empty_quoted_list",
                format!("{head} does not match any of the expected tags: ''"),
            ),
            ("empty_trailing_entry", format!("{captured}, ''")),
            (
                "entries_without_separator_space",
                captured.replacen("', 'custom'", "','custom'", 1),
            ),
            ("no_list", head.to_string()),
            (
                "pair",
                captured.replacen(
                    "'web_search_20250305'",
                    "'web_search_20250305', 'bash_20250124'",
                    1,
                ),
            ),
            (
                "comma_inside_tag",
                captured.replacen("'web_search_20250305'", "'web_search_20250305,bash'", 1),
            ),
        ]
    }

    #[test]
    fn pydantic_tool_tag_grammar_accepts_capture_and_rejects_tail_drift() {
        let captured = captured_pydantic_tool_tag_message();
        assert_eq!(
            extract_pydantic_tool_tag(&captured),
            Some("web_search_20250305"),
            "the captured tag rejection must extract its tool type"
        );
        let failures: Vec<String> = pydantic_tool_tag_rejected_rows(&captured)
            .into_iter()
            .filter_map(|(row, message)| {
                extract_pydantic_tool_tag(&message).map(|token| format!("{row} extracted {token}"))
            })
            .collect();
        assert!(failures.is_empty(), "rejected rows extracted: {failures:?}");
    }

    /// The trailing-text rows reach the learned store only through the
    /// resolver, so they are refused there too, on every surface that reads
    /// the tool-type grammar; the captured messages on the same harness learn.
    #[test]
    fn tool_type_rejection_with_trailing_text_does_not_learn() {
        let fx = capture_fixture();
        let ty = lifted_type(&fx);
        let bedrock = |message: &str| {
            let err = upstream(400, &flat_validation_body(message), Some(&ty), None);
            resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest))
        };
        let anthropic = |message: &str| {
            let err = upstream(400, &anthropic_body(message), None, None);
            resolve_requested_capability("anthropic-api", &err, &cf(FailureClass::BadRequest))
        };
        let pydantic = captured_pydantic_tool_tag_message();
        let mut cases: Vec<(&str, String, bool)> = vec![("pydantic", pydantic.clone(), false)];
        for (base, captured) in captured_unsupported_tool_type_messages() {
            cases.push((base, captured, true));
        }
        for (base, captured, first_party) in cases {
            let resolvers: Vec<&dyn Fn(&str) -> _> = if first_party {
                vec![&bedrock, &anthropic]
            } else {
                vec![&bedrock]
            };
            for resolve in resolvers {
                assert!(resolve(&captured).is_some(), "captured {base} must learn");
                for suffix in [" Please retry.", "x", "?"] {
                    let drifted = format!("{captured}{suffix}");
                    assert_eq!(
                        resolve(&drifted),
                        None,
                        "{base} + {suffix:?} must not learn"
                    );
                }
            }
        }
    }

    // --- Arm 3: F2 feature-naming anchored-template engine ---

    /// Provisional synthetic shapes for the F2 feature-naming engine. The
    /// PRODUCTION tables ship empty; these drive the engine in isolation and
    /// are replaced by sanitized captured envelopes once real capture lands.
    const FEATURE_NAMING_PROVISIONAL_FIXTURE: &str =
        include_str!("../tests/fixtures/feature_naming_provisional.json");

    fn feature_naming_fixture() -> serde_json::Value {
        serde_json::from_str(FEATURE_NAMING_PROVISIONAL_FIXTURE)
            .expect("valid feature-naming provisional fixture json")
    }

    #[test]
    fn feature_naming_provisional_template_matches_and_translates() {
        // The engine, driven with a provisional template + translation,
        // extracts the single anchored token, normalizes it, and maps it
        // through the closed set to a canonical capability at SelfIdentifying
        // tier and the F2 phase.
        let fx = feature_naming_fixture();
        let templates = fixture_pairs(&fx, "templates", "prefix", "suffix");
        let translations = fixture_pairs(&fx, "translations", "token", "capability");
        let message = fx["matched"]["message"].as_str().expect("matched message");
        let expected = fx["matched"]["capability"]
            .as_str()
            .expect("matched capability");

        let got =
            extract_feature_naming_capability(message, "anthropic-api", &templates, &translations);

        assert_eq!(
            got,
            Some((
                expected.to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F2
            ))
        );
    }

    #[test]
    fn feature_naming_engine_fails_closed_on_drift_and_untranslated_tokens() {
        // Wording drift, an extra sentence, a missing anchor, an untranslated
        // (closed-set-miss) token, and a whitespace-bearing (unsafe) token all
        // yield None -- no fuzzy match, no verdict.
        let fx = feature_naming_fixture();
        let templates = fixture_pairs(&fx, "templates", "prefix", "suffix");
        let translations = fixture_pairs(&fx, "translations", "token", "capability");
        for key in [
            "wording_drift",
            "extra_sentence",
            "missing_seam",
            "untranslated_token",
            "whitespace_token",
        ] {
            let message = fx["fail_closed_messages"][key]
                .as_str()
                .expect("fail-closed message");
            assert_eq!(
                extract_feature_naming_capability(
                    message,
                    "anthropic-api",
                    &templates,
                    &translations
                ),
                None,
                "case {key}"
            );
        }
    }

    #[test]
    fn feature_naming_engine_fails_closed_on_oversized_token() {
        // A structurally-anchored match whose extracted token exceeds the
        // token-shape length cap fails closed rather than surfacing a blob.
        let fx = feature_naming_fixture();
        let templates = fixture_pairs(&fx, "templates", "prefix", "suffix");
        let translations = fixture_pairs(&fx, "translations", "token", "capability");
        let (prefix, suffix) = templates[0];
        let oversized = format!("{prefix}{}{suffix}", "a".repeat(MAX_SAFE_TOKEN_LEN + 1));

        assert_eq!(
            extract_feature_naming_capability(
                &oversized,
                "anthropic-api",
                &templates,
                &translations
            ),
            None
        );
    }

    // --- Forced tool_choice rejection: Bedrock and first-party exact phrase ---

    /// Real captured forced-`tool_choice` 400s from the first-party Messages
    /// API and from bedrock-runtime (Converse prefixed, InvokeModel bare).
    const FORCED_TOOL_CHOICE_FIXTURE: &str =
        include_str!("../tests/fixtures/forced_tool_choice_capture.json");

    fn forced_tool_choice_fixture() -> serde_json::Value {
        serde_json::from_str(FORCED_TOOL_CHOICE_FIXTURE).expect("valid forced tool_choice fixture")
    }

    fn fixture_str<'a>(fx: &'a serde_json::Value, path: &[&str]) -> &'a str {
        path.iter()
            .fold(fx, |node, key| &node[*key])
            .as_str()
            .unwrap_or_else(|| panic!("fixture string at {path:?}"))
    }

    #[test]
    fn bedrock_forced_tool_choice_rejection_resolves_on_both_apis() {
        // Arrange
        let fx = forced_tool_choice_fixture();
        let ty = fixture_str(&fx, &["bedrock", "lifted_type"]);
        for body_key in ["invoke_body", "converse_body"] {
            let body = fixture_str(&fx, &["bedrock", body_key]);
            let err = upstream(400, body, Some(ty), None);

            // Act
            let got = resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest));

            // Assert
            assert_eq!(
                got,
                Some((
                    "forced_tool_choice".to_string(),
                    SignalTier::SelfIdentifying,
                    FailurePhase::F1
                )),
                "{body_key}"
            );
        }
    }

    #[test]
    fn bedrock_forced_tool_choice_rejection_requires_the_lifted_discriminator() {
        // The phrase alone never unlocks a match: the same captured bodies
        // without a ValidationException discriminator do not learn.
        let fx = forced_tool_choice_fixture();
        for body_key in ["invoke_body", "converse_body"] {
            let body = fixture_str(&fx, &["bedrock", body_key]);
            for wrong_type in [None, Some("ThrottlingException")] {
                let err = upstream(400, body, wrong_type, None);
                assert_eq!(
                    resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
                    None,
                    "{body_key} with type {wrong_type:?}"
                );
            }
        }
    }

    #[test]
    fn bedrock_forced_tool_choice_near_misses_do_not_resolve() {
        let fx = forced_tool_choice_fixture();
        let ty = fixture_str(&fx, &["bedrock", "lifted_type"]);
        let near = fx["near_miss_messages"]
            .as_object()
            .expect("near-miss object");
        for (name, message) in near {
            let body = flat_validation_body(message.as_str().expect("near-miss message"));
            let err = upstream(400, &body, Some(ty), None);
            assert_eq!(
                resolve_requested_capability("bedrock", &err, &cf(FailureClass::BadRequest)),
                None,
                "near-miss {name} must not learn"
            );
        }
    }

    #[test]
    fn anthropic_forced_tool_choice_row_is_the_captured_message_byte_for_byte() {
        // Arrange: the message exactly as the captured first-party body
        // carries it.
        let fx = forced_tool_choice_fixture();
        let body: serde_json::Value =
            serde_json::from_str(fixture_str(&fx, &["anthropic_api", "body"]))
                .expect("anthropic body json");
        let captured = body["error"]["message"]
            .as_str()
            .expect("captured error.message");

        // Act
        let row = ANTHROPIC_EXACT_PHRASES
            .iter()
            .find(|(_, capability)| *capability == FORCED_TOOL_CHOICE)
            .map(|(phrase, _)| *phrase)
            .expect("forced tool_choice exact-phrase row");

        // Assert
        assert_eq!(row.as_bytes(), captured.as_bytes());
    }

    #[test]
    fn anthropic_forced_tool_choice_rejection_resolves_self_identifying() {
        // Arrange: the captured first-party body, classified for real.
        let fx = forced_tool_choice_fixture();
        let body = fixture_str(&fx, &["anthropic_api", "body"]);
        let err = upstream(400, body, Some("invalid_request_error"), None);
        let classified = classify(&err, Some("anthropic-api"));
        assert_eq!(classified.class, FailureClass::BadRequest);

        // Act
        let got = resolve_requested_capability("anthropic-api", &err, &classified);

        // Assert
        assert_eq!(
            got,
            Some((
                "forced_tool_choice".to_string(),
                SignalTier::SelfIdentifying,
                FailurePhase::F1
            ))
        );
    }

    #[test]
    fn anthropic_forced_tool_choice_case_or_padding_variants_do_not_resolve() {
        // The row is byte-exact: a re-cased or padded rendering is not the
        // captured message, so it learns nothing at any tier.
        let captured = FORCED_TOOL_CHOICE_REJECTION;
        let capitalized = format!("T{}", &captured[1..]);
        for (name, message) in [
            ("upper", captured.to_ascii_uppercase()),
            ("capitalized", capitalized),
            ("padded", format!("  {captured}  ")),
            ("trailing_newline", format!("{captured}\n")),
        ] {
            let body = anthropic_body(&message);
            assert_eq!(
                resolve_requested_capability(
                    "anthropic-api",
                    &upstream(400, &body, None, None),
                    &cf(FailureClass::BadRequest),
                ),
                None,
                "variant {name} must not learn"
            );
        }
    }

    #[test]
    fn anthropic_exact_phrase_is_scoped_to_its_provider_kind() {
        // The captured first-party body on an openai-responses lane: the
        // exact-phrase table is keyed by provider kind.
        let fx = forced_tool_choice_fixture();
        let body = fixture_str(&fx, &["anthropic_api", "body"]);
        assert_eq!(
            resolve_requested_capability(
                "openai-responses",
                &upstream(400, body, None, None),
                &cf(FailureClass::BadRequest),
            ),
            None
        );
    }

    #[test]
    fn anthropic_forced_tool_choice_near_misses_do_not_resolve() {
        // Every near-miss, including the Bedrock Converse wrapper: the
        // first-party surface never wraps the message, so a wrapped form on
        // it is an unverified shape.
        let fx = forced_tool_choice_fixture();
        let wrapped = fixture_str(&fx, &["bedrock", "converse_body"]);
        let wrapped_message: serde_json::Value =
            serde_json::from_str(wrapped).expect("converse body json");
        let near = fx["near_miss_messages"]
            .as_object()
            .expect("near-miss object");
        let messages = near
            .iter()
            .map(|(name, m)| (name.as_str(), m.as_str().expect("near-miss message")))
            .chain([(
                "converse_wrapper",
                wrapped_message["message"]
                    .as_str()
                    .expect("wrapped message"),
            )]);
        for (name, message) in messages {
            let body = anthropic_body(message);
            assert_eq!(
                resolve_requested_capability(
                    "anthropic-api",
                    &upstream(400, &body, None, None),
                    &cf(FailureClass::BadRequest),
                ),
                None,
                "near-miss {name} must not learn"
            );
        }
    }

    #[test]
    fn feature_naming_empty_production_tables_yield_none() {
        // The shipped-empty feature-naming template + translation tables mean
        // every provider BadRequest -- even a well-formed message whose wording
        // a provisional template would match -- yields None through the full
        // resolver, so F2 never fires on real traffic.
        let fx = feature_naming_fixture();
        let message = fx["matched"]["message"].as_str().expect("matched message");
        let body = anthropic_body(message);
        let got = resolve_requested_capability(
            "anthropic-api",
            &upstream(400, &body, None, None),
            &cf(FailureClass::BadRequest),
        );
        assert_eq!(got, None);
    }
}
