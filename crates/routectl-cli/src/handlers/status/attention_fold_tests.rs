//! The one fold that crosses families: a pools-section doctor failure is
//! left to the `pool_empty` item for its pool. Each reply decides that fold
//! against the `pool_empty` items it lists, never against a fold the memory
//! recorded under a pool this reply no longer lists, nor against a read's
//! own pool counts older than the memory's. Every read is driven by
//! explicit tickets and gather marks.

use crate::commands::doctor::attention::{Counts, ItemState, PoolSnapshot, VerdictSeverity};

use super::tests::{POOL, POOL_KEY, SEC, START, find, read, with_empty_pool, with_pool_failure};
use super::*;

const ACTIVE: ItemState = ItemState::Active;

fn pool_doctor_key() -> String {
    format!("doctor_failure:pools/{POOL}")
}

/// The pool's seat counts with `eligible` usable seats, and the pools
/// failure when `reported`.
fn pool_reading(now_ms: i64, eligible: usize, reported: bool) -> AttentionInputs {
    let base = with_pool_failure(now_ms, true);
    AttentionInputs {
        pools: vec![PoolSnapshot {
            pool: POOL.to_string(),
            configured: 2,
            eligible,
        }],
        doctor_findings: if reported {
            base.doctor_findings
        } else {
            Vec::new()
        },
        ..base
    }
}

/// The doctor family as stored: its entries and the last applied gather.
fn doctor_memory(memory: &AttentionMemory) -> String {
    let store = memory.store.lock();
    let doctor: Vec<_> = store
        .entries
        .iter()
        .filter(|(_, entry)| entry.item.kind == AttentionKind::DoctorFailure)
        .collect();
    format!("{doctor:?} {:?}", store.doctor_ended)
}

/// The stored fold flag of the pools failure.
fn stored_folded(memory: &AttentionMemory) -> Option<bool> {
    memory
        .store
        .lock()
        .entries
        .get(&pool_doctor_key())
        .map(|entry| entry.folded)
}

fn state_of(items: &[AttentionItem], key: &str) -> Option<(ItemState, Option<i64>, Option<i64>)> {
    find(items, key).map(|item| (item.state, item.since_ms, item.recovered_at_ms))
}

/// An applied gather records the pools failure at START; the next applied
/// read counts the pool empty, which folds it.
fn fold_under_the_pool(memory: &AttentionMemory) {
    read(memory, with_pool_failure(START, false));
    read(memory, with_pool_failure(START + SEC, true));
    assert_eq!(stored_folded(memory), Some(true), "premise: folded");
}

type Setup = (SampleTicket, AttentionInputs, DoctorRead);

/// The fold, with a doctor gather begun before its applied gather ended,
/// then a read-only result from that gather on the newest sample counting
/// the pool at `eligible`, reporting the failure when `reported`.
fn read_only_fresh(memory: &AttentionMemory, eligible: usize, reported: bool) -> Setup {
    read(memory, with_pool_failure(START, false));
    let stale_began = memory.doctor_gather_began();
    read(memory, with_pool_failure(START + SEC, true));
    assert_eq!(stored_folded(memory), Some(true), "premise: folded");
    let gather = memory.doctor_gather_ended(stale_began);
    let ticket = memory.sample_with(|| ()).0;
    (
        ticket,
        pool_reading(START + 2 * SEC, eligible, reported),
        DoctorRead::Current(gather),
    )
}

/// The fold, then a fresh read with no doctor report counting the pool at
/// `eligible`.
fn no_report_fresh(memory: &AttentionMemory, eligible: usize) -> Setup {
    fold_under_the_pool(memory);
    let ticket = memory.sample_with(|| ()).0;
    (
        ticket,
        pool_reading(START + 2 * SEC, eligible, false),
        DoctorRead::Unavailable,
    )
}

/// A read with no report whose sample, taken before everything, still shows
/// the pool empty, reaching the memory after [`no_report_fresh`] applied.
fn no_report_stale(memory: &AttentionMemory, eligible: usize) -> Setup {
    let stale = memory.sample_with(|| ()).0;
    let (ticket, newer, doctor) = no_report_fresh(memory, eligible);
    memory.build_sampled(ticket, newer, doctor);
    (
        stale,
        with_empty_pool(START + 3 * SEC),
        DoctorRead::Unavailable,
    )
}

/// A read-only doctor result on a stale sample that still shows the pool
/// empty, reporting a pools failure the memory holds no entry for, after
/// newer reads counted the pool and then `eligible` seats.
fn read_only_stale_unheld(memory: &AttentionMemory, eligible: usize) -> Setup {
    let stale = memory.sample_with(|| ()).0;
    let stale_began = memory.doctor_gather_began();
    read(memory, with_empty_pool(START));
    read(memory, pool_reading(START + SEC, eligible, false));
    let gather = memory.doctor_gather_ended(stale_began);
    (
        stale,
        with_pool_failure(START + 2 * SEC, true),
        DoctorRead::Current(gather),
    )
}

/// A reply that lists no `pool_empty` for the pool lists the pools failure
/// as the memory holds it (active, its remembered start), or for a
/// read-only result's own finding the memory holds no entry for, undated;
/// a reply that lists the pool empty leaves the failure to it. Neither
/// read changes the doctor family's memory, and the verdict and counts are
/// the listed items'.
#[test]
fn a_read_that_may_not_change_doctor_items_folds_them_only_under_a_pool_it_lists() {
    struct Row {
        name: &'static str,
        arrange: fn(&AttentionMemory, usize) -> Setup,
        /// What the reply shows for the failure when the pool is clear.
        clear_shows: (ItemState, Option<i64>, Option<i64>),
    }
    let rows = [
        Row {
            name: "read-only result reporting it, fresh sample",
            arrange: |memory, eligible| read_only_fresh(memory, eligible, true),
            clear_shows: (ACTIVE, Some(START), None),
        },
        Row {
            name: "read-only result without it, fresh sample",
            arrange: |memory, eligible| read_only_fresh(memory, eligible, false),
            clear_shows: (ACTIVE, Some(START), None),
        },
        Row {
            name: "no report, fresh sample",
            arrange: no_report_fresh,
            clear_shows: (ACTIVE, Some(START), None),
        },
        Row {
            name: "no report, stale sample showing the pool empty",
            arrange: no_report_stale,
            clear_shows: (ACTIVE, Some(START), None),
        },
        Row {
            name: "read-only result, stale sample showing the pool empty, unheld",
            arrange: read_only_stale_unheld,
            clear_shows: (ACTIVE, None, None),
        },
    ];
    for row in rows {
        for (pool, eligible) in [("pool clear", 1), ("control: pool still empty", 0)] {
            // Arrange
            let case = format!("{}, {pool}", row.name);
            let memory = AttentionMemory::new();
            let (ticket, inputs, doctor) = (row.arrange)(&memory, eligible);
            let doctor_before = doctor_memory(&memory);

            // Act
            let shown = memory.build_sampled(ticket, inputs, doctor);

            // Assert
            let cleared = eligible > 0;
            let (expected, counts, verdict) = if cleared {
                let counts = Counts {
                    broken: 0,
                    degraded: 1,
                    recovered: 1,
                    doctor_fail: 1,
                };
                (Some(row.clear_shows), counts, VerdictSeverity::Ok)
            } else {
                let counts = Counts {
                    broken: 1,
                    ..Counts::default()
                };
                (None, counts, VerdictSeverity::Broken)
            };
            assert_eq!(
                state_of(&shown.items, &pool_doctor_key()),
                expected,
                "{case}: {:#?}",
                shown.items
            );
            assert_eq!(
                state_of(&shown.items, POOL_KEY).map(|state| state.0),
                Some(if cleared {
                    ItemState::Recovered
                } else {
                    ACTIVE
                }),
                "{case}: the pool as the newest sample left it"
            );
            assert_eq!(shown.counts, counts, "{case}: {:#?}", shown.items);
            assert_eq!(shown.verdict.severity, verdict, "{case}");
            assert_eq!(
                shown
                    .verdict
                    .text
                    .ends_with("; 1 other item needs attention"),
                cleared,
                "{case}: {}",
                shown.verdict.text
            );
            assert_eq!(doctor_memory(&memory), doctor_before, "{case}");
        }
    }
}

/// A doctor result that applies on a router sample older than the memory's
/// decides the fold against the pool as the memory holds it, not against
/// its own older pool count: an older empty pool never hides the failure
/// once a newer sample counted the pool clear, and an older clear count
/// never lists it beside a `pool_empty` a newer sample recorded. The fold
/// it stores matches what it listed.
#[test]
fn a_doctor_result_on_a_stale_sample_folds_under_the_pool_the_memory_holds() {
    // (name, the newer sample's eligible seats, this read's own, listed)
    let rows: [(&str, usize, usize, bool); 4] = [
        ("newer clear, own empty", 1, 0, true),
        ("newer empty, own clear", 0, 1, false),
        ("control: both empty", 0, 0, false),
        ("control: both clear", 1, 1, true),
    ];
    for (name, newer_eligible, own_eligible, listed) in rows {
        // Arrange
        let memory = AttentionMemory::new();
        fold_under_the_pool(&memory);
        let gather = memory.gathered_now();
        let stale = memory.sample_with(|| ()).0;
        let newer = memory.sample_with(|| ()).0;
        memory.build_sampled(
            newer,
            pool_reading(START + 3 * SEC, newer_eligible, false),
            DoctorRead::Unavailable,
        );

        // Act
        let shown = memory.build_sampled(
            stale,
            pool_reading(START + 2 * SEC, own_eligible, true),
            DoctorRead::Current(gather),
        );

        // Assert
        assert_eq!(
            state_of(&shown.items, &pool_doctor_key()),
            listed.then_some((ACTIVE, Some(START), None)),
            "{name}: {:#?}",
            shown.items
        );
        assert_eq!(shown.counts.doctor_fail, usize::from(listed), "{name}");
        assert_eq!(
            shown.counts.broken,
            usize::from(newer_eligible == 0),
            "{name}: the newer sample's pool"
        );
        assert_eq!(
            stored_folded(&memory),
            Some(!listed),
            "{name}: the stored fold follows the pool the memory holds"
        );
    }
}
