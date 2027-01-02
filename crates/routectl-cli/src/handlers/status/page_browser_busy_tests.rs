// A busy usage database in a real headless Chrome: a collision is retried
// without a word, a longer wait marks the figures not current, and only a
// database that stays busy becomes a visible problem. `include!`d into a child
// module of `page::tests`; the scenarios live in page_browser_busy_driver.js.

use serde_json::Value;

const BUSY_DRIVER: &str = include_str!("page_browser_busy_driver.js");

/// Page time, not wall time: covers the limit, the backoff steps after it and
/// the recovery.
const BUSY_BUDGET_MS: u64 = 500_000;

const BUSY_WORDS: &str = "The usage database is still busy; retrying";

fn busy_scenario(name: &'static str, hash: &'static str) -> Value {
    browser::run_scenario(&browser::Scenario {
        name,
        hash,
        snippets: &[BUSY_DRIVER],
        budget_ms: BUSY_BUDGET_MS,
    })
    .result
}

fn list<'a>(value: &'a Value, what: &str) -> &'a [Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{what} is a list: {value:#}"))
}

fn page_ms(value: &Value) -> u64 {
    value["at"]
        .as_u64()
        .unwrap_or_else(|| panic!("a page time: {value:#}"))
}

/// The declared limit, so a test never carries a second copy of it.
fn limit_ms() -> u64 {
    declared_int(&script(), "BUSY_LIMIT_MS")
}

/// The states before the first one that shows a card, and that one.
fn split_at_card<'a>(states: &'a [Value], name: &str) -> (&'a [Value], &'a Value) {
    let at = states
        .iter()
        .position(|s| !s["shown"]["card"].is_null())
        .unwrap_or_else(|| panic!("{name}: no problem was ever shown: {states:#?}"));
    (&states[..at], &states[at])
}

/// Three busy answers in a row, as another open page causes, change nothing
/// on screen, however long they took: the figures stay, with no mark, until
/// the next good answer moves them.
///
/// Mutation checks: hand a busy answer to applyQueryOutcome, or mark the
/// source from the third busy answer on -> red; give up on time alone -> red
/// (the slow rows show a card).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_short_busy_spell_changes_nothing_on_screen() {
    for (name, hash) in [
        ("busy-3-now", "now"),
        ("busy-3-traffic", "traffic"),
        ("busy-3-slow-now", "now"),
        ("busy-3-slow-traffic", "traffic"),
    ] {
        let out = busy_scenario(name, hash);

        let states = list(&out["states"], name);
        for state in states {
            assert!(
                state["shown"]["card"].is_null(),
                "{name}: a card showed: {out:#}"
            );
            assert_eq!(state["shown"]["stale"], false, "{name}: {out:#}");
            assert_eq!(state["shown"]["loading"], false, "{name}: {out:#}");
        }
        let last = states.last().expect("a last state");
        assert_eq!(
            last["busy_answers"], 3,
            "positive control: three busy answers: {out:#}"
        );
        assert_ne!(
            states[0]["shown"]["figures"], last["shown"]["figures"],
            "positive control: the good answer after them was drawn: {out:#}"
        );
    }
}

/// The fourth busy answer in a row marks the kept figures not current, and
/// the next good answer clears the mark. No card shows in between.
///
/// Mutation check: drop the mark in retryBusy -> red (never stale); drop the
/// payload with the mark -> red (the figures go).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_longer_busy_spell_keeps_the_figures_marked_stale() {
    for (name, hash) in [("busy-6-now", "now"), ("busy-6-traffic", "traffic")] {
        let out = busy_scenario(name, hash);

        let states = list(&out["states"], name);
        assert!(
            states.iter().all(|s| s["shown"]["card"].is_null()),
            "{name}: a card showed: {out:#}"
        );
        let stale: Vec<&Value> = states
            .iter()
            .filter(|s| s["shown"]["stale"] == true)
            .collect();
        assert_eq!(stale.len(), 1, "{name}: {out:#}");
        assert_eq!(stale[0]["busy_answers"], 4, "{name}: {out:#}");
        assert_eq!(
            stale[0]["shown"]["figures"], states[0]["shown"]["figures"],
            "{name}: the kept figures moved: {out:#}"
        );
        let last = &states.last().expect("a last state")["shown"];
        assert_eq!(last["stale"], false, "{name}: {out:#}");
        assert_ne!(last["figures"], states[0]["shown"]["figures"], "{name}");
    }
}

/// A view that has no figures yet stays in its loading form through the same
/// spell, then draws them.
///
/// Mutation check: mark the source whether or not it holds a payload -> red
/// (the card shows).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_busy_first_load_stays_in_its_loading_form() {
    for (name, hash) in [
        ("busy-first-load-now", "now"),
        ("busy-first-load-traffic", "traffic"),
    ] {
        let out = busy_scenario(name, hash);

        let states = list(&out["states"], name);
        let (last, waiting) = states.split_last().expect("some states");
        assert!(!waiting.is_empty(), "{name}: {out:#}");
        for state in waiting {
            assert_eq!(state["shown"]["loading"], true, "{name}: {out:#}");
            assert!(state["shown"]["card"].is_null(), "{name}: {out:#}");
        }
        assert!(last["shown"]["figures"].is_string(), "{name}: {out:#}");
        assert_eq!(last["busy_answers"], 6, "{name}: {out:#}");
    }
}

/// A database that stays busy becomes a visible problem once the limit has
/// passed since the first busy answer: a message in plain words over the
/// kept figures, the raw code only as its tooltip. The head above it says
/// since when, so the message does not. The page sends one read at a time
/// throughout, follows the ordinary backoff after the limit, and draws
/// current figures again when the database answers; a collision after that is
/// a new one and stays silent.
///
/// Mutation checks: never give up in retryBusy -> red (no message); drop the
/// figures in setBusyOverFigures -> red; add the last good read to the message over
/// figures -> red; keep the first busy answer's time over a good answer -> red
/// (the later collision shows a message).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_database_that_stays_busy_becomes_a_problem_and_recovers() {
    for (name, hash) in [
        ("busy-for-good-now", "now"),
        ("busy-for-good-traffic", "traffic"),
    ] {
        let out = busy_scenario(name, hash);

        let states = list(&out["busy_states"], name);
        let sent: Vec<u64> = list(&out["busy_queries"], name)
            .iter()
            .map(page_ms)
            .collect();
        let (before, problem) = split_at_card(states, name);
        assert_eq!(problem["shown"]["card"], BUSY_WORDS, "{name}: {out:#}");
        assert_eq!(problem["shown"]["card_title"], "db_busy", "{name}");
        assert_eq!(problem["shown"]["stale"], true, "{name}: {out:#}");
        assert!(
            states
                .iter()
                .all(|s| s["shown"]["figures"] == states[0]["shown"]["figures"]),
            "{name}: the figures stay throughout: {out:#}"
        );
        assert!(!before.is_empty(), "{name}: {out:#}");
        assert!(states[0]["shown"]["figures"].is_string(), "{name}: {out:#}");
        let waited = page_ms(problem) - sent[0];
        let limit = limit_ms();
        assert!(
            (limit..limit + 5_000).contains(&waited),
            "{name}: the card came after {waited} ms, the limit is {limit} ms"
        );

        let gaps: Vec<u64> = sent.windows(2).map(|w| w[1] - w[0]).collect();
        let (after, during) = gaps
            .split_last_chunk::<2>()
            .map(|(during, after)| (after, during))
            .expect("reads on both sides of the limit");
        assert!(
            during.iter().all(|gap| (100..3_000).contains(gap)),
            "{name}: one short-spaced read at a time up to the limit: {gaps:?}"
        );
        assert!(
            after[0] >= 9_000 && after[1] >= 19_000,
            "{name}: the backoff steps after the limit: {gaps:?}"
        );

        let recovered = &out["recovered"][0]["shown"];
        assert!(recovered["figures"].is_string(), "{name}: {out:#}");
        assert_eq!(recovered["stale"], false, "{name}: {out:#}");
        for later in list(&out["later_states"], name) {
            assert!(later["shown"]["card"].is_null(), "{name}: {out:#}");
            assert_eq!(later["shown"]["stale"], false, "{name}: {out:#}");
        }
    }
}

/// A change of range or view during the retries starts a count of its own:
/// the new selection waits out the whole limit in its loading form, and no
/// read for the selection left behind is sent again.
///
/// Mutation check: keep the first busy answer's time over queryInputChanged
/// -> red (the card comes early).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_new_selection_starts_its_own_busy_count() {
    for (name, window, bucketed) in [
        ("busy-range-moved", "week", false),
        ("busy-view-moved", "today", true),
    ] {
        let out = busy_scenario(name, "traffic");

        assert_eq!(
            out["stale_before"], true,
            "positive control: the count was running: {out:#}"
        );
        let queries = list(&out["queries"], name);
        assert!(
            queries
                .iter()
                .all(|q| q["window"] == window && q["bucketed"] == bucketed),
            "{name}: {out:#}"
        );
        let (before, problem) = split_at_card(list(&out["states"], name), name);
        assert!(
            before.iter().all(|s| s["shown"]["loading"] == true),
            "{name}: {out:#}"
        );
        assert_eq!(problem["shown"]["card"], BUSY_WORDS, "{name}: {out:#}");
        let waited = page_ms(problem) - page_ms(&queries[0]);
        assert!(
            waited >= limit_ms(),
            "{name}: the card came {waited} ms after the change"
        );
    }
}

/// An aggregate round that lands while a busy retry is armed leaves the read
/// to that retry: a good round sends none of its own, and a failed one does
/// not turn the waiting view into a failure.
///
/// Mutation checks: drop the armed retry from queryInFlight -> red (the good
/// round sends a fifth read); from queryInFlightFor -> red (the failed round
/// shows a card).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_round_landing_on_an_armed_busy_retry_leaves_it_alone() {
    for name in ["busy-round-lands", "busy-round-fails"] {
        let out = busy_scenario(name, "traffic");

        assert_eq!(
            out["queries_at_round"], 3,
            "positive control: the round landed before the retry fired: {out:#}"
        );
        assert_eq!(out["queries"], 4, "{name}: {out:#}");
        let (last, waiting) = list(&out["states"], name).split_last().expect("states");
        assert!(
            waiting.iter().all(|s| s["shown"]["loading"] == true),
            "{name}: {out:#}"
        );
        assert!(last["shown"]["figures"].is_string(), "{name}: {out:#}");
    }
}

fn page_times(out: &Value, key: &str) -> Vec<u64> {
    list(&out[key], key)
        .iter()
        .map(|at| at.as_u64().expect("a page time"))
        .collect()
}

fn page_time(out: &Value, key: &str) -> u64 {
    out[key]
        .as_u64()
        .unwrap_or_else(|| panic!("{key} is a page time: {out:#}"))
}

/// Whether `at` is `ms` after `from`, with room for a slow machine and for the
/// rounding of page times to whole milliseconds.
fn is_after(at: u64, from: u64, ms: u64) -> bool {
    (from + ms - 2..=from + ms + 2_000).contains(&at)
}

/// While the message is up, a click on Refresh asks the database at once
/// beside the status round it starts, on Now and Traffic, over figures and
/// without any. The round that lands after the answer does not ask again.
///
/// Mutation checks: drop the askBusyDatabase call in kickRefresh -> red; drop
/// the last attempt's time from queryNudgeDue -> red (the round asks again).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_asks_a_busy_database_again_at_once() {
    for (name, hash) in [
        ("busy-refresh-free-now", "now"),
        ("busy-refresh-free-traffic", "traffic"),
        ("busy-refresh-free-first-load", "traffic"),
    ] {
        let out = busy_scenario(name, hash);

        let clicked = page_time(&out, "clicked_at");
        assert!(
            clicked < page_time(&out, "message_at") + 5_000,
            "premise: the page's own try is not due yet: {out:#}"
        );
        assert_eq!(page_times(&out, "sent"), [clicked], "{name}: {out:#}");
        assert_eq!(out["rounds"], 1, "{name}: {out:#}");
        assert!(
            is_after(page_time(&out, "current_at"), clicked, 0),
            "{name}: {out:#}"
        );
        assert_eq!(out["card"], Value::Null, "{name}: {out:#}");
    }
}

/// Each click that finds the database still busy sends one read and leaves
/// the page's own schedule as it was: its next try comes 10 s after the
/// message, as without a click, and the one after that a single step later.
///
/// Mutation checks: step the backoff on a click's answer -> red; count the
/// wait from the click -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_clicks_do_not_put_off_the_pages_own_tries() {
    let out = busy_scenario("busy-refresh-clicks", "traffic");

    let sent = page_times(&out, "sent");
    let clicks = page_times(&out, "clicks");
    let message = page_time(&out, "message_at");
    assert_eq!(sent.len(), 5, "{out:#}");
    assert_eq!(sent[..3], clicks[..], "one read for each click: {out:#}");
    assert!(is_after(sent[3], message, 10_000), "{out:#}");
    assert!(is_after(sent[4], sent[3], 20_000), "{out:#}");
    assert_eq!(out["figures_kept"], true, "{out:#}");
}

/// A click never adds a second read: while the first one's read is out the
/// button is blocked and two more clicks on it do nothing, and the page's own
/// try that falls due meanwhile sends nothing. That try then comes one step
/// after the click.
///
/// Mutation checks: let kickRefresh run on a blocked button -> red; leave the
/// page's own timer running over a click's read -> red; count the step from
/// the answer -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_never_sends_a_second_read_beside_one_that_is_out() {
    let out = busy_scenario("busy-refresh-slow-read", "traffic");

    let clicks = page_times(&out, "clicks");
    assert_eq!(
        out["blocked"],
        serde_json::json!([false, true, true]),
        "{out:#}"
    );
    assert_eq!(out["rounds_by_second_click"], 0, "{out:#}");
    let due = page_time(&out, "message_at") + 10_000;
    assert!(
        clicks[0] < due && due < clicks[0] + 4_000,
        "premise: the page's own try falls due while the read is out: {out:#}"
    );
    assert_eq!(page_times(&out, "sent_while_out"), [clicks[0]], "{out:#}");
    let sent = page_times(&out, "sent");
    assert!(is_after(sent[1], clicks[0], 10_000), "{out:#}");
}

/// Before the message a retry is already armed, so a click sends none of its
/// own: the reads stay a second apart.
///
/// Mutation check: ask in askBusyDatabase whenever no request is out, whatever
/// the source's state -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_leaves_an_armed_busy_retry_alone() {
    let out = busy_scenario("busy-refresh-armed", "traffic");

    assert_eq!(out["card"], Value::Null, "premise: no message yet: {out:#}");
    let sent = page_times(&out, "sent");
    let clicked = page_time(&out, "clicked_at");
    assert!(
        sent[0] < clicked && clicked < sent[1],
        "premise: the click fell between two retries: {out:#}"
    );
    assert!(
        sent.windows(2).all(|w| is_after(w[1], w[0], 1_000)),
        "{out:#}"
    );
}

/// A read that failed for another reason keeps its own schedule: Refresh
/// starts the status round alone.
///
/// Mutation check: drop the busy test from askBusyDatabase -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_refresh_leaves_other_failed_reads_to_their_schedule() {
    let out = busy_scenario("busy-refresh-overloaded", "traffic");

    assert_eq!(page_times(&out, "sent"), [0_u64; 0], "{out:#}");
    assert_eq!(out["rounds"], 1, "positive control: {out:#}");
}

/// The real query route refuses the page's reads while another read holds
/// the ledger, and answers once it lets go: the page shows its loading form
/// throughout and then the view, never a card.
///
/// Mutation check: hand a busy answer to applyQueryOutcome -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_read_held_by_another_reader_is_waited_out() {
    use crate::handlers::status::DaemonMeta;
    use crate::handlers::status::accounts::tests::{anthropic_block, router_with, state_over};
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().expect("a temp dir");
    let db_path = dir.path().join("usage.db");
    drop(routectl_usage::open(&db_path).expect("open the ledger"));
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let _guard = runtime.enter();
    let seat = (
        "m",
        "seat",
        anthropic_block(),
        "oauth://anthropic#work".into(),
    );
    let usage = format!("[usage]\ndb_path = \"{}\"\n", db_path.display());
    let swap = std::sync::Arc::new(arc_swap::ArcSwap::from_pointee(router_with(
        &[seat],
        &usage,
    )));
    let state = state_over(swap, DaemonMeta::for_test());
    let held = state.ledger_read.try_acquire().expect("the free permit");
    let refusals = {
        let state = std::sync::Arc::clone(&state);
        async move {
            while state.observability.query.shed_count.load(Ordering::SeqCst) < 6 {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            drop(held);
        }
    };

    let (report, ()) = browser::run_live_scenario(
        &browser::Scenario {
            name: "busy-real-gate",
            hash: "traffic",
            snippets: &[BUSY_DRIVER],
            budget_ms: BUSY_BUDGET_MS,
        },
        state,
        refusals,
    );

    let out = report.result;
    assert_eq!(
        out["refused"], 6,
        "positive control: the server refused the page's reads: {out:#}"
    );
    let states = list(&out["states"], "states");
    let (last, waiting) = states.split_last().expect("some states");
    assert!(!waiting.is_empty(), "{out:#}");
    assert!(
        waiting.iter().all(|s| s["shown"]["loading"] == true),
        "{out:#}"
    );
    assert!(last["shown"]["figures"].is_string(), "{out:#}");
}
