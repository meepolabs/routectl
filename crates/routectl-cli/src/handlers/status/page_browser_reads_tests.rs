// Who may ask the usage database, and when, in a real headless Chrome: no
// wait follows the system clock, an answer for a choice left behind changes
// nothing, a failing status read leaves the busy message's reason alone, and
// Refresh stays blocked, focus kept, while the read it asked for is out.
// `include!`d into a child module of `page::tests`; the scenarios live in
// page_browser_reads_driver.js.

use serde_json::{Value, json};

const READS_DRIVER: &str = include_str!("page_browser_reads_driver.js");

/// Page time, not wall time: covers the busy limit, three failed status
/// rounds and the limit again.
const READS_BUDGET_MS: u64 = 500_000;

fn reads_scenario(name: &'static str, hash: &'static str) -> Value {
    reads_scenario_with(name, hash, &[])
}

fn reads_scenario_with(name: &'static str, hash: &'static str, switches: &[&str]) -> Value {
    browser::run_scenario_with(
        &browser::Scenario {
            name,
            hash,
            snippets: &[READS_DRIVER],
            budget_ms: READS_BUDGET_MS,
        },
        switches,
    )
    .result
}

/// Whether two looks of the button are drawn alike: the contrasts of its
/// text, border and background, within the rounding of a color channel.
fn is_same_look(a: &Value, b: &Value) -> bool {
    ["text", "border", "background"]
        .iter()
        .all(|part| (ratio(&a[part]) - ratio(&b[part])).abs() < 0.06)
}

fn ratio(value: &Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("a contrast: {value:#}"))
}

fn ms(value: &Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("a page time: {value:#}"))
}

/// Whether `at` is `wait` after `from`: a little early for the driver's own
/// polling, and with room for a slow machine.
fn is_due(at: &Value, from: &Value, wait: f64) -> bool {
    let late = ms(at) - ms(from) - wait;
    (-100.0..=2_000.0).contains(&late)
}

fn rows<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} is a list: {value:#}"))
}

/// The system clock going back an hour puts off none of the page's waits:
/// the next try after a click that found the database busy, the busy limit,
/// the healthy cadence and the problem list's next read come when they would
/// have.
///
/// Mutation checks: read Date.now() for the click, the ladder's due time and
/// its timer -> red (the first row); in retryBusy -> red (the second); for the
/// last attempt's time -> red (the third); in the problem list's wait -> red
/// (the fourth).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_clock_set_back_puts_off_no_wait() {
    let click = reads_scenario("reads-clock-click", "traffic");
    let reads = rows(&click, "reads");
    assert_eq!(reads.len(), 2, "the click's read and the next: {click:#}");
    assert!(
        is_due(&reads[1]["at"], &click["message_at"], 10_000.0),
        "{click:#}"
    );

    for (name, hash, wait) in [
        ("reads-clock-retries", "traffic", 15_000.0),
        ("reads-clock-cadence", "traffic", 5_000.0),
        ("reads-clock-problems", "doctor", 10_000.0),
    ] {
        let out = reads_scenario(name, hash);
        assert!(out["at"].is_number(), "{name}: never came: {out:#}");
        let late = ms(&out["at"]) - ms(&out["from"]) - wait;
        // A read on the cadence goes out with the first status round at or
        // after it, which is up to one cadence later.
        assert!((-100.0..=6_000.0).contains(&late), "{name}: {late}");
    }
}

/// The answer for the provider or the grouping picked before, good or busy,
/// that comes after the newer one's leaves the newer one on screen, sends
/// nothing and keeps the page asking for the newer choice.
///
/// Mutation check: return true from fetchTicketIsCurrent -> every row red (the
/// good one repaints, the busy one sends a retry).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_late_answer_for_the_earlier_choice_changes_nothing() {
    for (name, hash, key) in [
        ("reads-late-good-provider", "now", "provider"),
        ("reads-late-busy-provider", "now", "provider"),
        ("reads-late-good-group", "traffic", "group"),
        ("reads-late-busy-group", "traffic", "group"),
    ] {
        let out = reads_scenario(name, hash);

        assert_ne!(
            out["old"][key], out["new"][key],
            "premise: two choices: {out:#}"
        );
        assert_eq!(out["answers_differ"], true, "premise: {name}: {out:#}");
        assert!(out["before"]["figures"].is_string(), "{name}: {out:#}");
        assert_eq!(out["after"], out["before"], "{name}: {out:#}");
        assert_eq!(out["sent_by_it"], 0, "{name}: {out:#}");
        assert_eq!(out["next"][key], out["new"][key], "{name}: {out:#}");
        assert_eq!(out["most_out"], 1, "{name}: {out:#}");
    }
}

/// A range picked while the message is up starts without it and waits out
/// its own limit.
///
/// Mutation check: drop endBusyCount from queryInputChanged -> red (the
/// message is back after about a second).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_range_picked_over_the_message_gets_its_own_limit() {
    let out = reads_scenario("reads-range-over-message", "traffic");

    let states = rows(&out, "states");
    assert_eq!(
        states.iter().map(|s| &s["shown"]).collect::<Vec<_>>(),
        [
            &json!({ "message": false, "loading": true }),
            &json!({ "message": true, "loading": false }),
        ],
        "{out:#}"
    );
    let reads = rows(&out, "reads");
    assert!(reads.iter().all(|r| r["window"] == "week"), "{out:#}");
    assert!(
        ms(&out["message_at"]) - ms(&reads[0]["at"]) >= 15_000.0,
        "{out:#}"
    );
    assert_eq!(out["most_out"], 1, "{out:#}");
}

/// A click's read is out when the range changes: its failure, coming after
/// the new range's first answer, changes nothing on screen and ends neither
/// the cadence of a healthy new range nor the retries of a busy one.
///
/// Mutation check: return true from fetchTicketIsCurrent -> red in both.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_dropped_clicks_late_failure_changes_nothing() {
    for (name, longest_wait) in [
        ("reads-click-then-range-good", 7_500.0),
        ("reads-click-then-range-busy", 3_000.0),
    ] {
        let out = reads_scenario(name, "traffic");

        assert_eq!(out["click_dropped"], true, "{name}: {out:#}");
        assert_eq!(out["after"], out["before"], "{name}: {out:#}");
        let reads = rows(&out, "reads");
        assert!(reads.iter().all(|r| r["window"] == "week"), "{out:#}");
        let count = out["reads_at_failure"].as_u64().expect("a count") as usize;
        assert!(reads.len() >= count + 2, "{name}: {out:#}");
        for pair in reads[count - 1..].windows(2) {
            let gap = ms(&pair[1]["at"]) - ms(&pair[0]["at"]);
            assert!(gap < longest_wait, "{name}: a wait of {gap}: {out:#}");
        }
        assert_eq!(out["most_out"], 1, "{name}: {out:#}");
    }
}

/// While only the status request fails, or times out, the busy message over
/// kept figures goes once and comes back once, with the first good round, over
/// three failed rounds and more; the figures move with it and at no other time.
///
/// Mutation checks: draw the message whatever the status reads do -> red (it
/// never goes); leave isStatusFailing set after a good round -> red (it never
/// comes back).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_failing_status_read_hides_the_busy_message_once() {
    for (name, hash) in [
        ("reads-status-fails-now", "now"),
        ("reads-status-fails-traffic", "traffic"),
        ("reads-status-hangs-now", "now"),
        ("reads-status-hangs-traffic", "traffic"),
    ] {
        let out = reads_scenario(name, hash);

        assert!(
            out["failed_rounds"].as_u64().is_some_and(|n| n >= 3),
            "{out:#}"
        );
        let states = rows(&out, "states");
        assert_eq!(
            states
                .iter()
                .map(|s| &s["shown"]["message"])
                .collect::<Vec<_>>(),
            [true, false, true],
            "{name}: {out:#}"
        );
        assert_eq!(
            states[2]["shown"], states[0]["shown"],
            "{name}: everything is back in its place: {out:#}"
        );
        assert_eq!(states[1]["shown"]["card"], json!(null), "{name}: {out:#}");
        assert!(
            ms(&out["message_at"]) - ms(&out["good_round_at"]) < 1_000.0,
            "{name}: back with the good round, not with a later read: {out:#}"
        );
        assert!(out["during"]["figures"].is_string(), "{name}: {out:#}");
        assert_eq!(out["during"]["stale"], true, "{name}: {out:#}");
    }
}

/// Without figures the busy message stands, in its words and its place, while
/// the status request fails or times out and after it works again.
///
/// Mutation check: read saysBusy in stateCard -> red (the failed-read card
/// takes its place).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_failing_status_read_leaves_a_busy_message_without_figures() {
    for (name, hash) in [
        ("reads-status-fails-now-empty", "now"),
        ("reads-status-fails-traffic-empty", "traffic"),
        ("reads-status-hangs-now-empty", "now"),
        ("reads-status-hangs-traffic-empty", "traffic"),
    ] {
        let out = reads_scenario(name, hash);

        assert!(
            out["failed_rounds"].as_u64().is_some_and(|n| n >= 3),
            "premise: {name}: {out:#}"
        );
        assert_eq!(out["figures"], json!(null), "premise: {name}: {out:#}");
        let states = rows(&out, "states");
        assert_eq!(states[0]["shown"]["message"], true, "{name}: {out:#}");
        assert_eq!(states[0]["shown"]["card"], json!(null), "{name}: {out:#}");
        assert_eq!(states.len(), 1, "{name}: nothing changes: {out:#}");
    }
}

/// A failed status round does not take the reason from the figures: the next
/// good round draws the message again with no usage read in between.
///
/// Mutation check: mark a busy source in markQuerySourcesTransport -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_good_round_alone_brings_the_busy_message_back() {
    for (name, hash) in [
        ("reads-status-once-now", "now"),
        ("reads-status-once-traffic", "traffic"),
    ] {
        let out = reads_scenario(name, hash);

        assert_eq!(out["failed_rounds"], 1, "premise: {name}: {out:#}");
        assert_eq!(
            out["sent"], 0,
            "premise: no usage read helped: {name}: {out:#}"
        );
        assert_eq!(out["message"], true, "{name}: {out:#}");
    }
}

/// With the connection cut the usage read fails too, which ends the reason:
/// the message comes back only after a limit of its own.
///
/// Mutation check: keep the code in markSourceTransport -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_cut_connection_ends_the_busy_reason() {
    for (name, hash) in [("reads-cut-now", "now"), ("reads-cut-traffic", "traffic")] {
        let out = reads_scenario(name, hash);

        assert!(
            ms(&out["message_at"]) - ms(&out["first_busy_at"]) >= 14_900.0,
            "{name}: {out:#}"
        );
    }
}

/// Over kept figures, a limit that passes while the status reads are failing
/// shows nothing until the first good round.
///
/// Mutation check: draw the message whatever the status reads do -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_busy_limit_passed_in_an_outage_is_said_after_it() {
    let out = reads_scenario("reads-limit-in-outage", "traffic");

    assert!(
        out["sent"].as_u64().is_some_and(|n| n > 15),
        "premise: the retries went on to the limit: {out:#}"
    );
    assert_eq!(out["during"]["message"], false, "{out:#}");
    assert_eq!(out["during"]["stale"], true, "{out:#}");
    assert_eq!(
        rows(&out, "states")
            .iter()
            .map(|s| &s["shown"]["message"])
            .collect::<Vec<_>>(),
        [false, true],
        "{out:#}"
    );
}

/// After a click that asked the busy database, Refresh keeps its blocked look
/// until that read ends, over a status round of the page's own too, and opens
/// then, however the read ended: an answer, a busy one, a failure, the page's
/// own time limit, or a new range, provider or view that dropped it. Only a
/// stopped page leaves it blocked.
///
/// Mutation checks: drop queryCtrlIsClick from isRefreshBlocked -> every row
/// red; set it and never clear it -> every row but the stopped page red; drop
/// dropQueryRead from queryInputChanged -> the view's row red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_is_blocked_while_its_read_is_out() {
    for name in [
        "reads-button-good",
        "reads-button-busy",
        "reads-button-fails",
        "reads-button-timeout",
        "reads-button-range",
        "reads-button-provider",
        "reads-button-tab",
        "reads-button-forbidden",
    ] {
        let out = reads_scenario(name, "now");

        assert!(
            is_same_look(&out["look"], &out["dimmed"]),
            "{name}: {out:#}"
        );
        assert_eq!(out["look"]["cursor"], "default", "{name}: {out:#}");
        assert_eq!(out["opened_while_out"], 0, "{name}: {out:#}");
        assert_eq!(out["blocked_while_out"], true, "{name}: {out:#}");
        if name == "reads-button-forbidden" {
            assert_eq!(out["blocked_after"], true, "{name}: {out:#}");
            continue;
        }
        assert_eq!(out["blocked_after"], false, "{name}: {out:#}");
        assert!(
            is_same_look(&out["look_after"], &out["open"]),
            "{name}: {out:#}"
        );
        assert!(
            ms(&out["open_at"]) - ms(&out["ended_at"]) < 2_000.0,
            "{name}: {out:#}"
        );
        if name == "reads-button-timeout" {
            let limit = declared_int(&script(), "QUERY_TIMEOUT_MS") as f64;
            assert!(
                (limit - 100.0..limit + 2_000.0).contains(&ms(&out["read_for_ms"])),
                "{name}: {out:#}"
            );
        }
    }
}

/// A view whose own usage read was refused sends none when it is opened, and
/// the read a click left out is dropped there all the same, so Refresh opens.
///
/// Mutation check: drop dropQueryRead from queryInputChanged -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_opens_on_a_view_that_sends_no_read() {
    let out = reads_scenario("reads-button-refused", "now");

    assert_eq!(out["dropped"], true, "{out:#}");
    assert_eq!(out["sent"], 0, "premise: no read takes its place: {out:#}");
    assert!(
        ms(&out["open_at"]) - ms(&out["ended_at"]) < 2_000.0,
        "{out:#}"
    );
}

/// The page's own try does not block Refresh, and a click while it is out
/// starts the status round alone: never a second read, and the first is left
/// to answer.
///
/// Mutation checks: drop queryInFlight from askBusyDatabase -> red; block the
/// button for every usage read -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_click_beside_the_pages_own_read_sends_none() {
    let out = reads_scenario("reads-own-try-out", "traffic");

    assert_eq!(
        out["blocked_by_round"], true,
        "premise: the click counted: {out:#}"
    );
    assert_eq!(out["open_while_out"], true, "{out:#}");
    assert_eq!(out["sent"], 0, "{out:#}");
    assert_eq!(out["own_dropped"], false, "{out:#}");
    assert_eq!(out["most_out"], 1, "{out:#}");
}

/// Refresh pressed from the keyboard keeps the focus while it is blocked and
/// after, on a plain round and over a slow usage read, and a second press
/// sends nothing. Focus moved elsewhere meanwhile stays there.
///
/// Mutation check: set `disabled` in syncRefreshBtn -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_keeps_the_keyboard_focus() {
    let plain = reads_scenario("reads-focus-plain", "traffic");
    assert_eq!(plain["blocked"], true, "{plain:#}");
    assert_eq!(plain["during"], "refresh", "{plain:#}");
    assert_eq!(plain["after"], "refresh", "{plain:#}");

    for (name, focused) in [
        ("reads-focus-stays", "refresh"),
        ("reads-focus-moved", "tab-doctor"),
    ] {
        let out = reads_scenario(name, "traffic");
        assert_eq!(out["during"], "refresh", "{name}: {out:#}");
        assert_eq!(out["sent"], 1, "{name}: {out:#}");
        assert_eq!(out["still_out"], true, "{name}: {out:#}");
        assert_eq!(out["before_answer"], focused, "{name}: {out:#}");
        assert_eq!(out["after"], focused, "{name}: {out:#}");
    }
}

/// Blocked with the keyboard focus on it, Refresh draws its focus ring at 3:1
/// or more against the button and the bar, in both themes, while its text and
/// border are as faint as at 45% opacity; a pointer over it changes nothing.
///
/// Mutation check: give the blocked rule `opacity: 0.45` in place of its
/// colors -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_blocked_refresh_keeps_its_focus_ring() {
    for (is_dark, scheme) in [
        (true, "--blink-settings=preferredColorScheme=0"),
        (false, "--blink-settings=preferredColorScheme=1"),
    ] {
        let out = reads_scenario_with("reads-focus-ring", "traffic", &[scheme]);

        assert_eq!(out["dark"], is_dark, "premise: {out:#}");
        assert_eq!(out["still_out"], true, "premise: {out:#}");
        assert!(
            !is_same_look(&out["open"]["look"], &out["open"]["hovered"]),
            "premise: an open button answers the pointer: {out:#}"
        );
        assert_eq!(out["ring"]["is_drawn"], true, "{out:#}");
        for side in ["inside", "outside"] {
            assert!(ratio(&out["ring"][side]) >= 3.0, "{side}: {out:#}");
        }
        assert!(is_same_look(&out["look"], &out["dimmed"]), "{out:#}");
        assert!(is_same_look(&out["hovered"], &out["look"]), "{out:#}");
    }
}
