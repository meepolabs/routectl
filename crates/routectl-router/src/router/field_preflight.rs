//! Canonical pre-flight planner shared by the complete, stream, and
//! count_tokens dispatch walks.
//!
//! One function computes, per fallback target, a per-target clone of the
//! ORIGINAL canonical request plus an immutable decision record -- before
//! provider translation or local token-count calculation. Every fallback
//! target plans from the original request, never from a sibling target's
//! clone, so a repair applied for one target can never leak onto another.
//!
//! # Why this is a rewrite, not a mutation
//!
//! [`Router::plan_field_preflight`] takes the original request by shared
//! reference and returns an owned clone: the compiler makes mutating the
//! caller's request impossible, rather than merely making a clone-then-check
//! test pass by inspection. Every transform runs against a SCRATCH clone and
//! is adopted only once it reports success, so a transform that removes
//! nothing -- or removes something unexpected -- returns a request
//! byte-equivalent to the original rather than a half-mutated one.
//!
//! # Relationship to the reactive repair
//!
//! [`super::field_repair`] admits and settles the REACTIVE, post-rejection
//! L0 repair: it fires only after an upstream names a field, and it never
//! settles an identity a verdict already ACTS on (see
//! [`Router::plan_field_carry`](super::field_repair)). This module acts on
//! that verdict from the other side: when it is ACTING and pre-flight
//! ELIGIBLE (see
//! [`crate::field_verdict::FieldVerdictRegistry::preflight_authorization`]), the
//! same closed-table transform is applied BEFORE dispatch, so the upstream
//! never sees the rejected field at all. The two paths never compete for
//! the same budget or the same guard: pre-flight spends no repair-budget
//! draw and claims no single-flight slot, because it acts on a verdict that
//! is already resident and settled, not one this attempt is establishing.
//! The row this plan restored as its canary is withheld from the reactive arm
//! ([`FieldPreflightPlan::handled_rows`]). A row it rewrote, or stood down for
//! while the verdict acts, the reactive arm admits without a guard: a success
//! of the request clears nothing, and a refusal naming another value than the
//! verdict's repairs the attempt and replaces that value.
//!
//! Every refusal the reactive admission applies for ATTRIBUTION reasons is
//! mirrored here, and for the same reason rather than by analogy: a target
//! whose rejection this stage could not have attributed is a target whose
//! resident verdict this stage must not act on either. That covers the
//! operator `force_supported` mask, the local-hop suppression, a provider kind
//! outside the admitted set (`anthropic-api`, `bedrock`, `openai-compat`,
//! `openai-responses`; an `openai-compat` lane carries every row but those of
//! the effort levels, an `openai-responses` lane the effort rows and the output
//! limit; an effort of "none" has a row on both), and any lane with no
//! classifiable egress base URL. A Bedrock Mantle sub-lane classifies through
//! its region-derived endpoint and reads its own lane view, which carries only
//! rows grounded on that sub-lane and, on the OpenAI formats, the row of "none".
//!
//! # What the chain order takes from this module
//!
//! A target whose field refusals this planner will all repair keeps its place
//! in the chain ([`super::feature_filter`]). That question is asked through
//! [`Router::preview_field_preflight`], which shares the lane read, the row walk
//! and every gate with the planner and has none of its side effects, so the
//! order and the request sent rest on one rule. A surface with no request in
//! hand asks [`super::field_answer`], which shares the parts of those gates that
//! need none.
//!
//! # Fail-open discipline
//!
//! An unknown transform, a stale canary incarnation, a request that does not
//! carry the grounded field, or any ambiguity in between resolves to a fresh
//! clone of the UNCHANGED original request plus a bounded, closed-set
//! diagnostic -- the same closed-set-token discipline [`super::field_repair`]
//! uses for its own WARN, so a fail-open decision can never carry upstream
//! bytes.
//!
//! # Every present row, each gated on its own terms
//!
//! The planner scans EVERY closed-table row the request carries, not the
//! first one: a request can carry rows of two transform classes at once, and
//! each class clears its own gates. One decision record is produced per
//! CONSIDERED row, so a request whose envelope row acted and whose
//! prefix-impacting row was blocked reports both facts rather than only the
//! last. Table order is the enumeration order and nothing more -- each
//! decision is computed from that row's own class, verdict, and gates, so
//! reordering the table reorders the records without changing any of them.
//!
//! # The content gate
//!
//! An ENVELOPE-class row acts on one acknowledged confirmation. A
//! PREFIX-IMPACTING row additionally needs the confirmation quorum
//! ([`crate::config::PREFIX_QUORUM`]) and admission
//! ([`PREFIX_IMPACT_ADMITTED`]), which no target has -- so a prefix-impacting
//! rewrite stays dormant however well confirmed the verdict is. The quorum,
//! the cadence and the admission are code constants: a knob an operator (or an
//! agent) can turn mid-session with no diff is an unlogged exemption, not a
//! config option.
//!
//! # The canary, and why it is one row's business
//!
//! The re-verification canary belongs to ONE identity, so it restores the
//! row under test and leaves every other row's decision alone. A request
//! carrying two rows can therefore dispatch one restored and one rewritten,
//! which is the correct shape: the cadence measures a verdict, not a request.
//! At most one canary is claimed per planning call, because the arm settles
//! exactly one.

use std::time::Instant;

use routectl_core::capability::SignalTier;
use routectl_core::wire_check::{EditKind, EditSite, IngressDialect};
use routectl_core::{ChatRequest, sanitize_for_log};

use crate::field_canary::{CanaryClaimGuard, CanaryOutcome, ModifiedRequestGuard};
use crate::field_verdict::{FieldVerdictKey, PreflightAuthorization};
use crate::field_verdict_value::VerdictValue;

use super::class_observe::DispatchSurface;
use super::config_value::{self, ConfigSetting};
use super::edit_declare::{declare_field_edit, fidelity_dialect};
use super::field_repair::{
    AttributableLane, ClassRefusal, FIELD_ACTION_DROP_REPAIR, FIELD_ACTION_LOSSY_DROP_REPAIR,
    FieldRepairRow, FieldRepairTable, FieldSurface, FieldTransform, LEFT_OUT, TransformClass,
    field_repair_admits_kind, is_config_alone, is_ranked, learned_ceiling_is_usable, present_rows,
    ranked_pick,
};
use super::rejection_parser::{NamedRejection, RejectionKind, RejectionValue};
use super::repair_budget::RepairBudget;
use super::{
    CapabilityClearedEvent, CapabilityLearnEvent, DispatchTarget, FieldPreflight,
    FieldPreflightAuthorizationRecord, Router,
};

/// Reason token: no closed-table field is present in the request at all, so
/// there is nothing for a pre-flight rewrite to act on.
pub(super) const FIELD_PREFLIGHT_NO_GROUNDED_FIELD: &str = "no_grounded_field";

/// Reason token: durable capability-event persistence cannot be guaranteed right
/// now, so learned pre-flight is suspended.
///
/// Every escape hatch a pre-flight rewrite depends on is a capability-event
/// WRITE -- the durable clear a disproving canary performs, the operator purge,
/// and the confirmation acknowledgment that made the verdict eligible. While
/// those cannot be guaranteed, a verdict that turns out to be wrong cannot be
/// taken out of service durably: the in-memory suspension lasts only until the
/// process restarts, and the next boot's replay restores it. Reactive
/// forward-and-repair is unaffected and still serves every request.
///
/// Checked BEFORE any verdict is read, alongside the lane gates, because it
/// refuses the whole learned-pre-flight mechanism rather than one verdict's
/// evidence.
pub(super) const FIELD_PREFLIGHT_WRITER_UNHEALTHY: &str = "capability_writer_unhealthy";

/// Reason token: the capability learning kill switch is off, or the target is
/// on a provider kind field repair does not act on. Checked before any verdict
/// is read.
///
/// Does NOT cover the forwarded-credential refusal. That one reports
/// [`FIELD_PREFLIGHT_UNATTRIBUTABLE_TARGET`], because it is decided inside the
/// shared attributability decision rather than by a lane check here -- keeping
/// the two apart is what stops a second copy of the refusal from drifting from
/// the first.
pub(super) const FIELD_PREFLIGHT_UNSUPPORTED_LANE: &str = "unsupported_lane";

/// Reason token: this stage could not attribute a rejection from the target to
/// a routectl-owned seat. Reported per carried row when the one shared
/// decision (`field_repair::attributable_field_lane`) refuses the entry:
///
/// - the target authenticates with a FORWARDED client credential, so one
///   client's rejection must not mint a verdict steering every other client;
/// - the entry is gone, or on a kind field repair does not act on;
/// - the entry has no classifiable egress base URL;
/// - the URL it carries names a local hop.
///
/// Reported ONCE for the whole target, before any row is read, when the
/// entry is attributable but no longer matches the target's kind or egress:
/// a reload re-kinded it, or repointed it between a Mantle sub-lane and its
/// direct sibling in either direction, under a target expanded from the old
/// one.
///
/// A Mantle entry whose region names no endpoint is refused by the shared
/// decision and read through its target's own Mantle view: it reports this
/// for each carried row that view admits, and
/// [`FIELD_PREFLIGHT_NO_GROUNDED_FIELD`] when the request carries none.
/// Config validation rejects such a region at load, so a running router
/// never holds one.
pub(super) const FIELD_PREFLIGHT_UNATTRIBUTABLE_TARGET: &str = "unattributable_target";

/// Reason token: an operator `force_supported` override masks this field's
/// capability cell for this target, so the operator has said to send the
/// field regardless of what was learned.
pub(super) const FIELD_PREFLIGHT_MASKED_BY_OVERRIDE: &str = "masked_by_override";

/// Reason token: no identity could be minted for the grounded field on this
/// target (malformed path, or a lane whose normalization would rewrite the
/// minted key).
pub(super) const FIELD_PREFLIGHT_NO_IDENTITY: &str = "no_identity";

/// Reason token: a verdict exists but is not both ACTING and pre-flight
/// eligible -- covers absent, lapsed, an acting verdict with zero
/// acknowledged confirmations for its current incarnation, and a verdict
/// whose state moved under the eligibility read, since none of those give a
/// pre-flight rewrite grounds to act.
pub(super) const FIELD_PREFLIGHT_NOT_ELIGIBLE: &str = "not_eligible";

/// Reason token: the verdict is acting and acknowledged, but its
/// acknowledged confirmation count is below the quorum this transform
/// class requires. The prefix-impacting class needs two confirmed
/// reject-unrepaired -> accept-repaired cycles; one is not enough.
pub(super) const FIELD_PREFLIGHT_BELOW_QUORUM: &str = "below_quorum";

/// Reason token: a prefix-impacting transform whose quorum is satisfied but
/// which [`PREFIX_IMPACT_ADMITTED`] refuses. A content rewrite stays dormant
/// however well confirmed the verdict.
pub(super) const FIELD_PREFLIGHT_NO_TARGET_OPT_IN: &str = "no_target_opt_in";

/// Whether prefix-impacting pre-flight may act on any target. Never: a content
/// rewrite costs a full cache-prefix recompute per request, and no config key
/// admits one. Both the planner and the status surface read this one value
/// (through `Router::prefix_impact_admitted`).
pub(super) const PREFIX_IMPACT_ADMITTED: bool = false;

/// Reason token: the transform was authorized but removed nothing, or
/// removed something the presence check did not predict. Fails open to a
/// byte-equivalent original.
pub(super) const FIELD_PREFLIGHT_AMBIGUOUS_MUTATION: &str = "ambiguous_mutation";

/// Reason token: the verdict is authorized, but its row writes a value rather
/// than dropping the field, and the verdict carries no stored value to write.
/// Neither applied nor canaried.
pub(super) const FIELD_PREFLIGHT_NO_STORED_VALUE: &str = "no_stored_value";

/// Reason token: the verdict is authorized and carries a stored value, but the
/// request already sends exactly that value, so there is nothing to rewrite.
pub(super) const FIELD_PREFLIGHT_VALUE_ALREADY_SENT: &str = "value_already_sent";

/// Reason token: the verdict is authorized and stores a token ceiling, but the
/// request's limit is already at or below it, or the stored ceiling is below
/// the lowest one pre-flight applies. A stored ceiling only ever lowers a limit, so
/// there is nothing to clamp.
pub(super) const FIELD_PREFLIGHT_WITHIN_CEILING: &str = "within_ceiling";

/// Reason token: this request is the re-verification canary. The verdict was
/// eligible and the cadence came due, so the tested field was RESTORED rather
/// than dropped -- the planner deliberately did not act, and the outcome the
/// upstream returns re-verifies or disproves the verdict.
pub(super) const FIELD_PREFLIGHT_CANARY_RESTORED: &str = "canary_restored";

/// Action token: the pre-flight planner dropped the mapped envelope field
/// from the per-target request before first dispatch.
pub(super) const FIELD_PREFLIGHT_ACTION_DROP: &str = "field_preflight_drop";

/// Action token: the pre-flight planner dropped the mapped envelope field, and
/// with it a choice of the client's the body states nowhere else.
pub(super) const FIELD_PREFLIGHT_ACTION_LOSSY_DROP: &str = "field_preflight_lossy_drop";

/// Action token: the pre-flight planner rewrote the mapped envelope field to
/// the verdict's stored value before first dispatch.
pub(super) const FIELD_PREFLIGHT_ACTION_REWRITE: &str = "field_preflight_rewrite";

/// Action token: the pre-flight planner lowered the mapped token limit to the
/// verdict's stored ceiling before first dispatch.
pub(super) const FIELD_PREFLIGHT_ACTION_CEILING: &str = "field_preflight_ceiling";

/// The edit an authorized verdict makes to its row's surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreflightEdit {
    Drop,
    /// Rewrite to this member of the row's closed accepted set.
    Rewrite(&'static str),
    /// Lower the token limit to this stored ceiling.
    Ceiling(u32),
}

impl PreflightEdit {
    const fn declared_kind(self) -> EditKind {
        match self {
            Self::Drop => EditKind::Remove,
            Self::Rewrite(_) | Self::Ceiling(_) => EditKind::Rewrite,
        }
    }

    const fn action_token(self) -> &'static str {
        match self {
            Self::Drop => FIELD_PREFLIGHT_ACTION_DROP,
            Self::Rewrite(_) => FIELD_PREFLIGHT_ACTION_REWRITE,
            Self::Ceiling(_) => FIELD_PREFLIGHT_ACTION_CEILING,
        }
    }
}

/// What one planning call leaves the dispatch arm holding, beyond the
/// per-target request and its records.
///
/// A struct rather than an enum, because the two things it carries are not
/// alternatives: a request can both rewrite rows AND be one identity's canary,
/// and it holds one accounting entry PER acting row. The earlier enum shape
/// forced those into a single slot, so a second acting row's accounting had
/// nowhere to live and was dropped on the spot -- which left the identity
/// reporting zero requests in flight while one was.
///
/// At most ONE canary, however many rows are present, because the arm settles
/// exactly one; every acting row's accounting guard is kept.
#[derive(Debug, Default)]
pub(super) struct FieldPreflightPlan<'a> {
    /// The re-verification CANARY this request is, if any: the field was
    /// restored and the upstream's answer re-verifies or disproves that
    /// identity's verdict. The arm owes this exactly one settlement, and RAII
    /// releases the claim on every path that reaches none.
    canary: Option<Box<CanaryPlan<'a>>>,
    /// One entry per row whose field was DROPPED before dispatch. Each holds
    /// that identity's wrong-repair accounting; none needs a settlement,
    /// because an outcome says nothing about a repair the verdict already
    /// justified -- only the canary's outcome does.
    ///
    /// The guards are never READ, and that is the point: holding them for the
    /// chain iteration IS their contract, and their `Drop` is what clears the
    /// in-flight half of each count on every exit path. Dropping one at the
    /// planning site instead would leave that row's identity reporting zero in
    /// flight while the request it modified was still outstanding. No
    /// `expect(dead_code)` is needed (unlike the guard's previous single-slot
    /// shape): the vector is written through, which is use enough for the lint.
    accounting: Vec<ModifiedRequestGuard<'a>>,
    /// The wire dialect the attempt shares with its client, for declaring a
    /// canary's repaired retry; `None` on a translation lane.
    wire: Option<IngressDialect>,
    /// Whether the client's own top-level field asks for one tool call.
    pub(super) asked_one_call: bool,
}

/// A row pre-flight handled before dispatch, by its verdict's identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreflightedRow {
    /// Dropped or rewritten from its acting verdict. A refusal of what went
    /// out may still repair it.
    Changed(FieldVerdictKey),
    /// Restored as this request's canary, which alone repairs and settles it.
    Retested(FieldVerdictKey),
}

/// The canary claim plus the identity and generation its settlement must carry.
///
/// Dropping this plan without naming an outcome settles it as
/// [`CanaryOutcome::Inconclusive`] -- which is what a cancellation, a timeout, a
/// dropped future, or a walk leaving by an unrouted error path IS. Inconclusive
/// rather than a bare release, because the two differ observably: a release
/// records no outcome, so the operator-facing last-outcome field would report
/// the PREVIOUS interval's result and an abandoned re-verification would look
/// like a settled one. Nothing verdict-facing can move from here regardless --
/// `Inconclusive` touches no verdict, no wrong-repair tally, and no alarm.
pub(super) struct CanaryPlan<'a> {
    /// `None` once a settlement has consumed the claim, which is what makes the
    /// `Drop` default fire exactly on the paths that named no outcome.
    claim: Option<CanaryClaimGuard<'a>>,
    key: FieldVerdictKey,
    surface: FieldSurface,
    /// The generation the ELIGIBILITY decision was validated under, carried so
    /// a settlement presents the same token rather than re-reading one a
    /// boundary may have moved in the meantime, with the learning lifetime the
    /// canary was claimed in.
    admission: crate::learned_capability::LearningAdmission,
    /// The tier of the verdict under test, from the same authorization read. A
    /// confirmation re-observes at this tier: the canary's own rejection says
    /// nothing about how the verdict was first attributed, so it must neither
    /// promote an inferred verdict nor demote a self-identifying one.
    tier: SignalTier,
}

impl Drop for CanaryPlan<'_> {
    fn drop(&mut self) {
        if let Some(claim) = self.claim.take() {
            claim.settle(CanaryOutcome::Inconclusive);
        }
    }
}

impl std::fmt::Debug for CanaryPlan<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Hand-written because the claim guard's own Debug would print the
        // whole shared registry. The identity is what a diagnostic wants, and
        // the capability key is already a normalized token rather than
        // upstream text.
        f.debug_struct("CanaryPlan")
            .field("capability_key", &self.key.capability_key())
            .field("generation", &self.admission.generation())
            .finish_non_exhaustive()
    }
}

/// What one row's planning produced: its immutable record, plus whatever that
/// row leaves the arm holding.
///
/// A struct rather than a tuple because the halves are settled independently --
/// every row contributes a record, at most one contributes a canary, and every
/// acting row contributes an accounting guard.
struct RowDecision<'a> {
    record: FieldPreflight,
    /// The canary this row claimed, if it did.
    canary: Option<Box<CanaryPlan<'a>>>,
    /// This row's wrong-repair accounting, if it acted.
    accounting: Option<ModifiedRequestGuard<'a>>,
}

impl<'a> FieldPreflightPlan<'a> {
    /// The canary plan this request holds, if it is one identity's canary.
    /// Taken by value so a settlement consumes the claim -- a plan cannot be
    /// settled twice.
    pub(super) fn into_canary(self) -> Option<Box<CanaryPlan<'a>>> {
        self.canary
    }

    /// Every row this plan handled before dispatch, for the reactive arm's
    /// admission.
    pub(super) fn handled_rows(&self) -> impl Iterator<Item = PreflightedRow> {
        self.accounting
            .iter()
            .map(|guard| PreflightedRow::Changed(guard.key().clone()))
            .chain(
                self.canary
                    .as_ref()
                    .map(|canary| PreflightedRow::Retested(canary.key.clone())),
            )
    }

    /// The closed-table surface a canary restored, so the arm's repaired retry
    /// drops the SAME surface the restoration put back rather than re-deriving
    /// it from the rejection.
    pub(super) fn canary_surface(&self) -> Option<FieldSurface> {
        self.canary.as_ref().map(|plan| plan.surface)
    }

    /// How many acting rows' accounting entries this plan holds. Test-only: the
    /// production contract is that the guards are HELD, which a reader of the
    /// count could mistake for a reason to inspect them.
    #[cfg(test)]
    pub(super) const fn accounting_len(&self) -> usize {
        self.accounting.len()
    }
}

impl CanaryPlan<'_> {
    /// Settle as CONFIRMED: the restored field drew the same structured
    /// rejection and the repaired retry succeeded. Persists the confirmation
    /// and returns the row for the caller to drain to the ledger.
    pub(super) fn settle_confirmed(
        mut self,
        registry: &crate::field_verdict::FieldVerdictRegistry,
        upstream_status: u16,
        request_features: Vec<String>,
        now: Instant,
    ) -> Option<CapabilityLearnEvent> {
        // The claim is HANDED OVER rather than settled here: recording the
        // confirmation and settling it are one registry-owned operation, so the
        // claim's release and the incarnation carry are never separately
        // observable. The learned-registry observation that MINTS the new
        // incarnation necessarily precedes that critical section, so there is a
        // window in which the row is minted and the canary state has not moved
        // yet; a straggler arriving in it is refused on ownership rather than
        // being allowed to write (see
        // `FieldVerdictRegistry::record_canary_confirmation`).
        let claim = self.claim.take()?;
        registry.record_canary_confirmation(
            &self.key,
            claim,
            self.admission,
            self.tier,
            upstream_status,
            request_features,
            now,
        )
    }

    /// Whether `sent` still carries the field this canary restored.
    pub(super) fn is_carried_by(&self, sent: &ChatRequest) -> bool {
        self.surface.present_in(sent)
    }

    /// Settle as INCONCLUSIVE: the answer proves nothing about the verdict, so
    /// it stays resident and the claim is released for a later canary.
    pub(super) fn settle_inconclusive(mut self) {
        if let Some(claim) = self.claim.take() {
            claim.settle(CanaryOutcome::Inconclusive);
        }
    }

    /// Settle as DISPROVED: the restored field was accepted unrepaired.
    ///
    /// The claim is HANDED OVER rather than settled here, for the same reason the
    /// confirmation above hands it over: settling suspends pre-flight and
    /// transfers the affected-request tally into the alarm, the durable clear that
    /// follows names only the identity and not the lifecycle, and the two must not
    /// be separately decidable. A claim the settlement finds SUPERSEDED authorizes
    /// no clear at all -- see
    /// `FieldVerdictRegistry::record_canary_disproof`.
    pub(super) fn settle_disproved(
        mut self,
        registry: &crate::field_verdict::FieldVerdictRegistry,
    ) -> Option<CapabilityClearedEvent> {
        let claim = self.claim.take()?;
        registry.record_canary_disproof(&self.key, claim, self.admission)
    }
}

impl Router {
    /// Plan the per-target request for `target`, starting from
    /// `original_req` -- the canonical request as the client sent it,
    /// upstream of any per-attempt overlay or strip this walk has already
    /// applied for a PRIOR target in the same chain. `client` is the request with
    /// no overlay at all, for telling the client's settings from the config's.
    ///
    /// Returns a fresh clone, one immutable decision record PER CONSIDERED
    /// closed-table row, and the plan whose settlement the caller owes (see
    /// [`FieldPreflightPlan`]). The clone carries a row's pre-flight rewrite
    /// only when a resident verdict is ACTING, pre-flight eligible, past every
    /// gate that row's transform class requires, and that row is not the one
    /// under re-verification this request; every other case leaves that row's
    /// surface exactly as the client sent it.
    ///
    /// Each row's transform is applied to the request the PREVIOUS row's
    /// decision produced, through the same scratch-clone-and-adopt helper, so
    /// two acting rows compose onto one body while a refusal in between leaves
    /// the accumulated body untouched rather than discarding an earlier row's
    /// rewrite.
    ///
    /// `surface` selects whether this request participates in the canary
    /// cadence. Only [`DispatchSurface::Complete`] does, and the exclusion is
    /// upstream of both the countdown tick and the claim rather than a filter on
    /// the settlement: a stream or a token count that advanced the cadence would
    /// consume the interval a completion request is supposed to fill, so the
    /// identity would be re-verified on a surface whose outcome the walk cannot
    /// settle (no assembled response on a stream, no envelope verdict from a
    /// token count).
    ///
    /// At most ONE canary is claimed per call, however many rows are present,
    /// because the dispatch arm settles exactly one. A row reached after a
    /// canary has been claimed still gets its own decision and still advances
    /// its own cadence -- it simply cannot claim a second canary, and a trip it
    /// cannot claim stays DUE for the next request rather than being postponed.
    ///
    /// Deliberately takes NO repair budget: neither a pre-flight rewrite nor a
    /// canary restoration re-dispatches anything, so planning has nothing to
    /// charge. A canary's later repaired retry is charged where it happens, in
    /// [`Router::canary_repaired_retry`].
    pub(super) fn plan_field_preflight<'a>(
        &'a self,
        original_req: &ChatRequest,
        client: &ChatRequest,
        target: &DispatchTarget,
        surface: DispatchSurface,
    ) -> (ChatRequest, Vec<FieldPreflight>, FieldPreflightPlan<'a>) {
        let mut plan = FieldPreflightPlan {
            wire: fidelity_dialect(target, original_req),
            asked_one_call: config_value::asks_one_call(client),
            ..FieldPreflightPlan::default()
        };
        let PreflightLane { lane, table } = match self.preflight_lane(target) {
            Ok(view) => view,
            Err(reason) => {
                return (
                    original_req.clone(),
                    vec![unchanged_record(target, None, None, reason)],
                    plan,
                );
            }
        };
        let members = self.acting_member_verdicts(original_req, target, lane.as_ref());
        if present_rows(table, original_req).next().is_none() && members.is_empty() {
            return (
                original_req.clone(),
                vec![unchanged_record(
                    target,
                    None,
                    None,
                    FIELD_PREFLIGHT_NO_GROUNDED_FIELD,
                )],
                plan,
            );
        }
        // Accumulates the adopted rewrites. Starts as a clone of the ORIGINAL,
        // so a walk where no row acts hands back bytes identical to what the
        // client sent, and a row that refuses leaves whatever earlier rows
        // adopted rather than reverting it.
        let mut planned = original_req.clone();
        let mut records = Vec::new();
        walk_rows(original_req, &mut planned, table, |planned, row, sent| {
            // The canary slot is offered to a row only while it is still free:
            // the arm settles one plan, so a second claim could never be
            // reported. A row denied the slot still ticks its own cadence and
            // stays due, which is what stops a consistently-later row from
            // being starved of re-verification.
            let can_claim_canary = plan.canary.is_none();
            let decided = self.plan_one_row(
                planned,
                (target, lane.as_ref(), client),
                row,
                surface,
                can_claim_canary,
                sent,
            );
            let acted = decided.record.acted;
            plan.absorb(&mut records, decided);
            acted
        });
        for member in members {
            let decided = self.plan_one_member(&mut planned, client, target, member);
            plan.absorb(&mut records, decided);
        }
        (planned, records, plan)
    }

    /// `attempt_req` as [`Self::plan_field_preflight`] would send it to
    /// `target`, for a caller that only asks: no cadence advances, no canary
    /// or re-probe is claimed, no exposure opens and nothing is counted.
    ///
    /// Same lane read, same walk and same gates as the planner. A row whose
    /// canary is due is repaired here, though the planner restores it on the
    /// request that claims the canary.
    pub(super) fn preview_field_preflight(
        &self,
        attempt_req: &ChatRequest,
        target: &DispatchTarget,
    ) -> ChatRequest {
        let mut planned = attempt_req.clone();
        let Ok(PreflightLane { lane, table }) = self.preflight_lane(target) else {
            return planned;
        };
        walk_rows(attempt_req, &mut planned, table, |planned, row, sent| {
            let adopted = self
                .decide_row(planned, (target, lane.as_ref()), row, sent)
                .ok()
                .and_then(|decision| apply_transform(planned, row.surface, decision.edit));
            let acted = adopted.is_some();
            if let Some(adopted) = adopted {
                *planned = adopted;
            }
            acted
        });
        for member in self.acting_member_verdicts(attempt_req, target, lane.as_ref()) {
            if let Ok(decision) = self.decide_member(&planned, target, &member) {
                planned = decision.adopted;
            }
        }
        planned
    }

    /// THE shared attributability read of `target`, once per walk, so no stage
    /// can refuse a target the reactive arm would act on, or act on one it
    /// would refuse, with the rows considered there. `Err` is the refusal the
    /// target reports whole.
    fn preflight_lane(&self, target: &DispatchTarget) -> Result<PreflightLane<'_>, &'static str> {
        let lane = crate::router::field_repair::attributable_field_lane(
            &self.config,
            &target.provider_name,
            target.use_forwarded_credential,
        );
        if let Some(reason) = self.preflight_lane_disagreement(target, lane.as_ref()) {
            return Err(reason);
        }
        let table = self.preflight_view(target, lane.as_ref());
        Ok(PreflightLane { lane, table })
    }

    /// Decide `row` for `target` and, when every gate clears, adopt its
    /// transform onto `planned`.
    ///
    /// `planned` is mutated ONLY through [`apply_transform`], which works on
    /// a scratch clone and is adopted whole on success -- so a refusal at any
    /// point below, and an ambiguous transform, leave `planned` exactly as
    /// this call received it.
    ///
    /// `can_claim_canary` is whether the request's sole settlement slot is still
    /// free. A row denied it still ticks its own cadence and stays DUE, so being
    /// second in the closed table delays a re-verification by one request rather
    /// than starving it. So does a row whose value tests no refusal
    /// ([`FieldSurface::retests_refusal`]): it is repaired and the trip waits for
    /// a request that does.
    ///
    /// The target's lane is the one [`Self::plan_field_preflight`] read for
    /// the whole walk, already checked to agree with the target.
    fn plan_one_row<'a>(
        &'a self,
        planned: &mut ChatRequest,
        (target, lane, client): (&DispatchTarget, Option<&AttributableLane<'_>>, &ChatRequest),
        row: FieldRepairRow,
        surface: DispatchSurface,
        can_claim_canary: bool,
        sent: u8,
    ) -> RowDecision<'a> {
        let refuse = |reason| RowDecision {
            record: unchanged_record(target, Some(row.path), Some(row.class), reason),
            canary: None,
            accounting: None,
        };
        let RowEdit {
            key,
            edit,
            authorization,
            generation,
        } = match self.decide_row(planned, (target, lane), row, sent) {
            Ok(decision) => decision,
            Err(reason) => return refuse(reason),
        };
        // Only a DROP row is canaried. The canary's repaired retry can only drop
        // the restored field, and a rewrite or ceiling verdict's canary is
        // always answered with a refused value, so it could never confirm and
        // would drop a field the client set; those verdicts re-verify through
        // decay. So does an effort of "none" left out, whose row stores a value:
        // a confirmation records none.
        // A verdict the free count re-check owns is never canaried either: an
        // unrepaired success would clear it, and its only recovery is that
        // re-check, so the repair simply keeps applying.
        let key = if row.transform == FieldTransform::Drop
            && !super::field_repair::negative_recovers_only_by_recheck(
                self.field_repair_table(),
                key.registry_key(),
                key.capability_key(),
                key.provider_kind(),
            ) {
            let claim = self.try_claim_canary(
                key,
                row,
                surface,
                can_claim_canary && row.surface.retests_refusal(planned),
                authorization,
                generation,
            );
            match claim {
                // RESTORED, not rewritten: THIS row's surface is left exactly as
                // the client sent it, expressed as "decline to transform this
                // surface" rather than as a revert of an already-planned body --
                // which is what leaves every OTHER row's adopted rewrite standing
                // on the accumulated body. A canary re-verifies one identity, so
                // unrelated eligible repairs remain applied.
                Err(canary) => return restored_decision(target, row, canary, authorization),
                Ok(key) => key,
            }
        } else {
            key
        };
        match self.adopt_row(planned, (target, client), row, edit, &key, authorization) {
            Ok(decision) => decision,
            Err(reason) => refuse(reason),
        }
    }

    /// Every gate one row must clear, and the edit it then makes to `planned`.
    /// Reads only. `Err(reason)` is the refusal the row reports.
    ///
    /// The edit is decided here, ahead of any canary claim: a row this planner
    /// cannot apply has no pre-flight action for a canary to withhold, so
    /// restoring it would re-verify nothing.
    fn decide_row(
        &self,
        planned: &ChatRequest,
        (target, lane): PreflightTarget<'_>,
        row: FieldRepairRow,
        sent: u8,
    ) -> Result<RowEdit, &'static str> {
        let provider_kind = self
            .preflight_lane_admits(target)
            .ok_or(FIELD_PREFLIGHT_UNSUPPORTED_LANE)?;
        let key = preflight_identity(target, lane, row.path, provider_kind)?;
        let generation = self.registry_generation();
        let authorization = self.preflight_authorization_for(GateInputs {
            target,
            key: &key,
            provider_kind,
            class: row.class,
            generation,
            now: Instant::now(),
        })?;
        let edit = self.preflight_edit(planned, row, &key, authorization, sent)?;
        Ok(RowEdit {
            key,
            edit,
            authorization,
            generation,
        })
    }

    /// The edit `row`'s authorized verdict makes, or the refusal reason when it
    /// makes none.
    ///
    /// A rewrite or a ceiling needs the value recorded for the SAME incarnation
    /// the authorization rests on: a value from any other lifecycle never
    /// applies. A ceiling only lowers a limit above it, never raises one. A
    /// ranked row never writes a level in `sent`, the levels already emitted.
    fn preflight_edit(
        &self,
        planned: &ChatRequest,
        row: FieldRepairRow,
        key: &FieldVerdictKey,
        authorization: PreflightAuthorization,
        sent: u8,
    ) -> Result<PreflightEdit, &'static str> {
        let value = match row.transform {
            FieldTransform::Drop => None,
            _ => self
                .field_verdicts()
                .verdict_value(key, authorization.incarnation),
        };
        match stored_edit(&row, value)? {
            PreflightEdit::Ceiling(ceiling) if !row.surface.clamp_lowers(planned, ceiling) => {
                Err(FIELD_PREFLIGHT_WITHIN_CEILING)
            }
            PreflightEdit::Rewrite(value)
                if row.surface.carries(planned, value) || emitted_before(&row, value, sent) =>
            {
                Err(FIELD_PREFLIGHT_VALUE_ALREADY_SENT)
            }
            edit => Ok(edit),
        }
    }

    /// Apply `row`'s transform onto `planned` and open its wrong-repair
    /// accounting -- the last step, reached only once every gate has cleared and
    /// this row is not the canary.
    ///
    /// `Err(reason)` on either of two fail-open cases, each carrying its own
    /// closed-set token because they are different operator situations: an
    /// AMBIGUOUS transform (removed nothing, or reported success while its
    /// surface is still readable), and a STRAGGLER whose accounting the identity
    /// refuses because a confirmation carried it forward after the authorization
    /// read. Both leave `planned` exactly as this call received it.
    fn adopt_row<'a>(
        &'a self,
        planned: &mut ChatRequest,
        (target, client): (&DispatchTarget, &ChatRequest),
        row: FieldRepairRow,
        edit: PreflightEdit,
        key: &FieldVerdictKey,
        authorization: PreflightAuthorization,
    ) -> Result<RowDecision<'a>, &'static str> {
        // The transform is applied through the ONE production helper below,
        // so the scratch-clone-and-adopt discipline has a single
        // implementation rather than a copy per caller.
        let fill_clamped =
            matches!(edit, PreflightEdit::Ceiling(_)) && row.surface.clamp_writes_fill(planned);
        let loses_choice = edit == PreflightEdit::Drop
            && row
                .surface
                .drop_loses_choice(planned, config_value::asks_one_call(client));
        let config = row
            .surface
            .config_path(planned)
            .map(|path| ConfigSetting::at(target, client, path));
        let adopted = apply_transform(planned, row.surface, edit)
            .ok_or(FIELD_PREFLIGHT_AMBIGUOUS_MUTATION)?;
        // The request is now counted against this identity's wrong-repair
        // exposure, RAII: the guard's Drop clears its in-flight half on every
        // exit, and the tally half stands until a canary vouches for it or
        // charges it to the alarm. The guard is RETURNED for the plan to hold,
        // never dropped here -- a dropped one would report zero in flight for
        // an identity whose request is outstanding.
        //
        // `None` here means this planner is a STRAGGLER: a confirmation carried
        // the identity forward after the authorization read admitted this
        // request. Fail open and forward unchanged rather than apply a repair
        // whose exposure nothing would count -- an unaccounted repair is
        // invisible to a later disproof's alarm.
        let accounting = self
            .field_verdicts()
            .canaries()
            .begin_modified_request(key, authorization.incarnation)
            .ok_or(FIELD_PREFLIGHT_NOT_ELIGIBLE)?;
        *planned = adopted;
        // A clamped fill stays the egress's own declared default (see the
        // reactive repair's declaration).
        let wire = fidelity_dialect(target, planned);
        let kind = edit.declared_kind();
        if !fill_clamped && !preflight_already_declared(planned, wire, row.surface, kind) {
            declare_field_edit(planned, wire, EditSite::Preflight, row.surface, kind);
        }
        // Counted HERE, at the one site that swaps the rewritten body in, so the
        // count cannot outrun what actually went upstream: a decision refused by
        // any gate above never reaches this line, and the routine fail-open is
        // most decisions on most requests. Per ADOPTED ROW rather than per
        // request, because a request carrying two classes rewrites two surfaces
        // and exposes two identities.
        self.metrics.incr_field_preflight_action();
        if loses_choice {
            self.metrics.incr_field_preflight_lossy_drop();
        }
        let pick = match edit {
            PreflightEdit::Rewrite(value) => ranked_pick(&row, value),
            PreflightEdit::Drop | PreflightEdit::Ceiling(_) => None,
        };
        Ok(RowDecision {
            record: FieldPreflight {
                acted: true,
                state_key: sanitize_for_log(&target.state_key),
                field_path: Some(row.path),
                transform_class: Some(row.class.as_str()),
                reason: if loses_choice {
                    FIELD_PREFLIGHT_ACTION_LOSSY_DROP
                } else {
                    edit.action_token()
                },
                chosen_level: pick.map(|pick| pick.chosen),
                direction: pick.map(|pick| pick.direction.token()),
                // The EXACT authorization this rewrite rested on, carried rather
                // than re-read: the identity's state can move after the gates
                // clear, and a record assembled from a later read would report a
                // provenance or a canary posture this rewrite was never
                // authorized under.
                authorization: Some(authorization_record(authorization)),
                member_path: None,
                config,
            },
            canary: None,
            accounting: Some(accounting),
        })
    }

    /// Advance `row`'s identity cadence and, when it is due and the request's sole
    /// settlement slot is still free, CLAIM its canary.
    ///
    /// `Err(plan)` is the CLAIM -- the `Result` is control flow, not an error
    /// signal: a claimed canary is the caller's early exit, and handing the key
    /// back on `Ok` is what makes the compiler enforce that a key consumed into a
    /// claim cannot also plan a rewrite for the same row.
    ///
    /// The tick is atomic per identity (so concurrent callers cannot both observe
    /// one trip) and the claim is atomic per identity (so concurrent callers
    /// cannot both hold the slot). A caller that finds the identity due and then
    /// finds the slot taken -- an earlier interval's canary still in flight --
    /// repairs normally rather than dispatching a second unrepaired request,
    /// which is what makes "exactly one in-flight canary" hold under real
    /// concurrency and not merely under one thread.
    ///
    /// EVERY eligible complete request ticks, including one whose settlement slot
    /// a sibling row already owns: the cadence measures this verdict's exposure,
    /// and skipping the tick would mean a row that is consistently second in the
    /// table never reaches its interval at all. Dueness is STICKY, so the trip
    /// such a request observes is not spent -- the next eligible request claims
    /// it, which bounds the delay at one request rather than one interval.
    fn try_claim_canary(
        &self,
        key: FieldVerdictKey,
        row: FieldRepairRow,
        surface: DispatchSurface,
        can_claim_canary: bool,
        authorization: PreflightAuthorization,
        generation: u64,
    ) -> Result<FieldVerdictKey, Box<CanaryPlan<'_>>> {
        let Some(admission) = self.learning_admission_at(generation) else {
            return Ok(key);
        };
        let canaries = self.field_verdicts().canaries();
        // The incarnation comes from the caller's ONE authorization read, never
        // from a fresh snapshot: a claim and its later settlement must carry the
        // incarnation the authorization was validated against.
        let incarnation = authorization.incarnation;
        let due = surface == DispatchSurface::Complete && canaries.tick_cadence(&key, incarnation);
        if due
            && can_claim_canary
            && let Some(claim) = canaries.claim_canary(&key, incarnation)
        {
            return Err(Box::new(CanaryPlan {
                claim: Some(claim),
                key,
                surface: row.surface,
                admission,
                tier: authorization.tier,
            }));
        }
        Ok(key)
    }

    /// The refusal a target reports whole, before any row is read, when the
    /// entry's attributable `lane` no longer matches it: a reload re-kinded
    /// the entry, or repointed it between a Mantle sub-lane and its direct
    /// sibling (in either direction), under a target expanded from the old
    /// one. Neither lane's view is the target's, so no row is considered.
    ///
    /// Only once the lane gates admit, so a kill switch or an unadmitted kind
    /// keeps reporting its own reason per row.
    fn preflight_lane_disagreement(
        &self,
        target: &DispatchTarget,
        lane: Option<&AttributableLane<'_>>,
    ) -> Option<&'static str> {
        let provider_kind = self.preflight_lane_admits(target)?;
        let lane = lane?;
        (!lane.matches_target(provider_kind, target.egress_kind))
            .then_some(FIELD_PREFLIGHT_UNATTRIBUTABLE_TARGET)
    }

    /// The rows this planner considers for `target`: the view of the entry's
    /// own attributable `lane` when there is one, else the view the target
    /// itself names, so an unattributable target still reports its refusal
    /// per carried row. A request carrying no row of the view reports no
    /// grounded field; an unattributable target whose own egress is a Mantle
    /// sub-lane reads that sub-lane's view, so it reports only the rows its
    /// allowlist admits.
    fn preflight_view(
        &self,
        target: &DispatchTarget,
        lane: Option<&AttributableLane<'_>>,
    ) -> FieldRepairTable {
        let table = self.field_repair_table();
        match lane {
            Some(lane) => table.for_lane(lane.provider_kind, Some(lane.egress)),
            None => table.for_lane(target.provider_kind.unwrap_or(""), target.egress_kind),
        }
    }

    /// The LANE gates, shared with the reactive admission's exclusions: the
    /// capability kill switch and the provider kinds field repair admits.
    /// `Some(provider_kind)` when the lane admits.
    ///
    /// The forwarded-credential refusal is deliberately NOT repeated here. It
    /// lives in the shared attributability decision
    /// (`field_repair::attributable_field_lane`), which
    /// `plan_field_preflight` calls with this target's own flag, so every stage
    /// draws its verdict from one refusal set rather than from a local copy.
    ///
    /// What is CHECKED is the verdict, not the absence of a copy: a parity test
    /// drives every stage over the provider shapes it varies -- base URL,
    /// credential source, entry presence, and the Mantle sub-lane -- and reds
    /// when a stage narrows or widens its verdict on one of those. A decision
    /// keyed on some OTHER entry fact needs a new discriminating row before any
    /// test can see it, and a local check that merely restates part of the
    /// shared set changes no verdict at all. Calling through is a maintenance
    /// convention here, not an enforced one.
    fn preflight_lane_admits(&self, target: &DispatchTarget) -> Option<&'static str> {
        if !self.config.capability.enabled {
            return None;
        }
        let provider_kind = target.provider_kind?;
        if !field_repair_admits_kind(provider_kind) {
            return None;
        }
        Some(provider_kind)
    }

    /// The VERDICT gates for one row's class: the operator mask, eligibility,
    /// this class's confirmation quorum, and the content opt-in.
    ///
    /// `Err(reason)` carries the closed-set token the refusal reports; each gate
    /// has its own, because they are different operator situations and
    /// collapsing them hides which one is holding.
    fn preflight_authorization_for(
        &self,
        gates: GateInputs<'_>,
    ) -> Result<PreflightAuthorization, &'static str> {
        let GateInputs {
            target,
            key,
            provider_kind,
            class,
            generation,
            now,
        } = gates;
        // The operator `force_supported` mask, through the SAME two-tier
        // resolver the act and learn sides share, so a masked cell cannot be
        // honored on one side and missed here. The operator has said to send
        // this field; a learned verdict does not override that. Checked
        // BEFORE the quorum so a masked cell reports the mask rather than a
        // confirmation shortfall -- the mask is the operative reason, and it
        // holds at any confirmation count.
        if self.override_forces_supported(target, key.capability_key(), provider_kind) {
            return Err(FIELD_PREFLIGHT_MASKED_BY_OVERRIDE);
        }
        // PERSISTENCE, after the operator mask and before every EVIDENCE gate.
        //
        // After the mask because the mask is the operative reason at any writer
        // health: the operator has said to send this field, so a healthy writer
        // would not change this row's fate and reporting the writer would send
        // them to fix the wrong thing.
        //
        // Before eligibility and quorum because it is not a verdict gate at all.
        // Every escape hatch a pre-flight rewrite depends on is a capability-event
        // WRITE -- the durable clear a disproving canary performs, the operator
        // purge, the confirmation acknowledgment -- so while those cannot be
        // guaranteed, a verdict that turns out to be wrong could not be taken out
        // of service durably: the in-memory suspension lasts only until the
        // process restarts, and the next boot's replay restores it. Reporting a
        // confirmation shortfall here would make an unhealthy writer look like
        // missing evidence, and an operator would go looking for confirmations
        // that would never help.
        //
        // Reactive forward-and-repair is untouched by this and still serves every
        // request: it acts only after an upstream rejection, so its evidence is in
        // hand on the request it serves and it needs no durable record to be
        // correct.
        if !self.capability_writes_durable() {
            return Err(FIELD_PREFLIGHT_WRITER_UNHEALTHY);
        }
        // ONE authorization read backs both gates below: the incarnation a
        // canary claim and its settlement must carry, plus the acknowledged
        // confirmation count this class's quorum is a threshold on. Reading
        // the count separately would let a concurrent relearn produce a
        // confirmation shortfall the eligibility decision never saw.
        let authorization = self
            .field_verdicts()
            .preflight_authorization(key, generation, now)
            .ok_or(FIELD_PREFLIGHT_NOT_ELIGIBLE)?;
        // This class's own quorum, against the SAME acknowledged count, then
        // the CONTENT gate: a prefix-impacting rewrite is never admitted. Last
        // of the gates deliberately, so a verdict short of eligibility still
        // reports that gate first, exactly as the status surface orders them.
        match class.gate(authorization.confirmations, self.prefix_impact_admitted()) {
            Ok(()) => Ok(authorization),
            Err(ClassRefusal::BelowQuorum) => Err(FIELD_PREFLIGHT_BELOW_QUORUM),
            Err(ClassRefusal::NoTargetOptIn) => Err(FIELD_PREFLIGHT_NO_TARGET_OPT_IN),
        }
    }

    /// Whether this Router admits prefix-impacting pre-flight. Reads
    /// [`PREFIX_IMPACT_ADMITTED`], the one answer dispatch and the status
    /// surface share, so the two can never disagree about a target.
    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "only a test build carries the per-Router admission seam"
        )
    )]
    pub(super) const fn prefix_impact_admitted(&self) -> bool {
        #[cfg(test)]
        if self.prefix_impact_admitted_for_tests {
            return true;
        }
        PREFIX_IMPACT_ADMITTED
    }

    /// Answer a rejection the CANARY request drew: settle what it proves about
    /// the restored field, then repair the attempt if the request may still pay
    /// for one -- all or nothing, mirroring the reactive `FieldRepairPlan::apply_named`.
    ///
    /// Only a rejection naming the SAME row the canary restored is the canary's
    /// own, compared on the surface rather than the path string: the surface is
    /// what the drop acts on. What it proves depends on what was refused:
    ///
    /// - a refused FIELD is the rejection the verdict predicts, so the repaired
    ///   retry's later success re-confirms it (the caller settles that), and
    ///   the repair is lossy only when the drop loses a client's choice;
    /// - a refused VALUE settles the canary INCONCLUSIVE here, before any
    ///   repair: the verdict stays resident, nothing is confirmed, and the
    ///   canary slot is free for a later request. Recognizing the field's
    ///   schema does not prove this model accepts any valid value, and the
    ///   restored value is the client's own, so one odd value must not erase a
    ///   verdict every request on this identity shares. The repaired retry
    ///   then only serves the request -- recorded as a lossy repair, never
    ///   learned -- and the canary is gone from `plan`, so no success can
    ///   confirm. A temperature refused by a range that does not exclude the
    ///   value sent is not repaired and settles nothing here.
    ///
    /// The repair draws the request's shared allowance like every other repair:
    /// availability is checked before the drop and the charge follows it, so an
    /// exhausted allowance leaves the request untouched and the rejection on its
    /// ordinary path.
    ///
    /// `Some(repair)` means the field is gone, the estimate describes the new
    /// payload, one repair was charged, and the caller must re-dispatch this
    /// same target. `None` means nothing was mutated or charged.
    ///
    /// `named` must be resolved from the NATIVE class, for the same reason the
    /// reactive arm reads it: what the upstream said decides, so a 429 never
    /// becomes a canary confirmation.
    pub(super) fn canary_repaired_retry(
        &self,
        plan: &mut FieldPreflightPlan<'_>,
        attempt_req: &mut ChatRequest,
        meta: &mut super::DispatchMeta,
        budget: &mut RepairBudget,
        named: NamedRejection,
        err: &routectl_core::Error,
    ) -> Option<CanaryRepair> {
        let surface = plan.canary_surface()?;
        if named.row.surface != surface {
            return None;
        }
        if let Some(RejectionValue::Temperature(refusal)) = named.value
            && refusal.nearest(attempt_req.temperature).is_none()
        {
            return None;
        }
        let is_value_refused = named.kind == RejectionKind::InvalidValue;
        let action =
            if is_value_refused || surface.drop_loses_choice(attempt_req, plan.asked_one_call) {
                FIELD_ACTION_LOSSY_DROP_REPAIR
            } else {
                FIELD_ACTION_DROP_REPAIR
            };
        if is_value_refused && let Some(canary) = plan.canary.take() {
            canary.settle_inconclusive();
        }
        // Presence is re-read here rather than assumed from the restoration:
        // the request has been through a dispatch since, and a drop that
        // removes nothing must not be reported as a repair.
        if !surface.present_in(attempt_req) || !budget.check_or_mark_refusal() {
            return None;
        }
        if !surface.drop_from(attempt_req) {
            return None;
        }
        declare_field_edit(
            attempt_req,
            plan.wire,
            EditSite::Canary,
            surface,
            EditKind::Remove,
        );
        let charged = budget.draw();
        debug_assert!(
            charged,
            "check_or_mark_refusal held before the mutation, so the draw after it cannot fail",
        );
        super::replay_repair::restamp_calibration_estimate(attempt_req, meta);
        Some(CanaryRepair {
            status: super::class_observe::upstream_facts(err)
                .status
                .unwrap_or(0),
            field_path: named.row.path,
            action,
        })
    }
}

/// What a canary's repaired retry did, for the caller to re-dispatch and record.
#[derive(Debug, Clone, Copy)]
pub(super) struct CanaryRepair {
    /// The upstream status of the rejection the repair answered.
    pub(super) status: u16,
    /// The dropped row's path, for the repair's record.
    pub(super) field_path: &'static str,
    /// The record's action token: lossy when the rejection refused a VALUE, or
    /// the drop took a choice of the client's off the wire.
    pub(super) action: &'static str,
}

/// The inputs the VERDICT gates read, grouped so the call site is one argument
/// rather than six positional ones.
///
/// A struct rather than a long parameter list because five of the six are
/// borrowed or `Copy` scalars that would transpose silently at the call site --
/// `provider_kind` and a state key are both `&str`, and `generation` is a bare
/// `u64` beside a `TransformClass`.
struct GateInputs<'g> {
    target: &'g DispatchTarget,
    key: &'g FieldVerdictKey,
    provider_kind: &'g str,
    class: TransformClass,
    generation: u64,
    now: Instant,
}

/// The edit `row` makes with the `value` stored for its verdict, before any
/// request is read, or the reason no request can get one.
pub(super) fn stored_edit(
    row: &FieldRepairRow,
    value: Option<VerdictValue>,
) -> Result<PreflightEdit, &'static str> {
    match (row.transform, value) {
        (FieldTransform::Drop, _) => Ok(PreflightEdit::Drop),
        (FieldTransform::Ceiling, Some(VerdictValue::Ceiling(ceiling))) => {
            if learned_ceiling_is_usable(ceiling) {
                Ok(PreflightEdit::Ceiling(ceiling))
            } else {
                Err(FIELD_PREFLIGHT_WITHIN_CEILING)
            }
        }
        (
            FieldTransform::Rewrite { .. } | FieldTransform::RankedRewrite { .. },
            Some(VerdictValue::Shape(value)),
        ) => {
            if value == LEFT_OUT {
                return Ok(PreflightEdit::Drop);
            }
            if emitted_before(row, value, ranked_level_bit(row)) {
                Err(FIELD_PREFLIGHT_VALUE_ALREADY_SENT)
            } else {
                Ok(PreflightEdit::Rewrite(value))
            }
        }
        _ => Err(FIELD_PREFLIGHT_NO_STORED_VALUE),
    }
}

/// The edit one row's gates authorized, with what the authorization rests on.
struct RowEdit {
    key: FieldVerdictKey,
    edit: PreflightEdit,
    authorization: PreflightAuthorization,
    generation: u64,
}

/// A target's attributable lane, if it has one, and the rows considered there.
struct PreflightLane<'c> {
    lane: Option<AttributableLane<'c>>,
    table: FieldRepairTable,
}

/// A target and its entry's attributable lane, as [`Router::plan_field_preflight`]
/// read the lane once for the whole walk.
type PreflightTarget<'t> = (&'t DispatchTarget, Option<&'t AttributableLane<'t>>);

/// The ATTRIBUTION gate plus the field identity, mirroring the reactive
/// admission rather than paraphrasing it: refuse a target whose entry the
/// shared attributability read did not admit (`lane` is `None`: a forwarded
/// credential, no classifiable egress URL, or a URL naming a local hop). A
/// rejection this stage could not have attributed to the upstream is a
/// verdict this stage must not act on proactively either. The lane's
/// agreement with the target was checked once for the walk.
///
/// `Err(reason)` carries the closed-set token the refusal reports.
fn preflight_identity(
    target: &DispatchTarget,
    lane: Option<&AttributableLane<'_>>,
    path: &'static str,
    provider_kind: &'static str,
) -> Result<FieldVerdictKey, &'static str> {
    lane.ok_or(FIELD_PREFLIGHT_UNATTRIBUTABLE_TARGET)?;
    let lane = target
        .learned_lane
        .as_ref()
        .ok_or(FIELD_PREFLIGHT_NO_IDENTITY)?;
    FieldVerdictKey::new(lane, path, provider_kind).ok_or(FIELD_PREFLIGHT_NO_IDENTITY)
}

/// The decision for a row this request RESTORED as its canary.
///
/// Carries the authorization record even though `acted` is false, and the
/// distinction is exactly the point: a canary is not a refusal. The
/// authorization DID permit an action here -- the planner spent it on a
/// re-verification instead of a rewrite -- so the provenance that permitted it
/// is reportable, and an operator reading a restored row needs to know which
/// evidence the identity under test rests on.
fn restored_decision<'a>(
    target: &DispatchTarget,
    row: FieldRepairRow,
    canary: Box<CanaryPlan<'a>>,
    authorization: PreflightAuthorization,
) -> RowDecision<'a> {
    let mut record = unchanged_record(
        target,
        Some(row.path),
        Some(row.class),
        FIELD_PREFLIGHT_CANARY_RESTORED,
    );
    record.authorization = Some(authorization_record(authorization));
    RowDecision {
        record,
        canary: Some(canary),
        accounting: None,
    }
}

/// A record for a row (or a whole request) the planner did not act on.
///
/// A free function rather than a method: it reads nothing from the router, so a
/// `&self` receiver would suggest the record depends on router state when the
/// only inputs are the target's sanitized key and the row's own facts.
///
/// Carries NO authorization record, and that is the contract: a refusal never
/// held one, so filling the field would attribute permission to a decision that
/// had none.
fn unchanged_record(
    target: &DispatchTarget,
    field_path: Option<&'static str>,
    class: Option<TransformClass>,
    reason: &'static str,
) -> FieldPreflight {
    FieldPreflight {
        acted: false,
        state_key: sanitize_for_log(&target.state_key),
        field_path,
        transform_class: class.map(TransformClass::as_str),
        reason,
        chosen_level: None,
        direction: None,
        authorization: None,
        member_path: None,
        config: None,
    }
}

// The authorization-provenance rendering used above and by `emit_field_preflight`
// below lives in a sibling file to keep this one under the size ceiling. It
// compiles into THIS module via `include!`, so no call site's path changes.
include!("field_preflight_provenance.rs");
include!("field_preflight_effort_chain.rs");
include!("field_preflight_member.rs");

/// Apply `surface` to a SCRATCH clone of `original_req` and adopt it only on a
/// reported success whose post-condition holds.
///
/// THE single implementation of the planner's byte-safety contract, shared by
/// `plan_field_preflight` and its test driver -- a second copy for tests would
/// be a copy of the thing under test, so a mutation to production behavior
/// could leave the test copy (and every assertion on it) green.
///
/// `drop_from` mutates IN PLACE, which is the whole reason for the clone:
/// applying it to the request the planner is about to return leaves a
/// partially-mutated body behind on the false branch, reporting "did nothing"
/// while having removed a carrier. The post-condition re-check covers the
/// converse -- a transform reporting success while its surface is still
/// readable has not done what the record would claim.
/// `Some(body)` when the surface was removed and the post-condition holds --
/// adopt that body. `None` when the transform removed nothing or reported
/// success while its own surface is still readable; the ambiguous scratch is
/// DROPPED here rather than returned, so no caller can hand back a
/// half-mutated body by reading the wrong half of a result.
///
/// A REWRITE has the same contract through [`FieldSurface::rewrite_in`], whose
/// own post-condition is that the surface reads back exactly the value, and a
/// CEILING through [`FieldSurface::clamp_to`], which only ever lowers a limit.
fn apply_transform(
    original_req: &ChatRequest,
    surface: FieldSurface,
    edit: PreflightEdit,
) -> Option<ChatRequest> {
    let mut scratch = original_req.clone();
    match edit {
        PreflightEdit::Drop => {
            if !surface.drop_from(&mut scratch) || surface.present_in(&scratch) {
                return None;
            }
        }
        PreflightEdit::Rewrite(value) => {
            if !surface.rewrite_in(&mut scratch, value) {
                return None;
            }
        }
        PreflightEdit::Ceiling(ceiling) => {
            if !surface.clamp_to(&mut scratch, ceiling) {
                return None;
            }
        }
    }
    Some(scratch)
}

/// Drive [`apply_transform`] for a surface the closed table cannot produce.
///
/// The production helper is called directly, so a mutation to its adoption or
/// failure behavior is observable here. This wrapper only builds the record --
/// it re-implements no part of the transform, and it deliberately starts AFTER
/// every admission check, since the transform is the only thing under test.
#[cfg(test)]
pub(super) fn plan_transform_for_tests(
    original_req: &ChatRequest,
    surface: FieldSurface,
    state_key: &str,
) -> (ChatRequest, FieldPreflight) {
    let path = "thinking.enabled.display";
    let class = Some(TransformClass::Envelope.as_str());
    match apply_transform(original_req, surface, PreflightEdit::Drop) {
        Some(planned) => (
            planned,
            FieldPreflight {
                acted: true,
                state_key: sanitize_for_log(state_key),
                field_path: Some(path),
                transform_class: class,
                reason: FIELD_PREFLIGHT_ACTION_DROP,
                chosen_level: None,
                direction: None,
                // This driver starts AFTER every admission check, so it holds no
                // authorization to report -- it exercises the transform, not the
                // gates that authorize one.
                authorization: None,
                member_path: None,
                config: None,
            },
        ),
        None => (
            original_req.clone(),
            FieldPreflight {
                acted: false,
                state_key: sanitize_for_log(state_key),
                field_path: Some(path),
                transform_class: class,
                reason: FIELD_PREFLIGHT_AMBIGUOUS_MUTATION,
                chosen_level: None,
                direction: None,
                authorization: None,
                member_path: None,
                config: None,
            },
        ),
    }
}

/// Message/event name of the pre-flight diagnostics. Stable, greppable,
/// closed-set.
const FIELD_PREFLIGHT_EVENT: &str = "envelope_field_preflight";

/// Emit this request's pre-flight diagnostics, by severity of what happened.
///
/// TWO tiers deliberately, because the two carry different information:
///
/// - Every recorded decision, acting or not, emits at DEBUG. A fail-open is
///   the routine case -- most requests on most targets are not eligible -- so
///   a WARN per decision would make an ordinary request look faulty and bury
///   the case an operator needs. The per-decision records are RETAINED in full
///   (see [`super::DispatchMeta::field_preflight`]); only the routine ones are
///   quiet.
/// - Exactly ONE request-level WARN, and only when at least one decision
///   actually acted. A request that rewrote a client's request before
///   dispatch is the reportable event; a request that changed nothing is not.
///   One line per REQUEST rather than per acting decision, matching the
///   aggregate-diagnostic contract the rest of this surface uses.
///
/// The WARN's counts are DECISIONS, not targets: one target contributes one
/// decision per closed-table row it considered, so a target-named count would
/// overstate the chain whenever a request carries rows of two classes. The line
/// NAMES the highest-impact acting decision (prefix-impacting over envelope),
/// because one line has to stand for the whole request and what an operator
/// needs from it is the worst thing that happened; among equal-impact decisions
/// it names the FIRST planned (see [`warn_headline`]). Naming one decision never
/// narrows the counts, which always describe every decision recorded.
///
/// `action` is only ever attached to a record that ACTED: labelling a
/// fail-open `field_preflight_drop` would name an action the walk did not
/// take, which is exactly the false-claim shape a diagnostic must not have.
/// The non-acting tier carries the reason token instead.
///
/// Called from [`super::Router::finish_dispatch`] rather than inside the
/// walk, so a walk leaving by any exit still reports -- the same reason
/// `emit_field_repair` and `emit_replay_degradation` sit there.
///
/// Every field is a closed-set token, a code-authored path literal, a
/// `sanitize_for_log`-sanitized state key, or a boolean/count. Deliberately NO
/// request values, no response body, no credential, no session key, and no
/// upstream text at any verbosity.
///
/// # The authorization provenance, on both tiers
///
/// A decision whose authorization permitted something carries the provenance
/// that permitted it (see [`super::FieldPreflightAuthorizationRecord`]), and
/// both tiers render it: the DEBUG line for the decision it belongs to, and the
/// WARN for the headline decision the line names. That pairing is what makes the
/// two correlate -- an operator reading a WARN and scanning the DEBUG lines for
/// the `state_key` it named finds the same phase, source, confirmation count,
/// and canary posture on the decision the WARN stood for.
///
/// A refusal has no authorization, so its DEBUG line renders the absent tokens
/// explicitly rather than omitting the fields: a line whose field set varies by
/// outcome is one an operator cannot query uniformly, and an absent field reads
/// as an unavailable one rather than as an inapplicable one.
pub(super) fn emit_field_preflight(meta: &super::DispatchMeta) {
    for record in &meta.field_preflight {
        // Rendered ONCE per record, before the severity split, so the acting and
        // non-acting tiers cannot render the same provenance two ways.
        let provenance = RenderedAuthorization::of(record.authorization);
        if record.acted {
            tracing::debug!(
                event = FIELD_PREFLIGHT_EVENT,
                action = record.reason,
                acted = true,
                state_key = %sanitize_for_log(&record.state_key),
                field_path = record.field_path.unwrap_or(FIELD_PATH_NONE),
                transform_class = record.transform_class.unwrap_or(TRANSFORM_CLASS_NONE),
                reason = record.reason,
                chosen_level = record.chosen_level.unwrap_or(RANK_NONE),
                direction = record.direction.unwrap_or(RANK_NONE),
                provenance_phase = provenance.phase,
                provenance_source = provenance.source,
                confirmations = provenance.confirmations,
                canary = provenance.canary,
                canary_last_outcome = provenance.canary_last_outcome,
                member_path = record.member_path.as_deref().unwrap_or(FIELD_PATH_NONE),
                "envelope-field pre-flight decision",
            );
        } else {
            // No `action`: nothing was done, so there is no action to name.
            tracing::debug!(
                event = FIELD_PREFLIGHT_EVENT,
                acted = false,
                state_key = %sanitize_for_log(&record.state_key),
                field_path = record.field_path.unwrap_or(FIELD_PATH_NONE),
                transform_class = record.transform_class.unwrap_or(TRANSFORM_CLASS_NONE),
                reason = record.reason,
                chosen_level = record.chosen_level.unwrap_or(RANK_NONE),
                direction = record.direction.unwrap_or(RANK_NONE),
                provenance_phase = provenance.phase,
                provenance_source = provenance.source,
                confirmations = provenance.confirmations,
                canary = provenance.canary,
                canary_last_outcome = provenance.canary_last_outcome,
                member_path = record.member_path.as_deref().unwrap_or(FIELD_PATH_NONE),
                "envelope-field pre-flight decision",
            );
        }
    }
    let acted: Vec<&super::FieldPreflight> =
        meta.field_preflight.iter().filter(|r| r.acted).collect();
    // A value the config alone set is left out of every request, so it earns no
    // line per request: `Router::warn_config_settings` names it once.
    let reported: Vec<&super::FieldPreflight> = acted
        .iter()
        .copied()
        .filter(|record| !is_config_alone(record.config.as_ref()))
        .collect();
    // The line names the HIGHEST-IMPACT acting decision, not the first one
    // planned. One WARN has to stand for the whole request, and what an operator
    // needs from it is the worst thing that happened: a request that rewrote a
    // cache prefix AND an envelope field is a prefix-impacting event, and
    // reporting the envelope row because it came first in the table would
    // understate it -- a wrong prefix verdict degrades every later request on the
    // lane, while a wrong envelope verdict costs one field. The AGGREGATE counts
    // below still describe every decision, so nothing is hidden by the choice of
    // which one to name.
    let Some(headline) = warn_headline(&reported) else {
        return;
    };
    // The HEADLINE's own provenance, carried through from the authorization that
    // permitted the rewrite this line names. Read off the selected headline
    // rather than aggregated across the acting set: the four values describe ONE
    // identity's evidence, and an aggregate of two identities' phases or canary
    // postures would be a fact about neither.
    let provenance = RenderedAuthorization::of(headline.authorization);
    tracing::warn!(
        event = FIELD_PREFLIGHT_EVENT,
        action = headline.reason,
        state_key = %sanitize_for_log(&headline.state_key),
        field_path = headline.field_path.unwrap_or(FIELD_PATH_NONE),
        transform_class = headline.transform_class.unwrap_or(TRANSFORM_CLASS_NONE),
        chosen_level = headline.chosen_level.unwrap_or(RANK_NONE),
        direction = headline.direction.unwrap_or(RANK_NONE),
        provenance_phase = provenance.phase,
        provenance_source = provenance.source,
        confirmations = provenance.confirmations,
        canary = provenance.canary,
        canary_last_outcome = provenance.canary_last_outcome,
        member_path = headline.member_path.as_deref().unwrap_or(FIELD_PATH_NONE),
        decisions_acted = acted.len(),
        // Every recorded decision, so an effort chain's terminating hop (the
        // refusal that ended it) counts here although it acted on nothing.
        decisions_planned = meta.field_preflight.len(),
        "{FIELD_PREFLIGHT_WARN_MESSAGE}",
    );
}

/// The acting decision the request WARN names: the highest-impact one, and among
/// equals the FIRST the walk planned.
///
/// Extracted so the tie rule is stated and testable in one place, because ties
/// are ORDINARY here: a two-seat chain whose targets both act on the same class
/// produces one on every such request.
///
/// At equal impact a decision that lost a choice of the client's outranks one
/// that lost nothing, so the line never hides the loss behind another drop.
///
/// `Iterator::max_by_key` is documented to return the LAST maximum, so the
/// previous call site was deterministic -- but it named the last acting decision
/// of the winning class, which is the wrong end. The DEBUG tier emits in planning
/// order, so an operator reading a WARN and then scanning the DEBUG lines for the
/// `state_key` it named should land on the FIRST one; naming the last made that
/// correlation silently off by however many equal-impact decisions preceded it.
/// This returns the first instead.
///
/// `None` only for an empty slice; the caller checks that separately so it can
/// skip the WARN entirely rather than emit a line about nothing.
fn warn_headline<'r>(acted: &[&'r super::FieldPreflight]) -> Option<&'r super::FieldPreflight> {
    acted
        .iter()
        .copied()
        // `>` rather than `>=`: a later decision of EQUAL rank does not displace
        // the one already chosen, which is what makes first-acted-wins hold.
        .reduce(|chosen, candidate| {
            if warn_rank(candidate) > warn_rank(chosen) {
                candidate
            } else {
                chosen
            }
        })
}

/// What [`warn_headline`] orders by: the class impact, then whether the
/// decision lost a choice of the client's.
fn warn_rank(record: &super::FieldPreflight) -> (u8, bool) {
    (
        warn_impact_rank(record.transform_class),
        record.reason == FIELD_PREFLIGHT_ACTION_LOSSY_DROP,
    )
}

/// Operator IMPACT rank of an acting decision's transform class: higher is
/// worse, and the request WARN names the worst.
///
/// Keyed on the class token rather than on a method of [`TransformClass`]
/// because the records that reach the emitter carry the token, not the enum --
/// `DispatchMeta` is a public, closed-token surface. An unrecognized token ranks
/// LOWEST rather than panicking or ranking highest: a diagnostic must not become
/// the thing that fails, and a new class added without revisiting this function
/// should under-report rather than silently outrank a prefix rewrite. The
/// `transform_class` round-trip is asserted in the tests, so a token that
/// stopped matching is caught there rather than degrading quietly.
fn warn_impact_rank(transform_class: Option<&'static str>) -> u8 {
    match transform_class {
        Some(token) if token == TransformClass::PrefixImpacting.as_str() => 2,
        Some(token) if token == TransformClass::Envelope.as_str() => 1,
        _ => 0,
    }
}

/// Rendered `field_path` for a decision that considered no field. A literal
/// rather than an empty string so the line is unambiguous to a reader.
const FIELD_PATH_NONE: &str = "none";

/// Rendered `transform_class` for a decision that considered no row, and so
/// has no class. Mirrors [`FIELD_PATH_NONE`].
const TRANSFORM_CLASS_NONE: &str = "none";

/// Rendered `chosen_level` and `direction` for a decision that was not an
/// acting ranked rewrite. Mirrors [`FIELD_PATH_NONE`].
const RANK_NONE: &str = "none";

/// Message of the single request-level pre-flight WARN. Stable and greppable,
/// and named so a test can assert on it without restating the string.
pub(super) const FIELD_PREFLIGHT_WARN_MESSAGE: &str =
    "envelope-field pre-flight rewrote a request before dispatch";

#[cfg(test)]
#[path = "field_preflight_tests.rs"]
mod tests;
