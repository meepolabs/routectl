//! What `OpeningMeter::settle_completed` teaches the store's ratio maps,
//! through a real store and Router: admit, render the terminal, settle,
//! then read the store.

use routectl_core::ChatRequest;
use routectl_core::test_utils::user_msg;
use routectl_router::{Router, estimate_request};

use super::OpeningMeter;
use super::tests::{ALIAS, finish_chunk, render_through, router, served_meta};
use crate::ingress::anthropic::context_anchor::ratio::RATIO_SAMPLE_FLOOR_TOKENS;
use crate::ingress::anthropic::context_anchor::{
    AnchorKey, ContextAnchorStore, RatioSnapshot, SettleOutcome,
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
