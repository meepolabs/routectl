use std::time::Duration;

use super::*;

fn totals(held: u32, let_through: u32, minutes_held: u32) -> LimitTotals {
    LimitTotals {
        held,
        let_through,
        minutes_held,
    }
}

/// Two held and one let through at the end of the first minute, read ever
/// later with nothing in between: the counts last through the fifth minute
/// and are gone with the sixth, and reading them changes nothing.
#[test]
fn counts_run_out_after_five_minutes_without_traffic() {
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    let mut counts = LimitCounts::starting_at(start);
    counts.count_held(at(59));
    counts.count_held(at(59));
    counts.count_let_through(at(59));

    let read = [59, 60, 299, 300, 3_600, 299].map(|secs| (secs, counts.totals(at(secs))));

    let all = totals(2, 1, 1);
    let none = totals(0, 0, 0);
    assert_eq!(
        read,
        [
            (59, all),
            (60, all),
            (299, all),
            (300, none),
            (3_600, none),
            (299, all)
        ]
    );
}

/// One held in every minute for seven minutes: five are ever counted, and a
/// minute that takes over a cell starts from nothing.
#[test]
fn a_new_minute_replaces_the_one_five_minutes_before() {
    let start = Instant::now();
    let mut counts = LimitCounts::starting_at(start);

    let read: Vec<LimitTotals> = (0..7)
        .map(|minute| {
            let now = start + Duration::from_mins(minute);
            counts.count_held(now);
            counts.totals(now)
        })
        .collect();

    assert_eq!(
        read,
        [1, 2, 3, 4, 5, 5, 5].map(|minutes| totals(minutes, 0, minutes))
    );
}
