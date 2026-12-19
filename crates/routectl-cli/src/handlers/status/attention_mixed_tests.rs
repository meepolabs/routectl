//! The mixed read: a doctor result newer by its gather, carried by a read
//! whose router and daemon sample is older than the memory's. Its doctor
//! observation applies; nothing else it carries may age out, push out or
//! re-date history, and no transition it records predates the one before.
//! Every read is driven by explicit tickets, marks and instants.

use routectl_router::{Finding, Status};

use crate::commands::doctor::attention::ItemState;

use super::tests::{
    DOCTOR_KEY, POOL, RECORDS_KEY, SEC, START, at, empty_pool, find, read, with_doctor_failure,
    with_empty_pool, with_loss, with_pool_failure,
};
use super::*;

const ACTIVE: ItemState = ItemState::Active;
const RECOVERED: ItemState = ItemState::Recovered;

/// The key's state, start and recovery, or `None` when it is not listed.
fn state_of(items: &[AttentionItem], key: &str) -> Option<(ItemState, Option<i64>, Option<i64>)> {
    find(items, key).map(|item| (item.state, item.since_ms, item.recovered_at_ms))
}

/// A mixed read about to happen: its doctor gather ran after every applied
/// one, then it sampled, then a newer read with no doctor report sampled and
/// reconciled `newer`. Returns the mixed read's ticket and gather.
fn mixed_after(memory: &AttentionMemory, newer: AttentionInputs) -> (SampleTicket, DoctorGather) {
    let gather = memory.gathered_now();
    let (ticket, ()) = memory.sample_with(|| ());
    let (newer_ticket, ()) = memory.sample_with(|| ());
    memory.build_sampled(newer_ticket, newer, DoctorRead::Unavailable);
    (ticket, gather)
}

/// A doctor finding no other fixture uses.
fn other_finding() -> Finding {
    Finding {
        section: "auth",
        name: "other".to_string(),
        status: Status::Fail,
        detail: "another doctor failure".to_string(),
        remediation: None,
    }
}

const OTHER_KEY: &str = "doctor_failure:auth/other";

/// A mixed read whose instant is past a stored recovery's hold, after a
/// newer read inside the hold kept it (its clock stepped back), applies its
/// doctor observation but expires nothing: its own reply leaves the recovery
/// off, and the next ordered read inside the hold still shows it with its
/// dates.
#[test]
fn a_mixed_read_past_the_hold_does_not_expire_a_recovery_a_newer_sample_kept() {
    // Arrange
    let memory = AttentionMemory::new();
    read(&memory, with_doctor_failure(START));
    read(&memory, at(START + SEC));
    let (ticket, gather) = mixed_after(&memory, at(START + 2 * SEC));
    let past_hold = START + SEC + FORGET_AFTER_MS + 1;

    // Act
    let mixed = memory.build_sampled(ticket, at(past_hold), DoctorRead::Current(gather));
    let next = read(&memory, at(START + 3 * SEC));

    // Assert
    let stored = Some((RECOVERED, Some(START), Some(START + SEC)));
    assert_eq!(state_of(&mixed.items, DOCTOR_KEY), None, "{mixed:#?}");
    assert_eq!(state_of(&next, DOCTOR_KEY), stored, "{next:#?}");
}

/// At the entry bound, a mixed read whose doctor result lists a finding the
/// memory does not hold shows it from its own observation but does not
/// store it, so no stored entry is pushed out and the store is within the
/// bound when the mixed read returns. The next ordered read, which no longer
/// sees the new finding, does not list it as recovered, and still shows the
/// doctor recovery in its hold.
#[test]
fn a_mixed_read_at_the_bound_shows_a_new_doctor_finding_without_displacing_history() {
    // Arrange
    let memory = AttentionMemory::new();
    read(&memory, with_doctor_failure(START));
    read(&memory, at(START + SEC));
    let crowded = |now_ms| AttentionInputs {
        pools: (0..MAX_ENTRIES - 1)
            .map(|n| empty_pool(&format!("pool-{n:04}"), 1))
            .collect(),
        ..at(now_ms)
    };
    read(&memory, crowded(START + 2 * SEC));
    assert_eq!(memory.stored_len(), MAX_ENTRIES, "premise: at the bound");
    let (ticket, gather) = mixed_after(&memory, crowded(START + 3 * SEC));
    let with_other = AttentionInputs {
        doctor_findings: vec![other_finding()],
        ..crowded(START + 2 * SEC)
    };

    // Act
    let mixed = memory.build_sampled(ticket, with_other, DoctorRead::Current(gather));
    let len_after_mixed = memory.stored_len();
    let next = read(&memory, crowded(START + 4 * SEC));

    // Assert
    assert_eq!(
        state_of(&mixed.items, OTHER_KEY).map(|state| state.0),
        Some(ACTIVE),
        "control: the mixed read shows its own finding"
    );
    assert!(len_after_mixed <= MAX_ENTRIES, "{len_after_mixed}");
    assert_eq!(state_of(&next, OTHER_KEY), None, "{next:#?}");
    assert_eq!(
        state_of(&next, DOCTOR_KEY),
        Some((RECOVERED, Some(START), Some(START + SEC))),
        "the stored recovery survived"
    );
}

/// A finding first seen at a later instant, then re-read in order after the
/// clock stepped back, and then cleared by a mixed read whose instant lies
/// between the two: the recovery is dated no earlier than the episode's
/// start, in the mixed reply (where it is after the read's own instant, so
/// undated) and on the next ordered read.
#[test]
fn a_mixed_clearance_after_a_clock_step_back_is_never_dated_before_the_start() {
    // Arrange
    let first_seen = START + 50 * SEC;
    let memory = AttentionMemory::new();
    read(&memory, with_doctor_failure(first_seen));
    read(&memory, with_doctor_failure(START));
    let (ticket, gather) = mixed_after(&memory, at(START + SEC));

    // Act
    let mixed = memory.build_sampled(ticket, at(START + 20 * SEC), DoctorRead::Current(gather));
    let next = read(&memory, at(START + 30 * SEC));

    // Assert
    assert_eq!(
        state_of(&mixed.items, DOCTOR_KEY),
        Some((RECOVERED, None, None)),
        "{mixed:#?}"
    );
    assert_eq!(
        state_of(&next, DOCTOR_KEY),
        Some((RECOVERED, Some(first_seen), Some(first_seen))),
        "{next:#?}"
    );
}

/// A recovered pools finding that recurs on a mixed read folded under the
/// `pool_empty` a newer sample recorded starts its new episode no earlier
/// than the recovery; when a later ordered read lists it on its own, it
/// shows that start, not the start of the episode before the recovery.
#[test]
fn a_folded_recurrence_on_a_mixed_read_unfolds_with_its_own_start() {
    // Arrange
    let pool_doctor = format!("doctor_failure:pools/{POOL}");
    let recovered_at = START + SEC;
    let memory = AttentionMemory::new();
    read(&memory, with_pool_failure(START, false));
    read(&memory, at(recovered_at));
    let (ticket, gather) = mixed_after(&memory, with_empty_pool(START + 2 * SEC));
    let mixed = memory.build_sampled(
        ticket,
        with_pool_failure(START + SEC / 2, true),
        DoctorRead::Current(gather),
    );

    // Act
    let unfolded = read(&memory, with_pool_failure(START + 3 * SEC, false));

    // Assert
    assert_eq!(state_of(&mixed.items, &pool_doctor), None, "folded");
    assert_eq!(
        state_of(&unfolded, &pool_doctor),
        Some((ACTIVE, Some(recovered_at), None)),
        "{unfolded:#?}"
    );
}

/// A fresh doctor result on a router sample behind the memory's lists both
/// families' newest state: the pool the newer sample recorded, though this
/// read's sample saw no pool (its start, after this read's instant, shown
/// as none), and the doctor failure this read newly observed, applied from
/// its own instant. The newer sample stays the memory's newest, and the
/// next read keeps both starts.
#[test]
fn a_fresh_doctor_result_on_a_behind_sample_lists_the_newer_router_state_and_its_own_finding() {
    // Arrange
    let memory = AttentionMemory::new();
    let pool_seen = START + 2 * SEC;
    let (ticket, gather) = mixed_after(&memory, with_empty_pool(pool_seen));
    let newest = memory.newest_sample();

    // Act
    let mixed = memory.build_sampled(
        ticket,
        with_doctor_failure(START + SEC),
        DoctorRead::Current(gather),
    );
    let newest_after_mixed = memory.newest_sample();
    let next = read(
        &memory,
        AttentionInputs {
            pools: vec![empty_pool(POOL, 2)],
            ..with_doctor_failure(START + 3 * SEC)
        },
    );

    // Assert
    let pool_key = format!("pool_empty:{POOL}");
    assert_eq!(
        state_of(&mixed.items, &pool_key),
        Some((ACTIVE, None, None)),
        "{mixed:#?}"
    );
    assert_eq!(
        state_of(&mixed.items, DOCTOR_KEY),
        Some((ACTIVE, Some(START + SEC), None)),
        "{mixed:#?}"
    );
    assert_eq!(
        (mixed.counts.broken, mixed.counts.doctor_fail),
        (1, 1),
        "{mixed:#?}"
    );
    assert_eq!(newest_after_mixed, newest, "the newer sample stays newest");
    assert_eq!(
        state_of(&next, &pool_key),
        Some((ACTIVE, Some(pool_seen), None))
    );
    assert_eq!(
        state_of(&next, DOCTOR_KEY),
        Some((ACTIVE, Some(START + SEC), None))
    );
}

/// A stale sample lists the loss-counter rise as the memory holds it,
/// whatever its own totals. Read B samples after A and records a rise when
/// its totals are above every earlier read's; A, reaching the memory after
/// B, lists a records-dropped item exactly when the memory holds one active,
/// even when A sampled the counters before the rise. With no rise recorded
/// anywhere, A lists none.
#[test]
fn a_stale_sample_shows_the_loss_rise_the_memory_holds() {
    struct Row {
        name: &'static str,
        earlier_rise: Option<(u64, u64, u64)>,
        stale_now: i64,
        stale_totals: (u64, u64, u64),
        newer_totals: (u64, u64, u64),
        shown: bool,
    }
    let rows = [
        Row {
            name: "sampled before the first rise",
            earlier_rise: None,
            stale_now: START - SEC,
            stale_totals: (0, 0, 0),
            newer_totals: (1, 0, 1),
            shown: true,
        },
        Row {
            name: "sampled in the same millisecond, before the first rise",
            earlier_rise: None,
            stale_now: START,
            stale_totals: (0, 0, 0),
            newer_totals: (1, 0, 1),
            shown: true,
        },
        Row {
            name: "sampled after an earlier rise, before the rise in another counter",
            earlier_rise: Some((1, 0, 0)),
            stale_now: START,
            stale_totals: (1, 0, 0),
            newer_totals: (1, 0, 1),
            shown: true,
        },
        Row {
            name: "sampled after the counters rose",
            earlier_rise: Some((1, 0, 0)),
            stale_now: START,
            stale_totals: (1, 0, 1),
            newer_totals: (1, 0, 1),
            shown: true,
        },
        Row {
            name: "no rise recorded",
            earlier_rise: None,
            stale_now: START,
            stale_totals: (0, 0, 0),
            newer_totals: (0, 0, 0),
            shown: false,
        },
    ];
    for row in rows {
        // Arrange
        let memory = AttentionMemory::new();
        if let Some((full, closed, errors)) = row.earlier_rise {
            read(&memory, with_loss(START - 2 * SEC, full, closed, errors));
        }
        let (stale, ()) = memory.sample_with(|| ());
        let (full, closed, errors) = row.stale_totals;
        let (newer_full, newer_closed, newer_errors) = row.newer_totals;
        let b = memory.build(
            with_loss(START, newer_full, newer_closed, newer_errors),
            DoctorCoverage::Current,
        );
        let before = memory.sample_state_debug();

        // Act
        let a = memory.build_sampled(
            stale,
            with_loss(row.stale_now, full, closed, errors),
            DoctorRead::Current(memory.gathered_now()),
        );

        // Assert
        assert_eq!(
            find(&b.items, RECORDS_KEY).is_some(),
            row.shown,
            "{}: control, the newer read's own list",
            row.name
        );
        assert_eq!(
            state_of(&a.items, RECORDS_KEY).map(|state| state.0),
            row.shown.then_some(ACTIVE),
            "{}: {:#?}",
            row.name,
            a.items
        );
        assert_eq!(
            a.counts.degraded,
            usize::from(row.shown),
            "{}: {:#?}",
            row.name,
            a.items
        );
        assert_eq!(memory.sample_state_debug(), before, "{}", row.name);
    }
}
