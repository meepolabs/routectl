//! Child module of `learn_engine.rs`: how [`AttemptLearning`] answers one
//! rejection. The declared-edit undo runs first, then the moved-on settlement
//! of pending field steps, then the arbitration over the proposers; for a refused
//! setting of the operator's `payload_extras` the undo runs last. The whole
//! decision is wrapped so a repair the request's allowance refused is counted
//! once per rejection.

use std::collections::HashSet;

use routectl_core::ChatRequest;
use routectl_core::wire_check::EditSite;

use super::super::DispatchMeta;
use super::super::capability_learn::LearnDedupeKey;
use super::super::capability_observe::UntranslatedCapabilities;
use super::super::config_value::ConfigSetting;
use super::super::field_repair::{FieldSurface, SamplingParam, is_ranked, rejected_field};
use super::super::learn_proposers::carries_refused_member;
use super::super::learn_revert::answer_declared_edit;
use super::super::rejection_parser::{NamedRejection, RejectionKind};
use super::super::repair_budget::RepairBudget;
use super::super::replay_repair::replay_rejection_body_free;
use super::super::search_repair::sent_search_keys;
use super::learn_beta_repair::EngineSink;
use super::{
    Arbitration, AttemptLearning, FailureDecision, LeftOut, Rejection, RejectionInput,
    RejectionSite, arbitrate,
};

/// The sites whose declared edit of an effort level a rejection refusing
/// that level as a ranked one may be answered past.
const RANKED_EFFORT_SITES: [EditSite; 3] = [
    EditSite::EffortInjection,
    EditSite::Preflight,
    EditSite::FieldRepair,
];

/// The sites whose declared edit put a value on the wire that a refusal
/// naming another one may replace: the client's own value under another name
/// ([`EditSite::MaxTokensRename`], [`EditSite::LegacyFieldFold`]), one an
/// upstream named ([`EditSite::Preflight`], [`EditSite::FieldRepair`]), and
/// routectl's fill of a required field ([`EditSite::RequiredFieldDefault`]).
const REPLACEABLE_VALUE_SITES: [EditSite; 5] = [
    EditSite::Preflight,
    EditSite::FieldRepair,
    EditSite::RequiredFieldDefault,
    EditSite::MaxTokensRename,
    EditSite::LegacyFieldFold,
];

/// The config setting `rejection` refuses.
fn config_setting(rejection: &Rejection<'_>) -> Option<ConfigSetting> {
    let path = rejection.site.as_ref()?.setting()?;
    Some(ConfigSetting::at(
        rejection.target,
        rejection.client_req,
        path.as_slice(),
    ))
}

impl AttemptLearning<'_> {
    /// Arbitrate a rejection that already passed auth recovery: every
    /// proposer reads it, and the first proposal in [`ARBITRATION_ORDER`] that
    /// takes decides it -- replay strip, envelope field (the canary's repaired
    /// retry answering the same proposal when the reactive repair does not),
    /// beta withhold, tools the rejection names, the generic capability learner,
    /// then, for a rejection none of them recognizes, sending search results as
    /// data or leaving out an effort of "none" or an optional search. The field repair never sends one value of a
    /// field twice to a target, and every other repair fires at most once per
    /// target; none nests inside the per-target retry or the fallback walk, so
    /// the call count stays additive. Before the proposers, a repaired retry
    /// refused for a different field commits the field steps it proves.
    ///
    /// On `Proceed` the generic capability proposal is held for
    /// [`Self::observe_generic`]; the walk re-dispatches a `Retry` before it
    /// gets there. A rejection nothing recognizes is observed here instead when
    /// it is answered by leaving a part out: its wording is new whatever the
    /// retry gets, and `dedupe` keeps the walk from counting it again.
    ///
    /// `rejection.site` is what the attempt's settlement read off the wire;
    /// `None` arbitrates exactly as a rejection with no wire record. A site
    /// naming a path one or more declared routectl edits put on the wire, other
    /// than a config setting, is answered by undoing that edit, or not at all,
    /// and no proposer reads it: such a rejection says nothing about what the
    /// upstream accepts.
    /// The exceptions are edits, not undone, whose value a learned repair
    /// may replace (see [`Self::answer_declared`]): one required field
    /// routectl wrote with its own value, a value written at
    /// [`REPLACEABLE_VALUE_SITES`] when the rejection names an accepted one,
    /// a temperature an earlier field repair wrote when the rejection refuses
    /// the field, and an effort level the rejection refuses as a ranked one,
    /// written by the egress's injection, a pre-flight or an earlier field
    /// repair, alone or together. The proposers read those rejections as if no edit
    /// explained them.
    ///
    /// On `Retry` after the replay repair the running error is the
    /// rejection's body-free form, so a re-gate refusal cannot surface the
    /// reasoning blob a replay rejection may echo; the field, canary and beta
    /// repairs keep the raw rejection.
    ///
    /// A refused value of the operator's `payload_extras`
    /// ([`RejectionSite::config`]) is read by the field learners first, on every
    /// lane, and by no other. The undo answers what they leave: a refused value
    /// of a known field, a key no learned entry can be named after, or a setting
    /// named by an entry of its list or through the `type` of an object. A name
    /// that fits a setting and another place of the body says nothing about
    /// either, so nothing answers it.
    ///
    /// A rejection laid to the request's defective transcript (see
    /// [`Rejection::transcript_rejection`]) proceeds without consulting any
    /// proposer, after the declared-edit undo, and is held for
    /// [`Self::observe_generic`] so the generic learner skips it too.
    ///
    /// A rejection whose proposed repair the request's allowance could not pay
    /// for is counted once on the target's lane, whichever arm was refused.
    pub(in crate::router) fn on_rejection(
        &mut self,
        rejection: Rejection<'_>,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) -> FailureDecision {
        let target = rejection.target;
        budget.take_refusal();
        let decision = self.decide_rejection(rejection, attempt_req, meta, budget, dedupe);
        if budget.take_refusal() {
            self.router
                .metrics
                .incr_repair_budget_exhausted(target.learned_lane.as_ref());
        }
        decision
    }

    /// The body of [`Self::on_rejection`], every exit of which the caller
    /// reads the budget's refusal mark after.
    fn decide_rejection(
        &mut self,
        rejection: Rejection<'_>,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) -> FailureDecision {
        self.pending_capability = None;
        self.transcript_rejection = rejection.transcript_rejection;
        let is_config = rejection
            .site
            .as_ref()
            .is_some_and(|site| site.config.is_some());
        if !is_config
            && let Some(decision) = self.answer_declared(&rejection, attempt_req, meta, budget)
        {
            return decision;
        }
        if !self.transcript_rejection {
            self.settle_field_moved_on(&rejection, attempt_req, meta);
            if is_config
                && rejection
                    .site
                    .as_ref()
                    .and_then(RejectionSite::setting)
                    .is_none()
            {
                return FailureDecision::Proceed;
            }
            let decision = self.arbitrate_proposers(&rejection, attempt_req, meta, budget, dedupe);
            if !is_config || matches!(decision, FailureDecision::Retry { .. }) {
                return decision;
            }
        }
        if is_config {
            self.answer_declared(&rejection, attempt_req, meta, budget)
        } else {
            None
        }
        .unwrap_or(FailureDecision::Proceed)
    }

    /// The decision for a rejection laid to declared routectl edits: a retry
    /// when the one edit was undone, otherwise `Proceed` with no proposer
    /// consulted. `None` when no declared edit explains the rejection, or
    /// when the edits not undone are a required-field default, value edits the
    /// rejection names a replacement for, a moved temperature it refuses
    /// outright, or effort edits it refuses as a ranked level, which the
    /// proposers then answer.
    fn answer_declared(
        &mut self,
        rejection: &Rejection<'_>,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
    ) -> Option<FailureDecision> {
        let sent = self
            .named_row(rejection)
            .and_then(|named| Some((named.row, named.row.sent_value(attempt_req)?)));
        let setting = config_setting(rejection);
        let reverted = answer_declared_edit(
            &mut self.revert,
            rejection.site.as_ref(),
            rejection.client_req,
            attempt_req,
            meta,
            budget,
        )?;
        if !reverted {
            if RejectionSite::unreverted_reaches_proposers(rejection.site.as_ref())
                || self.ranks_declared_effort(rejection)
                || self.names_a_value_for_declared_edits(rejection, attempt_req)
                || self.refuses_a_moved_temperature(rejection)
            {
                return None;
            }
            return Some(FailureDecision::Proceed);
        }
        if let (Some(plan), Some((row, value))) = (self.field_plan.as_mut(), sent) {
            plan.note_undone(row, value);
        }
        meta.config_undone.extend(setting);
        self.skip_replay_backoff = true;
        Some(FailureDecision::Retry {
            last_err_body_free: None,
        })
    }

    /// Whether every declared edit a rejection names wrote the effort level,
    /// and the rejection refuses that effort as a ranked level: the upstream
    /// refused the level the request emits, which a ranked repair at a level
    /// not yet sent answers whoever wrote it. The egress injects an effort
    /// the client did not send, a pre-flight writes a learned level, and a
    /// field repair writes a replacement; two of them may declare the same
    /// pointer, as an injection and the repair that replaced it do. The
    /// egress declares the whole `output_config` when the client sent none,
    /// so its injection reaches this only beside a client `output_config`.
    fn ranks_declared_effort(&self, rejection: &Rejection<'_>) -> bool {
        rejection
            .site
            .as_ref()
            .is_some_and(|site| site.matched_edit.made_only_at(&RANKED_EFFORT_SITES))
            && self
                .named_row(rejection)
                .is_some_and(|named| is_ranked(named.row))
    }

    /// Whether every declared edit a rejection names was made at
    /// [`REPLACEABLE_VALUE_SITES`], and the rejection names a value to send in
    /// place of the one `attempt_req` carries. A refused field, whatever wrote
    /// it, names none, and neither does a refusal that repeats a value already
    /// sent or contradicts itself.
    fn names_a_value_for_declared_edits(
        &self,
        rejection: &Rejection<'_>,
        attempt_req: &ChatRequest,
    ) -> bool {
        rejection
            .site
            .as_ref()
            .is_some_and(|site| site.matched_edit.made_only_at(&REPLACEABLE_VALUE_SITES))
            && self.named_row(rejection).is_some_and(|named| {
                self.field_plan
                    .as_ref()
                    .is_some_and(|plan| plan.names_a_new_value(&named, attempt_req))
            })
    }

    /// Whether a rejection refuses the temperature outright after an earlier
    /// field repair moved it into a range: the upstream refuses the field
    /// whatever its value, so it is removed as if it had not been moved.
    fn refuses_a_moved_temperature(&self, rejection: &Rejection<'_>) -> bool {
        rejection
            .site
            .as_ref()
            .is_some_and(|site| site.matched_edit.made_only_at(&[EditSite::FieldRepair]))
            && self.named_row(rejection).is_some_and(|named| {
                named.kind == RejectionKind::UnsupportedField
                    && named.row.surface == FieldSurface::SamplingParam(SamplingParam::Temperature)
            })
    }

    /// The closed-table row a rejection names, as the field-row proposer
    /// would resolve it.
    fn named_row(&self, rejection: &Rejection<'_>) -> Option<NamedRejection> {
        rejected_field(
            self.router.field_repair_table(),
            rejection.native_class,
            rejection.err,
            rejection.target.provider_kind.unwrap_or(""),
            rejection.target.egress_kind,
            RejectionSite::sent_effort_of(rejection.site.as_ref()),
        )
        .filter(|named| RejectionSite::admits(rejection.site.as_ref(), named))
    }

    /// Whether the rejection answered by leaving the last part out named it.
    fn left_out_what_was_named(&self) -> bool {
        self.left_out.last().is_none_or(LeftOut::is_proven)
    }

    /// Run [`arbitrate`] over the proposers and turn its verdict into the
    /// walk's decision, holding a `Proceed`'s capability proposal.
    fn arbitrate_proposers(
        &mut self,
        rejection: &Rejection<'_>,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) -> FailureDecision {
        let setting = config_setting(rejection);
        let (err, class, target) = (rejection.err, rejection.class, rejection.target);
        let client_req = rejection.client_req;
        let withheld_betas = std::sync::Arc::clone(&attempt_req.routectl_internal.withheld_betas);
        let pending_rejection = rejection
            .site
            .as_ref()
            .filter(|_| !self.count_surface)
            .map(|site| site.pending);
        let thinking = RejectionSite::thinking_of(rejection.site.as_ref());
        let sent_search = sent_search_keys(target, client_req);
        let optional_search = self.router.removable_search_keys(target, client_req);
        let input = RejectionInput {
            err,
            class,
            native_class: rejection.native_class,
            target,
            replay_carried: self.replay_plan.is_some(),
            table: self.router.field_repair_table(),
            site: rejection.site.clone(),
            client_betas: &client_req.anthropic_beta,
            withheld_betas: &withheld_betas,
            beta_assembly: rejection.beta_assembly,
            carries_tool_changes: super::super::tool_change_repair::carries_tool_changes(
                attempt_req,
            ),
            sent_search: &sent_search,
            optional_search: &optional_search,
            account_refused_model: self.router.is_model_refusal(target, err),
            carries_refused_member: carries_refused_member(target, err, attempt_req),
            sends_search_results: FieldSurface::SearchResultBlock.present_in(attempt_req),
        };
        let mut sink = EngineSink {
            learning: self,
            err,
            target,
            attempt_req,
            meta,
            budget,
            pending_rejection,
            thinking,
        };
        let decided = arbitrate(&input, &mut sink);
        if matches!(decided, Arbitration::FieldRepair | Arbitration::CanaryRetry)
            && let Some(record) = meta.field_repairs.last_mut()
        {
            record.config = setting;
        }
        if decided == Arbitration::LeaveOut && !self.left_out_what_was_named() {
            let untranslated = UntranslatedCapabilities::default();
            self.observe_generic(err, class, target, client_req, &untranslated, dedupe, meta);
            if self.left_out.last() == Some(&LeftOut::OffEffort) {
                self.router.warn_unread_off_refusal(target);
            }
        }
        match decided {
            Arbitration::ReplayStrip => FailureDecision::Retry {
                last_err_body_free: replay_rejection_body_free(
                    err,
                    &class.class,
                    &target.provider_name,
                ),
            },
            Arbitration::FieldRepair
            | Arbitration::CanaryRetry
            | Arbitration::BetaRepair
            | Arbitration::LeaveOut => FailureDecision::Retry {
                last_err_body_free: None,
            },
            Arbitration::Proceed(resolved) => {
                self.pending_capability = resolved;
                FailureDecision::Proceed
            }
        }
    }
}
