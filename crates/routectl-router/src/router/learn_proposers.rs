//! The learner proposers the engine arbitrates between. Each is a thin
//! reading of one existing resolver over a [`RejectionInput`]; none mutates,
//! draws budget, or touches a registry. The order they are consulted in lives
//! in [`super::learn_engine::ARBITRATION_ORDER`], not here.

use routectl_core::capability::SignalTier;
use routectl_core::failure_class::FailureClass;
use routectl_core::wire_check::RejectionProvenance;
use routectl_core::{ChatRequest, Error, sanitize_for_log};

use crate::capability_matcher::resolve_requested_capability;
use crate::capability_strip::strippable_keys;

use super::class_observe::upstream_facts;
use super::edit_declare::fidelity_dialect;
use super::field_repair::{MemberOwner, carries_member, class_can_name_a_field, rejected_field};
use super::learn_engine::{
    LeftOut, Proposal, Proposer, Reading, RejectionInput, RejectionSite, SentEffort,
};
use super::rejection_parser::{
    FieldIdentity, LocalizedField, REJECTION_STATUSES, RawPath, localized_field, refused_member,
    rejected_beta_flags,
};
use super::replay_repair::replay_rejection_body_free;
use super::search_repair::names_a_search_key;
use super::tool_change_repair::is_tool_changes_rejection;
use super::{DispatchTarget, Router};

/// Proposes the reasoning-replay strip when the attempt carried replay
/// artifacts and the classified failure is the proven replay
/// rejection.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReplayProposer;

impl Proposer for ReplayProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        if !Router::is_replay_rejection_class(&input.class.class) {
            Reading::NotMine
        } else if input.replay_carried {
            Reading::Proposes(Proposal::ReplayStrip)
        } else {
            Reading::Recognized
        }
    }
}

/// Proposes an edit of the closed-table row the rejection names, read from
/// the NATIVE class through the field-rejection parser. It also owns every
/// other rejection that names a field with certainty, row or not, except at
/// the places a hosted web search puts something ([`may_name_the_search`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct FieldRowProposer;

impl Proposer for FieldRowProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        let Some(named) = rejected_field(
            input.table,
            input.native_class,
            input.err,
            input.target.provider_kind.unwrap_or(""),
            input.target.egress_kind,
            RejectionSite::sent_effort_of(input.site.as_ref()),
        ) else {
            return if names_another_field(input) {
                Reading::Recognized
            } else {
                Reading::NotMine
            };
        };
        if !RejectionSite::admits(input.site.as_ref(), &named) {
            return Reading::Recognized;
        }
        Reading::Proposes(Proposal::FieldRow {
            row: named.row,
            kind: named.kind,
            tier: named.tier,
            value: named.value,
            echoed_limit: named.echoed_limit,
        })
    }
}

/// Whether the rejection names, with certainty, a field that has nothing to do
/// with a web search, a "none" or the search results the body sent. An
/// `include` the client or the operator wrote stays on a retry without the
/// search, so any refusal of it is one.
fn names_another_field(input: &RejectionInput<'_>) -> bool {
    let provider_kind = input.target.provider_kind.unwrap_or("");
    let may_name_an_optional_part = may_name_the_search(input)
        || (sent_off(input) && names_the_effort(input))
        || (input.sends_search_results && may_name_a_search_result(input));
    class_can_name_a_field(input.native_class, provider_kind)
        && !may_name_an_optional_part
        && (named_root(input).as_deref() == Some(INCLUDE)
            || localized(input).is_some_and(|field| field.tier == SignalTier::SelfIdentifying))
}

/// The request member an openai-responses search adds an entry to.
const INCLUDE: &str = "include";

/// The openai-responses request member a client's limit on searches is sent as.
const SEARCH_LIMIT: &str = "max_tool_calls";

/// Whether the rejection names a place where a hosted web search puts
/// something: where a request declares or chooses its tools, the `include`
/// entry routectl added for the search, or the limit it wrote for one.
fn may_name_the_search(input: &RejectionInput<'_>) -> bool {
    match named_root(input).as_deref() {
        Some("tools" | "tool_choice") => true,
        Some(INCLUDE) => {
            let site = input.site.as_ref();
            site.is_some_and(|site| site.search_added_include)
        }
        Some(SEARCH_LIMIT) => input.site.as_ref().is_some_and(|site| {
            site.in_egress == Some(true)
                && site.provenance != RejectionProvenance::ClientUnchanged
                && site.config.is_none()
        }),
        _ => false,
    }
}

/// Whether the body that went out states an effort of "none", which only an
/// OpenAI-format body does.
fn sent_off(input: &RejectionInput<'_>) -> bool {
    RejectionSite::sent_effort_of(input.site.as_ref()) == SentEffort::Off
}

/// The places a rejection may name the effort by: its canonical path, the member
/// of either OpenAI-format body, and the object that holds only the effort beside
/// a "none".
const EFFORT_PLACES: [&[&str]; 4] = [
    &["output_config", "effort"],
    &["reasoning_effort"],
    &["reasoning", "effort"],
    &["reasoning"],
];

/// Whether the rejection names one of [`EFFORT_PLACES`], in its message or its
/// `error.param`, certain or not.
fn names_the_effort(input: &RejectionInput<'_>) -> bool {
    let named = localized(input).map(|field| field.identity).or_else(|| {
        let param = input.err.parsed_body()?.error_param()?;
        Some(FieldIdentity::folded(param.split('.')))
    });
    named.is_some_and(|named| {
        EFFORT_PLACES
            .iter()
            .any(|place| named == FieldIdentity::folded(place.iter().copied()))
    })
}

/// What Converse and the model behind it call a tool result and a search result.
const TOOL_RESULT_NAMES: [&str; 4] = ["toolResult", "tool_result", "searchResult", "search_result"];

/// Whether the rejection may be about a search result in a tool result: it names
/// no place, one of those, or a turn or a block without saying which kind.
fn may_name_a_search_result(input: &RejectionInput<'_>) -> bool {
    let Some(field) = localized(input) else {
        return named_root(input).is_none();
    };
    let mut names = field.identity.segments();
    names.next() == Some("messages")
        && names
            .find(|name| *name != "content")
            .is_none_or(|kind| TOOL_RESULT_NAMES.contains(&kind))
}

/// The top-level member the rejection names, in its message or its
/// `error.param`, certain or not.
fn named_root(input: &RejectionInput<'_>) -> Option<String> {
    if let Some(field) = localized(input) {
        return field.identity.root().map(str::to_string);
    }
    let param = input.err.parsed_body()?.error_param()?;
    let root = param.split(['.', '[']).next();
    root.filter(|root| !root.is_empty()).map(str::to_string)
}

fn localized(input: &RejectionInput<'_>) -> Option<LocalizedField> {
    let status = upstream_facts(input.err).status?;
    let parsed = input.err.parsed_body();
    localized_field(
        input.target.provider_kind?,
        input.target.egress_kind,
        status,
        parsed,
    )
}

/// Proposes removing a client member no closed-table row names, when the
/// rejection refuses that member by a grounded template, self-identifyingly,
/// and the attempt's settlement attributes it to the client or to the config:
/// the member sits at the named path in the body that went out, unchanged from
/// what the client sent, on a fidelity lane, or as the operator's
/// `payload_extras` set it, on any lane. A client's member no carrier holds (one
/// of a web search tool, a typed one) is not this arm's to remove. A member the
/// capability strip owns stays the strip's.
///
/// Every refusal here leaves the rejection to the slots after it, so a
/// rejection this arm cannot attribute reaches the client as the upstream
/// sent it.
#[derive(Clone, Copy, Debug)]
pub(super) struct CarriedMemberProposer;

impl Proposer for CarriedMemberProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        let Some((path, owner)) = refused_client_member(input) else {
            return Reading::NotMine;
        };
        if path
            .segments()
            .last()
            .is_none_or(|leaf| strippable_keys().any(|owned| owned == leaf))
        {
            return Reading::Recognized;
        }
        Reading::Proposes(Proposal::CarriedMember {
            path,
            owner,
            tier: SignalTier::SelfIdentifying,
        })
    }
}

/// The member of the client's or of the config the rejection refuses, unless a
/// closed-table row is proposed for it. A config setting is one only where the
/// refused member spells it ([`RejectionSite::names_as_setting`]).
fn refused_client_member(input: &RejectionInput<'_>) -> Option<(RawPath, MemberOwner)> {
    let site = input.site.as_ref()?;
    let is_clients =
        site.provenance == RejectionProvenance::ClientUnchanged && site.in_egress == Some(true);
    let setting = site.setting();
    if !(is_clients || setting.is_some()) || FieldRowProposer.propose(input).proposal().is_some() {
        return None;
    }
    let provider_kind = input.target.provider_kind?;
    if !class_can_name_a_field(input.native_class, provider_kind) {
        return None;
    }
    refused_member(
        provider_kind,
        input.target.egress_kind,
        upstream_facts(input.err).status?,
        input.err.parsed_body(),
    )
    .filter(|refused| {
        RejectionSite::names_as_setting(Some(site), &FieldIdentity::folded(refused.segments()))
    })
    .map(|refused| {
        let owner = setting.map_or(MemberOwner::Client, |_| MemberOwner::Config);
        (refused, owner)
    })
    .filter(|(_, owner)| *owner == MemberOwner::Config || input.carries_refused_member)
}

/// Whether a carrier of `attempt_req` holds the member `err` refuses.
pub(super) fn carries_refused_member(
    target: &DispatchTarget,
    err: &Error,
    attempt_req: &ChatRequest,
) -> bool {
    let refused = || {
        let status = upstream_facts(err).status?;
        let parsed = err.parsed_body();
        refused_member(target.provider_kind?, target.egress_kind, status, parsed)
    };
    fidelity_dialect(target, attempt_req)
        .zip(refused())
        .is_some_and(|(wire, path)| carries_member(attempt_req, &path, wire))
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
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        let facts = upstream_facts(input.err);
        let Some(flags) =
            input
                .target
                .provider_kind
                .zip(facts.status)
                .and_then(|(provider_kind, status)| {
                    let parsed = input.err.parsed_body();
                    rejected_beta_flags(provider_kind, status, facts.upstream_type, parsed)
                })
        else {
            return Reading::NotMine;
        };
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
            return Reading::Recognized;
        }
        Reading::Proposes(Proposal::Beta { flags })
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
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        let provider_kind = input.target.provider_kind.unwrap_or("");
        if is_tool_changes_rejection(provider_kind, input.err) {
            return if input.carries_tool_changes {
                Reading::Proposes(Proposal::LeaveOut(LeftOut::Changes))
            } else {
                Reading::Recognized
            };
        }
        if input.optional_search.is_empty() {
            return Reading::NotMine;
        }
        match CapabilityProposer.propose(input) {
            Reading::Proposes(Proposal::Capability((key, _, _)))
                if input.optional_search.contains(&key) =>
            {
                Reading::Proposes(Proposal::LeaveOut(LeftOut::Search {
                    key,
                    is_named: true,
                }))
            }
            _ => Reading::NotMine,
        }
    }
}

/// Proposes a generic capability negative for the capability the resolver
/// attributes the rejection to.
///
/// Resolves against the error the generic learner is handed: a replay
/// rejection's body-free rebuild, so a body the walk has already discarded
/// cannot attribute a capability. A refused web search is named as the client
/// named it ([`clients_search_key`]). The refusal of the model itself for one
/// account is recognized here and learned by the walk
/// ([`super::model_access`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct CapabilityProposer;

impl Proposer for CapabilityProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        let body_free =
            replay_rejection_body_free(input.err, &input.class.class, &input.target.provider_name);
        let err = body_free.as_ref().unwrap_or(input.err);
        let resolved = input
            .target
            .provider_kind
            .and_then(|kind| resolve_requested_capability(kind, err, input.class));
        match resolved {
            Some((key, tier, phase)) => {
                let key = clients_search_key(key, input.sent_search);
                Reading::Proposes(Proposal::Capability((key, tier, phase)))
            }
            None if input.account_refused_model => Reading::Recognized,
            None => Reading::NotMine,
        }
    }
}

/// The key the client's request yields for the capability a refusal calls
/// `key`. A target of another format is sent the client's search as its own
/// tool and refuses it under that name, which no lookup for this client would
/// read. The client's own key is kept when it is the one named; otherwise the
/// first search tool sent stands for all of them, since they are refused and
/// left out together.
fn clients_search_key(key: String, sent_search: &[String]) -> String {
    if !names_a_search_key(&key) || sent_search.contains(&key) {
        return key;
    }
    sent_search.first().cloned().unwrap_or(key)
}

/// Proposes re-sending the attempt without a part the turn runs without, when
/// the rejection is a request fault nothing recognizes: it may be about that
/// part, in words routectl does not know. The block for search results goes
/// first, unless the rejection names another place
/// ([`may_name_a_search_result`]): sent as data they lose no content. Then the
/// "none" that turns reasoning off, unless the rejection names another place;
/// the hosted web search is left to a rejection of the body without it.
///
/// The arbitration consults it only for a rejection no other slot knew. The
/// classes the classifier lifts out of [`FailureClass::BadRequest`] say what
/// went wrong, so they are no such rejection either. A refused feature is one
/// when it names no place, or one that may be the part's.
#[derive(Clone, Copy, Debug)]
pub(super) struct UnrecognizedProposer;

impl Proposer for UnrecognizedProposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        let is_request_fault = upstream_facts(input.err)
            .status
            .is_some_and(|status| REJECTION_STATUSES.contains(&status));
        let class = &input.class.class;
        let is_unexplained = matches!(
            class,
            FailureClass::BadRequest | FailureClass::FeatureUnsupported { .. }
        );
        if !is_request_fault || !is_unexplained {
            return Reading::NotMine;
        }
        let names_no_place = named_root(input).is_none();
        if input.sends_search_results && may_name_a_search_result(input) {
            return Reading::Proposes(Proposal::LeaveOut(LeftOut::SearchResultBlock));
        }
        if sent_off(input) && (names_no_place || names_the_effort(input)) {
            return Reading::Proposes(Proposal::LeaveOut(LeftOut::OffEffort));
        }
        let may_be_the_search =
            *class == FailureClass::BadRequest || names_no_place || may_name_the_search(input);
        match input.optional_search.first() {
            Some(key) if may_be_the_search => {
                Reading::Proposes(Proposal::LeaveOut(LeftOut::Search {
                    key: key.clone(),
                    is_named: false,
                }))
            }
            _ => Reading::NotMine,
        }
    }
}
