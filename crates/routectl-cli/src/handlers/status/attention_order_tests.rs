//! Reads that reach the attention memory out of the order they observed in.
//! A read's router and daemon sample is ordered by its ticket, its doctor
//! result by its gather marks; an older observation of a family changes
//! nothing in it and shows only what the memory has not moved past. Every
//! read is driven by explicit tickets and marks, never by timing.

use std::sync::{Arc, Barrier};
use std::thread;

use crate::commands::doctor::attention::{Counts, CredentialState, ItemState};

use super::tests::{
    ACCOUNT, DOCTOR_KEY, MIN, POOL, POOL_KEY, RECORDS_KEY, SEC, START, at, empty_pool, expect_item,
    expired, find, read, seat, with_doctor_failure, with_empty_pool, with_loss, with_pool_failure,
    with_seat,
};
use super::*;

/// A ticket for a read sampling now, ahead of its reconcile.
fn sample(memory: &AttentionMemory) -> SampleTicket {
    memory.sample_with(|| ()).0
}

/// Reconciles a read with no doctor findings and a doctor gather that ran
/// just now, so only its router and daemon sample can be out of order.
fn reconcile(memory: &AttentionMemory, ticket: SampleTicket, inputs: AttentionInputs) -> Attention {
    let doctor = DoctorRead::Current(memory.gathered_now());
    memory.build_sampled(ticket, inputs, doctor)
}

/// The key's state, start and recovery, or `None` when it is not listed.
fn state_of(items: &[AttentionItem], key: &str) -> Option<(ItemState, Option<i64>, Option<i64>)> {
    find(items, key).map(|item| (item.state, item.since_ms, item.recovered_at_ms))
}

fn counts(broken: usize, degraded: usize, recovered: usize, doctor_fail: usize) -> Counts {
    Counts {
        broken,
        degraded,
        recovered,
        doctor_fail,
    }
}

/// Each key listed once.
fn assert_keys_unique(items: &[AttentionItem], case: &str) {
    let mut keys: Vec<&str> = items.iter().map(|item| item.key.as_str()).collect();
    keys.sort_unstable();
    let total = keys.len();
    keys.dedup();
    assert_eq!(
        keys.len(),
        total,
        "{case}: a key is listed twice: {items:#?}"
    );
}

const ACTIVE: ItemState = ItemState::Active;
const RECOVERED: ItemState = ItemState::Recovered;

// ---- router and daemon items: ticket order -------------------------------

/// What a ticket-stale sample shows for a router item, by what it saw and
/// what the memory holds after a newer read. Whatever it saw, it shows the
/// item as the memory holds it: active with the remembered start, recovered
/// with the stored dates, or not at all when the memory holds no entry. So
/// an older all-clear never hides a newer problem, an older problem never
/// undoes a newer recovery, and a date after the stale read's own instant
/// (equal wall times, a clock that stepped either way) is shown as none.
/// The memory is left byte for byte as the newer read left it.
#[test]
fn a_stale_sample_shows_a_router_item_as_the_memory_holds_it() {
    type Inputs = fn(i64) -> AttentionInputs;
    struct Row {
        name: &'static str,
        /// Reads applied before the stale one, as (now, inputs).
        history: &'static [(i64, Inputs)],
        stale_now: i64,
        stale_saw: Inputs,
        shown: Option<(ItemState, Option<i64>, Option<i64>)>,
        counts: Counts,
    }
    let rows = [
        Row {
            name: "both active: shown with the remembered start",
            history: &[(START, with_empty_pool)],
            stale_now: START + SEC,
            stale_saw: with_empty_pool,
            shown: Some((ACTIVE, Some(START), None)),
            counts: counts(1, 0, 0, 0),
        },
        Row {
            name: "remembered start after the stale instant: shown undated",
            history: &[(START, with_empty_pool)],
            stale_now: START - 2 * SEC,
            stale_saw: with_empty_pool,
            shown: Some((ACTIVE, None, None)),
            counts: counts(1, 0, 0, 0),
        },
        Row {
            name: "memory active, stale sample without it: shown with the remembered start",
            history: &[(START, with_empty_pool)],
            stale_now: START + SEC,
            stale_saw: at,
            shown: Some((ACTIVE, Some(START), None)),
            counts: counts(1, 0, 0, 0),
        },
        Row {
            name: "memory active, stale sample without it at the same instant",
            history: &[(START, with_empty_pool)],
            stale_now: START,
            stale_saw: at,
            shown: Some((ACTIVE, Some(START), None)),
            counts: counts(1, 0, 0, 0),
        },
        Row {
            name: "memory active, stale sample without it, its clock behind the start",
            history: &[(START, with_empty_pool)],
            stale_now: START - 2 * SEC,
            stale_saw: at,
            shown: Some((ACTIVE, None, None)),
            counts: counts(1, 0, 0, 0),
        },
        Row {
            name: "memory active, stale sample without it, past the hold: still shown",
            history: &[(START, with_empty_pool)],
            stale_now: START + 2 * FORGET_AFTER_MS,
            stale_saw: at,
            shown: Some((ACTIVE, Some(START), None)),
            counts: counts(1, 0, 0, 0),
        },
        Row {
            name: "memory absent, stale sample with it: omitted",
            history: &[(START, at)],
            stale_now: START - SEC,
            stale_saw: with_empty_pool,
            shown: None,
            counts: counts(0, 0, 0, 0),
        },
        Row {
            name: "memory recovered before the stale instant: the stored recovery",
            history: &[(START, with_empty_pool), (START + SEC, at)],
            stale_now: START + 2 * SEC,
            stale_saw: with_empty_pool,
            shown: Some((RECOVERED, Some(START), Some(START + SEC))),
            counts: counts(0, 0, 1, 0),
        },
        Row {
            name: "memory recovered after the stale instant: recovered, undated",
            history: &[(START, with_empty_pool), (START + 2 * SEC, at)],
            stale_now: START + SEC,
            stale_saw: with_empty_pool,
            shown: Some((RECOVERED, Some(START), None)),
            counts: counts(0, 0, 1, 0),
        },
        Row {
            name: "memory recovered, stale sample without it: the stored recovery",
            history: &[(START, with_empty_pool), (START + SEC, at)],
            stale_now: START + 2 * SEC,
            stale_saw: at,
            shown: Some((RECOVERED, Some(START), Some(START + SEC))),
            counts: counts(0, 0, 1, 0),
        },
    ];
    for row in rows {
        // Arrange
        let memory = AttentionMemory::new();
        let stale = sample(&memory);
        for (now, inputs) in row.history {
            read(&memory, inputs(*now));
        }
        let before = memory.sample_state_debug();

        // Act
        let shown = reconcile(&memory, stale, (row.stale_saw)(row.stale_now));

        // Assert
        assert_eq!(state_of(&shown.items, POOL_KEY), row.shown, "{}", row.name);
        assert_eq!(shown.counts, row.counts, "{}: {:#?}", row.name, shown.items);
        assert_eq!(
            memory.sample_state_debug(),
            before,
            "{}: the memory changed",
            row.name
        );
    }
}

/// The reversed pair from the field: the read that sampled second saw the
/// pool empty and reached the memory first; the read that sampled first,
/// without the pool, reached it second. The older read still shows the pool
/// active (its start, after the older read's instant, undated), and the next
/// read keeps the start the newer read listed.
#[test]
fn a_newer_condition_seen_only_by_the_later_sample_is_kept_when_an_older_read_lands_after() {
    // Arrange
    let memory = AttentionMemory::new();
    let older = sample(&memory);
    let newer = sample(&memory);
    let seen_at = START + SEC;
    let newer_read = reconcile(&memory, newer, with_empty_pool(seen_at));

    // Act
    let older_read = reconcile(&memory, older, at(START));
    let next = read(&memory, with_empty_pool(START + 2 * SEC));

    // Assert
    let active = Some((ACTIVE, Some(seen_at), None));
    assert_eq!(state_of(&newer_read.items, POOL_KEY), active, "premise");
    assert_eq!(
        state_of(&older_read.items, POOL_KEY),
        Some((ACTIVE, None, None)),
        "{older_read:#?}"
    );
    assert_eq!(older_read.counts, counts(1, 0, 0, 0));
    assert_eq!(state_of(&next, POOL_KEY), active, "{next:#?}");
}

/// A transient condition only the later-sampled read saw is applied whether
/// that read reaches the memory before or after the older one: it is listed
/// from that read, and the next read without it records its recovery.
#[test]
fn a_transient_condition_only_the_later_sample_saw_is_applied_in_either_arrival_order() {
    for newer_arrives_first in [false, true] {
        // Arrange
        let case = format!("newer arrives first: {newer_arrives_first}");
        let memory = AttentionMemory::new();
        let older = sample(&memory);
        let newer = sample(&memory);
        let seen_at = START + SEC;

        // Act
        let newer_read = if newer_arrives_first {
            let shown = reconcile(&memory, newer, with_empty_pool(seen_at));
            reconcile(&memory, older, at(START));
            shown
        } else {
            reconcile(&memory, older, at(START));
            reconcile(&memory, newer, with_empty_pool(seen_at))
        };
        let cleared = read(&memory, at(START + 2 * SEC));

        // Assert
        assert_eq!(
            state_of(&newer_read.items, POOL_KEY),
            Some((ACTIVE, Some(seen_at), None)),
            "{case}"
        );
        assert_eq!(
            state_of(&cleared, POOL_KEY),
            Some((RECOVERED, Some(seen_at), Some(START + 2 * SEC))),
            "{case}"
        );
    }
}

/// The mirror case: a newer read saw the pool cleared, and an older read
/// that still saw it empty arrives after. The recovery stands, dated by the
/// newer read; the stale reply shows it recovered, not active again, with
/// no recovery date, since that date is after its own instant; later reads
/// keep that date.
#[test]
fn an_older_read_with_an_item_after_its_newer_recovery_does_not_show_it_active() {
    // Arrange
    let memory = AttentionMemory::new();
    read(&memory, with_empty_pool(START));
    let older = sample(&memory);
    let newer = sample(&memory);
    let cleared_at = START + 2 * SEC;
    let newer_read = reconcile(&memory, newer, at(cleared_at));

    // Act
    let older_read = reconcile(&memory, older, with_empty_pool(START + SEC));
    let next = read(&memory, at(START + 3 * SEC));

    // Assert
    let recovered = Some((RECOVERED, Some(START), Some(cleared_at)));
    assert_eq!(state_of(&newer_read.items, POOL_KEY), recovered, "premise");
    assert_eq!(
        state_of(&older_read.items, POOL_KEY),
        Some((RECOVERED, Some(START), None)),
        "{older_read:#?}"
    );
    assert_eq!(older_read.counts, counts(0, 0, 1, 0));
    assert_eq!(state_of(&next, POOL_KEY), recovered, "{next:#?}");
}

/// A stale read between them does not stop a real later clearance or a real
/// recurrence: each newer read still moves the item.
#[test]
fn a_later_clearance_and_recurrence_still_apply_around_a_stale_read() {
    // Arrange
    let memory = AttentionMemory::new();
    let stale = sample(&memory);
    read(&memory, with_empty_pool(START));
    reconcile(&memory, stale, at(START - SEC));
    let cleared_at = START + SEC;
    let recurs_at = START + 2 * SEC;

    // Act
    let cleared = read(&memory, at(cleared_at));
    let recurred = read(&memory, with_empty_pool(recurs_at));

    // Assert
    assert_eq!(
        state_of(&cleared, POOL_KEY),
        Some((RECOVERED, Some(START), Some(cleared_at)))
    );
    assert_eq!(
        state_of(&recurred, POOL_KEY),
        Some((ACTIVE, Some(recurs_at), None))
    );
}

/// Two reads at one wall-clock instant are ordered by their tickets alone:
/// in either arrival order, the memory ends on what the later-sampled read
/// saw, and the next read shows it.
#[test]
fn reads_at_one_instant_are_ordered_by_sample_not_by_arrival() {
    type Saw = fn(i64) -> AttentionInputs;
    let rows: [(&str, Saw, Saw, bool); 2] = [
        ("newer read sees the item", at, with_empty_pool, true),
        ("newer read no longer sees it", with_empty_pool, at, false),
    ];
    for (name, older_saw, newer_saw, newer_lists_it_active) in rows {
        for newer_arrives_first in [false, true] {
            // Arrange
            let case = format!("{name}, newer arrives first: {newer_arrives_first}");
            let memory = AttentionMemory::new();
            let older = (sample(&memory), older_saw(START));
            let newer = (sample(&memory), newer_saw(START));
            let [first, second] = if newer_arrives_first {
                [newer, older]
            } else {
                [older, newer]
            };

            // Act
            reconcile(&memory, first.0, first.1);
            reconcile(&memory, second.0, second.1);
            let next = read(&memory, newer_saw(START + SEC));

            // Assert
            let shown = find(&next, POOL_KEY);
            assert_eq!(
                shown.is_some_and(|item| item.state == ACTIVE),
                newer_lists_it_active,
                "{case}: {next:#?}"
            );
            assert!(
                shown.is_none_or(|item| item.since_ms == Some(START)),
                "{case}: {next:#?}"
            );
        }
    }
}

/// The wall clock only dates what a read saw; the ticket orders reads. A
/// newer read whose clock stepped back or forward still clears and recurs the
/// item, dated by its own clock, and an older read stays stale even when its
/// clock reads later than the newer one's: it shows the stored recovery and
/// changes nothing.
#[test]
fn a_wall_clock_step_neither_freezes_nor_reorders_reads() {
    let rows: [(&str, i64); 2] = [("clock stepped back", -MIN), ("clock stepped forward", MIN)];
    for (name, step) in rows {
        // Arrange
        let memory = AttentionMemory::new();
        read(&memory, with_empty_pool(START));
        let stale = sample(&memory);
        let cleared_at = START + step;
        let recurs_at = cleared_at + SEC;

        // Act
        let cleared = read(&memory, at(cleared_at));
        let stale_read = reconcile(&memory, stale, with_empty_pool(START + 10 * MIN));
        let recurred = read(&memory, with_empty_pool(recurs_at));

        // Assert
        let recovered = Some((RECOVERED, Some(START), Some(cleared_at)));
        assert_eq!(state_of(&cleared, POOL_KEY), recovered, "{name}");
        assert_eq!(state_of(&stale_read.items, POOL_KEY), recovered, "{name}");
        assert_eq!(
            state_of(&recurred, POOL_KEY),
            Some((ACTIVE, Some(recurs_at), None)),
            "{name}"
        );
    }
}

/// A ticket-stale read changes nothing, even when its instant is far past
/// every hold and its counters rose: no recovered item expires, no held item
/// is evicted, no loss rise is recorded. The memory is byte for byte as the
/// newer read left it, and the next read still lists what it held.
#[test]
fn a_stale_sample_expires_evicts_and_records_nothing() {
    // Arrange
    let memory = AttentionMemory::new();
    let stale = sample(&memory);
    read(&memory, with_empty_pool(START));
    read(&memory, at(START + SEC));
    let crowded = AttentionInputs {
        pools: (0..=MAX_ENTRIES)
            .map(|n| empty_pool(&format!("pool-{n:04}"), 1))
            .collect(),
        ..with_loss(START + 2 * FORGET_AFTER_MS, 5, 0, 0)
    };
    let before = memory.sample_state_debug();

    // Act
    let shown = reconcile(&memory, stale, crowded);
    let after = memory.sample_state_debug();
    let next = read(&memory, at(START + 2 * SEC));

    // Assert
    assert_eq!(after, before);
    assert!(
        find(&shown.items, RECORDS_KEY).is_none(),
        "{:#?}",
        shown.items
    );
    assert_eq!(
        state_of(&next, POOL_KEY),
        Some((RECOVERED, Some(START), Some(START + SEC))),
        "the recovery outlived the stale read"
    );
    assert!(find(&next, RECORDS_KEY).is_none(), "{next:#?}");
}

/// Absence from the memory is not a recovery. An item the memory does not
/// hold (pushed out at the entry bound) or holds folded under a worse item is
/// never shown recovered by a stale sample, listed or not.
#[test]
fn a_stale_sample_never_reads_a_missing_or_folded_entry_as_recovered() {
    // Arrange: past the bound, the oldest recovered pool is dropped.
    let at_bound = AttentionMemory::new();
    let bound_stale = sample(&at_bound);
    read(&at_bound, with_empty_pool(START));
    read(&at_bound, at(START + SEC));
    for n in 0..MAX_ENTRIES {
        let inputs = AttentionInputs {
            pools: vec![empty_pool(&format!("pool-{n:04}"), 1)],
            ..at(START + 2 * SEC)
        };
        read(&at_bound, inputs);
    }
    assert!(
        at_bound.entries_debug().contains("pool-0000")
            && !at_bound
                .entries_debug()
                .contains(&format!("\"{POOL_KEY}\"")),
        "premise: the pool's entry was evicted at the bound"
    );
    // Arrange: a refresh failure folded under its account's expired
    // credential.
    let folded = AttentionMemory::new();
    let folded_stale = sample(&folded);
    read(
        &folded,
        with_seat(START, seat(CredentialState::Usable, true), false),
    );
    read(
        &folded,
        with_seat(START + SEC, seat(expired(START - MIN), true), false),
    );
    let refresh_key = format!("account_refresh_failing:{ACCOUNT}");
    assert!(folded.entries_debug().contains("folded: true"), "premise");

    // Act
    let bound_shown = reconcile(&at_bound, bound_stale, with_empty_pool(START + 3 * SEC));
    let folded_listed = reconcile(
        &folded,
        folded_stale,
        with_seat(START + 2 * SEC, seat(CredentialState::Usable, true), false),
    );

    // Assert
    assert_eq!(state_of(&bound_shown.items, POOL_KEY), None);
    assert_eq!(state_of(&folded_listed.items, &refresh_key), None);
    assert_eq!(
        folded_listed.counts.recovered, 0,
        "{:#?}",
        folded_listed.items
    );
}

// ---- doctor items: gather order ------------------------------------------

/// Two gathers where the first began before the second ended: the second
/// applies first, then the first reaches the memory.
fn overlapping(memory: &AttentionMemory) -> (DoctorGather, DoctorGather) {
    let stale_began = memory.doctor_gather_began();
    let fresh = memory.gathered_now();
    let stale = memory.doctor_gather_ended(stale_began);
    (stale, fresh)
}

/// What a doctor result whose gather overlapped an applied one shows, by
/// what it saw and what the memory holds. A doctor item the memory holds is
/// shown as the memory holds it, whatever the result saw: active with its
/// start, or recovered with its dates. A finding of its own that the memory
/// holds no entry for is listed undated and counted active. Each key once.
/// The router items of the same read, sampled fresh, apply as usual. Doctor
/// memory is left as the fresh gather left it.
#[test]
fn a_read_only_doctor_result_shows_the_memory_s_doctor_items_and_its_own_unheld_findings() {
    type Inputs = fn(i64) -> AttentionInputs;
    struct Row {
        name: &'static str,
        /// Doctor results applied before the fresh gather's, as (now, inputs).
        history: &'static [(i64, Inputs)],
        fresh_saw: Inputs,
        stale_saw: Inputs,
        shown: Option<(ItemState, Option<i64>, Option<i64>)>,
        counts: Counts,
    }
    let with_both = |now_ms| AttentionInputs {
        pools: vec![empty_pool(POOL, 2)],
        ..with_doctor_failure(now_ms)
    };
    let pool_only: Inputs = with_empty_pool;
    let rows = [
        Row {
            name: "memory recovered, stale result lists it: the stored recovery, not active",
            history: &[(START, with_doctor_failure)],
            fresh_saw: pool_only,
            stale_saw: with_both,
            shown: Some((RECOVERED, Some(START), Some(START + SEC))),
            counts: counts(1, 0, 1, 0),
        },
        Row {
            name: "memory active, stale result lists it: the remembered start",
            history: &[],
            fresh_saw: with_both,
            stale_saw: with_both,
            shown: Some((ACTIVE, Some(START + SEC), None)),
            counts: counts(1, 1, 0, 1),
        },
        Row {
            name: "memory active, stale result without it: shown with the remembered start",
            history: &[],
            fresh_saw: with_both,
            stale_saw: pool_only,
            shown: Some((ACTIVE, Some(START + SEC), None)),
            counts: counts(1, 1, 0, 1),
        },
        Row {
            name: "memory holds none, stale result lists it: its own finding, undated",
            history: &[],
            fresh_saw: pool_only,
            stale_saw: with_both,
            shown: Some((ACTIVE, None, None)),
            counts: counts(1, 1, 0, 1),
        },
        Row {
            name: "memory recovered, stale result without it: the stored recovery",
            history: &[(START, with_doctor_failure)],
            fresh_saw: pool_only,
            stale_saw: pool_only,
            shown: Some((RECOVERED, Some(START), Some(START + SEC))),
            counts: counts(1, 0, 1, 0),
        },
    ];
    for row in rows {
        // Arrange
        let memory = AttentionMemory::new();
        for (now, inputs) in row.history {
            read(&memory, inputs(*now));
        }
        let (stale_gather, fresh_gather) = overlapping(&memory);
        let fresh_ticket = sample(&memory);
        memory.build_sampled(
            fresh_ticket,
            (row.fresh_saw)(START + SEC),
            DoctorRead::Current(fresh_gather),
        );
        let doctor_before = doctor_entries(&memory);
        let stale_ticket = sample(&memory);

        // Act
        let shown = memory.build_sampled(
            stale_ticket,
            (row.stale_saw)(START + 2 * SEC),
            DoctorRead::Current(stale_gather),
        );

        // Assert
        assert_eq!(
            state_of(&shown.items, DOCTOR_KEY),
            row.shown,
            "{}",
            row.name
        );
        assert_eq!(shown.counts, row.counts, "{}: {:#?}", row.name, shown.items);
        assert_keys_unique(&shown.items, row.name);
        assert_eq!(doctor_entries(&memory), doctor_before, "{}", row.name);
        assert_eq!(
            state_of(&shown.items, POOL_KEY).map(|state| state.1),
            Some(Some(START + SEC)),
            "{}: the fresh sample's pool applies",
            row.name
        );
        assert_eq!(memory.newest_sample(), Some(stale_ticket), "{}", row.name);
    }
}

/// The doctor entry, as stored.
fn doctor_entries(memory: &AttentionMemory) -> String {
    entry_of(memory, DOCTOR_KEY)
}

/// The entry stored under `key`, or empty when none is.
fn entry_of(memory: &AttentionMemory, key: &str) -> String {
    let all = memory.entries_debug();
    all.find(&format!("\"{key}\""))
        .map_or_else(String::new, |at| {
            let rest = &all[at..];
            let end = rest
                .find("folded")
                .map_or(rest.len(), |at| at + "folded: false".len());
            rest[..end].to_string()
        })
}

/// The next read whose gather began after the last applied one ended moves
/// doctor items again, dated by its own instant: after a read-only result
/// that listed a recovered finding, the recovery and its date stand with no
/// recurrence; a real later failure is a recurrence from that read; a real
/// later clearance a recovery from that read.
#[test]
fn the_next_ordered_doctor_result_keeps_the_history_and_records_real_changes() {
    // Arrange
    let memory = AttentionMemory::new();
    read(&memory, with_doctor_failure(START));
    let (stale_gather, fresh_gather) = overlapping(&memory);
    let fresh_ticket = sample(&memory);
    memory.build_sampled(
        fresh_ticket,
        at(START + SEC),
        DoctorRead::Current(fresh_gather),
    );
    let stale_ticket = sample(&memory);
    memory.build_sampled(
        stale_ticket,
        with_doctor_failure(START + 2 * SEC),
        DoctorRead::Current(stale_gather),
    );

    // Act
    let kept = read(&memory, at(START + 3 * SEC));
    let failed_again = read(&memory, with_doctor_failure(START + 4 * SEC));
    let cleared_again = read(&memory, at(START + 5 * SEC));

    // Assert
    assert_eq!(
        state_of(&kept, DOCTOR_KEY),
        Some((RECOVERED, Some(START), Some(START + SEC)))
    );
    assert_eq!(
        state_of(&failed_again, DOCTOR_KEY),
        Some((ACTIVE, Some(START + 4 * SEC), None))
    );
    assert_eq!(
        state_of(&cleared_again, DOCTOR_KEY),
        Some((RECOVERED, Some(START + 4 * SEC), Some(START + 5 * SEC)))
    );
}

/// A ticket-fresh read whose doctor result is read-only still ages out router
/// items, but never a doctor item: neither a held doctor failure past its
/// hold nor a doctor recovery past its hold, and nothing doctor-kind is
/// evicted at the bound.
#[test]
fn a_read_only_doctor_result_expires_and_evicts_no_doctor_item() {
    // Arrange
    let memory = AttentionMemory::new();
    read(
        &memory,
        AttentionInputs {
            pools: vec![empty_pool(POOL, 2)],
            ..with_doctor_failure(START)
        },
    );
    let (stale_gather, fresh_gather) = overlapping(&memory);
    let fresh_ticket = sample(&memory);
    memory.build_sampled(
        fresh_ticket,
        at(START + SEC),
        DoctorRead::Current(fresh_gather),
    );
    let doctor_before = doctor_entries(&memory);
    let late = START + 2 * FORGET_AFTER_MS;
    let crowded = AttentionInputs {
        pools: (0..=MAX_ENTRIES)
            .map(|n| empty_pool(&format!("pool-{n:04}"), 1))
            .collect(),
        ..at(late)
    };
    let stale_ticket = sample(&memory);

    // Act
    let shown = memory.build_sampled(stale_ticket, crowded, DoctorRead::Current(stale_gather));

    // Assert
    assert!(
        !doctor_before.is_empty(),
        "premise: a doctor entry is stored"
    );
    assert_eq!(doctor_entries(&memory), doctor_before);
    assert!(
        !memory.entries_debug().contains(&format!("\"{POOL_KEY}\"")),
        "control: the recovered pool aged out on this fresh sample"
    );
    assert!(
        find(&shown.items, DOCTOR_KEY).is_none(),
        "past its hold, not shown"
    );
}

/// A read with no doctor report never changes doctor memory and never stops
/// another read's doctor result. Read A gathers a failure, samples first and
/// lands last; read B samples later with no report, marking the pool empty;
/// read C sees the doctor clear. A's failure is recorded from A's own
/// instant, and A's reply also lists B's newer pool, undated since B saw it
/// after A's instant. B's pool stands, C records the recovery from its
/// instant, and the read after C shows no recurrence.
#[test]
fn a_read_with_no_report_neither_changes_doctor_items_nor_stops_an_older_sample_s_result() {
    // Arrange
    let memory = AttentionMemory::new();
    let a_gather = memory.gathered_now();
    let a_ticket = sample(&memory);
    let b_ticket = sample(&memory);
    let b = memory.build_sampled(
        b_ticket,
        with_empty_pool(START + SEC),
        DoctorRead::Unavailable,
    );

    // Act
    let a = memory.build_sampled(
        a_ticket,
        with_doctor_failure(START),
        DoctorRead::Current(a_gather),
    );
    let c = read(&memory, with_empty_pool(START + 2 * SEC));
    let after = read(&memory, with_empty_pool(START + 3 * SEC));

    // Assert
    assert!(find(&b.items, DOCTOR_KEY).is_none(), "{:#?}", b.items);
    assert_eq!(
        state_of(&a.items, DOCTOR_KEY),
        Some((ACTIVE, Some(START), None))
    );
    assert_eq!(
        state_of(&a.items, POOL_KEY),
        Some((ACTIVE, None, None)),
        "A's stale sample lists B's pool"
    );
    assert_eq!(a.counts, counts(1, 1, 0, 1));
    let pool = Some((ACTIVE, Some(START + SEC), None));
    assert_eq!(state_of(&c, POOL_KEY), pool, "B's pool stands");
    let recovery = Some((RECOVERED, Some(START), Some(START + 2 * SEC)));
    assert_eq!(state_of(&c, DOCTOR_KEY), recovery);
    assert_eq!(state_of(&after, DOCTOR_KEY), recovery, "no recurrence");
}

/// A read with no report and a stale sample shows the held doctor items as a
/// fresh read with no report would, and changes nothing.
#[test]
fn a_stale_read_with_no_report_shows_held_doctor_items_and_changes_nothing() {
    // Arrange
    let memory = AttentionMemory::new();
    let stale = sample(&memory);
    read(&memory, with_doctor_failure(START));
    let before = memory.stored_debug();

    // Act
    let shown = memory.build_sampled(stale, at(START + SEC), DoctorRead::Unavailable);

    // Assert
    assert_eq!(
        state_of(&shown.items, DOCTOR_KEY),
        Some((ACTIVE, Some(START), None))
    );
    assert_eq!(memory.stored_debug(), before);
}

/// A read with no report and a stale sample lists a remembered doctor
/// recovery as stored, but never with a date after its own instant: a
/// recovery the newer read dated later than the stale read's clock shows
/// as plain recovered, one dated at or before it keeps its date. The memory
/// is unchanged either way.
#[test]
fn a_stale_read_with_no_report_shows_a_doctor_recovery_dated_only_up_to_its_own_instant() {
    let recovered_at = START + 2 * SEC;
    let rows: [(&str, i64, Option<i64>); 3] = [
        ("recovery after the stale instant", START + SEC, None),
        (
            "recovery at the stale instant",
            recovered_at,
            Some(recovered_at),
        ),
        (
            "recovery before the stale instant",
            START + 3 * SEC,
            Some(recovered_at),
        ),
    ];
    for (name, stale_now, shown_recovery) in rows {
        // Arrange
        let memory = AttentionMemory::new();
        let stale = sample(&memory);
        read(&memory, with_doctor_failure(START));
        read(&memory, at(recovered_at));
        let before = memory.stored_debug();

        // Act
        let shown = memory.build_sampled(stale, at(stale_now), DoctorRead::Unavailable);

        // Assert
        assert_eq!(
            state_of(&shown.items, DOCTOR_KEY),
            Some((RECOVERED, Some(START), shown_recovery)),
            "{name}"
        );
        assert_eq!(shown.counts, counts(0, 0, 1, 0), "{name}");
        assert_eq!(memory.stored_debug(), before, "{name}");
    }
}

/// A restart starts a new memory whose tickets begin again. Its first read
/// is fresh whatever ticket it holds, so it lists what it sees, nothing from
/// the old process, and the next clear read clears it.
#[test]
fn after_a_restart_the_first_read_is_fresh_and_the_next_clears_it() {
    // Arrange
    let old = AttentionMemory::new();
    for n in 0..5 {
        read(&old, with_empty_pool(START + n * SEC));
    }
    let restarted = AttentionMemory::new();

    // Act
    let first = read(&restarted, with_doctor_failure(START - MIN));
    let cleared = read(&restarted, at(START - MIN + SEC));

    // Assert
    assert_eq!(
        old.newest_sample(),
        Some(SampleTicket(4)),
        "premise: the old process advanced its tickets"
    );
    assert_eq!(restarted.newest_sample(), Some(SampleTicket(1)));
    assert_eq!(state_of(&first, POOL_KEY), None, "{first:#?}");
    assert_eq!(
        state_of(&first, DOCTOR_KEY),
        Some((ACTIVE, Some(START - MIN), None))
    );
    assert_eq!(
        state_of(&cleared, DOCTOR_KEY),
        Some((RECOVERED, Some(START - MIN), Some(START - MIN + SEC)))
    );
}

/// The mixed case: a doctor result newer by its gather, carried by a read
/// whose sample is older than the memory's, so its instant precedes what a
/// newer sample recorded. Read D gathered first and saw the failure, read R
/// gathered after D's gather ended and saw it clear (or the reverse), then R
/// sampled before D, and D reached the memory first. R's doctor change is
/// recorded no earlier than the transition before it, so the recovery never
/// precedes the first sighting and a recurrence never precedes the
/// recovery; R's own reply shows no date after its own instant; the next
/// read shows the history.
#[test]
fn a_newer_doctor_result_on_an_older_sample_never_dates_a_change_before_the_last_one() {
    let d_now = START + 50 * SEC;
    let r_now = START + 40 * SEC;
    // (name, history, D saw, R saw, R shows, next shows)
    type Inputs = fn(i64) -> AttentionInputs;
    type Shown = Option<(ItemState, Option<i64>, Option<i64>)>;
    type History = &'static [(i64, Inputs)];
    let rows: [(&str, History, Inputs, Inputs, Shown, Shown); 2] = [
        (
            "repair: recovered no earlier than first seen",
            &[],
            with_doctor_failure,
            at,
            Some((RECOVERED, None, None)),
            Some((RECOVERED, Some(d_now), Some(d_now))),
        ),
        (
            "break: recurs no earlier than the recovery",
            &[(START, with_doctor_failure)],
            at,
            with_doctor_failure,
            Some((ACTIVE, None, None)),
            Some((ACTIVE, Some(d_now), None)),
        ),
    ];
    for (name, history, d_saw, r_saw, r_shows, next_shows) in rows {
        // Arrange
        let memory = AttentionMemory::new();
        for (now, inputs) in history {
            read(&memory, inputs(*now));
        }
        let d_gather = memory.gathered_now();
        let r_gather = memory.gathered_now();
        let r_ticket = sample(&memory);
        let d_ticket = sample(&memory);
        memory.build_sampled(d_ticket, d_saw(d_now), DoctorRead::Current(d_gather));

        // Act
        let r = memory.build_sampled(r_ticket, r_saw(r_now), DoctorRead::Current(r_gather));
        let next = read(&memory, r_saw(d_now + SEC));

        // Assert
        assert_eq!(state_of(&r.items, DOCTOR_KEY), r_shows, "{name}: R's reply");
        assert_eq!(state_of(&next, DOCTOR_KEY), next_shows, "{name}: next read");
        let item = expect_item(&next, DOCTOR_KEY);
        assert!(
            item.recovered_at_ms
                .is_none_or(|at_ms| Some(at_ms) >= item.since_ms),
            "{name}: {item:#?}"
        );
    }
}

/// A sequential read never meets the mixed-case limit: each read is newer in
/// both orders, so every date is the read's own instant, even when the
/// clock stepped back between reads.
#[test]
fn sequential_doctor_reads_are_dated_by_each_read_even_across_a_clock_step_back() {
    // Arrange
    let memory = AttentionMemory::new();
    read(&memory, with_doctor_failure(START));

    // Act
    let cleared = read(&memory, at(START - MIN));
    let recurred = read(&memory, with_doctor_failure(START - 30 * SEC));

    // Assert
    assert_eq!(
        state_of(&cleared, DOCTOR_KEY),
        Some((RECOVERED, Some(START), Some(START - MIN))),
        "today's dating: the clearing read's own instant"
    );
    assert_eq!(
        state_of(&recurred, DOCTOR_KEY),
        Some((ACTIVE, Some(START - 30 * SEC), None))
    );
}

/// The pools-section doctor finding folds under a `pool_empty` the same read
/// lists. A read-only doctor result that sees the finding while its fresh
/// sample lists the pool neither shows the finding nor unfolds the memory's.
#[test]
fn a_read_only_doctor_result_neither_shows_nor_unfolds_a_folded_finding() {
    // Arrange
    let memory = AttentionMemory::new();
    read(&memory, with_pool_failure(START, false));
    let (stale_gather, fresh_gather) = overlapping(&memory);
    let fresh_ticket = sample(&memory);
    memory.build_sampled(
        fresh_ticket,
        with_pool_failure(START + SEC, true),
        DoctorRead::Current(fresh_gather),
    );
    let pool_doctor = format!("doctor_failure:pools/{POOL}");
    let before = entry_of(&memory, &pool_doctor);
    let stale_ticket = sample(&memory);

    // Act
    let shown = memory.build_sampled(
        stale_ticket,
        with_pool_failure(START + 2 * SEC, true),
        DoctorRead::Current(stale_gather),
    );

    // Assert
    assert!(before.contains("folded: true"), "premise: {before}");
    assert!(
        find(&shown.items, &pool_doctor).is_none(),
        "{:#?}",
        shown.items
    );
    assert_eq!(entry_of(&memory, &pool_doctor), before);
}

// ---- many readers --------------------------------------------------------

/// Many reads gather, sample and reconcile on their own threads while the
/// pool and a doctor finding both alternate. Each read takes its gather marks
/// and its ticket with its own observations inside, as production does, and
/// reaches the memory whenever the scheduler lets it. No reply lists a key
/// twice, dates a recovery before the item's first sighting, or shows a date
/// after its own instant; the memory ends on the last sample.
#[test]
fn many_concurrent_readers_never_reverse_or_misdate_an_item() {
    const READERS: i64 = 16;
    for round in 0..100 {
        let memory = Arc::new(AttentionMemory::new());
        let clock = Arc::new(parking_lot::Mutex::new(START));
        let doctor_failing = Arc::new(parking_lot::Mutex::new(false));
        let start = Arc::new(Barrier::new(usize::try_from(READERS).expect("small")));
        let workers: Vec<_> = (0..READERS)
            .map(|_| {
                let memory = Arc::clone(&memory);
                let clock = Arc::clone(&clock);
                let doctor_failing = Arc::clone(&doctor_failing);
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    let began = memory.doctor_gather_began();
                    let failing = {
                        let mut flag = doctor_failing.lock();
                        *flag = !*flag;
                        *flag
                    };
                    let gather = memory.doctor_gather_ended(began);
                    let (ticket, inputs) = memory.sample_with(|| {
                        let mut now = clock.lock();
                        *now += SEC;
                        let base = if (*now / SEC) % 3 == 0 {
                            with_empty_pool(*now)
                        } else {
                            at(*now)
                        };
                        if failing {
                            AttentionInputs {
                                doctor_findings: with_doctor_failure(*now).doctor_findings,
                                ..base
                            }
                        } else {
                            base
                        }
                    });
                    let now = inputs.now_ms;
                    (
                        now,
                        memory.build_sampled(ticket, inputs, DoctorRead::Current(gather)),
                    )
                })
            })
            .collect();

        let results: Vec<(i64, Attention)> = workers
            .into_iter()
            .map(|worker| worker.join().expect("worker"))
            .collect();

        for (now, result) in &results {
            assert_keys_unique(&result.items, &format!("round {round}"));
            for item in &result.items {
                assert!(
                    item.recovered_at_ms
                        .is_none_or(|at_ms| item.since_ms.is_none_or(|since| at_ms >= since)),
                    "round {round}: {item:#?}"
                );
                assert!(
                    item.since_ms.is_none_or(|at_ms| at_ms <= *now)
                        && item.recovered_at_ms.is_none_or(|at_ms| at_ms <= *now),
                    "round {round}: a date after the read's own {now}: {item:#?}"
                );
            }
        }
        assert_eq!(
            memory.newest_sample(),
            Some(SampleTicket(u64::try_from(READERS - 1).expect("small"))),
            "round {round}: the memory ends on the last sample"
        );
        let last = START + READERS * SEC;
        let next = read(&memory, at(last + SEC));
        for item in &next {
            assert!(
                item.recovered_at_ms
                    .is_none_or(|at_ms| item.since_ms.is_none_or(|since| at_ms >= since)),
                "round {round}: {item:#?}"
            );
        }
    }
}
