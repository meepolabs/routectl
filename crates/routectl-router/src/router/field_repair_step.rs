//! The repair steps one [`FieldRepairPlan`] has applied and not yet settled,
//! and the plan that owns them.
//!
//! A plan admits every closed-table row its attempt carries, then repairs
//! whichever row a rejection names. Each repair becomes a [`RepairStep`]: the
//! row, the edit it made, what the rejection refused and how confidently it
//! was attributed, the status that rejection carried, the request's repair
//! record, and the single-flight guard the step settles through. Edits
//! accumulate on the attempt request in place and the walk re-dispatches that
//! request; the steps exist for settlement and are never re-applied.
//!
//! Each step settles on its own evidence: [`FieldRepairPlan::commit_pending`]
//! commits every pending step with that step's own tier, value and status,
//! and every other exit releases each step's guard by drop. Two things prove
//! the pending steps: a success of the repaired request, and a repaired
//! retry the upstream refuses for a DIFFERENT field
//! ([`FieldRepairPlan::moved_on_by`]), since an upstream that moved on to
//! another field accepted the fields it passed. A refusal that repeats
//! another limit than the one sent, or names temperatures that do not exclude
//! the one sent, answers some other body ([`answers_another_body`]), so it
//! neither repairs a field nor proves one.
//!
//! A field refused again is repaired again, pending or committed, when the
//! refusal names a value this target was not sent yet ([`PastValue`]); a
//! removed field is never repaired again. So no value goes out twice for one
//! field and the chain ends within the request's budget. The new step stands
//! BESIDE the earlier ones. A row that names one value (an effort level, a
//! thinking type) has its own key, so its step holds its own guard; a step on
//! the row an earlier step repaired takes that step's guard over. When the
//! steps are proven, each step still holding a guard commits the value the
//! LAST step on its field wrote, the one the upstream accepted, and only where
//! its own refusal may be learned. A value its row cannot store
//! ([`FieldRepairRow::can_learn`]) is not learned, and neither is any value it
//! replaced, so a step's guard is released as soon as such a value is written
//! ([`FieldRepairPlan::release_unteaching`]).
//!
//! A level that pre-flight wrote is not a step here: when the upstream then
//! refuses that level, the commit learns the written level's own row and
//! leaves the source level's verdict naming the level pre-flight wrote. The
//! pre-flight effort chain follows that verdict through each acting row to the
//! final level, so the source verdict is not rewritten.

use std::borrow::Cow;
use std::time::Instant;

use routectl_core::capability::SignalTier;
use routectl_core::failure_class::FailureClass;
use routectl_core::wire_check::{EgressKind, IngressDialect};
use routectl_core::{ChatRequest, Error};

use crate::field_verdict::{FieldRepairGuard, FieldVerdictKey, FieldVerdictRegistry};
use crate::field_verdict_value::VerdictValue;
use crate::state_key::StateKey;

use super::super::field_verdict_observability::ChainStepTally;
use super::super::learn_engine::{EffortRank, ThinkingShape};
use super::super::rejection_parser::{
    EchoedLimit, FieldIdentity, NamedRejection, RejectionKind, RejectionValue, TemperatureRefusal,
    level_the_model_refuses, localized_field,
};
use super::super::repair_budget::RepairBudget;
use super::super::{CapabilityClearedEvent, CapabilityLearnEvent, DispatchMeta};
use super::{FieldRepairHandle, FieldRepairRow, FieldSurface, FieldTransform, RepairRecord};

/// What an earlier repair on this target found at a field.
///
/// Only a repair of the field, or the undo of an edit there
/// ([`FieldRepairPlan::note_undone`]), changes its value, and both answer a
/// refusal of the value that went out. So the entries of a field, with the
/// value the request carries now, are every value this target was sent for it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PastValue {
    /// The value the upstream refused, which the repair replaced.
    Refused(VerdictValue),
    /// The temperature the upstream refused, which the repair replaced.
    RefusedTemperature(f64),
    /// The repair removed the field.
    Removed,
}

/// The admitted L0 repair for one attempt: EVERY closed-table row the attempt
/// carries, each with the two-phase guard whose settlement the dispatch arm
/// owes, plus the steps the arm has repaired and not yet settled.
///
/// One candidate per present row rather than only the first, because the
/// rejection decides WHICH row is repaired and the upstream can name any of
/// them: an admission holding only the first present row starves a rejection
/// naming a later one -- the arm would find the plan's row unnamed, leave the
/// rejection on its ordinary terminal path, and the repairable field would
/// never be repaired on that lane.
///
/// The FIRST repair releases every other candidate's guard (see
/// [`Self::apply_named`]), so a sibling request that can settle those rows is
/// not starved while this walk retries. A later step on a released row claims
/// its guard again through the same admission, which is why the plan keeps
/// the admission's inputs.
///
/// Holding this is the PROVISIONAL phase -- nothing is persisted while it
/// lives. The dispatch arm settles each step exactly once:
/// [`Self::commit_pending`] when the repaired retry succeeded or was refused
/// for a different field, and release-by-drop on every other exit (a
/// same-field rejection with no new value to send, an unrelated error, a
/// fallback hop, a client disconnect), which learns nothing and strands no
/// slot. A plan that never
/// applied a repair settles through [`Self::settle_success`] when its
/// attempt succeeded outright.
pub(in crate::router) struct FieldRepairPlan<'a> {
    /// The table the candidates were admitted from, and so the only rows a
    /// rejection may name for this plan.
    candidates: Vec<FieldRepairCandidate<'a>>,
    /// The repairs applied and not yet settled, in the order they were made.
    pending: Vec<RepairStep<'a>>,
    /// The carried-member removals applied and not yet settled, in the order
    /// they were made; see [`member`].
    members: Vec<member::MemberStep<'a>>,
    /// What each repair or undo on this target found, oldest first. Outlives the
    /// pending lists, which a commit drains.
    history: Vec<(FieldIdentity, PastValue)>,
    /// Whether any repair was applied on this target. Once one was, the
    /// request that reaches the upstream is not the unrepaired one, so its
    /// success can never prove the carried fields accepted.
    applied: bool,
    /// Whether the target's base URL names a local destination.
    local: bool,
    /// Whether the client's own top-level field asks for one tool call.
    asked_one_call: bool,
    /// The wire dialect the attempt shares with its client, for declaring the
    /// repair's edit; `None` on a translation lane.
    wire: Option<IngressDialect>,
    /// What a later step needs to claim a released row's guard again. `None`
    /// for a non-settling plan, which holds no guard and claims none.
    reclaim: Option<GuardAdmission<'a>>,
    /// Where this plan counts how its steps ended; `None` for a non-settling
    /// plan, whose steps can prove nothing it keeps.
    exits: Option<&'a ChainStepTally>,
}

/// The inputs the plan's admission claimed each guard with, and keyed each
/// candidate on.
pub(super) struct GuardAdmission<'a> {
    pub(super) registry: &'a FieldVerdictRegistry,
    /// The learned lane every candidate's key names.
    pub(super) lane: StateKey,
    /// The provider kind every candidate's key names.
    pub(super) provider_kind: &'static str,
    pub(super) base_url: Cow<'a, str>,
    /// The learning permission the plan was admitted under; a reclaimed guard
    /// settles under the same one.
    pub(super) admission: crate::learned_capability::LearningAdmission,
    /// The tally the plan's step exits are counted on.
    pub(super) exits: &'a ChainStepTally,
}

/// One admitted row, plus the guard whose settlement this row owes and the
/// identity that guard was claimed for.
pub(super) struct FieldRepairCandidate<'a> {
    row: FieldRepairRow,
    /// `Some` exactly when `guard` was claimed at admission, and kept after
    /// the guard is released so a later step can claim it again.
    key: Option<FieldVerdictKey>,
    /// `Some` only for a row this request's SETTLING walk claimed. `None` is a
    /// row it repairs for the answer its caller returns and can settle
    /// nothing on: every row of a non-settling plan, which holds no
    /// single-flight claim and consults no resident verdict, and a row whose
    /// claim a sibling request held at admission, which the sibling alone
    /// settles. Both settlements are no-ops on it -- the type carries the
    /// capability rather than every settlement site re-checking a mode flag.
    guard: Option<FieldRepairGuard<'a>>,
}

impl<'a> FieldRepairCandidate<'a> {
    /// A row repaired for this request's answer alone: every row of a
    /// non-settling walk, and a row whose claim a sibling request holds.
    pub(super) const fn unsettled(row: FieldRepairRow) -> Self {
        Self {
            row,
            key: None,
            guard: None,
        }
    }

    /// A row first carried after admission, or whose value tests no refusal,
    /// keyed on `key` and claimed only when a step repairs it.
    pub(super) const fn claimable(row: FieldRepairRow, key: FieldVerdictKey) -> Self {
        Self {
            row,
            key: Some(key),
            guard: None,
        }
    }

    /// A row whose guard the admission claimed for `key`.
    pub(super) const fn admitted(
        row: FieldRepairRow,
        key: FieldVerdictKey,
        guard: FieldRepairGuard<'a>,
    ) -> Self {
        Self {
            row,
            key: Some(key),
            guard: Some(guard),
        }
    }
}

/// One applied repair awaiting settlement.
struct RepairStep<'a> {
    row: FieldRepairRow,
    edit: FieldEdit,
    /// What the rejection that drove the repair refused. A refused FIELD may
    /// commit; a refused value commits only through a rewrite or a ceiling.
    kind: RejectionKind,
    /// How confidently that rejection was attributed to the row. The commit
    /// records it, so an inferred attribution persists without acting until an
    /// independent request corroborates it.
    tier: SignalTier,
    /// Whether the applied ceiling lowered routectl's fill rather than a
    /// client value.
    fill_clamped: bool,
    /// Whether the drop took a choice of the client's off the wire.
    loses_choice: bool,
    /// The request's repair record for this step; `None` until the walk
    /// records it.
    handle: Option<FieldRepairHandle>,
    /// The status of the rejection this step answered.
    reject_status: u16,
    /// Whether the refusal this step answered may be learned. False for a
    /// ranked rewrite whose refusal may have depended on the thinking shape
    /// beside the effort; true for every other row.
    mintable: bool,
    guard: Option<FieldRepairGuard<'a>>,
}

/// A committed step: the repair record it settles and the verdict row it
/// persisted, if any.
pub(in crate::router) struct SettledStep {
    pub(in crate::router) handle: Option<FieldRepairHandle>,
    pub(in crate::router) learned: Option<CapabilityLearnEvent>,
}

/// The edit a repair makes, the attribution of the rejection behind it, and
/// whether its success may be learned at all.
#[derive(Clone, Copy)]
struct Repair {
    edit: FieldEdit,
    kind: RejectionKind,
    tier: SignalTier,
    mintable: bool,
}

/// Whether a refusal that repeats `echoed_limit` as the token limit it was
/// sent answers some other body than `sent`. False for a refusal repeating
/// none.
fn answers_another_body(echoed_limit: Option<EchoedLimit>, sent: &ChatRequest) -> bool {
    echoed_limit.is_some_and(|echoed| match echoed {
        EchoedLimit::Sent(limit) => super::wire_max_tokens(sent) != Some(limit),
        EchoedLimit::Unusable => true,
    })
}

/// Whether a refusal naming the temperatures it accepts answers some other
/// body than `sent`, whose temperature it does not refuse.
fn refuses_another_temperature(refusal: Option<TemperatureRefusal>, sent: &ChatRequest) -> bool {
    refusal.is_some_and(|refusal| refusal.nearest(sent.temperature).is_none())
}

impl<'a> FieldRepairPlan<'a> {
    /// A plan over `candidates`, none of them repaired yet.
    pub(super) const fn admitted(
        candidates: Vec<FieldRepairCandidate<'a>>,
        wire: Option<IngressDialect>,
        reclaim: Option<GuardAdmission<'a>>,
    ) -> Self {
        Self {
            candidates,
            pending: Vec::new(),
            members: Vec::new(),
            history: Vec::new(),
            applied: false,
            local: false,
            asked_one_call: false,
            wire,
            exits: match &reclaim {
                Some(admission) => Some(admission.exits),
                None => None,
            },
            reclaim,
        }
    }

    /// Whether any repair is awaiting settlement.
    #[cfg(test)]
    pub(in crate::router) const fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Whether a settling plan holds a pending step on the effort field.
    pub(in crate::router) fn has_pending_effort(&self) -> bool {
        self.reclaim.is_some()
            && self
                .pending
                .iter()
                .any(|step| super::effort::is_ranked(&step.row))
    }

    /// Whether a settling plan holds a pending step on the thinking type.
    pub(in crate::router) fn has_pending_thinking_type(&self) -> bool {
        self.reclaim.is_some()
            && self
                .pending
                .iter()
                .any(|step| super::effort::is_thinking_type(&step.row))
    }

    /// Whether this plan applied any repair, settled or not.
    pub(in crate::router) const fn has_applied(&self) -> bool {
        self.applied
    }

    /// The path of the temperature row when a repair moved the temperature into
    /// a range on this target: what the upstream then accepts is not the value
    /// the client sent.
    pub(in crate::router) fn moved_temperature_path(&self) -> Option<&'static str> {
        self.candidates
            .iter()
            .map(|candidate| candidate.row)
            .find(|row| {
                self.past_values(&FieldIdentity::of_row(row))
                    .any(|past| matches!(past, PastValue::RefusedTemperature(_)))
            })
            .map(|row| row.path)
    }

    /// Let go of the claim on the row of `surface`, which the attempt no longer
    /// carries: a success then settles nothing on it.
    pub(in crate::router) fn release_untested(&mut self, surface: FieldSurface) {
        for candidate in &mut self.candidates {
            if candidate.row.surface == surface {
                drop(candidate.guard.take());
            }
        }
    }

    /// This plan, on a target whose base URL is local when `local`.
    pub(super) const fn on_local_target(mut self, local: bool) -> Self {
        self.local = local;
        self
    }

    /// This plan, for a client that `asked` for one tool call per reply in its
    /// own top-level field.
    pub(in crate::router) const fn for_client(mut self, asked: bool) -> Self {
        self.asked_one_call = asked;
        self
    }

    /// Whether this plan repaired a field on a local target.
    pub(in crate::router) const fn repaired_local_target(&self) -> bool {
        self.applied && self.local
    }

    /// Whether `rejection` of a repaired retry proves every pending step: its
    /// NATIVE class can name a field, it names one self-identifyingly, and
    /// that field is none a pending step repaired. The upstream then read
    /// past each pending field to refuse another, so each was accepted. A
    /// refusal of a limit other than the one `sent` carries, or naming
    /// temperatures that do not exclude the one it carries, proves nothing.
    ///
    /// The field is compared by identity, so a refused rewrite value
    /// (`thinking.type.<token>`) reads as the field it rewrote. The caller
    /// still owes the check that the body that went out carried the named
    /// path.
    pub(in crate::router) fn moved_on_by(
        &self,
        native_class: &FailureClass,
        rejection: &Error,
        sent: &ChatRequest,
        provider_kind: &str,
        egress: Option<EgressKind>,
    ) -> bool {
        let nothing_pending = self.pending.is_empty() && self.members.is_empty();
        if nothing_pending || !super::class_can_name_a_field(native_class, provider_kind) {
            return false;
        }
        let Some(status) = super::super::class_observe::upstream_facts(rejection).status else {
            return false;
        };
        localized_field(provider_kind, egress, status, rejection.parsed_body()).is_some_and(
            |field| {
                field.tier == SignalTier::SelfIdentifying
                    && !answers_another_body(field.echoed_limit, sent)
                    && !refuses_another_temperature(field.temperature, sent)
                    && self
                        .pending
                        .iter()
                        .all(|step| FieldIdentity::of_row(&step.row) != field.identity)
                    && self
                        .members
                        .iter()
                        .map(member::MemberStep::identity)
                        .all(|member| member != field.identity && member != field.member)
            },
        )
    }

    /// The closed-table path the latest repair acted on, or `None` when this
    /// plan has not repaired anything. A code-authored literal, never
    /// upstream text, so it is safe in an operator-facing field.
    #[cfg(test)]
    pub(in crate::router) fn repaired_path(&self) -> Option<&'static str> {
        self.pending.last().map(|step| step.row.path)
    }

    /// The latest repair's path, WARN action token and ranked pick, for its
    /// record.
    pub(super) fn latest_record(&self) -> Option<RepairRecord> {
        self.pending.last().map(|step| RepairRecord {
            field_path: step.row.path,
            action: step.repair_action(),
            pick: step.ranked_pick(),
        })
    }

    /// Bind the latest repair to the request record `handle` names.
    pub(super) fn stamp_latest(&mut self, handle: FieldRepairHandle) {
        if let Some(step) = self.pending.last_mut() {
            step.handle = Some(handle);
        }
    }

    /// Every admitted candidate's path, in table order.
    #[cfg(test)]
    pub(in crate::router) fn candidate_paths(&self) -> Vec<&'static str> {
        self.candidates
            .iter()
            .map(|candidate| candidate.row.path)
            .collect()
    }

    /// The path of every candidate holding this request's single-flight
    /// claim, in table order: the rows this plan may settle.
    #[cfg(test)]
    pub(in crate::router) fn claimed_paths(&self) -> Vec<&'static str> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.guard.is_some())
            .map(|candidate| candidate.row.path)
            .collect()
    }

    /// Every pending step's path, oldest first.
    #[cfg(test)]
    pub(in crate::router) fn pending_paths(&self) -> Vec<&'static str> {
        self.pending.iter().map(|step| step.row.path).collect()
    }

    /// Whether each pending step may be learned, oldest first.
    #[cfg(test)]
    pub(in crate::router) fn pending_mintable(&self) -> Vec<bool> {
        self.pending.iter().map(|step| step.mintable).collect()
    }

    /// Repair for a rejection already resolved to its closed-table row: the
    /// admitted candidate whose SURFACE that row names. `thinking` is the
    /// thinking shape the refused attempt's egress body sent, which decides
    /// with `rejection` whether a ranked repair may be learned.
    ///
    /// A field an earlier step repaired is repaired again only with a value
    /// this target was not sent yet, and a removed one never is. A refusal
    /// that echoes another limit than the request sent answers some other
    /// body, so it repairs nothing. A row the admission did not carry (its
    /// value was written after admission) is admitted here.
    ///
    /// `Some(status)` -- repaired: the named row's field is changed, the
    /// estimate describes the new payload, one repair was charged, a step was
    /// added, and the caller must re-dispatch and later settle this plan.
    /// `None` -- nothing happened: no mutation, no charge, no guard released,
    /// and the caller must NOT mark the attempt repaired.
    pub(in crate::router) fn apply_named(
        &mut self,
        named: NamedRejection,
        thinking: ThinkingShape,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        rejection: &Error,
    ) -> Option<u16> {
        // WHICH row: the one the upstream named. Refusing here is
        // pre-mutation, so an unnamed rejection leaves the request and every
        // guard exactly as the caller handed them over.
        let idx = self.candidate_for(named.row)?;
        let row = self.candidates[idx].row;
        let edit = self.next_edit(&named, attempt_req)?;
        let repair = Repair {
            edit,
            kind: named.kind,
            tier: named.tier,
            mintable: !super::effort::is_ranked(&row)
                || super::effort::ranked_refusal_mints(
                    &row,
                    thinking,
                    self.stated_level(rejection),
                ),
        };
        self.apply_candidate(idx, repair, attempt_req, meta, budget, rejection)
    }

    /// The edit `named` asks of `req`: the one its row's transform makes, when
    /// the refusal is of the limit `req` sends and the edit sends this target
    /// something new. An output limit is not lowered onto a thinking budget
    /// this target already refused as too low: no pair would satisfy both.
    fn next_edit(&self, named: &NamedRejection, req: &ChatRequest) -> Option<FieldEdit> {
        if answers_another_body(named.echoed_limit, req) {
            return None;
        }
        let edit = match named.value {
            Some(RejectionValue::Temperature(refusal)) => refusal
                .nearest(req.temperature)
                .map(FieldEdit::MoveTemperature),
            _ => FieldEdit::for_rejection(named.row.transform, named, self.sent_levels(named.row)),
        };
        edit.filter(|edit| self.is_unsent(named.row, *edit))
            .filter(|edit| !self.crosses_a_raised_budget(*edit, req))
    }

    /// Whether `edit` lowers the output limit of `req` to or below a thinking
    /// budget an earlier repair on this target raised. A client's own
    /// budget is the upstream's to judge, and one a rewrite composed follows the
    /// limit ([`FieldSurface::clamp_to`](super::FieldSurface::clamp_to)).
    fn crosses_a_raised_budget(&self, edit: FieldEdit, req: &ChatRequest) -> bool {
        let FieldEdit::Ceiling(limit) = edit else {
            return false;
        };
        let was_raised = super::RAISED_FIELDS.iter().any(|row| {
            self.past_values(&FieldIdentity::of_row(row))
                .next()
                .is_some()
        });
        was_raised && super::sent_thinking_budget(req).is_some_and(|budget| budget >= limit)
    }

    /// Whether `named` names a value `req` can send this target in place of
    /// the refused one. False for a refused field, whose repair only removes
    /// it.
    pub(in crate::router) fn names_a_new_value(
        &self,
        named: &NamedRejection,
        req: &ChatRequest,
    ) -> bool {
        self.next_edit(named, req)
            .filter(|edit| !matches!(edit, FieldEdit::Drop | FieldEdit::LeaveOut))
            .is_some_and(|edit| edit.apply_to(named.row.surface, &mut req.clone()))
    }

    /// Record `value`, sent for `row`'s field, refused, and replaced by undoing
    /// the edit that wrote it rather than by a repair.
    pub(in crate::router) fn note_undone(&mut self, row: &FieldRepairRow, value: VerdictValue) {
        self.history
            .push((FieldIdentity::of_row(row), PastValue::Refused(value)));
    }

    /// The effort level `rejection` states the model does not support. `None`
    /// for a non-settling plan, which can learn nothing from it.
    fn stated_level(&self, rejection: &Error) -> Option<EffortRank> {
        let provider_kind = self.reclaim.as_ref()?.provider_kind;
        let status = super::super::class_observe::upstream_facts(rejection).status?;
        level_the_model_refuses(provider_kind, status, rejection.parsed_body())
    }

    /// The candidate whose SURFACE `row` names. A ranked row with none, or one on
    /// a field an earlier step rewrote, is admitted now, claimed only when a step
    /// repairs it; a settling plan that cannot key it admits nothing, so no step
    /// settles without a key. A row that is only raised holds no verdict, so it
    /// is admitted without one.
    fn candidate_for(&mut self, row: &FieldRepairRow) -> Option<usize> {
        if let Some(idx) = self
            .candidates
            .iter()
            .position(|candidate| candidate.row.surface == row.surface)
        {
            return Some(idx);
        }
        if row.transform == FieldTransform::Raise {
            self.candidates.push(FieldRepairCandidate::unsettled(*row));
            return Some(self.candidates.len() - 1);
        }
        let written_since_admission = super::effort::is_ranked(row)
            || self
                .past_values(&FieldIdentity::of_row(row))
                .next()
                .is_some();
        if !written_since_admission {
            return None;
        }
        let candidate = match self.reclaim.as_ref() {
            Some(admission) => FieldRepairCandidate::claimable(
                *row,
                FieldVerdictKey::new(&admission.lane, row.path, admission.provider_kind)?,
            ),
            None => FieldRepairCandidate::unsettled(*row),
        };
        self.candidates.push(candidate);
        Some(self.candidates.len() - 1)
    }

    /// What the earlier repairs of the field `identity` found, oldest first.
    fn past_values(&self, identity: &FieldIdentity) -> impl Iterator<Item = PastValue> {
        self.history
            .iter()
            .filter(move |(field, _)| field == identity)
            .map(|(_, past)| *past)
    }

    /// The rank bitmask of the effort levels this target refused on `row`'s
    /// field; `0` for any other field.
    fn sent_levels(&self, row: &FieldRepairRow) -> u8 {
        self.past_values(&FieldIdentity::of_row(row))
            .filter_map(|past| match past {
                PastValue::Refused(VerdictValue::Shape(level)) => EffortRank::of_token(level),
                PastValue::Refused(VerdictValue::Ceiling(_))
                | PastValue::RefusedTemperature(_)
                | PastValue::Removed => None,
            })
            .fold(0, |mask, level| mask | level.bit())
    }

    /// Whether `edit` would send this target something new for `row`'s field:
    /// the first repair of the field, or a value no earlier repair found
    /// refused. A temperature moved into a range may still be removed; a
    /// removed field stays removed.
    fn is_unsent(&self, row: &FieldRepairRow, edit: FieldEdit) -> bool {
        self.past_values(&FieldIdentity::of_row(row))
            .all(|past| match past {
                PastValue::Refused(refused) => {
                    edit.sent_value().is_some_and(|next| next != refused)
                }
                PastValue::RefusedTemperature(refused) => match edit {
                    FieldEdit::MoveTemperature(next) => next.value() != refused,
                    _ => edit == FieldEdit::Drop,
                },
                PastValue::Removed => false,
            })
    }

    /// The EFFECT half of [`Self::apply_named`], for the candidate at `idx`: the
    /// presence re-check, the allowance check and the guard claim, then the
    /// edit, then the step's installation.
    ///
    /// Split from the rejection-to-candidate SELECTION above so the fail-closed
    /// branch below is reachable in a release test build: the divergent surface
    /// that manufactures the presence/drop disagreement reports itself present
    /// unconditionally, so giving it a closed-table row would make every request
    /// in a test build carry it. This is the entry point that test drives.
    fn apply_candidate(
        &mut self,
        idx: usize,
        repair: Repair,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        rejection: &Error,
    ) -> Option<u16> {
        let row = self.candidates[idx].row;
        let surface = row.surface;
        // Presence is re-read HERE rather than trusted from admission: the
        // request has been through a dispatch since, and a drop that removes
        // nothing must not consume the allowance.
        if !surface.present_in(attempt_req) {
            return None;
        }
        // Availability is CHECKED, not spent: an exhausted allowance must leave
        // the request untouched, so this precedes the mutation, while the charge
        // in `install_step` follows it.
        if !budget.check_or_mark_refusal() {
            return None;
        }
        // Claimed before the mutation. A field whose claim a sibling request
        // holds is repaired without one and teaches nothing; where the
        // admission is refused, only a value replacing one this request wrote
        // is repaired, and any other rejection stays terminal.
        let claim = self.claim(idx, repair)?;
        let edit = repair.edit;
        let past = match edit {
            FieldEdit::Drop | FieldEdit::LeaveOut => Some(PastValue::Removed),
            FieldEdit::MoveTemperature(_) => {
                attempt_req.temperature.map(PastValue::RefusedTemperature)
            }
            FieldEdit::Rewrite(_) | FieldEdit::Ceiling(_) | FieldEdit::Raise(_) => {
                row.sent_value(attempt_req).map(PastValue::Refused)
            }
        };
        let fill_clamped =
            matches!(edit, FieldEdit::Ceiling(_)) && surface.clamp_writes_fill(attempt_req);
        let loses_choice =
            edit == FieldEdit::Drop && surface.drop_loses_choice(attempt_req, self.asked_one_call);
        if !edit.apply_to(surface, attempt_req) {
            // FAIL CLOSED. A rewrite or a ceiling may refuse by design; a drop
            // cannot (`present_in` held above), so one here is a divergence the
            // release path refuses without relying on the debug assertion. A
            // claimed guard releases as it drops. The LAST correct `None`.
            debug_assert!(
                !matches!(edit, FieldEdit::Drop | FieldEdit::LeaveOut),
                "a present surface must take a drop; presence and the drop have diverged",
            );
            return None;
        }
        let mutated = MutatedCandidate {
            idx,
            repair,
            claim,
            past,
            fill_clamped,
            loses_choice,
        };
        Some(self.install_step(mutated, attempt_req, meta, budget, rejection))
    }

    /// Phase two once the pending steps are proven -- the repaired retry
    /// succeeded, or was refused for a different field: settle every pending
    /// step, oldest first, each with its own tier, written value and
    /// rejection status, and return one entry per step.
    ///
    /// Each step's commit speaks for its own row alone: the rejection named
    /// that row, and the retry that succeeded is evidence about it. The value
    /// is the one the field's LAST pending step wrote, the one the proof saw
    /// accepted. A step
    /// whose repair teaches nothing (a refused value repaired by a drop)
    /// releases its guard and persists nothing, and a non-settling plan holds
    /// no guard, so neither yields a verdict row.
    ///
    /// The pending list is empty afterwards; what each repair found stays on
    /// record for the rest of the target.
    pub(in crate::router) fn commit_pending(
        &mut self,
        request_features: &[String],
        now: Instant,
    ) -> Vec<SettledStep> {
        if let Some(exits) = self.exits {
            exits.add_committed(self.pending.len() + self.members.len());
        }
        let values: Vec<Option<VerdictValue>> = self
            .pending
            .iter()
            .map(|step| self.proven_value(step))
            .collect();
        let rows = self
            .pending
            .drain(..)
            .zip(values)
            .map(|(step, value)| step.commit(value, request_features, now));
        let members = self
            .members
            .drain(..)
            .map(|step| step.commit(request_features, now));
        rows.chain(members).collect()
    }

    /// The value `step` commits once proven: the one the LATEST pending step on
    /// its field wrote, whatever the steps between wrote. `None` when that
    /// latest step wrote no value a verdict may hold (a drop or a raise), or
    /// `step`'s row cannot learn it.
    fn proven_value(&self, step: &RepairStep<'_>) -> Option<VerdictValue> {
        let identity = FieldIdentity::of_row(&step.row);
        self.pending
            .iter()
            .rev()
            .find(|later| FieldIdentity::of_row(&later.row) == identity)
            .and_then(RepairStep::written_value)
            .filter(|value| step.row.can_learn(*value))
    }

    /// Phase two after the UNREPAIRED attempt succeeded: every carried field is
    /// accepted, so drop any resident verdict for each admitted row and return
    /// the cleared rows so the ledger records the clears and a warm rebuild
    /// cannot resurrect them.
    ///
    /// One event per row that actually had a resident entry removed; empty for
    /// an attempt whose rows had none, and for every non-settling plan. A
    /// non-settling walk must NOT clear: the removal would be invisible to the
    /// ledger, so the next warm rebuild would resurrect a verdict this process
    /// had already dropped.
    ///
    /// Also names every key whose guard ran its removal, event or not, so the
    /// same settlement does not remove one of them again.
    pub(in crate::router) fn settle_success(mut self) -> SuccessClears {
        let mut clears = SuccessClears::default();
        for candidate in &mut self.candidates {
            let Some(guard) = candidate.guard.take() else {
                continue;
            };
            clears.events.extend(guard.clear());
            clears.keys.extend(candidate.key.clone());
        }
        clears
    }
}

/// What an unrepaired success cleared: the ledger rows of the verdicts it
/// removed, and every key its guards ran a removal on.
#[derive(Default)]
pub(in crate::router) struct SuccessClears {
    pub(in crate::router) events: Vec<CapabilityClearedEvent>,
    pub(in crate::router) keys: Vec<FieldVerdictKey>,
}

/// Every step still pending when the plan goes is dropped unproven: the same
/// field refused again with no new value to send, an unrelated error, a
/// fallback to another target, or the end of the request.
/// [`FieldRepairPlan::commit_pending`] drains the
/// steps it proves first, so none is counted twice.
impl Drop for FieldRepairPlan<'_> {
    fn drop(&mut self) {
        if let Some(exits) = self.exits {
            exits.add_dropped(self.pending.len() + self.members.len());
        }
    }
}

#[path = "field_repair_step_edit.rs"]
mod edit;
pub(super) use edit::FieldEdit;

#[path = "field_repair_step_apply.rs"]
mod apply;
use apply::MutatedCandidate;

#[path = "field_repair_step_member.rs"]
mod member;
pub(in crate::router) use member::{
    INFERENCE_GEO_KEY, MemberOwner, carried_member_paths, carries_member,
    carries_unmodeled_members, is_carried_member_path, is_chosen_region, member_drop_loses_choice,
    states_client_choice, without_carried_member,
};

#[cfg(test)]
#[path = "field_repair_step_tests.rs"]
mod tests;
