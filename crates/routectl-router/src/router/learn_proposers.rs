//! The learner proposers the engine arbitrates between. Each is a thin
//! reading of one existing resolver over a [`RejectionInput`]; none mutates,
//! draws budget, or touches a registry. The order they are consulted in lives
//! in [`super::learn_engine::ARBITRATION_ORDER`], not here.

use routectl_core::capability::SignalTier;
use routectl_core::sanitize_for_log;
use routectl_core::wire_check::RejectionProvenance;

use crate::capability_matcher::resolve_requested_capability;
use crate::capability_strip::strippable_keys;

use super::Router;
use super::class_observe::upstream_facts;
use super::field_repair::{class_can_name_a_field, rejected_field};
use super::learn_engine::{Proposal, Proposer, RejectionInput, RejectionSite, RemovedTools};
use super::rejection_parser::{refused_member, rejected_beta_flags};
use super::replay_repair::replay_rejection_body_free;
use super::tool_change_repair::is_tool_changes_rejection;

/// Proposes the reasoning-replay strip when the attempt carried replay
/// artifacts and the classified failure is the proven replay
/// rejection.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReplayProposer;

impl Proposer for ReplayProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Option<Proposal> {
        (input.replay_carried && Router::is_replay_rejection_class(&input.class.class))
            .then_some(Proposal::ReplayStrip)
    }
}

/// Proposes an edit of the closed-table row the rejection names, read from
/// the NATIVE class through the field-rejection parser.
#[derive(Clone, Copy, Debug)]
pub(super) struct FieldRowProposer;

impl Proposer for FieldRowProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Option<Proposal> {
        let named = rejected_field(
            input.table,
            input.native_class,
            input.err,
            input.target.provider_kind.unwrap_or(""),
            input.target.egress_kind,
            RejectionSite::sent_effort_of(input.site.as_ref()),
        )
        .filter(|named| RejectionSite::admits(input.site.as_ref(), named))?;
        Some(Proposal::FieldRow {
            row: named.row,
            kind: named.kind,
            tier: named.tier,
            value: named.value,
            echoed_limit: named.echoed_limit,
        })
    }
}

/// Proposes removing a client member no closed-table row names, when the
/// rejection refuses that member by a grounded template, self-identifyingly,
/// and the attempt's settlement attributes it to the client: the member sits
/// at the named path in the body that went out, unchanged from what the
/// client sent, on a fidelity lane. A member the capability strip owns stays
/// the strip's.
///
/// Every refusal here leaves the rejection to the slots after it, so a
/// rejection this arm cannot attribute reaches the client as the upstream
/// sent it.
#[derive(Clone, Copy, Debug)]
pub(super) struct CarriedMemberProposer;

impl Proposer for CarriedMemberProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Option<Proposal> {
        let site = input.site.as_ref()?;
        let attributed =
            site.provenance == RejectionProvenance::ClientUnchanged && site.in_egress == Some(true);
        if !attributed || FieldRowProposer.propose(input).is_some() {
            return None;
        }
        let provider_kind = input.target.provider_kind?;
        if !class_can_name_a_field(input.native_class, provider_kind) {
            return None;
        }
        let path = refused_member(
            provider_kind,
            input.target.egress_kind,
            upstream_facts(input.err).status?,
            input.err.parsed_body(),
        )?;
        let leaf = path.segments().last()?;
        if strippable_keys().any(|owned| owned == leaf) {
            return None;
        }
        Some(Proposal::CarriedMember {
            path,
            tier: SignalTier::SelfIdentifying,
        })
    }
}

/// Proposes withholding the `anthropic-beta` flags a beta rejection names,
/// when every named flag is removable from this attempt.
///
/// A flag is removable only when the client sent it (read from the client's
/// request, not the attempt's operator-merged set), the attempt did not
/// already withhold it, and the attempt's beta assembly lists it in neither
/// the floor nor the body-implied set: the egress re-adds both after any
/// withhold, so a retry without them would ship the same flag again. An
/// attempt with no recorded assembly has nothing removable. A
/// forwarded-credential target ships the client's set untouched, so a
/// withhold there changes nothing. One unremovable flag refuses the whole
/// proposal: a retry still carrying it draws the same rejection.
#[derive(Clone, Copy, Debug)]
pub(super) struct BetaProposer;

impl Proposer for BetaProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Option<Proposal> {
        let provider_kind = input.target.provider_kind?;
        let facts = upstream_facts(input.err);
        let flags = rejected_beta_flags(
            provider_kind,
            facts.status?,
            facts.upstream_type,
            input.err.parsed_body(),
        )?;
        let refusal = if input.target.use_forwarded_credential {
            Some("forwarded credential")
        } else if let Some(assembly) = input.beta_assembly {
            flags.iter().find_map(|flag| {
                let listed = |set: &[String]| set.iter().any(|f| f == flag);
                if !input.client_betas.iter().any(|sent| sent.trim() == flag) {
                    Some("not a client flag")
                } else if listed(input.withheld_betas) {
                    Some("already withheld")
                } else if listed(assembly.floor()) {
                    Some("beta floor")
                } else if listed(assembly.body_implied()) {
                    Some("body-implied")
                } else {
                    None
                }
            })
        } else {
            Some("no beta assembly recorded")
        };
        if let Some(reason) = refusal {
            tracing::debug!(
                state_key = %sanitize_for_log(&input.target.state_key),
                count = flags.len(),
                reason,
                "named beta rejection not repairable",
            );
            return None;
        }
        Some(Proposal::Beta { flags })
    }
}

/// Proposes re-sending the attempt without the tools the rejection refuses.
///
/// Its tool-change blocks, when the rejection is the exact Bedrock refusal of
/// them and the attempt carried them: a request without the blocks draws no
/// proposal, whatever the upstream said. Its hosted web search tools, when the
/// generic resolver lays the rejection to one the turn runs without.
#[derive(Clone, Copy, Debug)]
pub(super) struct ToolChangeProposer;

impl Proposer for ToolChangeProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Option<Proposal> {
        let provider_kind = input.target.provider_kind?;
        if input.carries_tool_changes && is_tool_changes_rejection(provider_kind, input.err) {
            return Some(Proposal::ToolRemoval(RemovedTools::Changes));
        }
        if input.optional_search.is_empty() {
            return None;
        }
        match CapabilityProposer.propose(input)? {
            Proposal::Capability((key, _, _)) if input.optional_search.contains(&key) => {
                Some(Proposal::ToolRemoval(RemovedTools::Search(key)))
            }
            _ => None,
        }
    }
}

/// Proposes a generic capability negative for the capability the resolver
/// attributes the rejection to.
///
/// Resolves against the error the generic learner is handed: a replay
/// rejection's body-free rebuild, so a body the walk has already discarded
/// cannot attribute a capability.
#[derive(Clone, Copy, Debug)]
pub(super) struct CapabilityProposer;

impl Proposer for CapabilityProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Option<Proposal> {
        let provider_kind = input.target.provider_kind?;
        let body_free =
            replay_rejection_body_free(input.err, &input.class.class, &input.target.provider_name);
        let err = body_free.as_ref().unwrap_or(input.err);
        resolve_requested_capability(provider_kind, err, input.class).map(Proposal::Capability)
    }
}
