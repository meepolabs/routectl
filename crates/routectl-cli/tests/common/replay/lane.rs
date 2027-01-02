//! Lane classification and the wire-conservation exception table.
//!
//! Answers the two questions a conservation check asks about a captured
//! fixture: what CLASS is the lane it rode, and which of the divergences
//! between its `ingress_request.json` and its `outgoing_request.json` are
//! EXPECTED routectl transforms rather than wire loss.
//!
//! # Class is derived, never looked up
//!
//! `class = FIDELITY` iff the ingress dialect equals the egress dialect,
//! else `TRANSLATION`. [`lane_class`] computes it from [`Dialect`]
//! equality. The only committed data is the egress-kind -> dialect map
//! ([`EgressLane::dialect`]), six rows; no class column exists anywhere in
//! this module, because a class table is a snapshot of the derivation and
//! rots the moment a dialect moves.
//!
//! # Diff orientation (load-bearing)
//!
//! The exception predicates below are written against ONE orientation:
//!
//! ```text
//! diff_all(actual = the OUTGOING body, expected = the INGRESS body, ..)
//! ```
//!
//! With the wire on the `actual` side, [`DivergenceKind`] reads
//! egress-relative and matches how a transform is described in prose:
//! [`DivergenceKind::Added`] means routectl ADDED the field on the way
//! out, [`DivergenceKind::Removed`] means routectl DROPPED it, and
//! [`DivergenceKind::Changed`] means routectl rewrote its value. Swapping
//! the arguments inverts Added and Removed and silently un-matches every
//! matcher here, so a caller passes the ingress body as `expected`.
//!
//! # Two kinds of exception, and why they cannot be one
//!
//! - [`Transform::Normalizer`] -- changes an array's LENGTH. Applied to
//!   the ingress body BEFORE the diff. It can never be a per-index
//!   whitelist entry: array pairing in `diff_all` is positional, so a
//!   removal from the MIDDLE of `.messages` shifts every later element and
//!   one explained transform reports a divergence at nearly every index.
//!   An entry broad enough to absorb that matches essentially the whole
//!   message array, which is most of a captured body by bytes -- a mute
//!   button, not an exception. A normalizer therefore NEVER excuses a
//!   divergence ([`Exception::matches`] is always false for one); it
//!   removes the divergence by realigning the inputs.
//! - [`Transform::Matcher`] -- changes a value in place and moves no
//!   positions. Stays a post-hoc predicate over the returned divergence
//!   set.
//!
//! Rule of thumb: length changes NORMALIZE, in-place value changes MATCH.
//!
//! # What a matcher cannot see, and the two hooks that cover it
//!
//! [`Transform::Matcher`] receives ONE [`Divergence`] and nothing else, so
//! two classes of constraint are unexpressible in it and live on the
//! [`Exception`] instead:
//!
//! - [`Exception::applies_to`] -- a per-FIXTURE eligibility gate, for a
//!   transform gated on something outside the body. `normalize_claude_sampling`
//!   runs only for routectl's own OAuth-bearer credential against
//!   `api.anthropic.com`; keyed on the lane alone, its entry excused a
//!   dropped `temperature` on every fixture of the lane, api-key captures
//!   included. A gate may also read the captured OUTGOING body:
//!   `thinking-temperature-clamp` fires only under an active wire
//!   `thinking.type`, which its single `temperature` divergence cannot
//!   show. `None` -- the state of every ungated entry -- means every
//!   fixture on the lane.
//! - [`Exception::max_per_fixture`] -- a per-fixture CARDINALITY bound, for
//!   a transform that writes a bounded number of identical shapes. Auto-cache
//!   placement emits at most two markers per request; a matcher cannot
//!   count, so the bound is enforced by [`unexplained_for_fixture`] and a
//!   third same-shaped addition stays unexplained.
//!
//! Both are `Option`, both default to the unconstrained behavior, and a
//! fixture-gated entry is consulted only through
//! [`unexplained_for_fixture`] -- [`unexplained`] is the weaker
//! fixture-less form and treats every entry as eligible.
//!
//! # What a NORMALIZER cannot see, and where its gate lives instead
//!
//! Neither hook above serves a normalizer: its seam takes a BODY rather
//! than a fixture, so an [`Exception::applies_to`] declared on one would be
//! silently ignored (`only_matchers_carry_a_fixture_gate` pins that).
//!
//! `system-turn-lift` still needs a gate, because whether the production
//! lift ran is a property of the PAIR and not of either body: beside a
//! top-level `system` the `role:"system"` turns ride the wire IN PLACE, and
//! removing them from the ingress side then MANUFACTURES a misalignment the
//! wire never carried -- one divergence per surviving index, on exactly the
//! fixtures where nothing was lifted. So the gate lives at the CALL SITE:
//! [`normalize_ingress_for_pair`] reads both bodies' system-turn counts
//! through [`system_turns_were_lifted`] and consults the entry only when the
//! pair evidences a lift.
//!
//! Any other loss is deliberately not a lift. On this lane the production
//! lift takes exactly the LEADING run of `Role::System` turns (those before
//! the first other turn) and leaves every later one in place, so turns gone
//! in any other pattern went to some other transform or to real wire loss
//! and must stay a finding.
//!
//! # Path-string ambiguity: the decision taken here
//!
//! `diff_all` joins object keys with `.`, so a literal key containing a
//! dot is indistinguishable from nesting: diffing `{"a.b": 1}` against
//! `{"a": {"b": 1}}` yields the colliding paths `["a", "a.b"]`. Tool
//! definitions pass `input_schema` through verbatim and JSON Schema
//! `properties` keys are caller-chosen strings where a dot is legal, so a
//! caller could in principle forge a path a predicate matches.
//!
//! DECISION: keep the joined-string form, and constrain every matcher on
//! VALUES as well as on path. Matching on structure was considered and is
//! not reachable from here -- the ambiguity is created when `diff_all`
//! joins the segments, and a segment vector recovered by re-splitting the
//! joined string cannot tell the two shapes apart either. Widening the
//! comparator's return type is out of this module's scope.
//!
//! The residual risk is therefore accepted with two mitigations stated
//! explicitly:
//!
//! 1. A path predicate alone must NOT be trusted against a
//!    caller-controlled key subtree (tool `input_schema` is the known
//!    one). Every entry in this table pairs its path predicate with a
//!    constraint on the divergence itself, so forging the path is not
//!    enough to be excused -- the forged key would also have to carry the
//!    exact shape the transform produces. `oauth-sampling-stripped` is the
//!    one entry whose constraint is on the KIND rather than on a value,
//!    and it is sound for the same reason: its two paths are exact
//!    top-level equalities that no nested key can reach, so there is no
//!    caller-controlled subtree to forge from. It additionally carries a
//!    per-fixture credential gate ([`Exception::applies_to`]), so the weak
//!    value constraint is not the only thing standing between it and a
//!    fixture the transform never ran on.
//! 2. No entry here targets a path inside a caller-controlled subtree. The
//!    live entries address `messages`, `system`, `temperature`, `top_p`,
//!    `model`, `thinking`, and the `cache_control` marker slots, all
//!    routectl-owned. The cache-marker entry's path predicate is written to
//!    EXCLUDE the one caller-controlled subtree that can carry a
//!    `cache_control`-shaped key (a tool's `input_schema`).
//!
//! Also inherited: `ignore_paths` cannot express wildcards
//! (`messages[*].role`), which is intended -- this table filters the
//! RETURNED divergence set rather than pruning the walk. And `diff_all`
//! orders results by traversal (lexicographic per level, depth-first), so
//! a test asserting an exact path vector orders by traversal, not by
//! `sort()`.
//!
//! # What is deliberately NOT in the table
//!
//! - **The structural-validation register (the FIDELITY-lane local-400
//!   set).** Those requests are rejected before egress, so they produce no
//!   ingress/outgoing pair at all and are structurally invisible to a
//!   conservation diff. Encoding them would be dead config, and the
//!   zero-match rule below would then correctly fail the run on it. A
//!   local 400 firing on a case the driver expected to succeed is the
//!   driver's own exit-code check, not the diff's.
//! - **The `cch` re-sign.** `resign_cch_in_place`
//!   (`crates/routectl-providers/src/claude_signing.rs`) rewrites five
//!   lowercase hex chars of one `cch=` token inside the `system` billing
//!   block AFTER the outgoing-body trace, so it separates the captured
//!   outgoing body from the true transmitted bytes -- not the ingress body
//!   from the outgoing one. It produces no ingress-vs-outgoing divergence
//!   and so has no entry here; it is a stated limit on what a conservation
//!   diff over this corpus proves, owned by the harness that makes the
//!   claim. The transform is length-preserving and a silent no-op when the
//!   token is absent.
//!
//! # Credential-lane scope of the table
//!
//! The `anthropic` -> `anthropic-api` lane carries captures from TWO
//! credential surfaces, and the table's entries were measured on both.
//! An entry whose transform fires on only ONE of them carries an
//! [`Exception::applies_to`] gate keyed on the captured outgoing
//! credential; an entry whose transform is credential-independent does not.
//! (`thinking-temperature-clamp` is gated too, but on the outgoing BODY's
//! thinking type rather than on the credential.)
//!
//! The live-box corpus is the NON-cloak surface, and that scope is measured
//! rather than assumed: the Claude Code billing text survives in the
//! outgoing `system` of the overwhelming majority of those fixtures, and
//! `cloak_body` (`crates/routectl-providers/src/anthropic_api/client.rs`)
//! strips it on the OAuth own-anthropic lane -- so the cloak gate was false
//! for those captures. Corroborating: no such fixture carries `temperature`
//! on ingress while many have it ADDED, which is only possible if
//! `normalize_claude_sampling` never ran.
//!
//! The committed driver corpus is the OAuth cloak surface (its outgoing
//! headers carry an `authorization: Bearer`, its ingress an `x-api-key`).
//! On that surface two further transforms fire, and both have entries
//! below:
//!
//! - The billing strip DOES fire, from both the always-on normalize path
//!   and the cloak -- see `billing-system-block-stripped`. Because the
//!   normalize-path call is unconditional on the credential, that entry
//!   stays UNGATED: it fires on an api-key egress too.
//! - `normalize_claude_sampling`
//!   (`crates/routectl-providers/src/anthropic_api/extras.rs`) strips BOTH
//!   `temperature` and `top_p` from the final body, because the OAuth seat
//!   400s a request carrying either -- see `oauth-sampling-stripped`, which
//!   is gated to Bearer-credential captures for exactly that reason. On
//!   this surface the two sampling entries COMPOSE rather than conflict:
//!   `thinking-temperature-clamp` rewrites the client's temperature to
//!   `1.0` during request assembly and this strip removes the key at the
//!   egress boundary, so a capture here reports a REMOVED `temperature`
//!   while a non-cloak capture reports a CHANGED one. Two shapes, two
//!   sites, two entries.
//!
//! The remaining cloak sub-transforms are named here so the next
//! contributor re-derives rather than rediscovers:
//!
//! - `cloak_oauth_egress`
//!   (`crates/routectl-providers/src/anthropic_api/cloak.rs`) and its
//!   sub-transforms. Two of them move positions and are therefore
//!   NORMALIZER-shaped by this module's own rule:
//!   `relocate_client_system` (`cloak/identity.rs`) moves the client
//!   system into the first user message, and `sort_custom_tools_by_name`
//!   (`cloak/tool_sort.rs`) reorders `tools[]`. Both are gated on a
//!   NON-Claude-Code client, so a genuine-client capture does not reach
//!   them. A third, `add_missing_identity_line` (`cloak/identity.rs`), puts
//!   one block ahead of a Claude Code client's `system` unless the first
//!   block after the billing block is exactly an identity line; in every
//!   committed capture it is.
//!
//! Those entries are deliberately NOT written yet: they would match zero
//! divergences on today's corpus, and the zero-match rule would correctly
//! fail them. They arrive with the capture that exercises them.
//!
//! # Fail closed
//!
//! An unrecognized ingress or egress token is an error, never a default
//! arm ([`LaneError`]). The egress map is an exhaustive match over
//! [`EgressLane`], so a recognized kind with no dialect row cannot compile.
//!
//! A fixture's `meta.provider_kind` is a THIRD vocabulary and does not
//! resolve through [`resolve_egress`] -- see
//! [`egress_lane_from_fixture_kind`], which owns that translation so a
//! consumer never hand-rolls a fourth spelling.
//!
//! # Per-exception match counter
//!
//! Each entry counts its own hits ([`Exception::matched_count`]). An
//! exception that matched zero divergences on a populated lane is an
//! untested claim, and a too-broad matcher is how a whitelist silently
//! becomes a mute button; the counter is what lets a caller fail the run
//! on either.
//!
//! CONSTRAINT ON THE CONSUMER: the counters live on process-global
//! statics, so every test and every corpus walk in one test binary shares
//! them and they only ever increase. A zero-match gate MUST therefore
//! snapshot [`Exception::matched_count`] before its own walk and assert on
//! the DELTA. Reading the global directly reports hits some other walk
//! contributed and passes a gate that should have failed.
//!
//! And every writer holds [`COUNTER_DELTA_LOCK`] -- not only the callers of
//! [`Exception::matches`]. [`Exception::normalize`] increments the same
//! counters, so a test that merely calls [`normalize_ingress_for_lane`]
//! races a concurrent delta reader and shows up as an unrelated test
//! failing intermittently.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use super::loader::Fixture;
use super::{Divergence, DivergenceKind};

// ---------------------------------------------------------------------
// Dialects and lane class
// ---------------------------------------------------------------------

/// A client-facing or upstream-facing wire dialect. Equality of the two
/// ends is the whole definition of [`LaneClass::Fidelity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Anthropic Messages JSON.
    AnthropicMessages,
    /// OpenAI Chat Completions JSON.
    OpenaiChat,
    /// OpenAI Responses JSON.
    OpenaiResponses,
    /// AWS Bedrock's vendor-neutral Converse envelope.
    BedrockConverse,
    /// Google Gemini generateContent JSON.
    Gemini,
}

/// Whether a lane translates dialects or preserves one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneClass {
    /// Ingress and egress speak the same dialect.
    Fidelity,
    /// The lane crosses a dialect boundary.
    Translation,
}

/// The ingress tokens that own a client-facing dialect, as
/// `IngressAdapter::id()` emits them
/// (`crates/routectl-cli/src/ingress/`). Shared helpers in that directory
/// (`mod.rs`, `session_key.rs`) own no dialect and are
/// absent by construction.
pub const INGRESS_IDS: &[&str] = &["anthropic", "openai", "openai-responses"];

/// The provider-kind tokens `ProviderEntry::kind_str()` emits
/// (`crates/routectl-router/src/config/schema.rs`). `bedrock` carries no
/// shape in the token, which is why [`resolve_egress`] takes `api_shape`
/// alongside it.
///
/// Derived from `kind_str` specifically, and NOT from
/// `CacheCapability::for_provider_kind` in the same file: that match names
/// only a subset and serves the rest through a catch-all, so it cannot
/// enumerate the kinds.
pub const EGRESS_KINDS: &[&str] = &[
    "openai-compat",
    "anthropic-api",
    "bedrock",
    "openai-responses",
    "gemini",
];

/// The `api_shape` tokens `BedrockApiShape::provider_kind_str()` derives
/// its lane labels from
/// (`crates/routectl-providers/src/bedrock/mod.rs`).
pub const BEDROCK_API_SHAPES: &[&str] = &["invoke", "converse"];

/// One egress lane: the `kind_str()` enumeration with `bedrock` resolved
/// through its `api_shape`. Six variants, and [`EgressLane::dialect`] is
/// the six-row map -- the only committed lane data in this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressLane {
    /// `openai-compat`.
    OpenaiCompat,
    /// `anthropic-api`.
    AnthropicApi,
    /// `bedrock` with `api_shape = "invoke"`.
    BedrockInvoke,
    /// `bedrock` with `api_shape = "converse"`.
    BedrockConverse,
    /// `openai-responses`.
    OpenaiResponses,
    /// `gemini`.
    Gemini,
}

impl EgressLane {
    /// Every lane, in `kind_str()` order with bedrock expanded. The
    /// enumeration a caller iterates instead of re-listing the variants.
    pub const ALL: [Self; 6] = [
        Self::OpenaiCompat,
        Self::AnthropicApi,
        Self::BedrockInvoke,
        Self::BedrockConverse,
        Self::OpenaiResponses,
        Self::Gemini,
    ];

    /// The lane's token. Matches `kind_str()` for the five unsplit kinds
    /// and `BedrockApiShape::provider_kind_str()` for the two bedrock
    /// shapes, so a lane label is greppable against either source.
    ///
    /// NOTE the vocabulary trap: this is the `kind_str()` spelling, in
    /// which the Anthropic Messages egress is `anthropic-api`. The
    /// in-crate `PROVIDER_KIND` constant in `routectl-providers` spells the
    /// same provider `anthropic`, and a fixture's `meta.provider_kind`
    /// retains THAT older spelling. Neither is wrong; they are different
    /// vocabularies and must not be reconciled.
    pub const fn token(self) -> &'static str {
        match self {
            Self::OpenaiCompat => "openai-compat",
            Self::AnthropicApi => "anthropic-api",
            Self::BedrockInvoke => "bedrock-invoke",
            Self::BedrockConverse => "bedrock-converse",
            Self::OpenaiResponses => "openai-responses",
            Self::Gemini => "gemini",
        }
    }

    /// The lane's spelling in a fixture's `meta.provider_kind`: the
    /// inverse of [`egress_lane_from_fixture_kind`], so a writer of
    /// synthetic fixtures never hand-rolls the one translated row.
    pub const fn fixture_kind(self) -> &'static str {
        match self {
            Self::AnthropicApi => FIXTURE_KIND_ANTHROPIC,
            other => other.token(),
        }
    }

    /// THE egress-kind -> dialect map. Exhaustive by construction: a new
    /// [`EgressLane`] variant fails to compile until it declares a
    /// dialect, so no kind can fall through to a default.
    ///
    /// `BedrockInvoke` shares [`Dialect::AnthropicMessages`] with
    /// `AnthropicApi` rather than owning a dialect of its own, and that is
    /// the deliberate reading of the code: `bedrock::invoke::normalize_request`
    /// builds its body by calling
    /// `anthropic_api::request::normalize_deferring_format_key_warn` and
    /// then patching Bedrock-specific fields onto the result, and its
    /// response path calls `anthropic_api::response::normalize` directly.
    /// The Invoke shape is the vendor-native passthrough; `Converse` is the
    /// vendor-neutral envelope AWS translates internally, hence a distinct
    /// dialect. Additive Bedrock-only fields on the Invoke body are wire
    /// differences within one dialect, which is what the exception table --
    /// not the class -- exists to adjudicate.
    pub const fn dialect(self) -> Dialect {
        match self {
            Self::OpenaiCompat => Dialect::OpenaiChat,
            Self::AnthropicApi | Self::BedrockInvoke => Dialect::AnthropicMessages,
            Self::BedrockConverse => Dialect::BedrockConverse,
            Self::OpenaiResponses => Dialect::OpenaiResponses,
            Self::Gemini => Dialect::Gemini,
        }
    }
}

/// Why a lane could not be resolved. Every variant names the offending
/// value so a failure points at the fixture field that carried it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneError {
    /// The ingress token is not one of [`INGRESS_IDS`].
    UnknownIngress(String),
    /// The egress kind is not one of [`EGRESS_KINDS`].
    UnknownEgressKind(String),
    /// `bedrock` was named without the `api_shape` that splits it.
    MissingApiShape,
    /// `bedrock` named an `api_shape` outside [`BEDROCK_API_SHAPES`].
    UnknownApiShape(String),
    /// A kind that carries no shape was given one, which means the caller
    /// and this map disagree about the kind's identity.
    UnexpectedApiShape {
        /// The egress kind that carries no shape.
        kind: String,
        /// The shape the caller supplied anyway.
        api_shape: String,
    },
}

impl std::fmt::Display for LaneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownIngress(token) => write!(
                f,
                "unknown ingress dialect `{token}`; known: {}",
                INGRESS_IDS.join(", ")
            ),
            Self::UnknownEgressKind(kind) => write!(
                f,
                "unknown egress provider_kind `{kind}`; known: {}",
                EGRESS_KINDS.join(", ")
            ),
            Self::MissingApiShape => write!(
                f,
                "egress kind `bedrock` needs an api_shape to resolve a lane; known: {}",
                BEDROCK_API_SHAPES.join(", ")
            ),
            Self::UnknownApiShape(shape) => write!(
                f,
                "unknown bedrock api_shape `{shape}`; known: {}",
                BEDROCK_API_SHAPES.join(", ")
            ),
            Self::UnexpectedApiShape { kind, api_shape } => write!(
                f,
                "egress kind `{kind}` carries no api_shape, but `{api_shape}` was supplied"
            ),
        }
    }
}

impl std::error::Error for LaneError {}

/// A captured `meta.ingress_kind` as a diagnostic prints it: the token
/// when [`INGRESS_IDS`] lists it, a length-only placeholder otherwise.
pub fn ingress_kind_label(token: &str) -> String {
    super::vocabulary::closed_label(token, INGRESS_IDS)
}

/// A captured `meta.provider_kind` as a diagnostic prints it: the fixture
/// spelling of an [`EgressLane`] when it is one, a length-only placeholder
/// otherwise.
pub fn provider_kind_label(kind: &str) -> String {
    let known: Vec<&'static str> = EgressLane::ALL.iter().map(|l| l.fixture_kind()).collect();
    super::vocabulary::closed_label(kind, &known)
}

/// Resolve an ingress token to its dialect. Fails closed.
pub fn ingress_dialect(token: &str) -> Result<Dialect, LaneError> {
    match token {
        "anthropic" => Ok(Dialect::AnthropicMessages),
        "openai" => Ok(Dialect::OpenaiChat),
        "openai-responses" => Ok(Dialect::OpenaiResponses),
        other => Err(LaneError::UnknownIngress(other.to_string())),
    }
}

/// Resolve a `kind_str()` token plus an optional `api_shape` to an egress
/// lane. Fails closed on an unknown kind, on `bedrock` without a shape,
/// on an unknown shape, and on a shape supplied for a kind that has none.
pub fn resolve_egress(kind: &str, api_shape: Option<&str>) -> Result<EgressLane, LaneError> {
    if kind == "bedrock" {
        return match api_shape {
            None => Err(LaneError::MissingApiShape),
            Some("invoke") => Ok(EgressLane::BedrockInvoke),
            Some("converse") => Ok(EgressLane::BedrockConverse),
            Some(other) => Err(LaneError::UnknownApiShape(other.to_string())),
        };
    }
    let lane = match kind {
        "openai-compat" => EgressLane::OpenaiCompat,
        "anthropic-api" => EgressLane::AnthropicApi,
        "openai-responses" => EgressLane::OpenaiResponses,
        "gemini" => EgressLane::Gemini,
        other => return Err(LaneError::UnknownEgressKind(other.to_string())),
    };
    match api_shape {
        None => Ok(lane),
        Some(shape) => Err(LaneError::UnexpectedApiShape {
            kind: kind.to_string(),
            api_shape: shape.to_string(),
        }),
    }
}

/// Resolve an egress lane from its own token (the `bedrock-invoke` /
/// `bedrock-converse` spelling), for a caller that already holds a lane
/// label rather than a kind plus a shape.
pub fn egress_lane_from_token(token: &str) -> Result<EgressLane, LaneError> {
    EgressLane::ALL
        .into_iter()
        .find(|lane| lane.token() == token)
        .ok_or_else(|| LaneError::UnknownEgressKind(token.to_string()))
}

/// The fixture-side spelling of the Anthropic Messages egress. The capture
/// rig records whatever the provider passed to `trace_outgoing_body`, and
/// the anthropic-api provider passes its in-crate `PROVIDER_KIND`, which is
/// `"anthropic"` -- not the `kind_str()` token `"anthropic-api"`.
const FIXTURE_KIND_ANTHROPIC: &str = "anthropic";

/// Resolve an egress lane from a fixture's `meta.provider_kind`.
///
/// THE one place the fixture vocabulary is translated. Three spellings of
/// the same enumeration exist in the tree and each is correct in its own
/// context:
///
/// 1. `kind_str()` (`crates/routectl-router/src/config/schema.rs`) -- the
///    config-facing token, in which this egress is `anthropic-api`. That is
///    what [`resolve_egress`] and [`EgressLane::token`] speak.
/// 2. The per-provider in-crate `PROVIDER_KIND` constant, in which the same
///    egress is `anthropic`. Every other provider's constant already equals
///    its lane token.
/// 3. A fixture's `meta.provider_kind`, which is (2) verbatim: the capture
///    rig scrapes the `provider_kind=` tracing field, and each provider
///    emits it from its own constant -- except Bedrock, which emits
///    `BedrockApiShape::provider_kind_str()` and so already lands on the
///    split `bedrock-invoke` / `bedrock-converse` lane tokens.
///
/// So exactly ONE row needs translating and the rest pass through. Owning
/// it here is deliberate: `resolve_egress("anthropic", None)` errors by
/// design (it is not a `kind_str()` token), and without this function every
/// consumer holding a `FixtureMeta` would hand-roll the mapping -- which is
/// how the vocabularies drifted apart in the first place.
///
/// The bare `bedrock` kind is NOT accepted here: a fixture never carries it
/// (the rig records the shape-split token), so accepting it would invent a
/// shape the capture did not state.
pub fn egress_lane_from_fixture_kind(meta_provider_kind: &str) -> Result<EgressLane, LaneError> {
    if meta_provider_kind == FIXTURE_KIND_ANTHROPIC {
        return Ok(EgressLane::AnthropicApi);
    }
    egress_lane_from_token(meta_provider_kind)
}

/// Classify a lane from two ends already resolved to dialects. The
/// equality rule itself, shared by [`lane_class`] and any caller that
/// resolved its egress through [`egress_lane_from_fixture_kind`] instead of
/// from a `kind_str()` token.
pub fn class_for_dialects(ingress: Dialect, egress: Dialect) -> LaneClass {
    if ingress == egress {
        LaneClass::Fidelity
    } else {
        LaneClass::Translation
    }
}

/// Classify a lane from its two ends: FIDELITY iff the dialects are
/// equal. There is no lookup table behind this and no default arm -- an
/// unrecognized token on either end is an error.
pub fn lane_class(
    ingress_token: &str,
    egress_kind: &str,
    api_shape: Option<&str>,
) -> Result<LaneClass, LaneError> {
    let ingress = ingress_dialect(ingress_token)?;
    let egress = resolve_egress(egress_kind, api_shape)?.dialect();
    Ok(class_for_dialects(ingress, egress))
}

/// Identity of one lane: the ingress token plus the egress lane token.
/// What an exception is keyed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneKey {
    /// `IngressAdapter::id()` spelling.
    pub ingress: &'static str,
    /// [`EgressLane::token`] spelling.
    pub egress: &'static str,
}

/// The `anthropic` -> `anthropic-api` lane: same dialect on both ends, so
/// FIDELITY by derivation, and the lane the live exception entries below
/// were measured on.
pub const ANTHROPIC_FIDELITY_LANE: LaneKey = LaneKey {
    ingress: "anthropic",
    egress: "anthropic-api",
};

// ---------------------------------------------------------------------
// Exception table
// ---------------------------------------------------------------------

/// How an exception is applied. See the module docs -- the distinction is
/// load-bearing and the two are not interchangeable.
pub enum Transform {
    /// Length-changing. Rewrites the INGRESS body before the diff. Takes
    /// the ingress body and returns a new one; never mutates in place.
    Normalizer(fn(&Value) -> Value),
    /// In-place value change. Decides whether one returned divergence is
    /// this transform, given that its path already matched.
    Matcher(fn(&Divergence) -> bool),
}

impl std::fmt::Debug for Transform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Normalizer(_) => "Normalizer",
            Self::Matcher(_) => "Matcher",
        })
    }
}

/// Which of the two application seams an exception uses. Derived from
/// [`Transform`]; never stored, so the two cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceptionKind {
    /// Applied to the ingress body pre-diff.
    Normalizer,
    /// Matched over the returned divergence set post-diff.
    Matcher,
}

/// One explained routectl transform on one lane.
#[derive(Debug)]
pub struct Exception {
    /// The lane this transform is claimed for. An exception is never
    /// consulted on another lane: reachability is per-lane, so a transform
    /// measured on one lane proves nothing on another.
    pub lane: LaneKey,
    /// Stable id, used in failure output.
    pub id: &'static str,
    /// Why this divergence is expected, and what was read to confirm it.
    pub reason: &'static str,
    /// The function in the tree that performs the transform. Verified by
    /// SYMBOL, not by line number, and always together with
    /// [`Exception::site_path`] -- a bare symbol is not a unique citation.
    /// `ensure_min_tool_result_content` is defined in BOTH the
    /// anthropic-api and the Bedrock-Converse egress, so a symbol-only check
    /// would keep passing after the cited one was deleted, satisfied by an
    /// unrelated lane's homonym.
    pub site_symbol: &'static str,
    /// The file the symbol must be defined in, relative to the workspace
    /// root. Disambiguates a homonym and pins the citation to one lane's
    /// code.
    pub site_path: &'static str,
    /// Which divergence paths this exception concerns. For a matcher this
    /// is half the match (the value constraint in [`Transform::Matcher`]
    /// is the other half); for a normalizer it declares the subtree the
    /// rewrite touches.
    pub path_predicate: fn(&str) -> bool,
    /// Which FIXTURES this entry may be consulted for at all. `None` = every
    /// fixture on the lane, which is what an entry whose production
    /// transform runs for every request on the lane declares.
    ///
    /// Some transforms are gated on something a [`Divergence`] cannot see --
    /// the credential the request egressed on, for instance. A
    /// [`Transform::Matcher`] receives only the divergence, so a
    /// lane-keyed-only entry for such a transform excuses the shape on
    /// EVERY fixture of the lane, including one where the transform could
    /// not have run and the loss is real. This hook is where that gate
    /// lives: the predicate reads the fixture's captured evidence and says
    /// whether the transform was reachable for it.
    ///
    /// Only a MATCHER may carry one today, and
    /// `only_matchers_carry_a_fixture_gate` pins that: the normalizer seam
    /// ([`normalize_ingress_for_lane`]) takes a body rather than a fixture,
    /// so a gate declared on a normalizer would be silently ignored.
    pub applies_to: Option<fn(&Fixture) -> bool>,
    /// Most divergences ONE fixture may have explained by this entry.
    /// `None` = unbounded.
    ///
    /// A [`Transform::Matcher`] sees one divergence at a time and so cannot
    /// count; a production transform that writes at most N markers per
    /// request needs the bound expressed here or the entry admits an
    /// unbounded spray of the same shape. Enforced in [`unexplained`],
    /// which is called once per fixture -- matches past the bound stay
    /// unexplained.
    pub max_per_fixture: Option<usize>,
    /// How the transform is applied.
    pub transform: Transform,
    /// How many divergences this entry has matched (matcher), or how many
    /// bodies it actually rewrote (normalizer).
    matched: AtomicUsize,
}

impl Exception {
    /// Which seam this entry uses.
    pub const fn kind(&self) -> ExceptionKind {
        match self.transform {
            Transform::Normalizer(_) => ExceptionKind::Normalizer,
            Transform::Matcher(_) => ExceptionKind::Matcher,
        }
    }

    /// Whether this entry may be consulted for `fixture` at all. An entry
    /// with no [`Exception::applies_to`] hook applies to every fixture on
    /// its lane.
    pub fn eligible_for(&self, fixture: &Fixture) -> bool {
        self.applies_to.is_none_or(|gate| gate(fixture))
    }

    /// Whether this entry explains `divergence`, counting the hit.
    ///
    /// A normalizer ALWAYS returns false: it does not excuse a divergence,
    /// it removes one by realigning the inputs. Letting a length-changing
    /// transform answer here is exactly the per-index whitelist the module
    /// docs rule out.
    pub fn matches(&self, divergence: &Divergence) -> bool {
        let Transform::Matcher(predicate) = self.transform else {
            return false;
        };
        if !(self.path_predicate)(divergence.path()) || !predicate(divergence) {
            return false;
        }
        self.matched.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Apply this entry's pre-diff rewrite to an ingress body, counting an
    /// application only when it actually changed something. `None` for a
    /// matcher, which has no pre-diff seam.
    pub fn normalize(&self, ingress: &Value) -> Option<Value> {
        let Transform::Normalizer(rewrite) = self.transform else {
            return None;
        };
        let out = rewrite(ingress);
        if &out != ingress {
            self.matched.fetch_add(1, Ordering::Relaxed);
        }
        Some(out)
    }

    /// Hits so far. Zero on a populated lane means the claim is untested.
    pub fn matched_count(&self) -> usize {
        self.matched.load(Ordering::Relaxed)
    }
}

/// The id of the entry whose ingress-side rewrite mirrors the system-turn
/// lift. Named once so the entry and the gate that selects it cannot
/// drift apart.
const SYSTEM_TURN_LIFT_ID: &str = "system-turn-lift";

/// How many `role: "system"` turns `.messages` carries. Zero for a body
/// with no `messages` array, which is the same stance
/// [`without_system_turns`] takes on that shape.
pub fn in_band_system_turns(body: &Value) -> usize {
    body.get("messages")
        .and_then(Value::as_array)
        .map_or(0, |messages| {
            messages
                .iter()
                .filter(|m| m.get("role").and_then(Value::as_str) == Some("system"))
                .count()
        })
}

/// How many `role: "system"` turns lead `.messages`, before the first turn
/// of any other role: the run the production lift takes.
fn leading_system_turns(body: &Value) -> usize {
    body.get("messages")
        .and_then(Value::as_array)
        .map_or(0, |messages| {
            messages
                .iter()
                .take_while(|m| m.get("role").and_then(Value::as_str) == Some("system"))
                .count()
        })
}

/// Whether a fixture pair evidences the system-turn lift: the ingress led
/// with in-band system turns, and the wire carried exactly the ingress's
/// later ones and none leading.
///
/// Two non-lifts this must keep distinguishing, because the ingress-side
/// rewrite would MANUFACTURE a misalignment that was never on the wire in
/// either:
///
/// - EQUAL nonzero counts -- the turns ride the wire in place beside a
///   top-level `system`. Nothing was lifted, so nothing may be removed from
///   the comparison's ingress side.
/// - Any other loss -- the lift takes exactly the leading run, so turns
///   gone in another pattern went to some OTHER transform (or real wire
///   loss) and have to stay a finding. Treating them as a lift is how this
///   normalizer would absorb the class the harness exists to surface.
pub fn system_turns_were_lifted(ingress: &Value, outgoing: &Value) -> bool {
    let leading = leading_system_turns(ingress);
    leading > 0
        && leading_system_turns(outgoing) == 0
        && in_band_system_turns(outgoing) == in_band_system_turns(ingress) - leading
}

/// Drop the leading run of `role: "system"` turns from `.messages`, the
/// ingress-side mirror of the system-turn lift. Immutable: returns a new
/// body.
///
/// A body with no `messages` array rides through unchanged -- this runs
/// over whatever a fixture happens to hold, and a shape mismatch is the
/// diff's finding to report, not this function's to panic on.
fn without_system_turns(body: &Value) -> Value {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return body.clone();
    };
    let kept: Vec<Value> = messages
        .iter()
        .skip(leading_system_turns(body))
        .cloned()
        .collect();
    let mut out = body.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert("messages".to_string(), Value::Array(kept));
    }
    out
}

/// Whether `path` addresses `.messages` or any element beneath it.
fn is_messages_path(path: &str) -> bool {
    path == "messages" || path.starts_with("messages[")
}

/// Whether `path` addresses `.system` or any element beneath it.
fn is_system_path(path: &str) -> bool {
    path == "system" || path.starts_with("system[")
}

/// The marker that identifies a Claude Code billing/attribution system
/// block. The SAME rule the production strips use
/// (`system_filter::is_billing_attribution_block` and
/// `cloak::billing::block_is_billing`): a leading occurrence in the block's
/// `text` after trimming leading whitespace. Never a position in the array,
/// so a client that sends the block second is treated identically.
const BILLING_BLOCK_MARKER: &str = "x-anthropic-billing-header:";

/// Whether a `system[]` element is the billing/attribution block.
fn system_block_is_billing(block: &Value) -> bool {
    block
        .get("text")
        .and_then(Value::as_str)
        .is_some_and(|text| text.trim_start().starts_with(BILLING_BLOCK_MARKER))
}

/// Drop the billing/attribution block from `.system`, the ingress-side
/// mirror of the egress strip. Immutable: returns a new body.
///
/// Passes the body through unchanged when `system` is not an array, when no
/// element carries the marker, and when EVERY element does: a system array
/// that is nothing but the billing block collapses to an ABSENT `system`
/// key upstream, and modelling that here would explain a whole-field drop
/// this entry has never measured.
fn without_billing_system_block(body: &Value) -> Value {
    let Some(blocks) = body.get("system").and_then(Value::as_array) else {
        return body.clone();
    };
    let kept: Vec<Value> = blocks
        .iter()
        .filter(|block| !system_block_is_billing(block))
        .cloned()
        .collect();
    if kept.len() == blocks.len() || kept.is_empty() {
        return body.clone();
    }
    let mut out = body.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert("system".to_string(), Value::Array(kept));
    }
    out
}

/// The marker value auto-cache placement writes, as it serializes.
///
/// `CacheControl::ephemeral_5m()` (`routectl-core`, `cache_control.rs`) is
/// the ONE value both placement sites assign -- the top-level terminal
/// field and `place_front_marker`'s front slot -- and its `ttl` is
/// `Some("5m")`, which serializes as a present key (the field skips
/// serialization only when `None`).
const AUTO_CACHE_TYPE: &str = "ephemeral";
/// The `ttl` [`AUTO_CACHE_TYPE`] rides with. Pinned, not open: see
/// [`is_auto_cache_marker`].
const AUTO_CACHE_TTL: &str = "5m";

/// Whether `value` is EXACTLY the marker auto-cache placement emits.
///
/// The TTL is pinned deliberately, and the earlier open-TTL reading was
/// wrong: `CacheControl::ephemeral_1h` exists in `routectl-core` but no
/// auto-placement site constructs it, so admitting `1h` excused a shape
/// production cannot emit -- a caller marker mistaken for an injection, or
/// a future placement change nobody had to review. An omitted `ttl` is
/// likewise not the emitted shape: `ephemeral_5m()` carries `Some("5m")`.
/// When a premium tier really is auto-emitted, widening this constant is
/// the review moment that change deserves.
fn is_auto_cache_marker(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.get("type").and_then(Value::as_str) == Some(AUTO_CACHE_TYPE)
        && obj.get("ttl").and_then(Value::as_str) == Some(AUTO_CACHE_TTL)
}

/// Most auto-cache markers one request can gain: the front marker plus the
/// top-level terminal one.
///
/// `apply_auto_cache_placement`
/// (`crates/routectl-router/src/router/cache_plan.rs`) writes exactly two
/// slots -- one `place_front_marker` call against a single `FrontSlot`, and
/// one assignment to the top-level `cache_control` -- so a third
/// same-shaped addition on one fixture is not this transform.
const MAX_AUTO_CACHE_MARKERS: usize = 2;

/// Whether `path` is one of the THREE places routectl's auto-cache
/// placement writes a marker, in `diff_all`'s path grammar: the top-level
/// `cache_control` field (the terminal marker), or the `cache_control` leaf
/// of an indexed `system[]` / `tools[]` element (the front marker, whose
/// `FrontSlot` resolves to the last wire-eligible system block else the
/// last custom tool).
///
/// A `cache_control` leaf anywhere else -- inside `messages[]`, inside a
/// tool's caller-authored `input_schema` -- is NOT admitted: auto-placement
/// never writes there, so such a key came from the caller and appears on
/// BOTH sides of the diff rather than as an addition.
fn is_auto_cache_marker_path(path: &str) -> bool {
    if path == "cache_control" {
        return true;
    }
    let Some(parent) = path.strip_suffix(".cache_control") else {
        return false;
    };
    is_indexed_element_of(parent, "system") || is_indexed_element_of(parent, "tools")
}

/// Whether `path` is exactly `<array_key>[<digits>]`.
fn is_indexed_element_of(path: &str, array_key: &str) -> bool {
    let Some(index) = path
        .strip_prefix(array_key)
        .and_then(|rest| rest.strip_prefix('['))
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `expected` is `actual` plus a NON-EMPTY bracketed suffix, e.g.
/// `claude-opus-4-8[1m]` against `claude-opus-4-8`.
///
/// Any bracket content qualifies, not only a context-window marker: no
/// other suffix vocabulary exists on this field today, and pinning the
/// literal `[1m]` would make the caller stale the day a second window
/// ships. What the check does enforce is the ALIAS RELATIONSHIP -- the wire
/// value must be an exact prefix of the ingress value, and the remainder
/// must be a complete bracket pair with something inside it.
fn is_bracketed_alias_of(expected: &str, actual: &str) -> bool {
    let Some(suffix) = expected.strip_prefix(actual) else {
        return false;
    };
    suffix.len() > 2 && suffix.starts_with('[') && suffix.ends_with(']')
}

/// The header name whose value carries the OAuth-bearer credential.
const AUTHORIZATION_HEADER: &str = "authorization";
/// The credential scheme an OAuth-bearer egress presents. Case-insensitive
/// per RFC 7235.
const BEARER_SCHEME: &str = "bearer ";

/// Whether the fixture's OUTGOING request egressed on a bearer credential.
///
/// The evidence survives scrubbing by design: the fixture scrub replaces
/// the credential VALUE and keeps the scheme, so a captured OAuth egress
/// reads `authorization: Bearer [REDACTED]` while an api-key egress carries
/// `x-api-key` and no `authorization` at all. Keyed on the outgoing side,
/// never the ingress: the client's own credential says nothing about which
/// credential routectl re-signed the request with.
///
/// This is a NECESSARY condition for the cloak lane rather than the whole
/// of it -- `is_cloak_lane`
/// (`crates/routectl-providers/src/anthropic_api/client.rs`) additionally
/// requires the `api.anthropic.com` host and a non-forwarded leg, neither
/// of which a scrubbed capture pins (the outgoing `host` header is not
/// recorded, and forwarding is not a fixture field). What it does exclude
/// is the case the hole was about: an api-key fixture, where the transform
/// provably did not run.
fn outgoing_credential_is_bearer(fixture: &Fixture) -> bool {
    fixture
        .outgoing_request_headers
        .iter()
        .any(|(name, value)| {
            name.eq_ignore_ascii_case(AUTHORIZATION_HEADER)
                && value.len() >= BEARER_SCHEME.len()
                && value[..BEARER_SCHEME.len()].eq_ignore_ascii_case(BEARER_SCHEME)
        })
}

/// Whether the fixture's OUTGOING body carries an active thinking type
/// (`enabled` or `adaptive`), the condition under which
/// `clamp_sampling_for_thinking`
/// (`crates/routectl-providers/src/anthropic_api/request.rs`) rewrites a
/// client temperature. Calls `is_active_thinking_type`
/// (`crates/routectl-providers/src/anthropic_api/extras.rs`). Keyed on the
/// wire body, never the ingress: the clamp reads the thinking type that
/// ships, which an override or a strip may have changed from the client's.
fn outgoing_thinking_is_active(fixture: &Fixture) -> bool {
    fixture
        .outgoing_request
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        .is_some_and(routectl_providers::anthropic_api::is_active_thinking_type)
}

/// The single-underscore prefix whose result is DOUBLED rather than
/// prefixed again, mirroring `MCP_SINGLE_PREFIX` in the producer.
const MCP_SINGLE_PREFIX: &str = "mcp_";
/// The canonical double-underscore prefix the producer normalizes to,
/// mirroring `MCP_DOUBLE_PREFIX` in the producer.
const MCP_DOUBLE_PREFIX: &str = "mcp__";

/// The one non-indexed tool-name path the producer walks.
const TOOL_CHOICE_NAME_PATH: &str = "tool_choice.name";

/// The canonical `mcp__` form of a tool name, or `None` when the producer
/// leaves the name alone (it already starts with `mcp__`, and such a name
/// records no reverse entry either). A single name's view: the producer also
/// keeps a builtin's name, cuts a form over the length limit, and numbers a
/// form another name holds.
///
/// Replicates all three cases of `renamed_to_mcp`
/// (`crates/routectl-providers/src/anthropic_api/cloak/tool_rename.rs`):
/// already-`mcp__` is unchanged, a single-underscore `mcp_x` becomes
/// `mcp__x` rather than `mcp__mcp_x`, and any other name is prefixed.
fn canonical_mcp_rename(name: &str) -> Option<String> {
    if name.starts_with(MCP_DOUBLE_PREFIX) {
        return None;
    }
    if let Some(suffix) = name.strip_prefix(MCP_SINGLE_PREFIX) {
        return Some(format!("{MCP_DOUBLE_PREFIX}{suffix}"));
    }
    Some(format!("{MCP_DOUBLE_PREFIX}{name}"))
}

/// Whether the wire value is EXACTLY what the producer would have written
/// for the ingress value.
///
/// Never `actual.starts_with("mcp__")`: that admits a truncation
/// (`mcp__Rea`), a cross-tool substitution (`mcp__Foo` where the ingress
/// said `Bar`), a doubled prefix (`mcp__mcp_x`), and a rewrite of a name
/// the producer would have left alone -- i.e. exactly the tool-name
/// tampering conservation exists to catch.
fn is_canonical_mcp_rename(divergence: &Divergence) -> bool {
    let (Some(wire), Some(ingress)) = (
        divergence.actual().and_then(Value::as_str),
        divergence.expected().and_then(Value::as_str),
    ) else {
        return false;
    };
    canonical_mcp_rename(ingress).is_some_and(|renamed| renamed == wire)
}

/// Whether `path` is exactly `messages[<digits>].content[<digits>]`.
fn is_message_content_element(path: &str) -> bool {
    let Some((message, part)) = path.split_once('.') else {
        return false;
    };
    is_indexed_element_of(message, "messages") && is_indexed_element_of(part, "content")
}

/// Whether `path` is exactly
/// `messages[<digits>].content[<digits>].content[<digits>]`, the nested
/// `tool_result.content[]` level.
fn is_nested_content_element(path: &str) -> bool {
    let Some((outer, inner)) = path.rsplit_once('.') else {
        return false;
    };
    is_message_content_element(outer) && is_indexed_element_of(inner, "content")
}

/// Whether `path` is EXACTLY one of the five tool-name paths the producer
/// walks. Each shape is matched by equality on every segment, never by
/// suffix: a `.name` under any `tools` subtree at any depth would reach
/// into a namespace container's nested `tools[]` and mask an ingress-side
/// defect that must stay findable.
fn is_tool_name_path(path: &str) -> bool {
    if path == TOOL_CHOICE_NAME_PATH {
        return true;
    }
    if let Some(parent) = path.strip_suffix(".name")
        && (is_indexed_element_of(parent, "tools") || is_message_content_element(parent))
    {
        return true;
    }
    if let Some(parent) = path.strip_suffix(".tool_name")
        && (is_message_content_element(parent) || is_nested_content_element(parent))
    {
        return true;
    }
    false
}

/// Why a fixture's tool IDENTITY did not survive the rename, as the
/// fixture-level check reports it. The variants carry the colliding names
/// for a caller that inspects them, but `Display` renders the class and
/// counts only: a captured tool name is client-declared and can name the
/// operator's own MCP servers and tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolIdentityError {
    /// The `tools[]` arrays are different lengths, so no index-aligned
    /// pairing exists at all.
    Cardinality {
        /// Names on the ingress side.
        ingress: usize,
        /// Names on the wire side.
        wire: usize,
    },
    /// Two or more distinct ingress names landed on ONE wire name, so the
    /// rename was not injective and the reverse map is ambiguous.
    Collision {
        /// The wire name more than one ingress name resolved to.
        wire: String,
        /// The colliding ingress names, sorted.
        ingress: Vec<String>,
    },
}

impl std::fmt::Display for ToolIdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cardinality { ingress, wire } => write!(
                f,
                "the tools[] array carries {ingress} name(s) on ingress and {wire} on the \
                 wire; the rename is prefix-only and changes no array length"
            ),
            Self::Collision { ingress, .. } => write!(
                f,
                "{} distinct ingress tool names resolve to one wire name; every \
                 individual rename is prefix-valid but tool identity collapsed and the \
                 reverse map is ambiguous",
                ingress.len()
            ),
        }
    }
}

impl std::error::Error for ToolIdentityError {}

/// The `tools[].name` values a body declares, in array order. A tool
/// object with no string `name` contributes nothing -- the producer skips
/// such an entry too, and a shape mismatch is the diff's finding.
fn declared_tool_names(body: &Value) -> Vec<&str> {
    body.get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("name").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a fixture's tool identity survived the rename: the `tools[]`
/// arrays are the same length, and the index-aligned ingress -> wire name
/// mapping is INJECTIVE.
///
/// The hole this closes, and the reason the matcher alone is not enough: a
/// [`Transform::Matcher`] receives ONE [`Divergence`], so it cannot see
/// that two source names collapsed onto one wire name (`x` and `mcp_x`
/// both canonicalize to `mcp__x`). Every individual divergence is then
/// prefix-valid and the matcher passes while tool IDENTITY collapsed.
///
/// Scoped to `tools[]` deliberately: that array is where tool identity is
/// DECLARED, and both properties are derivable from the two bodies the
/// harness already holds. Widening it to re-derive which message-history
/// references belong to which declaration would make the harness
/// re-implement the producer's classification, which the checked relation
/// already narrows.
pub fn tool_identity_preserved(ingress: &Value, outgoing: &Value) -> Result<(), ToolIdentityError> {
    let ingress_names = declared_tool_names(ingress);
    let wire_names = declared_tool_names(outgoing);
    if ingress_names.len() != wire_names.len() {
        return Err(ToolIdentityError::Cardinality {
            ingress: ingress_names.len(),
            wire: wire_names.len(),
        });
    }
    let mut sources: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (from, to) in ingress_names.iter().zip(&wire_names) {
        let entry = sources.entry(to).or_default();
        if !entry.contains(from) {
            entry.push(from);
        }
    }
    for (wire, mut ingress) in sources {
        if ingress.len() > 1 {
            ingress.sort_unstable();
            return Err(ToolIdentityError::Collision {
                wire: wire.to_string(),
                ingress: ingress.into_iter().map(str::to_string).collect(),
            });
        }
    }
    Ok(())
}

/// The id of the entry whose fixture-level companion check is
/// [`tool_identity_preserved`]. Named once so the entry and the check
/// that backs it cannot drift apart.
pub const MCP_TOOL_RENAME_ID: &str = "mcp-tool-name-prefixed";

/// The exception entries on [`ANTHROPIC_FIDELITY_LANE`].
///
/// Every `reason` below was re-confirmed by reading the named symbol in
/// current code; `site_symbol` records which one.
static ANTHROPIC_FIDELITY_EXCEPTIONS: [Exception; 8] = [
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: "system-turn-lift",
        reason: "The leading run of ingress `role: \"system\"` turns is lifted out of \
                 `messages[]` into the wire `system` field, so `.messages` shrinks and every \
                 later element shifts index. Confirmed at `lift_legacy_system_stripped` \
                 (crates/routectl-providers/src/anthropic_api/system.rs), which joins the \
                 Role::System texts (dropping billing/attribution blocks per text part) and \
                 runs in the shared Anthropic request assembly on the leading run only. On this \
                 lane that holds only when no canonical `system` survives (absent, blank, or \
                 only the billing block), and every later system turn rides in place; the same \
                 holds on Bedrock Invoke. \
                 Length-changing, hence a NORMALIZER: \
                 whitelisting it per index would have to cover essentially the whole message \
                 array. Reachability caveat, re-derive before trusting it: beside a canonical \
                 `system` the turns ride the wire in place and removing them from the ingress \
                 side would INTRODUCE a misalignment. That is why the rewrite is selected PER \
                 PAIR by `system_turns_were_lifted` rather than per lane: it is consulted only \
                 when the wire lost exactly the ingress's leading system turns.",
        site_symbol: "lift_legacy_system_stripped",
        site_path: "crates/routectl-providers/src/anthropic_api/system.rs",
        path_predicate: is_messages_path,
        applies_to: None,
        max_per_fixture: None,
        transform: Transform::Normalizer(without_system_turns),
        matched: AtomicUsize::new(0),
    },
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: "thinking-temperature-clamp",
        reason: "`.temperature` the client sent appears on the wire as the float `1.0`, on a \
                 wire body whose `thinking.type` is `enabled` or `adaptive`. Confirmed at \
                 `clamp_sampling_for_thinking` \
                 (crates/routectl-providers/src/anthropic_api/request.rs), which rewrites a \
                 client temperature to `1.0f64` only while the EMITTED thinking type is active, \
                 since Anthropic accepts no other value then, and drops `top_p` under active \
                 thinking. The clamp follows the type actually sent, so this entry carries an \
                 `applies_to` FIXTURE gate (`outgoing_thinking_is_active`) that reads the \
                 captured OUTGOING body, never the ingress: a `1.0` on a fixture whose wire \
                 thinking is absent, `disabled`, or any other type was not clamped and stays a \
                 finding. The wire value must be a JSON float: the clamp writes `1.0`, so an \
                 integer `1` came from somewhere else. It never ADDS a temperature: a request \
                 with no client temperature ships none, so an ADDED `1.0` is not this \
                 transform and stays a finding. A client `null` is no temperature either, so \
                 the client side must be numeric. The client's original value is deliberately \
                 NOT pinned: the clamp rewrites whatever the caller sent. In-place value \
                 change, hence a MATCHER.",
        site_symbol: "clamp_sampling_for_thinking",
        site_path: "crates/routectl-providers/src/anthropic_api/request.rs",
        path_predicate: |path| path == "temperature",
        applies_to: Some(outgoing_thinking_is_active),
        max_per_fixture: None,
        transform: Transform::Matcher(|divergence| {
            divergence.kind == DivergenceKind::Changed
                && divergence
                    .actual()
                    .filter(|wire| wire.is_f64())
                    .and_then(Value::as_f64)
                    == Some(1.0)
                && divergence.expected().and_then(Value::as_f64).is_some()
        }),
        matched: AtomicUsize::new(0),
    },
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: "model-alias-suffix-resolved",
        reason: "`.model` on the wire is the operator-configured upstream id while the \
                 ingress body carried the client's alias, which may end in a bracketed \
                 context-window suffix (e.g. `claude-opus-4-8[1m]` -> `claude-opus-4-8`). \
                 Confirmed at the `attempt_req.model = target.upstream` assignment inside \
                 `run_walk` (crates/routectl-router/src/router/dispatch_loop.rs), which runs \
                 for every non-forwarded target on both the completion and streaming \
                 surfaces. NOTE the citation is weaker than the other three: `run_walk` is a \
                 long dispatch method rather than a single-purpose transform, so its symbol \
                 surviving proves only that dispatch still exists, not that this assignment \
                 does. There is no narrower symbol to name -- no function strips the bracketed \
                 suffix, because the suffix is simply part of an alias that resolves to a bare \
                 upstream id. The predicate is what carries the precision here: it admits only \
                 an ingress value equal to the wire value plus a bracketed suffix, so a model \
                 divergence of another shape stays a finding. A bracketed suffix other than a \
                 context-window marker would also be admitted; no other suffix vocabulary \
                 exists on this field today, and narrowing to a literal `[1m]` would make the \
                 entry stale the day a second window ships. A forwarded target keeps the \
                 client's model verbatim and produces no divergence here at all.",
        site_symbol: "run_walk",
        site_path: "crates/routectl-router/src/router/dispatch_loop.rs",
        path_predicate: |path| path == "model",
        applies_to: None,
        max_per_fixture: None,
        transform: Transform::Matcher(|divergence| {
            divergence.kind == DivergenceKind::Changed
                && match (
                    divergence.actual().and_then(Value::as_str),
                    divergence.expected().and_then(Value::as_str),
                ) {
                    (Some(wire), Some(ingress)) => is_bracketed_alias_of(ingress, wire),
                    _ => false,
                }
        }),
        matched: AtomicUsize::new(0),
    },
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: "disabled-thinking-dropped",
        reason: "The ingress sent `thinking: {\"type\": \"disabled\"}` and the wire body \
                 carries no `thinking` key at all; `max_tokens` is untouched. The one site \
                 that still produces this shape is the context-management cache-miss soft-fail \
                 inside \
                 `normalize_deferring_format_key_warn` \
                 (crates/routectl-providers/src/anthropic_api/request.rs), which removes the \
                 whole `thinking` key whenever a `clear_thinking` cache miss left history \
                 without the thinking blocks the body would demand. It tests only for the \
                 key's presence, so a `disabled` config is dropped along with an active one. \
                 The forced-tool_choice strip no longer produces this shape: it removes only \
                 `enabled` and `adaptive`. Captures taken before that strip was narrowed may \
                 show it as the source; the bodies are data, so the entry explains them the \
                 same way. NOTE the citation is weaker than a single-purpose \
                 transform: `normalize_deferring_format_key_warn` is the whole body assembly, \
                 so its symbol surviving proves only that assembly still exists, not that the \
                 soft-fail does; no narrower symbol names that inline branch. Narrowed to the \
                 `disabled` form deliberately: that config spends no reasoning budget, so its \
                 loss carries no content, whereas an ACTIVE thinking config vanishing from the \
                 wire is a real fidelity loss and must keep surfacing. The divergence path is \
                 `thinking`, not `thinking.type` -- a wholesale key drop is reported at the \
                 key itself.",
        site_symbol: "normalize_deferring_format_key_warn",
        site_path: "crates/routectl-providers/src/anthropic_api/request.rs",
        path_predicate: |path| path == "thinking",
        applies_to: None,
        max_per_fixture: None,
        transform: Transform::Matcher(|divergence| {
            divergence.kind == DivergenceKind::Removed
                && divergence.expected().and_then(|v| v.get("type"))
                    == Some(&Value::String("disabled".to_string()))
        }),
        matched: AtomicUsize::new(0),
    },
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: "billing-system-block-stripped",
        reason: "The ingress `system[]` carries the Claude Code billing/attribution block (a \
                 block whose `text` starts with the `x-anthropic-billing-header:` marker after \
                 trimming leading whitespace) and the wire `system[]` does not, so the array \
                 shrinks and every later block shifts index. Confirmed at \
                 `strip_billing_attribution` \
                 (crates/routectl-providers/src/system_filter.rs), which drops the marked \
                 block from the canonical `SystemContent` and is called unconditionally from \
                 the anthropic-api request assembly (`request.rs`) -- an anthropic-api \
                 provider can be pointed at a third-party host where the OAuth cloak never \
                 fires, so the strip runs on the always-on normalize path. The OAuth cloak \
                 repeats it on the assembled JSON body at `strip_billing_block` \
                 (crates/routectl-providers/src/anthropic_api/cloak/billing.rs), keyed on the \
                 SAME leading marker, so either path produces this shape. Identified by the \
                 marker, never by position: both production predicates test the block's own \
                 text, so a client that sends the block second is stripped identically. \
                 Length-changing, hence a NORMALIZER: the shift reports a divergence at every \
                 later system index plus a membership divergence at the tail, and an entry \
                 broad enough to whitelist that would cover the whole system array -- which \
                 on this lane is most of the prompt. It carries NO `applies_to` fixture gate, \
                 deliberately and re-verified: the `request.rs` call is on the always-run \
                 normalize path, unconditional on the credential, so the strip fires for an \
                 api-key egress exactly as for an OAuth one and scoping it to a Bearer capture \
                 would leave a real api-key fixture unadjudicable. Deliberately NOT the non-CC system \
                 reduction: `relocate_client_system` \
                 (crates/routectl-providers/src/anthropic_api/cloak/identity.rs) also reshapes \
                 `system[]`, but only for a non-Claude-Code client, and it MOVES content into \
                 the first user message rather than dropping the billing block. This entry \
                 models only the billing removal, so a relocation keeps surfacing.",
        site_symbol: "strip_billing_attribution",
        site_path: "crates/routectl-providers/src/system_filter.rs",
        path_predicate: is_system_path,
        applies_to: None,
        max_per_fixture: None,
        transform: Transform::Normalizer(without_billing_system_block),
        matched: AtomicUsize::new(0),
    },
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: "auto-cache-breakpoint-injected",
        reason: "An ephemeral `cache_control` marker appears on the wire that the client never \
                 sent: the top-level field (the TERMINAL marker) and/or the `cache_control` \
                 leaf of the last wire-eligible `system[]` block, else the last custom tool \
                 (the FRONT marker). Confirmed at `apply_auto_cache_placement` \
                 (crates/routectl-router/src/router/cache_plan.rs), which assigns \
                 `CacheControl::ephemeral_5m()` to the top-level field and places the front \
                 marker through `place_front_marker` in the same file, both on a throwaway \
                 per-attempt clone that is committed only once the full breakpoint sequence \
                 validates. Injection is withheld entirely when the caller supplied any \
                 breakpoint of its own, which is why this shows up as an ADDITION and never as \
                 a rewrite of a caller marker. The value constraint is the EXACT emitted shape, \
                 `type == \"ephemeral\"` AND `ttl == \"5m\"`: both placement sites assign \
                 `CacheControl::ephemeral_5m()`, whose `ttl` is `Some(\"5m\")` and therefore \
                 serializes as a present key, so an omitted TTL and the `1h` premium tier -- \
                 `CacheControl::ephemeral_1h` exists in routectl-core but no auto-placement \
                 site constructs it -- are shapes production cannot emit and must keep \
                 surfacing. Widening the pin when a premium tier really is auto-emitted is the \
                 review moment that change deserves. The path predicate admits ONLY the three \
                 places placement writes -- the top-level \
                 field and a `cache_control` leaf directly under an indexed `system[]` / \
                 `tools[]` element -- so a `cache_control` key appearing anywhere else (inside \
                 `messages[]`, inside a tool's caller-authored `input_schema`) stays a \
                 finding. CARDINALITY is bounded per fixture rather than left to the matcher: \
                 placement emits at most one front marker plus the top-level one, so \
                 `max_per_fixture` caps the entry at two and a third same-shaped addition \
                 stays unexplained -- a matcher sees one divergence at a time and cannot count. \
                 In-place addition that moves no positions, hence a MATCHER.",
        site_symbol: "apply_auto_cache_placement",
        site_path: "crates/routectl-router/src/router/cache_plan.rs",
        path_predicate: is_auto_cache_marker_path,
        applies_to: None,
        max_per_fixture: Some(MAX_AUTO_CACHE_MARKERS),
        transform: Transform::Matcher(|divergence| {
            divergence.kind == DivergenceKind::Added
                && divergence.actual().is_some_and(is_auto_cache_marker)
        }),
        matched: AtomicUsize::new(0),
    },
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: "oauth-sampling-stripped",
        reason: "The ingress carried a top-level `temperature` and/or `top_p` and the wire body \
                 carries neither. Confirmed at `normalize_claude_sampling` \
                 (crates/routectl-providers/src/anthropic_api/extras.rs), which removes BOTH \
                 keys from the FINAL outbound body and emits one contents-free WARN naming the \
                 keys it dropped: Anthropic's OAuth seat on api.anthropic.com 400s a \
                 `/v1/messages` body carrying either. It is the last word on the JSON -- called \
                 after `cloak_body` and before the outgoing-body trace -- so no later pass \
                 re-introduces a stripped key. Gated on the CREDENTIAL LANE, not on the cloak \
                 state: `is_cloak_lane` \
                 (crates/routectl-providers/src/anthropic_api/client.rs) is OauthBearer auth \
                 plus an api.anthropic.com host plus a non-forwarded leg, and the off-lane \
                 preservation is pinned by the provider's own tests. That gate is invisible to \
                 a divergence, so this entry carries an `applies_to` FIXTURE gate \
                 (`outgoing_credential_is_bearer`) and is consulted only for a capture whose \
                 OUTGOING headers present a `Bearer` credential -- the scheme survives \
                 scrubbing while the value does not. Without it the entry excused a dropped \
                 `temperature` on every fixture of the lane, including an api-key or forwarded \
                 capture where the strip provably never ran and the loss is real. The gate is \
                 NECESSARY rather than sufficient: a scrubbed capture pins no outgoing host and \
                 no forwarding flag, so those two conditions stay unverifiable here. Both keys \
                 are admitted deliberately -- the production \
                 strip removes the pair, so a predicate naming `temperature` alone would leave \
                 the same hole open for the first fixture that sends `top_p`. The removed VALUE \
                 is deliberately NOT pinned: the strip is unconditional on this lane and drops \
                 whatever the caller, the thinking clamp, or a `provider_extras` smuggle put \
                 there, so pinning a value would fail to explain the identical transform on the \
                 next capture that happens to send a different one. Distinct from \
                 `thinking-temperature-clamp` and deliberately a separate entry: that one is a \
                 CHANGED value -- the client's temperature rewritten to `1.0` at \
                 request-assembly time -- while this is a REMOVED key, a value the wire LOSES \
                 at the egress boundary. Different shape, different site, and on this lane the \
                 two compose (the clamp rewrites to `1.0`, then this strips it), which is why \
                 one entry could not cover both. In-place key removal that moves no positions, hence a MATCHER.",
        site_symbol: "normalize_claude_sampling",
        site_path: "crates/routectl-providers/src/anthropic_api/extras.rs",
        path_predicate: |path| path == "temperature" || path == "top_p",
        applies_to: Some(outgoing_credential_is_bearer),
        max_per_fixture: None,
        transform: Transform::Matcher(|divergence| divergence.kind == DivergenceKind::Removed),
        matched: AtomicUsize::new(0),
    },
    Exception {
        lane: ANTHROPIC_FIDELITY_LANE,
        id: MCP_TOOL_RENAME_ID,
        reason: "A tool NAME on the wire is the ingress name prefixed with `mcp__`. Confirmed at \
                 `normalize_tool_names_to_mcp` \
                 (crates/routectl-providers/src/anthropic_api/cloak/tool_rename.rs), which is \
                 always-on for the OAuth cloak lane. WHY THE REWRITE EXISTS, quoted from that \
                 function's own doc comment so a reader of a firing exception does not have to go \
                 find it: \"A non-Claude-Code request whose tool SET contains enough non-`mcp__` \
                 names is diverted to the extra-usage billing lane; prefixing every such name with \
                 `mcp__` keeps the request in the subscription lane.\" So this is a BILLING \
                 CLASSIFIER accommodation, not a naming preference. The five paths the producer \
                 walks, VERBATIM from its doc comment -- `tools[].name`, `tool_choice.name` (when \
                 `tool_choice.type == \"tool\"`), `messages[].content[]` `tool_use` `.name`, \
                 `messages[].content[]` `tool_reference` `.tool_name`, and nested \
                 `tool_result.content[]` `tool_reference` `.tool_name` -- and each is matched as an \
                 EXACT shape, never by suffix: a predicate admitting any `.name` under any `tools` \
                 subtree at any depth would reach into a namespace container's nested `tools[]` \
                 and could mask the ingress-side unwrap defect this very capture is the first \
                 evidence for. RE-DERIVE THE FIVE SHAPES FROM THE PRODUCER'S WALK whenever that \
                 walk changes: the site-symbol weld pins only that the named symbol exists in the \
                 cited file, not the path set, and a predicate BROADER than the producer silently \
                 excuses an untouched path (the narrow direction fails loud instead). The value \
                 constraint is the EXACT canonical relation `actual == renamed_to_mcp(ingress)`, \
                 replicating all three producer cases: an already-`mcp__` name is UNCHANGED (and \
                 records no reverse entry), a single-underscore `mcp_x` becomes `mcp__x` and NOT \
                 `mcp__mcp_x`, and any bare name is prefixed. `actual.starts_with(\"mcp__\")` is \
                 refused: it would admit a truncation, a cross-tool substitution (`mcp__Foo` where \
                 the client said `Bar`), the doubling done wrong, and a rewrite of a name the \
                 producer would have left alone -- exactly the tool-name tampering conservation \
                 exists to catch. Same discipline as the model entry's `is_bracketed_alias_of`: \
                 admit only the shape the transform produces. Gated on the CREDENTIAL via \
                 `applies_to` (`outgoing_credential_is_bearer`), mirroring \
                 `oauth-sampling-stripped`, because a Matcher receives only a `Divergence` and the \
                 gate cannot live in it: ungated, this entry would permit a tool-name rewrite on a \
                 lane where the transform provably did not run, whereas gated-too-narrow fails \
                 loud and is fixed by widening one line. THAT GATE IS NECESSARY, NOT SUFFICIENT: \
                 `is_cloak_lane` (crates/routectl-providers/src/anthropic_api/client.rs) also \
                 requires the api.anthropic.com host and a non-forwarded leg, and a scrubbed \
                 capture pins neither, so those two conditions stay unverifiable here. \
                 `max_per_fixture` is None deliberately: there is no production ceiling to \
                 express, so any number would be a corpus fact wearing a transform's clothes. NO \
                 reverse-direction arm: the reverse map touches the RESPONSE and this harness \
                 compares request bodies only, so an arm for it would claim coverage that does not \
                 exist. What this matcher CANNOT see is a COLLISION -- two ingress names \
                 canonicalizing onto one wire name, where every individual divergence is \
                 prefix-valid while tool identity collapsed -- because it receives one divergence \
                 at a time; `tool_identity_preserved` closes that at FIXTURE level with an \
                 injectivity plus cardinality check over the two bodies. The producer gives a \
                 name whose `mcp__` form is taken a numbered one (`mcp__x_2`). This entry refuses \
                 that on purpose: one divergence cannot show that the plain form was taken, and \
                 admitting any number would excuse a cross-tool substitution, so a capture that \
                 collides goes red here and needs a check over the whole tools array. A form cut to \
                 the upstream's length limit is refused too, as a truncation. The producer \
                 keeps an Anthropic builtin's name, which the matcher cannot tell from a client \
                 tool's, so it would admit a rewrite of one. Recorded because it will \
                 fire later: `sort_custom_tools_by_name` \
                 (crates/routectl-providers/src/anthropic_api/cloak/tool_sort.rs) is the \
                 position-moving sibling on the same array and is NORMALIZER-shaped; when it \
                 fires, THIS entry goes red because index-aligned pairs stop being prefix pairs, \
                 and that is the correct failure -- do NOT widen this entry to absorb it. In-place \
                 value change that moves no positions, hence a MATCHER.",
        site_symbol: "normalize_tool_names_to_mcp",
        site_path: "crates/routectl-providers/src/anthropic_api/cloak/tool_rename.rs",
        path_predicate: is_tool_name_path,
        applies_to: Some(outgoing_credential_is_bearer),
        max_per_fixture: None,
        transform: Transform::Matcher(|divergence| {
            divergence.kind == DivergenceKind::Changed && is_canonical_mcp_rename(divergence)
        }),
        matched: AtomicUsize::new(0),
    },
];

/// THE lock that serializes every reader of a per-exception counter DELTA.
///
/// The counters are process-global statics that only ever increase, so a
/// zero-match gate has to read the delta across its own walk -- and that
/// delta is attributable only while nothing else is incrementing them.
/// Cargo runs the tests of one binary on several threads, so both a
/// conservation walk AND a unit test that calls `Exception::matches`
/// directly must hold THIS lock, not one lock each: two locks serialize
/// each side against itself and leave the two sides racing, which reads as
/// a doubled delta and passes or fails by timing.
pub static COUNTER_DELTA_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Every exception entry, across all lanes.
pub fn all_exceptions() -> &'static [Exception] {
    &ANTHROPIC_FIDELITY_EXCEPTIONS
}

/// Whether the mcp tool-rename entry is what explained any of `explained`
/// for this fixture, i.e. whether [`tool_identity_preserved`] is owed on it.
///
/// Reads the entry's PATH PREDICATE and its eligibility gate and never its
/// [`Transform::Matcher`]: the divergences handed in were already
/// adjudicated, so re-running the matcher would count every hit twice and a
/// too-broad entry would read as a well-exercised one.
pub fn mcp_tool_rename_explained(fixture: &Fixture, explained: &[&Divergence]) -> bool {
    let Some(entry) = all_exceptions()
        .iter()
        .find(|entry| entry.id == MCP_TOOL_RENAME_ID)
    else {
        return false;
    };
    entry.eligible_for(fixture) && explained.iter().any(|d| (entry.path_predicate)(d.path()))
}

/// The entries claimed for `lane`.
pub fn exceptions_for_lane(lane: &LaneKey) -> Vec<&'static Exception> {
    all_exceptions()
        .iter()
        .filter(|entry| &entry.lane == lane)
        .collect()
}

/// Apply every normalizer registered for `lane` to an ingress body, in
/// table order, and return the body to pass as `expected`. Each
/// application that changed something counts against its entry.
///
/// For a caller that holds only ONE body. A corpus walk holds both and
/// uses [`normalize_ingress_for_pair`], which additionally decides whether
/// the system-turn lift actually happened for this capture -- the same
/// weaker-form / fixture-aware-form split as [`unexplained`] vs
/// [`unexplained_for_fixture`], and for the same reason: this form applies
/// `system-turn-lift`'s rewrite unconditionally, which on a pair whose
/// turns rode the wire in place MANUFACTURES a misalignment that was never
/// transmitted.
pub fn normalize_ingress_for_lane(lane: &LaneKey, ingress: &Value) -> Value {
    fold_normalizers(&exceptions_for_lane(lane), ingress)
}

/// Apply the normalizers registered for `lane` that this fixture PAIR
/// evidences, and return the body to pass as `expected`.
///
/// `system-turn-lift` is length-changing on `.messages` and is the one
/// entry whose applicability a single body cannot settle: whether the
/// production lift ran is a property of the PAIR (see
/// [`system_turns_were_lifted`]). Beside a top-level `system` the turns
/// ride the wire in place, and rewriting the ingress side then
/// injects a misalignment the wire never carried -- inflating a handful of
/// real differences into one per surviving index. So the entry is consulted
/// only when the pair evidences a lift; where it does fire, its rewrite and
/// its hit counting are exactly as before.
pub fn normalize_ingress_for_pair(lane: &LaneKey, ingress: &Value, outgoing: &Value) -> Value {
    let lifted = system_turns_were_lifted(ingress, outgoing);
    let eligible: Vec<&'static Exception> = exceptions_for_lane(lane)
        .into_iter()
        .filter(|entry| lifted || entry.id != SYSTEM_TURN_LIFT_ID)
        .collect();
    fold_normalizers(&eligible, ingress)
}

/// The shared fold: apply each entry's pre-diff rewrite in table order.
/// Order matters -- the two normalizers touch different subtrees today,
/// but a future pair that touch one must compose deterministically.
fn fold_normalizers(entries: &[&'static Exception], ingress: &Value) -> Value {
    entries.iter().fold(ingress.clone(), |body, entry| {
        entry.normalize(&body).unwrap_or(body)
    })
}

/// The divergences on `lane` that no exception explains, with every entry
/// on the lane considered eligible.
///
/// For a caller that holds NO fixture. A caller that does hold one uses
/// [`unexplained_for_fixture`], which additionally consults each entry's
/// [`Exception::applies_to`] gate -- a fixture-gated entry is
/// unconditionally eligible here, so this form is strictly the weaker
/// adjudication and is never the one a corpus walk wants.
pub fn unexplained<'a>(lane: &LaneKey, divergences: &'a [Divergence]) -> Vec<&'a Divergence> {
    residual(&exceptions_for_lane(lane), divergences)
}

/// The divergences on `lane` that no exception explains FOR THIS FIXTURE.
///
/// The fixture-aware form, and the one a corpus walk uses: an entry whose
/// [`Exception::applies_to`] gate rejects the fixture is not consulted at
/// all, so a transform that could not have run for this capture cannot
/// excuse the shape it would have produced.
pub fn unexplained_for_fixture<'a>(
    lane: &LaneKey,
    fixture: &Fixture,
    divergences: &'a [Divergence],
) -> Vec<&'a Divergence> {
    let eligible: Vec<&'static Exception> = exceptions_for_lane(lane)
        .into_iter()
        .filter(|entry| entry.eligible_for(fixture))
        .collect();
    residual(&eligible, divergences)
}

/// The shared adjudication: which of `divergences` no entry of `entries`
/// explains, enforcing each entry's [`Exception::max_per_fixture`] bound
/// across this ONE call.
///
/// Counting happens inside [`Exception::matches`], so the bound is checked
/// BEFORE the entry is consulted: a match past the bound must neither
/// excuse the divergence nor inflate the entry's hit count, or a
/// too-broad matcher reads as a well-exercised one.
fn residual<'a>(
    entries: &[&'static Exception],
    divergences: &'a [Divergence],
) -> Vec<&'a Divergence> {
    let mut used = vec![0usize; entries.len()];
    divergences
        .iter()
        .filter(|divergence| {
            !entries.iter().enumerate().any(|(idx, entry)| {
                if entry.max_per_fixture.is_some_and(|max| used[idx] >= max) {
                    return false;
                }
                let matched = entry.matches(divergence);
                if matched {
                    used[idx] += 1;
                }
                matched
            })
        })
        .collect()
}

// ---------------------------------------------------------------------
// Symbol resolution
// ---------------------------------------------------------------------

/// Why a `site_symbol` / `site_path` citation failed to resolve. Each
/// variant is a distinct drift mode, so a failure says what to do next
/// rather than only that something is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolError {
    /// The workspace root could not be located, or it holds no `.rs` files
    /// at all. Distinct from every other variant on purpose: an empty
    /// search corpus makes a "symbol is absent" answer VACUOUSLY true, so
    /// it must never be reported as a clean negative.
    SearchTreeUnavailable(String),
    /// The cited file does not exist or could not be read.
    SitePathUnreadable(String),
    /// The file exists but defines no such function.
    SymbolNotInSitePath {
        /// The symbol that was looked for.
        symbol: String,
        /// The file it was expected in.
        site_path: String,
    },
    /// The file defines the symbol more than once, so the citation does not
    /// name one site.
    SymbolAmbiguousInSitePath {
        /// The symbol that was looked for.
        symbol: String,
        /// The file it was found in.
        site_path: String,
        /// How many definitions were found.
        count: usize,
    },
}

impl std::fmt::Display for SymbolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SearchTreeUnavailable(detail) => write!(
                f,
                "cannot search the workspace for symbol citations: {detail}. \
                 A negative result would be vacuous, so this is a hard failure"
            ),
            Self::SitePathUnreadable(path) => {
                write!(f, "cited site path `{path}` cannot be read")
            }
            Self::SymbolNotInSitePath { symbol, site_path } => write!(
                f,
                "`{site_path}` defines no `fn {symbol}`; the transform was renamed, \
                 moved, or deleted -- re-derive the citation"
            ),
            Self::SymbolAmbiguousInSitePath {
                symbol,
                site_path,
                count,
            } => write!(
                f,
                "`{site_path}` defines `fn {symbol}` {count} times; the citation \
                 does not name a single site"
            ),
        }
    }
}

impl std::error::Error for SymbolError {}

/// Resolve a `(symbol, site_path)` citation: the named file must define the
/// named function EXACTLY once.
///
/// Pinning the file is what makes the check falsifiable against DRIFT. A
/// search-the-whole-tree-for-the-symbol version passes on a homonym --
/// `ensure_min_tool_result_content` is defined in both the
/// anthropic-api and the Bedrock-Converse egress -- so deleting the cited
/// one would leave the check green, satisfied by an unrelated lane's
/// function. It also passes on a symbol that survives only as a test
/// helper, since the workspace tree includes test modules (this very file
/// among them).
///
/// WHAT THIS DOES AND DOES NOT PROVE. It proves that a function of this
/// name is defined in the cited file, which catches the realistic drift:
/// the transform renamed or moved with its call sites updated (an outright
/// deletion is caught earlier, by the compiler, at those call sites). It
/// does NOT prove the cited file belongs to the lane the entry claims --
/// repointing an entry's `site_path` at another lane's file that happens to
/// define the same symbol still resolves. That is a deliberate rewrite
/// rather than a drift mode, so it is accepted rather than closed;
/// asserting the cited path's lane against the entry's own `lane.egress`
/// would be more machinery than the risk earns.
///
/// Failing when the search tree is unavailable is deliberate: an empty
/// corpus makes "not found" true for free, which is exactly how a paired
/// negative control passes without proving anything.
pub fn resolve_site_symbol(symbol: &str, site_path: &str) -> Result<(), SymbolError> {
    let root = workspace_root()?;
    let full = root.join(site_path);
    let text = std::fs::read_to_string(&full)
        .map_err(|_| SymbolError::SitePathUnreadable(site_path.to_string()))?;
    match count_fn_definitions(&text, symbol) {
        1 => Ok(()),
        0 => Err(SymbolError::SymbolNotInSitePath {
            symbol: symbol.to_string(),
            site_path: site_path.to_string(),
        }),
        count => Err(SymbolError::SymbolAmbiguousInSitePath {
            symbol: symbol.to_string(),
            site_path: site_path.to_string(),
            count,
        }),
    }
}

/// How many times `text` defines `fn <symbol>`. Counts both the plain and
/// the generic form (`fn f(` / `fn f<`).
pub fn count_fn_definitions(text: &str, symbol: &str) -> usize {
    [format!("fn {symbol}("), format!("fn {symbol}<")]
        .iter()
        .map(|needle| text.matches(needle.as_str()).count())
        .sum()
}

/// The workspace root, verified to exist and to actually contain the
/// `crates/` tree. Canonicalized so the `..` hops cannot silently resolve
/// to nothing.
pub fn workspace_root() -> Result<std::path::PathBuf, SymbolError> {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("..").join("..");
    let root = root.canonicalize().map_err(|e| {
        SymbolError::SearchTreeUnavailable(format!("{} does not resolve: {e}", root.display()))
    })?;
    let crates_dir = root.join("crates");
    if !crates_dir.is_dir() {
        return Err(SymbolError::SearchTreeUnavailable(format!(
            "{} is not a directory",
            crates_dir.display()
        )));
    }
    Ok(root)
}
