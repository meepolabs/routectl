//! The two halves of [`FieldRepairPlan::apply_candidate`] around its mutation:
//! choosing the guard a new step settles through, before the request is
//! touched, and installing the step once it has been.
//!
//! The order between them is the plan's invariant: everything that may refuse
//! runs before the mutation, and nothing after it can fail.

use std::time::Instant;

use routectl_core::capability::SignalTier;
use routectl_core::wire_check::EditSite;
use routectl_core::{ChatRequest, Error};

use crate::field_verdict::{FieldAdmission, FieldRepairGuard};
use crate::field_verdict_value::VerdictValue;

use super::super::super::DispatchMeta;
use super::super::super::edit_declare::declare_field_edit;
use super::super::super::rejection_parser::FieldIdentity;
use super::super::super::repair_budget::RepairBudget;
use super::super::FieldSurface;
use super::{FieldEdit, FieldRepairPlan, PastValue, Repair, RepairStep};

#[cfg(all(test, not(debug_assertions)))]
use {
    super::super::{FieldRepairRow, FieldTransform},
    super::{FieldRepairCandidate, RejectionKind},
};

/// Where a step's guard comes from.
pub(super) enum Claim<'a> {
    /// The candidate's own admission guard, or none on a non-settling plan.
    Kept,
    /// The guard of the pending step on the same row, whose value this step
    /// replaces.
    Inherited,
    /// A fresh claim for a row an earlier step released, one admitted after
    /// the plan's admission, or one whose acting verdict this step's value
    /// replaces.
    Reclaimed(FieldRepairGuard<'a>),
    /// No claim: a row whose claim a sibling request holds, a row whose acting
    /// verdict the step does not replace, or a value replacing one a pending
    /// step wrote when the admission is refused. The refusal fully
    /// determines the edit, so the step still repairs the attempt, but it
    /// holds no guard, so it commits nothing and releases no slot it never
    /// took.
    Unheld,
}

/// A candidate whose edit has been applied to the request, and what its step
/// needs to be installed.
pub(super) struct MutatedCandidate<'a> {
    pub(super) idx: usize,
    pub(super) repair: Repair,
    pub(super) claim: Claim<'a>,
    /// What the edit found at the field; `None` for a value no refusal can
    /// name.
    pub(super) past: Option<PastValue>,
    /// Whether the applied ceiling lowered routectl's fill rather than a
    /// client value.
    pub(super) fill_clamped: bool,
    /// Whether the applied drop took a choice of the client's off the wire.
    pub(super) loses_choice: bool,
}

impl<'a> FieldRepairPlan<'a> {
    /// The guard a step on candidate `idx` settles through, read before the
    /// mutation. A step on a row a pending step holds takes that guard over.
    /// A row the first repair released, or one admitted after the plan's
    /// admission, is claimed through the admission's own inputs. A verdict
    /// acting on the row is claimed only for another value the lane may learn
    /// from this refusal. When that does not hold, or a sibling request holds
    /// the row's claim, the step is [`Claim::Unheld`]. When the admission is
    /// refused, a replacement of a value a pending step on the same field
    /// wrote is [`Claim::Unheld`]; every other such row is `None`, so the
    /// rejection stays terminal.
    pub(super) fn claim(&self, idx: usize, repair: Repair) -> Option<Claim<'a>> {
        let candidate = &self.candidates[idx];
        if candidate.guard.is_some() {
            return Some(Claim::Kept);
        }
        let row = candidate.row;
        let is_held = |step: &RepairStep<'_>| step.row.path == row.path && step.guard.is_some();
        if self.pending.iter().any(is_held) {
            return Some(Claim::Inherited);
        }
        let replacement: Option<VerdictValue> = repair
            .edit
            .verdict_value()
            .filter(|_| repair.mintable && repair.tier == SignalTier::SelfIdentifying)
            .filter(|value| row.can_learn(*value));
        let (Some(admission), Some(key)) = (self.reclaim.as_ref(), candidate.key.as_ref()) else {
            return Some(Claim::Kept);
        };
        match admission.registry.admit_repair_as(
            key,
            &admission.base_url,
            admission.admission,
            replacement,
            Instant::now(),
        ) {
            FieldAdmission::Admitted(guard) => Some(Claim::Reclaimed(guard)),
            FieldAdmission::Contended | FieldAdmission::Acting => Some(Claim::Unheld),
            FieldAdmission::Refused => self.replaces_pending_value(idx).then_some(Claim::Unheld),
        }
    }

    /// Whether a pending step already repaired candidate `idx`'s field: the
    /// value it carries is a replacement this request wrote.
    fn replaces_pending_value(&self, idx: usize) -> bool {
        let identity = FieldIdentity::of_row(&self.candidates[idx].row);
        self.pending
            .iter()
            .any(|step| FieldIdentity::of_row(&step.row) == identity)
    }

    /// Install the step for a candidate whose edit is already in
    /// `attempt_req`: charge the allowance, declare the edit, hand the step
    /// its guard, release every other candidate's guard, re-stamp the
    /// estimate, record the step, and release each guard on its field that has
    /// nothing left to teach. Returns the rejection's status.
    ///
    /// This is the one place that must not have a refusal branch. The field
    /// is already changed, so reporting "no repair" here would leave the
    /// caller's walk holding a silently altered request that it believes it
    /// never repaired, which is strictly worse than either repairing or
    /// refusing. Hence the infallible return.
    pub(super) fn install_step(
        &mut self,
        mutated: MutatedCandidate<'a>,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        rejection: &Error,
    ) -> u16 {
        let MutatedCandidate {
            idx,
            repair,
            claim,
            past,
            fill_clamped,
            loses_choice,
        } = mutated;
        let row = self.candidates[idx].row;
        let mintable = repair.mintable && !matches!(claim, Claim::Unheld);
        // Charged unconditionally: `check_or_mark_refusal` held before the
        // mutation, which is what makes a refusal here impossible, so the
        // invariant is asserted rather than branched on.
        let charged = budget.draw();
        debug_assert!(
            charged,
            "check_or_mark_refusal held before the mutation, so the draw after it cannot fail",
        );
        if !fill_clamped {
            self.declare_repair(attempt_req, row.surface, repair.edit);
        }
        let guard = self.take_step_guard(idx, claim);
        super::super::super::replay_repair::restamp_calibration_estimate(attempt_req, meta);
        let reject_status = super::super::super::class_observe::upstream_facts(rejection)
            .status
            .unwrap_or(0);
        self.history
            .extend(past.map(|past| (FieldIdentity::of_row(&row), past)));
        self.pending.push(RepairStep {
            row,
            edit: repair.edit,
            kind: repair.kind,
            tier: repair.tier,
            fill_clamped,
            loses_choice,
            handle: None,
            reject_status,
            mintable,
            guard,
        });
        self.release_unteaching(&FieldIdentity::of_row(&row));
        self.applied = true;
        reject_status
    }

    /// Release the guard of every pending step on the field `identity` that
    /// would commit nothing if it were proven now, asked as
    /// [`Self::commit_pending`] asks it: a refusal that may not be learned, a
    /// refused value answered by a drop, or a value the request now sends that
    /// the step's row cannot learn. Its slot would keep a request beside this
    /// one from learning. A released step still settles its repair record and
    /// clears nothing, and a later step that can teach claims the slot again.
    fn release_unteaching(&mut self, identity: &FieldIdentity) {
        let teaches: Vec<bool> = self
            .pending
            .iter()
            .map(|step| {
                FieldIdentity::of_row(&step.row) != *identity
                    || step.repair_teaches(self.proven_value(step))
            })
            .collect();
        for (step, teaches) in self.pending.iter_mut().zip(teaches) {
            if !teaches {
                drop(step.guard.take());
            }
        }
    }

    /// Declare the repair's edit on the attempt's wire. Not called for a
    /// clamped fill: that value is still the egress's declared default, and a
    /// second declaration at the same pointer would read as a conflict to the
    /// next rejection there and keep it from the proposers.
    fn declare_repair(
        &self,
        attempt_req: &mut ChatRequest,
        surface: FieldSurface,
        edit: FieldEdit,
    ) {
        declare_field_edit(
            attempt_req,
            self.wire,
            EditSite::FieldRepair,
            surface,
            edit.declared_kind(),
        );
    }

    /// The guard the step on candidate `idx` settles through, taken from
    /// where `claim` says it lives, then every OTHER candidate's guard
    /// released.
    ///
    /// The others are released now rather than held to settlement, which
    /// frees each unused single-flight slot for a sibling request that CAN
    /// settle that row instead of pinning it for the rest of this walk. Only
    /// the first repair finds any left to release.
    fn take_step_guard(&mut self, idx: usize, claim: Claim<'a>) -> Option<FieldRepairGuard<'a>> {
        let guard = match claim {
            Claim::Reclaimed(guard) => Some(guard),
            Claim::Inherited => {
                let row = self.candidates[idx].row;
                self.pending
                    .iter_mut()
                    .filter(|step| step.row.path == row.path)
                    .find_map(|step| step.guard.take())
            }
            Claim::Kept => self.candidates[idx].guard.take(),
            Claim::Unheld => None,
        };
        for (other, candidate) in self.candidates.iter_mut().enumerate() {
            if other != idx {
                drop(candidate.guard.take());
            }
        }
        guard
    }

    /// A guardless plan over the divergent test surface: the shape that reaches
    /// `apply_candidate`'s fail-closed branch. Test-only, and deliberately not
    /// constructible any other way.
    #[cfg(all(test, not(debug_assertions)))]
    pub(in crate::router) fn divergent_for_tests() -> Self {
        Self::admitted(
            vec![FieldRepairCandidate::unsettled(FieldRepairRow {
                // Outside the closed table deliberately: the surface is not a
                // row (see `FieldRepairTable`), and this path exists only so the
                // candidate is well formed.
                path: "divergent.surface.for.tests",
                surface: super::super::FieldSurface::DivergentForTests,
                transform: FieldTransform::Drop,
                class: super::super::TransformClass::Envelope,
                count_tokens_validates: false,
            })],
            None,
            None,
        )
    }

    /// Drive [`Self::apply_candidate`] for this plan's only candidate, skipping
    /// the rejection-to-candidate selection.
    ///
    /// Test-only, and the ONLY way the fail-closed branch is reachable: the
    /// divergent surface has no closed-table row, so no rejection can select it.
    /// The production effect path is called directly, so a mutation to the
    /// refusal, the charge, or the mutation ordering is observable here.
    #[cfg(all(test, not(debug_assertions)))]
    pub(in crate::router) fn apply_sole_candidate_for_tests(
        &mut self,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        rejection: &Error,
    ) -> Option<u16> {
        assert_eq!(
            self.candidates.len(),
            1,
            "the divergent fixture holds exactly one candidate",
        );
        let repair = Repair {
            edit: FieldEdit::Drop,
            kind: RejectionKind::UnsupportedField,
            tier: SignalTier::SelfIdentifying,
            mintable: true,
        };
        self.apply_candidate(0, repair, attempt_req, meta, budget, rejection)
    }
}
