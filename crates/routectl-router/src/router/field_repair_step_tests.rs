//! The pending-step plan: a second repair on a different field, the repair of
//! a field refused again and what it replaces, a ranked effort row's step per
//! refused level, the re-claim of a released guard, and per-step settlement.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use routectl_core::capability::SignalTier;
use routectl_core::failure_class::FailureClass;
use routectl_core::{ChatRequest, Error, Message, MessageContent, Role};

use super::super::super::class_observe::DispatchSurface;
use super::super::super::learn_engine::{EffortRank, SentEffort, ThinkingShape};
use super::super::super::probe_test_support::{OkProvider, remote_router_without_negative};
use super::super::super::rejection_parser::{NamedRejection, RejectionKind, RejectionValue};
use super::super::super::repair_budget::RepairBudget;
use super::super::super::{DispatchMeta, DispatchTarget, Router};
use super::super::{
    FieldRepairTable, FieldSettlementMode, direct_egress, provisional, rejected_field,
};
use super::FieldRepairPlan;

const TEMPERATURE: &str = "temperature";
const TOP_P: &str = "top_p";
const MAX_TOKENS: &str = "max_tokens";
const ANTHROPIC: &str = "anthropic-api";
const CLIENT_MAX_TOKENS: u32 = 16_384;

fn router() -> Router {
    remote_router_without_negative(Arc::new(OkProvider {
        count_calls: AtomicUsize::new(0),
    }))
}

/// A request carrying the temperature, top_p and max_tokens rows.
fn three_field_req() -> ChatRequest {
    ChatRequest {
        model: "default".into(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        temperature: Some(0.5),
        top_p: Some(0.9),
        max_tokens: Some(CLIENT_MAX_TOKENS),
        ..Default::default()
    }
}

/// A request carrying only the top_p row.
fn top_p_req() -> ChatRequest {
    ChatRequest {
        temperature: None,
        max_tokens: None,
        ..three_field_req()
    }
}

fn target(router: &Router, req: &ChatRequest) -> DispatchTarget {
    router
        .dispatch_chain_for_request(req, DispatchSurface::Complete)
        .expect("the fixture chain resolves")
        .0
        .into_iter()
        .next()
        .expect("one target")
}

fn plan<'r>(
    router: &'r Router,
    req: &ChatRequest,
    mode: FieldSettlementMode,
) -> FieldRepairPlan<'r> {
    router
        .plan_field_carry(&target(router, req), req, mode, Instant::now(), &[])
        .expect("a request carrying closed-table rows admits a plan")
}

fn rejection(status: u16) -> Error {
    Error::upstream("p1", status, "{}")
}

/// Resolve a rejection to whatever the thread's injection names, then repair
/// it; `None` when the injection names no row.
///
/// With no injection, the parser reads the rejection as the direct Anthropic
/// lane (`direct_egress(ANTHROPIC)`), so this covers direct egress only: a
/// Mantle sub-lane's narrower row view is never exercised through it.
fn apply(
    plan: &mut FieldRepairPlan<'_>,
    req: &mut ChatRequest,
    budget: &mut RepairBudget,
    status: u16,
) -> Option<u16> {
    let rejection = rejection(status);
    let named = rejected_field(
        FieldRepairTable::default(),
        &FailureClass::BadRequest,
        &rejection,
        ANTHROPIC,
        direct_egress(ANTHROPIC),
        SentEffort::Unknown,
    )?;
    plan.apply_named(
        named,
        ThinkingShape::Unknown,
        req,
        &mut DispatchMeta::for_alias("default"),
        budget,
        &rejection,
    )
}

fn apply_field(
    plan: &mut FieldRepairPlan<'_>,
    req: &mut ChatRequest,
    budget: &mut RepairBudget,
    path: &str,
) -> Option<u16> {
    let _injection = provisional::inject(path);
    apply(plan, req, budget, 400)
}

fn apply_ceiling(
    plan: &mut FieldRepairPlan<'_>,
    req: &mut ChatRequest,
    budget: &mut RepairBudget,
    ceiling: u32,
) -> Option<u16> {
    let _injection = provisional::inject_value(MAX_TOKENS, RejectionValue::Ceiling(ceiling));
    apply(plan, req, budget, 400)
}

#[test]
fn a_second_rejection_naming_a_different_field_adds_a_step() {
    let router = router();
    let mut req = three_field_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    assert!(apply_field(&mut plan, &mut req, &mut budget, TEMPERATURE).is_some());
    let remaining = budget.remaining();

    let second = apply_field(&mut plan, &mut req, &mut budget, TOP_P);

    assert_eq!(second, Some(400));
    assert_eq!(req.top_p, None, "the second field is dropped");
    assert_eq!(req.temperature, None, "and the first edit stays");
    assert_eq!(budget.remaining(), remaining - 1, "one more draw");
    assert_eq!(plan.pending_paths(), vec![TEMPERATURE, TOP_P]);
}

/// A pending ceiling is lowered again by a refusal naming a lower one, on a
/// plan that settles and one that does not, and a refusal naming a limit this
/// target was sent already, or none lower, repairs nothing and draws nothing.
/// Proven, the last step alone learns, on the guard the first one claimed.
///
/// Mutation checks: refuse every repaired field in `is_unsent` -> red; leave
/// the guard on the first step (drop `Claim::Inherited`) -> red on `settling`.
#[test]
fn a_pending_ceiling_is_lowered_again_only_by_a_limit_not_sent_yet() {
    let modes = [
        ("settling", FieldSettlementMode::Settling, vec![false, true]),
        (
            "non_settling",
            FieldSettlementMode::NonSettling,
            vec![false, false],
        ),
    ];
    for (name, mode, learned) in modes {
        let router = router();
        let mut req = three_field_req();
        let mut plan = plan(&router, &req, mode);
        let mut budget = RepairBudget::per_request();
        assert!(apply_ceiling(&mut plan, &mut req, &mut budget, 8192).is_some());

        let second = apply_ceiling(&mut plan, &mut req, &mut budget, 4096);

        assert_eq!(second, Some(400), "{name}");
        assert_eq!(req.max_tokens, Some(4096), "{name}");
        let remaining = budget.remaining();
        for repeated in [CLIENT_MAX_TOKENS, 8192, 4096] {
            let again = apply_ceiling(&mut plan, &mut req, &mut budget, repeated);
            assert_eq!(again, None, "{name}: {repeated}");
        }
        assert_eq!(req.max_tokens, Some(4096), "{name}");
        assert_eq!(budget.remaining(), remaining, "{name}: no draw");
        assert_eq!(plan.pending_paths(), vec![MAX_TOKENS; 2], "{name}");
        let settled: Vec<_> = plan
            .commit_pending(&[], Instant::now())
            .into_iter()
            .map(|step| step.learned.map(|event| event.value))
            .collect();
        let expected: Vec<_> = learned
            .iter()
            .map(|learns| learns.then_some(Some(crate::VerdictValue::Ceiling(4096))))
            .collect();
        assert_eq!(settled, expected, "{name}");
    }
}

/// Teach the lane `ceiling`, so a verdict holding it acts.
fn teach_ceiling(router: &Router, ceiling: u32) -> crate::router::CapabilityLearnEvent {
    let mut req = three_field_req();
    let mut teacher = plan(router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    assert!(apply_ceiling(&mut teacher, &mut req, &mut budget, ceiling).is_some());
    teacher
        .commit_pending(&[], Instant::now())
        .pop()
        .and_then(|step| step.learned)
        .expect("premise: the ceiling is learned")
}

/// `(row, refusals as (named limit, tier), limit that replaces the acting one)`.
type ReplacementRow = (&'static str, &'static [(u32, SignalTier)], Option<u32>);

/// Over an acting ceiling every refusal repairs its own request, and only a
/// self-identifying one naming another limit the lane may learn replaces the
/// ceiling. Anything else leaves the verdict acting on the value it held.
///
/// Mutation checks: drop the tier condition in `FieldRepairGuard::commit` ->
/// red on "an inferred second refusal"; let `can_learn` admit any ceiling ->
/// red on "below the floor".
#[test]
fn only_an_identified_refusal_naming_another_learnable_limit_replaces_an_acting_one() {
    use SignalTier::{Inferred, SelfIdentifying};
    let rows: [ReplacementRow; 7] = [
        ("another limit", &[(6000, SelfIdentifying)], Some(6000)),
        (
            "two other limits",
            &[(6000, SelfIdentifying), (5000, SelfIdentifying)],
            Some(5000),
        ),
        ("the same limit", &[(8192, SelfIdentifying)], None),
        (
            "back to the same limit",
            &[(10_000, SelfIdentifying), (8192, SelfIdentifying)],
            None,
        ),
        ("an inferred refusal", &[(6000, Inferred)], None),
        (
            "an inferred second refusal",
            &[(6000, SelfIdentifying), (5000, Inferred)],
            None,
        ),
        (
            "below the floor",
            &[(6000, SelfIdentifying), (2000, SelfIdentifying)],
            None,
        ),
    ];
    for (name, refusals, replaced) in rows {
        let router = router();
        let taught = teach_ceiling(&router, 8192);
        let field = crate::field_verdict::FieldVerdictKey::from_capability_key(
            crate::state_key::StateKey::parse(&taught.state_key).expect("a lane"),
            taught.capability_key.clone(),
            taught.provider_kind.clone(),
        );
        let mut req = three_field_req();
        let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
        let mut budget = RepairBudget::per_request();

        for (limit, tier) in refusals {
            let _injection = provisional::inject_value_with_tier(
                MAX_TOKENS,
                RejectionValue::Ceiling(*limit),
                *tier,
            );
            assert!(
                apply(&mut plan, &mut req, &mut budget, 400).is_some(),
                "{name}: repaired"
            );
            assert_eq!(req.max_tokens, Some(*limit), "{name}");
        }
        let learned: Vec<_> = plan
            .commit_pending(&[], Instant::now())
            .into_iter()
            .filter_map(|step| step.learned)
            .collect();

        let values: Vec<_> = learned.iter().map(|event| event.value).collect();
        let expected: Vec<_> = replaced
            .iter()
            .map(|limit| Some(crate::VerdictValue::Ceiling(*limit)))
            .collect();
        assert_eq!(values, expected, "{name}");
        let incarnation = learned
            .last()
            .map_or(taught.incarnation, |event| event.incarnation);
        assert_eq!(
            router.field_verdicts().verdict_value(&field, incarnation),
            Some(crate::VerdictValue::Ceiling(replaced.unwrap_or(8192))),
            "{name}: resident",
        );
        assert!(
            router
                .field_verdicts()
                .is_negative_acting(&field, Instant::now()),
            "{name}: still acting",
        );
        drop(plan);
        assert_eq!(router.field_verdicts().snapshot_len(), 1, "{name}");
    }
}

/// `(row, limit acting on the lane, field repaired first, refusals as (named
/// limit, tier), whether the request holds the slot)`.
type SlotRow = (
    &'static str,
    Option<u32>,
    Option<&'static str>,
    &'static [(u32, SignalTier)],
    bool,
);

/// The ceilings `plan` learns when its pending steps are proven.
fn learned_ceilings(plan: &mut FieldRepairPlan<'_>) -> Vec<u32> {
    plan.commit_pending(&[], Instant::now())
        .into_iter()
        .filter_map(|step| match step.learned?.value? {
            crate::VerdictValue::Ceiling(ceiling) => Some(ceiling),
            crate::VerdictValue::Shape(shape) => panic!("a ceiling, not {shape}"),
        })
        .collect()
}

/// A request holds the ceiling's slot only while the last limit it wrote may
/// be learned: a chain that moved on to a limit too small to learn leaves the
/// slot to a request beside it, and a learnable limit after that takes it
/// back. A slot let go neither learns nor clears.
///
/// Mutation checks: drop the tier filter in `claim` -> red on "an inferred
/// refusal" (the slot is held by a step that can only release it); admit an
/// acting verdict holding the same value in `admit_repair_as` -> red on "the
/// same limit"; drop
/// `release_unteaching` from `install_step` -> red on "another limit, then
/// below the floor".
#[test]
fn only_a_request_whose_last_limit_may_be_learned_holds_the_ceilings_slot() {
    use SignalTier::{Inferred, SelfIdentifying};
    let rows: [SlotRow; 9] = [
        (
            "another limit",
            Some(8192),
            None,
            &[(6000, SelfIdentifying)],
            true,
        ),
        (
            "the same limit",
            Some(8192),
            None,
            &[(8192, SelfIdentifying)],
            false,
        ),
        (
            "an inferred refusal",
            Some(8192),
            None,
            &[(6000, Inferred)],
            false,
        ),
        (
            "below the floor",
            Some(8192),
            None,
            &[(2000, SelfIdentifying)],
            false,
        ),
        (
            "another limit, then below the floor",
            Some(8192),
            None,
            &[(6000, SelfIdentifying), (2000, SelfIdentifying)],
            false,
        ),
        (
            "below the floor, then another limit",
            Some(8192),
            None,
            &[
                (6000, SelfIdentifying),
                (2000, SelfIdentifying),
                (5500, SelfIdentifying),
            ],
            true,
        ),
        (
            "nothing learned, below the floor",
            None,
            None,
            &[(2000, SelfIdentifying)],
            false,
        ),
        (
            "nothing learned, a limit, then below the floor",
            None,
            None,
            &[(6000, SelfIdentifying), (2000, SelfIdentifying)],
            false,
        ),
        (
            "nothing learned, below the floor after another field",
            None,
            Some(TEMPERATURE),
            &[(2000, SelfIdentifying)],
            false,
        ),
    ];
    for (name, acting, repaired_before, refusals, holds) in rows {
        let router = router();
        if let Some(ceiling) = acting {
            teach_ceiling(&router, ceiling);
        }
        let mut budget = RepairBudget::per_request();
        let mut refuse = |plan: &mut FieldRepairPlan<'_>, limit, tier| {
            let _injection = provisional::inject_value_with_tier(
                MAX_TOKENS,
                RejectionValue::Ceiling(limit),
                tier,
            );
            let applied = apply(plan, &mut three_field_req(), &mut budget, 400);
            assert!(applied.is_some(), "{name}: repaired");
        };
        let mut first = plan(&router, &three_field_req(), FieldSettlementMode::Settling);
        if let Some(path) = repaired_before {
            let mut other = RepairBudget::per_request();
            let applied = apply_field(&mut first, &mut three_field_req(), &mut other, path);
            assert!(applied.is_some(), "{name}: premise");
        }
        for (limit, tier) in refusals {
            refuse(&mut first, *limit, *tier);
        }
        let mut sibling = plan(&router, &three_field_req(), FieldSettlementMode::Settling);

        refuse(&mut sibling, 5000, SelfIdentifying);

        let sibling_limits = learned_ceilings(&mut sibling);
        let first_limits = learned_ceilings(&mut first);
        if holds {
            let last = refusals.last().map(|(limit, _)| *limit).expect("a refusal");
            assert_eq!(
                (first_limits, sibling_limits),
                (vec![last], vec![]),
                "{name}"
            );
        } else {
            assert_eq!(
                (first_limits, sibling_limits),
                (vec![], vec![5000]),
                "{name}"
            );
        }
    }
}

/// A step holds its row's slot only while it could still commit something. A
/// refused value answered by a drop teaches nothing, and neither does an
/// effort refused beside disabled thinking, so a request beside either learns
/// the row; the same repairs of a refusal that teaches keep it out.
///
/// Mutation check: read only the learnable value in `release_unteaching`, not
/// what the step's own refusal teaches -> red on both rows that teach nothing.
#[test]
fn a_step_that_teaches_nothing_leaves_its_slot_to_a_request_beside_it() {
    use RejectionKind::{InvalidValue, UnsupportedField};
    let drop_of = |kind| {
        move |plan: &mut FieldRepairPlan<'_>, req: &mut ChatRequest| {
            let named = NamedRejection {
                row: FieldRepairTable::default()
                    .row_for_path(TEMPERATURE)
                    .expect("a row"),
                tier: SignalTier::SelfIdentifying,
                kind,
                value: None,
                echoed_limit: None,
            };
            plan.apply_named(
                named,
                ThinkingShape::Unknown,
                req,
                &mut DispatchMeta::for_alias("default"),
                &mut RepairBudget::per_request(),
                &rejection(400),
            )
        }
    };
    let effort_beside = |thinking| {
        move |plan: &mut FieldRepairPlan<'_>, req: &mut ChatRequest| {
            let level = ("xhigh", ["high"].as_slice());
            apply_level(plan, req, &mut RepairBudget::per_request(), level, thinking)
        }
    };
    type Apply = Box<dyn Fn(&mut FieldRepairPlan<'_>, &mut ChatRequest) -> Option<u16>>;
    type Row = (&'static str, fn() -> ChatRequest, Apply, Apply, bool);
    let adaptive = ThinkingShape::Adaptive;
    let rows: [Row; 4] = [
        (
            "a refused value, dropped",
            three_field_req,
            Box::new(drop_of(InvalidValue)),
            Box::new(drop_of(UnsupportedField)),
            false,
        ),
        (
            "a refused field, dropped",
            three_field_req,
            Box::new(drop_of(UnsupportedField)),
            Box::new(drop_of(UnsupportedField)),
            true,
        ),
        (
            "an effort beside disabled thinking",
            || effort_req("xhigh"),
            Box::new(effort_beside(ThinkingShape::Disabled)),
            Box::new(effort_beside(adaptive)),
            false,
        ),
        (
            "an effort beside adaptive thinking",
            || effort_req("xhigh"),
            Box::new(effort_beside(adaptive)),
            Box::new(effort_beside(adaptive)),
            true,
        ),
    ];
    let learns = |plan: &mut FieldRepairPlan<'_>| {
        let settled = plan.commit_pending(&[], Instant::now());
        settled.into_iter().any(|step| step.learned.is_some())
    };
    for (name, req, first_repair, beside_repair, teaches) in rows {
        let router = router();
        let (mut sent, mut beside) = (req(), req());
        let mut first = plan(&router, &sent, FieldSettlementMode::Settling);
        assert!(first_repair(&mut first, &mut sent).is_some(), "{name}");
        let mut sibling = plan(&router, &beside, FieldSettlementMode::Settling);
        assert!(beside_repair(&mut sibling, &mut beside).is_some(), "{name}");

        let learned = (learns(&mut first), learns(&mut sibling));

        assert_eq!(learned, (teaches, !teaches), "{name}: (first, beside it)");
    }
}

/// A raise lets the ceiling's slot go, whatever limit was lowered before it
/// and however large the raised one is: the request teaches no limit, and one
/// beside it can.
///
/// Mutation check: answer the raised limit in `FieldEdit::verdict_value` ->
/// red (the raised limit is learned and the slot stays held).
#[test]
fn a_raised_limit_frees_the_ceilings_slot_and_commits_none_before_it() {
    const RAISED: u32 = 8192;
    let lowered_first = RejectionValue::Ceiling(6000);
    for before in [None, Some(lowered_first)] {
        let router = router();
        let mut req = three_field_req();
        req.max_tokens = Some(if before.is_some() {
            CLIENT_MAX_TOKENS
        } else {
            5000
        });
        let mut first = plan(&router, &req, FieldSettlementMode::Settling);
        let mut budget = RepairBudget::per_request();
        for value in before.into_iter().chain([RejectionValue::Minimum(RAISED)]) {
            let _injection = provisional::inject_value(MAX_TOKENS, value);
            assert!(
                apply(&mut first, &mut req, &mut budget, 400).is_some(),
                "{before:?}"
            );
        }
        assert_eq!(req.max_tokens, Some(RAISED), "premise");
        let mut beside = three_field_req();
        let mut sibling = plan(&router, &beside, FieldSettlementMode::Settling);
        let mut other = RepairBudget::per_request();
        assert!(apply_ceiling(&mut sibling, &mut beside, &mut other, 5000).is_some());

        assert_eq!(learned_ceilings(&mut sibling), [5000], "{before:?}");
        assert_eq!(learned_ceilings(&mut first), [0; 0], "{before:?}");
    }
}

/// A row the first repair released, then claimed by a sibling request, is
/// still repaired when it is refused: the step draws once and drops the
/// field, but holds no claim, so it commits nothing and the sibling keeps
/// the claim.
///
/// Mutation checks: answer `None` for `FieldAdmission::Contended` in `claim`
/// -> red (the refusal repairs nothing); admit a held slot in
/// `admit_provisional` -> red (the step claims and commits).
#[test]
fn a_released_row_a_sibling_claims_is_repaired_without_committing() {
    let router = router();
    let mut req = three_field_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    assert!(apply_field(&mut plan, &mut req, &mut budget, TEMPERATURE).is_some());
    // The first repair released top_p's guard, so a sibling claims it.
    let sibling = plan_or_none(&router, &top_p_req());
    let sibling_claims_top_p = |sibling: &Option<FieldRepairPlan<'_>>| {
        sibling
            .as_ref()
            .is_some_and(|plan| plan.claimed_paths() == vec![TOP_P])
    };
    assert!(
        sibling_claims_top_p(&sibling),
        "premise: the released slot admits a sibling"
    );
    let remaining = budget.remaining();

    let repaired = apply_field(&mut plan, &mut req, &mut budget, TOP_P);

    assert_eq!(repaired, Some(400), "the contended row is still repaired");
    assert_eq!(req.top_p, None, "the field is dropped");
    assert_eq!(budget.remaining(), remaining - 1, "one draw");
    assert_eq!(plan.pending_paths(), vec![TEMPERATURE, TOP_P]);
    assert_eq!(plan.pending_mintable(), vec![true, false]);
    let learned: Vec<_> = plan
        .commit_pending(&[], Instant::now())
        .into_iter()
        .map(|step| step.learned.map(|event| event.capability_key))
        .collect();
    let key = |path| crate::field_capability::field_capability_key(path).expect("a key");
    assert_eq!(learned, vec![Some(key(TEMPERATURE)), None]);
    assert!(
        sibling_claims_top_p(&sibling),
        "the sibling still holds top_p's claim"
    );
    assert!(
        !plan_or_none(&router, &top_p_req())
            .is_some_and(|plan| plan.claimed_paths().contains(&TOP_P)),
        "so a further sibling is refused it",
    );
}

/// A row the first repair released, with no sibling claiming it, is claimed
/// again by the step that repairs it, so that step holds the claim.
///
/// Mutation check: make `claim` return `Claim::Kept` unconditionally -> red
/// (the step holds no claim, so a sibling is granted it).
#[test]
fn a_released_row_is_claimed_again_by_the_step_that_repairs_it() {
    let router = router();
    let mut req = three_field_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    assert!(apply_field(&mut plan, &mut req, &mut budget, TEMPERATURE).is_some());

    let reclaimed = apply_field(&mut plan, &mut req, &mut budget, TOP_P);

    assert!(reclaimed.is_some(), "the freed slot is claimed again");
    assert_eq!(req.top_p, None);
    assert_eq!(plan.pending_mintable(), vec![true, true]);
    assert!(
        !plan_or_none(&router, &top_p_req())
            .is_some_and(|plan| plan.claimed_paths().contains(&TOP_P)),
        "and the step now holds that claim, so a sibling is refused",
    );
}

fn plan_or_none<'r>(router: &'r Router, req: &ChatRequest) -> Option<FieldRepairPlan<'r>> {
    router.plan_field_carry(
        &target(router, req),
        req,
        FieldSettlementMode::Settling,
        Instant::now(),
        &[],
    )
}

#[test]
fn commit_pending_commits_each_step_with_its_own_tier_value_and_status() {
    let router = router();
    let mut req = three_field_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let mut meta = DispatchMeta::for_alias("default");
    let target = target(&router, &req);
    {
        let _injection = provisional::inject_with_tier(TEMPERATURE, SignalTier::Inferred);
        assert!(apply(&mut plan, &mut req, &mut budget, 422).is_some());
    }
    router.note_field_repair(&mut meta, target.repair_target(), &mut plan);
    assert!(apply_ceiling(&mut plan, &mut req, &mut budget, 8192).is_some());
    router.note_field_repair(&mut meta, target.repair_target(), &mut plan);

    let settled = plan.commit_pending(&[], Instant::now());

    assert!(!plan.has_pending(), "the commit drains the steps");
    let handles: Vec<_> = settled
        .iter()
        .map(|step| step.handle.map(|h| h.0))
        .collect();
    assert_eq!(
        handles,
        vec![Some(0), Some(1)],
        "each step settles its own record"
    );
    let events: Vec<_> = settled
        .into_iter()
        .map(|step| step.learned.expect("each step persists its verdict"))
        .collect();
    let key = |path| crate::field_capability::field_capability_key(path).expect("a key");
    assert_eq!(events[0].capability_key, key(TEMPERATURE));
    assert_eq!(events[0].signal_tier, SignalTier::Inferred);
    assert_eq!(events[0].upstream_status, 422);
    assert_eq!(events[0].value, None);
    assert_eq!(events[1].capability_key, key(MAX_TOKENS));
    assert_eq!(events[1].signal_tier, SignalTier::SelfIdentifying);
    assert_eq!(events[1].upstream_status, 400);
    assert_eq!(events[1].value, Some(crate::VerdictValue::Ceiling(8192)));
}

#[test]
fn a_non_settling_plan_commits_nothing_and_holds_no_claim() {
    let router = router();
    let mut req = three_field_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::NonSettling);
    let mut budget = RepairBudget::per_request();
    assert!(apply_field(&mut plan, &mut req, &mut budget, TEMPERATURE).is_some());
    assert!(apply_field(&mut plan, &mut req, &mut budget, TOP_P).is_some());

    assert!(
        plan_or_none(&router, &top_p_req()).is_some(),
        "no claim held: a settling sibling admits",
    );
    let settled = plan.commit_pending(&[], Instant::now());

    assert_eq!(settled.len(), 2);
    assert!(settled.iter().all(|step| step.learned.is_none()));
}

// -----------------------------------------------------------------------
// A ranked effort row: one step per refused level
// -----------------------------------------------------------------------

const EFFORT: &str = "output_config.effort";

/// A request whose only carried row is the effort at `level`.
fn effort_req(level: &str) -> ChatRequest {
    ChatRequest {
        temperature: None,
        top_p: None,
        max_tokens: None,
        reasoning: Some(routectl_core::ReasoningConfig {
            effort: Some(level.into()),
            ..Default::default()
        }),
        ..three_field_req()
    }
}

fn sent_level(req: &ChatRequest) -> Option<&str> {
    req.reasoning.as_ref().and_then(|r| r.effort.as_deref())
}

fn effort_path(level: &str) -> String {
    format!("{EFFORT}.{level}")
}

/// Repair a refusal of the `refused` level listing `listed`, sent beside
/// the thinking shape `thinking`.
fn apply_level(
    plan: &mut FieldRepairPlan<'_>,
    req: &mut ChatRequest,
    budget: &mut RepairBudget,
    level: (&str, &[&str]),
    thinking: ThinkingShape,
) -> Option<u16> {
    apply_level_answering(plan, req, budget, level, thinking, &rejection(400))
}

/// [`apply_level`], the refusal itself being `answer`.
fn apply_level_answering(
    plan: &mut FieldRepairPlan<'_>,
    req: &mut ChatRequest,
    budget: &mut RepairBudget,
    (refused, listed): (&str, &[&str]),
    thinking: ThinkingShape,
    answer: &Error,
) -> Option<u16> {
    let row = FieldRepairTable::default()
        .row_for_path(&effort_path(refused))
        .expect("a ranked row");
    let levels = listed
        .iter()
        .map(|level| EffortRank::of_token(level).expect("a rank member").bit())
        .fold(0, |mask, bit| mask | bit);
    let named = NamedRejection {
        row,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::InvalidValue,
        value: Some(RejectionValue::Levels(levels)),
        echoed_limit: None,
    };
    plan.apply_named(
        named,
        thinking,
        req,
        &mut DispatchMeta::for_alias("default"),
        budget,
        answer,
    )
}

/// Whether a sibling request at `level` is granted that level's claim. A
/// sibling refused the claim may still carry the row guardless, so the
/// question is asked of the claimed rows, not of every candidate.
fn sibling_claims(router: &Router, level: &str) -> bool {
    let path = effort_path(level);
    plan_or_none(router, &effort_req(level))
        .is_some_and(|sibling| sibling.claimed_paths().contains(&path.as_str()))
}

/// A refusal of the level a ranked repair wrote adds a step on that level's
/// row beside the first, claimed on the request's behalf for its own key:
/// each step holds its level's claim, each draws, and once proven each
/// commits the level that finally went out under its own key.
///
/// Mutation checks: refuse a pending row in `is_unsent` -> red
/// (the second refusal repairs nothing); commit each step's own written value
/// instead of `proven_value` -> red (`max` learns `xhigh`).
#[test]
fn each_refused_level_adds_its_own_step_and_commits_the_level_that_went_out() {
    let router = router();
    let mut req = effort_req("max");
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let adaptive = ThinkingShape::Adaptive;
    let first = ("max", ["high", "low", "medium", "xhigh"].as_slice());
    assert!(apply_level(&mut plan, &mut req, &mut budget, first, adaptive).is_some());
    assert_eq!(sent_level(&req), Some("xhigh"), "premise");

    let second = ("xhigh", ["high", "low", "medium"].as_slice());
    let applied = apply_level(&mut plan, &mut req, &mut budget, second, adaptive);

    assert_eq!(applied, Some(400));
    assert_eq!(sent_level(&req), Some("high"));
    assert_eq!(budget.spent(), 2, "each step draws");
    let (max, xhigh) = (effort_path("max"), effort_path("xhigh"));
    assert_eq!(plan.pending_paths(), vec![max.as_str(), xhigh.as_str()]);
    for level in ["max", "xhigh"] {
        assert!(
            !sibling_claims(&router, level),
            "{level}: its step holds the claim",
        );
    }
    let learned: Vec<_> = plan
        .commit_pending(&[], Instant::now())
        .into_iter()
        .map(|step| {
            let event = step.learned.expect("each step learns");
            (event.capability_key, event.value)
        })
        .collect();
    let key = |path: &str| crate::field_capability::field_capability_key(path).expect("a key");
    let high = Some(crate::VerdictValue::Shape("high"));
    assert_eq!(learned, vec![(key(&max), high), (key(&xhigh), high)]);
}

/// Each step commits only where its own refusal may be learned: one sent
/// beside a disabled thinking commits nothing, while the next commits.
#[test]
fn each_ranked_step_commits_under_its_own_mintable_bit() {
    let router = router();
    let mut req = effort_req("max");
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let first = ("max", ["high", "xhigh"].as_slice());
    let second = ("xhigh", ["high"].as_slice());
    assert!(
        apply_level(
            &mut plan,
            &mut req,
            &mut budget,
            first,
            ThinkingShape::Disabled
        )
        .is_some()
    );
    assert!(
        apply_level(
            &mut plan,
            &mut req,
            &mut budget,
            second,
            ThinkingShape::Adaptive
        )
        .is_some()
    );

    let learned: Vec<_> = plan
        .commit_pending(&[], Instant::now())
        .into_iter()
        .map(|step| step.learned.map(|event| event.value))
        .collect();

    assert_eq!(
        learned,
        vec![None, Some(Some(crate::VerdictValue::Shape("high")))]
    );
}

/// The body of a committed rejection capture.
fn captured_body(fixture: &str) -> String {
    let fixture: serde_json::Value = serde_json::from_str(fixture).expect("the fixture is JSON");
    fixture["body"].as_str().expect("a body").to_string()
}

/// An anthropic-api error envelope of `kind` carrying `message`.
fn envelope(kind: &str, message: &str) -> String {
    serde_json::json!({"type": "error", "error": {"type": kind, "message": message}}).to_string()
}

const LEVEL_REFUSAL: &str =
    "This model does not support effort level 'xhigh'. Supported levels: high, low, medium.";

/// With thinking absent, a repaired `xhigh` may be learned only from a
/// refusal stating that the model does not support `xhigh`; the statement
/// changes nothing beside any other thinking shape. Every row is repaired
/// alike.
///
/// Mutation checks: drop the refusal's reading from `ranked_refusal_mints`
/// -> red on "captured, thinking absent"; learn every absent-thinking step ->
/// red on each other absent row; ignore the quoted level -> red on "quotes
/// another level".
#[test]
fn a_step_beside_absent_thinking_is_learnable_only_from_a_refusal_stating_its_level() {
    use ThinkingShape::{
        Absent, Adaptive, BetweenTools, Disabled, Enabled, NoThinkingObject, Unknown,
    };
    let captured = captured_body(include_str!(
        "../../tests/fixtures/rejections/anthropic-api/effort-xhigh-unsupported-thinking-absent-opus-4-5.json"
    ));
    let thinking_refused = captured_body(include_str!(
        "../../tests/fixtures/rejections/anthropic-api/effort-xhigh-thinking-disabled-opus-5-5.json"
    ));
    let invalid = |message: &str| envelope("invalid_request_error", message);
    let rows = [
        (
            "captured, thinking absent",
            Absent,
            400,
            captured.clone(),
            true,
        ),
        ("captured, disabled", Disabled, 400, captured.clone(), false),
        (
            "captured, between_tools",
            BetweenTools,
            400,
            captured.clone(),
            false,
        ),
        (
            "captured, unknown shape",
            Unknown,
            400,
            captured.clone(),
            false,
        ),
        ("captured, adaptive", Adaptive, 400, captured.clone(), true),
        ("captured, enabled", Enabled, 400, captured.clone(), true),
        (
            "captured, no object",
            NoThinkingObject,
            400,
            captured.clone(),
            true,
        ),
        ("adaptive, unstated", Adaptive, 400, "{}".into(), true),
        ("enabled, unstated", Enabled, 400, "{}".into(), true),
        (
            "no object, unstated",
            NoThinkingObject,
            400,
            "{}".into(),
            true,
        ),
        (
            "quotes another level",
            Absent,
            400,
            invalid(&LEVEL_REFUSAL.replace("xhigh", "max")),
            false,
        ),
        (
            "a value list",
            Absent,
            400,
            invalid("output_config.effort: Input should be 'low', 'medium' or 'high'"),
            false,
        ),
        (
            "conditional on thinking",
            Absent,
            400,
            invalid(&LEVEL_REFUSAL.replace("'xhigh'.", "'xhigh' without thinking.")),
            false,
        ),
        (
            "a condition after the levels",
            Absent,
            400,
            invalid(&format!("{LEVEL_REFUSAL} Enable thinking to use it.")),
            false,
        ),
        ("a thinking refusal", Absent, 400, thinking_refused, false),
        (
            "another error type",
            Absent,
            400,
            envelope("api_error", LEVEL_REFUSAL),
            false,
        ),
        ("another status", Absent, 500, captured, false),
        ("not JSON", Absent, 400, LEVEL_REFUSAL.into(), false),
        ("no message", Absent, 400, "{}".into(), false),
    ];

    for (name, thinking, status, body, mints) in rows {
        let router = router();
        let mut req = effort_req("xhigh");
        let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
        let mut budget = RepairBudget::per_request();
        let answer = Error::upstream("p1", status, body);

        let applied = apply_level_answering(
            &mut plan,
            &mut req,
            &mut budget,
            ("xhigh", &["high", "low", "medium"]),
            thinking,
            &answer,
        );

        assert_eq!(applied, Some(status), "{name}: repaired either way");
        assert_eq!(sent_level(&req), Some("high"), "{name}");
        assert_eq!(plan.pending_mintable(), vec![mints], "{name}");
    }
}

/// The replacement is never a level the request already sent: `medium`
/// refused listing `high, low` moves up to `high`, not back to the refused
/// `low`, and a refusal whose list holds only levels already sent repairs
/// nothing and draws nothing.
///
/// Mutation check: exclude only the refused level in `ranked_edit_value`
/// (drop `sent`) -> red (the second repair goes back to `low`).
#[test]
fn a_level_already_sent_is_never_picked_again() {
    let router = router();
    let mut req = effort_req("low");
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let adaptive = ThinkingShape::Adaptive;
    let low = ("low", ["high", "medium"].as_slice());
    assert!(apply_level(&mut plan, &mut req, &mut budget, low, adaptive).is_some());
    assert_eq!(
        sent_level(&req),
        Some("medium"),
        "premise: nearest lower is none, so higher"
    );

    let medium = ("medium", ["high", "low"].as_slice());
    assert!(apply_level(&mut plan, &mut req, &mut budget, medium, adaptive).is_some());

    assert_eq!(sent_level(&req), Some("high"), "low was already sent");
    let spent = budget.spent();
    let high = ("high", ["low", "medium"].as_slice());
    assert_eq!(
        apply_level(&mut plan, &mut req, &mut budget, high, adaptive),
        None
    );
    assert_eq!(sent_level(&req), Some("high"), "nothing left to pick");
    assert_eq!(budget.spent(), spent, "no draw");
}

/// When a sibling request holds the replacement level's claim, the refusal of
/// that level is still repaired: the step draws and writes the next level,
/// but holds no claim, so it learns nothing and its commit leaves the
/// sibling's claim where it is. The earlier step still learns.
///
/// Mutation checks: make `claim` answer `None` for a held replacement again
/// -> red (the refusal repairs nothing); mint the unheld step in
/// `install_step` -> red on `pending_mintable`.
#[test]
fn a_sibling_holding_the_replacement_levels_claim_repairs_without_learning() {
    let router = router();
    let mut req = effort_req("max");
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let adaptive = ThinkingShape::Adaptive;
    let first = ("max", ["high", "xhigh"].as_slice());
    assert!(apply_level(&mut plan, &mut req, &mut budget, first, adaptive).is_some());
    let sibling = plan_or_none(&router, &effort_req("xhigh"));
    assert!(
        sibling.as_ref().is_some_and(|plan| plan
            .candidate_paths()
            .contains(&effort_path("xhigh").as_str())),
        "premise: the sibling claims xhigh",
    );
    let spent = budget.spent();

    let second = ("xhigh", ["high"].as_slice());
    let repaired = apply_level(&mut plan, &mut req, &mut budget, second, adaptive);

    assert_eq!(repaired, Some(400));
    assert_eq!(sent_level(&req), Some("high"));
    assert_eq!(budget.spent(), spent + 1, "the step draws");
    let (max, xhigh) = (effort_path("max"), effort_path("xhigh"));
    assert_eq!(plan.pending_paths(), vec![max.as_str(), xhigh.as_str()]);
    assert_eq!(plan.pending_mintable(), vec![true, false]);
    let learned: Vec<_> = plan
        .commit_pending(&[], Instant::now())
        .into_iter()
        .map(|step| step.learned.map(|event| event.capability_key))
        .collect();
    let key = |path: &str| crate::field_capability::field_capability_key(path).expect("a key");
    assert_eq!(learned, vec![Some(key(&max)), None]);
    assert!(
        !sibling_claims(&router, "xhigh"),
        "the sibling still holds xhigh's claim",
    );
    drop(sibling);
    assert!(sibling_claims(&router, "xhigh"), "and releases it itself");
}

/// A replacement level on which a learned verdict already acts is repaired
/// the same way: the step holds no claim, learns nothing, and leaves the
/// acting verdict standing.
#[test]
fn an_acting_verdict_on_the_replacement_level_repairs_without_learning() {
    let router = router();
    let adaptive = ThinkingShape::Adaptive;
    let mut taught = effort_req("xhigh");
    let mut teacher = plan(&router, &taught, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let xhigh_refused = ("xhigh", ["high"].as_slice());
    assert!(
        apply_level(
            &mut teacher,
            &mut taught,
            &mut budget,
            xhigh_refused,
            adaptive
        )
        .is_some()
    );
    let event = teacher
        .commit_pending(&[], Instant::now())
        .pop()
        .and_then(|step| step.learned)
        .expect("premise: xhigh learns high");
    assert!(router.acknowledge_durable_field_confirmation(
        &event.state_key,
        &event.capability_key,
        &event.provider_kind,
        event.persistence_generation,
        event.incarnation,
        event.observations,
    ));
    drop(teacher);
    let xhigh_key = crate::field_verdict::FieldVerdictKey::from_capability_key(
        crate::state_key::StateKey::parse(&event.state_key).expect("a lane"),
        event.capability_key.clone(),
        event.provider_kind.clone(),
    );
    let acting = || {
        router
            .field_verdicts()
            .is_negative_acting(&xhigh_key, Instant::now())
    };
    assert!(acting(), "premise: the verdict acts");
    let mut req = effort_req("max");
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let max_refused = ("max", ["high", "xhigh"].as_slice());
    assert!(apply_level(&mut plan, &mut req, &mut budget, max_refused, adaptive).is_some());

    let repaired = apply_level(&mut plan, &mut req, &mut budget, xhigh_refused, adaptive);

    assert_eq!(repaired, Some(400));
    assert_eq!(sent_level(&req), Some("high"));
    assert_eq!(plan.pending_mintable(), vec![true, false]);
    let learned: Vec<_> = plan
        .commit_pending(&[], Instant::now())
        .into_iter()
        .map(|step| step.learned.is_some())
        .collect();
    assert_eq!(learned, vec![true, false]);
    assert!(acting(), "the acting verdict stands");
}

/// The first ranked step on a level a sibling request claims is repaired
/// like any contended row: the refusal draws once and writes a listed level,
/// but the step holds no claim, so it commits nothing and the sibling keeps
/// the level's claim.
///
/// Mutation checks: answer `None` for `FieldAdmission::Contended` in `claim`
/// -> red (the refusal repairs nothing); admit a held slot in
/// `admit_provisional` -> red (the step claims and commits).
#[test]
fn a_first_refused_level_a_sibling_claims_is_repaired_without_committing() {
    let router = router();
    let sibling = plan_or_none(&router, &effort_req("max"));
    let max = effort_path("max");
    let sibling_claims_max = |sibling: &Option<FieldRepairPlan<'_>>| {
        sibling
            .as_ref()
            .is_some_and(|plan| plan.claimed_paths().contains(&max.as_str()))
    };
    assert!(
        sibling_claims_max(&sibling),
        "premise: the sibling claims max"
    );
    let mut req = ChatRequest {
        temperature: Some(0.5),
        ..effort_req("max")
    };
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let first = ("max", ["high", "xhigh"].as_slice());

    let repaired = apply_level(
        &mut plan,
        &mut req,
        &mut budget,
        first,
        ThinkingShape::Adaptive,
    );

    assert_eq!(repaired, Some(400));
    assert_eq!(sent_level(&req), Some("xhigh"), "a listed level is written");
    assert_eq!(budget.spent(), 1, "one draw");
    assert_eq!(plan.pending_paths(), vec![max.as_str()]);
    let learned: Vec<_> = plan
        .commit_pending(&[], Instant::now())
        .into_iter()
        .map(|step| step.learned.is_some())
        .collect();
    assert_eq!(learned, vec![false], "nothing is committed");
    assert!(
        sibling_claims_max(&sibling),
        "the sibling still holds max's claim"
    );
    assert!(
        !sibling_claims(&router, "max"),
        "so a further sibling is refused it"
    );
}

/// A committed effort refused later in the request is repaired again at a
/// level this target was not sent, and at none it was.
#[test]
fn a_committed_effort_is_repaired_again_only_at_a_level_not_sent_yet() {
    let router = router();
    let mut req = effort_req("max");
    let mut plan = plan(&router, &req, FieldSettlementMode::NonSettling);
    let mut budget = RepairBudget::per_request();
    let adaptive = ThinkingShape::Adaptive;
    let first = ("max", ["high", "xhigh"].as_slice());
    assert!(apply_level(&mut plan, &mut req, &mut budget, first, adaptive).is_some());
    assert_eq!(plan.commit_pending(&[], Instant::now()).len(), 1, "premise");

    let sent_already = ("xhigh", ["max"].as_slice());
    assert_eq!(
        apply_level(&mut plan, &mut req, &mut budget, sent_already, adaptive),
        None
    );
    assert_eq!(sent_level(&req), Some("xhigh"));

    let unsent = ("xhigh", ["high"].as_slice());
    assert!(apply_level(&mut plan, &mut req, &mut budget, unsent, adaptive).is_some());
    assert_eq!(sent_level(&req), Some("high"));
}

/// A request whose native thinking carrier is `{type: enabled}`.
fn thinking_enabled_req() -> ChatRequest {
    thinking_req(serde_json::json!({"type": "enabled", "budget_tokens": 2048}))
}

/// A request whose native thinking carrier is `thinking`.
fn thinking_req(thinking: serde_json::Value) -> ChatRequest {
    let mut req = three_field_req();
    req.temperature = None;
    req.top_p = None;
    req.reasoning = Some(routectl_core::ReasoningConfig {
        effort: Some("high".into()),
        max_tokens: Some(2048),
        exclude: Some(false),
        enabled: Some(true),
    });
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(
        routectl_core::ThinkingObject::from_client(thinking).expect("an object builds a carrier"),
    );
    req
}

/// The row of a refused `disabled` can hold `adaptive` but not `enabled`: its
/// slot is held while the request sends `adaptive` and free once a second
/// repair sends `enabled`, which the adaptive row alone learns.
///
/// Mutation check: release only steps on the repaired row in
/// `release_unteaching` -> red (the disabled row's slot stays held).
#[test]
fn a_thinking_type_row_lets_its_slot_go_when_the_request_sends_a_type_it_cannot_hold() {
    let router = router();
    let client = thinking_req(serde_json::json!({"type": "disabled"}));
    let mut req = client.clone();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let mut refuse = |refused: &str, named: &'static str, plan: &mut FieldRepairPlan<'_>| {
        let _injection = provisional::inject_value(refused, RejectionValue::Shape(named));
        assert!(
            apply(plan, &mut req, &mut budget, 400).is_some(),
            "{refused}"
        );
    };
    let (disabled, adaptive, enabled) = (
        "thinking.type.disabled",
        "thinking.type.adaptive",
        "thinking.type.enabled",
    );
    let is_free = || {
        plan_or_none(&router, &client).is_some_and(|plan| plan.claimed_paths().contains(&disabled))
    };

    refuse(disabled, adaptive, &mut plan);
    assert!(!is_free(), "held while adaptive is sent");
    refuse(adaptive, enabled, &mut plan);
    assert!(is_free(), "free once enabled is sent");

    let learned: Vec<_> = plan
        .commit_pending(&[], Instant::now())
        .into_iter()
        .map(|step| step.learned.map(|event| event.value))
        .collect();
    assert_eq!(
        learned,
        vec![None, Some(Some(crate::VerdictValue::Shape(enabled)))]
    );
    assert_eq!(router.field_verdicts().snapshot_len(), 1);
}

/// The two thinking-type rows name one field: a request rewritten from
/// `enabled` to `adaptive` is not sent back to `enabled` when a refusal of
/// `adaptive` names it.
#[test]
fn a_thinking_type_already_refused_is_not_sent_again_by_the_other_row() {
    let router = router();
    let mut req = thinking_enabled_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    let mut refuse = |refused: &str, named: &'static str, req: &mut ChatRequest| {
        let _injection = provisional::inject_value(refused, RejectionValue::Shape(named));
        apply(&mut plan, req, &mut budget, 400)
    };
    let (enabled, adaptive) = ("thinking.type.enabled", "thinking.type.adaptive");
    assert!(refuse(enabled, adaptive, &mut req).is_some(), "premise");
    let sent = serde_json::to_value(&req).expect("serializable");

    assert_eq!(refuse(adaptive, enabled, &mut req), None);

    assert_eq!(serde_json::to_value(&req).expect("serializable"), sent);
    assert_eq!(budget.spent(), 1, "no draw");
}

/// A committed field refused later in the request is repaired again: its new
/// limit replaces the one the commit learned, while a removed field stays
/// removed. The plan reads as having applied a repair once nothing is pending.
///
/// Mutation check: empty `history` in `commit_pending` -> red on the repeat.
#[test]
fn a_committed_ceiling_is_replaced_by_a_lower_one_and_never_by_one_sent_already() {
    let router = router();
    let mut req = three_field_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    assert!(!plan.has_applied(), "premise: nothing applied yet");
    let mut limits = Vec::new();
    for limit in [8192, 4096] {
        let applied = apply_ceiling(&mut plan, &mut req, &mut budget, limit);
        assert!(applied.is_some(), "{limit}");
        assert_eq!(req.max_tokens, Some(limit));
        let settled = plan.commit_pending(&[], Instant::now());
        limits.extend(
            settled
                .into_iter()
                .map(|step| step.learned.map(|event| (event.value, event.observations))),
        );
    }

    let limit = |limit| Some((Some(crate::VerdictValue::Ceiling(limit)), 1));
    assert_eq!(limits, vec![limit(8192), limit(4096)]);
    req.max_tokens = Some(CLIENT_MAX_TOKENS);
    let spent = budget.spent();
    assert_eq!(
        apply_ceiling(&mut plan, &mut req, &mut budget, 8192),
        None,
        "a limit this target was sent"
    );
    assert_eq!(budget.spent(), spent, "no draw");
    assert!(!plan.has_pending());
    assert!(plan.has_applied(), "a drained plan still applied a repair");
}

/// A refusal that names a removed field again repairs nothing, even while the
/// request carries the field.
#[test]
fn a_removed_field_is_never_repaired_again() {
    let router = router();
    let mut req = three_field_req();
    let mut plan = plan(&router, &req, FieldSettlementMode::Settling);
    let mut budget = RepairBudget::per_request();
    assert!(apply_field(&mut plan, &mut req, &mut budget, TEMPERATURE).is_some());
    req.temperature = Some(0.5);

    assert_eq!(
        apply_field(&mut plan, &mut req, &mut budget, TEMPERATURE),
        None
    );
    assert_eq!(budget.spent(), 1, "no draw");
}
