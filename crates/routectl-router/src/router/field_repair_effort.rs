//! The effort field's closed-table surface and its per-lane scope.
//!
//! One row per effort level, `output_config.effort.<level>`, each PRESENT when
//! the effort the request emits is exactly that level. A ranked rewrite writes
//! the replacement level only into carriers that already hold the refused one,
//! so it never turns thinking on for a request that sent an effort alone.
//!
//! A refused level is replaced by the nearest lower level the refusal listed,
//! else the nearest higher one, never by a level the request already sent. A
//! repaired level is learned only when the refusal cannot have depended on the
//! request's thinking shape: the verdict keys on the effort field alone. For a
//! request that omits thinking, that takes a refusal stating the model does
//! not support the level it sent.
//!
//! The "none" an OpenAI-format body sends for a client that turned reasoning
//! off has a row of its own beside the levels. A refusal listing levels replaces
//! it by the lowest one; a refusal of the setting itself leaves the setting out,
//! which a verdict stores as the value [`LEFT_OUT`]. No other row is ever
//! answered with "none".

use std::borrow::Cow;
use std::sync::Arc;

use routectl_core::provider_kind::config as kind;
use routectl_core::wire_check::{EgressKind, IngressDialect};
use routectl_core::{ChatRequest, ReasoningConfig};
use routectl_providers::anthropic_api::anthropic_effort_level;
use routectl_providers::effort::{VALID_EFFORT_TOKENS, egress_effort};

use crate::field_verdict::FieldVerdictKey;

use super::super::learn_engine::{EffortRank, ThinkingShape};
use super::super::{CapabilityClearedEvent, DispatchTarget, Router};
use super::{FieldRepairRow, FieldSurface, FieldTransform, extras_effort};

/// The level an OpenAI-format body sends for a client that turned reasoning off.
pub(super) const OFF: &str = ReasoningConfig::OFF_EFFORT;

/// The value a verdict on [`OFF`] stores for a lane that refuses the setting
/// itself: the setting is left out. Never sent.
pub(in crate::router) const LEFT_OUT: &str = "omit";

/// Every value a verdict on [`OFF`] may store: a level of the effort rank, or
/// [`LEFT_OUT`].
pub(super) const OFF_ANSWERS: [&str; VALID_EFFORT_TOKENS.len() + 1] = {
    let mut answers = [LEFT_OUT; VALID_EFFORT_TOKENS.len() + 1];
    let mut index = 0;
    while index < VALID_EFFORT_TOKENS.len() {
        answers[index] = VALID_EFFORT_TOKENS[index];
        index += 1;
    }
    answers
};

/// The extras key a Chat body takes its effort from when one is set.
pub(super) const CHAT_EFFORT_KEY: &str = "reasoning_effort";

/// The effort the attempt `req` puts on the wire: what its egress writes
/// ([`egress_effort`]). A request no target was chosen for reads as its client
/// wrote it: `output_config.effort` when sent, else the canonical
/// `reasoning.effort`. An effort that is not a string is no level.
pub(super) fn emitted_effort(req: &ChatRequest) -> Option<Cow<'_, str>> {
    if let Some(egress) = req.routectl_internal.egress {
        return egress_effort(egress, &req.model, req);
    }
    match extras_effort(req) {
        Some(sent) => sent.as_str(),
        None => canonical_effort(req),
    }
    .map(Cow::Borrowed)
}

/// Whether the body for `req` takes its effort from `output_config` as the
/// config set it.
pub(super) fn takes_config_effort(req: &ChatRequest) -> bool {
    req.routectl_internal
        .egress
        .is_some_and(|egress| egress.wire_dialect() == Some(IngressDialect::Anthropic))
}

fn canonical_effort(req: &ChatRequest) -> Option<&str> {
    req.reasoning.as_ref().and_then(|r| r.effort.as_deref())
}

/// Whether `req` emits exactly `level` as its effort.
pub(super) fn effort_present(req: &ChatRequest, level: &str) -> bool {
    emitted_effort(req).as_deref() == Some(level)
}

/// Write `value` into each effort carrier of `req`, which emits `refused`,
/// that holds it: `output_config.effort` as the client or the config set it, and
/// the canonical `reasoning.effort` as it stands or in Anthropic's range (a
/// canonical `minimal` holds a refused `low`). A carrier holding anything
/// else, or absent, is left as it is; no `reasoning` or `output_config` is
/// created.
///
/// A refused "none" is written for the client that turned reasoning off in any
/// form: the canonical config then asks for `value` alone.
///
/// The request's copy of the config's own layer is written too: for a client of
/// another format an egress sends a config value only while both hold it. The
/// copy is this request's alone, so the next one starts from the config again.
pub(super) fn write_effort(req: &mut ChatRequest, refused: &str, value: &str) {
    if refused == OFF {
        replace_off(req, Some(value));
        return;
    }
    let canonical_holds_refused = canonical_effort(req)
        .is_some_and(|effort| [effort, anthropic_effort_level(effort)].contains(&refused));
    let operator = req
        .routectl_internal
        .operator_payload_extras
        .as_mut()
        .filter(|extras| extras["output_config"]["effort"] == refused)
        .map(Arc::make_mut);
    let layers = [req.provider_extras.as_mut(), operator];
    for sent in layers.into_iter().flatten().filter_map(|extras| {
        extras
            .get_mut("output_config")?
            .get_mut("effort")
            .filter(|sent| sent.as_str() == Some(refused))
    }) {
        *sent = value.into();
    }
    if canonical_holds_refused
        && let Some(effort) = req
            .reasoning
            .as_mut()
            .and_then(|reasoning| reasoning.effort.as_mut())
    {
        *effort = value.to_string();
    }
}

/// Take the "none" `req` emits off it, in every form the client or the config
/// gave it, and write `level` in its place when there is one. The whole
/// canonical config goes, but for what it says about showing reasoning: a budget
/// left behind would turn reasoning back on.
fn replace_off(req: &mut ChatRequest, level: Option<&str>) {
    let operator = req
        .routectl_internal
        .operator_payload_extras
        .as_mut()
        .filter(|extras| extras[CHAT_EFFORT_KEY] == OFF)
        .map(Arc::make_mut);
    for extras in [req.provider_extras.as_mut(), operator]
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_object_mut)
        .filter(|extras| extras.get(CHAT_EFFORT_KEY).is_some_and(|sent| sent == OFF))
    {
        match level {
            Some(level) => extras.insert(CHAT_EFFORT_KEY.to_string(), level.into()),
            None => extras.remove(CHAT_EFFORT_KEY),
        };
    }
    if let Some(reasoning) = req.reasoning.as_mut() {
        *reasoning = ReasoningConfig {
            effort: level.map(str::to_string),
            exclude: reasoning.exclude,
            ..ReasoningConfig::default()
        };
    }
    req.routectl_internal.reasoning_off_repaired = true;
}

/// Whether the attempt `req` states a "none" on the wire.
pub(in crate::router) fn states_off(req: &ChatRequest) -> bool {
    effort_present(req, OFF)
}

/// The key a verdict on [`OFF`] is kept under.
pub(in crate::router) fn off_capability_key() -> String {
    super::FIELD_REPAIRS
        .iter()
        .find(|row| is_off_row(row))
        .and_then(|row| crate::field_capability::field_capability_key(row.path))
        .unwrap_or_default()
}

/// Leave the "none" `req` emits out of it. `false`, changing nothing, for a
/// request that emits another level or none.
pub(super) fn leave_out_off(req: &mut ChatRequest) -> bool {
    let is_off = effort_present(req, OFF);
    if is_off {
        replace_off(req, None);
    }
    is_off
}

/// The level that replaces `refused` given the rank bitmask `listed` of the
/// levels a refusal named as accepted: the nearest member below `refused`,
/// else the nearest above it, skipping `refused` itself and every level in
/// the bitmask `excluded`. `None` when no listed level is left.
pub(super) fn ranked_replacement(
    refused: EffortRank,
    listed: u8,
    excluded: u8,
) -> Option<EffortRank> {
    let open = listed & !excluded & !refused.bit();
    let rank = || {
        VALID_EFFORT_TOKENS
            .iter()
            .filter_map(|token| EffortRank::of_token(token))
    };
    let is_open = |level: &EffortRank| open & level.bit() != 0;
    rank()
        .take_while(|level| *level != refused)
        .filter(is_open)
        .last()
        .or_else(|| rank().skip_while(|level| *level != refused).find(is_open))
}

/// The level that replaces the one the ranked row `row` names, for a refusal
/// listing the levels `listed`: the lowest of them for "none", else the
/// [`ranked_replacement`]. Never the refused one, nor one in the bitmask `sent`
/// of levels the request already sent.
pub(super) fn ranked_edit_value(
    row: &FieldRepairRow,
    listed: u8,
    sent: u8,
) -> Option<&'static str> {
    if is_off_row(row) {
        return lowest(listed & !sent).map(EffortRank::token);
    }
    let refused = ranked_level(row)?;
    ranked_replacement(refused, listed, sent | refused.bit()).map(EffortRank::token)
}

/// The lowest level in the rank bitmask `levels`.
fn lowest(levels: u8) -> Option<EffortRank> {
    VALID_EFFORT_TOKENS
        .iter()
        .filter_map(|token| EffortRank::of_token(token))
        .find(|level| levels & level.bit() != 0)
}

/// Which way a ranked rewrite moved the effort level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::router) enum PickDirection {
    Lower,
    /// Above the refused level: the served request may cost more than the
    /// one the client sent.
    Higher,
}

impl PickDirection {
    pub(in crate::router) const fn token(self) -> &'static str {
        match self {
            Self::Lower => "lower",
            Self::Higher => "higher",
        }
    }
}

/// A ranked rewrite's refused level, the level it wrote, and which way it
/// moved. The refused level is a rank token or "none", the written one a rank
/// token; neither is text read from a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::router) struct RankedPick {
    pub(in crate::router) refused: &'static str,
    pub(in crate::router) chosen: &'static str,
    pub(in crate::router) direction: PickDirection,
}

/// The pick a rewrite of the ranked row `row` to `chosen` made, or `None`
/// for any other row or a value outside the rank.
pub(in crate::router) fn ranked_pick(row: &FieldRepairRow, chosen: &str) -> Option<RankedPick> {
    let refused = if is_off_row(row) {
        None
    } else {
        Some(ranked_level(row)?)
    };
    let chosen = EffortRank::of_token(chosen)?;
    let direction = if refused.is_none_or(|refused| chosen > refused) {
        PickDirection::Higher
    } else {
        PickDirection::Lower
    };
    Some(RankedPick {
        refused: refused.map_or(OFF, EffortRank::token),
        chosen: chosen.token(),
        direction,
    })
}

/// The rank member a ranked row names, or `None` for any other row and for the
/// row of "none".
fn ranked_level(row: &FieldRepairRow) -> Option<EffortRank> {
    match row.surface {
        FieldSurface::Effort(token) if is_ranked(row) => EffortRank::of_token(token),
        _ => None,
    }
}

/// Whether a ranked repair of a refusal drawn by an egress body whose thinking
/// shape was `thinking` may be learned whatever the refusal said.
/// Anthropic-family models refuse some levels only beside a disabled or
/// between_tools thinking, so there only adaptive and enabled thinking learn;
/// a body of theirs that omits `thinking` (`Absent`) needs the refusal's own
/// statement, see [`ranked_refusal_mints`]. An egress whose body has no
/// thinking object at all (`NoThinkingObject`) learns. A shape that could not
/// be read learns nothing.
pub(super) const fn ranked_step_mints(thinking: ThinkingShape) -> bool {
    match thinking {
        ThinkingShape::Adaptive | ThinkingShape::Enabled | ThinkingShape::NoThinkingObject => true,
        ThinkingShape::Disabled
        | ThinkingShape::BetweenTools
        | ThinkingShape::Absent
        | ThinkingShape::Unknown => false,
    }
}

/// Whether the ranked repair of `row`, whose level the refused body sent beside
/// `thinking`, may be learned. `stated` is the level the refusal itself says
/// the model does not support: beside an omitted thinking it must be the
/// row's own level, and beside any other shape it changes nothing.
pub(super) fn ranked_refusal_mints(
    row: &FieldRepairRow,
    thinking: ThinkingShape,
    stated: Option<EffortRank>,
) -> bool {
    ranked_step_mints(thinking)
        || (thinking == ThinkingShape::Absent && stated.is_some() && stated == ranked_level(row))
}

impl Router {
    /// Clear the resident verdict of the effort level the body `sent` emits,
    /// on `target`'s lane: that body was accepted, so its level is, and a
    /// verdict saying the level is refused would send a later request away
    /// from it, possibly back to the level that was refused in its place.
    /// Keyed on the level that went out, whatever any repair step refused.
    ///
    /// Only where field repair may learn on the lane at all. A key in
    /// `removed` already ran its removal in this settlement and is not
    /// removed again.
    pub(in crate::router) fn clear_accepted_effort(
        &self,
        target: &DispatchTarget,
        sent: &ChatRequest,
        removed: &[FieldVerdictKey],
    ) -> Option<CapabilityClearedEvent> {
        self.clear_accepted_row(target, sent, removed, is_ranked)
    }

    /// Clear the resident verdict of the thinking type the body `sent`
    /// emits, on `target`'s lane, on the same terms as
    /// [`Self::clear_accepted_effort`]. The type rows rewrite into each
    /// other (`enabled` -> `adaptive` and back), so a verdict on the type an
    /// accepted body carried would otherwise rewrite every later request of
    /// that type into the one the lane refuses.
    pub(in crate::router) fn clear_accepted_thinking_type(
        &self,
        target: &DispatchTarget,
        sent: &ChatRequest,
        removed: &[FieldVerdictKey],
    ) -> Option<CapabilityClearedEvent> {
        self.clear_accepted_row(target, sent, removed, is_thinking_type)
    }

    /// Clear the verdict of the first row `sent` carries that `is_row`
    /// selects, on `target`'s lane.
    fn clear_accepted_row(
        &self,
        target: &DispatchTarget,
        sent: &ChatRequest,
        removed: &[FieldVerdictKey],
        is_row: fn(&FieldRepairRow) -> bool,
    ) -> Option<CapabilityClearedEvent> {
        let admission = self.learning_admission()?;
        let provider_kind = target.provider_kind?;
        let lane = super::attributable_field_lane(
            &self.config,
            &target.provider_name,
            target.use_forwarded_credential,
        )?;
        if !lane.matches_target(provider_kind, target.egress_kind) {
            return None;
        }
        let table = self
            .field_repair_table()
            .for_lane(provider_kind, Some(lane.egress));
        let row = super::present_rows(table, sent).find(is_row)?;
        let key = FieldVerdictKey::new(target.learned_lane.as_ref()?, row.path, provider_kind)?;
        if removed.contains(&key) {
            return None;
        }
        self.field_verdicts().clear_accepted(&key, admission)
    }
}

/// Whether `row` rewrites the Anthropic thinking type.
pub(in crate::router) const fn is_thinking_type(row: &FieldRepairRow) -> bool {
    matches!(row.surface, FieldSurface::AnthropicThinkingType(_))
}

/// Whether `row` rewrites through the effort rank.
pub(in crate::router) const fn is_ranked(row: &FieldRepairRow) -> bool {
    matches!(row.transform, FieldTransform::RankedRewrite { .. })
}

/// Whether `row` is the one of the "none" a client that turned reasoning off is
/// sent for. Only an OpenAI-format body states it.
pub(in crate::router) fn is_off_row(row: &FieldRepairRow) -> bool {
    row.surface == FieldSurface::Effort(OFF)
}

/// Whether `row` reads the body of the direct Chat egress alone: its surface
/// answers what that egress writes, which holds on no other lane.
const fn is_direct_chat_only(row: &FieldRepairRow) -> bool {
    matches!(row.surface, FieldSurface::ParallelToolCalls)
}

/// Whether `row` reads the body of the Converse egress alone, the one with a
/// block of its own for a search result.
const fn is_converse_only(row: &FieldRepairRow) -> bool {
    matches!(row.surface, FieldSurface::SearchResultBlock)
}

/// Which closed-table rows a lane may carry or have a rejection resolve to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RowScope {
    /// Every row not confined to some egresses. Also the unscoped view, which a
    /// request's feature keys are read from.
    #[default]
    All,
    /// The Converse egress: [`Self::All`], and the row of its search result
    /// block.
    Converse,
    /// The direct Chat egress: every row but those of the effort levels, which
    /// no captured refusal there grounds. The row of "none" is among them:
    /// routectl states it for a client that turned reasoning off in another
    /// form, so its refusal is routectl's to answer.
    WithoutLevels,
    /// The direct Responses egress: the ranked effort rows, and the output
    /// limit row for a refusal naming a minimum. No reader of that lane names a
    /// highest limit, so none is learned there.
    RankedAndOutputLimit,
    /// Exactly the rows at these paths: a lane whose admitted rows are each
    /// grounded by a refusal captured on that lane itself, never borrowed
    /// from a sibling lane that shares its wire dialect.
    Admitted(&'static [&'static str]),
    /// [`Self::Admitted`], and the row of "none", for the reason
    /// [`Self::WithoutLevels`] gives.
    AdmittedAndOff(&'static [&'static str]),
}

/// The row paths a Bedrock Mantle Anthropic Messages lane carries. Each is
/// welded to a committed capture and its repaired retry in
/// `tests/fixtures/mantle_capture.json`.
pub(super) const ANTHROPIC_API_MANTLE_ROWS: &[&str] = &[
    "max_tokens",
    "thinking.type.enabled",
    "thinking.type.disabled",
    "thinking.type.adaptive",
];

/// The row paths a Bedrock Mantle Chat Completions lane carries. Each is
/// welded to a committed capture and its repaired retry in
/// `tests/fixtures/mantle_capture.json`.
pub(super) const OPENAI_COMPAT_MANTLE_ROWS: &[&str] =
    &["top_p", "presence_penalty", "frequency_penalty"];

/// The row paths a Bedrock Mantle Responses lane carries. Each is welded to a
/// committed capture and its repaired retry in
/// `tests/fixtures/mantle_capture.json`.
pub(super) const OPENAI_RESPONSES_MANTLE_ROWS: &[&str] =
    &["output_config.effort.minimal", "output_config.effort.max"];

impl RowScope {
    /// The scope of a lane of `provider_kind` sending with `egress`.
    ///
    /// A Mantle egress answers its own allowlist; every direct egress keeps
    /// its provider kind's scope, so a Mantle lane can only narrow what its
    /// direct sibling carries. An unknown egress, and a local answer that
    /// sent nothing upstream, carry nothing. Exhaustive over the egress kinds,
    /// so a new one has to choose its scope here.
    pub(super) fn of_lane(provider_kind: &str, egress: Option<EgressKind>) -> Self {
        let Some(egress) = egress else {
            return Self::Admitted(&[]);
        };
        match egress {
            EgressKind::AnthropicApi
            | EgressKind::BedrockInvoke
            | EgressKind::OpenaiCompat
            | EgressKind::OpenaiResponses
            | EgressKind::Gemini => Self::kind_scope(provider_kind),
            EgressKind::BedrockConverse => Self::Converse,
            EgressKind::AnthropicApiMantle => Self::Admitted(ANTHROPIC_API_MANTLE_ROWS),
            EgressKind::OpenaiCompatMantle => Self::AdmittedAndOff(OPENAI_COMPAT_MANTLE_ROWS),
            EgressKind::OpenaiResponsesMantle => Self::AdmittedAndOff(OPENAI_RESPONSES_MANTLE_ROWS),
            EgressKind::Local => Self::Admitted(&[]),
        }
    }

    /// The scope a direct lane of `provider_kind` carries.
    fn kind_scope(provider_kind: &str) -> Self {
        match provider_kind {
            kind::OPENAI_COMPAT => Self::WithoutLevels,
            kind::OPENAI_RESPONSES => Self::RankedAndOutputLimit,
            _ => Self::All,
        }
    }

    pub(super) fn admits(self, row: &FieldRepairRow) -> bool {
        match self {
            Self::All => !is_direct_chat_only(row) && !is_off_row(row) && !is_converse_only(row),
            Self::Converse => is_converse_only(row) || Self::All.admits(row),
            Self::WithoutLevels => (!is_ranked(row) || is_off_row(row)) && !is_converse_only(row),
            Self::RankedAndOutputLimit => {
                is_ranked(row) || matches!(row.surface, FieldSurface::MaxTokens)
            }
            Self::Admitted(paths) => paths.contains(&row.path),
            Self::AdmittedAndOff(paths) => paths.contains(&row.path) || is_off_row(row),
        }
    }
}
