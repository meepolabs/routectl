//! The pair-ratio and model-ratio maps of the anchor store: admission at
//! settle, turn order for the pair, settle order for the model, bounds,
//! and a hostile fan-out over one store.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::Duration;

use routectl_core::ChatRequest;
use routectl_core::test_utils::user_msg;

use super::super::MAX_ANCHOR_MODEL_BYTES;
use super::super::ratio::{MODEL_RATIO_CAPACITY, RATIO_SAMPLE_FLOOR_TOKENS};
use super::{
    ANCHOR_CAPACITY, AnchorKey, AnchorLane, ContextAnchorStore, PendingAnchor, RatioSnapshot,
    RequestIdentity, SettleOutcome, TurnOutcome,
};

const MODEL: &str = "claude-opus";
/// A raw total that makes the permille equal the terminal input / 1000.
const RAW: u64 = 1_000_000;

fn lane() -> AnchorLane {
    AnchorLane {
        provider_kind: "anthropic".into(),
        nickname: "opus".into(),
        upstream_model: "claude-opus-4".into(),
        generation: 1,
    }
}

fn key(session: &str) -> AnchorKey {
    AnchorKey::new(session, MODEL).expect("key within bounds")
}

fn request() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![user_msg("hello")].into(),
        ..Default::default()
    }
}

fn completed(input: u64) -> TurnOutcome {
    TurnOutcome::Completed {
        served_lane: lane(),
        cache_inclusive_input: Some(input),
    }
}

fn snapshot(store: &ContextAnchorStore, session: &str) -> RatioSnapshot {
    store.ratio_snapshot(Some(&key(session)), MODEL)
}

/// Settle one keyed turn of `session` whose ratio is `permille`.
fn learn(store: &ContextAnchorStore, session: &str, permille: u64) {
    store
        .reserve_turn(key(session))
        .measure(&request(), None)
        .settle_measured(completed(permille * 1_000), RAW);
}

// ------------------------------------------------------------- admission

#[test]
fn a_turns_admission_reads_its_pairs_record_and_ratios_and_no_other_pairs() {
    // Arrange
    let store = ContextAnchorStore::new();
    learn(&store, "s", 870);
    learn(&store, "other", 1_400);

    // Act
    let own = store.reserve_turn(key("s")).admission();
    let cold = store.reserve_turn(key("cold")).admission();

    // Assert
    assert_eq!(
        own.record.expect("anchored").actual_input(),
        870_000,
        "the record of its own pair"
    );
    assert_eq!(own.ratios, snapshot(&store, "s"));
    assert_eq!(own.ratios.pair_permille, Some(870));
    assert!(cold.record.is_none());
    assert_eq!(cold.ratios.pair_permille, None);
    assert_eq!(
        cold.ratios.model_permille, own.ratios.model_permille,
        "the model average is shared by every pair of the model"
    );
}

#[test]
fn an_admitted_keyed_turn_stores_the_pair_ratio_and_seeds_the_model() {
    let store = ContextAnchorStore::new();
    let pending = store.reserve_turn(key("s")).measure(&request(), None);

    let settled = pending.settle_measured(completed(870_000), RAW);

    assert_eq!(settled.anchor, SettleOutcome::Published);
    assert_eq!(settled.ratios.pair, SettleOutcome::Published);
    assert_eq!(settled.ratios.model, SettleOutcome::Published);
    assert_eq!(
        snapshot(&store, "s"),
        RatioSnapshot {
            pair_permille: Some(870),
            model_permille: Some(870),
        }
    );
}

/// A pending turn whose request could not be fingerprinted: the identity
/// `digest_request` yields when serialization fails.
fn undigested_pending(store: &ContextAnchorStore, session: &str) -> PendingAnchor {
    PendingAnchor {
        ticket: store.reserve_turn(key(session)),
        identity: RequestIdentity {
            message_count: 1,
            digest: None,
            prior_prefix: None,
            normalized_bytes: 0,
            normalized_estimate: 0,
        },
    }
}

#[test]
fn an_admitted_keyed_turn_without_a_digest_stores_both_ratios_but_no_anchor() {
    let store = ContextAnchorStore::new();
    let pending = undigested_pending(&store, "s");
    assert_eq!(pending.identity().digest(), None, "premise: no digest");

    let settled = pending.settle_measured(completed(870_000), RAW);

    assert_eq!(settled.anchor, SettleOutcome::NotPublished);
    assert_eq!(settled.ratios.pair, SettleOutcome::Published);
    assert_eq!(settled.ratios.model, SettleOutcome::Published);
    assert!(store.get(&key("s")).is_none());
    assert_eq!(
        snapshot(&store, "s"),
        RatioSnapshot {
            pair_permille: Some(870),
            model_permille: Some(870),
        }
    );
}

#[test]
fn turns_that_carry_no_admissible_sample_store_no_ratio() {
    // (case, outcome, raw total)
    let rows = [
        ("raw 0", completed(5_000), 0),
        ("raw 1023", completed(5_000), RATIO_SAMPLE_FLOOR_TOKENS - 1),
        ("terminal 0", completed(0), RAW),
        (
            "no terminal input",
            TurnOutcome::Completed {
                served_lane: lane(),
                cache_inclusive_input: None,
            },
            RAW,
        ),
        ("failed", TurnOutcome::Failed, RAW),
        ("cancelled", TurnOutcome::Cancelled, RAW),
    ];
    for (case, outcome, raw) in rows {
        let store = ContextAnchorStore::new();
        let pending = store.reserve_turn(key("s")).measure(&request(), None);

        let settled = pending.settle_measured(outcome, raw);

        assert_eq!(settled.ratios.pair, SettleOutcome::NotPublished, "{case}");
        assert_eq!(settled.ratios.model, SettleOutcome::NotPublished, "{case}");
        assert_eq!(snapshot(&store, "s"), RatioSnapshot::default(), "{case}");
    }
}

#[test]
fn the_floor_admits_a_sample_of_exactly_1024_raw_tokens() {
    let store = ContextAnchorStore::new();
    let pending = store.reserve_turn(key("s")).measure(&request(), None);

    let settled = pending.settle_measured(completed(1_024), RATIO_SAMPLE_FLOOR_TOKENS);

    assert_eq!(settled.ratios.pair, SettleOutcome::Published);
    assert_eq!(snapshot(&store, "s").pair_permille, Some(1_000));
}

#[test]
fn an_out_of_band_sample_updates_the_pair_but_not_the_model() {
    let store = ContextAnchorStore::new();
    learn(&store, "s", 1_000);

    let pending = store.reserve_turn(key("s")).measure(&request(), None);
    let settled = pending.settle_measured(completed(90_000), RAW);

    assert_eq!(settled.ratios.pair, SettleOutcome::Published);
    assert_eq!(settled.ratios.model, SettleOutcome::NotPublished);
    assert_eq!(
        snapshot(&store, "s"),
        RatioSnapshot {
            pair_permille: Some(90),
            model_permille: Some(1_000),
        }
    );
}

#[test]
fn the_plain_settle_publishes_the_anchor_but_no_ratio() {
    let store = ContextAnchorStore::new();
    let pending = store.reserve_turn(key("s")).measure(&request(), None);

    let outcome = pending.settle(completed(870_000));

    assert_eq!(outcome, SettleOutcome::Published);
    assert!(store.get(&key("s")).is_some(), "positive control");
    assert_eq!(snapshot(&store, "s"), RatioSnapshot::default());
}

#[test]
fn the_model_average_moves_in_settle_order_across_pairs() {
    let store = ContextAnchorStore::new();

    learn(&store, "a", 1_000);
    learn(&store, "b", 1_500);

    assert_eq!(snapshot(&store, "a").model_permille, Some(1_100));
    assert_eq!(snapshot(&store, "a").pair_permille, Some(1_000));
    assert_eq!(snapshot(&store, "b").pair_permille, Some(1_500));
}

#[test]
fn the_model_average_follows_settle_order_not_turn_order() {
    // Arrange: turn A reserved before B; B settles first.
    let store = ContextAnchorStore::new();
    let older = store.reserve_turn(key("s")).measure(&request(), None);
    let newer = store.reserve_turn(key("s")).measure(&request(), None);
    newer.settle_measured(completed(1_500_000), RAW);

    // Act
    let late = older.settle_measured(completed(1_000_000), RAW);

    // Assert: the late sample still moves the model average.
    assert_eq!(late.ratios.model, SettleOutcome::Published);
    assert_eq!(snapshot(&store, "s").model_permille, Some(1_400));
}

// ------------------------------------------------------------- ordering

#[test]
fn an_older_turn_settling_last_cannot_replace_a_newer_pair_ratio() {
    // Arrange: A then B reserved; B publishes first.
    let store = ContextAnchorStore::new();
    let older = store.reserve_turn(key("s")).measure(&request(), None);
    let newer = store.reserve_turn(key("s")).measure(&request(), None);
    let first = newer.settle_measured(completed(1_200_000), RAW);
    assert_eq!(first.ratios.pair, SettleOutcome::Published);

    // Act
    let late = older.settle_measured(completed(800_000), RAW);

    // Assert
    assert_eq!(late.ratios.pair, SettleOutcome::Superseded);
    assert_eq!(snapshot(&store, "s").pair_permille, Some(1_200));
}

#[test]
fn a_newer_turn_with_no_admissible_sample_does_not_block_an_older_one() {
    let store = ContextAnchorStore::new();
    let older = store.reserve_turn(key("s")).measure(&request(), None);
    let newer = store.reserve_turn(key("s")).measure(&request(), None);
    newer.settle_measured(completed(5_000), RATIO_SAMPLE_FLOOR_TOKENS - 1);

    let late = older.settle_measured(completed(800_000), RAW);

    assert_eq!(late.ratios.pair, SettleOutcome::Published);
    assert_eq!(snapshot(&store, "s").pair_permille, Some(800));
}

#[test]
fn a_newer_anchor_without_a_ratio_does_not_block_an_older_ratio() {
    let store = ContextAnchorStore::new();
    let older = store.reserve_turn(key("s")).measure(&request(), None);
    let newer = store.reserve_turn(key("s")).measure(&request(), None);
    let newer_settled = newer.settle_measured(completed(500), 100);
    assert_eq!(newer_settled.anchor, SettleOutcome::Published);

    let late = older.settle_measured(completed(900_000), RAW);

    assert_eq!(late.anchor, SettleOutcome::Superseded);
    assert_eq!(late.ratios.pair, SettleOutcome::Published);
    assert_eq!(snapshot(&store, "s").pair_permille, Some(900));
}

#[test]
fn a_turn_at_or_below_the_pair_eviction_mark_is_refused() {
    // Arrange: an older turn is in flight while its pair's newer ratio is
    // evicted by other pairs.
    let store = ContextAnchorStore::new();
    let older = store.reserve_turn(key("s")).measure(&request(), None);
    learn(&store, "s", 1_200);
    for i in 0..ANCHOR_CAPACITY {
        learn(&store, &format!("filler-{i}"), 1_000);
    }
    assert_eq!(
        snapshot(&store, "s").pair_permille,
        None,
        "positive control: the newer pair ratio was evicted"
    );

    // Act
    let late = older.settle_measured(completed(800_000), RAW);

    // Assert
    assert_eq!(late.ratios.pair, SettleOutcome::Superseded);
    assert_eq!(snapshot(&store, "s").pair_permille, None);
}

#[test]
fn a_turn_reserved_after_a_pair_eviction_can_store_its_ratio() {
    let store = ContextAnchorStore::new();
    learn(&store, "s", 1_200);
    for i in 0..ANCHOR_CAPACITY {
        learn(&store, &format!("filler-{i}"), 1_000);
    }
    assert_eq!(
        snapshot(&store, "s").pair_permille,
        None,
        "positive control"
    );

    learn(&store, "s", 700);

    assert_eq!(snapshot(&store, "s").pair_permille, Some(700));
}

// ---------------------------------------------------------------- bounds

#[test]
fn the_pair_map_is_bounded_at_the_anchor_capacity() {
    let store = ContextAnchorStore::new();

    for i in 0..ANCHOR_CAPACITY + 3 {
        learn(&store, &format!("s-{i}"), 1_000);
    }

    assert_eq!(store.pair_ratio_count(), ANCHOR_CAPACITY);
    assert_eq!(store.pair_ratio_count(), 4096);
    assert_eq!(snapshot(&store, "s-0").pair_permille, None);
    assert_eq!(
        snapshot(&store, &format!("s-{}", ANCHOR_CAPACITY + 2)).pair_permille,
        Some(1_000)
    );
}

#[test]
fn the_model_map_is_bounded_and_evicts_the_least_recent_model() {
    let store = ContextAnchorStore::new();
    let models: Vec<String> = (0..MODEL_RATIO_CAPACITY + 3)
        .map(|i| format!("model-{i}"))
        .collect();

    for model in &models {
        let slot = store.model_ratio_slot(model).expect("bounded name");
        slot.settle(&completed(1_000_000), RAW);
    }

    assert_eq!(store.model_ratio_count(), MODEL_RATIO_CAPACITY);
    assert_eq!(store.ratio_snapshot(None, &models[0]).model_permille, None);
    let newest = models.last().expect("models");
    assert_eq!(
        store.ratio_snapshot(None, newest).model_permille,
        Some(1_000)
    );
}

#[test]
fn an_over_bound_model_name_is_neither_stored_nor_read() {
    let store = ContextAnchorStore::new();
    let at_bound = "m".repeat(MAX_ANCHOR_MODEL_BYTES);
    let over = "m".repeat(MAX_ANCHOR_MODEL_BYTES + 1);

    let at_bound_slot = store.model_ratio_slot(&at_bound).expect("at the bound");
    let stored = at_bound_slot.settle(&completed(1_000_000), RAW);

    assert_eq!(stored, SettleOutcome::Published, "positive control");
    assert_eq!(
        store.ratio_snapshot(None, &at_bound).model_permille,
        Some(1_000)
    );
    assert!(store.model_ratio_slot(&over).is_none());
    assert_eq!(store.ratio_snapshot(None, &over).model_permille, None);
    assert_eq!(store.model_ratio_count(), 1);
}

#[test]
fn an_unkeyed_slot_updates_only_the_model() {
    let store = ContextAnchorStore::new();
    let slot = store.model_ratio_slot(MODEL).expect("bounded");

    let outcome = slot.settle(&completed(1_100_000), RAW);

    assert_eq!(outcome, SettleOutcome::Published);
    assert_eq!(store.model_ratio_count(), 1);
    assert_eq!(store.pair_ratio_count(), 0);
    assert!(store.is_empty(), "no anchor either");
    assert_eq!(snapshot(&store, "s").model_permille, Some(1_100));
}

#[test]
fn ratios_publish_only_into_the_store_that_reserved_the_turn() {
    let issuing = ContextAnchorStore::new();
    let other = ContextAnchorStore::new();
    let pending = issuing.reserve_turn(key("s")).measure(&request(), None);

    pending.settle_measured(completed(1_000_000), RAW);

    assert_eq!(snapshot(&issuing, "s").pair_permille, Some(1_000));
    assert_eq!(snapshot(&other, "s"), RatioSnapshot::default());
}

// ---------------------------------------------------- hostile concurrency

/// The admitted permille of turn `index` (1-based), or `None` for the turns
/// whose raw total is under the floor.
const fn fan_out_permille(index: u64) -> Option<u64> {
    if index.is_multiple_of(3) {
        None
    } else {
        Some(index)
    }
}

#[test]
fn concurrent_settles_keep_the_highest_admitted_turn_and_stay_bounded() {
    // Arrange: every pair turn is reserved in a known order; each turn's
    // terminal encodes its own index as its permille (all below the model
    // band), and every third turn (the last one included) is under the
    // floor. Meanwhile other threads flood the model map with more names
    // than it holds, touching one shared model between floods.
    const TURNS: u64 = 96;
    const FLOODERS: usize = 8;
    const MODELS_PER_FLOODER: usize = 64;
    const SHARED_MODEL: &str = "shared-model";
    let store = Arc::new(ContextAnchorStore::new());
    let pendings: Vec<_> = (1..=TURNS)
        .map(|index| {
            (
                index,
                store.reserve_turn(key("s")).measure(&request(), None),
            )
        })
        .collect();
    let threads = pendings.len() + FLOODERS;
    let barrier = Arc::new(Barrier::new(threads));

    // Act
    let mut handles: Vec<_> = pendings
        .into_iter()
        .map(|(index, pending)| {
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let raw = if fan_out_permille(index).is_some() {
                    RAW
                } else {
                    RATIO_SAMPLE_FLOOR_TOKENS - 1
                };
                barrier.wait();
                pending.settle_measured(completed(index * 1_000), raw);
            })
        })
        .collect();
    handles.extend((0..FLOODERS).map(|flooder| {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            barrier.wait();
            for i in 0..MODELS_PER_FLOODER {
                store
                    .model_ratio_slot(SHARED_MODEL)
                    .expect("bounded name")
                    .settle(&completed(1_000_000), RAW);
                let slot = store
                    .model_ratio_slot(&format!("flood-{flooder}-{i}"))
                    .expect("bounded name");
                slot.settle(&completed(1_000_000), RAW);
            }
        })
    }));
    for handle in handles {
        handle.join().expect("settle thread");
    }

    // Assert
    let highest_admitted = (1..=TURNS)
        .rev()
        .find_map(fan_out_permille)
        .expect("some turn admitted");
    assert_eq!(
        highest_admitted,
        TURNS - 1,
        "premise: the last turn is refused"
    );
    assert_eq!(snapshot(&store, "s").pair_permille, Some(highest_admitted));
    assert_eq!(store.pair_ratio_count(), 1);
    assert!(store.pair_ratio_count() <= ANCHOR_CAPACITY);
    assert_eq!(store.model_ratio_count(), MODEL_RATIO_CAPACITY);
    assert_eq!(
        snapshot(&store, "s").model_permille,
        None,
        "every pair sample is below the model band"
    );
    assert_eq!(
        store.ratio_snapshot(None, SHARED_MODEL).model_permille,
        Some(1_000)
    );
}

#[test]
fn a_reader_never_sees_a_turns_anchor_without_that_turns_ratio() {
    // Arrange: every turn's anchor input is its index * 1000 and its ratio
    // is its index in permille, so when one critical section publishes
    // both, the held anchor and the held pair ratio always name the same
    // turn. A look counts only once some turn has settled, and writers keep
    // settling fresh turns until enough looks have counted, so the counted
    // looks overlap the settles whatever the load.
    const WRITERS: usize = 8;
    const MIN_LOOKS: usize = 20_000;
    const DEADLINE: Duration = Duration::from_mins(1);
    let store = Arc::new(ContextAnchorStore::new());
    let cancel = Arc::new(AtomicBool::new(false));
    let next_index = Arc::new(AtomicU64::new(1));
    let looks = Arc::new(AtomicUsize::new(0));
    let settled = Arc::new(AtomicUsize::new(0));
    let writers_done = Arc::new(AtomicUsize::new(0));

    // Act
    let reader = {
        let store = Arc::clone(&store);
        let looks = Arc::clone(&looks);
        let settled = Arc::clone(&settled);
        let writers_done = Arc::clone(&writers_done);
        let cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            let key = key("s");
            let mut torn = Vec::new();
            while writers_done.load(Ordering::Acquire) < WRITERS && !cancel.load(Ordering::Acquire)
            {
                let state = store.shared.state.lock();
                let anchor = state
                    .records
                    .peek(&key)
                    .map(|record| record.actual_input() / 1_000);
                let pair = state.pair_ratios.peek(&key).map(|pair| pair.permille);
                drop(state);
                if anchor != pair {
                    torn.push((anchor, pair));
                }
                if settled.load(Ordering::Acquire) > 0 {
                    looks.fetch_add(1, Ordering::Release);
                }
            }
            torn
        })
    };
    let writers: Vec<_> = (0..WRITERS)
        .map(|_| {
            let store = Arc::clone(&store);
            let next_index = Arc::clone(&next_index);
            let looks = Arc::clone(&looks);
            let settled = Arc::clone(&settled);
            let writers_done = Arc::clone(&writers_done);
            let cancel = Arc::clone(&cancel);
            thread::spawn(move || {
                while looks.load(Ordering::Acquire) < MIN_LOOKS && !cancel.load(Ordering::Acquire) {
                    let index = next_index.fetch_add(1, Ordering::Relaxed);
                    store
                        .reserve_turn(key("s"))
                        .measure(&request(), None)
                        .settle_measured(completed(index * 1_000), RAW);
                    settled.fetch_add(1, Ordering::Release);
                }
                writers_done.fetch_add(1, Ordering::Release);
            })
        })
        .collect();
    let (finished, done) = mpsc::channel();
    let coordinator = thread::spawn(move || {
        for writer in writers {
            writer.join().expect("writer thread");
        }
        let torn = reader.join().expect("reader thread");
        let _ = finished.send(());
        torn
    });
    let timed_out = done.recv_timeout(DEADLINE).is_err();
    cancel.store(true, Ordering::Release);
    let torn = coordinator.join().expect("coordinator thread");
    assert!(
        !timed_out,
        "reader and writers made no progress to {MIN_LOOKS} looks within {DEADLINE:?}: \
         {} looks, {} settles",
        looks.load(Ordering::Acquire),
        settled.load(Ordering::Acquire)
    );

    // Assert
    assert!(
        looks.load(Ordering::Acquire) >= MIN_LOOKS,
        "premise: the reader looked while writers ran"
    );
    assert!(
        torn.is_empty(),
        "anchor and ratio from different turns: {torn:?}"
    );
    let held = snapshot(&store, "s")
        .pair_permille
        .expect("a ratio is held");
    assert_eq!(
        store.get(&key("s")).expect("anchored").actual_input(),
        held * 1_000
    );
}
