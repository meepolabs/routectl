//! Per-target learning state for one chain iteration of a dispatch walk.
//!
//! [`AttemptLearning`] owns every learner handle a chain target holds while
//! its attempts run: the reasoning-replay carry plan, the envelope-field
//! carry plan, the field pre-flight plan (with its canary on the complete
//! surface), the learned re-probe settle guard, the beta flags a repair
//! withheld, and the repaired-state flags each repair branch sets. One value
//! lives for the whole chain iteration -- across same-provider retries -- and
//! a fallback hop replaces it by building the next target's.
//!
//! The request-scoped learner state (the learn dedupe set and the repair
//! budget) is NOT owned here: it outlives every target, so the walk keeps it
//! above its chain loop and lends it to each call.
//!
//! The engine never re-dispatches. [`AttemptLearning::on_rejection`] asks
//! every proposer what the rejection supports, arbitrates in the one fixed
//! order ([`ARBITRATION_ORDER`]), applies the first repair that takes against
//! the walk's `attempt_req` in place, and returns a [`FailureDecision`]; the
//! walk re-gates on `Retry` and continues its ordinary error path on
//! `Proceed`. A `Proceed` keeps the generic capability proposal for
//! [`AttemptLearning::observe_generic`], which applies it later in the error
//! path, after the class observability.

use std::borrow::Cow;
use std::collections::HashSet;
use std::time::Instant;

use routectl_core::capability::{FailurePhase, SignalTier};
use routectl_core::failure_class::{
    ClassifiedFailure, FailureClass, classify, classify_with_attempt, replay_rejection_of,
};
use routectl_core::wire_check::{EditSite, RejectionProvenance};
use routectl_core::{BetaAssembly, ChatRequest, Error};
use routectl_providers::effort::VALID_EFFORT_TOKENS;

use super::capability_learn::LearnDedupeKey;
use super::capability_observe::{EvidenceScope, UntranslatedCapabilities};
use super::class_observe::{DispatchSurface, upstream_facts};
use super::config_value::ConfigRefusal;
use super::field_preflight::{FieldPreflightPlan, PreflightedRow};
use super::field_repair::{
    FieldRepairHandle, FieldRepairPlan, FieldRepairRow, FieldRepairTable, FieldSettlementMode,
    MemberOwner, off_capability_key, search_result_capability_key,
};
use super::learn_proposers::{
    BetaProposer, CapabilityProposer, CarriedMemberProposer, FieldRowProposer, ReplayProposer,
    ToolChangeProposer, UnrecognizedProposer,
};
use super::learn_revert::{MatchedEdit, SentSlot, TargetRevert};
use super::rejection_parser::{
    EchoedLimit, FieldIdentity, NamedRejection, RawPath, RejectionKind, RejectionValue,
};
use super::repair_budget::RepairBudget;
use super::replay_repair::{ReplayCarryPlan, ReplayRepairHandle, record_replay_repair};
use super::runtime_gate::LearnedProbeGuard;
use super::wire_rejection::note_repaired_by_leaving_out;
use super::{DispatchMeta, DispatchTarget, Router};

/// A generic capability attribution: the canonical capability key, the
/// signal tier, and the phase the resolver read it at.
pub(super) type ResolvedCapability = (String, SignalTier, FailurePhase);

/// Where on the attempt's wire a rejection points, as settled from the
/// attempt's record before any repair touched the request.
#[derive(Clone, Debug)]
pub(super) struct RejectionSite {
    /// Where the named path came from, as the wire check records it.
    pub(super) provenance: RejectionProvenance,
    /// Whether the body that went out carries the named path. `None` when
    /// that cannot be told: no deposit, an unparseable body, a rejection
    /// naming no exact path, or a path whose shape the body does not share.
    pub(super) in_egress: Option<bool>,
    /// The attempt's declared request edits that put the named path on the
    /// wire. Only a path the body that went out carries, on a fidelity lane,
    /// is matched.
    pub(super) matched_edit: MatchedEdit,
    /// The named location, unmasked, when the rejection named an exact one.
    /// Read to undo an edit there; never rendered.
    pub(super) locator: Option<RawPath>,
    /// What the body that went out held at `locator`.
    pub(super) sent: SentSlot,
    /// The setting of the operator's `payload_extras` that put the refused
    /// value on the wire, on any lane. The repair, the undo and the log line all
    /// take its path from here.
    pub(super) config: Option<ConfigRefusal>,
    /// The rejection's position among the request's pending rejections.
    pub(super) pending: usize,
    /// The effort level the body that went out sent.
    pub(super) sent_effort: SentEffort,
    /// The thinking shape the body that went out sent beside its effort.
    pub(super) thinking: ThinkingShape,
    /// Whether the rejection refuses a second output limit the body carries
    /// beside the one routectl wrote, under the name it used.
    pub(super) is_second_limit: bool,
    /// Whether routectl added an `include` entry to the attempt's body for the
    /// sake of its web search, on any lane.
    pub(super) search_added_include: bool,
}

/// A member of the effort rank, by its index in [`VALID_EFFORT_TOKENS`].
/// Built only from a token the rank holds, so its bit and token never fall
/// outside the rank. Ordered by rank.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct EffortRank(u8);

// Every rank index has a bit in a `u8` mask.
const _: () = assert!(VALID_EFFORT_TOKENS.len() <= u8::BITS as usize);

impl EffortRank {
    /// The rank member `token` spells, or `None` for any other token.
    pub(super) fn of_token(token: &str) -> Option<Self> {
        let index = VALID_EFFORT_TOKENS.iter().position(|&rank| rank == token)?;
        u8::try_from(index).ok().map(Self)
    }

    /// This level's bit in a rank bitmask.
    pub(super) const fn bit(self) -> u8 {
        1 << self.0
    }

    /// This level's token.
    pub(super) fn token(self) -> &'static str {
        VALID_EFFORT_TOKENS[usize::from(self.0)]
    }
}

/// The effort level a rejected attempt's egress body sent, read where its
/// egress kind carries it. Closed: never holds upstream or client bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SentEffort {
    /// A member of the effort rank.
    Rank(EffortRank),
    /// The "none" an OpenAI-format body carries for a client that turned
    /// reasoning off.
    Off,
    /// The body carries no effort.
    Absent,
    /// The body carries an effort outside the rank: an unknown token, a value
    /// that is not a string, or the "none" of any other format.
    OutOfRank,
    /// Cannot be told: no egress record, an unparseable body, or an egress
    /// kind whose effort is not read.
    Unknown,
}

/// The Anthropic `thinking` shape a rejected attempt's egress body sent
/// beside its effort. Closed: an unrecognized type reads [`Self::Unknown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ThinkingShape {
    Adaptive,
    Enabled,
    Disabled,
    BetweenTools,
    /// The body carries no `thinking` object.
    Absent,
    /// A `thinking` value whose type is missing or unrecognized, no egress
    /// record, an unparseable body, or an egress kind not read.
    Unknown,
    /// The egress kind has no thinking object; its effort stands alone.
    NoThinkingObject,
}

impl RejectionSite {
    /// The effort level the refused attempt sent, unknown with no site.
    pub(super) fn sent_effort_of(site: Option<&Self>) -> SentEffort {
        site.map_or(SentEffort::Unknown, |site| site.sent_effort)
    }

    /// The thinking shape the refused attempt sent, unknown with no site.
    pub(super) fn thinking_of(site: Option<&Self>) -> ThinkingShape {
        site.map_or(ThinkingShape::Unknown, |site| site.thinking)
    }

    /// Whether the rejection names a path the body that went out did not
    /// carry. Such a rejection cannot be about anything routectl sent there,
    /// so no path-keyed proposal may act on it.
    fn names_absent_path(site: Option<&Self>) -> bool {
        site.and_then(|site| site.in_egress) == Some(false)
    }

    /// Whether `named` may be answered given what the body that went out is
    /// known to carry. A value is raised, or a temperature moved into a range,
    /// only where that body carries the refused field; an unread body, or one
    /// whose shape does not say, is not enough. A refusal of a second output
    /// limit names no row: the row is the limit routectl wrote. One laid to a
    /// config setting names a row only at that setting
    /// ([`Self::names_as_setting`]).
    pub(super) fn admits(site: Option<&Self>, named: &NamedRejection) -> bool {
        let needs_carried = matches!(
            named.value,
            Some(RejectionValue::Minimum(_) | RejectionValue::Temperature(_))
        );
        let is_carried = site.and_then(|site| site.in_egress) == Some(true);
        (!needs_carried || is_carried)
            && !site.is_some_and(|site| site.is_second_limit)
            && Self::names_as_setting(site, &FieldIdentity::of_row(named.row))
    }

    /// Whether `read`, the refused name as a learner reads it, spells the config
    /// setting the rejection is laid to key for key: a learner leaves out what
    /// looks like an index and splits a key at its dots, so it can mean another
    /// place. A setting named by something else is never spelled, whatever the
    /// name reads as. The names of the output limit are one name here, as in the
    /// table. True where no setting is refused.
    pub(super) fn names_as_setting(site: Option<&Self>, read: &FieldIdentity) -> bool {
        match site.and_then(|site| site.config.as_ref()) {
            Some(ConfigRefusal::Setting(keys)) => FieldIdentity::folded(keys.segments()) == *read,
            Some(ConfigRefusal::Indirect(_)) => false,
            Some(ConfigRefusal::Ambiguous) | None => true,
        }
    }

    /// The one config setting the rejection names, by its keys or by something
    /// else.
    pub(super) const fn setting(&self) -> Option<&RawPath> {
        match &self.config {
            Some(ConfigRefusal::Setting(path) | ConfigRefusal::Indirect(path)) => Some(path),
            _ => None,
        }
    }

    /// Whether a declared edit that could not be undone still leaves the
    /// rejection to the proposers: only one routectl-written required field
    /// does, since the upstream may refuse routectl's value and a learned
    /// repair can supply another. A path with no closed-table row stays
    /// inert, as no proposer names it.
    fn unreverted_reaches_proposers(site: Option<&Self>) -> bool {
        matches!(
            site.map(|site| &site.matched_edit),
            Some(MatchedEdit::One(edit)) if edit.site() == EditSite::RequiredFieldDefault
        )
    }
}

/// Everything a proposer may read about one rejection, borrowed read-only.
///
/// Holds no `&mut` state, no repair budget and no registry handle: a
/// proposer only says what the rejection supports, and the arbitration alone
/// decides which proposal acts.
pub(super) struct RejectionInput<'r> {
    pub(super) err: &'r Error,
    /// The classified failure.
    pub(super) class: &'r ClassifiedFailure,
    /// What the upstream actually said. The path-keyed proposers read this,
    /// never `class`, so a field repair never keys on a routing class.
    pub(super) native_class: &'r FailureClass,
    pub(super) target: &'r DispatchTarget,
    /// Whether this target's attempt carried reasoning a replay rejection can
    /// refuse.
    pub(super) replay_carried: bool,
    pub(super) table: FieldRepairTable,
    pub(super) site: Option<RejectionSite>,
    /// The `anthropic-beta` flags the client sent, before any operator
    /// overlay merged its own pins in.
    pub(super) client_betas: &'r [String],
    /// The flags the attempt already withheld from this lane.
    pub(super) withheld_betas: &'r [String],
    /// The beta floor and body-implied set the attempt's egress recorded;
    /// `None` when it recorded none.
    pub(super) beta_assembly: Option<&'r BetaAssembly>,
    /// Whether the attempt carried tool-change blocks in a system turn.
    pub(super) carries_tool_changes: bool,
    /// The keys of the client's hosted web search tools the target is sent, in
    /// the client's order.
    pub(super) sent_search: &'r [String],
    /// The keys of the client's hosted web search tools the turn runs without
    /// on this target.
    pub(super) optional_search: &'r [String],
    /// Whether the upstream refused the target's model for the account that
    /// asked.
    pub(super) account_refused_model: bool,
    /// Whether a carrier of the attempt holds the member the rejection refuses.
    pub(super) carries_refused_member: bool,
    /// Whether the attempt sends search results in a block of the target's own
    /// that it could send as data instead.
    pub(super) sends_search_results: bool,
}

/// What one proposer says a rejection supports. Closed: a new learner is a
/// new variant here and a new arm in [`arbitrate`], never an open registry.
#[derive(Clone, Debug)]
pub(super) enum Proposal {
    /// Re-send the attempt with its reasoning-replay artifacts stripped.
    ReplayStrip,
    /// Edit the closed-table row the rejection named; the canary's repaired
    /// retry answers the same proposal when the reactive repair does not.
    FieldRow {
        row: &'static FieldRepairRow,
        kind: RejectionKind,
        tier: SignalTier,
        value: Option<RejectionValue>,
        echoed_limit: Option<EchoedLimit>,
    },
    /// Remove the member the rejection named, at exactly that path: a config
    /// setting, or a client's from every node carrier (or the client's top-level
    /// extras) holding it.
    /// Only for a member no closed-table row names.
    CarriedMember {
        path: RawPath,
        owner: MemberOwner,
        tier: SignalTier,
    },
    /// Re-send the attempt withholding the named client `anthropic-beta`
    /// flags; a success then learns a `beta:<flag>` negative for each.
    Beta { flags: Vec<String> },
    /// Re-send the attempt without the part; a success then learns a negative
    /// for the lane under its capability key when the rejection named it.
    LeaveOut(LeftOut),
    /// Learn a generic capability negative for the attributed capability.
    Capability(ResolvedCapability),
}

/// The part a [`Proposal::LeaveOut`] takes off the attempt: one the turn runs
/// without, or one it can send in another form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LeftOut {
    /// The tool-change blocks of prior system turns.
    Changes,
    /// Every hosted web search tool.
    Search {
        key: String,
        /// Whether the rejection named the search. A removal tried after one
        /// that named nothing proves nothing about it, even when it helps.
        is_named: bool,
    },
    /// The "none" that turns reasoning off, after a rejection that said
    /// nothing routectl reads: it proves nothing about it either.
    OffEffort,
    /// The target's own block for the search results in tool results, which then
    /// go out as data, after a rejection that said nothing routectl reads.
    SearchResultBlock,
}

impl LeftOut {
    /// The capability key a repaired success teaches a negative for.
    pub(super) fn capability_key(&self) -> Cow<'_, str> {
        match self {
            Self::Changes => crate::feature_keys::TOOL_CHANGES.into(),
            Self::Search { key, .. } => key.into(),
            Self::OffEffort => off_capability_key().into(),
            Self::SearchResultBlock => search_result_capability_key().into(),
        }
    }

    /// Whether a success without the part teaches that the lane refuses it.
    const fn is_proven(&self) -> bool {
        match self {
            Self::Changes => true,
            Self::Search { is_named, .. } => *is_named,
            Self::OffEffort | Self::SearchResultBlock => false,
        }
    }

    /// What the rejection said about the part, as the retry's log line names
    /// it.
    pub(super) const fn reason(&self) -> &'static str {
        if self.is_proven() {
            "named"
        } else {
            "unrecognized"
        }
    }
}

/// What one proposer makes of a rejection. [`arbitrate`] keeps whether any
/// proposer knew it for the slot that acts only on one nothing recognizes.
#[derive(Clone, Debug)]
pub(super) enum Reading {
    /// The rejection is none this proposer knows.
    NotMine,
    /// This proposer knows the rejection and has no repair to offer.
    Recognized,
    Proposes(Proposal),
}

impl Reading {
    /// The proposal, if the proposer made one.
    pub(super) fn proposal(self) -> Option<Proposal> {
        match self {
            Self::Proposes(proposal) => Some(proposal),
            Self::NotMine | Self::Recognized => None,
        }
    }
}

/// One learner's reading of a rejection.
pub(super) trait Proposer {
    fn propose(&self, input: &RejectionInput<'_>) -> Reading;
}

/// One slot of the arbitration order. An enum rather than a trait object so
/// the order is a plain static array dispatched by `match`.
#[derive(Clone, Copy, Debug)]
pub(super) enum ProposerSlot {
    Replay(ReplayProposer),
    FieldRow(FieldRowProposer),
    CarriedMember(CarriedMemberProposer),
    Beta(BetaProposer),
    ToolChange(ToolChangeProposer),
    Capability(CapabilityProposer),
    Unrecognized(UnrecognizedProposer),
}

impl ProposerSlot {
    /// Whether this slot's proposal is keyed on the path the rejection
    /// names. The canary answers the field-row proposal, so it is keyed on
    /// the same path.
    const fn is_path_keyed(self) -> bool {
        matches!(self, Self::FieldRow(_) | Self::CarriedMember(_))
    }

    /// Whether this slot acts only on a rejection no earlier slot recognized.
    const fn needs_unrecognized(self) -> bool {
        matches!(self, Self::Unrecognized(_))
    }
}

impl Proposer for ProposerSlot {
    fn propose(&self, input: &RejectionInput<'_>) -> Reading {
        match self {
            Self::Replay(proposer) => proposer.propose(input),
            Self::FieldRow(proposer) => proposer.propose(input),
            Self::CarriedMember(proposer) => proposer.propose(input),
            Self::Beta(proposer) => proposer.propose(input),
            Self::ToolChange(proposer) => proposer.propose(input),
            Self::Capability(proposer) => proposer.propose(input),
            Self::Unrecognized(proposer) => proposer.propose(input),
        }
    }
}

/// THE precedence among the learners: the first slot whose proposal takes
/// decides the rejection.
pub(super) const ARBITRATION_ORDER: [ProposerSlot; 7] = [
    ProposerSlot::Replay(ReplayProposer),
    ProposerSlot::FieldRow(FieldRowProposer),
    ProposerSlot::CarriedMember(CarriedMemberProposer),
    ProposerSlot::Beta(BetaProposer),
    ProposerSlot::ToolChange(ToolChangeProposer),
    ProposerSlot::Capability(CapabilityProposer),
    ProposerSlot::Unrecognized(UnrecognizedProposer),
];

/// The effects a winning repair proposal has on the attempt. Each returns
/// whether the repair took; `false` means nothing was mutated or charged.
pub(super) trait RepairSink {
    fn strip_replay(&mut self) -> bool;
    fn repair_field(&mut self, named: NamedRejection) -> bool;
    fn canary_retry(&mut self, named: NamedRejection) -> bool;
    fn remove_member(&mut self, path: &RawPath, owner: MemberOwner, tier: SignalTier) -> bool;
    fn withhold_betas(&mut self, flags: Vec<String>) -> bool;
    fn leave_out(&mut self, part: LeftOut) -> bool;
}

/// What the arbitration decided for one rejection.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Arbitration {
    ReplayStrip,
    FieldRepair,
    CanaryRetry,
    BetaRepair,
    LeaveOut,
    /// No repair took. Carries the generic capability proposal, if any, for
    /// the generic learner to apply.
    Proceed(Option<ResolvedCapability>),
}

/// Walk [`ARBITRATION_ORDER`] and settle the rejection on the first proposal
/// that takes. A repair proposal whose effect does not take (already spent,
/// no plan, budget exhausted) falls through to the next slot; a capability
/// proposal always takes, as the generic learner's claim.
///
/// A rejection naming a path the sent body did not carry skips every
/// path-keyed slot: nothing is repaired or learned for that path. The
/// generic capability slot still runs, behind its own request-membership
/// gate, since a capability name is not a body path.
///
/// Only the path-keyed slots read the refusal of a config value: it says
/// nothing about a capability or a tool the client asked for.
///
/// A slot that knew the rejection, whether it had no repair, was skipped or
/// proposed one that did not take, closes the slots that need an unrecognized
/// one.
pub(super) fn arbitrate(input: &RejectionInput<'_>, sink: &mut impl RepairSink) -> Arbitration {
    let skip_path_keyed = RejectionSite::names_absent_path(input.site.as_ref());
    let is_config = input
        .site
        .as_ref()
        .is_some_and(|site| site.config.is_some());
    let mut is_recognized = false;
    for slot in ARBITRATION_ORDER {
        if is_config && !slot.is_path_keyed() {
            continue;
        }
        if is_recognized && slot.needs_unrecognized() {
            continue;
        }
        let reading = slot.propose(input);
        is_recognized |= !matches!(reading, Reading::NotMine);
        if skip_path_keyed && slot.is_path_keyed() {
            continue;
        }
        if let Some(proposal) = reading.proposal()
            && let Some(decided) = take_proposal(proposal, sink)
        {
            return decided;
        }
    }
    Arbitration::Proceed(None)
}

/// The decision `proposal` settles the rejection on, or `None` when its
/// repair effect did not take.
fn take_proposal(proposal: Proposal, sink: &mut impl RepairSink) -> Option<Arbitration> {
    match proposal {
        Proposal::ReplayStrip => sink.strip_replay().then_some(Arbitration::ReplayStrip),
        Proposal::FieldRow {
            row,
            kind,
            tier,
            value,
            echoed_limit,
        } => {
            let named = NamedRejection {
                row,
                tier,
                kind,
                value,
                echoed_limit,
            };
            if sink.repair_field(named) {
                Some(Arbitration::FieldRepair)
            } else {
                sink.canary_retry(named).then_some(Arbitration::CanaryRetry)
            }
        }
        Proposal::CarriedMember { path, owner, tier } => sink
            .remove_member(&path, owner, tier)
            .then_some(Arbitration::FieldRepair),
        Proposal::Beta { flags } => sink
            .withhold_betas(flags)
            .then_some(Arbitration::BetaRepair),
        Proposal::LeaveOut(part) => sink.leave_out(part).then_some(Arbitration::LeaveOut),
        Proposal::Capability(resolved) => Some(Arbitration::Proceed(Some(resolved))),
    }
}

/// What the walk does with a rejection after the repair branches ran.
pub(super) enum FailureDecision {
    /// A repair edited `attempt_req` in place: release the attempt's
    /// half-open slot, keep the rejection as the running error, and
    /// re-dispatch the same target. `last_err_body_free` is the body-free
    /// rebuild to keep in place of the raw rejection, when there is one.
    Retry { last_err_body_free: Option<Error> },
    /// No repair applied: the rejection continues on the ordinary error path.
    Proceed,
}

/// One rejection as the walk hands it to [`AttemptLearning::on_rejection`],
/// borrowed read-only.
pub(super) struct Rejection<'r> {
    pub(super) err: &'r Error,
    /// The classified failure.
    pub(super) class: &'r ClassifiedFailure,
    /// What the upstream actually said.
    pub(super) native_class: &'r FailureClass,
    pub(super) target: &'r DispatchTarget,
    /// The client's canonical request, which a revert restores values from.
    pub(super) client_req: &'r ChatRequest,
    /// What the attempt's settlement read off the wire.
    pub(super) site: Option<RejectionSite>,
    /// Whether the rejection is laid to the request's defective transcript,
    /// decided once per attempt by
    /// [`is_transcript_rejection`](super::transcript_defect::is_transcript_rejection).
    pub(super) transcript_rejection: bool,
    /// The beta floor and body-implied set the attempt's egress recorded.
    pub(super) beta_assembly: Option<&'r BetaAssembly>,
}

/// The learner state one chain target holds across its attempts.
pub(super) struct AttemptLearning<'a> {
    router: &'a Router,
    /// Only the complete surface claims a field canary, so only it runs the
    /// canary's repaired retry and settlement.
    canary_enabled: bool,
    /// The count surface mints no generic verdict and settles its replay
    /// carry by drop: a token count validates only what its own endpoint
    /// projects, which is narrower than what a message dispatch sends.
    count_surface: bool,
    // Fields drop in declaration order. The guard-owning fields below are
    // declared in REVERSE of the order the walk acquires them, so every exit
    // path releases the last-acquired guard first.
    field_plan: Option<FieldRepairPlan<'a>>,
    replay_plan: Option<ReplayCarryPlan<'a>>,
    preflight: FieldPreflightPlan<'a>,
    learned_probe_guard: LearnedProbeGuard,
    replay_repair: Option<ReplayRepairHandle>,
    replay_reject_status: u16,
    /// The ONLY thing that separates a canary success that disproves the
    /// verdict from one that re-confirms it, so it is set exclusively by the
    /// canary's repair branch and never inferred from the request's shape.
    canary_repair_attempted: bool,
    canary_reject_status: u16,
    canary_repair: Option<FieldRepairHandle>,
    /// The client beta flags this target's beta repair withheld; empty until
    /// one takes. Settled as `beta:` negatives only by a later success.
    repaired_betas: Vec<String>,
    /// The position, among the request's pending wire rejections, of each one
    /// answered by withholding betas or leaving a part out; a later success marks
    /// them repaired.
    left_out_rejections: Vec<usize>,
    /// The parts this target's repairs left out, each at most once; settled as
    /// a negative for each proven one only by a later success.
    left_out: Vec<LeftOut>,
    skip_replay_backoff: bool,
    /// The generic capability proposal of the last rejection that took no
    /// repair, held until [`Self::observe_generic`] applies it.
    pending_capability: Option<ResolvedCapability>,
    /// The revert of a declared routectl edit a rejection named.
    revert: TargetRevert,
    /// Whether the last rejection was laid to the request's defective
    /// transcript, which no learner may read.
    transcript_rejection: bool,
    /// The learning permission taken when this target's work began, or `None`
    /// with learning disabled. Its origin orders the attempt's response
    /// evidence against whatever the registry learned while it was in flight.
    admission: Option<crate::learned_capability::LearningAdmission>,
}

impl<'a> AttemptLearning<'a> {
    /// Learner state for one chain target, holding the re-probe settle guard
    /// the walk took for it. The carry and pre-flight plans arrive later, at
    /// their own positions in the per-target request shaping.
    pub(super) fn new(
        router: &'a Router,
        surface: DispatchSurface,
        learned_probe_guard: LearnedProbeGuard,
    ) -> Self {
        Self {
            router,
            canary_enabled: surface == DispatchSurface::Complete,
            count_surface: surface == DispatchSurface::CountTokens,
            field_plan: None,
            replay_plan: None,
            preflight: FieldPreflightPlan::default(),
            learned_probe_guard,
            replay_repair: None,
            replay_reject_status: 0,
            canary_repair_attempted: false,
            canary_reject_status: 0,
            canary_repair: None,
            repaired_betas: Vec::new(),
            left_out_rejections: Vec::new(),
            left_out: Vec::new(),
            skip_replay_backoff: false,
            pending_capability: None,
            revert: TargetRevert::default(),
            transcript_rejection: false,
            admission: router.learning_admission(),
        }
    }

    /// Hold the field pre-flight plan for the rest of the chain iteration.
    /// Its modified-request accounting guards and canary claim release
    /// through RAII on every exit path, so holding it IS the contract.
    pub(super) fn hold_preflight(&mut self, plan: FieldPreflightPlan<'a>) {
        self.preflight = plan;
    }

    /// Claim the reasoning-replay and envelope-field carry slots for this
    /// target. The replay admission may strip `attempt_req` proactively (an
    /// acting negative or a peer probe); the field admission mutates nothing.
    /// A `NonSettling` field admission claims no single-flight slot.
    pub(super) fn admit_carries(
        &mut self,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        mode: FieldSettlementMode,
        now: Instant,
    ) {
        self.replay_plan = self
            .router
            .plan_replay_carry(target, attempt_req, meta, now);
        let preflighted: Vec<PreflightedRow> = self.preflight.handled_rows().collect();
        self.field_plan = self
            .router
            .plan_field_carry(target, attempt_req, mode, now, &preflighted)
            .map(|plan| plan.for_client(self.preflight.asked_one_call));
    }

    /// Whether the previous attempt ended in a repair, which re-dispatches
    /// with no backoff sleep. Reading it re-arms the backoff.
    pub(super) const fn take_skip_backoff(&mut self) -> bool {
        std::mem::replace(&mut self.skip_replay_backoff, false)
    }

    /// Open a failed attempt: classify the error NATIVELY (the replay carry
    /// lifts a proven replay rejection only when artifacts were carried).
    pub(super) fn classify(
        &mut self,
        err: &Error,
        provider_kind: Option<&str>,
    ) -> ClassifiedFailure {
        match self.replay_plan.as_ref() {
            Some(plan) => classify_with_attempt(err, provider_kind, plan.attempt()),
            None => classify(err, provider_kind),
        }
    }

    /// Settle a failed attempt that auth recovery did not retry: a revert it
    /// re-sent did not succeed. An auth-refresh retry re-sends the same body,
    /// so a revert awaiting its outcome must survive it.
    ///
    /// The canary's repair record ends here for the same reason: it is
    /// settled only by the success of ITS re-dispatched body, so any failure
    /// auth recovery does not re-send (including a second rejection a later
    /// repair then fixes) leaves it unsucceeded.
    pub(super) const fn settle_failure(&mut self) {
        self.revert.on_failure();
        self.canary_repair = None;
    }

    /// Reasoning-replay strip repair: when the optimistically carried variant
    /// drew the proven replay rejection, switch to the pre-stripped variant.
    /// It never re-attempts the carried variant; the held guards settle at
    /// success (commit) or on any later exit (release / drop, learning
    /// nothing), unless the rejection already released them (see
    /// [`ReplayCarryPlan::strip`]).
    ///
    /// `budget.draw()` is the LAST condition: it mutates, so drawing before
    /// the proposer's class check would charge requests that never repair. An
    /// exhausted budget leaves the rejection on the ordinary error path.
    fn try_replay_repair(
        &mut self,
        err: &Error,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
    ) -> bool {
        if self.replay_repair.is_some() {
            return false;
        }
        let Some(plan) = self.replay_plan.as_mut() else {
            return false;
        };
        let Some(rejection) = replay_rejection_of(err, target.provider_kind, plan.attempt()) else {
            return false;
        };
        if !budget.draw() {
            return false;
        }
        self.replay_reject_status = upstream_facts(err).status.unwrap_or(0);
        let degradation = plan.strip(rejection, &target.state_key, attempt_req, meta);
        self.replay_repair = Some(record_replay_repair(meta, degradation));
        self.skip_replay_backoff = true;
        true
    }

    /// Envelope-field L0 repair: on a rejection naming a carried field, drop
    /// (or rewrite) that field from `attempt_req`.
    ///
    /// `apply_named` owns the budget draw together with the mutation, so a drop
    /// that removes nothing charges nothing and every repaired-state flag is
    /// set only on its `Some`. It also selects WHICH admitted row to repair --
    /// the one the rejection names -- and releases every other candidate's
    /// guard. `thinking` is the thinking shape the refused attempt sent.
    #[expect(clippy::too_many_arguments)]
    fn try_field_repair(
        &mut self,
        named: NamedRejection,
        thinking: ThinkingShape,
        err: &Error,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
    ) -> bool {
        let Some(plan) = self.field_plan.as_mut() else {
            return false;
        };
        if plan
            .apply_named(named, thinking, attempt_req, meta, budget, err)
            .is_none()
        {
            return false;
        }
        self.router
            .note_field_repair(meta, target.repair_target(), plan);
        self.skip_replay_backoff = true;
        true
    }

    /// The generic member repair: remove the member `path` names from
    /// `attempt_req`, a config setting at exactly that place or a client's from
    /// every carrier at exactly that position.
    /// Charges and settles like a closed-table step; `false` means nothing
    /// was mutated or charged.
    #[expect(clippy::too_many_arguments)]
    fn try_member_repair(
        &mut self,
        (path, owner): (&RawPath, MemberOwner),
        tier: SignalTier,
        err: &Error,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
    ) -> bool {
        let Some(plan) = self.field_plan.as_mut() else {
            return false;
        };
        let status = upstream_facts(err).status.unwrap_or(0);
        if plan
            .apply_member((path, owner), tier, attempt_req, meta, budget, status)
            .is_none()
        {
            return false;
        }
        self.router
            .note_member_repair(meta, target.repair_target(), plan);
        self.skip_replay_backoff = true;
        true
    }

    /// The canary's same-field repaired retry. Its position before the
    /// walk's terminal handling is the whole point: a 400 is terminal and
    /// non-fallbackable, so a retry placed after it would never run and the
    /// rejection the canary provoked -- by restoring a field routectl had
    /// been dropping -- would reach the client.
    ///
    /// No unrelated 4xx gains an exemption: the branch fires only when the
    /// rejection names the SAME closed-table surface the canary restored. The
    /// retry draws the shared request allowance.
    fn try_canary_repair(
        &mut self,
        named: NamedRejection,
        err: &Error,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
    ) -> bool {
        if !self.canary_enabled || self.canary_repair_attempted {
            return false;
        }
        let Some(repair) = self.router.canary_repaired_retry(
            &mut self.preflight,
            attempt_req,
            meta,
            budget,
            named,
            err,
        ) else {
            return false;
        };
        self.canary_repair_attempted = true;
        self.canary_reject_status = repair.status;
        self.canary_repair = Some(self.router.note_field_repair_at(
            meta,
            target.repair_target(),
            repair.field_path,
            repair.action,
        ));
        self.skip_replay_backoff = true;
        true
    }

    /// Whether a field was repaired on this local target. The request then
    /// got its answer only through that repair, so nothing it ends in teaches
    /// and no re-probe it holds settles; the breaker still counts it.
    fn repaired_locally(&self) -> bool {
        self.field_plan
            .as_ref()
            .is_some_and(FieldRepairPlan::repaired_local_target)
    }

    /// Whether a success of this attempt is no evidence for any learner.
    fn success_teaches_nothing(&self) -> bool {
        self.count_surface || self.repaired_locally()
    }

    /// The generic learned-capability observation for a rejection that took
    /// no repair, settling this target's re-probes against it. Applies only
    /// the capability proposal [`Self::on_rejection`] held; it resolves
    /// nothing itself. A rejection laid to the transcript learns nothing and
    /// counts only as one the field parser did not localize; on the count
    /// surface no rejection learns, and one only counts when unlocalized. A
    /// capability named after a repair on a local target counts the same way.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_generic(
        &mut self,
        err: &Error,
        cf: &ClassifiedFailure,
        target: &DispatchTarget,
        req: &ChatRequest,
        untranslated: &UntranslatedCapabilities,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
    ) {
        if self.transcript_rejection {
            self.router
                .observe_transcript_rejection(err, target, dedupe);
            return;
        }
        if self.count_surface || (self.repaired_locally() && self.pending_capability.is_some()) {
            self.pending_capability = None;
            self.router
                .observe_unlocalized_field_rejection(err, cf, target, dedupe);
            return;
        }
        self.router.observe_for_learning(
            err,
            cf,
            target,
            req,
            untranslated,
            self.pending_capability.take(),
            dedupe,
            meta,
            &mut self.learned_probe_guard,
        );
    }

    /// Learn that the target's account may not use its model, from an attempt
    /// admitted under credential `generation`.
    pub(super) fn settle_model_refused(
        &mut self,
        target: &DispatchTarget,
        generation: u64,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
    ) {
        self.router.learn_model_refusal(
            target,
            generation,
            dedupe,
            meta,
            &mut self.learned_probe_guard,
        );
    }

    /// Clear the model restriction a served attempt disproves, admitted under
    /// credential `generation`. Runs before [`Self::on_success`], which would
    /// clear a held re-probe without the login check and report a ledger row.
    pub(super) fn settle_model_served(&mut self, target: &DispatchTarget, generation: u64) {
        if let Some(admission) = self.admission {
            self.router.clear_model_access_on_success(
                admission,
                target,
                generation,
                &mut self.learned_probe_guard,
            );
        }
    }

    /// Settle every learner on a successful attempt: the beta flags a repair
    /// withheld and the held re-probes first, then the replay carry, the
    /// field carry, and (on the complete surface) the canary. The count
    /// surface's beta repair served its answer and settles nothing. Each settlement rides its learned or
    /// cleared rows out on `meta`, so the ledger records them and a warm
    /// rebuild does not resurrect a negative this request disproved.
    ///
    /// `req` is the client's request, which features key on; `sent` is the
    /// body that succeeded, whose effort level the field settlement reads and
    /// whose requested capabilities the response evidence is read against.
    ///
    /// After a repair on a local target the held re-probes are let go and
    /// nothing is learned or cleared; only the repair records settle. After a
    /// temperature was moved into a range, its held re-probe is let go too: the
    /// value the client sent was refused, so the success did not test it.
    ///
    /// Returns the scope the attempt's response evidence is read against, or
    /// `None` when none may be read: on the count surface (a token count
    /// carries no response to read), after a repair on a local target, and
    /// wherever
    /// [`Router::evidence_scope`] refuses.
    #[must_use]
    pub(super) fn on_success(
        &mut self,
        untranslated: &UntranslatedCapabilities,
        target: &DispatchTarget,
        req: &ChatRequest,
        sent: &ChatRequest,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
    ) -> Option<EvidenceScope> {
        let teaches_nothing = self.success_teaches_nothing();
        if self.repaired_locally() {
            self.learned_probe_guard = LearnedProbeGuard::inert();
        }
        let moved_temperature = self
            .field_plan
            .as_ref()
            .and_then(FieldRepairPlan::moved_temperature_path)
            .and_then(crate::field_capability::field_capability_key);
        if let Some(feature) = moved_temperature {
            self.learned_probe_guard.release_untested(&feature);
        }
        let repaired = if teaches_nothing {
            &[][..]
        } else {
            self.repaired_betas.as_slice()
        };
        if !teaches_nothing {
            let proven = self.left_out.iter().filter(|part| part.is_proven());
            for part in proven {
                self.router.learn_repaired_tool_removal(
                    &part.capability_key(),
                    target,
                    req,
                    dedupe,
                    meta,
                    &mut self.learned_probe_guard,
                );
            }
        }
        self.router.settle_attempt_success(
            repaired,
            untranslated,
            target,
            req,
            dedupe,
            meta,
            &mut self.learned_probe_guard,
        );
        self.revert.on_success(meta);
        for &position in &self.left_out_rejections {
            note_repaired_by_leaving_out(meta, position);
        }
        self.settle_replay_success(req, meta);
        self.settle_field_success(req, sent, target, meta);
        if self.canary_enabled {
            self.settle_canary_success(req, sent, meta);
        }
        if teaches_nothing {
            return None;
        }
        self.router
            .evidence_scope_under(self.admission?, req, sent, target, untranslated)
    }
}

#[path = "learn_settle.rs"]
mod learn_settle;

#[path = "learn_rejection.rs"]
mod learn_rejection;

#[path = "learn_beta_repair.rs"]
mod learn_beta_repair;
pub(super) use learn_beta_repair::{UnreadOffWarned, unread_off_warned};

#[cfg(test)]
#[path = "learn_engine_tests.rs"]
mod learn_engine_tests;

#[cfg(test)]
#[path = "learn_engine_location_tests.rs"]
mod learn_engine_location_tests;
