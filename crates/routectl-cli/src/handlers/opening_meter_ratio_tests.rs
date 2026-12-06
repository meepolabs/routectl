//! What `OpeningMeter::settle_completed` teaches the store's ratio maps,
//! and how the next admission opens on them, through a real store and
//! Router: admit, render the terminal, settle, then read the store or admit
//! the next turn.

use routectl_core::test_utils::{assistant_text_msg, user_msg};
use routectl_core::{ChatRequest, Message, SystemBlock, SystemContent};
use routectl_router::{Router, estimate_request};

use super::OpeningMeter;
use super::tests::{ALIAS, finish_chunk, render_through, router, selection_of, served_meta};
use crate::ingress::anthropic::context_anchor::ratio::{RATIO_SAMPLE_FLOOR_TOKENS, apply_ratio};
use crate::ingress::anthropic::context_anchor::{
    AnchorKey, AppliedRatio, ContextAnchorStore, MissReason, OpeningReason, OpeningSource,
    RatioSnapshot, RequestIdentity, SettleOutcome,
};

const SESSION: &str = "ratio-session";

/// A request well over the sample floor: more than 4096 serialized bytes.
fn padded(session: Option<&str>) -> ChatRequest {
    let mut req = ChatRequest {
        model: ALIAS.into(),
        messages: vec![user_msg(&"padding ".repeat(1_500))].into(),
        stream: Some(true),
        ..Default::default()
    };
    req.routectl_internal.inbound_session_key = session.map(str::to_string);
    req
}

fn raw_total(req: &ChatRequest) -> u64 {
    let total = estimate_request(req).total;
    assert!(
        total >= RATIO_SAMPLE_FLOOR_TOKENS,
        "premise: padded past the floor"
    );
    total
}

fn snapshot(store: &ContextAnchorStore) -> RatioSnapshot {
    let key = AnchorKey::new(SESSION, ALIAS).expect("key within bounds");
    store.ratio_snapshot(Some(&key), ALIAS)
}

/// Admit `req`, bind the served lane when `served`, render a finish chunk
/// reporting `terminal`, and settle.
fn settle(
    store: &ContextAnchorStore,
    router: &Router,
    req: &ChatRequest,
    served: bool,
    terminal: u32,
) -> SettleOutcome {
    let mut meter = OpeningMeter::admit(store, router, req);
    if served {
        meter.served_opening(&served_meta(), router);
    }
    render_through(&mut meter, vec![finish_chunk(Some(terminal))]);
    meter.settle_completed()
}

#[tokio::test]
async fn a_completed_padded_turn_stores_the_pair_ratio_and_the_model_average() {
    // Arrange
    let store = ContextAnchorStore::new();
    let router = router().await;
    let req = padded(Some(SESSION));
    let raw = raw_total(&req);
    let terminal = 3 * raw / 2;

    // Act
    let anchor = settle(
        &store,
        &router,
        &req,
        true,
        u32::try_from(terminal).expect("fits"),
    );

    // Assert
    let expected = terminal * 1_000 / raw;
    assert_eq!(anchor, SettleOutcome::Published);
    assert_eq!(
        snapshot(&store),
        RatioSnapshot {
            pair_permille: Some(expected),
            model_permille: Some(expected),
        }
    );
}

#[tokio::test]
async fn an_unkeyed_turn_stores_the_model_average_only() {
    // Arrange
    let store = ContextAnchorStore::new();
    let router = router().await;
    let req = padded(None);
    let raw = raw_total(&req);

    // Act
    let anchor = settle(
        &store,
        &router,
        &req,
        true,
        u32::try_from(raw).expect("fits"),
    );

    // Assert
    assert_eq!(anchor, SettleOutcome::NotPublished);
    assert_eq!(store.pair_ratio_count(), 0);
    assert!(store.is_empty());
    assert_eq!(
        store.ratio_snapshot(None, ALIAS).model_permille,
        Some(1_000)
    );
}

#[tokio::test]
async fn a_meter_dropped_unsettled_stores_nothing() {
    // Arrange: one keyed and one unkeyed turn, both rendered to the finish.
    let store = ContextAnchorStore::new();
    let router = router().await;
    for req in [padded(Some(SESSION)), padded(None)] {
        let raw = raw_total(&req);
        let mut meter = OpeningMeter::admit(&store, &router, &req);
        meter.served_opening(&served_meta(), &router);
        render_through(
            &mut meter,
            vec![finish_chunk(Some(u32::try_from(raw).expect("fits")))],
        );

        // Act
        drop(meter);
    }

    // Assert
    assert_eq!(store.pair_ratio_count(), 0);
    assert_eq!(store.model_ratio_count(), 0);
}

#[tokio::test]
async fn a_settle_with_no_served_lane_stores_nothing() {
    // (case, session)
    let rows = [("keyed", Some(SESSION)), ("unkeyed", None)];
    for (case, session) in rows {
        // Arrange
        let store = ContextAnchorStore::new();
        let router = router().await;
        let req = padded(session);
        let raw = raw_total(&req);

        // Act
        settle(
            &store,
            &router,
            &req,
            false,
            u32::try_from(raw).expect("fits"),
        );

        // Assert
        assert_eq!(store.pair_ratio_count(), 0, "{case}");
        assert_eq!(store.model_ratio_count(), 0, "{case}");
    }
}

#[tokio::test]
async fn a_turn_under_the_floor_stores_no_ratio_but_still_anchors() {
    let store = ContextAnchorStore::new();
    let router = router().await;
    let mut req = padded(Some(SESSION));
    req.messages = vec![user_msg("short")].into();
    assert!(
        estimate_request(&req).total < RATIO_SAMPLE_FLOOR_TOKENS,
        "premise"
    );

    let anchor = settle(&store, &router, &req, true, 9_000);

    assert_eq!(anchor, SettleOutcome::Published, "positive control");
    assert_eq!(snapshot(&store), RatioSnapshot::default());
}

// ------------------------------------------------- opening on the ratio

/// A padded keyed request of `messages` whose first message repeats `word`.
fn padded_conversation(word: &str, turns: usize) -> ChatRequest {
    let mut messages: Vec<Message> = vec![user_msg(&format!("{word} ").repeat(1_500))];
    for turn in 0..turns {
        messages.push(assistant_text_msg(&format!("answer {turn}")));
        messages.push(user_msg(&format!("follow-up {turn}")));
    }
    ChatRequest {
        messages: messages.into(),
        ..padded(Some(SESSION))
    }
}

/// Settle `req` on the served lane with a terminal of `permille` x its raw
/// total, and answer the ratio the store learned.
fn learn(store: &ContextAnchorStore, router: &Router, req: &ChatRequest, permille: u64) -> u64 {
    let raw = raw_total(req);
    let terminal = u32::try_from(raw * permille / 1_000).expect("fits");
    assert_eq!(
        settle(store, router, req, true, terminal),
        SettleOutcome::Published
    );
    u64::from(terminal) * 1_000 / raw
}

/// Give the served lane a 1.5x learned correction, so a calibrated tier
/// that ran would answer.
fn seed_lane_calibration(router: &Router) {
    let served = served_meta();
    for i in 0..12_u64 {
        router.record_calibration_sample(
            served.served_provider_kind.as_deref(),
            served.served_upstream.as_deref(),
            Some(&format!("cohort-{}", i % 3)),
            1_000,
            1_500,
            std::time::SystemTime::now(),
        );
    }
}

#[tokio::test]
async fn a_prefix_changed_miss_opens_on_the_prior_turns_ratio() {
    // Arrange
    let store = ContextAnchorStore::new();
    let router = router().await;
    seed_lane_calibration(&router);
    let ratio = learn(&store, &router, &padded_conversation("padding", 0), 1_370);
    let rewritten = padded_conversation("rewrite", 1);
    let served = served_meta();
    let calibrated = router
        .calibrated_estimate(
            served.served_provider_kind.as_deref().expect("kind"),
            served.served_upstream.as_deref().expect("upstream"),
            raw_total(&rewritten),
        )
        .expect("positive control: the lane has a factor");

    // Act
    let mut meter = OpeningMeter::admit(&store, &router, &rewritten);
    let tokens = meter.served_opening(&served_meta(), &router);

    // Assert
    let raw = raw_total(&rewritten);
    let selection = selection_of(&meter);
    assert_eq!(selection.source, OpeningSource::SessionRatio);
    assert_eq!(
        selection.reason,
        OpeningReason::AnchorMiss(MissReason::PrefixChanged)
    );
    assert_eq!(tokens, apply_ratio(raw, ratio));
    assert_eq!(
        selection.applied_ratio,
        Some(AppliedRatio {
            raw,
            permille: ratio
        })
    );
    assert_ne!(tokens, meter.raw_tokens(), "fixture separates the tiers");
    assert_ne!(tokens, calibrated, "fixture separates the tiers");
}

#[tokio::test]
async fn a_strictly_anchored_next_turn_still_opens_on_the_anchor() {
    // Arrange: positive control for the ratio tier, same learned pair.
    let store = ContextAnchorStore::new();
    let router = router().await;
    let first = padded_conversation("padding", 0);
    let ratio = learn(&store, &router, &first, 1_370);
    let grown = padded_conversation("padding", 1);

    // Act
    let mut meter = OpeningMeter::admit(&store, &router, &grown);
    let tokens = meter.served_opening(&served_meta(), &router);

    // Assert
    let selection = selection_of(&meter);
    assert_eq!(selection.source, OpeningSource::Anchor);
    assert_eq!(selection.reason, OpeningReason::AnchorHit);
    assert_eq!(selection.applied_ratio, None);
    assert_ne!(tokens, apply_ratio(raw_total(&grown), ratio));
}

#[tokio::test]
async fn the_newer_turns_ratio_stays_when_the_older_turn_settles_last() {
    // Arrange: A then B admitted, B settles first, A last.
    let store = ContextAnchorStore::new();
    let router = router().await;
    let turn_a = padded_conversation("alpha", 0);
    let turn_b = padded_conversation("bravo", 1);
    let mut meter_a = OpeningMeter::admit(&store, &router, &turn_a);
    let mut meter_b = OpeningMeter::admit(&store, &router, &turn_b);
    let terminal = |req: &ChatRequest, permille: u64| {
        u32::try_from(raw_total(req) * permille / 1_000).expect("fits")
    };
    let (terminal_a, terminal_b) = (terminal(&turn_a, 1_800), terminal(&turn_b, 600));
    for meter in [&mut meter_a, &mut meter_b] {
        meter.served_opening(&served_meta(), &router);
    }
    render_through(&mut meter_b, vec![finish_chunk(Some(terminal_b))]);
    render_through(&mut meter_a, vec![finish_chunk(Some(terminal_a))]);
    assert_eq!(meter_b.settle_completed(), SettleOutcome::Published);
    assert_eq!(meter_a.settle_completed(), SettleOutcome::Superseded);
    let ratio_a = u64::from(terminal_a) * 1_000 / raw_total(&turn_a);
    let ratio_b = u64::from(terminal_b) * 1_000 / raw_total(&turn_b);
    assert_ne!(
        ratio_a, ratio_b,
        "premise: the turns teach different ratios"
    );
    let next = padded_conversation("charlie", 2);

    // Act
    let mut meter = OpeningMeter::admit(&store, &router, &next);
    let tokens = meter.served_opening(&served_meta(), &router);

    // Assert
    assert_eq!(selection_of(&meter).source, OpeningSource::SessionRatio);
    assert_eq!(tokens, apply_ratio(raw_total(&next), ratio_b));
}

/// `padded_conversation` led by a billing system block of `checksum_len`
/// characters: the anchor's normalized stream leaves it out, `total` does
/// not.
fn billed(word: &str, turns: usize, checksum_len: usize) -> ChatRequest {
    let billing = SystemBlock {
        kind: "text".into(),
        text: format!(
            "x-anthropic-billing-header: cch={};",
            "f".repeat(checksum_len)
        ),
        cache_control: None,
        citations: None,
        extras: serde_json::Map::new(),
    };
    ChatRequest {
        system: Some(SystemContent::Blocks(vec![billing])),
        ..padded_conversation(word, turns)
    }
}

#[tokio::test]
async fn the_ratio_is_learned_and_applied_on_the_raw_total() {
    // Arrange
    let store = ContextAnchorStore::new();
    let router = router().await;
    let first = billed("padding", 0, 6_000);
    let next = billed("rewrite", 1, 40);
    let ratio = learn(&store, &router, &first, 1_370);
    let normalized = |req: &ChatRequest| RequestIdentity::measure(req, None).normalized_estimate();
    let terminal = raw_total(&first) * 1_370 / 1_000;
    let on_normalized = apply_ratio(normalized(&next), terminal * 1_000 / normalized(&first));
    let on_total = apply_ratio(raw_total(&next), ratio);
    assert_ne!(
        on_total, on_normalized,
        "fixture separates the two quantities"
    );

    // Act
    let mut meter = OpeningMeter::admit(&store, &router, &next);
    let tokens = meter.served_opening(&served_meta(), &router);

    // Assert
    assert_eq!(selection_of(&meter).source, OpeningSource::SessionRatio);
    assert_eq!(tokens, on_total);
}

#[tokio::test]
async fn an_unresolved_head_lane_opens_on_the_pair_ratio_provisionally() {
    // Arrange: a requested model the route table does not resolve, whose
    // pair still learned a ratio from a turn served on a known lane.
    const UNROUTED: &str = "unrouted-model";
    let store = ContextAnchorStore::new();
    let router = router().await;
    let unrouted = |word| ChatRequest {
        model: UNROUTED.into(),
        ..padded_conversation(word, 0)
    };
    assert!(router.opening_lane(UNROUTED).is_none(), "premise");
    let first = unrouted("padding");
    let ratio = learn(&store, &router, &first, 1_370);
    let next = unrouted("rewrite");

    // Act
    let mut meter = OpeningMeter::admit(&store, &router, &next);
    let tokens = meter.provisional_opening(&router);

    // Assert
    let selection = selection_of(&meter);
    assert_eq!(selection.source, OpeningSource::SessionRatio);
    assert_eq!(selection.reason, OpeningReason::LaneUnresolved);
    assert!(selection.provisional);
    assert_eq!(tokens, apply_ratio(raw_total(&next), ratio));
}
