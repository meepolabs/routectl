//! Child module of `learn_engine.rs`: the `RepairSink` the arbitration
//! applies repairs through, and the beta repair's effect on a live attempt.
//!
//! The beta repair edits nothing but the attempt's withheld set. Every
//! anthropic-vocabulary egress already drops a withheld client flag before
//! the wire, keeps its floor, and re-adds the body-implied set after the
//! withhold, so those guards keep holding on the repaired attempt.

use std::sync::Arc;

use routectl_core::warn_dedup::{CappedWarnSet, WarnDecision};
use routectl_core::{ChatRequest, Error, ReasoningConfig, sanitize_for_log};

use routectl_core::capability::SignalTier;
use routectl_core::wire_check::{EditKind, EditSite, EgressKind};

use super::super::edit_declare::{declare_field_edit, fidelity_dialect};
use super::super::field_repair::{FieldSurface, MemberOwner, states_off};
use super::super::rejection_parser::{NamedRejection, RawPath};
use super::super::repair_budget::RepairBudget;
use super::super::{DispatchMeta, DispatchTarget, Router};
use super::super::{search_repair, tool_change_repair};
use super::{AttemptLearning, LeftOut, RepairSink, ThinkingShape};

/// The repair effects against one live attempt: the target's learner state
/// plus the request-scoped budget and the attempt body it may edit.
pub(super) struct EngineSink<'s, 'a> {
    pub(super) learning: &'s mut AttemptLearning<'a>,
    pub(super) err: &'s Error,
    pub(super) target: &'s DispatchTarget,
    pub(super) attempt_req: &'s mut ChatRequest,
    pub(super) meta: &'s mut DispatchMeta,
    pub(super) budget: &'s mut RepairBudget,
    /// The rejection's position among the request's pending wire
    /// rejections; `None` when the walk records none for it.
    pub(super) pending_rejection: Option<usize>,
    /// The thinking shape the refused attempt's egress body sent.
    pub(super) thinking: ThinkingShape,
}

impl RepairSink for EngineSink<'_, '_> {
    fn strip_replay(&mut self) -> bool {
        self.learning.try_replay_repair(
            self.err,
            self.target,
            self.attempt_req,
            self.meta,
            self.budget,
        )
    }

    fn repair_field(&mut self, named: NamedRejection) -> bool {
        self.learning.try_field_repair(
            named,
            self.thinking,
            self.err,
            self.target,
            self.attempt_req,
            self.meta,
            self.budget,
        )
    }

    fn canary_retry(&mut self, named: NamedRejection) -> bool {
        self.learning.try_canary_repair(
            named,
            self.err,
            self.target,
            self.attempt_req,
            self.meta,
            self.budget,
        )
    }

    fn remove_member(&mut self, path: &RawPath, owner: MemberOwner, tier: SignalTier) -> bool {
        self.learning.try_member_repair(
            (path, owner),
            tier,
            self.err,
            self.target,
            self.attempt_req,
            self.meta,
            self.budget,
        )
    }

    fn withhold_betas(&mut self, flags: Vec<String>) -> bool {
        self.learning.try_beta_repair(
            flags,
            self.target,
            self.attempt_req,
            self.budget,
            self.pending_rejection,
        )
    }

    fn leave_out(&mut self, part: LeftOut) -> bool {
        self.learning.try_leave_out(
            part,
            self.target,
            self.attempt_req,
            self.meta,
            self.budget,
            self.pending_rejection,
        )
    }
}

impl AttemptLearning<'_> {
    /// Withhold `flags` from `attempt_req` and re-dispatch, at most once per
    /// target. Refused, charging nothing, when this target already repaired
    /// a beta rejection; `budget.draw()` is the last condition.
    ///
    /// The repaired flags are kept for the rest of the chain iteration, so a
    /// same-target retry that succeeds after the repaired attempt failed
    /// still settles them: that success was served without them too. The
    /// wire rejection at `pending_rejection` is joined the same way.
    pub(super) fn try_beta_repair(
        &mut self,
        flags: Vec<String>,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        budget: &mut RepairBudget,
        pending_rejection: Option<usize>,
    ) -> bool {
        if !self.repaired_betas.is_empty() {
            return false;
        }
        if !budget.draw() {
            return false;
        }
        let mut next: Vec<String> = attempt_req.routectl_internal.withheld_betas.to_vec();
        next.extend(flags.iter().cloned());
        attempt_req.routectl_internal.withheld_betas = Arc::from(next);
        tracing::debug!(
            state_key = %sanitize_for_log(&target.state_key),
            count = flags.len(),
            flags = %sanitize_for_log(&flags.join(",")),
            "upstream rejected named beta flags; retrying once without them",
        );
        self.repaired_betas = flags;
        self.left_out_rejections.extend(pending_rejection);
        self.skip_replay_backoff = true;
        true
    }
}

impl AttemptLearning<'_> {
    /// Take `part` off the attempt and re-dispatch, at most once per target for
    /// each kind of part. Refused, charging nothing, when the attempt does not
    /// carry it, as after an earlier removal, or now requires the search;
    /// `budget.draw()` is the last condition. The removal is declared on the
    /// attempt's wire record and the calibration estimate re-stamped, as for
    /// every dispatch-path payload mutation. The wire rejection at
    /// `pending_rejection` is joined as a beta repair's is.
    pub(super) fn try_leave_out(
        &mut self,
        part: LeftOut,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        pending_rejection: Option<usize>,
    ) -> bool {
        let is_removable = match &part {
            LeftOut::Changes => tool_change_repair::carries_tool_changes(attempt_req),
            LeftOut::Search { .. } => {
                target.wire().sends_search(attempt_req)
                    && !search_repair::requires_search(target, attempt_req)
            }
            LeftOut::OffEffort => states_off(attempt_req),
            LeftOut::SearchResultBlock => FieldSurface::SearchResultBlock.present_in(attempt_req),
        };
        if !is_removable {
            return false;
        }
        if !budget.draw() {
            return false;
        }
        match &part {
            LeftOut::Changes => {
                tool_change_repair::strip_and_declare(target, attempt_req, EditSite::FieldRepair);
            }
            LeftOut::Search { .. } => {
                search_repair::leave_out_and_declare(target, attempt_req, EditSite::FieldRepair);
            }
            LeftOut::OffEffort => {
                self.leave_out_surface(
                    FieldSurface::Effort(ReasoningConfig::OFF_EFFORT),
                    target,
                    attempt_req,
                );
            }
            LeftOut::SearchResultBlock => {
                self.leave_out_surface(FieldSurface::SearchResultBlock, target, attempt_req);
            }
        }
        super::super::replay_repair::restamp_calibration_estimate(attempt_req, meta);
        tracing::debug!(
            state_key = %sanitize_for_log(&target.state_key),
            capability_key = %part.capability_key(),
            reason = part.reason(),
            "retrying once without an optional part of the request",
        );
        self.left_out.push(part);
        self.left_out_rejections.extend(pending_rejection);
        self.skip_replay_backoff = true;
        true
    }

    /// Leave `surface` out of the attempt. A held test of what an earlier
    /// refusal of it taught is let go: whatever is served now did not carry it.
    fn leave_out_surface(
        &mut self,
        surface: FieldSurface,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
    ) {
        let wire = fidelity_dialect(target, attempt_req);
        if surface.drop_from(attempt_req) {
            let site = EditSite::FieldRepair;
            declare_field_edit(attempt_req, wire, site, surface, EditKind::Remove);
        }
        if let Some(plan) = self.field_plan.as_mut() {
            plan.release_untested(surface);
        }
    }
}

/// Distinct settings remembered before new ones stop being warned about.
const UNREAD_OFF_WARN_CAP: usize = 1024;

/// Provider entry, model, and the setting as the lane's body names it.
pub(in crate::router) type UnreadOffWarned = CappedWarnSet<(String, String, &'static str)>;

pub(in crate::router) fn unread_off_warned() -> UnreadOffWarned {
    CappedWarnSet::new(UNREAD_OFF_WARN_CAP)
}

impl Router {
    /// Name the setting whose "none" `target` refused in words routectl cannot
    /// read, once per [`UnreadOffWarned`] key.
    pub(super) fn warn_unread_off_refusal(&self, target: &DispatchTarget) {
        let setting = match target.egress_kind {
            Some(EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle) => {
                "reasoning.effort"
            }
            _ => "reasoning_effort",
        };
        let provider = target.provider_name.clone();
        let model = target.nickname.clone().unwrap_or_default();
        match self
            .unread_off_warned
            .admit((provider.clone(), model.clone(), setting))
        {
            WarnDecision::Emit => tracing::warn!(
                provider = %sanitize_for_log(&provider),
                model = %sanitize_for_log(&model),
                setting,
                remembered = false,
                "effort of none refused in unknown words; retried without it"
            ),
            WarnDecision::CapReached { notice: true } => tracing::warn!(
                cap = self.unread_off_warned.cap(),
                "unreadable effort refusal dedup is full; new models are no longer warned"
            ),
            WarnDecision::AlreadyWarned | WarnDecision::CapReached { notice: false } => {}
        }
    }
}

#[cfg(test)]
#[path = "learn_beta_repair_tests.rs"]
mod learn_beta_repair_tests;
