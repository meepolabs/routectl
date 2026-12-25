//! What a learned `field:` refusal does to later requests on its lane, for the
//! surfaces that show one without a request in hand.
//!
//! [`blocked_reason`] is the lane-level reading of the gates pre-flight clears
//! before it repairs a request. The fidelity status row and [`FieldAnswer`] both
//! ask it, and it is built from the pieces the planner itself calls: the
//! attributability decision, the lane's row view, the confirmations that back an
//! incarnation, the class gate and the stored edit.
//!
//! What only a request decides is not answered here: a replacement value that is
//! refused too, a limit already within the learned one, a needed feature the
//! lane also refused, or a retest that sends the field as asked. An answer says
//! what normally happens.

use std::collections::BTreeMap;
use std::time::Instant;

use crate::config::Config;
use crate::field_capability::capability_key_is_field_verdict;
use crate::field_verdict::FieldVerdictKey;
use crate::field_verdict_value::VerdictValue;
use crate::learned_capability::LearnedRegistryEntry;
use crate::state_key::StateKey;

use super::Router;
use super::fidelity_status::PreflightBlockedReason;
use super::field_preflight::stored_edit;
use super::field_repair::{
    AttributableLane, ClassRefusal, FieldRepairTable, attributable_field_lane,
    carried_member_path_of_capability_key, repairable_field_lane,
    transform_class_of_capability_key,
};

/// What an acting learned refusal of a request field normally does to a later
/// request that carries the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldAnswer {
    /// The field is removed or changed and the target keeps its place.
    Adjust,
    /// The target is tried after the others in its chain.
    MoveTarget,
    /// Neither: the target keeps its place and gets the field as asked.
    SendAsAsked,
}

/// The [`FieldAnswer`] of each resident field refusal, by lane and capability
/// key.
#[derive(Debug, Clone, Default)]
pub struct LearnedFieldAnswers(BTreeMap<(String, String), FieldAnswer>);

impl LearnedFieldAnswers {
    /// The answers a router started on a ledger holding `entries` would give:
    /// a start seeds every replayed refusal as confirmed as often as it was
    /// observed, suspends none, and begins with a healthy writer.
    #[must_use]
    pub fn at_start(config: &Config, entries: &[LearnedRegistryEntry]) -> Self {
        Self::collect(entries, |lane, entry| {
            let gates = FieldGates {
                config,
                table: FieldRepairTable::default(),
                lane,
                capability_key: &entry.feature_key,
                is_masked: false,
                writes_durable: true,
                is_suspended: false,
                confirmations: Some(entry.observations),
                admits_prefix_impact: super::field_preflight::PREFIX_IMPACT_ADMITTED,
            };
            answer(&gates, entry.value)
        })
    }

    /// The answer for `capability_key` on `lane`; `None` for a key that is no
    /// resident field refusal.
    #[must_use]
    pub fn get(&self, lane: &str, capability_key: &str) -> Option<FieldAnswer> {
        self.0
            .get(&(lane.to_string(), capability_key.to_string()))
            .copied()
    }

    fn collect(
        entries: &[LearnedRegistryEntry],
        answer_of: impl Fn(&StateKey, &LearnedRegistryEntry) -> FieldAnswer,
    ) -> Self {
        Self(
            entries
                .iter()
                .filter(|entry| capability_key_is_field_verdict(&entry.feature_key))
                .filter_map(|entry| {
                    let lane = StateKey::parse(&entry.state_key)?;
                    Some((
                        (entry.state_key.clone(), entry.feature_key.clone()),
                        answer_of(&lane, entry),
                    ))
                })
                .collect(),
        )
    }
}

impl Router {
    /// The answer of each field refusal in `entries`, a snapshot of this
    /// router's registry read before `now`, against its live state.
    ///
    /// Takes the registry's lock once for all entries and mutates nothing, so a
    /// polled surface may call it. An operator override is not read: it can
    /// differ per nickname, and the precedence resolution applies it above the
    /// learned tier.
    #[must_use]
    pub fn learned_field_answers(
        &self,
        entries: &[LearnedRegistryEntry],
        now: Instant,
    ) -> LearnedFieldAnswers {
        let acting = self
            .learned_capabilities
            .field_acting_incarnations(now, |state_key| {
                self.provider_kind_for_state_key(state_key)
            });
        let writes_durable = self.capability_writes_durable();
        LearnedFieldAnswers::collect(entries, |lane, entry| {
            let key = FieldVerdictKey::from_capability_key(
                lane.clone(),
                entry.feature_key.clone(),
                self.provider_kind_for_state_key(&entry.state_key)
                    .to_string(),
            );
            let snapshot = self.field_verdicts().canaries().snapshot(&key);
            let incarnation = acting
                .get(&(entry.state_key.clone(), entry.feature_key.clone()))
                .copied();
            let gates = FieldGates {
                config: &self.config,
                table: self.field_repair_table(),
                lane,
                capability_key: &entry.feature_key,
                is_masked: false,
                writes_durable,
                is_suspended: snapshot.is_some_and(|s| s.preflight_suspended),
                confirmations: incarnation
                    .and_then(|incarnation| snapshot?.confirmations_backing(incarnation)),
                admits_prefix_impact: self.prefix_impact_admitted(),
            };
            let value = incarnation
                .and_then(|incarnation| self.field_verdicts().verdict_value(&key, incarnation));
            answer(&gates, value)
        })
    }
}

/// What the lane-level gates of one resident verdict are decided from.
pub(super) struct FieldGates<'a> {
    pub(super) config: &'a Config,
    /// The router's unscoped table; the lane's own view is taken from it.
    pub(super) table: FieldRepairTable,
    pub(super) lane: &'a StateKey,
    pub(super) capability_key: &'a str,
    /// Whether an operator override forces the capability supported.
    pub(super) is_masked: bool,
    /// Whether durable capability persistence can be guaranteed.
    pub(super) writes_durable: bool,
    /// Whether a disproving canary suspended the verdict.
    pub(super) is_suspended: bool,
    /// The acknowledged confirmations behind the acting incarnation; `None`
    /// when the verdict does not act or none backs that incarnation.
    pub(super) confirmations: Option<u32>,
    pub(super) admits_prefix_impact: bool,
}

/// Why pre-flight does not act on the verdict `gates` describes, or `None`
/// when nothing blocks it.
///
/// Ordered to match the planner's gate order. A suspension is reported with
/// its own token after the config, lane, and override gates; the planner folds
/// that state into not-eligible because its dispatch decision is the same, but
/// the status surface separates it because the operator action differs.
pub(super) fn blocked_reason(gates: &FieldGates<'_>) -> Option<PreflightBlockedReason> {
    // CONFIG-LEVEL gates, in the planner's own order. These outrank every
    // per-key check because they refuse the LANE, or the row on that lane,
    // not the verdict's evidence. A verdict here is real but can never fire.
    if !gates.config.capability.enabled {
        return Some(PreflightBlockedReason::CapabilityDisabled);
    }
    let class = transform_class_of_capability_key(gates.table, gates.capability_key);
    if !lane_supports_preflight(gates, class.is_some()) {
        return Some(PreflightBlockedReason::UnsupportedLane);
    }
    // The operator MASK, after the lane gates: the mask is about a specific
    // capability on a supported lane, not about a lane the stage would refuse
    // regardless.
    if gates.is_masked {
        return Some(PreflightBlockedReason::MaskedByOverride);
    }
    // PERSISTENCE, in the planner's own order: after the operator mask (which
    // is the operative reason at any writer health -- a healthy writer would
    // not change a masked row's fate) and ahead of every evidence gate (it is
    // not a verdict gate, so reporting a confirmation shortfall here would send
    // an operator looking for evidence that would never help).
    if !gates.writes_durable {
        return Some(PreflightBlockedReason::CapabilityWriterUnhealthy);
    }
    if gates.is_suspended {
        return Some(PreflightBlockedReason::CanarySuspended);
    }
    // A class this build does not carry is UNACTIONABLE, so it is blocked, not
    // unblocked: `None` would report a verdict nothing can act on as one that is
    // rewriting traffic. Not-eligible rather than below-quorum, because there is
    // no quorum for it to be short of.
    let (Some(confirmations), Some(class)) = (gates.confirmations, class) else {
        return Some(PreflightBlockedReason::NotEligible);
    };
    if confirmations < crate::field_verdict::MINIMUM_CONFIRMATIONS {
        return Some(PreflightBlockedReason::NotEligible);
    }
    match class.gate(confirmations, gates.admits_prefix_impact) {
        Ok(()) => None,
        Err(ClassRefusal::BelowQuorum) => Some(PreflightBlockedReason::BelowQuorum),
        Err(ClassRefusal::NoTargetOptIn) => Some(PreflightBlockedReason::NoTargetOptIn),
    }
}

/// Whether the lane this verdict's target sits on is one the pre-flight planner
/// acts on at all, for this verdict's row.
///
/// Reads only the shared attributability decision
/// (`field_repair::attributable_field_lane`) that `plan_field_preflight`
/// reads once per target: the entry exists, is of a kind field repair
/// admits, and carries an attributable base URL (not a forwarded
/// credential, a local hop, or none). The capability kill switch is not
/// read here; the caller checks it first and reports its own reason.
///
/// An attributable lane then also has to carry the row in its view
/// ([`lane_view_carries`]). A key this build's table has no row for
/// (`is_known` is false) skips that check: there is no row to place in or out
/// of a view, and the class gate reports it as not eligible.
fn lane_supports_preflight(gates: &FieldGates<'_>, is_known: bool) -> bool {
    attributable_field_lane(
        gates.config,
        gates.lane.provider_entry(),
        forwards_credential(gates),
    )
    .is_some_and(|lane| !is_known || lane_view_carries(gates, &lane))
}

/// Whether the lane's entry sends the client's own credential. A status read
/// has no `DispatchTarget`, so the fact is read off the operator's entry through
/// the same accessor the chain derives `DispatchTarget::use_forwarded_credential`
/// from, which keeps the two from disagreeing about the same provider.
fn forwards_credential(gates: &FieldGates<'_>) -> bool {
    gates
        .config
        .providers
        .get(gates.lane.provider_entry())
        .is_some_and(|entry| entry.forwarded_base_url().is_some())
}

/// Whether the row view pre-flight reads for `lane` carries the verdict's row.
///
/// The view comes from the same `for_lane` accessor, with the same entry
/// kind and egress, that the planner reads for an attributable target, so
/// a row the planner never considers on this lane is never reported as
/// waiting on evidence there. A carried-member key has no row and no view:
/// the planner considers it on the lane that learned it.
fn lane_view_carries(gates: &FieldGates<'_>, lane: &AttributableLane<'_>) -> bool {
    let view = gates.table.for_lane(lane.provider_kind, Some(lane.egress));
    view.names_row(gates.capability_key).is_some()
        || carried_member_path_of_capability_key(view, gates.capability_key).is_some()
}

/// The answer for the verdict `gates` describes, with `value` stored for its
/// acting incarnation.
///
/// The unscoped table is the vocabulary a request's field keys are read from, so
/// a key outside it never orders a chain: its field is repaired before sending
/// or after a refusal, wherever this build repairs the lane at all.
fn answer(gates: &FieldGates<'_>, value: Option<VerdictValue>) -> FieldAnswer {
    let Some(row) = gates.table.names_row(gates.capability_key) else {
        let is_repaired = repairable_field_lane(
            gates.config,
            gates.lane.provider_entry(),
            forwards_credential(gates),
        )
        .is_some_and(|lane| lane_view_carries(gates, &lane));
        return if is_repaired {
            FieldAnswer::Adjust
        } else {
            FieldAnswer::SendAsAsked
        };
    };
    if blocked_reason(gates).is_none() && stored_edit(row, value).is_ok() {
        FieldAnswer::Adjust
    } else {
        FieldAnswer::MoveTarget
    }
}
