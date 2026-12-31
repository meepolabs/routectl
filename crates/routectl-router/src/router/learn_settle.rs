//! How each carry the engine holds settles on a successful attempt: the
//! reasoning-replay carry, the envelope-field carry, and the field canary;
//! and how the envelope-field carry's pending steps settle when a repaired
//! retry is refused for a different field.

use std::time::Instant;

use routectl_core::ChatRequest;

use crate::feature_keys::derive_feature_keys;
use crate::field_verdict::FieldVerdictKey;

use super::super::field_repair::FieldRepairPlan;
use super::super::replay_repair::settle_replay_repair;
use super::super::{DispatchMeta, DispatchTarget};
use super::{AttemptLearning, Rejection, RejectionSite};

impl AttemptLearning<'_> {
    /// A stripped repair that reached success confirms the negative of every
    /// pair the plan still holds (commit); a carried variant that succeeded outright proves the pair
    /// works, so any resident (lapsed) negative clears.
    ///
    /// A token count settles by drop: dropping the plan releases its slots
    /// and leaves any resident entry as it was. A count success is not the
    /// optimistic probe the two-phase learn settles, so committing or
    /// clearing off it would persist a conclusion nothing tested. A success
    /// after a repair on a local target settles the same way.
    pub(super) fn settle_replay_success(&mut self, req: &ChatRequest, meta: &mut DispatchMeta) {
        let Some(plan) = self.replay_plan.take() else {
            return;
        };
        if self.success_teaches_nothing() {
            drop(plan);
            if let Some(repair) = self.replay_repair {
                settle_replay_repair(meta, repair, false);
            }
            return;
        }
        if let Some(repair) = self.replay_repair {
            let features = derive_feature_keys(
                req.tools.as_deref().unwrap_or(&[]),
                req.provider_extras.as_ref(),
                req.response_format.as_ref(),
            );
            let rows = plan.commit(self.replay_reject_status, &features, Instant::now());
            let learned = !rows.is_empty();
            meta.learned_capabilities.extend(rows);
            settle_replay_repair(meta, repair, learned);
        } else {
            meta.cleared_capabilities.extend(plan.settle_success());
        }
    }

    /// A repaired retry that reached success confirms every pending step
    /// (commit); an UNREPAIRED success proves the field is accepted, so any
    /// resident verdict clears. A target that applied a repair never clears,
    /// even when an earlier moved-on commit left nothing pending: the request
    /// that succeeded was not the unrepaired one.
    ///
    /// Either way the effort level and thinking type `sent` (the body that
    /// succeeded) carried were accepted, so their own verdicts clear after
    /// the commit; see [`Self::clear_sent_effort`].
    pub(super) fn settle_field_success(
        &mut self,
        req: &ChatRequest,
        sent: &ChatRequest,
        target: &DispatchTarget,
        meta: &mut DispatchMeta,
    ) {
        let Some(mut plan) = self.field_plan.take() else {
            self.clear_sent_effort(sent, target, &[], meta);
            self.clear_sent_thinking_type(sent, target, &[], meta);
            return;
        };
        if plan.has_applied() {
            self.commit_field_steps(&mut plan, req, meta);
            self.clear_sent_effort(sent, target, &[], meta);
            self.clear_sent_thinking_type(sent, target, &[], meta);
        } else {
            let clears = plan.settle_success();
            meta.cleared_capabilities.extend(clears.events);
            self.clear_sent_effort(sent, target, &clears.keys, meta);
            self.clear_sent_thinking_type(sent, target, &clears.keys, meta);
        }
    }

    /// Clear the verdict of the effort level the accepted body `sent`
    /// carried, AFTER any commit of the same settlement: a request that
    /// commits `.X = Y` and then clears `.Y` leaves no window where its own
    /// commit is undone, and two requests committing `.X = Y` and `.Y = X`
    /// cannot both keep their verdict, since each clears the other's key
    /// after its own commit. A key in `removed` was already removed by this
    /// settlement's own guard.
    ///
    /// Never on the count surface: verdicts carry no surface, and a token
    /// count proves nothing about whether a completion accepts the level.
    fn clear_sent_effort(
        &self,
        sent: &ChatRequest,
        target: &DispatchTarget,
        removed: &[FieldVerdictKey],
        meta: &mut DispatchMeta,
    ) {
        if self.count_surface {
            return;
        }
        meta.cleared_capabilities
            .extend(self.router.clear_accepted_effort(target, sent, removed));
    }

    /// Clear the verdict of the thinking type the accepted body `sent`
    /// carried, on the terms of [`Self::clear_sent_effort`]: the type rows
    /// rewrite into each other, so two requests committing `enabled ->
    /// adaptive` and `adaptive -> enabled` cannot both keep their verdict.
    fn clear_sent_thinking_type(
        &self,
        sent: &ChatRequest,
        target: &DispatchTarget,
        removed: &[FieldVerdictKey],
        meta: &mut DispatchMeta,
    ) {
        if self.count_surface {
            return;
        }
        meta.cleared_capabilities.extend(
            self.router
                .clear_accepted_thinking_type(target, sent, removed),
        );
    }

    /// Commit every pending step when a repaired retry was refused for a
    /// different field the body that went out is confirmed to carry: the
    /// upstream read past each pending field, so each is proven even if the
    /// new field cannot be repaired. A field whose presence cannot be told
    /// commits nothing. Features come from the client's request, as on
    /// success.
    ///
    /// A pending effort or thinking-type step proven this way proves the
    /// level or type `sent` carried was read past and accepted, so its own
    /// verdict clears after the commit, as on success.
    pub(super) fn settle_field_moved_on(
        &mut self,
        rejection: &Rejection<'_>,
        sent: &ChatRequest,
        meta: &mut DispatchMeta,
    ) {
        if !confirms_path_present(rejection.site.as_ref()) {
            return;
        }
        let Some(mut plan) = self.field_plan.take() else {
            return;
        };
        let provider_kind = rejection.target.provider_kind.unwrap_or("");
        let egress = rejection.target.egress_kind;
        if plan.moved_on_by(
            rejection.native_class,
            rejection.err,
            sent,
            provider_kind,
            egress,
        ) {
            let effort_proven = plan.has_pending_effort();
            let thinking_type_proven = plan.has_pending_thinking_type();
            self.commit_field_steps(&mut plan, rejection.client_req, meta);
            if effort_proven {
                self.clear_sent_effort(sent, rejection.target, &[], meta);
            }
            if thinking_type_proven {
                self.clear_sent_thinking_type(sent, rejection.target, &[], meta);
            }
        }
        self.field_plan = Some(plan);
    }

    /// Settle every pending step of `plan` and record each outcome on its
    /// repair record.
    fn commit_field_steps(
        &self,
        plan: &mut FieldRepairPlan<'_>,
        req: &ChatRequest,
        meta: &mut DispatchMeta,
    ) {
        let features =
            super::super::field_repair::request_feature_keys(self.router.field_repair_table(), req);
        // Each `learned` claim is derived from whether that step's commit
        // actually inserted a verdict into the live learned registry, never
        // asserted alongside it: a non-settling plan commits nothing, and a
        // summary that claimed otherwise would be a false learning claim.
        // The durable write is reported separately and may still be refused.
        for step in plan.commit_pending(&features, Instant::now()) {
            let learned = step.learned.is_some();
            meta.learned_capabilities.extend(step.learned);
            if let Some(repair) = step.handle {
                self.router
                    .note_field_repair_succeeded(meta, repair, learned);
            }
        }
    }

    /// Two canary success shapes mean opposite things: an UNREPAIRED success
    /// proves the verdict wrong, while a success that arrived only after the
    /// canary's same-field repaired retry re-confirms it. A refused-VALUE
    /// rejection already settled the canary as inconclusive in the repair
    /// branch, so no plan is left here and its repair only reports success. The
    /// repair of a refused FIELD reports whether the confirmation was learned.
    ///
    /// A success of a body `sent` that no longer carries the canary's field
    /// says nothing about it, so it settles inconclusive.
    pub(super) fn settle_canary_success(
        &mut self,
        req: &ChatRequest,
        sent: &ChatRequest,
        meta: &mut DispatchMeta,
    ) {
        let learned = self.settle_canary_verdict(req, sent, meta);
        if let Some(repair) = self.canary_repair {
            self.router
                .note_field_repair_succeeded(meta, repair, learned);
        }
    }

    /// Settle the canary plan's verdict, returning whether its confirmation
    /// was learned.
    fn settle_canary_verdict(
        &mut self,
        req: &ChatRequest,
        sent: &ChatRequest,
        meta: &mut DispatchMeta,
    ) -> bool {
        let Some(plan) = std::mem::take(&mut self.preflight).into_canary() else {
            return false;
        };
        if self.canary_repair_attempted {
            let features = super::super::field_repair::request_feature_keys(
                self.router.field_repair_table(),
                req,
            );
            let confirmed = plan.settle_confirmed(
                self.router.field_verdicts(),
                self.canary_reject_status,
                features,
                Instant::now(),
            );
            let learned = confirmed.is_some();
            meta.learned_capabilities.extend(confirmed);
            learned
        } else if !plan.is_carried_by(sent) {
            plan.settle_inconclusive();
            false
        } else {
            meta.cleared_capabilities
                .extend(plan.settle_disproved(self.router.field_verdicts()));
            false
        }
    }
}

/// Whether the body that went out is confirmed to carry the path the
/// rejection names. Unknown presence is not confirmation: only a field the
/// upstream read can prove it read past the fields before it.
fn confirms_path_present(site: Option<&RejectionSite>) -> bool {
    site.and_then(|site| site.in_egress) == Some(true)
}
