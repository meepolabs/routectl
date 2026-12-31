//! Reasoning-replay carry admission and the strip-repair settlement, the
//! router half of the two-phase learned lifecycle.
//!
//! Before a target is dispatched, [`Router::plan_replay_carry`] claims the
//! per-pair single-flight slot for every non-portable artifact scheme the
//! request carries toward the target's lane:
//!
//! - Admitted (absent or lapsed negative) -- the artifacts stay on the
//!   attempt (the optimistically CARRIED variant) and the guards ride back
//!   in a [`ReplayCarryPlan`] for the dispatch arm to settle.
//! - Refused (an acting negative is resident, or a concurrent probe already
//!   carries the pair) -- the artifacts are stripped in place BEFORE
//!   dispatch and no plan is returned. This is the proactive strip that a
//!   persisted negative or a peer probe forces; the target then dispatches
//!   the stripped variant with no carried attempt.
//!
//! Reasoning the lane accepts is carried with no claim, and the plan only
//! keeps the repair below at hand.
//!
//! The dispatch arm drives the second phase as a FIXED correctness branch:
//! when the carried variant draws the proven replay rejection it switches to
//! the pre-stripped variant and re-dispatches the SAME target exactly once,
//! then settles the plan -- [`ReplayCarryPlan::commit`] on a successful
//! stripped repair, release (explicit or by drop) on a repeat rejection or
//! any unrelated failure.
//!
//! The rejection decides what the stripped variant leaves out
//! ([`ReplayCarryPlan::strip`]). When the lane does not read an artifact, the
//! non-portable ones go and the outcome is learned. When another account made
//! it, all reasoning the lane is sent goes and nothing is learned: the lane
//! accepts the same scheme from its own account, so the next request carries
//! its reasoning again.
//!
//! The strip and carry decisions read the deterministic scheme ladder
//! ([`is_replayable`] over [`scheme_of`]), never any client-supplied claim,
//! so a hostile or incompatible pairing is stripped regardless of what an
//! envelope asserted.
//!
//! Both strip moments -- the proactive one here and the on-retry one in the
//! dispatch arm -- go through [`strip_replay_artifacts_recalibrating`], which
//! also re-stamps the calibration estimate so the evidence numerator always
//! describes the bytes that actually went upstream.

use std::sync::Arc;
use std::time::Instant;

use routectl_core::capability::REASONING_REPLAY;
use routectl_core::failure_class::{FailureClass, ReplayAttempt, ReplayRejection};
use routectl_core::{
    ChatRequest, Error, ReasoningDetail, RemovedReasoning, ReplayScheme, Replayability,
    is_replayable, is_replayed_format, remove_replayed_reasoning, sanitize_for_log, scheme_of,
    sends_encrypted_reasoning,
};

use crate::learned_replay::{ReplayLearnKey, ReplayProbeGuard};
use crate::token_estimate::estimate_total_tokens;

use super::class_observe::upstream_facts;
use super::edit_declare::{declare_replay_strip, replay_strip_ids};
use super::{
    CapabilityClearedEvent, CapabilityLearnEvent, DispatchMeta, DispatchTarget, ReplayDegradation,
    Router,
};

/// Message/event name of the reasoning-replay degradation WARN. Stable,
/// greppable, closed-set.
pub(super) const REPLAY_DEGRADE_EVENT: &str = "reasoning_replay_degraded";
/// Action token: the fixed strip-repair correctness branch stripped the
/// carried reasoning artifacts and re-dispatched the same target once.
pub(super) const REPLAY_ACTION_STRIP_REPAIR: &str = "strip_repair";
/// Reason token: the carried variant drew the proven upstream replay
/// rejection.
pub(super) const REPLAY_REASON_UPSTREAM_REJECTION: &str = "upstream_replay_rejection";

/// The carried-artifact admission for one dispatch target: the single-flight
/// guards held while the optimistically-carried variant is in flight, the
/// target lane the repair strips against, and what the attempt carried, which
/// the classifier gates its replay-rejection lift on.
pub(super) struct ReplayCarryPlan<'a> {
    lane: ReplayScheme,
    gray_count: usize,
    schemes: Vec<ReplayScheme>,
    sends_encrypted: bool,
    guards: Vec<ReplayProbeGuard<'a>>,
}

impl<'a> ReplayCarryPlan<'a> {
    /// The plan for `req` toward `lane` holding `guards`, or `None` when the
    /// lane could refuse nothing `req` carries. `claimed` is `None` when no
    /// non-portable artifact rides under this plan: only the refusal of
    /// another account's reasoning is then answered.
    fn of(
        req: &ChatRequest,
        lane: ReplayScheme,
        claimed: Option<Vec<ReplayProbeGuard<'a>>>,
    ) -> Option<Self> {
        let (gray_count, schemes) = if claimed.is_some() {
            (nonportable_count(req, lane), nonportable_schemes(req, lane))
        } else {
            (0, Vec::new())
        };
        let sends_encrypted = req
            .messages
            .iter()
            .any(|message| sends_encrypted_reasoning(message, lane));
        (gray_count > 0 || sends_encrypted).then(|| Self {
            lane,
            gray_count,
            schemes,
            sends_encrypted,
            guards: claimed.unwrap_or_default(),
        })
    }

    /// The replay signal to hand the classifier: what this attempt carried, so
    /// a proven replay rejection lifts to [`FailureClass::FeatureUnsupported`]
    /// instead of a plain bad request.
    pub(super) const fn attempt(&self) -> ReplayAttempt {
        ReplayAttempt::with_gray_artifacts(self.gray_count)
            .sending_encrypted_reasoning(self.sends_encrypted)
    }

    /// Take the reasoning `rejection` refused out of `attempt_req`, re-stamp
    /// the calibration estimate, and return the record of it.
    ///
    /// A refusal of the content removes the artifacts the lane is not proven
    /// to read, and keeps the guards for the success to commit. A refusal of
    /// another account's reasoning names no artifact, so every one on the wire
    /// goes; it says nothing about any scheme, so the guards are released here
    /// and neither outcome of the retry teaches anything.
    pub(super) fn strip(
        &mut self,
        rejection: ReplayRejection,
        state_key: &str,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
    ) -> ReplayDegradation {
        let removed = match rejection {
            ReplayRejection::UnrecognizedContent => {
                strip_replay_artifacts_recalibrating(attempt_req, self.lane, meta);
                RemovedReasoning {
                    artifacts: self.gray_count,
                    schemes: self.schemes.clone(),
                }
            }
            ReplayRejection::OtherAccount => {
                self.guards.clear();
                strip_sent_reasoning_recalibrating(attempt_req, self.lane, meta)
            }
        };
        ReplayDegradation {
            action: REPLAY_ACTION_STRIP_REPAIR,
            target_lane: self.lane,
            state_key: sanitize_for_log(state_key),
            source_schemes: removed.schemes,
            reason: REPLAY_REASON_UPSTREAM_REJECTION,
            artifact_count: removed.artifacts,
            repair_attempted: true,
            repair_succeeded: false,
            learned: false,
        }
    }

    /// Phase two after a successful stripped repair: persist the negative for
    /// every carried pair and return the emission rows for
    /// `meta.learned_capabilities`.
    pub(super) fn commit(
        self,
        upstream_status: u16,
        request_features: &[String],
        now: Instant,
    ) -> Vec<CapabilityLearnEvent> {
        self.guards
            .into_iter()
            .filter_map(|guard| guard.commit(upstream_status, request_features.to_vec(), now))
            .collect()
    }

    /// Phase two after the carried (unstripped) variant succeeded upstream:
    /// the pair replays cleanly, so drop any resident (lapsed) negative for
    /// every carried pair and return the cleared-event rows for
    /// `meta.cleared_capabilities`, so the ledger records each clear and a warm
    /// rebuild does not resurrect the negative. A pair that had no resident
    /// entry (admitted for its first probe) clears nothing and emits no row.
    ///
    /// An unrelated failure instead settles by DROP: the plan is never
    /// `take`n on an error path, so each guard's `Drop` releases its slot
    /// without touching the resident entry.
    pub(super) fn settle_success(self) -> Vec<CapabilityClearedEvent> {
        self.guards
            .into_iter()
            .filter_map(ReplayProbeGuard::clear)
            .collect()
    }
}

/// Emit the reasoning-replay degradation WARN for a resolved request: one
/// line per strip-repair that fired anywhere in the chain walk, in the order
/// they fired, and none otherwise. The request's repair ceiling bounds the
/// line count. Every line carries `repair_count`, the request's total, so a
/// reader of any one line knows whether siblings exist. Carries closed-set
/// tokens and counts only -- never the artifact bytes, a reasoning item id,
/// a hash, the session key, or the upstream body. The request span already
/// supplies `request_id` correlation across the retry and fallback hops.
pub(super) fn emit_replay_degradation(meta: &DispatchMeta) {
    let repair_count = meta.replay_degradations.len();
    for deg in &meta.replay_degradations {
        tracing::warn!(
            action = deg.action,
            target_lane = deg.target_lane.as_str(),
            state_key = %sanitize_for_log(&deg.state_key),
            source_schemes = %join_schemes(deg.source_schemes.as_slice()),
            reason = deg.reason,
            artifact_count = deg.artifact_count,
            repair_attempted = deg.repair_attempted,
            repair_succeeded = deg.repair_succeeded,
            learned = deg.learned,
            repair_count,
            "{REPLAY_DEGRADE_EVENT}",
        );
    }
}

/// Join replay scheme tokens into a stable, comma-separated closed-set
/// string for the degradation WARN's `source_schemes` field.
fn join_schemes(schemes: &[ReplayScheme]) -> String {
    schemes
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// Set `meta.calib_estimated_tokens` to the estimate of `attempt_req` as it
/// stands now.
///
/// Message shaping calls this once per target, above the retry loop. A
/// reactive repair -- dropping a rejected envelope field, stripping a rejected
/// artifact -- then makes the dispatched payload smaller than that stamp
/// describes, while the provider's reported prompt total reflects the smaller
/// payload. Left uncorrected the evidence ratio comes out too low, and a low
/// correction factor shrinks a corrected estimate until the window gate admits
/// requests the static estimate had correctly judged too large.
///
/// The shared stamp entry point, for the first stamp and for the repairs that
/// re-stamp. Nothing enforces the re-stamp: a payload change after the first
/// stamp that does not call this leaves the estimate describing the older body.
pub(super) fn restamp_calibration_estimate(attempt_req: &ChatRequest, meta: &mut DispatchMeta) {
    meta.calib_estimated_tokens = Some(estimate_total_tokens(attempt_req));
}

/// Strip the lane-rejected reasoning artifacts off a per-attempt request AND
/// bring the calibration estimate back in line with the payload that will
/// actually go upstream. THE dispatch-path entry point for the strip: every
/// site that mutates a live `attempt_req` goes through here.
///
/// The re-stamp goes through the shared
/// `restamp_calibration_estimate`, which every dispatch-path payload
/// mutation uses and whose doc carries why an uncorrected stamp biases the
/// calibration evidence. A strip here is either proactive (a resident
/// negative or a peer probe) or on-retry (the strip repair); both shrink the
/// dispatched payload, so both re-stamp.
///
/// The re-estimate runs ONLY when the strip actually removed something, so
/// the overwhelming majority of dispatches -- which carry no artifact the
/// lane rejects -- pay no extra serialization. Taking `meta` as a required
/// parameter is deliberate: a future strip site cannot be added on this path
/// without deciding what happens to the estimate.
pub(super) fn strip_replay_artifacts_recalibrating(
    attempt_req: &mut ChatRequest,
    lane: ReplayScheme,
    meta: &mut DispatchMeta,
) -> bool {
    let removed_ids = replay_strip_ids(attempt_req, |detail| is_removable(detail, lane));
    if !strip_replay_artifacts(attempt_req, lane) {
        return false;
    }
    declare_replay_strip(attempt_req, &removed_ids);
    restamp_calibration_estimate(attempt_req, meta);
    true
}

/// Take every piece of reasoning the lane is sent off a per-attempt request,
/// on the terms of [`strip_replay_artifacts_recalibrating`]. Returns what was
/// removed.
pub(super) fn strip_sent_reasoning_recalibrating(
    attempt_req: &mut ChatRequest,
    lane: ReplayScheme,
    meta: &mut DispatchMeta,
) -> RemovedReasoning {
    let removed_ids = replay_strip_ids(attempt_req, |detail| {
        is_replayed_format(detail.format.as_deref(), lane)
    });
    let mut removed = RemovedReasoning::default();
    for message in Arc::make_mut(&mut attempt_req.messages) {
        remove_replayed_reasoning(message, lane, &mut removed);
    }
    declare_replay_strip(attempt_req, &removed_ids);
    restamp_calibration_estimate(attempt_req, meta);
    removed
}

/// Remove the replayed reasoning artifacts the target lane's replay validator
/// would reject, WITHOUT touching the calibration estimate.
///
/// Private to this module by design: the wrapper above is the only reachable
/// entry point from the dispatch path. A strip that runs after the estimate
/// stamp leaves the stored estimate describing a payload that was never sent,
/// so no call site may take the raw strip and skip the re-stamp.
///
/// Lane-parameterized: `lane` is the [`ReplayScheme`] of the target the
/// request is about to be dispatched to. Each assistant-turn
/// `reasoning_details` entry is judged by `is_replayable(scheme_of(entry
/// format), lane)`:
///
/// - [`Replayability::Carry`] -- proven portable onto this lane; kept.
/// - [`Replayability::Strip`] -- proven rejected; removed.
/// - [`Replayability::Gray`] -- not established; removed here because this
///   surface exists to build the already-tried-and-rejected variant, where an
///   unproven artifact is exactly what the lane objected to. The optimistic
///   carry-once path runs before this and is unaffected.
///
/// The legacy plaintext `reasoning` field is NEVER touched: it is text a
/// client may render, not an artifact any replay validator inspects.
///
/// Returns true when at least one artifact was removed. Untouched messages
/// keep their exact position and every other field byte-for-byte -- nothing is
/// reordered or rebuilt -- so upstream prompt-cache affinity survives.
fn strip_replay_artifacts(req: &mut ChatRequest, lane: ReplayScheme) -> bool {
    let has_removable = req.messages.iter().any(|message| {
        message
            .reasoning_details
            .iter()
            .any(|detail| is_removable(detail, lane))
    });
    if !has_removable {
        return false;
    }
    for message in Arc::make_mut(&mut req.messages) {
        message
            .reasoning_details
            .retain(|detail| !is_removable(detail, lane));
    }
    true
}

/// Whether one reasoning detail must be dropped before dispatch onto a lane
/// of scheme `lane`.
fn is_removable(detail: &ReasoningDetail, lane: ReplayScheme) -> bool {
    matches!(
        is_replayable(scheme_of(detail.format.as_deref()), lane),
        Replayability::Strip | Replayability::Gray
    )
}

impl Router {
    /// Whether an effective failure class is the proven reasoning-replay
    /// rejection this arm repairs.
    pub(super) fn is_replay_rejection_class(class: &FailureClass) -> bool {
        matches!(
            class,
            FailureClass::FeatureUnsupported { capability } if capability == REASONING_REPLAY
        )
    }

    /// Claim the carry slot for every non-portable artifact scheme the
    /// request carries toward `target`'s lane. See the module docs for the
    /// admit / proactive-strip split. When any pair is acting-negative or
    /// already under a peer probe, `attempt_req` is stripped of them in place
    /// and the calibration estimate re-stamped to match.
    ///
    /// Reasoning the lane accepts claims nothing, and neither does any with
    /// capability learning off: the plan then holds no guard, the carry goes
    /// out as sent, the immediate strip repair stays available, and settlement
    /// neither commits nor clears. `None` when the lane is unestablished or
    /// the request carries nothing it could refuse.
    pub(super) fn plan_replay_carry<'a>(
        &'a self,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        now: Instant,
    ) -> Option<ReplayCarryPlan<'a>> {
        let lane = target.provider.as_ref()?.replay_lane();
        if lane == ReplayScheme::Gray {
            return None;
        }
        let claimed = self.claim_replay_pairs(target, lane, attempt_req, meta, now);
        ReplayCarryPlan::of(attempt_req, lane, claimed)
    }

    /// The guards of every non-portable scheme `attempt_req` carries toward
    /// `lane`, or `None` when they may not ride: `attempt_req` was stripped of
    /// them, or this Router was superseded.
    fn claim_replay_pairs<'a>(
        &'a self,
        target: &DispatchTarget,
        lane: ReplayScheme,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        now: Instant,
    ) -> Option<Vec<ReplayProbeGuard<'a>>> {
        let learned_lane = target.learned_lane.as_ref()?;
        let schemes = nonportable_schemes(attempt_req, lane);
        let Some(admission) = self.learning_admission() else {
            // Learning off: learned state is neither read nor claimed, so no
            // proactive strip and no guard to commit or clear.
            return Some(Vec::new());
        };
        let provider_kind = target.provider_kind.unwrap_or("");
        let mut guards: Vec<ReplayProbeGuard<'a>> = Vec::with_capacity(schemes.len());
        for &scheme in &schemes {
            let key = ReplayLearnKey::new(learned_lane, provider_kind, scheme);
            match self
                .learned_replay()
                .admit_provisional_as(&key, admission, now)
            {
                crate::learned_replay::ReplayAdmission::Admitted(guard) => guards.push(guard),
                crate::learned_replay::ReplayAdmission::Acting
                | crate::learned_replay::ReplayAdmission::Carried => {
                    // Acting negative or peer probe: carry nothing. Dropping
                    // the guards already taken releases their slots without
                    // learning, then strip proactively before dispatch.
                    drop(guards);
                    strip_replay_artifacts_recalibrating(attempt_req, lane, meta);
                    return None;
                }
                crate::learned_replay::ReplayAdmission::Stale => {
                    // This Router has been superseded. Its read tells us nothing
                    // about the live lane, so it must NOT strip on the
                    // replacement generation's state -- carry nothing and leave
                    // the request as the client sent it.
                    drop(guards);
                    tracing::debug!(
                        event = "replay_admission_stale",
                        state_key = %learned_lane.for_log(),
                        "reasoning-replay admission refused: this router predates the \
                         live capability generation"
                    );
                    return None;
                }
            }
        }
        Some(guards)
    }
}

/// Which of a request's replay-degradation records a walk settles: the
/// position the recorder pushed it at. Records are only ever appended, so a
/// handle stays valid for the whole request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReplayRepairHandle(usize);

/// Append the record of one strip-repair that fired, returning the handle the
/// walk settles THIS record through, so a later repair elsewhere in the walk
/// cannot take its outcome.
pub(super) fn record_replay_repair(
    meta: &mut DispatchMeta,
    degradation: ReplayDegradation,
) -> ReplayRepairHandle {
    let handle = ReplayRepairHandle(meta.replay_degradations.len());
    meta.replay_degradations.push(degradation);
    handle
}

/// Record that the stripped re-dispatch behind `repair` succeeded, and whether
/// that outcome persisted the negative.
pub(super) fn settle_replay_repair(
    meta: &mut DispatchMeta,
    repair: ReplayRepairHandle,
    learned: bool,
) {
    if let Some(record) = meta.replay_degradations.get_mut(repair.0) {
        record.repair_succeeded = true;
        record.learned = learned;
    }
}

/// Count the carried reasoning artifacts the lane's validator does not prove
/// portable (proven-incompatible or unestablished) -- the classifier's
/// gray-artifact signal.
fn nonportable_count(req: &ChatRequest, lane: ReplayScheme) -> usize {
    req.messages
        .iter()
        .flat_map(|message| message.reasoning_details.iter())
        .filter(|detail| !is_portable(detail.format.as_deref(), lane))
        .count()
}

/// The distinct schemes of the carried non-portable artifacts, in
/// first-seen order -- one learned pair per scheme.
fn nonportable_schemes(req: &ChatRequest, lane: ReplayScheme) -> Vec<ReplayScheme> {
    let mut out: Vec<ReplayScheme> = Vec::new();
    for message in req.messages.iter() {
        for detail in &message.reasoning_details {
            let scheme = scheme_of(detail.format.as_deref());
            if !is_portable(detail.format.as_deref(), lane) && !out.contains(&scheme) {
                out.push(scheme);
            }
        }
    }
    out
}

fn is_portable(format: Option<&str>, lane: ReplayScheme) -> bool {
    matches!(is_replayable(scheme_of(format), lane), Replayability::Carry)
}

/// A body-free rebuild of a classified reasoning-replay rejection, or
/// `None` when the class is anything else (leaving the original error
/// untouched -- no clone on the common path). The upstream body of a
/// replay rejection is a rejection envelope that can echo a reasoning
/// artifact fragment, and the generic retry/fallback logs below
/// debug-render the `Error`. The rebuilt `Upstream` keeps the status, the
/// already-structured classifier tokens, the upstream request id, the typed
/// reason and the scope row every downstream consumer reads, dropping ONLY
/// the body, its parse and any client detail.
pub(super) fn replay_rejection_body_free(
    err: &Error,
    class: &FailureClass,
    provider: &str,
) -> Option<Error> {
    if !Router::is_replay_rejection_class(class) {
        return None;
    }
    let facts = upstream_facts(err);
    Some(
        Error::upstream_full(
            provider,
            facts.status.unwrap_or(0),
            "",
            None,
            facts.upstream_type.map(str::to_string),
            facts.upstream_code.map(str::to_string),
        )
        .with_upstream_request_id(err.upstream_request_id().map(str::to_string))
        .with_upstream_reason(err.upstream_reason())
        .with_scope_row(err.scope_row()),
    )
}

#[cfg(test)]
#[cfg(feature = "openai-responses")]
#[path = "replay_repair_tests.rs"]
mod replay_repair_tests;

#[cfg(test)]
#[path = "replay_strip_tests.rs"]
mod replay_strip_tests;

#[cfg(test)]
#[cfg(feature = "openai-responses")]
#[path = "replay_strip_calibration_tests.rs"]
mod replay_strip_calibration_tests;

#[cfg(test)]
#[cfg(feature = "openai-responses")]
#[path = "replay_learning_switch_tests.rs"]
mod replay_learning_switch_tests;
