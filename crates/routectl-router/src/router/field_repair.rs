//! Reactive L0 envelope-field repair: the closed path-to-surface table, the
//! request-side drop, and the admission that binds a repair to the two-phase
//! field guard.
//!
//! An upstream that rejects a request by naming a WIRE FIELD PATH states
//! either that the lane does not accept that field, or that it does not
//! accept the VALUE sent in it. The row's [`FieldTransform`] decides the
//! repair: a DROP row removes the mapped field, a REWRITE row replaces its
//! value with the one member of the row's closed accepted set the rejection
//! names, and either re-dispatches the same target once. A rewrite never
//! substitutes a value the rejection did not name, and a rejection naming
//! none or several repairs nothing. What differs is what the repair may
//! teach: a refused FIELD, or a rewrite to the upstream's own named value,
//! commits a verdict. A refused value on a drop row is repaired for this
//! attempt alone and recorded as a lossy repair, because a learned drop
//! would strip every valid value of that field from every later request on
//! the lane. On a target whose base URL names a local destination every repair
//! is of that kind, and nothing else is learned from a request once it was
//! repaired there.
//!
//! # Why the table is closed, and what "closed" buys
//!
//! A path an upstream names is an arbitrary string. Acting on it generically
//! would mean deriving a mutation from untrusted input, on the dispatch
//! path, against a permanent verdict namespace. So the mapping from path to
//! request-side surface is a CLOSED table of code-authored rows: a path with
//! no row mutates nothing and performs no repair, whatever the rejection
//! said. Each row names one concrete request-side surface whose removal is
//! known to remove that wire field, so the repair's effect is reviewable
//! rather than inferred.
//!
//! # Where the attribution comes from
//!
//! The per-dialect rejection parser reads the error's carried parse and
//! names a row of this table, or nothing. The coverage of the arms
//! downstream of it can also inject a resolution through the test-only seam
//! in [`provisional`]; an injection replaces the parser for the thread it is
//! set on and stands for a refused field.

use std::borrow::Cow;
use std::time::Instant;

use routectl_core::Error;
use routectl_core::failure_class::FailureClass;
use routectl_core::{ChatRequest, sanitize_for_log};

use crate::field_verdict::{FieldAdmission, FieldVerdictKey};
use crate::field_verdict_value::{ValueSlot, VerdictValue};
use crate::state_key::StateKey;
use routectl_providers::openai_compat::PARALLEL_TOOL_CALLS_KEY;

use super::edit_declare::fidelity_dialect;
use super::field_preflight::PreflightedRow;
use super::learn_engine::SentEffort;
#[cfg(test)]
use super::rejection_parser::RejectionValue;
use super::rejection_parser::{
    NamedRejection, OPENAI_UNSUPPORTED_CODE, RejectionKind, SEARCH_RESULT_PATH, parse_rejection,
};

use super::{DispatchMeta, DispatchTarget, Router};

/// `anthropic-api`, as `ProviderEntry::kind_str` spells it: one of the kinds
/// field repair admits ([`field_repair_admits_kind`]).
pub(super) const ANTHROPIC_API_KIND: &str = routectl_core::provider_kind::config::ANTHROPIC_API;

/// Action token for the field-repair WARN: the L0 repair dropped the mapped
/// envelope field and re-dispatched the same target once. Closed set.
pub(super) const FIELD_ACTION_DROP_REPAIR: &str = "field_drop_repair";

/// Action token for the field-repair WARN when the drop cost the client
/// something it asked for. Either the upstream refused the VALUE sent in the
/// field, and the drop served this attempt only and teaches nothing; or it
/// refused the FIELD while the field held a choice nothing else on the wire
/// states ([`FieldSurface::drop_loses_choice`], [`member_drop_loses_choice`]),
/// and the drop is learned like any refused field. Closed set.
pub(super) const FIELD_ACTION_LOSSY_DROP_REPAIR: &str = "field_lossy_drop_repair";

/// Action token for the field-repair WARN when the repair rewrote the field to
/// the one accepted value the rejection named, or a temperature to the nearest
/// one in the range it named. Closed set.
pub(super) const FIELD_ACTION_REWRITE_REPAIR: &str = "field_rewrite_repair";

/// Action token for the field-repair WARN when the repair served a value above
/// the refused one, a higher effort level or a token limit or thinking budget
/// raised to the minimum the rejection named, so the served request may cost
/// more than the one the client sent. Closed set.
pub(super) const FIELD_ACTION_REWRITE_HIGHER_REPAIR: &str = "field_rewrite_higher_repair";

/// Action token for the field-repair WARN when the repair lowered a token
/// limit to the ceiling the rejection named. Closed set.
pub(super) const FIELD_ACTION_CEILING_REPAIR: &str = "field_ceiling_repair";

/// Action token for the field-repair WARN when the repair lowered the token
/// limit routectl filled in for a client that sent none, so the served
/// request carries nothing the client asked for differently. Closed set.
pub(super) const FIELD_ACTION_CEILING_FILL_REPAIR: &str = "field_ceiling_fill_repair";

/// Whether a repair recorded under `action` served the attempt on a request
/// carrying something other than what the client sent: a drop of a field
/// whose VALUE was refused or that held a choice of the client's, a rewrite to
/// the accepted value or to a higher effort level, a lowered or raised client
/// token limit, or a raised thinking budget. Any other drop of a field the lane does not take, or a
/// lowered fill routectl itself supplied, changes nothing the client asked
/// for. The lossy counter and the wire finding's repair outcome both read this.
pub(super) fn repair_action_is_lossy(action: &str) -> bool {
    matches!(
        action,
        FIELD_ACTION_LOSSY_DROP_REPAIR
            | FIELD_ACTION_REWRITE_REPAIR
            | FIELD_ACTION_REWRITE_HIGHER_REPAIR
            | FIELD_ACTION_CEILING_REPAIR
    )
}

/// The `field_path` of a repair record for a client's carried member or a
/// `payload_extras` setting the generic arm removed: no closed-table row names it, so the record's
/// member path carries the path. Closed set.
pub(super) const FIELD_PATH_CARRIED_MEMBER: &str = "carried_member";

/// Reason token: the attempt drew an upstream rejection naming this field
/// path. Closed set.
pub(super) const FIELD_REASON_UPSTREAM_REJECTION: &str = "upstream_field_rejection";

/// The request-side surface whose removal drops one wire field.
///
/// A variant is a code-authored fact about how a canonical request produces
/// a wire field, so a repair's effect can be reviewed at the surface rather
/// than inferred from a path string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldSurface {
    /// The Anthropic `thinking.display` wire field.
    ///
    /// TWO canonical carriers produce it and both must go, or the drop is a
    /// false claim: the egress reads the verbatim ingress carrier FIRST and
    /// falls back to deriving the value from the canonical `exclude`
    /// boolean, so clearing only the carrier leaves a request that still
    /// emits the field with a different value -- the same rejection, plus a
    /// wasted repair.
    ///
    /// Neither carrier gates whether thinking is requested at all (that
    /// reads `enabled` / `max_tokens` / `effort`), so dropping both removes
    /// the rejected field and nothing else.
    AnthropicThinkingDisplay,
    /// The Anthropic `thinking.type` wire field, PRESENT when the type an
    /// Anthropic-shape egress would emit is exactly the held refused type.
    ///
    /// Presence reads the type body assembly ships
    /// (`routectl_providers::anthropic_api::emitted_thinking_type`), so a
    /// forcing tool choice that strips active thinking is already
    /// reflected. One pass is outside the read: a
    /// context-management cache miss, known only while the body is assembled,
    /// can still strip `thinking`, so the read may report a type the body
    /// then omits. A client `output_config.effort` of "none" does not change
    /// the type: the egress forwards that effort as sent beside whatever type
    /// ships. That gap is sound for the uses this surface has. A rejection
    /// naming `thinking.type.X` is evidence that X was on the wire, so a stripped body
    /// never draws the rejection a repair acts on. The read also stages and
    /// verifies the rewrite target, and none of the late passes can turn a
    /// rewritten type back into the refused one: they only remove thinking,
    /// never re-enable or retype it.
    ///
    /// The rewrite replaces the native carrier with `{type: <target>}`
    /// (materializing one when the request carried none): an adaptive target
    /// keeps only `display`, which has no budget field to carry over; an
    /// enabled target keeps `display` and takes the `budget_tokens` the legacy
    /// shape composes from the canonical reasoning, and is not written when
    /// that reasoning composes none; any other target is written bare. An
    /// adaptive target with no positive effort
    /// on the request also gets the code-owned companion effort
    /// [`COMPANION_EFFORT`], written to the canonical effort and to a client
    /// `output_config.effort` the egress would otherwise re-merge over it.
    /// Never dropped: a request with no thinking at all thinks at the model's
    /// default effort.
    AnthropicThinkingType(&'static str),
    /// A canonical sampling parameter every egress emits from one request
    /// field when it is set; see [`SamplingParam`].
    SamplingParam(SamplingParam),
    /// The wire `max_tokens`, PRESENT when the client sent one or the egress
    /// fills it (`routectl_internal.fills_max_tokens`) from the model's
    /// ceiling, else its baseline. The client's value wins on the wire, so it
    /// is the emitted value whenever it is set.
    /// Never dropped and never probed; a repair lowers the emitted value to a
    /// ceiling (see [`Self::clamp_to`]) or raises the client's to a minimum
    /// (see [`Self::raise_to`]).
    MaxTokens,
    /// The effort level a Messages-shape body emits at `output_config.effort`
    /// (`reasoning.effort` on Responses), PRESENT when that effort is exactly
    /// the held level; see [`effort`]. A rewrite replaces the level only in
    /// the carriers holding it and creates none. Only "none", which an
    /// OpenAI-format body sends for a client that turned reasoning off, is ever
    /// dropped.
    Effort(&'static str),
    /// The choice about parallel tool calls on a direct Chat body, PRESENT when
    /// that body carries `parallel_tool_calls`
    /// (`routectl_providers::openai_compat::chat_carries_parallel_choice`, the
    /// rule the egress writes by).
    ///
    /// TWO canonical carriers produce it and both must go: the top-level
    /// extras key, and the `disable_parallel_tool_use` member of a Messages
    /// client's `tool_choice`, from which the egress would write the field
    /// back. A value of the operator's `payload_extras` sits in the first.
    ParallelToolCalls,
    /// The `budget_tokens` of a forwarded `enabled` thinking object, PRESENT
    /// when it is a whole number. A budget translated from canonical reasoning
    /// is already at the known minimum and is not read here. A refusal naming
    /// it only ever raises it (see [`Self::raise_to`]).
    ThinkingBudget,
    /// Converse's own block for a search result inside a tool result, PRESENT
    /// when the body would hold one and the request could go out without
    /// (`routectl_providers::converse_can_send_search_results_as_json`, the
    /// decision the egress builds by). The drop loses no content: the egress
    /// then sends those search results as JSON data.
    SearchResultBlock,
    /// Test-only: reports itself PRESENT and removes NOTHING.
    ///
    /// The real surface's presence check and drop read the same two carriers, so
    /// they cannot disagree -- which leaves `apply_candidate`'s fail-closed branch
    /// unreachable, and an unreachable safety branch is exactly the kind that
    /// rots into a silent charge for a repair the wire never saw. This variant
    /// manufactures the divergence so that branch can be exercised, in RELEASE
    /// where the debug assertion is compiled out and only the `return None`
    /// remains.
    ///
    /// Gated to match its only consumer: in a DEBUG test build the release test
    /// is compiled out, so an ungated variant here would be dead code.
    #[cfg(all(test, not(debug_assertions)))]
    DivergentForTests,
    /// Test-only surface that MUTATES and then reports failure.
    ///
    /// Distinct from `DivergentForTests`, which removes nothing: a surface that
    /// removes nothing cannot distinguish a transform applied to a scratch
    /// clone from one applied in place, so it cannot pin the pre-flight
    /// planner's byte-safety contract at all (measured -- reverting the scratch
    /// clone left every assertion green against the divergent variant). This
    /// one drops one of the two carriers and then returns `false`, which is the
    /// actual hazard: an in-place transform on that path hands its caller a
    /// half-mutated body while reporting it did nothing.
    ///
    /// Gated to `test` alone rather than `not(debug_assertions)` too, because
    /// the byte-safety property it exists to pin holds in every build.
    #[cfg(test)]
    PartialDropForTests,
    /// Test-only PREFIX-IMPACTING surface: a system prompt whose text is the
    /// exact sentinel [`TEST_PREFIX_SENTINEL`].
    ///
    /// The closed table ships no prefix-impacting row today, so the content
    /// gates that class is subject to -- the confirmation quorum and the
    /// target opt-in -- would have no row to act on and every one of their
    /// branches would be unreachable. An unreachable gate is one whose
    /// removal no test would notice, which on this surface means a
    /// prefix-impacting rewrite could later ship with the gates silently
    /// inert.
    ///
    /// Dropping the system prompt is a genuine cache-prefix rewrite rather
    /// than a stand-in for one, so a decision made about it exercises the
    /// same classification a real content row will carry. It is also
    /// DISJOINT from the envelope surface's two carriers, which is what lets
    /// one request carry both classes at once and pin that each is gated on
    /// its own terms -- and, on the reactive side, that a rejection naming
    /// the LATER row is attributed to that row rather than starved by the
    /// earlier one.
    ///
    /// Presence is an EXACT match on that sentinel, not "the request has a
    /// system prompt". A broad predicate would make every unrelated fixture
    /// anywhere in the test suite that happens to set `system` carry a
    /// closed-table row -- so those fixtures would silently acquire pre-flight
    /// decisions, feature keys, and reactive candidates that production cannot
    /// produce, and a test asserting "one decision" would be asserting about a
    /// row it never meant to involve. The sentinel confines this row to the
    /// tests that deliberately opt into it.
    #[cfg(test)]
    PrefixImpactingSystemForTests,
    /// Test-only surface that reports a SUCCESSFUL removal while its own
    /// presence predicate still reports the field present.
    ///
    /// The third distinct shape, and the only one that reaches the pre-flight
    /// planner's POST-CONDITION branch: `PartialDropForTests` fails the
    /// `drop_from` check and never gets that far, and the grounded surface
    /// passes both. Without this variant the post-condition is unreachable, and
    /// an unreachable safety check is one whose removal no test would notice.
    ///
    /// It removes nothing and returns `true`, which is the hazard in question:
    /// a transform claiming success over a field the request still carries
    /// would have the planner report `field_preflight_drop` for a body that
    /// still emits the field to the upstream.
    #[cfg(test)]
    ClaimsRemovalForTests,
    /// Test-only ENVELOPE surface for a field the upstream refuses outright:
    /// the `user` field, when it holds exactly [`TEST_UNSUPPORTED_SENTINEL`].
    ///
    /// The one grounded row's captured rejection refuses a VALUE, so without
    /// this the path on which a parsed rejection commits a verdict has no row
    /// to act on. Sentinel-gated for the same reason as the prefix-impacting
    /// surface, and disjoint from both other carriers.
    #[cfg(test)]
    UnsupportedFieldForTests,
    /// Test-only surface for a REWRITE row: the [`TEST_REWRITE_KWARG`] key of
    /// `chat_template_kwargs`. A key no other fixture sets, so the row stays
    /// confined to the tests that opt into it.
    #[cfg(any(test, feature = "test-utils"))]
    RewriteFieldForTests,
    /// Test-only REWRITE surface whose write never reads back: present while
    /// the [`TEST_NON_TAKING_KWARG`] key of `chat_template_kwargs` is set, and
    /// its write lands on a different key. The grounded surfaces always read
    /// back what they write, so without this the rewrite post-condition is
    /// unreachable.
    #[cfg(test)]
    NonTakingRewriteForTests,
    /// Test-only surface for a CEILING row: `max_tokens` holding exactly
    /// [`TEST_CEILING_SENTINEL`].
    #[cfg(test)]
    CeilingFieldForTests,
    /// Test-only surface for a DROP row a free token count validates: the
    /// [`TEST_RECHECK_KWARG`] key of `chat_template_kwargs`. The grounded row
    /// does not validate on a count, so without this the re-check trigger has
    /// no row to fire on. Also compiled under `test-utils`, so the probe tests
    /// of other crates can drive a re-check end to end through a Router that
    /// installs it ([`FieldRepairTable::with_synthetic_rows`]).
    #[cfg(any(test, feature = "test-utils"))]
    RecheckFieldForTests,
}

impl FieldSurface {
    /// Whether this surface currently contributes its wire field to `req`.
    ///
    /// Checked BEFORE a repair is admitted: a rejection naming a field the
    /// attempt does not carry is not repairable by dropping it, and a
    /// request that mutates nothing must not claim a guard slot, spend
    /// budget, or learn.
    pub(super) fn present_in(&self, req: &ChatRequest) -> bool {
        match self {
            Self::AnthropicThinkingDisplay => {
                req.routectl_internal.anthropic_thinking_display.is_some()
                    || req.reasoning.as_ref().is_some_and(|r| r.exclude.is_some())
            }
            Self::AnthropicThinkingType(refused) => {
                emitted_thinking_type(req).as_deref() == Some(*refused)
            }
            Self::SamplingParam(param) => param.is_set(req),
            Self::MaxTokens => emitted_max_tokens(req).is_some(),
            Self::Effort(level) => effort::effort_present(req, level),
            Self::ParallelToolCalls => {
                routectl_providers::openai_compat::chat_carries_parallel_choice(req)
            }
            Self::ThinkingBudget => sent_thinking_budget(req).is_some(),
            Self::SearchResultBlock => {
                routectl_providers::converse_can_send_search_results_as_json(req)
            }
            #[cfg(all(test, not(debug_assertions)))]
            Self::DivergentForTests => true,
            #[cfg(test)]
            Self::PartialDropForTests => req.routectl_internal.anthropic_thinking_display.is_some(),
            #[cfg(test)]
            Self::PrefixImpactingSystemForTests => {
                matches!(
                    req.system.as_ref(),
                    Some(routectl_core::SystemContent::Text(text)) if text == TEST_PREFIX_SENTINEL
                )
            }
            // Always present: that is the point -- a successful drop still
            // leaves this surface readable.
            #[cfg(test)]
            Self::ClaimsRemovalForTests => true,
            #[cfg(test)]
            Self::UnsupportedFieldForTests => {
                req.user.as_deref() == Some(TEST_UNSUPPORTED_SENTINEL)
            }
            #[cfg(any(test, feature = "test-utils"))]
            Self::RewriteFieldForTests => req
                .chat_template_kwargs
                .as_ref()
                .is_some_and(|kwargs| kwargs.get(TEST_REWRITE_KWARG).is_some()),
            #[cfg(test)]
            Self::NonTakingRewriteForTests => {
                Self::test_kwarg(req, TEST_NON_TAKING_KWARG).is_some()
            }
            #[cfg(test)]
            Self::CeilingFieldForTests => req.max_tokens == Some(TEST_CEILING_SENTINEL),
            #[cfg(any(test, feature = "test-utils"))]
            Self::RecheckFieldForTests => Self::test_kwarg(req, TEST_RECHECK_KWARG).is_some(),
        }
    }

    /// Whether dropping this surface from `req` loses a choice the client made
    /// that the body states nowhere else: one tool call per reply. Read before
    /// the drop. Several calls allowed is the Chat default, and with no tool
    /// to call there is nothing to limit, so neither loses anything. `asked` is
    /// [`asks_one_call`](super::config_value::asks_one_call) of the client's
    /// request.
    pub(super) fn drop_loses_choice(&self, req: &ChatRequest, asked: bool) -> bool {
        matches!(self, Self::ParallelToolCalls)
            && self.present_in(req)
            && routectl_providers::openai_compat::chat_states_one_call(req)
            && super::config_value::is_one_call_the_clients(req, asked)
    }

    /// Whether the answer to `req`, which carries this surface, tests a learned
    /// refusal of it. A host may refuse only a request for one tool call and
    /// take every other value, so for that choice only a body stating one call
    /// does.
    pub(super) fn retests_refusal(&self, req: &ChatRequest) -> bool {
        !matches!(self, Self::ParallelToolCalls)
            || routectl_providers::openai_compat::chat_states_one_call(req)
    }

    /// Whether a rejection of `kind` may be answered by repairing this surface.
    /// One tool call per reply is dropped only when the field itself is
    /// refused: an error about its value leaves the client's choice standing.
    pub(super) fn is_repaired_on(&self, kind: RejectionKind) -> bool {
        !matches!(self, Self::ParallelToolCalls) || kind == RejectionKind::UnsupportedField
    }

    /// The keys of the config setting this surface would change on `req`.
    pub(super) fn config_path(&self, req: &ChatRequest) -> Option<&'static [&'static str]> {
        let path: &[&str] = match self {
            Self::ParallelToolCalls => &[PARALLEL_TOOL_CALLS_KEY],
            Self::Effort(_) if effort::takes_config_effort(req) => &["output_config", "effort"],
            Self::Effort(effort::OFF) => &[effort::CHAT_EFFORT_KEY],
            _ => return None,
        };
        super::config_value::sets(req, path).then_some(path)
    }

    /// The string value of `chat_template_kwargs[kwarg]`, for the test-only
    /// kwarg surfaces.
    #[cfg(any(test, feature = "test-utils"))]
    fn test_kwarg<'r>(req: &'r ChatRequest, kwarg: &str) -> Option<&'r str> {
        req.chat_template_kwargs
            .as_ref()
            .and_then(|kwargs| kwargs.get(kwarg))
            .and_then(serde_json::Value::as_str)
    }

    /// Set `chat_template_kwargs[kwarg]` to `value`, for the test-only kwarg
    /// surfaces.
    #[cfg(any(test, feature = "test-utils"))]
    fn set_test_kwarg(req: &mut ChatRequest, kwarg: &str, value: &str) {
        let kwargs = req
            .chat_template_kwargs
            .get_or_insert_with(|| serde_json::json!({}));
        if let Some(object) = kwargs.as_object_mut() {
            object.insert(kwarg.to_string(), value.into());
        }
    }

    /// The VALUE `req` carries for this surface, for the probe payload.
    ///
    /// Read through the surface itself rather than by a caller reaching into
    /// the request, so the probe asks about the same carrier the repair
    /// would drop. Bounded: the carrier is a short display token, and the
    /// derived boolean renders as its canonical spelling.
    fn value_in(&self, req: &ChatRequest) -> Option<String> {
        match self {
            Self::AnthropicThinkingDisplay => req
                .routectl_internal
                .anthropic_thinking_display
                .clone()
                .or_else(|| {
                    req.reasoning
                        .as_ref()
                        .and_then(|r| r.exclude)
                        .map(|exclude| if exclude { "omitted" } else { "summarized" }.to_string())
                }),
            Self::AnthropicThinkingType(_) => emitted_thinking_type(req)
                .map(|emitted| format!("{THINKING_TYPE_VALUE_PREFIX}{emitted}")),
            // No probe payload: no token count validates a sampling parameter,
            // an output token limit, a tool-call choice or a search result block,
            // and no verdict on a thinking budget exists to re-check.
            Self::SamplingParam(_)
            | Self::MaxTokens
            | Self::ParallelToolCalls
            | Self::SearchResultBlock
            | Self::ThinkingBudget => None,
            Self::Effort(_) => effort::emitted_effort(req).map(Cow::into_owned),
            #[cfg(all(test, not(debug_assertions)))]
            Self::DivergentForTests => None,
            // No probe payload: the test-only surfaces are never rows of
            // `FIELD_REPAIRS`, the only table a probe payload is built from,
            // so no probe is ever built from one.
            #[cfg(test)]
            Self::PartialDropForTests
            | Self::PrefixImpactingSystemForTests
            | Self::ClaimsRemovalForTests
            | Self::UnsupportedFieldForTests
            | Self::CeilingFieldForTests => None,
            #[cfg(any(test, feature = "test-utils"))]
            Self::RewriteFieldForTests => {
                Self::test_kwarg(req, TEST_REWRITE_KWARG).map(str::to_string)
            }
            #[cfg(test)]
            Self::NonTakingRewriteForTests => {
                Self::test_kwarg(req, TEST_NON_TAKING_KWARG).map(str::to_string)
            }
            #[cfg(any(test, feature = "test-utils"))]
            Self::RecheckFieldForTests => {
                Self::test_kwarg(req, TEST_RECHECK_KWARG).map(str::to_string)
            }
        }
    }

    /// Set this surface's carrier on `req` to `value`, for the probe body.
    ///
    /// The inverse of [`Self::drop_from`] over the same carrier, so a probe
    /// asks about exactly the field a repair would remove.
    fn set_in(&self, req: &mut ChatRequest, value: &str) {
        match self {
            Self::AnthropicThinkingDisplay => {
                req.routectl_internal.anthropic_thinking_display = Some(value.to_string());
                // The carrier alone does NOT reach the wire. The Anthropic
                // normalizer's thinking composer returns early when
                // `req.reasoning` is absent, and again when the caller asked
                // for no thinking, so a body carrying only the carrier
                // serializes with no `thinking` object at all -- the probe
                // would ask a plain token count and read its success as
                // evidence about a field it never sent.
                //
                // So the minimal canonical state the normalizer requires is
                // set alongside: reasoning present and thinking explicitly
                // active, which composes adaptive thinking that carries the
                // display, plus a `max_tokens` so a reasoning state that
                // composes the legacy shape still has a budget window. Only
                // filled where absent, so a caller that already expressed a
                // reasoning state keeps it.
                let reasoning = req.reasoning.get_or_insert_with(Default::default);
                if reasoning.enabled.is_none()
                    && reasoning.effort.is_none()
                    && reasoning.max_tokens.is_none()
                {
                    reasoning.enabled = Some(true);
                }
                if req.max_tokens.is_none() {
                    req.max_tokens = Some(PROBE_THINKING_MAX_TOKENS);
                }
            }
            Self::AnthropicThinkingType(_) => write_thinking_type(req, value),
            Self::SamplingParam(_)
            | Self::MaxTokens
            | Self::ParallelToolCalls
            | Self::SearchResultBlock
            | Self::ThinkingBudget => {}
            Self::Effort(refused) => effort::write_effort(req, refused, value),
            #[cfg(all(test, not(debug_assertions)))]
            Self::DivergentForTests => {}
            #[cfg(test)]
            Self::PartialDropForTests
            | Self::PrefixImpactingSystemForTests
            | Self::ClaimsRemovalForTests
            | Self::UnsupportedFieldForTests
            | Self::CeilingFieldForTests => {}
            #[cfg(any(test, feature = "test-utils"))]
            Self::RewriteFieldForTests => Self::set_test_kwarg(req, TEST_REWRITE_KWARG, value),
            #[cfg(test)]
            Self::NonTakingRewriteForTests => {
                Self::set_test_kwarg(req, TEST_NON_TAKING_SHADOW_KWARG, value);
            }
            #[cfg(any(test, feature = "test-utils"))]
            Self::RecheckFieldForTests => Self::set_test_kwarg(req, TEST_RECHECK_KWARG, value),
        }
    }

    /// True when `req` already carries exactly `value` on this surface.
    pub(super) fn carries(&self, req: &ChatRequest, value: &str) -> bool {
        self.value_in(req).as_deref() == Some(value)
    }

    /// Rewrite this surface's carrier on `req` to `value`, adopting the change
    /// only when the surface then reads back exactly `value`. `false` leaves
    /// `req` untouched, and is also the answer when `req` already carries
    /// `value`: the upstream refused the value it would re-send, so the
    /// retry would repeat the rejection rather than repair it.
    ///
    /// Staged on a clone because [`Self::set_in`] cannot report failure, and a
    /// rewrite that did not take must not leave a half-written body behind.
    pub(super) fn rewrite_in(&self, req: &mut ChatRequest, value: &str) -> bool {
        if self.carries(req, value) {
            return false;
        }
        let mut scratch = req.clone();
        self.set_in(&mut scratch, value);
        if self.value_in(&scratch).as_deref() != Some(value) {
            return false;
        }
        if !self.rewrite_is_complete(&scratch, value) {
            return false;
        }
        *req = scratch;
        true
    }

    /// What a rewrite to `value` needs beyond reading `value` back. An adaptive
    /// thinking type is only half a shape: without a positive effort the
    /// upstream either refuses it or thinks at its default, so a rewrite that
    /// left none would re-send a shape the repair did not mean to send.
    fn rewrite_is_complete(&self, rewritten: &ChatRequest, value: &str) -> bool {
        match self {
            Self::AnthropicThinkingType(_) => {
                thinking_target(value) != Some(ADAPTIVE_THINKING_TYPE)
                    || carries_positive_effort(rewritten)
            }
            _ => true,
        }
    }

    /// Drop this surface from `req`, returning whether anything was removed.
    pub(super) fn drop_from(&self, req: &mut ChatRequest) -> bool {
        match self {
            Self::AnthropicThinkingDisplay => {
                let carrier = req
                    .routectl_internal
                    .anthropic_thinking_display
                    .take()
                    .is_some();
                let derived = req
                    .reasoning
                    .as_mut()
                    .and_then(|r| r.exclude.take())
                    .is_some();
                carrier || derived
            }
            Self::AnthropicThinkingType(_) => false,
            Self::SamplingParam(param) => param.take(req),
            Self::Effort(effort::OFF) => effort::leave_out_off(req),
            Self::MaxTokens | Self::Effort(_) | Self::ThinkingBudget => false,
            Self::ParallelToolCalls => routectl_providers::openai_compat::take_parallel_choice(req),
            Self::SearchResultBlock => {
                let is_present = self.present_in(req);
                req.routectl_internal.search_results_as_json |= is_present;
                is_present
            }
            #[cfg(all(test, not(debug_assertions)))]
            Self::DivergentForTests => false,
            #[cfg(test)]
            Self::PartialDropForTests => {
                // Mutates, then reports failure -- the hazard the scratch
                // clone exists to contain.
                req.routectl_internal.anthropic_thinking_display.take();
                false
            }
            #[cfg(test)]
            Self::PrefixImpactingSystemForTests => {
                // Guarded by the SAME exact-sentinel predicate the presence
                // check uses, so this surface can never remove a system prompt
                // some unrelated fixture happened to set.
                if !Self::PrefixImpactingSystemForTests.present_in(req) {
                    return false;
                }
                req.system.take().is_some()
            }
            // Removes nothing and claims success -- the hazard the
            // post-condition re-check exists to catch.
            #[cfg(test)]
            Self::ClaimsRemovalForTests => true,
            #[cfg(test)]
            Self::UnsupportedFieldForTests => {
                if !Self::UnsupportedFieldForTests.present_in(req) {
                    return false;
                }
                req.user.take().is_some()
            }
            #[cfg(any(test, feature = "test-utils"))]
            Self::RewriteFieldForTests => req
                .chat_template_kwargs
                .as_mut()
                .and_then(serde_json::Value::as_object_mut)
                .and_then(|object| object.remove(TEST_REWRITE_KWARG))
                .is_some(),
            #[cfg(test)]
            Self::NonTakingRewriteForTests => false,
            #[cfg(test)]
            Self::CeilingFieldForTests => {
                if !Self::CeilingFieldForTests.present_in(req) {
                    return false;
                }
                req.max_tokens.take().is_some()
            }
            #[cfg(any(test, feature = "test-utils"))]
            Self::RecheckFieldForTests => req
                .chat_template_kwargs
                .as_mut()
                .and_then(serde_json::Value::as_object_mut)
                .and_then(|object| object.remove(TEST_RECHECK_KWARG))
                .is_some(),
        }
    }

    /// Lower this surface's token limit on `req` to `ceiling`, returning
    /// whether it changed. Only a nonzero ceiling strictly below the value the
    /// request emits is applied: a ceiling at or above the emitted value names
    /// a limit the request already meets, so the retry would repeat the
    /// rejection, and a clamp never raises a value. A ceiling below
    /// [`MIN_LEARNED_OUTPUT_CEILING`] serves the request at hand; no verdict
    /// ever holds one to apply.
    ///
    /// The value is written where the emitted one came from: the client's
    /// `max_tokens` when it sent one, otherwise the ceiling slot the egress
    /// fills from, so a client that sent none still sends none and the egress
    /// keeps declaring its own default. With no client value [`Self::clamp_lowers`]
    /// admits only an egress that fills.
    ///
    /// A thinking budget a rewrite composed for the old limit is composed anew
    /// for `ceiling`; a client's own budget stays as sent.
    pub(super) fn clamp_to(&self, req: &mut ChatRequest, ceiling: u32) -> bool {
        if !self.clamp_lowers(req, ceiling) {
            return false;
        }
        write_output_limit(req, ceiling);
        if req.routectl_internal.thinking_budget_composed
            && let Some(budget) = routectl_providers::anthropic_api::legacy_thinking_budget(req)
        {
            write_thinking_budget(req, budget);
        }
        true
    }

    /// Whether [`Self::clamp_to`] with `ceiling` would lower the token limit
    /// `req` emits on this surface. The one statement of that rule, so a
    /// caller deciding ahead of the clamp cannot disagree with it. A limit that
    /// leaves no room for a budget a rewrite composed is not lowered to.
    pub(super) fn clamp_lowers(&self, req: &ChatRequest, ceiling: u32) -> bool {
        let clampable = match self {
            Self::MaxTokens => true,
            #[cfg(test)]
            Self::CeilingFieldForTests => matches!(req.max_tokens, Some(TEST_CEILING_SENTINEL)),
            _ => false,
        };
        match emitted_max_tokens(req) {
            Some(emitted) => {
                clampable && ceiling > 0 && ceiling < emitted && composed_budget_fits(req, ceiling)
            }
            None => false,
        }
    }

    /// Raise this surface's value on `req` to `minimum`, returning whether it
    /// changed; `false` for a surface that is never raised.
    pub(super) fn raise_to(&self, req: &mut ChatRequest, minimum: u32) -> bool {
        match self {
            Self::MaxTokens => raise_client_limit(req, minimum),
            Self::ThinkingBudget => raise_thinking_budget(req, minimum),
            _ => false,
        }
    }

    /// Move the client's temperature on `req` to `value`, returning whether it
    /// changed; `false` for any other surface.
    pub(super) fn move_temperature_to(&self, req: &mut ChatRequest, value: f64) -> bool {
        let is_moved = *self == Self::SamplingParam(SamplingParam::Temperature)
            && req.temperature.is_some_and(|sent| sent != value);
        if is_moved {
            req.temperature = Some(value);
        }
        is_moved
    }

    /// Whether [`Self::clamp_to`] on `req` writes the ceiling slot the egress
    /// fills from rather than a value the client sent. Such a clamp changes no client field, and
    /// the egress already declares the wire field as its own default.
    pub(super) const fn clamp_writes_fill(&self, req: &ChatRequest) -> bool {
        matches!(self, Self::MaxTokens) && req.max_tokens.is_none()
    }
}

/// Raise the client's token limit on `req` to `minimum`, returning whether it
/// changed. Only a minimum above the limit sent is applied, and never one above
/// the model's configured output limit, or
/// [`DEFAULT_MAX_OUTPUT_TOKENS`](routectl_providers::anthropic_api::DEFAULT_MAX_OUTPUT_TOKENS)
/// with none. A repair lowers the configured slot only for a client that sent
/// no limit, whose request this never raises, so the slot read here is the
/// configured one.
const fn raise_client_limit(req: &mut ChatRequest, minimum: u32) -> bool {
    let configured = req.routectl_internal.max_output_tokens;
    let highest = if configured > 0 {
        configured
    } else {
        routectl_providers::anthropic_api::DEFAULT_MAX_OUTPUT_TOKENS
    };
    match req.max_tokens {
        Some(sent) if sent < minimum && minimum <= highest => {
            req.max_tokens = Some(minimum);
            true
        }
        _ => false,
    }
}

/// Write `limit` where the output limit `req` emits comes from: the client's
/// `max_tokens`, or the slot an egress fills from when the client sent none.
const fn write_output_limit(req: &mut ChatRequest, limit: u32) {
    if req.max_tokens.is_some() {
        req.max_tokens = Some(limit);
    } else {
        req.routectl_internal.max_output_tokens = limit;
    }
}

/// Whether the output limit `limit` leaves a budget window for the thinking
/// budget a rewrite composed on `req`; true when it carries none.
fn composed_budget_fits(req: &ChatRequest, limit: u32) -> bool {
    if !req.routectl_internal.thinking_budget_composed {
        return true;
    }
    let mut limited = req.clone();
    write_output_limit(&mut limited, limit);
    routectl_providers::anthropic_api::legacy_thinking_budget(&limited).is_some()
}

const BUDGET_TOKENS_KEY: &str = "budget_tokens";

/// The budget a forwarded `enabled` thinking object carries; `None` for any
/// other thinking and for a budget that is not a whole number in `u32`.
pub(super) fn sent_thinking_budget(req: &ChatRequest) -> Option<u32> {
    let routectl_core::AnthropicThinking::Sent(thinking) =
        &req.routectl_internal.anthropic_thinking
    else {
        return None;
    };
    if thinking.thinking_type() != Some(ENABLED_THINKING_TYPE) {
        return None;
    }
    let budget = thinking.as_object().get(BUDGET_TOKENS_KEY)?.as_u64()?;
    u32::try_from(budget).ok()
}

/// Raise the forwarded thinking budget on `req` to `minimum`, returning whether
/// it changed. Only a minimum above the budget sent and below the output limit
/// that goes out beside it is applied: a budget at or above the output limit is
/// refused in its own right, and no limit is raised to make room for one. The
/// output limit counts thinking too, so it also bounds what a raise can cost.
fn raise_thinking_budget(req: &mut ChatRequest, minimum: u32) -> bool {
    let is_too_low = sent_thinking_budget(req).is_some_and(|sent| sent < minimum);
    let has_room = wire_max_tokens(req).is_some_and(|limit| minimum < limit);
    if !is_too_low || !has_room || !write_thinking_budget(req, minimum) {
        return false;
    }
    // Composed anew it would be the budget the target just refused.
    req.routectl_internal.thinking_budget_composed = false;
    true
}

/// Replace the budget of the forwarded thinking object on `req`, returning
/// whether there was an object to hold it.
fn write_thinking_budget(req: &mut ChatRequest, budget: u32) -> bool {
    let routectl_core::AnthropicThinking::Sent(thinking) =
        &req.routectl_internal.anthropic_thinking
    else {
        return false;
    };
    let mut written = thinking.as_object().clone();
    written.insert(BUDGET_TOKENS_KEY.to_string(), budget.into());
    let Some(written) = routectl_core::ThinkingObject::from_client(written.into()) else {
        return false;
    };
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(written);
    true
}

/// The lowest token ceiling a lane learns or applies before sending. A
/// rejection naming a smaller limit repairs its own request and teaches
/// nothing, and a stored verdict holding one lowers nothing. A limit at or
/// below 1024 would leave no room for an Anthropic thinking budget, which must
/// be at least 1024 and below `max_tokens`, so one learned from untrusted
/// error text would break every thinking request on the lane until it decays.
pub(in crate::router) const MIN_LEARNED_OUTPUT_CEILING: u32 = 4096;

/// How a token limit compares with a learned output ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CeilingFit {
    /// The ceiling is below [`MIN_LEARNED_OUTPUT_CEILING`]: it names no limit
    /// any decision may rest on.
    Invalid,
    /// The limit is at or below the ceiling.
    Within,
    /// The limit is above the ceiling.
    Above,
}

/// Whether a learned output ceiling names a limit routing acts on: learning,
/// the pre-flight clamp, the chain filter and the registry read all ignore a
/// smaller one.
#[must_use]
pub const fn learned_ceiling_is_usable(ceiling: u32) -> bool {
    ceiling >= MIN_LEARNED_OUTPUT_CEILING
}

/// Compare `limit` with a learned `ceiling`: the chain filter keeps a target
/// whose limit is [`CeilingFit::Within`], and one that is
/// [`CeilingFit::Above`] only when the pre-flight clamp will lower it.
pub(super) const fn ceiling_fit(limit: u32, ceiling: u32) -> CeilingFit {
    if !learned_ceiling_is_usable(ceiling) {
        CeilingFit::Invalid
    } else if limit <= ceiling {
        CeilingFit::Within
    } else {
        CeilingFit::Above
    }
}

/// The output ceiling the learned registry holds for `lane` at `now`: the
/// lowest value among the lane's unlapsed `max_tokens` negatives that a clamp
/// would write (at or above the floor every clamp honors). `None` when no
/// such verdict is resident or none carries a value.
///
/// Reads registry rows as the read-only surfaces receive them, with each
/// row's value attached; a row without one names no ceiling.
#[must_use]
pub(super) fn learned_output_ceiling(
    entries: &[crate::learned_capability::LearnedRegistryEntry],
    lane: &str,
    now: Instant,
) -> Option<u32> {
    let key = max_tokens_capability_key()?;
    entries
        .iter()
        .filter(|entry| entry.state_key == lane && entry.feature_key == key)
        .filter(|entry| {
            matches!(
                entry.verdict,
                routectl_core::capability::Verdict::LearnedBroken(_)
            ) && !crate::learned_capability::negative_lapsed(
                entry.expires_at,
                entry.recheck_owned,
                now,
            )
        })
        .filter_map(|entry| match entry.value {
            Some(crate::field_verdict_value::VerdictValue::Ceiling(ceiling))
                if learned_ceiling_is_usable(ceiling) =>
            {
                Some(ceiling)
            }
            _ => None,
        })
        .min()
}

/// The capability key a learned `max_tokens` verdict is stored under.
pub(super) fn max_tokens_capability_key() -> Option<String> {
    crate::field_capability::field_capability_key(max_tokens_path()?)
}

/// The capability key a learned refusal of Converse's search result block is
/// stored under.
pub(super) fn search_result_capability_key() -> String {
    crate::field_capability::field_capability_key(SEARCH_RESULT_PATH)
        .expect("the row's path is a qualified one")
}

/// The closed-table path of the `max_tokens` row.
pub(super) fn max_tokens_path() -> Option<&'static str> {
    FIELD_REPAIRS
        .iter()
        .find(|row| matches!(row.surface, FieldSurface::MaxTokens))
        .map(|row| row.path)
}

/// The `max_tokens` the request's egress sends: the client's value; else,
/// on an egress that fills it, the value the provider resolves; else none.
pub(super) const fn emitted_max_tokens(req: &ChatRequest) -> Option<u32> {
    match req.max_tokens {
        Some(client) => Some(client),
        None if req.routectl_internal.fills_max_tokens => {
            Some(routectl_providers::anthropic_api::resolve_max_tokens(req))
        }
        None => None,
    }
}

/// The output limit the body built from `req` carries, for comparing with one a
/// refusal repeats or with a thinking budget: [`emitted_max_tokens`], and also
/// the limit Bedrock Converse sends beside the legacy `enabled` thinking of a
/// client that set none. That fill is no value a repair changes, so only the
/// comparisons read it. A model whose id names another vendor gets no thinking
/// there, so no fill.
fn wire_max_tokens(req: &ChatRequest) -> Option<u32> {
    use routectl_core::wire_check::EgressKind;
    use routectl_providers::anthropic_family::{AnthropicFamily, anthropic_family};

    emitted_max_tokens(req).or_else(|| {
        let is_filled = req.routectl_internal.egress == Some(EgressKind::BedrockConverse)
            && anthropic_family(&req.model) != AnthropicFamily::No
            && emitted_thinking_type(req).as_deref() == Some(ENABLED_THINKING_TYPE);
        is_filled.then(|| routectl_providers::anthropic_api::resolve_max_tokens(req))
    })
}

/// A sampling parameter a [`FieldSurface::SamplingParam`] row drops: one
/// canonical request field, PRESENT when set. Every egress emits it from that
/// field alone (the thinking clamp only rewrites a value the client sent), so
/// taking it removes it from the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SamplingParam {
    Temperature,
    TopP,
    PresencePenalty,
    FrequencyPenalty,
}

impl SamplingParam {
    const fn is_set(self, req: &ChatRequest) -> bool {
        match self {
            Self::Temperature => req.temperature.is_some(),
            Self::TopP => req.top_p.is_some(),
            Self::PresencePenalty => req.presence_penalty.is_some(),
            Self::FrequencyPenalty => req.frequency_penalty.is_some(),
        }
    }

    const fn take(self, req: &mut ChatRequest) -> bool {
        match self {
            Self::Temperature => req.temperature.take().is_some(),
            Self::TopP => req.top_p.take().is_some(),
            Self::PresencePenalty => req.presence_penalty.take().is_some(),
            Self::FrequencyPenalty => req.frequency_penalty.take().is_some(),
        }
    }

    /// The parameter's pointer on a client wire that spells it at the root.
    pub(super) const fn wire_pointer(self) -> &'static str {
        match self {
            Self::Temperature => "/temperature",
            Self::TopP => "/top_p",
            Self::PresencePenalty => "/presence_penalty",
            Self::FrequencyPenalty => "/frequency_penalty",
        }
    }
}

/// Prefix of every `thinking.type` row's path and accepted value: the dotted
/// path an upstream names for one thinking type.
const THINKING_TYPE_VALUE_PREFIX: &str = "thinking.type.";

/// The thinking type that takes no budget and pairs with an effort.
const ADAPTIVE_THINKING_TYPE: &str = "adaptive";

/// The legacy thinking type, which carries a `budget_tokens`.
const ENABLED_THINKING_TYPE: &str = "enabled";

/// The effort a `thinking.type` rewrite to adaptive supplies when the request
/// carries no positive effort. The lowest grounded level that keeps adaptive
/// thinking accepted; never persisted and never learned, so it is not part of
/// the verdict.
pub(super) const COMPANION_EFFORT: &str = "low";

/// The thinking type an Anthropic-shape egress composes for `req`, whose list
/// of allowed tools can become a forced choice, which takes the thinking out.
fn emitted_thinking_type(req: &ChatRequest) -> Option<String> {
    let sent = req.routectl_internal.egress.map_or_else(
        || Cow::Borrowed(req),
        |egress| routectl_providers::without_allowed_list(egress, &req.model, req),
    );
    routectl_providers::anthropic_api::emitted_thinking_type(&sent)
}

/// The thinking type a `thinking.type.<type>` row value names.
fn thinking_target(value: &str) -> Option<&str> {
    value
        .strip_prefix(THINKING_TYPE_VALUE_PREFIX)
        .filter(|target| !target.is_empty())
}

/// The client's `output_config.effort`, as the forward-compat extras carry it.
fn extras_effort(req: &ChatRequest) -> Option<&serde_json::Value> {
    req.provider_extras
        .as_ref()?
        .get("output_config")?
        .get("effort")
}

/// Whether the body `req` composes carries a positive effort.
pub(super) fn carries_positive_effort(req: &ChatRequest) -> bool {
    effort::emitted_effort(req)
        .is_some_and(|effort| !routectl_core::ReasoningConfig::is_off_effort(&effort))
}

/// Replace the native thinking carrier with `{type: <target>}` for the row
/// value `value`; see [`FieldSurface::AnthropicThinkingType`]. A value naming
/// no type writes nothing, which the caller's read-back refuses.
fn write_thinking_type(req: &mut ChatRequest, value: &str) {
    let Some(target) = thinking_target(value) else {
        return;
    };
    let mut thinking = serde_json::json!({"type": target});
    if target == ENABLED_THINKING_TYPE {
        let Some(budget) = routectl_providers::anthropic_api::legacy_thinking_budget(req) else {
            return;
        };
        thinking[BUDGET_TOKENS_KEY] = budget.into();
    }
    let Some(object) = routectl_core::ThinkingObject::from_client(thinking) else {
        return;
    };
    match target {
        ADAPTIVE_THINKING_TYPE | ENABLED_THINKING_TYPE => keep_display_on_the_carrier(req),
        _ => req.routectl_internal.anthropic_thinking_display = None,
    }
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(object);
    req.routectl_internal.thinking_budget_composed = target == ENABLED_THINKING_TYPE;
    // Read once the new type stands: an egress composes an effort beside
    // adaptive thinking alone.
    if target == ADAPTIVE_THINKING_TYPE && !carries_positive_effort(req) {
        write_companion_effort(req);
    }
    sync_canonical_reasoning(req, target);
}

/// Align the canonical `reasoning.enabled` with the thinking type the carrier
/// now ships, so a reader of the canonical config (capability evidence asking
/// whether reasoning was requested) sees the rewritten state. The egress
/// forwards the `Sent` carrier as is and never reads `enabled` beside it.
fn sync_canonical_reasoning(req: &mut ChatRequest, target: &str) {
    let is_active = routectl_providers::anthropic_api::is_active_thinking_type(target);
    if is_active {
        req.reasoning.get_or_insert_with(Default::default).enabled = Some(true);
    } else if let Some(reasoning) = req.reasoning.as_mut() {
        reasoning.enabled = Some(false);
    }
}

/// A forwarded carrier emits `display` from its own carrier only, so a
/// display a translated request expressed through the canonical `exclude`
/// moves onto that carrier before the carrier replaces the translation.
fn keep_display_on_the_carrier(req: &mut ChatRequest) {
    if req.routectl_internal.anthropic_thinking_display.is_some() {
        return;
    }
    let derived = req
        .reasoning
        .as_ref()
        .and_then(|r| r.exclude)
        .map(|exclude| if exclude { "omitted" } else { "summarized" });
    req.routectl_internal.anthropic_thinking_display = derived.map(str::to_string);
}

/// Write [`COMPANION_EFFORT`] to the canonical effort and over a client
/// `output_config.effort`. Both, because the egress derives the wire effort
/// from the canonical one and then merges the client's `output_config` over
/// it, forwarding a client "none" as sent: left there, a non-positive effort
/// would ship beside the repaired adaptive type, a pairing the companion
/// replaces so the retry is one the upstream accepts.
fn write_companion_effort(req: &mut ChatRequest) {
    req.reasoning.get_or_insert_with(Default::default).effort = Some(COMPANION_EFFORT.to_string());
    if let Some(config) = req
        .provider_extras
        .as_mut()
        .and_then(|extras| extras.get_mut("output_config"))
        .and_then(serde_json::Value::as_object_mut)
        && config.contains_key("effort")
    {
        config.insert("effort".to_string(), COMPANION_EFFORT.into());
    }
}

/// What a transform's removal costs the request beyond the field itself.
///
/// The taxonomy is TRANSFORM-KEYED: a row carries its own class, and the
/// class is what decides which gates a pre-flight application of that row
/// must clear. Nothing infers a class from a path string, so a new row
/// states its cost explicitly rather than inheriting one by resemblance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TransformClass {
    /// Removal costs no cached prefix on a target that refuses the field.
    ///
    /// Most rows remove ENVELOPE metadata: nothing the upstream hashes into a
    /// cache prefix, and nothing the model reads as content. The
    /// [`FieldSurface::SearchResultBlock`] row changes the form of content. The
    /// target refused the other form, so it holds no prefix with it. When a
    /// re-test sends the block again and the target accepts it, the prefix
    /// changes once.
    Envelope,
    /// Removal rewrites content the upstream hashes into its cache prefix,
    /// so every applied request pays a full prefix recompute and a wrong
    /// verdict degrades every later request on that lane silently.
    ///
    /// Not constructed by a GROUNDED row in this build: the closed table
    /// ships envelope rows only, and the first prefix-impacting row lands with
    /// the captured evidence that grounds it. The class, its gates, and
    /// their enforcement ship now rather than alongside that row, so the
    /// row's arrival is a table edit rather than a new gate -- the scoped
    /// allowance is what that costs, and the change adding the row removes
    /// it. The variant IS constructed in a test build, by the test-only row
    /// that keeps every branch of those gates reachable.
    #[cfg_attr(not(test), allow(dead_code))]
    PrefixImpacting,
}

impl TransformClass {
    /// Stable, closed-set token for a decision record and its diagnostic.
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Envelope => "envelope",
            Self::PrefixImpacting => "prefix_impacting",
        }
    }

    /// Confirmed repair cycles an acting verdict needs before a pre-flight
    /// application of this class may run.
    ///
    /// Both values are code constants co-located in [`crate::config`] beside
    /// the canary cadence, never operator knobs: a quorum tuned per deployment
    /// turns a safety parameter into a support surface. Their ORDER is enforced
    /// beside their definitions by anonymous `const _: () = assert!(...)` items,
    /// which rustc evaluates whenever it compiles the crate -- so nothing here
    /// references them, and nothing needs to. Those assertions catch an edit that
    /// VIOLATES the order, not every edit: an order-preserving retune compiles,
    /// and the exact values are pinned by
    /// `the_three_quorum_values_are_exactly_one_one_and_two`.
    ///
    /// What a test CAN pin, and what
    /// `each_class_consumes_the_co_located_quorum_constant_for_its_own_tier`
    /// does, is the WIRING: that each arm reads its own tier's constant. That is
    /// a consumer mistake the compile-time check cannot see, because swapping the
    /// arms leaves both literals -- and so the relation between them -- intact.
    pub(super) const fn required_quorum(self) -> u32 {
        match self {
            Self::Envelope => crate::config::ENVELOPE_QUORUM,
            Self::PrefixImpacting => crate::config::PREFIX_QUORUM,
        }
    }

    /// Whether this class additionally requires admission
    /// (`field_preflight::PREFIX_IMPACT_ADMITTED`), which no target has.
    /// Prefix-impacting repair stays dormant; envelope repair never needs it.
    pub(super) const fn requires_target_opt_in(self) -> bool {
        matches!(self, Self::PrefixImpacting)
    }

    /// Whether a verdict of this class backed by `confirmations` may be applied
    /// before sending: the quorum first, then the content gate.
    pub(super) const fn gate(
        self,
        confirmations: u32,
        admits_prefix_impact: bool,
    ) -> Result<(), ClassRefusal> {
        if confirmations < self.required_quorum() {
            return Err(ClassRefusal::BelowQuorum);
        }
        if self.requires_target_opt_in() && !admits_prefix_impact {
            return Err(ClassRefusal::NoTargetOptIn);
        }
        Ok(())
    }
}

/// Which gate of a [`TransformClass`] refuses a confirmed verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClassRefusal {
    BelowQuorum,
    NoTargetOptIn,
}

/// What a repair does to a row's field once a rejection names it.
///
/// [`TransformClass`] says what a transform COSTS the request; this says what
/// it DOES. Closed: a new kind of repair is a new variant, never a value
/// derived from upstream text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldTransform {
    /// Remove the field. A rejection naming the temperatures it accepts moves
    /// the value to the nearest of them instead, for the attempt alone.
    Drop,
    /// Replace the field's value with the ONE member of `accepted` the
    /// rejection names. A rejection naming none, or several, repairs nothing:
    /// the substituted value is always the upstream's own answer.
    Rewrite { accepted: &'static [&'static str] },
    /// Lower a token limit to the ceiling the rejection names, only when that
    /// ceiling is below the value sent. Repaired for the attempt, and a learned
    /// ceiling also lowers a later request's limit before dispatch; it never
    /// raises one. A rejection naming a minimum raises the limit to it for the
    /// attempt alone.
    Ceiling,
    /// Replace the refused level with another member of `rank`, the closed
    /// level set in order. The persisted value is the bare level, decoded
    /// against `rank`. The row of "none" is replaced by the lowest listed level
    /// instead, and left out when the setting itself is refused, which is
    /// persisted as the last member of its `rank`, no level.
    RankedRewrite { rank: &'static [&'static str] },
    /// Raise the value to the minimum the rejection names, for the attempt
    /// alone. Holds no verdict.
    Raise,
}

impl FieldTransform {
    /// The closed set a persisted value for a row with this transform is
    /// decoded against, or `None` for a transform that carries no value.
    const fn value_slot(self) -> Option<ValueSlot> {
        match self {
            Self::Drop | Self::Raise => None,
            Self::Rewrite { accepted } => Some(ValueSlot::Shape(accepted)),
            Self::RankedRewrite { rank } => Some(ValueSlot::Shape(rank)),
            Self::Ceiling => Some(ValueSlot::Ceiling),
        }
    }
}

/// One row of the closed path-to-surface table: the qualified dotted path,
/// the request-side surface carrying it, what a repair does to it, the class
/// that decides which gates a pre-flight application must clear, and whether
/// a free token count validates the field.
#[derive(Clone, Copy, Debug)]
pub(super) struct FieldRepairRow {
    pub(super) path: &'static str,
    pub(super) surface: FieldSurface,
    pub(super) transform: FieldTransform,
    pub(super) class: TransformClass,
    /// Whether the upstream's token-count endpoint rejects this field the way
    /// a completion does, so a free count can re-check a verdict on it. Only
    /// such a row is ever probed.
    pub(super) count_tokens_validates: bool,
}

impl FieldRepairRow {
    /// Whether the `field:`-namespaced capability key `key` names this row.
    fn is_named_by(&self, key: &str) -> bool {
        crate::field_capability::field_capability_key(self.path).as_deref() == Some(key)
    }

    /// Whether a verdict on this row may hold `value`: a member of the row's
    /// closed set, or a token limit no lower than
    /// [`MIN_LEARNED_OUTPUT_CEILING`].
    fn can_learn(&self, value: VerdictValue) -> bool {
        match (self.transform.value_slot(), value) {
            (Some(ValueSlot::Shape(accepted)), VerdictValue::Shape(shape)) => {
                accepted.contains(&shape)
            }
            (Some(ValueSlot::Ceiling), VerdictValue::Ceiling(ceiling)) => {
                learned_ceiling_is_usable(ceiling)
            }
            _ => false,
        }
    }

    /// The value `req`, which carries this row, sends for its field, in the
    /// form a repair writes one. `None` for a value no repair could write.
    pub(super) fn sent_value(&self, req: &ChatRequest) -> Option<VerdictValue> {
        match (self.surface, self.transform) {
            (_, FieldTransform::Drop) => None,
            (_, FieldTransform::Ceiling) => emitted_max_tokens(req).map(VerdictValue::Ceiling),
            (_, FieldTransform::Raise) => sent_thinking_budget(req).map(VerdictValue::Ceiling),
            (FieldSurface::Effort(level), _) => Some(VerdictValue::Shape(level)),
            (FieldSurface::AnthropicThinkingType(_), _) => Some(VerdictValue::Shape(self.path)),
            (
                surface,
                FieldTransform::Rewrite { accepted: set }
                | FieldTransform::RankedRewrite { rank: set },
            ) => {
                let sent = surface.value_in(req)?;
                set.iter()
                    .copied()
                    .find(|member| *member == sent)
                    .map(VerdictValue::Shape)
            }
        }
    }
}

/// The row of one effort level: its path and surface spelled from the one
/// literal, ranked against the effort rank. One invocation per rank member,
/// in rank order, then the one of "none"; a test welds the invocations to the
/// rank.
macro_rules! effort_row {
    ($level:literal) => {
        effort_row!($level, routectl_providers::effort::VALID_EFFORT_TOKENS)
    };
    ($level:literal, $answers:path) => {
        FieldRepairRow {
            path: concat!("output_config.effort.", $level),
            surface: FieldSurface::Effort($level),
            transform: FieldTransform::RankedRewrite { rank: &$answers },
            class: TransformClass::Envelope,
            count_tokens_validates: false,
        }
    };
}

/// The CLOSED path-to-surface table: one row per qualified dotted path this
/// build knows how to repair.
///
/// Each path is one a real rejection envelope named, captured or quoted in a
/// public report, and its surface is the request-side carrier that produces
/// that wire field. A path outside this table and [`RAISED_FIELDS`] resolves to
/// no row, so it mutates nothing and repairs nothing -- the two are the whole
/// of what an L0 repair can act on.
///
/// `count_tokens_validates` is true only on a row a committed `count_tokens`
/// capture shows refusing the field the way a completion does: the display
/// row (`rejections/anthropic-api/count-tokens-thinking-display-enum.json`).
/// On every other row no captured token count has rejected the field, so a
/// count accepting one proves nothing. The count endpoint also carries no
/// `output_config`, so it cannot validate an adaptive thinking type and the
/// effort it pairs with.
const FIELD_REPAIRS: &[FieldRepairRow] = &[
    FieldRepairRow {
        path: "thinking.enabled.display",
        surface: FieldSurface::AnthropicThinkingDisplay,
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: true,
    },
    FieldRepairRow {
        path: "thinking.type.enabled",
        surface: FieldSurface::AnthropicThinkingType("enabled"),
        transform: FieldTransform::Rewrite {
            accepted: &["thinking.type.adaptive"],
        },
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: "thinking.type.disabled",
        surface: FieldSurface::AnthropicThinkingType("disabled"),
        transform: FieldTransform::Rewrite {
            accepted: &["thinking.type.adaptive", "thinking.type.between_tools"],
        },
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: "thinking.type.adaptive",
        surface: FieldSurface::AnthropicThinkingType("adaptive"),
        transform: FieldTransform::Rewrite {
            accepted: &["thinking.type.enabled"],
        },
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: "temperature",
        surface: FieldSurface::SamplingParam(SamplingParam::Temperature),
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: "top_p",
        surface: FieldSurface::SamplingParam(SamplingParam::TopP),
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: "presence_penalty",
        surface: FieldSurface::SamplingParam(SamplingParam::PresencePenalty),
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: "frequency_penalty",
        surface: FieldSurface::SamplingParam(SamplingParam::FrequencyPenalty),
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: "max_tokens",
        surface: FieldSurface::MaxTokens,
        transform: FieldTransform::Ceiling,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: PARALLEL_TOOL_CALLS_KEY,
        surface: FieldSurface::ParallelToolCalls,
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: SEARCH_RESULT_PATH,
        surface: FieldSurface::SearchResultBlock,
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    effort_row!("minimal"),
    effort_row!("low"),
    effort_row!("medium"),
    effort_row!("high"),
    effort_row!("xhigh"),
    effort_row!("max"),
    effort_row!("none", effort::OFF_ANSWERS),
];

/// The rows a refusal raises for the request at hand and nothing remembers.
///
/// Held apart from [`FIELD_REPAIRS`] because every row there can hold a
/// verdict: it orders chains, is planned before sending, claims a slot and is
/// reported. A row here is reached only by a rejection naming its minimum.
pub(super) const RAISED_FIELDS: &[FieldRepairRow] = &[FieldRepairRow {
    path: "thinking.enabled.budget_tokens",
    surface: FieldSurface::ThinkingBudget,
    transform: FieldTransform::Raise,
    class: TransformClass::Envelope,
    count_tokens_validates: false,
}];

/// The qualified dotted path of the test-only prefix-impacting row. Outside
/// the grounded table, so it can never collide with a real rejection's path.
#[cfg(test)]
pub(in crate::router) const TEST_PREFIX_IMPACTING_PATH: &str = "system.prompt.for.tests";

/// The EXACT system-prompt text the test-only prefix-impacting row's surface
/// recognizes.
///
/// A sentinel rather than "any system prompt" so this row stays confined to the
/// tests that opt into it: a broad predicate would give every fixture in the
/// suite that sets `system` a closed-table row it never asked for, and the
/// decisions, feature keys, and reactive candidates that follow from one.
/// Deliberately not a plausible prompt -- a fixture cannot match it by accident.
#[cfg(test)]
pub(in crate::router) const TEST_PREFIX_SENTINEL: &str =
    "routectl-test-only-prefix-impacting-surface-sentinel";

/// The qualified dotted path of the test-only refused-field row. Outside the
/// grounded table and every committed rejection fixture's paths.
#[cfg(test)]
pub(in crate::router) const TEST_UNSUPPORTED_PATH: &str = "routectl_test_unsupported_field";

/// The EXACT `user` value the test-only refused-field surface recognizes.
#[cfg(test)]
pub(in crate::router) const TEST_UNSUPPORTED_SENTINEL: &str =
    "routectl-test-only-unsupported-field-sentinel";

/// The qualified dotted path of the test-only rewrite row.
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub const TEST_REWRITE_PATH: &str = "routectl_test_rewrite_field";

/// The `chat_template_kwargs` key the test-only rewrite surface reads and
/// writes.
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub const TEST_REWRITE_KWARG: &str = "routectl_test_rewrite_kwarg";

/// The test-only rewrite row's closed accepted set. Two members, so a
/// rejection can name both.
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub const TEST_REWRITE_ACCEPTED: &[&str] =
    &["routectl-test-accepted-a", "routectl-test-accepted-b"];

/// The qualified dotted path of the test-only rewrite row whose write never
/// reads back.
#[cfg(test)]
pub(in crate::router) const TEST_NON_TAKING_PATH: &str = "routectl_test_non_taking";

/// The `chat_template_kwargs` key the non-taking rewrite surface reads.
#[cfg(test)]
pub(in crate::router) const TEST_NON_TAKING_KWARG: &str = "routectl_test_non_taking_kwarg";

/// The key the non-taking rewrite surface writes, which its read never sees.
#[cfg(test)]
pub(in crate::router) const TEST_NON_TAKING_SHADOW_KWARG: &str =
    "routectl_test_non_taking_shadow_kwarg";

/// The non-taking rewrite row's closed accepted set.
#[cfg(test)]
pub(in crate::router) const TEST_NON_TAKING_ACCEPTED: &[&str] = &["routectl-test-non-taking"];

/// The qualified dotted path of the test-only row a free count validates.
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub const TEST_RECHECK_PATH: &str = "routectl_test_recheck_field";

/// The `chat_template_kwargs` key the test-only re-check surface reads and
/// writes.
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub const TEST_RECHECK_KWARG: &str = "routectl_test_recheck_kwarg";

/// The qualified dotted path of the test-only ceiling row.
#[cfg(test)]
pub(in crate::router) const TEST_CEILING_PATH: &str = "routectl_test_ceiling_field";

/// The EXACT `max_tokens` the test-only ceiling surface recognizes.
#[cfg(test)]
pub(in crate::router) const TEST_CEILING_SENTINEL: u32 = 987_653;

/// Rows a TEST build adds to the closed table.
///
/// The grounded table ships no prefix-impacting row, so without this the
/// content gates that class is subject to would have no row to act on and
/// every branch of them would be unreachable -- and an unreachable gate is
/// one whose removal no test would notice. Kept as its own table rather than
/// a `cfg`'d element inside [`FIELD_REPAIRS`] so the grounded table's SIZE
/// stays assertable: a new permanent row must still be a deliberate edit
/// that updates the guard on that count.
#[cfg(test)]
const TEST_FIELD_REPAIRS: &[FieldRepairRow] = &[
    FieldRepairRow {
        path: TEST_PREFIX_IMPACTING_PATH,
        surface: FieldSurface::PrefixImpactingSystemForTests,
        transform: FieldTransform::Drop,
        class: TransformClass::PrefixImpacting,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: TEST_UNSUPPORTED_PATH,
        surface: FieldSurface::UnsupportedFieldForTests,
        transform: FieldTransform::Drop,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: TEST_CEILING_PATH,
        surface: FieldSurface::CeilingFieldForTests,
        transform: FieldTransform::Ceiling,
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
    FieldRepairRow {
        path: TEST_NON_TAKING_PATH,
        surface: FieldSurface::NonTakingRewriteForTests,
        transform: FieldTransform::Rewrite {
            accepted: TEST_NON_TAKING_ACCEPTED,
        },
        class: TransformClass::Envelope,
        count_tokens_validates: false,
    },
];

/// The test-only rewrite row, which [`FieldRepairTable::with_synthetic_rows`]
/// appends: no grounded row writes a value, so this is the only row a valued
/// verdict can be learned, persisted, or restated through in another crate's
/// tests.
#[cfg(any(test, feature = "test-utils"))]
const TEST_REWRITE_FIELD_REPAIRS: &[FieldRepairRow] = &[FieldRepairRow {
    path: TEST_REWRITE_PATH,
    surface: FieldSurface::RewriteFieldForTests,
    transform: FieldTransform::Rewrite {
        accepted: TEST_REWRITE_ACCEPTED,
    },
    class: TransformClass::Envelope,
    count_tokens_validates: true,
}];

/// The test-only row a free token count validates, which
/// [`FieldRepairTable::with_synthetic_rows`] appends: no grounded row is
/// count-validated, so this is the only row a re-check probe can be built from
/// in any test, in this crate or another.
#[cfg(any(test, feature = "test-utils"))]
const TEST_RECHECK_FIELD_REPAIRS: &[FieldRepairRow] = &[FieldRepairRow {
    path: TEST_RECHECK_PATH,
    surface: FieldSurface::RecheckFieldForTests,
    transform: FieldTransform::Drop,
    class: TransformClass::Envelope,
    count_tokens_validates: true,
}];

/// The grounded rows alone, without the rows a test build appends.
#[cfg(test)]
pub(super) const fn grounded_table() -> &'static [FieldRepairRow] {
    FIELD_REPAIRS
}

/// The rows of [`FieldRepairTable::default`], for unit tests that read the
/// table without a router.
#[cfg(test)]
pub(super) fn closed_table() -> &'static [FieldRepairRow] {
    FieldRepairTable::default().rows()
}

/// The closed table one router scans: which rows a rejection can name, a
/// request can carry, and a persisted verdict can resolve to.
///
/// A value rather than a global so the synthetic rows a test needs reach only
/// the router that asked for them. Outside a unit-test build the default is
/// the grounded rows alone, whatever features are enabled; the synthetic
/// rewrite and re-check rows arrive only through
/// `Router::with_synthetic_field_rows_for_tests`.
#[derive(Clone, Copy, Debug)]
pub struct FieldRepairTable {
    rows: &'static [FieldRepairRow],
    /// Which rows a lane may carry or name; see [`Self::for_lane`].
    scope: RowScope,
}

impl Default for FieldRepairTable {
    /// The grounded rows. A unit-test build also appends every test row, so
    /// the in-crate suites reach each branch without opting in per router.
    fn default() -> Self {
        #[cfg(test)]
        {
            Self::with_synthetic_rows()
        }
        #[cfg(not(test))]
        {
            Self {
                rows: FIELD_REPAIRS,
                scope: RowScope::All,
            }
        }
    }
}

impl FieldRepairTable {
    /// The grounded rows, then [`TEST_FIELD_REPAIRS`] (unit tests only), then
    /// [`TEST_REWRITE_FIELD_REPAIRS`] and [`TEST_RECHECK_FIELD_REPAIRS`], in
    /// that order, so a grounded row keeps its production precedence and the
    /// added rows sit behind it.
    ///
    /// The divergent surface is deliberately NOT a row here: its presence
    /// predicate answers `true` unconditionally, so a row for it would make
    /// every request carry it. It reaches `apply_candidate`'s fail-closed branch through
    /// [`FieldRepairPlan::apply_candidate`] instead.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn with_synthetic_rows() -> Self {
        use std::sync::LazyLock;

        static ROWS: LazyLock<Vec<FieldRepairRow>> = LazyLock::new(|| {
            let rows = FIELD_REPAIRS.iter();
            #[cfg(test)]
            let rows = rows.chain(TEST_FIELD_REPAIRS);
            rows.chain(TEST_REWRITE_FIELD_REPAIRS)
                .chain(TEST_RECHECK_FIELD_REPAIRS)
                .copied()
                .collect()
        });
        Self {
            rows: LazyLock::force(&ROWS).as_slice(),
            scope: RowScope::All,
        }
    }

    /// The grounded rows alone, which a unit-test build's default is not.
    #[cfg(test)]
    pub(crate) const fn grounded_only() -> Self {
        Self {
            rows: FIELD_REPAIRS,
            scope: RowScope::All,
        }
    }

    #[cfg(test)]
    pub(crate) const fn row_count(self) -> usize {
        self.rows.len()
    }

    /// Every row, whatever the view: what a persisted key, a probe payload
    /// or a census resolves against, so a verdict never strands on a view.
    pub(super) const fn rows(self) -> &'static [FieldRepairRow] {
        self.rows
    }

    /// The view a lane of `provider_kind` sending with `egress` reads: the
    /// rows its requests can carry and its rejections can name. A row outside
    /// the view admits no candidate, plans no pre-flight and resolves no
    /// rejection there. An unknown egress reads an empty view.
    pub(super) fn for_lane(
        self,
        provider_kind: &str,
        egress: Option<routectl_core::wire_check::EgressKind>,
    ) -> Self {
        Self {
            scope: RowScope::of_lane(provider_kind, egress),
            ..self
        }
    }

    /// The rows of this view, in table order.
    pub(super) fn lane_rows(self) -> impl Iterator<Item = &'static FieldRepairRow> {
        self.rows.iter().filter(move |row| self.scope.admits(row))
    }

    /// The row whose path is exactly `path`.
    pub(super) fn row_for_path(self, path: &str) -> Option<&'static FieldRepairRow> {
        self.rows.iter().find(|row| row.path == path)
    }

    /// The row of this view a `field:`-namespaced capability key names.
    pub(super) fn names_row(self, key: &str) -> Option<&'static FieldRepairRow> {
        self.lane_rows().find(|row| row.is_named_by(key))
    }

    /// The row a `field:`-namespaced capability key names, whatever the view.
    fn row_for_capability_key(self, key: &str) -> Option<&'static FieldRepairRow> {
        self.rows.iter().find(|row| row.is_named_by(key))
    }
}

/// `max_tokens` a probe body carries when its request set none, so a
/// reasoning state that composes the legacy Anthropic thinking shape (an
/// explicit budget) has a budget window to clamp into.
///
/// Small on purpose: `count_tokens` bills nothing and never generates, so
/// this only has to clear Anthropic's `[1024, max_tokens-1]` budget window.
const PROBE_THINKING_MAX_TOKENS: u32 = 2048;

/// Apply a probe payload's closed-table field and value onto `req`.
///
/// Resolved against the closed table, so a payload naming a path outside it
/// sets nothing and no probe can assemble an arbitrary envelope field. Which
/// rows a probe may ASK about is decided where payloads are captured
/// ([`recheck_payloads`]), the only production source of one.
pub(super) fn apply_probe_payload(
    table: FieldRepairTable,
    req: &mut ChatRequest,
    payload: &crate::probe_scheduler::ProbePayload,
) {
    let Some(row) = table.row_for_path(payload.field_path()) else {
        return;
    };
    row.surface.set_in(req, payload.field_value());
}

/// The count-validated closed-table rows `req` carries, each with the VALUE it
/// carries for that row -- the bounded capture a re-check probe is built from.
///
/// One accessor rather than a path list plus a separate value lookup: the
/// two must describe the same carrier, and splitting them is how a probe
/// comes to name one field while sending another's value.
pub(super) fn recheck_payloads(
    table: FieldRepairTable,
    req: &ChatRequest,
) -> impl Iterator<Item = (&'static str, String)> + use<'_> {
    table
        .rows()
        .iter()
        .filter(|row| row.count_tokens_validates)
        .filter_map(|row| row.surface.value_in(req).map(|value| (row.path, value)))
}

/// The provider kinds whose rejections a field stage may act on: each has a
/// rejection dialect in the parser and an egress the attributability decision
/// can classify. Every other kind is refused by [`attributable_field_lane`]
/// and by the lane gates that call [`field_repair_admits_kind`].
///
/// `openai-responses` is admitted for its effort refusals and for refusals
/// of a member the client sent: its lane view carries only the ranked effort
/// rows and, on the direct egress, the output limit row
/// ([`FieldRepairTable::for_lane`]), so every other refusal it acts on is a
/// carried member the generic arm removes.
/// Absent on purpose: `gemini`.
const FIELD_REPAIR_KINDS: &[&str] = &[
    ANTHROPIC_API_KIND,
    BEDROCK_KIND,
    OPENAI_COMPAT_KIND,
    OPENAI_RESPONSES_KIND,
];

/// `bedrock`, as `ProviderEntry::kind_str` spells it.
const BEDROCK_KIND: &str = routectl_core::provider_kind::config::BEDROCK;

/// `openai-compat`, as `ProviderEntry::kind_str` spells it.
const OPENAI_COMPAT_KIND: &str = routectl_core::provider_kind::config::OPENAI_COMPAT;

/// `openai-responses`, as `ProviderEntry::kind_str` spells it.
const OPENAI_RESPONSES_KIND: &str = routectl_core::provider_kind::config::OPENAI_RESPONSES;

/// The openai `error.code` that refuses a value of a named parameter. Lifted
/// out of `BadRequest` on every kind; a field rejection only on
/// openai-responses and openai-compat, and there for an effort level alone.
const OPENAI_UNSUPPORTED_VALUE_CODE: &str = "unsupported_value";

/// Whether a field stage may act on a lane of `provider_kind` at all.
pub(super) fn field_repair_admits_kind(provider_kind: &str) -> bool {
    FIELD_REPAIR_KINDS.contains(&provider_kind)
}

/// What the attributability decision admitted: the entry's kind, the egress
/// it sends with, and the base URL it egresses to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AttributableLane<'a> {
    pub(super) provider_kind: &'static str,
    pub(super) egress: routectl_core::wire_check::EgressKind,
    pub(super) base_url: std::borrow::Cow<'a, str>,
}

impl AttributableLane<'_> {
    /// Whether this lane's base URL names a local destination, where no field
    /// verdict is learned.
    fn is_local(&self) -> bool {
        crate::field_verdict::loopback_target_suppresses_minting(&self.base_url)
    }

    /// Whether a dispatch target expanded as `target_kind` sending with
    /// `target_egress` is still this lane. A reload may re-kind an entry, or
    /// repoint it between a Mantle sub-lane and its direct sibling under the
    /// same name, beneath a target expanded from the old entry; the verdict
    /// key carries the target's kind and the row scope the egress, so both
    /// must agree before either is keyed on.
    pub(super) fn matches_target(
        &self,
        target_kind: &str,
        target_egress: Option<routectl_core::wire_check::EgressKind>,
    ) -> bool {
        self.provider_kind == target_kind && target_egress == Some(self.egress)
    }
}

/// THE single attributability decision of every field stage that reads or
/// writes a verdict: the pre-flight planner, the clears of an accepted value,
/// the fidelity status read, probe activation, and the probe's pre-dial recheck
/// (the two probe stages further narrow the answer to a kind and upstream with
/// a free token count: `anthropic-api`, and `bedrock` on an Anthropic-family
/// model -- see `count_tokens::seat_can_count_tokens`). The reactive
/// `plan_field_carry` repairs wherever [`repairable_field_lane`] answers and
/// settles a verdict only where this one does.
///
/// Answers `Some` only when [`repairable_field_lane`] does and that lane's
/// base URL does not name a LOCAL destination
/// ([`AttributableLane::is_local`]).
pub(super) fn attributable_field_lane<'a>(
    config: &'a crate::config::Config,
    provider_name: &str,
    use_forwarded_credential: bool,
) -> Option<AttributableLane<'a>> {
    repairable_field_lane(config, provider_name, use_forwarded_credential)
        .filter(|lane| !lane.is_local())
}

/// The lane on which a rejection may be repaired for the request that drew it,
/// a local one included. Whether it may also teach is
/// [`attributable_field_lane`]'s answer.
///
/// Answers `Some` only when ALL of:
///
/// - the caller's own forwarded-credential fact is false. A target
///   authenticating with the CLIENT's bearer must not have its rejections
///   attributed to a routectl-owned seat: one client's rejection would mint a
///   permanent verdict steering every other client;
/// - the operator's OWN `[providers]` entry for `provider_name` exists;
/// - that entry's kind is one of [`FIELD_REPAIR_KINDS`];
/// - the entry's effective egress is classifiable from its configured fields
///   (`ProviderEntry::classifiable_egress_base_url`). A Mantle sub-lane
///   answers the endpoint its region derives, not its configured base URL,
///   and a region that names no endpoint answers nothing.
///
/// The forwarded fact is a PARAMETER rather than a per-site check because its
/// two sources differ -- the dispatch arms read a target's own
/// `use_forwarded_credential`, the probe stages have no target and read the
/// entry's `forwarded_base_url()` -- while the DECISION they feed must be one
/// decision. Passing the fact in is what lets the refusal set live here
/// whole: a stage that is narrower than another is exactly the asymmetry that
/// mints a verdict from evidence the acting arm had already rejected.
///
/// Read from the operator's entry rather than from a dispatch target because
/// the suppression predicate keys on the configured base URL, which no target
/// carries.
pub(super) fn repairable_field_lane<'a>(
    config: &'a crate::config::Config,
    provider_name: &str,
    use_forwarded_credential: bool,
) -> Option<AttributableLane<'a>> {
    if use_forwarded_credential {
        return None;
    }
    let entry = config.providers.get(provider_name)?;
    let provider_kind = entry.kind_str();
    if !field_repair_admits_kind(provider_kind) {
        return None;
    }
    Some(AttributableLane {
        provider_kind,
        egress: entry.egress_kind(),
        base_url: entry.classifiable_egress_base_url()?,
    })
}

/// The transform class of the closed-table row a `field:`-namespaced capability
/// key names, [`TransformClass::Envelope`] for a key naming a carried client
/// member no row names, or `None` for a key this build resolves neither way.
pub(super) fn transform_class_of_capability_key(
    table: FieldRepairTable,
    key: &str,
) -> Option<TransformClass> {
    table.row_for_capability_key(key).map_or_else(
        || carried_member_path_of_capability_key(table, key).map(|_| TransformClass::Envelope),
        |row| Some(row.class),
    )
}

/// The index-free carried-member path a `field:`-namespaced capability key
/// names, when no row of `table`'s view names the key: the drop the generic arm
/// learned, which carries no value and which no free count re-checks. A key
/// a row of the view names resolves to that row, never here; one whose row
/// belongs to other lanes stays the generic arm's on this one.
pub(super) fn carried_member_path_of_capability_key(
    table: FieldRepairTable,
    key: &str,
) -> Option<&str> {
    if table.names_row(key).is_some() {
        return None;
    }
    let path = crate::field_capability::field_capability_path(key)?;
    field_repair_step::is_carried_member_path(path).then_some(path)
}

/// Whether a negative on `feature_key` for the lane `state_key` of
/// `provider_kind` is recovered ONLY by the free token-count re-check.
///
/// True for a closed-table row a free count validates, on an `anthropic-api`
/// lane whose upstream has such a count. The kind is narrower than every kind
/// with a free count because the only committed capture of a count refusing a
/// field was taken on `anthropic-api`; widening it to `bedrock` needs a Bedrock
/// count capture showing the same refusal, since a count that ignored the
/// field would retract a correct negative. Such a negative does not decay into the generic
/// re-probe at its deadline: an ordinary successful completion that carried the
/// field cannot clear it, and only the queued re-check, acknowledged durable,
/// retracts it -- until [`crate::RECHECK_BACKSTOP`] past the deadline, when
/// `negative_lapsed` lets it lapse like any other.
/// Every other key -- a non-validated row, a lane of another kind or with no
/// free count to ask, a catalog capability, a beta flag -- keeps its decay.
pub fn negative_recovers_only_by_recheck(
    table: FieldRepairTable,
    state_key: &str,
    feature_key: &str,
    provider_kind: &str,
) -> bool {
    let validated = table
        .row_for_capability_key(feature_key)
        .is_some_and(|row| row.count_tokens_validates);
    validated
        && provider_kind == ANTHROPIC_API_KIND
        && crate::state_key::StateKey::parse(state_key).is_some_and(|lane| {
            super::count_tokens::seat_can_count_tokens(Some(provider_kind), lane.upstream())
        })
}

/// The value slot of the closed-table row a `field:`-namespaced capability key
/// names, or `None` when no row of this build's table names it or the row's
/// transform carries no value. What decides whether a persisted value token is
/// read at all: every other key's token is ignored.
pub fn value_slot_for_capability_key(table: FieldRepairTable, key: &str) -> Option<ValueSlot> {
    table
        .row_for_capability_key(key)
        .and_then(|row| row.transform.value_slot())
}

/// EVERY row of `table`'s view whose surface `req` carries, in table order.
///
/// The scan shared by the pre-flight planner (which considers every present
/// row, each gated on its own terms) and the reactive admission (which
/// repairs one row per attempt, but must be able to attribute a rejection to
/// ANY present row rather than only the first -- see
/// [`Router::plan_field_carry`]).
///
/// Table order is the ENUMERATION order and nothing else: each row's
/// decision is computed from that row's own class, verdict, and gates, so
/// reordering the table reorders the records without changing any of them.
pub(super) fn present_rows(
    table: FieldRepairTable,
    req: &ChatRequest,
) -> impl Iterator<Item = FieldRepairRow> + '_ {
    table
        .lane_rows()
        .filter(|row| row.surface.present_in(req))
        .copied()
}

/// The request-side field-verdict feature keys `req` currently grounds.
///
/// Widens the chain's feature-key vocabulary with the `field:<path>` keys the
/// closed table can mint today, so an acting field verdict participates in
/// the existing stable partition
/// ([`Router::filter_chain_for_request`]) as a catalog capability does, except
/// that one pre-flight answers before sending keeps its target's place. Read
/// through the same rows and the same
/// carrier-presence check a repair itself uses: no second detector, no
/// duplicated carrier logic. A request grounding no closed-table surface
/// yields an empty vector, leaving every caller's derived key list exactly
/// as it was before this function existed.
///
/// The scan reads whatever view `table` is. Its production caller,
/// [`request_feature_keys`], passes the router's unscoped table; see there
/// for what that means for a lane. The unscoped view leaves out a row confined
/// to some egresses ([`RowScope::All`]), so a learned verdict on
/// `parallel_tool_calls`, `searchResult` or an effort of "none" changes what its
/// target is sent, never the chain order.
pub(super) fn grounded_field_feature_keys(
    table: FieldRepairTable,
    req: &ChatRequest,
) -> Vec<String> {
    present_rows(table, req)
        .filter_map(|row| crate::field_capability::field_capability_key(row.path))
        .collect()
}

/// The full act-side feature-key vocabulary for `req`: the pure catalog keys
/// [`crate::feature_keys::derive_feature_keys`] derives,
/// [`crate::feature_keys::FORCED_TOOL_CHOICE`] when `tool_choice` forces a
/// tool call, the history keys
/// [`crate::feature_keys::derive_history_feature_keys`] reads off its
/// messages, plus the one grounded field key [`grounded_field_feature_keys`]
/// can mint for it.
///
/// This is the widened vocabulary every routing, learn, observe, and count
/// call site that must treat a catalog capability and a field verdict alike
/// uses. The diagnostic-only feature-naming-drift path is deliberately NOT
/// one of those call sites: a field verdict is never a feature-naming-table
/// candidate, so that diagnostic stays on the bare catalog derivation.
///
/// The keys describe CLIENT input. They are built once per request, before
/// any target is chosen, while what an egress emits depends on that target:
/// `field:max_tokens` names a limit the client sent, never one an egress
/// fills for a client that sent none.
///
/// The field keys are NOT scoped by lane or provider kind: with no target
/// chosen there is no lane view to apply, so `table` is the unscoped table
/// and a request can carry a `field:` key for a row some lane in its chain
/// never admits (an effort row on an openai-compat lane, say). Such a key
/// is inert there: every live path that mints a field verdict (rejection
/// resolution, reactive repair, pre-flight, the probe seat) reads the
/// target's lane view ([`FieldRepairTable::for_lane`]), so a verdict reaches
/// the registry only through a view that admits its row. The chain filter
/// never hard-refuses a request over a field key. A consumer that needs
/// lane-accurate keys scopes them itself.
pub(super) fn request_feature_keys(table: FieldRepairTable, req: &ChatRequest) -> Vec<String> {
    crate::feature_keys::derive_feature_keys(
        req.tools.as_deref().unwrap_or(&[]),
        req.provider_extras.as_ref(),
        req.response_format.as_ref(),
    )
    .into_iter()
    .chain(
        crate::feature_keys::tool_choice_force(req.tool_choice.as_ref())
            .map(|_| crate::feature_keys::FORCED_TOOL_CHOICE.to_string()),
    )
    .chain(crate::feature_keys::derive_history_feature_keys(
        &req.messages,
    ))
    .chain(grounded_field_feature_keys(table, req))
    .collect()
}

/// The closed-table row an upstream rejection named and what it refused, or
/// `None` when the class cannot carry a field rejection or the parser named
/// no row.
///
/// The row is the table's own `&'static` entry, never a string built from
/// upstream text: a repair can only ever act on a table row, so no caller
/// downstream can hold a path the table does not know. That is also what
/// keeps upstream bytes out of the operator-facing WARN, which renders the
/// row's literal.
///
/// The class is read FIRST, so the parser is never consulted for a class
/// that cannot carry a field rejection.
///
/// `sent` is the effort level the refused attempt's egress body carried; a
/// caller with no record of that body passes [`SentEffort::Unknown`], and an
/// effort refusal then names no row.
pub(super) fn rejected_field(
    table: FieldRepairTable,
    class: &FailureClass,
    err: &Error,
    provider_kind: &str,
    egress: Option<routectl_core::wire_check::EgressKind>,
    sent: SentEffort,
) -> Option<NamedRejection> {
    let is_effort_value = refuses_a_chat_value(class, provider_kind);
    if !is_effort_value && !class_can_name_a_field(class, provider_kind) {
        return None;
    }
    #[cfg(test)]
    if let provisional::Injected::Resolution(named) = provisional::injected() {
        return named;
    }
    let status = super::class_observe::upstream_facts(err).status?;
    parse_rejection(
        table,
        provider_kind,
        egress,
        status,
        err.parsed_body(),
        sent,
    )
    .filter(|named| !is_effort_value || is_ranked(named.row))
}

/// Whether `class` is OpenAI's refusal of a parameter's value on a Chat lane.
/// It names a row for an effort level alone, as on openai-responses: no other
/// value refusal of that code is grounded there.
pub(super) fn refuses_a_chat_value(class: &FailureClass, provider_kind: &str) -> bool {
    provider_kind == OPENAI_COMPAT_KIND
        && matches!(
            class,
            FailureClass::FeatureUnsupported { capability }
                if capability == OPENAI_UNSUPPORTED_VALUE_CODE
        )
}

/// The egress of the direct lane of `provider_kind`, the one a test naming
/// only a kind means: Invoke for `bedrock`, never a Mantle sub-lane.
#[cfg(test)]
pub(super) fn direct_egress(provider_kind: &str) -> Option<routectl_core::wire_check::EgressKind> {
    use routectl_core::provider_kind::config as kind;
    use routectl_core::wire_check::EgressKind;
    match provider_kind {
        kind::ANTHROPIC_API => Some(EgressKind::AnthropicApi),
        kind::BEDROCK => Some(EgressKind::BedrockInvoke),
        kind::OPENAI_COMPAT => Some(EgressKind::OpenaiCompat),
        kind::OPENAI_RESPONSES => Some(EgressKind::OpenaiResponses),
        kind::GEMINI => Some(EgressKind::Gemini),
        _ => None,
    }
}

/// Whether a failure class, on a lane of `provider_kind`, can carry a
/// field-naming rejection at all.
///
/// A field rejection is a caller-shaped 4xx: the upstream read the envelope
/// and refused one field in it. Every other class -- auth, rate limiting,
/// transport, overload, server error -- says nothing about the envelope's
/// shape, so a repair driven by one would drop a field over an unrelated
/// fault and then learn a permanent negative from it.
///
/// `BadRequest` on every kind, plus lifted feature-unsupported tokens: the
/// `unsupported_parameter` code on openai-compat and openai-responses, which
/// the classifier lifts out of `BadRequest` and which is precisely the code
/// that refuses a named parameter; and the openai-responses
/// `unsupported_value` code, the code a refused effort level arrives with
/// there, admitted only because that lane's readers take a bare value refusal
/// for an effort level alone. The region token refuses no field on any kind. A subset of
/// the generic learner's deterministic-class gate
/// ([`super::capability_learn::f2_class_is_deterministic`]); the field arm runs
/// first and the two learners never claim the same path (pinned by the
/// disjointness test over the closed table).
pub(super) fn class_can_name_a_field(class: &FailureClass, provider_kind: &str) -> bool {
    match class {
        FailureClass::BadRequest => true,
        FailureClass::FeatureUnsupported { capability } => {
            (provider_kind == OPENAI_COMPAT_KIND && capability == OPENAI_UNSUPPORTED_CODE)
                || (provider_kind == OPENAI_RESPONSES_KIND
                    && (capability == OPENAI_UNSUPPORTED_VALUE_CODE
                        || capability == OPENAI_UNSUPPORTED_CODE))
        }
        _ => false,
    }
}

/// How a rejection eligible to name a field failed to resolve a repair row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnresolvedFieldRejection {
    /// The parser located no field path in the rejection at all.
    Unlocated,
    /// The parser located a path the lane's repair table resolved no row for.
    NamedNoRow,
}

/// Whether a dispatch walk can SETTLE an envelope-field verdict.
///
/// A settlement mutates the shared learned registry and returns an event row
/// its caller drains to the capability-event ledger. A walk whose caller keeps
/// no such row cannot settle: the mutation would persist while the row was
/// dropped, which is the state a warm rebuild resurrects a verdict from. So
/// the capability is a REQUIRED, explicit argument at the admission -- a new
/// call site has to state which it is, and the non-settling answer makes the
/// whole arm inert rather than trusting a caller to drop the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FieldSettlementMode {
    /// The caller drains `DispatchMeta`'s learned / cleared rows to the
    /// ledger, so this walk may persist and clear verdicts.
    Settling,
    /// The caller discards the dispatch metadata, so this walk must not touch
    /// resident state: it computes and may repair for the answer it returns,
    /// and learns nothing either way. Every walk on a local target is planned
    /// this way too, whatever its caller can settle.
    NonSettling,
}

#[path = "field_repair_effort.rs"]
mod effort;
use effort::RowScope;

#[path = "field_repair_step.rs"]
mod field_repair_step;

pub(super) use effort::ranked_pick;
pub(super) use effort::{LEFT_OUT, is_ranked, off_capability_key, states_off};
#[cfg(test)]
use field_repair_step::FieldEdit;
pub(super) use field_repair_step::FieldRepairPlan;
use field_repair_step::{FieldRepairCandidate, GuardAdmission};
pub(super) use field_repair_step::{
    INFERENCE_GEO_KEY, MemberOwner, carried_member_paths, carries_member, is_chosen_region,
    member_drop_loses_choice, states_client_choice, without_carried_member,
};

impl Router {
    /// Claim the envelope-field repair slot for EVERY closed-table field the
    /// attempt carries toward `target`, or `None` when this attempt can settle
    /// none.
    ///
    /// Admitted BEFORE dispatch and WITHOUT touching the request, mirroring
    /// the reasoning-replay carry admission. Pre-dispatch admission is what
    /// makes both settlements reachable: the identity of a field the request
    /// carries is derivable from the closed table alone, so a request whose
    /// field is ACCEPTED can clear a resident verdict while a request whose
    /// field is REJECTED can commit one. An admission driven off the rejection
    /// instead could only ever commit, and a verdict that can be minted but
    /// never cleared decays instead of being disproved.
    ///
    /// Every present row is admitted, not only the first: the REJECTION decides
    /// which row is repaired, and the upstream can name any carried field. An
    /// admission holding only the first present row would leave a rejection
    /// naming a later row unrepairable on that lane forever. The first
    /// [`FieldRepairPlan::apply_named`] releases every other candidate's guard;
    /// a later repair claims its row again through the same admission.
    ///
    /// This is NOT a pre-flight rewrite: nothing here reads a resident verdict
    /// in order to modify the outgoing request. An acting verdict claims no
    /// slot here, whether pre-flight rewrote the row from it or stood down:
    /// the row is admitted keyed and guardless, so an accepted request clears
    /// nothing, and a step repairing it claims the slot only to replace the
    /// verdict's value. A row pre-flight restored as its canary is dropped:
    /// the canary alone repairs and settles it.
    ///
    /// With the learned-capability switch off the walk is planned as
    /// [`FieldSettlementMode::NonSettling`] whatever its caller can settle:
    /// the switch withdraws authority over learned state, not the immediate
    /// repair of a rejection. Such a plan reads no resident verdict, claims no
    /// slot, and holds no guard to commit or clear through.
    ///
    /// A target whose base URL names a local destination is planned the same
    /// way: its rejection still says what to change for the request at hand,
    /// but not what the configured wire format accepts, so every request is
    /// sent as asked and repaired again.
    ///
    /// Every refusal is a refusal to ACT, checked before any state is claimed:
    ///
    /// - the target's provider kind is not one field repair acts on;
    /// - the target authenticates with a FORWARDED client credential;
    /// - the attempt carries no field in the closed table, so no L0 drop could
    ///   change what goes upstream;
    /// - the lane would rewrite the minted key, so no verdict may be minted for
    ///   it;
    /// - for a given row, it is this request's canary, or the admission is
    ///   refused (a purge lease, a stale read) -- which drops that ROW from the
    ///   plan, leaving its siblings admitted. A row whose slot a concurrent
    ///   request holds, one pre-flight rewrote, and one whose acting verdict
    ///   it stood down for stay admitted without a guard. So does a row whose value
    ///   does not test a refusal ([`FieldSurface::retests_refusal`]): its
    ///   success clears nothing, and a repair of it claims the slot then.
    ///
    /// `None` when NO row survived, so a caller's `Some` always names at least
    /// one repairable candidate.
    ///
    /// The returned plan holds the guards. A caller that drops it without
    /// settling releases every slot and learns nothing, so an arm whose later
    /// conditions decline leaves no residue.
    pub(super) fn plan_field_carry<'a>(
        &'a self,
        target: &DispatchTarget,
        attempt_req: &ChatRequest,
        mode: FieldSettlementMode,
        now: Instant,
        preflighted: &[PreflightedRow],
    ) -> Option<FieldRepairPlan<'a>> {
        let admission = self.learning_admission();
        let mode = if admission.is_some() {
            mode
        } else {
            FieldSettlementMode::NonSettling
        };
        let provider_kind = target.provider_kind?;
        if !field_repair_admits_kind(provider_kind) {
            return None;
        }
        // A forwarded-credential target authenticates with the CLIENT's own
        // bearer, which makes its rejection unattributable to this seat in the
        // way a verdict claims: routectl owns no credential there, the upstream
        // behind it is whatever that bearer reaches, and the same configured
        // entry serves every client that presents one. Minting a permanent,
        // routing-affecting negative from one client's rejection would steer
        // every other client's traffic. Refused BEFORE the body is read, the
        // budget is drawn, or a guard is claimed, so such a target is untouched
        // rather than repaired-then-unlearned.
        if target.use_forwarded_credential {
            return None;
        }
        // Read from the operator's own provider entry rather than from the
        // dispatch target: the suppression predicate keys on the configured
        // base URL, and the target carries none. The decision answers only
        // for the kinds this stage acts on, so every other kind fails closed
        // here as well as at the kind check above.
        //
        // The forwarded fact comes from the TARGET here -- the chain derived it
        // for this dispatch -- and the rest of the refusal set lives in the
        // shared decision.
        let lane = repairable_field_lane(
            &self.config,
            &target.provider_name,
            target.use_forwarded_credential,
        )?;
        if !lane.matches_target(provider_kind, target.egress_kind) {
            return None;
        }
        // Decided before any admission is asked for: a guardless plan cannot
        // hold a slot, so a local target neither learns nor keeps a sibling
        // request from repairing.
        let local = lane.is_local();
        let mode = if local {
            FieldSettlementMode::NonSettling
        } else {
            mode
        };
        // The identities come from the CLOSED TABLE plus the request, never
        // from upstream text: every row whose surface this attempt actually
        // carries, in table source order.
        let table = self
            .field_repair_table()
            .for_lane(provider_kind, Some(lane.egress));
        let candidates: Vec<FieldRepairCandidate<'a>> = present_rows(table, attempt_req)
            .filter_map(|row| {
                // A NON-SETTLING walk admits the row guardless: it repairs for
                // the answer it returns and can persist nothing, so it claims
                // no single-flight slot (any settling request may take it),
                // reads no resident verdict, and is structurally unable to
                // mint or clear -- the guard it would need does not exist on
                // its candidate.
                let Some(admission) = admission.filter(|_| mode == FieldSettlementMode::Settling)
                else {
                    return Some(FieldRepairCandidate::unsettled(row));
                };
                let key =
                    FieldVerdictKey::new(target.learned_lane.as_ref()?, row.path, provider_kind)?;
                // Read before the admission: the verdict pre-flight acted on
                // may have lapsed since, and no longer answer as acting.
                let handled = preflighted.iter().find(|row| match row {
                    PreflightedRow::Changed(handled) | PreflightedRow::Retested(handled) => {
                        *handled == key
                    }
                });
                let is_changed = match handled {
                    Some(PreflightedRow::Retested(_)) => return None,
                    Some(PreflightedRow::Changed(_)) => true,
                    None => false,
                };
                if is_changed || !row.surface.retests_refusal(attempt_req) {
                    return Some(FieldRepairCandidate::claimable(row, key));
                }
                match self.field_verdicts().admit_provisional_as(
                    &key,
                    &lane.base_url,
                    admission,
                    now,
                ) {
                    FieldAdmission::Admitted(guard) => {
                        Some(FieldRepairCandidate::admitted(row, key, guard))
                    }
                    // A verdict already acts but the field still went out because
                    // pre-flight stood down: a repair claims it only to replace
                    // its value.
                    FieldAdmission::Acting => Some(FieldRepairCandidate::claimable(row, key)),
                    // A sibling holds the slot: repair this attempt guardless, so
                    // nothing here commits or clears a verdict.
                    FieldAdmission::Contended => Some(FieldRepairCandidate::unsettled(row)),
                    FieldAdmission::Refused => None,
                }
            })
            .collect();
        // A request carrying no closed-table field may still carry a client
        // member the generic arm can remove, so it keeps a plan with no row
        // candidate; one carrying neither has nothing to repair.
        if candidates.is_empty() && !field_repair_step::carries_unmodeled_members(attempt_req) {
            return None;
        }
        let reclaim = match (mode, admission, target.learned_lane.as_ref()) {
            (FieldSettlementMode::Settling, Some(admission), Some(learned_lane)) => {
                Some(GuardAdmission {
                    registry: self.field_verdicts(),
                    lane: learned_lane.clone(),
                    provider_kind,
                    base_url: lane.base_url,
                    admission,
                    exits: &self.metrics.field_chain_steps,
                })
            }
            _ => None,
        };
        let plan =
            FieldRepairPlan::admitted(candidates, fidelity_dialect(target, attempt_req), reclaim);
        Some(plan.on_local_target(local))
    }

    /// What the rejection `err`, natively classified as `native_class`,
    /// refused at a closed-table row whose SURFACE is `surface`, or `None`
    /// when it names no such row.
    ///
    /// THE single implementation of "did the upstream name this mutation", shared
    /// by the reactive plan's own candidate selection ([`FieldRepairPlan::apply_named`])
    /// and the canary's repaired retry (see [`super::field_preflight`]). Two
    /// copies would be two answers to one question, and the one that drifted
    /// would either repair over an unrelated fault or decline a rejection it was
    /// built to handle.
    ///
    /// The NATIVE class is the input: the repair decision reads what the
    /// upstream actually returned, so a 429 or a 503 never becomes an
    /// envelope-field repair that drops a field over a rate limit and then
    /// mints a permanent verdict from it.
    ///
    /// Compared on the surface rather than the path string: the surface is what
    /// the drop acts on, and two rows sharing one surface would be the same
    /// mutation under two identities.
    ///
    pub(super) fn rejection_names_field_surface(
        table: FieldRepairTable,
        surface: FieldSurface,
        native_class: &FailureClass,
        err: &Error,
        provider_kind: &str,
        egress: Option<routectl_core::wire_check::EgressKind>,
    ) -> Option<NamedRejection> {
        rejected_field(
            table,
            native_class,
            err,
            provider_kind,
            egress,
            SentEffort::Unknown,
        )
        .filter(|named| named.row.surface == surface)
    }

    /// Why a rejection eligible to name a field resolved to no repair row, or
    /// `None` when it is not eligible or a row was resolved.
    ///
    /// Resolution reads the SAME resolver the repair's own candidate selection
    /// uses, without the sent effort level, so a located effort path or one
    /// ending in an array index resolves no row here and is `NamedNoRow`.
    pub(super) fn unresolved_field_rejection(
        table: FieldRepairTable,
        native_class: &FailureClass,
        err: &Error,
        provider_kind: &str,
        egress: Option<routectl_core::wire_check::EgressKind>,
    ) -> Option<UnresolvedFieldRejection> {
        if !class_can_name_a_field(native_class, provider_kind) {
            return None;
        }
        if rejected_field(
            table,
            native_class,
            err,
            provider_kind,
            egress,
            SentEffort::Unknown,
        )
        .is_some()
        {
            return None;
        }
        #[cfg(test)]
        if matches!(
            provisional::injected(),
            provisional::Injected::Resolution(None)
        ) {
            return Some(UnresolvedFieldRejection::NamedNoRow);
        }
        let located = super::class_observe::upstream_facts(err)
            .status
            .and_then(|status| {
                super::rejection_parser::rejected_wire_path(
                    provider_kind,
                    egress,
                    status,
                    err.parsed_body(),
                )
            })
            .is_some();
        Some(if located {
            UnresolvedFieldRejection::NamedNoRow
        } else {
            UnresolvedFieldRejection::Unlocated
        })
    }

    /// Record that the field repair fired for this request, for the
    /// field-repair WARN emitted at request resolution, and count it.
    ///
    /// The WARN reports each repair; the counter is what answers "how often
    /// does this arm fire" without depending on a log level, so both are driven
    /// from here and cannot disagree about whether a repair happened.
    ///
    /// A drop that cost the client something, a refused VALUE or a choice of
    /// its own, is recorded under its own action token and counted as lossy,
    /// so an operator can tell it apart from a drop that cost nothing.
    ///
    /// The record's handle is stamped on the plan's latest step, which settles
    /// THIS record, so a later repair elsewhere in the walk cannot take its
    /// outcome.
    pub(super) fn note_field_repair(
        &self,
        meta: &mut DispatchMeta,
        target: RepairTarget<'_>,
        plan: &mut FieldRepairPlan<'_>,
    ) {
        let record = plan
            .latest_record()
            .expect("a reported repair names the row it repaired");
        let handle = self.record_field_repair(meta, target, record);
        plan.stamp_latest(handle);
    }

    /// Record the generic arm's removal of a client's carried member or a
    /// `payload_extras` setting, the latest member step of `plan`, and stamp its
    /// handle on that step.
    ///
    /// The record's `field_path` is the closed token
    /// [`FIELD_PATH_CARRIED_MEMBER`]; the member's index-free path rides in
    /// `member_path`, sanitized, since its segments are names the client or the
    /// config chose.
    pub(super) fn note_member_repair(
        &self,
        meta: &mut DispatchMeta,
        target: RepairTarget<'_>,
        plan: &mut FieldRepairPlan<'_>,
    ) {
        let (member, action) = plan
            .latest_member_record()
            .expect("a reported member repair names the member it removed");
        let handle = self.record_field_repair(
            meta,
            target,
            RepairRecord {
                field_path: FIELD_PATH_CARRIED_MEMBER,
                action,
                pick: None,
            },
        );
        if let Some(record) = meta.field_repairs.get_mut(handle.0) {
            record.member_path = Some(sanitize_for_log(&member));
        }
        plan.stamp_latest_member(handle);
    }

    /// Record a field repair by the path it repaired and its action token:
    /// the shared recorder behind [`Self::note_field_repair`] and the canary's
    /// repair, so both report through one summary and one set
    /// of counters, and the lossy counter reads [`repair_action_is_lossy`].
    pub(super) fn note_field_repair_at(
        &self,
        meta: &mut DispatchMeta,
        target: RepairTarget<'_>,
        field_path: &'static str,
        action: &'static str,
    ) -> FieldRepairHandle {
        let record = RepairRecord {
            field_path,
            action,
            pick: None,
        };
        self.record_field_repair(meta, target, record)
    }

    fn record_field_repair(
        &self,
        meta: &mut DispatchMeta,
        target: RepairTarget<'_>,
        record: RepairRecord,
    ) -> FieldRepairHandle {
        let RepairRecord {
            field_path,
            action,
            pick,
        } = record;
        let handle = FieldRepairHandle(meta.field_repairs.len());
        meta.field_repairs.push(super::FieldRepair {
            action,
            state_key: sanitize_for_log(target.state_key),
            lane: target.lane.map_or_else(
                || super::field_verdict_observability::LANE_TALLY_OTHER.to_string(),
                StateKey::for_log,
            ),
            field_path,
            reason: FIELD_REASON_UPSTREAM_REJECTION,
            repair_attempted: true,
            repair_succeeded: false,
            learned: false,
            refused_level: pick.map(|pick| pick.refused),
            chosen_level: pick.map(|pick| pick.chosen),
            direction: pick.map(|pick| pick.direction.token()),
            member_path: None,
            config: None,
        });
        self.metrics.incr_field_repair_attempted();
        if repair_action_is_lossy(action) {
            self.metrics.incr_field_repair_lossy(target.lane);
        }
        handle
    }

    /// Record that the repaired retry behind `repair` succeeded, and whether
    /// that outcome persisted a verdict. Both booleans move together because a
    /// committed verdict is exactly a succeeded repair -- recording them at
    /// separate sites is how a summary comes to claim one without the other.
    pub(super) fn note_field_repair_succeeded(
        &self,
        meta: &mut DispatchMeta,
        repair: FieldRepairHandle,
        learned: bool,
    ) {
        if let Some(record) = meta.field_repairs.get_mut(repair.0) {
            record.repair_succeeded = true;
            record.learned = learned;
        }
        self.metrics.incr_field_repair_succeeded();
        if learned {
            self.metrics.incr_field_verdicts_learned();
        }
    }
}

/// The repaired target's two identities: the runtime state key and the
/// learned lane the lossy tally and the WARN's `lane` field key on.
#[derive(Clone, Copy, Debug)]
pub(super) struct RepairTarget<'a> {
    pub(super) state_key: &'a str,
    pub(super) lane: Option<&'a StateKey>,
}

/// One repair as its record names it: the closed-table path, the action
/// token, and the ranked pick when the repair rewrote an effort level.
#[derive(Clone, Copy, Debug)]
struct RepairRecord {
    field_path: &'static str,
    action: &'static str,
    pick: Option<effort::RankedPick>,
}

/// Which of a request's repair records a walk settles: the position the
/// recorder pushed it at. Records are only ever appended, so a handle stays
/// valid for the whole request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FieldRepairHandle(usize);

/// Emit the envelope-field repair WARN for a resolved request: one line per
/// repair that fired, in the order they fired, and none otherwise. Content-free
/// by construction: closed-set tokens, the closed table's own path literal, and
/// booleans -- never the upstream body, the rejected field's VALUE, or the
/// session key. The ranked-pick fields are rank tokens, and a repair with no
/// pick records none of them, so its line keeps only the fields above. The
/// request span already supplies `request_id` correlation across the hops.
///
/// A change to a value the config alone set is on every request, so its line is
/// DEBUG; [`Router::warn_config_settings`] names the setting once.
pub(super) fn emit_field_repair(meta: &DispatchMeta) {
    for record in &meta.field_repairs {
        macro_rules! emit {
            ($level:ident) => {
                tracing::$level!(
                    action = record.action,
                    state_key = %sanitize_for_log(&record.state_key),
                    lane = %sanitize_for_log(&record.lane),
                    field_path = record.field_path,
                    reason = record.reason,
                    repair_attempted = record.repair_attempted,
                    repair_succeeded = record.repair_succeeded,
                    learned = record.learned,
                    refused_level = record.refused_level,
                    chosen_level = record.chosen_level,
                    direction = record.direction,
                    member_path = record.member_path.as_deref(),
                    "{FIELD_REPAIR_EVENT}",
                )
            };
        }
        if is_config_alone(record.config.as_ref()) {
            emit!(debug);
        } else {
            emit!(warn);
        }
    }
}

/// Whether a change was made to a value of the config the client did not set.
pub(super) fn is_config_alone(config: Option<&super::config_value::ConfigSetting>) -> bool {
    config.is_some_and(|setting| !setting.is_clients_too)
}

/// Message/event name of the field-repair WARN. Stable, greppable,
/// closed-set.
const FIELD_REPAIR_EVENT: &str = "envelope_field_repaired";

/// Test-only injection of a field resolution, standing in for the parser.
///
/// Arms downstream of the parser -- the drop, the shared budget, the two-phase
/// settlement, the persistence, the WARN -- are covered over the full closed
/// table, test rows included, and over rejection shapes no committed envelope
/// produces. This is the seam those tests resolve through; no production path
/// reads it.
///
/// Thread-local because a `#[tokio::test]` drives its future to completion on
/// the test's own thread, so an injection set in a test body is visible
/// inside the dispatch it drives and invisible to every sibling test running
/// concurrently. That property is asserted rather than assumed
/// (`the_injected_resolution_is_visible_inside_a_dispatch`).
#[cfg(test)]
pub(in crate::router) mod provisional {
    use std::cell::Cell;

    use routectl_core::capability::SignalTier;

    use super::super::rejection_parser::{NamedRejection, RejectionKind, RejectionValue};
    use super::closed_table;

    /// This thread's injection state.
    #[derive(Clone, Copy, Debug)]
    pub(super) enum Injected {
        /// No injection: the live parser answers.
        None,
        /// The parser is replaced by this answer. `None` is an injected path
        /// with no closed-table row: it resolves to nothing and must not fall
        /// through to the parser.
        Resolution(Option<NamedRejection>),
    }

    thread_local! {
        static INJECTED: Cell<Injected> = const { Cell::new(Injected::None) };
    }

    pub(super) fn injected() -> Injected {
        INJECTED.with(Cell::get)
    }

    /// Make every field rejection on this thread name `path` as a refused
    /// FIELD, attributed self-identifyingly, until the returned guard drops.
    ///
    /// Visible to the whole `router` module rather than to `field_repair`
    /// alone: the canary settlement's coverage lives in a sibling sidecar and
    /// needs the SAME seam.
    pub(in crate::router) fn inject(path: &str) -> Injection {
        inject_with_tier(path, SignalTier::SelfIdentifying)
    }

    /// [`inject`], with the attribution tier the resolution carries.
    pub(in crate::router) fn inject_with_tier(path: &str, tier: SignalTier) -> Injection {
        inject_resolution(path, tier, RejectionKind::UnsupportedField, None)
    }

    /// Make every field rejection on this thread name `path` as a refused
    /// VALUE carrying `value`, attributed self-identifyingly, until the
    /// returned guard drops. The value is injected as given, whatever the
    /// row's transform: what a mismatched pairing does is the repair's call.
    pub(in crate::router) fn inject_value(path: &str, value: RejectionValue) -> Injection {
        inject_value_with_tier(path, value, SignalTier::SelfIdentifying)
    }

    /// [`inject_value`], with the attribution tier the resolution carries.
    pub(in crate::router) fn inject_value_with_tier(
        path: &str,
        value: RejectionValue,
        tier: SignalTier,
    ) -> Injection {
        inject_resolution(path, tier, RejectionKind::InvalidValue, Some(value))
    }

    fn inject_resolution(
        path: &str,
        tier: SignalTier,
        kind: RejectionKind,
        value: Option<RejectionValue>,
    ) -> Injection {
        let named = closed_table()
            .iter()
            .find(|row| row.path == path)
            .map(|row| NamedRejection {
                row,
                tier,
                kind,
                value,
                echoed_limit: None,
            });
        INJECTED.with(|slot| slot.set(Injected::Resolution(named)));
        Injection
    }

    /// Clears the thread's injection on drop, so one test cannot leak a
    /// resolution into another test that reuses its thread.
    pub(in crate::router) struct Injection;

    impl Drop for Injection {
        fn drop(&mut self) {
            INJECTED.with(|slot| slot.set(Injected::None));
        }
    }
}

#[cfg(test)]
#[path = "field_repair_tests.rs"]
mod field_repair_tests;

#[cfg(test)]
#[path = "field_repair_sibling_tests.rs"]
mod sibling_tests;

#[cfg(test)]
#[path = "field_attribution_tests.rs"]
mod field_attribution_tests;

#[cfg(test)]
#[path = "field_repair_generic_tests.rs"]
pub(in crate::router) mod generic_tests;

#[cfg(test)]
#[path = "field_learner_disjointness_tests.rs"]
mod field_learner_disjointness_tests;

#[cfg(test)]
#[path = "field_repair_effort_tests.rs"]
mod effort_tests;

#[cfg(test)]
#[path = "field_lane_scope_tests.rs"]
mod lane_scope_tests;

#[cfg(test)]
#[path = "field_lane_weld_tests.rs"]
mod lane_weld_tests;

#[cfg(test)]
mod table_tests {
    use super::*;
    use routectl_core::capability::SignalTier;

    /// The repair plan's source, for the control-flow guard over `apply_candidate`.
    const SOURCE: &str = include_str!("field_repair_step.rs");

    /// The body of `FieldRepairPlan::apply_candidate` -- the EFFECT half of the
    /// repair, from its signature's opening brace to the closing brace at its
    /// own indentation.
    ///
    /// Anchored on the function NAME rather than on the return type alone: the
    /// selection half (`apply_named`) shares that return type, and a bare type anchor
    /// would read the wrong body -- one that contains no mutation, so the guard
    /// below would fail on its own premise rather than pass vacuously.
    ///
    /// # Panics
    ///
    /// If the signature or the closing brace is absent -- failing closed: a
    /// guard reading an empty body would pass vacuously.
    fn apply_body(source: &str) -> &str {
        const SIGNATURE: &str = "fn apply_candidate(";
        const OPEN: &str = "    ) -> Option<u16> {";
        let sig_at = source
            .find(SIGNATURE)
            .expect("the effect half must be named `apply_candidate`");
        let after_sig = &source[sig_at..];
        let open_at = after_sig
            .find(OPEN)
            .expect("`apply_candidate` must carry its `-> Option<u16>` signature");
        let body = &after_sig[open_at + OPEN.len()..];
        let end = body
            .find("\n    }")
            .expect("`apply_candidate`'s body must close at its own indentation");
        &body[..end]
    }

    use routectl_core::{ReasoningConfig, ReasoningDetail, ReasoningDetailKind};

    /// A bare request carrying `prompt` as its flat system prompt.
    fn req_with_system(prompt: &str) -> ChatRequest {
        ChatRequest {
            system: Some(routectl_core::SystemContent::Text(prompt.to_string())),
            ..Default::default()
        }
    }

    fn req_with(carrier: Option<&str>, exclude: Option<bool>) -> ChatRequest {
        let mut req = ChatRequest::default();
        req.routectl_internal.anthropic_thinking_display = carrier.map(str::to_string);
        if exclude.is_some() {
            req.reasoning = Some(ReasoningConfig {
                effort: None,
                max_tokens: None,
                exclude,
                enabled: Some(true),
            });
        }
        req
    }

    #[test]
    fn the_closed_table_carries_the_grounded_paths_and_nothing_else() {
        // The table's SIZE is the property: each row is a permanent
        // commitment and must be a deliberate, reviewed edit rather than
        // something a passing suite absorbs silently.
        assert_eq!(
            FIELD_REPAIRS.len(),
            18,
            "the closed repair table ships exactly eighteen grounded rows (eleven, then one \
             per effort level and one for `none`); a new row is a new permanent commitment and updates this \
             guard deliberately",
        );
        assert_eq!(
            FIELD_REPAIRS[0].path, "thinking.enabled.display",
            "the grounded row's path is the qualified dotted path the captured rejection \
             named, byte for byte -- a permanent token cannot be respelled later",
        );
        assert_eq!(
            FIELD_REPAIRS[0].class,
            TransformClass::Envelope,
            "the first grounded row removes envelope metadata only -- it is NOT \
             prefix-impacting, and a row whose class changed would silently change \
             which gates its pre-flight application must clear",
        );
        assert_eq!(
            FIELD_REPAIRS[0].transform,
            FieldTransform::Drop,
            "the grounded row drops its field; its captured rejection names two accepted \
             values, so it cannot be a rewrite",
        );
        assert!(
            FIELD_REPAIRS[0].count_tokens_validates,
            "a committed count_tokens capture rejects the display field",
        );
        let thinking_type = FIELD_REPAIRS[1];
        assert_eq!(thinking_type.path, "thinking.type.enabled");
        assert_eq!(
            thinking_type.surface,
            FieldSurface::AnthropicThinkingType("enabled")
        );
        assert_eq!(
            thinking_type.transform,
            FieldTransform::Rewrite {
                accepted: &["thinking.type.adaptive"],
            },
            "the captured rejection names exactly one replacement shape",
        );
        assert_eq!(thinking_type.class, TransformClass::Envelope);
        assert!(
            !thinking_type.count_tokens_validates,
            "no captured token count rejects a thinking type, and the count endpoint \
             carries no output_config to validate adaptive's effort against",
        );
        let thinking_off = FIELD_REPAIRS[2];
        assert_eq!(thinking_off.path, "thinking.type.disabled");
        assert_eq!(
            thinking_off.surface,
            FieldSurface::AnthropicThinkingType("disabled")
        );
        assert_eq!(
            thinking_off.transform,
            FieldTransform::Rewrite {
                accepted: &["thinking.type.adaptive", "thinking.type.between_tools"],
            },
            "each member is the replacement one committed capture names: adaptive on \
             anthropic-api, between_tools on bedrock",
        );
        assert_eq!(thinking_off.class, TransformClass::Envelope);
        assert!(!thinking_off.count_tokens_validates);
        let thinking_adaptive = FIELD_REPAIRS[3];
        assert_eq!(thinking_adaptive.path, "thinking.type.adaptive");
        assert_eq!(
            thinking_adaptive.surface,
            FieldSurface::AnthropicThinkingType("adaptive")
        );
        assert_eq!(
            thinking_adaptive.transform,
            FieldTransform::Rewrite {
                accepted: &["thinking.type.enabled"],
            },
            "the committed Converse capture lists disabled and enabled; only enabled keeps \
             the client's request to think",
        );
        assert_eq!(thinking_adaptive.class, TransformClass::Envelope);
        assert!(!thinking_adaptive.count_tokens_validates);
        let temperature = FIELD_REPAIRS[4];
        assert_eq!(temperature.path, "temperature");
        assert_eq!(
            temperature.surface,
            FieldSurface::SamplingParam(SamplingParam::Temperature)
        );
        assert_eq!(
            temperature.transform,
            FieldTransform::Drop,
            "both committed refusals refuse the field itself and name no replacement",
        );
        assert_eq!(temperature.class, TransformClass::Envelope);
        assert!(
            !temperature.count_tokens_validates,
            "the Converse count endpoint is unsupported on the models that refuse it",
        );
        for (path, param) in [
            ("top_p", SamplingParam::TopP),
            ("presence_penalty", SamplingParam::PresencePenalty),
            ("frequency_penalty", SamplingParam::FrequencyPenalty),
        ] {
            let row = FIELD_REPAIRS
                .iter()
                .find(|row| row.path == path)
                .unwrap_or_else(|| panic!("{path}: a grounded row"));
            assert_eq!(row.surface, FieldSurface::SamplingParam(param), "{path}");
            assert_eq!(row.transform, FieldTransform::Drop, "{path}");
            assert_eq!(row.class, TransformClass::Envelope, "{path}");
            assert!(!row.count_tokens_validates, "{path}");
        }
        let max_tokens = FIELD_REPAIRS[8];
        assert_eq!(max_tokens.path, "max_tokens");
        assert_eq!(max_tokens.surface, FieldSurface::MaxTokens);
        assert_eq!(
            max_tokens.transform,
            FieldTransform::Ceiling,
            "the committed refusal names the model's own output limit",
        );
        assert_eq!(max_tokens.class, TransformClass::Envelope);
        assert!(
            !max_tokens.count_tokens_validates,
            "a token count generates nothing, so it cannot refuse an output limit",
        );
    }

    #[test]
    fn the_parallel_tool_calls_row_drops_an_envelope_field_no_count_validates() {
        let row = FIELD_REPAIRS[9];

        assert_eq!(row.path, "parallel_tool_calls");
        assert_eq!(row.surface, FieldSurface::ParallelToolCalls);
        assert_eq!(row.transform, FieldTransform::Drop);
        assert_eq!(row.class, TransformClass::Envelope);
        assert!(!row.count_tokens_validates);
    }

    #[test]
    fn the_search_result_row_drops_the_block_the_captured_refusal_names() {
        let row = FIELD_REPAIRS[10];

        assert_eq!(row.path, "searchResult");
        assert_eq!(row.surface, FieldSurface::SearchResultBlock);
        assert_eq!(row.transform, FieldTransform::Drop);
        assert_eq!(row.class, TransformClass::Envelope);
        assert!(!row.count_tokens_validates);
    }

    /// A raised field is no row of the table verdicts, pre-flight, routing keys
    /// and the status pages read, so none of them can hold or name it.
    #[test]
    fn the_raised_fields_are_outside_every_view_of_the_closed_table() {
        let [row] = RAISED_FIELDS else {
            panic!("one raised field: {RAISED_FIELDS:?}");
        };
        let key = crate::field_capability::field_capability_key(row.path).expect("a key");

        assert_eq!(row.path, "thinking.enabled.budget_tokens");
        assert_eq!(row.surface, FieldSurface::ThinkingBudget);
        assert_eq!(row.transform, FieldTransform::Raise);
        assert!(!row.count_tokens_validates);
        let table = FieldRepairTable::default();
        assert!(table.row_for_path(row.path).is_none());
        assert!(table.names_row(&key).is_none());
        assert_eq!(value_slot_for_capability_key(table, &key), None);
        assert_eq!(transform_class_of_capability_key(table, &key), None);
        for value in [VerdictValue::Ceiling(8_000), VerdictValue::Ceiling(1024)] {
            assert!(!row.can_learn(value));
        }
    }

    #[test]
    fn the_test_table_carries_one_row_per_transform() {
        let transforms: Vec<FieldTransform> = TEST_FIELD_REPAIRS
            .iter()
            .chain(TEST_REWRITE_FIELD_REPAIRS)
            .map(|row| row.transform)
            .collect();
        assert!(transforms.contains(&FieldTransform::Drop));
        assert!(transforms.contains(&FieldTransform::Ceiling));
        assert!(transforms.contains(&FieldTransform::Rewrite {
            accepted: TEST_REWRITE_ACCEPTED,
        }));
    }

    #[test]
    fn a_ceiling_row_and_an_unfilled_rewrite_make_no_edit() {
        let named_row = |path: &str| {
            closed_table()
                .iter()
                .find(|row| row.path == path)
                .expect("a test row")
        };
        let named = |path: &str, value| NamedRejection {
            row: named_row(path),
            tier: SignalTier::SelfIdentifying,
            kind: RejectionKind::InvalidValue,
            value,
            echoed_limit: None,
        };
        let ceiling = named(TEST_CEILING_PATH, None);
        let rewrite = named(TEST_REWRITE_PATH, None);
        let filled = named(
            TEST_REWRITE_PATH,
            Some(RejectionValue::Shape(TEST_REWRITE_ACCEPTED[0])),
        );

        assert_eq!(
            FieldEdit::for_rejection(FieldTransform::Ceiling, &ceiling, 0),
            None
        );
        assert_eq!(
            FieldEdit::for_rejection(rewrite.row.transform, &rewrite, 0),
            None
        );
        assert_eq!(
            FieldEdit::for_rejection(filled.row.transform, &filled, 0),
            Some(FieldEdit::Rewrite(TEST_REWRITE_ACCEPTED[0])),
        );
    }

    #[test]
    fn a_rewrite_that_does_not_read_back_leaves_the_request_untouched() {
        let mut req = ChatRequest {
            chat_template_kwargs: Some(serde_json::json!("not an object")),
            ..Default::default()
        };
        let before = req.chat_template_kwargs.clone();

        let taken = FieldSurface::RewriteFieldForTests.rewrite_in(&mut req, "v");

        assert!(
            !taken,
            "a write the surface cannot read back did not happen"
        );
        assert_eq!(req.chat_template_kwargs, before);
    }

    /// An Anthropic invalid-request rejection whose message names `path`.
    fn rejection_naming(path: &str, reason: &str) -> Error {
        let body = serde_json::json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "message": format!("{path}: {reason}")},
        });
        Error::upstream("p", 400, body.to_string())
    }

    #[test]
    fn a_path_outside_the_closed_table_resolves_to_no_row() {
        // The whole of "unknown path mutates nothing": the parser localizes
        // each of these, and with no row there is no surface, so no code path
        // can decide what to drop.
        for unknown in [
            "thinking.display",
            "thinking.enabled",
            "thinking.enabled.display.extra",
            "reasoning.exclude",
        ] {
            assert!(
                rejected_field(
                    crate::router::FieldRepairTable::default(),
                    &FailureClass::BadRequest,
                    &rejection_naming(unknown, "Extra inputs are not permitted"),
                    ANTHROPIC_API_KIND,
                    crate::router::field_repair::direct_egress(ANTHROPIC_API_KIND),
                    crate::router::learn_engine::SentEffort::Unknown,
                )
                .is_none(),
                "`{unknown}` is outside the closed table and must resolve to no row",
            );
        }
        // Positive control: the same message shape on the grounded path DOES
        // resolve, so the negatives above are about the paths and not about an
        // empty table or a parser that never answers.
        assert!(
            rejected_field(
                crate::router::FieldRepairTable::default(),
                &FailureClass::BadRequest,
                &rejection_naming("thinking.enabled.display", "Extra inputs are not permitted"),
                ANTHROPIC_API_KIND,
                crate::router::field_repair::direct_egress(ANTHROPIC_API_KIND),
                crate::router::learn_engine::SentEffort::Unknown,
            )
            .is_some(),
            "control: the grounded path resolves through the same parser",
        );
    }

    #[test]
    fn the_surface_is_present_when_either_carrier_would_emit_the_field() {
        let surface = FieldSurface::AnthropicThinkingDisplay;
        assert!(
            surface.present_in(&req_with(Some("updates"), None)),
            "the verbatim ingress carrier alone emits the field",
        );
        assert!(
            surface.present_in(&req_with(None, Some(true))),
            "the canonical boolean alone emits the field through the egress derivation",
        );
        assert!(
            surface.present_in(&req_with(Some("updates"), Some(false))),
            "both carriers present is still present",
        );
        assert!(
            !surface.present_in(&req_with(None, None)),
            "neither carrier means the attempt does not emit the field, so there is nothing \
             an L0 drop could repair",
        );
    }

    #[test]
    fn the_drop_removes_both_carriers_and_reports_what_it_removed() {
        let surface = FieldSurface::AnthropicThinkingDisplay;

        // Arrange -- both carriers set, which is the case a
        // carrier-only drop would silently leave emitting the field.
        let mut req = req_with(Some("updates"), Some(true));

        // Act
        let dropped = surface.drop_from(&mut req);

        // Assert
        assert!(dropped, "removing either carrier is a removal");
        assert!(
            !surface.present_in(&req),
            "after the drop neither carrier remains, so the wire field is gone -- a drop that \
             cleared only the carrier would leave the derivation emitting it",
        );
        assert!(
            req.routectl_internal.anthropic_thinking_display.is_none(),
            "the verbatim carrier is cleared",
        );
        assert_eq!(
            req.reasoning.as_ref().and_then(|r| r.exclude),
            None,
            "the canonical boolean is cleared",
        );
        assert_eq!(
            req.reasoning.as_ref().and_then(|r| r.enabled),
            Some(true),
            "the drop removes the rejected field ONLY: whether thinking was requested is a \
             different field and must survive, or the repair silently disables the feature",
        );
    }

    #[test]
    fn the_test_prefix_surface_drop_refuses_a_non_sentinel_system_prompt() {
        // The DROP half of the sentinel scoping, tested directly on the surface
        // rather than through the planner. `present_in` and `drop_from` are two
        // functions, so narrowing only the former would leave the latter able to
        // take ANY request's system prompt -- and the planner never reaches
        // `drop_from` for a row whose presence check refused, so no
        // planner-level test can observe that. The internal re-check inside
        // `drop_from` is what closes it, and removing that re-check makes this
        // test RED while every planner test stays green.
        let surface = FieldSurface::PrefixImpactingSystemForTests;
        let mut req = req_with_system("you are a careful assistant");
        let before = serde_json::to_string(&req).expect("serializable");

        // Act -- ask the surface to drop a prompt it does not recognize.
        let dropped = surface.drop_from(&mut req);

        // Assert -- refused, and the prompt survives untouched.
        assert!(
            !dropped,
            "the test-only prefix surface must report NO removal for a system prompt \
             that is not its exact sentinel",
        );
        assert!(
            req.system.is_some(),
            "and must leave the prompt in place: a fixture elsewhere in the suite that \
             happens to set `system` must not have it silently removed",
        );
        assert_eq!(
            serde_json::to_string(&req).expect("serializable"),
            before,
            "byte-identical, since a no-op drop that moved any byte is a different \
             request upstream",
        );

        // Positive control: the SENTINEL prompt IS removed, so the refusals above
        // are about the predicate rather than about a surface that never drops.
        let mut sentinel = req_with_system(TEST_PREFIX_SENTINEL);
        assert!(
            surface.drop_from(&mut sentinel),
            "control: the sentinel prompt is dropped",
        );
        assert!(
            sentinel.system.is_none(),
            "control: and is gone from the request",
        );
    }

    #[test]
    fn dropping_an_absent_surface_reports_no_removal_and_mutates_nothing() {
        let surface = FieldSurface::AnthropicThinkingDisplay;
        let mut req = req_with(None, None);
        req.messages = vec![routectl_core::Message {
            role: routectl_core::Role::Assistant,
            content: routectl_core::MessageContent::Text("prior".into()),
            reasoning: None,
            reasoning_details: vec![ReasoningDetail {
                kind: ReasoningDetailKind::Text,
                id: None,
                format: None,
                index: None,
                payload: serde_json::json!({"text": "t"}),
            }],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into();
        let before = serde_json::to_string(&req).expect("serializable");

        assert!(
            !surface.drop_from(&mut req),
            "an absent surface removes nothing",
        );
        assert_eq!(
            serde_json::to_string(&req).expect("serializable"),
            before,
            "a no-op drop must leave the request byte-identical: an attempt whose bytes moved \
             is a different request upstream, cache-affinity included",
        );
    }

    /// Mutation checks: reduce the gate to `BadRequest` alone -> red on the
    /// `unsupported_parameter` and openai-responses `unsupported_value`
    /// rows; admit every `FeatureUnsupported` -> red on
    /// the refused lifted tokens; drop either kind test -> red on the kinds
    /// that token is refused on.
    #[test]
    fn only_a_caller_shaped_rejection_can_name_a_field() {
        let unsupported = |token: &str| FailureClass::FeatureUnsupported {
            capability: token.into(),
        };
        for kind in FIELD_REPAIR_KINDS {
            assert!(
                class_can_name_a_field(&FailureClass::BadRequest, kind),
                "{kind}: the envelope-refusal class is the one a field rejection arrives on",
            );
        }
        let refused_everywhere = [
            FailureClass::RateLimited,
            FailureClass::Auth,
            FailureClass::ContentPolicy,
            FailureClass::ContextWindow,
            FailureClass::ServerError,
            FailureClass::Timeout,
            FailureClass::NetworkError,
            FailureClass::Overloaded,
            FailureClass::RefusedReply,
            FailureClass::Unknown,
            unsupported("unsupported_country_region_territory"),
            unsupported("reasoning_replay"),
        ];
        for kind in FIELD_REPAIR_KINDS {
            for other in &refused_everywhere {
                assert!(
                    !class_can_name_a_field(other, kind),
                    "{kind}: {other:?} does not refuse a named field, so a repair driven by it \
                     would drop a field over an unrelated fault and learn from it",
                );
            }
        }
        // Each lifted openai token that can name a field, and the one kind
        // it is admitted on.
        let admitted_on: [(&str, &[&str]); 2] = [
            (
                OPENAI_UNSUPPORTED_CODE,
                &[OPENAI_COMPAT_KIND, OPENAI_RESPONSES_KIND],
            ),
            (OPENAI_UNSUPPORTED_VALUE_CODE, &[OPENAI_RESPONSES_KIND]),
        ];
        for (token, admitting) in admitted_on {
            for kind in FIELD_REPAIR_KINDS {
                assert_eq!(
                    class_can_name_a_field(&unsupported(token), kind),
                    admitting.contains(kind),
                    "{kind}: the lifted `{token}` is admitted on {admitting:?} only",
                );
            }
        }
    }

    #[test]
    fn the_live_resolver_names_the_display_row_from_the_captured_rejection() {
        // No injection in scope: the carried parse of the captured envelope is
        // what the parser reads. The display rejection refuses the VALUE, which
        // is what keeps the seam from learning a drop out of it.
        let captured = rejection_naming(
            "thinking.enabled.display",
            "Input should be 'summarized', 'omitted'",
        );

        let named = rejected_field(
            crate::router::FieldRepairTable::default(),
            &FailureClass::BadRequest,
            &captured,
            ANTHROPIC_API_KIND,
            crate::router::field_repair::direct_egress(ANTHROPIC_API_KIND),
            crate::router::learn_engine::SentEffort::Unknown,
        )
        .expect("the captured display rejection names its row");

        assert_eq!(named.row.path, "thinking.enabled.display");
        assert_eq!(named.row.surface, FieldSurface::AnthropicThinkingDisplay);
        assert_eq!(named.kind, RejectionKind::InvalidValue);
    }

    #[test]
    fn the_live_resolver_names_nothing_without_a_parse_or_a_parser() {
        let captured = rejection_naming(
            "thinking.enabled.display",
            "Input should be 'summarized', 'omitted'",
        );
        // Control: the shape below resolves on its own lane, so each refusal
        // is about the one input that changed.
        assert!(
            rejected_field(
                crate::router::FieldRepairTable::default(),
                &FailureClass::BadRequest,
                &captured,
                ANTHROPIC_API_KIND,
                crate::router::field_repair::direct_egress(ANTHROPIC_API_KIND),
                crate::router::learn_engine::SentEffort::Unknown
            )
            .is_some(),
            "premise: the captured rejection resolves on anthropic-api",
        );
        assert!(
            rejected_field(
                crate::router::FieldRepairTable::default(),
                &FailureClass::BadRequest,
                &captured,
                "gemini",
                crate::router::field_repair::direct_egress("gemini"),
                crate::router::learn_engine::SentEffort::Unknown
            )
            .is_none(),
            "a lane kind with no parser names nothing",
        );
        for unparsed in [
            Error::upstream(
                "p",
                400,
                "thinking.enabled.display: Input should be 'summarized', 'omitted'",
            ),
            Error::upstream("p", 400, ""),
            Error::upstream("p", 400, "{}"),
            Error::normalize_request(
                "p",
                "thinking.enabled.display: Input should be 'summarized', 'omitted'",
                routectl_core::RefusalReason::Unrepresentable,
            ),
        ] {
            assert!(
                rejected_field(
                    crate::router::FieldRepairTable::default(),
                    &FailureClass::BadRequest,
                    &unparsed,
                    ANTHROPIC_API_KIND,
                    crate::router::field_repair::direct_egress(ANTHROPIC_API_KIND),
                    crate::router::learn_engine::SentEffort::Unknown
                )
                .is_none(),
                "an error carrying no parsed envelope names nothing: {unparsed:?}",
            );
        }
    }

    #[test]
    fn an_injected_unknown_path_does_not_fall_through_to_the_parser() {
        // The injection replaces the parser for its thread, a non-resolving
        // injection included: a test that injects an unknown path is asserting
        // that path's refusal, and a fall-through would let the realistic body
        // beside it resolve instead.
        let captured = rejection_naming(
            "thinking.enabled.display",
            "Input should be 'summarized', 'omitted'",
        );
        let _injection = provisional::inject("thinking.display");

        assert!(
            rejected_field(
                crate::router::FieldRepairTable::default(),
                &FailureClass::BadRequest,
                &captured,
                ANTHROPIC_API_KIND,
                crate::router::field_repair::direct_egress(ANTHROPIC_API_KIND),
                crate::router::learn_engine::SentEffort::Unknown
            )
            .is_none(),
            "an injected path with no row resolves to nothing, whatever the body says",
        );
    }

    #[test]
    fn no_path_below_the_body_mutation_can_return_none() {
        // The ordering invariant `apply_candidate` rests on, asserted over its own source
        // because it is a property of CONTROL FLOW rather than of any single
        // outcome: once the field has been dropped, every remaining path must
        // report the repair. A `None` after the mutation would hand the caller
        // "no repair" for a request this call already changed -- the caller then
        // leaves the arm without re-dispatching, and a silently altered attempt
        // rides on in a walk that believes it never repaired.
        //
        // No behavioral test can pin this: the only way to reach such a branch
        // is for the very invariant that makes it unreachable to be broken, so
        // the shape of the code is the evidence. Both halves are checked -- the
        // mutation is located, and nothing after it returns None.
        // Anchored at the point the mutation has COMMITTED, not at the call:
        // the `if !drop_from(..)` refusal is still pre-mutation (the drop
        // reported removing nothing), so its `return None` is correct and must
        // not be read as a violation. The region under test begins where that
        // refusal block ends.
        let body = apply_body(SOURCE);
        let mutation = "if !edit.apply_to(surface, attempt_req) {";
        let at = body.find(mutation).unwrap_or_else(|| {
            panic!("`apply_candidate` must mutate through `{mutation}`; its body was: {body}")
        });
        let refusal_end = body[at..]
            .find("\n        }")
            .expect("the pre-mutation refusal block must close");
        let after = &body[at + refusal_end..];
        assert!(
            !after.contains("return None"),
            "no path below the body mutation may `return None`: the field is already gone, so \
             reporting no repair would leave a walk holding a silently altered request. Post- \
             mutation source was: {after}",
        );
        // The `?` operator is the same hazard by another spelling.
        assert!(
            !after.contains('?'),
            "and none may propagate a None with `?`, for the same reason. Post-mutation source \
             was: {after}",
        );
        // Positive control: `None` returns DO exist above the mutation (the
        // presence, allowance and divergence refusals), so the assertions above
        // are about position and not about a function that never refuses.
        assert!(
            body[..at + refusal_end].matches("return None").count() >= 3,
            "control: the pre-mutation refusals must still be there, or this guard is passing \
             because `apply_candidate` stopped refusing anything",
        );
    }

    #[test]
    fn an_injected_resolution_does_not_bypass_the_class_gate() {
        // The injection replaces the PARSER, not the arm's own
        // conditions: a class that cannot name a field still resolves to
        // nothing even with a resolution injected, so no test can
        // accidentally cover a path production could not reach.
        let _injection = provisional::inject("thinking.enabled.display");
        assert!(
            rejected_field(
                crate::router::FieldRepairTable::default(),
                &FailureClass::RateLimited,
                &Error::upstream("p", 429, "{}"),
                ANTHROPIC_API_KIND,
                crate::router::field_repair::direct_egress(ANTHROPIC_API_KIND),
                crate::router::learn_engine::SentEffort::Unknown,
            )
            .is_none(),
            "an injected resolution must not lift a class that cannot carry a field rejection",
        );
    }

    #[test]
    fn an_injection_clears_itself_so_it_cannot_leak_into_a_sibling_test() {
        {
            let _injection = provisional::inject("thinking.enabled.display");
            assert!(
                matches!(
                    provisional::injected(),
                    provisional::Injected::Resolution(_)
                ),
                "injected in scope",
            );
        }
        assert!(
            matches!(provisional::injected(), provisional::Injected::None),
            "the injection must clear on drop: the thread is reused across tests, so a leaked \
             resolution would override the live parser in a sibling test",
        );
    }
}
