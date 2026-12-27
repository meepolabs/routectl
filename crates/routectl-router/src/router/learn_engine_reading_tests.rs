//! Which rejections each proposer says it knows, whether or not it has a repair
//! for them, and that such a rejection never reaches the slot that leaves out
//! an optional web search on one nothing recognizes.

use super::super::super::learn_proposers::{
    BetaProposer, CapabilityProposer, CarriedMemberProposer, FieldRowProposer, ReplayProposer,
    ToolChangeProposer, UnrecognizedSearchProposer,
};
use super::super::{
    EffortRank, MatchedEdit, Proposer, ProposerSlot, Reading, RejectionSite, RemovedTools,
    SentEffort, SentSlot, ThinkingShape,
};
use super::*;
use routectl_core::wire_check::RejectionProvenance;

/// Takes no repair but the removal of a search the rejection did not name.
struct OnlyUnnamedSearch;

impl RepairSink for OnlyUnnamedSearch {
    fn strip_replay(&mut self) -> bool {
        false
    }
    fn repair_field(&mut self, _: NamedRejection) -> bool {
        false
    }
    fn canary_retry(&mut self, _: NamedRejection) -> bool {
        false
    }
    fn remove_member(
        &mut self,
        _: &super::super::RawPath,
        _: super::super::super::field_repair::MemberOwner,
        _: SignalTier,
    ) -> bool {
        false
    }
    fn withhold_betas(&mut self, _: Vec<String>) -> bool {
        false
    }
    fn remove_tools(&mut self, removed: RemovedTools) -> bool {
        matches!(
            removed,
            RemovedTools::Search {
                is_named: false,
                ..
            }
        )
    }
}

fn said(message: &str) -> Error {
    let body = json!({"type": "error", "error": {
        "type": "invalid_request_error", "message": message}});
    Error::upstream("p1", 400, body.to_string())
}

/// A client member at a path the body carries, or not.
fn site(in_egress: bool) -> RejectionSite {
    RejectionSite {
        provenance: RejectionProvenance::ClientUnchanged,
        in_egress: Some(in_egress),
        matched_edit: MatchedEdit::None,
        locator: None,
        config: None,
        sent: SentSlot::default(),
        pending: 0,
        sent_effort: SentEffort::Rank(EffortRank::of_token("high").expect("a rank member")),
        thinking: ThinkingShape::Unknown,
        is_second_limit: false,
        search_added_include: false,
    }
}

const REPLAY: ProposerSlot = ProposerSlot::Replay(ReplayProposer);
const FIELD: ProposerSlot = ProposerSlot::FieldRow(FieldRowProposer);
const MEMBER: ProposerSlot = ProposerSlot::CarriedMember(CarriedMemberProposer);
const BETA: ProposerSlot = ProposerSlot::Beta(BetaProposer);
const TOOLS: ProposerSlot = ProposerSlot::ToolChange(ToolChangeProposer);
const CAPABILITY: ProposerSlot = ProposerSlot::Capability(CapabilityProposer);
const SEARCH: ProposerSlot = ProposerSlot::UnrecognizedSearch(UnrecognizedSearchProposer);

struct Known {
    name: &'static str,
    slot: ProposerSlot,
    err: Error,
    class: FailureClass,
    site: Option<RejectionSite>,
    account_refused_model: bool,
}

fn known(name: &'static str, slot: ProposerSlot, err: Error) -> Known {
    Known {
        name,
        slot,
        err,
        class: FailureClass::BadRequest,
        site: None,
        account_refused_model: false,
    }
}

#[test]
fn a_rejection_a_proposer_knows_never_costs_the_search() {
    // Arrange
    const BETAS: &str = "Unexpected value(s) `zz-flag` for the `anthropic-beta` header. Please \
        consult our documentation at platform.claude.com/docs or try again without the header.";
    let rows = [
        Known {
            class: feature_unsupported(REASONING_REPLAY),
            ..known("a replay nobody carried", REPLAY, said("no"))
        },
        known(
            "a certain field with no row",
            FIELD,
            said("zz: Extra inputs are not permitted"),
        ),
        Known {
            site: Some(RejectionSite {
                is_second_limit: true,
                provenance: RejectionProvenance::RoutectlAdded,
                ..site(true)
            }),
            ..known("a row the site does not admit", FIELD, field_rejection())
        },
        known("a row whose repair does not take", FIELD, field_rejection()),
        Known {
            site: Some(site(false)),
            ..known("a row the body did not carry", FIELD, field_rejection())
        },
        Known {
            site: Some(site(true)),
            ..known(
                "a member the strip owns",
                MEMBER,
                said("tools.0.context_management: Extra inputs are not permitted"),
            )
        },
        known("beta flags nobody sent", BETA, said(BETAS)),
        Known {
            account_refused_model: true,
            ..known("the model refused for the account", CAPABILITY, said("no"))
        },
    ];
    let target = anthropic_target();
    let search = [GENERIC_CAPABILITY.to_string()];
    for row in rows {
        let class = effective(row.class);
        let input = RejectionInput {
            err: &row.err,
            class: &class,
            native_class: &class.class,
            target: &target,
            replay_carried: false,
            table: FieldRepairTable::default(),
            site: row.site,
            client_betas: &[],
            withheld_betas: &[],
            beta_assembly: None,
            carries_tool_changes: false,
            sent_search: &[],
            optional_search: &search,
            account_refused_model: row.account_refused_model,
        };

        // Act
        let own = row.slot.propose(&input);
        let decided = arbitrate(&input, &mut OnlyUnnamedSearch);

        // Assert
        assert!(!matches!(own, Reading::NotMine), "{}: {own:?}", row.name);
        assert!(
            matches!(decided, Arbitration::Proceed(_)),
            "{}: {decided:?}",
            row.name
        );
        for slot in [REPLAY, FIELD, MEMBER, BETA, TOOLS, CAPABILITY] {
            // The replay class is the generic resolver's as well.
            let is_shared = row.name == "a replay nobody carried";
            if std::mem::discriminant(&slot) == std::mem::discriminant(&row.slot) || is_shared {
                continue;
            }
            let other = slot.propose(&input);
            assert!(
                matches!(other, Reading::NotMine),
                "{}: {slot:?} {other:?}",
                row.name
            );
        }
    }
}

#[test]
fn a_rejection_no_proposer_knows_leaves_the_optional_search_out() {
    let target = anthropic_target();
    let class = effective(FailureClass::BadRequest);
    let search = [GENERIC_CAPABILITY.to_string()];
    for (name, optional_search, expected) in [
        ("offered", &search[..], Arbitration::ToolRemoval),
        ("none to leave out", &[], Arbitration::Proceed(None)),
    ] {
        // Arrange
        let input = RejectionInput {
            err: &said("no"),
            class: &class,
            native_class: &class.class,
            target: &target,
            replay_carried: false,
            table: FieldRepairTable::default(),
            site: Some(site(true)),
            client_betas: &[],
            withheld_betas: &[],
            beta_assembly: None,
            carries_tool_changes: false,
            sent_search: &[],
            optional_search,
            account_refused_model: false,
        };

        // Act
        let proposed = SEARCH.propose(&input).proposal().is_some();
        let decided = arbitrate(&input, &mut OnlyUnnamedSearch);

        // Assert
        assert_eq!(proposed, expected == Arbitration::ToolRemoval, "{name}");
        assert_eq!(decided, expected, "{name}");
    }
}
